use super::*;
use crate::api::{
    client::ApiClient,
    types::{RemoteTerminalCreateRequest, RemoteTerminalExitEvent, RemoteTerminalStateEvent},
};
use tokio::{
    sync::Notify,
    time::{sleep, timeout},
};

const MAX_FRAME: usize = 4 << 20;
const MAX_INPUT: usize = 65548;
const CLOSE_TIMEOUT: Duration = Duration::from_millis(1500);
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);
const PROTOCOL: Error = "远程终端数据格式错误";
const GONE: Error = "远程终端已退出或已被回收，请重新打开";
const CONFLICT: Error = "远端实例已变化或终端序号无效，请重新打开";
const RESTARTED: Error = "远端实例已重启，请重新打开终端";
const WRITE_FAILED: Error = "远程输入未确认，可能已写入部分内容，请检查终端";

#[derive(Default)]
struct Decoder {
    replay_end: u64,
    skipped_to: Option<u64>,
    silent: bool,
    exited: bool,
    replies: Vec<u8>,
    bytes: Vec<u8>,
}

impl Decoder {
    // Keep only the unfinished frame. A reconnect starts a fresh decoder at
    // the end of the last *complete* output frame.
    fn push(
        &mut self,
        chunk: &[u8],
        session: &Session,
        last: &mut u64,
    ) -> Result<Option<u32>, Error> {
        self.bytes.extend_from_slice(chunk);
        let mut rest = self.bytes.as_slice();
        while rest.len() >= 13 {
            let kind = rest[0];
            let seq = u64::from_be_bytes(rest[1..9].try_into().unwrap());
            let len = u32::from_be_bytes(rest[9..13].try_into().unwrap()) as usize;
            if len > MAX_FRAME || !(1..=5).contains(&kind) || (kind == 3 && len != 0) {
                return Err(PROTOCOL);
            }
            if rest.len() < 13 + len {
                break;
            }
            let payload = &rest[13..13 + len];
            match kind {
                1 => {
                    let start = self.skipped_to.take().unwrap_or(*last);
                    if len == 0
                        || start.checked_add(len as u64) != Some(seq)
                        || (start < self.replay_end && seq > self.replay_end)
                    {
                        return Err(PROTOCOL);
                    }
                    let reply = session.feed(payload).unwrap_or_default();
                    if !self.silent && !self.exited && self.replies.len() + reply.len() <= MAX_INPUT
                    {
                        self.replies.extend(reply);
                    }
                    *last = seq;
                    if seq >= self.replay_end && !self.exited {
                        if self.silent
                            && let Some(e) = session.grid.lock().unwrap().as_mut()
                        {
                            e.term.mute_partial()
                        }
                        self.silent = false;
                        session.remote_status(Status::Running);
                        session.finish_output(std::mem::take(&mut self.replies));
                    } else if self.exited {
                        session.dirty()
                    }
                }
                4 if len == 16 => {
                    let generation = u64::from_be_bytes(payload[..8].try_into().unwrap());
                    let end = u64::from_be_bytes(payload[8..].try_into().unwrap());
                    if seq <= *last || end < seq || generation <= session.generation.load(Acquire) {
                        return Err(PROTOCOL);
                    }
                    session.remote_status(Status::Reconnecting);
                    session.generation.store(generation, Release);
                    self.silent = true;
                    self.replies.clear();
                    self.replay_end = end;
                    // Keep the last committed cursor until we know the new
                    // offset is safe, even across a second disconnect.
                    self.skipped_to = Some(seq);
                    {
                        let mut grid = session.grid.lock().unwrap();
                        let e = grid.as_mut().ok_or(GONE)?;
                        let mut fresh = Emulator::try_new(e.size)?;
                        fresh.set_appearance(&e.appearance);
                        fresh.epoch = e.epoch + 1;
                        fresh.paste_unconfirmed = true;
                        *e = fresh;
                        session.state.lock().unwrap().set_title("");
                    }
                    session.warn("断连期间部分历史输出已省略");
                }
                4 if self.skipped_to.is_some_and(|n| seq > n) && matches!(payload, [] | [1]) => {
                    self.skipped_to = Some(seq);
                    if payload == [1] {
                        self.skipped_to = None;
                        *last = seq;
                        if seq >= self.replay_end && !self.exited {
                            self.silent = false;
                            session.remote_status(Status::Running);
                        }
                    }
                }
                4 => return Err(PROTOCOL),
                2 => {
                    let event: RemoteTerminalStateEvent =
                        serde_json::from_slice(payload).map_err(|_| PROTOCOL)?;
                    session.remote_state(event.shell, event.cwd, event.busy);
                }
                // A heartbeat confirms the stream is current, without counting as shell I/O.
                3 => session.state.lock().unwrap().last_probe = Some(Instant::now()),
                5 => {
                    let event: RemoteTerminalExitEvent =
                        serde_json::from_slice(payload).map_err(|_| PROTOCOL)?;
                    return Ok(Some(event.exit_code));
                }
                _ => unreachable!(),
            }
            rest = &rest[13 + len..];
        }
        self.bytes.drain(..self.bytes.len() - rest.len());
        Ok(None)
    }
}

fn http_status(error: &anyhow::Error) -> Option<u16> {
    if let Some(status) = error.downcast_ref::<reqwest::StatusCode>() {
        return Some(status.as_u16());
    }
    error
        .downcast_ref::<reqwest::Error>()?
        .status()
        .map(|s| s.as_u16())
}

fn permanent_error(status: Option<u16>) -> Option<Error> {
    match status {
        Some(100..=399) => Some(PROTOCOL),
        Some(401) => Some("远端凭据已失效，请重新连接实例"),
        Some(426) => Some("终端协议不匹配，请升级桌面端与远端 tukad"),
        Some(424) => Some("远端缺少 ConPTY 运行库，请安装完整的 Windows tukad 包"),
        Some(403) => Some("远程终端已禁用或当前连接缺少管理权限"),
        Some(404) => Some(GONE),
        Some(409) => Some(CONFLICT),
        Some(400 | 413) => Some("远端拒绝了终端请求，请检查参数"),
        _ => None,
    }
}

impl Session {
    fn remote_state(&self, shell: String, cwd: String, busy: bool) {
        let mut state = self.state.lock().unwrap();
        state.set_shell(shell);
        state.remote_cwd = Some(cwd);
        state.update_busy(busy);
        drop(state);
        self.dirty();
    }

    fn remote_status(&self, status: Status) {
        let mut state = self.state.lock().unwrap();
        if !self.closed() && state.status != Status::Closing && state.status != status {
            state.status = status;
            state.last_activity = Instant::now();
            drop(state);
            self.dirty();
            if status == Status::Running {
                self.resized.notify_one();
            }
        }
    }

    pub(super) async fn run_remote(self: Arc<Self>, size: Size) {
        let result = self.drive_remote(size).await;
        self.writes.close();
        let mut state = self.state.lock().unwrap();
        state.busy = false;
        state.status = if self.closed() {
            Status::Closed
        } else {
            match result {
                Ok(code) => Status::Exited(code),
                Err(message) => {
                    state.notice = Some(message);
                    Status::Failed
                }
            }
        };
        drop(state);
        if self.closed() {
            self.grid.lock().unwrap().take();
        }
        self.dirty();
    }

    async fn drive_remote(&self, size: Size) -> Result<u32, Error> {
        let LaunchTarget::Remote {
            api,
            project_id,
            session_id,
            ..
        } = &self.target
        else {
            unreachable!()
        };
        if self.closed() {
            return Ok(0);
        }
        let remote = api.remote.as_ref().ok_or("远程实例不可用")?;
        if !api.caps().can("useTerminal")
            || api.caps().features.get("remoteTerminal") != Some(&true)
            || api.caps().features.get("remoteTerminalV2") != Some(&true)
        {
            return Err("远端需要升级 tukad 并启用远程终端 V2");
        }
        let emulator = Emulator::try_new(size)?;
        let mut events = remote.events.subscribe();
        let boot = api.caps().boot_id;
        let req = RemoteTerminalCreateRequest {
            cwd: self.cwd().to_owned(),
            size: size.into(),
            project_id: project_id.clone(),
            session_id: session_id.clone(),
        };
        // If close races with creation, allow a short window to recover the ID
        // so the new PTY can be deleted instead of waiting for orphan expiry.
        let create = api.create_terminal(&req);
        tokio::pin!(create);
        let info = tokio::select! {
            result = &mut create => result,
            _ = self.writes.closed() => timeout(CLOSE_TIMEOUT, create).await.map_err(|_| "终端已关闭")?,
        }.map_err(|e| match http_status(&e) {
            Some(400 | 403 | 404) => "无法启动远程终端，请检查工作区目录及管理权限",
            Some(429) => "远端终端数量已达上限，请先关闭其他终端",
            status => permanent_error(status).unwrap_or("无法启动远程终端，请检查连接、目录和默认 Shell"),
        })?;
        let id = &info.id;
        *self.grid.lock().unwrap() = Some(emulator);
        self.remote_state(info.shell, info.cwd, info.busy);
        let rx = self.rx.lock().unwrap().take().unwrap();
        let lost = Notify::new();
        let monitor = async {
            loop {
                if remote.closed.load(Acquire) {
                    return Err("远程实例连接已关闭");
                }
                if remote.caps.read().unwrap().boot_id != boot {
                    return Err(RESTARTED);
                }
                match events.recv().await {
                    Ok(event) if event.event_type == "global_disconnected" => {
                        if self.status() == Status::Running {
                            lost.notify_one();
                        }
                    }
                    Ok(event) if event.event_type == "global_connected" => {
                        if self.status() == Status::Reconnecting {
                            self.reconnect.notify_one();
                        }
                    }
                    Ok(event) if event.event_type == "connection_error" => {
                        let message = event.payload.as_str().unwrap_or_default();
                        if message.contains("身份已变化") {
                            return Err("远端实例身份已变化，请重新连接");
                        }
                        if message.starts_with("401") || message.starts_with("403") {
                            return Err("远端授权已失效，请重新连接实例");
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return Err("远程实例连接已关闭");
                    }
                    _ => {}
                }
            }
        };
        let io = async {
            let read = self.read_remote(api, id, &boot, &lost);
            tokio::pin!(read);
            let result = tokio::select! {
                biased;
                result = &mut read => return result,
                result = self.write_remote(api, id, &rx, &lost) => result,
                result = self.resize_remote(api, id, size) => result,
            };
            // A POST can lose the race with PTY exit. Stop both writers, but
            // let the existing decoder finish the tail, including partial frames.
            if matches!(result, Err(GONE | CONFLICT)) {
                self.remote_status(Status::Closing);
                return timeout(EXIT_TIMEOUT, read).await.unwrap_or(result);
            }
            result
        };
        let result = tokio::select! {
            biased;
            _ = self.writes.closed() => Ok(0),
            result = monitor => result,
            result = io => result,
        };
        // Closing async_channel leaves buffered batches alive while the tab
        // owns the sender. Release their submitters before waiting for DELETE.
        rx.close();
        while let Ok(batch) = rx.try_recv() {
            if let Some(tx) = batch.ack {
                let _ = tx.try_send(Err("终端已关闭，未写入"));
            }
        }
        if (self.closed() || matches!(result, Err(PROTOCOL | WRITE_FAILED)))
            && api.caps().boot_id == boot
        {
            let _ = timeout(CLOSE_TIMEOUT, api.close_terminal(id, false)).await;
        }
        result
    }

    async fn read_remote(
        &self,
        api: &ApiClient,
        id: &str,
        boot: &str,
        lost: &Notify,
    ) -> Result<u32, Error> {
        let mut decoder = Decoder::default();
        let mut last = 0;
        let mut delay = 1;
        loop {
            if api.caps().boot_id != boot {
                return Err(RESTARTED);
            }
            match api.stream_terminal(id, last).await {
                Ok(mut stream) => {
                    if stream.status() != 200
                        || !stream
                            .headers()
                            .get("X-Terminal-Protocol")
                            .is_some_and(|v| v == "2")
                        || stream
                            .headers()
                            .get(reqwest::header::CONTENT_TYPE)
                            .and_then(|v| v.to_str().ok())
                            != Some("application/vnd.tuka.terminal-stream")
                    {
                        return Err(PROTOCOL);
                    }
                    let header = |name: &str| {
                        stream
                            .headers()
                            .get(name)
                            .and_then(|v| v.to_str().ok())
                            .and_then(|s| s.parse::<u64>().ok())
                            .ok_or(PROTOCOL)
                    };
                    decoder.bytes.clear();
                    decoder.skipped_to = None;
                    decoder.replay_end = header("X-Terminal-Replay-End")?;
                    let generation = header("X-Terminal-Generation")?;
                    if decoder.replay_end < last || generation < self.generation.load(Acquire) {
                        return Err(PROTOCOL);
                    }
                    self.generation.store(generation, Release);
                    decoder.exited = stream
                        .headers()
                        .get("X-Terminal-Replay")
                        .is_some_and(|v| v == "exit");
                    if !decoder.exited && decoder.replay_end == last {
                        self.remote_status(Status::Running);
                    }
                    delay = 1;
                    loop {
                        let chunk = tokio::select! {
                            chunk = stream.chunk() => chunk,
                            _ = lost.notified() => break,
                            _ = sleep(Duration::from_millis(160)), if self.grid.lock().unwrap().as_ref().is_some_and(Emulator::awaiting_captions) => {
                                self.parse(&[]);
                                continue;
                            }
                        };
                        let Ok(Some(chunk)) = chunk else { break };
                        if let Some(code) = decoder.push(&chunk, self, &mut last)? {
                            return Ok(code);
                        }
                    }
                }
                Err(e) => {
                    if let Some(message) = permanent_error(http_status(&e)) {
                        return Err(message);
                    }
                }
            }
            if api.caps().boot_id != boot {
                return Err(RESTARTED);
            }
            self.remote_status(Status::Reconnecting);
            tokio::select! {
                _ = sleep(Duration::from_secs(delay)) => {}
                _ = self.reconnect.notified() => {}
            }
            delay = (delay * 2).min(8);
        }
    }

    async fn write_remote(
        &self,
        api: &ApiClient,
        id: &str,
        rx: &Receiver<Batch>,
        lost: &Notify,
    ) -> Result<u32, Error> {
        let mut seq = 1;
        let mut pending = None;
        loop {
            // Never wait to fill a packet. Only drain bytes queued during
            // the preceding POST, stopping at the first submit boundary.
            let mut batch: Batch = match pending.take() {
                Some(b) => b,
                None => rx.recv().await.map_err(|_| "终端已关闭")?,
            };
            if seq > 1 && batch.epoch.is_none() && batch.ack.is_none() {
                while let Ok(next) = rx.try_recv() {
                    if next.generation != batch.generation
                        || next.epoch.is_some()
                        || next.ack.is_some()
                        || batch.bytes.len() + next.bytes.len() > MAX_INPUT
                    {
                        pending = Some(next);
                        break;
                    }
                    batch.bytes.extend(next.bytes);
                }
            }
            let result = if batch.generation != self.generation.load(Acquire) {
                Err(WRITE_FAILED)
            } else if self.closed() || self.status() != Status::Running {
                Err("终端连接中断，未写入")
            } else if batch
                .epoch
                .is_some_and(|epoch| self.mode().map(|m| m.1) != Ok(epoch))
            {
                Err("终端模式已变化，未粘入")
            } else {
                // A lost response is ambiguous. The server de-duplicates the
                // last sequence, so retry only the exact same bytes and ID.
                loop {
                    match api
                        .write_terminal_input(id, &batch.bytes, seq, batch.generation)
                        .await
                    {
                        Ok(()) => {
                            seq += 1;
                            break Ok(());
                        }
                        Err(e) => {
                            if http_status(&e) == Some(412)
                                || batch.generation != self.generation.load(Acquire)
                            {
                                break Err(WRITE_FAILED);
                            }
                            if let Some(error) = permanent_error(http_status(&e)) {
                                if let Some(tx) = batch.ack {
                                    let _ = tx.try_send(Err(error));
                                }
                                return Err(error);
                            }
                            let changes = self.subscribe();
                            if self.status() == Status::Running {
                                self.remote_status(Status::Reconnecting);
                                lost.notify_one();
                            }
                            while self.status() != Status::Running {
                                changes.recv().await.map_err(|_| WRITE_FAILED)?;
                            }
                            if batch.generation != self.generation.load(Acquire) {
                                break Err(WRITE_FAILED);
                            }
                            if batch
                                .epoch
                                .is_some_and(|epoch| self.mode().map(|m| m.1) != Ok(epoch))
                            {
                                if let Some(tx) = batch.ack {
                                    let _ = tx.try_send(Err(WRITE_FAILED));
                                }
                                return Err(WRITE_FAILED);
                            }
                        }
                    }
                }
            };
            if let Some(tx) = batch.ack {
                let _ = tx.try_send(result);
            }
            if let Err(message) = result {
                self.warn(message);
            }
        }
    }

    async fn resize_remote(&self, api: &ApiClient, id: &str, initial: Size) -> Result<u32, Error> {
        let mut applied = Some(initial);
        loop {
            self.resized.notified().await;
            while timeout(Duration::from_millis(60), self.resized.notified())
                .await
                .is_ok()
            {}
            for attempt in 0..=3 {
                if attempt > 0 {
                    sleep(Duration::from_millis(100 << (attempt - 1))).await;
                }
                let size = self.state.lock().unwrap().size.unwrap();
                if self.status() != Status::Running || applied == Some(size) {
                    break;
                }
                match api.resize_terminal(id, size).await {
                    Ok(()) => {
                        self.grid.lock().unwrap().as_mut().unwrap().resize(size);
                        applied = Some(size);
                        self.dirty();
                        break;
                    }
                    Err(e) => {
                        if let Some(message) = permanent_error(http_status(&e)) {
                            return Err(message);
                        }
                        // The PTY may have resized even if we lost the reply.
                        // Re-read the latest desired size, including a revert.
                        applied = None;
                        if attempt == 3 {
                            self.warn("远程终端调整大小失败");
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        targets::{Profile, Transport, id},
        terminal::{Manager, emulator::TEST_SIZE},
    };
    use serde_json::{Value, json};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
    };

    fn frame(kind: u8, seq: u64, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![kind];
        bytes.extend_from_slice(&seq.to_be_bytes());
        bytes.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    fn reset(end: u64, generation: u64, data: &[u8]) -> Vec<u8> {
        let meta = [generation.to_be_bytes(), end.to_be_bytes()].concat();
        [
            frame(4, end - data.len() as u64, &meta),
            frame(1, end, data),
        ]
        .concat()
    }
    fn screen(s: &Session) -> String {
        s.grid
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .term
            .snapshot()
            .cells
            .into_iter()
            .map(|c| c.c)
            .collect()
    }

    #[test]
    fn fragmented_frames_state_reset_exit_and_limits() {
        let s = Session::new(
            1,
            Group("x".into(), "/".into()),
            LaunchTarget::Local { dir: "/".into() },
        );
        *s.grid.lock().unwrap() = Some(Emulator::new(TEST_SIZE));
        let mut decoder = Decoder::default();
        let mut last = 0;
        let bytes = [
            frame(1, 3, "中".as_bytes()),
            frame(2, 3, br#"{"shell":"bash","cwd":"/new","busy":true,"status":"running","platform":"linux"}"#),
            frame(3, 0, &[]),
            reset(1 << 34,1,b"tail"),
            frame(5, 1 << 34, br#"{"exitCode":17,"reason":"exited"}"#),
        ].concat();
        for (i, byte) in bytes.iter().enumerate() {
            let code = decoder.push(&[*byte], &s, &mut last).unwrap();
            assert_eq!(code, (i + 1 == bytes.len()).then_some(17));
            if i == 15 {
                assert!(screen(&s).starts_with("中 "));
            }
        }
        assert_eq!(last, 1 << 34);
        assert!(screen(&s).starts_with("tail"));
        assert_eq!(s.name(), "bash 1");
        assert!(s.state.lock().unwrap().busy);
        assert_eq!(s.state.lock().unwrap().remote_cwd.as_deref(), Some("/new"));
        assert_eq!(s.notice(), Some("断连期间部分历史输出已省略"));
        let mut oversized = frame(1, 0, &[]);
        oversized[9..].copy_from_slice(&((MAX_FRAME + 1) as u32).to_be_bytes());
        for bad in [
            oversized,
            frame(0xff, 0, &[]),
            frame(2, 0, b"{"),
            frame(3, 0, b"x"),
            frame(5, 0, b"x"),
        ] {
            assert_eq!(Decoder::default().push(&bad, &s, &mut last), Err(PROTOCOL));
        }
        for status in [401, 403, 404, 409] {
            assert!(permanent_error(Some(status)).is_some());
        }
        assert!(permanent_error(Some(503)).is_none());
    }

    #[test]
    fn reset_invalidates_pastes_and_incomplete_escape_sequences() {
        use crate::terminal::paste;
        let s = Session::new(
            1,
            Group("x".into(), "/".into()),
            LaunchTarget::Local { dir: "/".into() },
        );
        let mut emulator = Emulator::new(TEST_SIZE);
        emulator.set_appearance(&Arc::new(Appearance::defaults(false)));
        *s.grid.lock().unwrap() = Some(emulator);
        let mut decoder = Decoder::default();
        let mut last = 0;
        let old = b"\x1b[?1049h\x1b[?2004h\x1b]2;old\x07\x1b]0;unfinished";
        decoder
            .push(&frame(1, old.len() as u64, old), &s, &mut last)
            .unwrap();
        let (mode, epoch) = s.mode().unwrap();
        assert_eq!(s.title(), "old");
        let changes = s.subscribe_title();
        assert!(mode.contains(TermMode::ALT_SCREEN | TermMode::BRACKETED_PASTE));
        decoder
            .push(&reset(500000, 1, b"tail"), &s, &mut last)
            .unwrap();
        assert!(screen(&s).starts_with("tail"));
        assert!(s.title().is_empty());
        assert!(changes.has_changed().unwrap());
        let (mode, next) = s.mode().unwrap();
        assert!(next > epoch);
        assert!(!mode.intersects(TermMode::ALT_SCREEN | TermMode::BRACKETED_PASTE));
        assert!(paste("a\nb", mode, false).is_err());
        assert!(paste("a\tb", mode, false).is_err());
        assert!(s.paste_mode(true).is_err());
        assert!(!s.grid.lock().unwrap().as_ref().unwrap().appearance.dark);
        let enable = b"\x1b[?2004h";
        let end = last + enable.len() as u64;
        decoder.push(&frame(1, end, enable), &s, &mut last).unwrap();
        assert!(paste("a\nb", s.paste_mode(true).unwrap().0, true).is_ok());
        let confirmed = s.mode().unwrap();
        decoder
            .push(&reset(1000000, 2, enable), &s, &mut last)
            .unwrap();
        assert_eq!(s.mode().unwrap().0, confirmed.0);
        assert!(s.mode().unwrap().1 > confirmed.1);
    }

    async fn request(listener: &TcpListener, expected: &str) -> (TcpStream, String, Vec<u8>) {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(stream.read_line(&mut headers).await.unwrap() > 0);
        }
        assert_eq!(
            headers.lines().next().unwrap(),
            format!("{expected} HTTP/1.1")
        );
        let headers = headers.to_lowercase();
        if expected.contains("/terminals") {
            assert!(headers.contains("x-terminal-protocol: 2"));
            assert!(headers.contains("authorization: tuka-instance "));
            assert!(headers.contains("tuka-expected-instance: fixture"));
        }
        let length = headers
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "))
            .map(|n| n.parse().unwrap())
            .unwrap_or(0);
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        (stream.into_inner(), headers, body)
    }

    async fn respond(mut stream: TcpStream, status: u16, body: &str) {
        stream.write_all(format!("HTTP/1.1 {status} Test\r\nConnection: close\r\nX-Terminal-Protocol: 2\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    }

    async fn attach(listener: &TcpListener, seq: u64) -> TcpStream {
        let (mut stream, _, _) = request(
            listener,
            &format!("GET /api/chat/terminals/t/stream?afterSeq={seq}"),
        )
        .await;
        let generation = u64::from(seq == 70);
        stream.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\nX-Terminal-Protocol: 2\r\nX-Terminal-Replay-End: {seq}\r\nX-Terminal-Generation: {generation}\r\nContent-Type: application/vnd.tuka.terminal-stream\r\n\r\n").as_bytes()).await.unwrap();
        stream
    }

    async fn wait_status(s: &Session, status: Status) {
        let rx = s.subscribe();
        while s.status() != status {
            assert!(
                s.status().live(),
                "unexpected {:?}: {:?}",
                s.status(),
                s.notice()
            );
            rx.recv().await.unwrap();
        }
    }

    async fn open() -> (TcpListener, Manager, ApiClient, Arc<Session>, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile = Profile {
            id: id(),
            name: "test".into(),
            transport: Transport::Direct(format!("http://{}", listener.local_addr().unwrap())),
            background: Default::default(),
            expected: String::new(),
        };
        let client = tokio::spawn(async move { profile.connect(id()).await.unwrap() });
        for _ in 0..2 {
            let (stream, _, _) = request(&listener, "GET /api/chat/capabilities").await;
            respond(stream, 200, r#"{"mode":"desktop","instanceId":"fixture","bootId":"first","platform":"windows","permissions":{"useTerminal":true},"features":{"instanceManagementV1":true,"remoteTerminal":true,"remoteTerminalV2":true}}"#).await;
        }
        let (stream, _, _) = request(&listener, "GET /api/chat/models").await;
        respond(stream, 200, "{}").await;
        let api = client.await.unwrap();
        let mut manager = Manager::default();
        let cwd = r"C:\Users\Dev\Repo";
        let session = manager
            .open_target(
                Group(api.remote_id().into(), cwd.to_lowercase()),
                LaunchTarget::Remote {
                    api: api.clone(),
                    rt: tokio::runtime::Handle::current(),
                    instance_id: api.remote_id().into(),
                    instance_label: "test".into(),
                    cwd: cwd.into(),
                    platform: "windows".into(),
                    project_id: "p".into(),
                    session_id: "s".into(),
                },
            )
            .unwrap();
        assert_eq!(manager.live_counts(), (0, 1));
        assert_eq!(session.display_cwd(), cwd);
        session.resize(TEST_SIZE);
        let (stream, _, body) = request(&listener, "POST /api/chat/terminals").await;
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({
                "cwd":cwd, "cols":96,"rows":20,"pixelWidth":768,"pixelHeight":320,
                "projectId":"p","sessionId":"s"
            })
        );
        respond(
            stream,
            201,
            &json!({"id":"t","cwd":cwd,"shell":"pwsh","platform":"windows",
            "status":"running","busy":false,"cols":96,"rows":20,"createdAt":"2026-01-01T00:00:00Z"})
            .to_string(),
        )
        .await;
        let stream = attach(&listener, 0).await;
        wait_status(&session, Status::Running).await;
        (listener, manager, api, session, stream)
    }

    async fn input(listener: &TcpListener, seq: u64, expected: &[u8]) -> TcpStream {
        let (stream, headers, body) = request(listener, "POST /api/chat/terminals/t/input").await;
        assert!(headers.contains("content-type: application/octet-stream"));
        assert!(headers.contains(&format!("x-terminal-seq: {seq}\r\n")));
        assert_eq!(body, expected);
        stream
    }

    #[tokio::test]
    async fn idle_remote_ignores_heartbeats_and_deletes_the_session() {
        timeout(Duration::from_secs(5), async {
            let (listener, mut manager, _api, s, _stream) = open().await;
            let old = Instant::now() - IDLE_TIMEOUT;
            s.remote_status(Status::Reconnecting);
            s.state.lock().unwrap().last_activity = old;
            assert!(!manager.close_idle(&[]));
            s.remote_status(Status::Running);
            assert!(!manager.close_idle(&[]));
            s.remote_state("pwsh".into(), "/".into(), true);
            s.state.lock().unwrap().last_activity = old;
            assert!(!manager.close_idle(&[]));
            s.remote_state("pwsh".into(), "/".into(), false);
            assert!(!manager.close_idle(&[]));
            {
                let mut st = s.state.lock().unwrap();
                st.last_activity = old;
                st.last_probe = Some(old);
            }
            Decoder::default()
                .push(&frame(3, 0, &[]), &s, &mut 0)
                .unwrap();
            assert!(manager.close_idle(&[]));
            assert_eq!(manager.live_count(), 0);
            let (delete, _, _) = request(&listener, "DELETE /api/chat/terminals/t?force=0").await;
            respond(delete, 202, "").await;
            wait_status(&s, Status::Closed).await;
            manager.reap();
            assert!(manager.tabs.is_empty());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn remote_writes_resize_resume_and_close() {
        timeout(Duration::from_secs(8), async {
            let (listener, mut manager, api, s, mut stream) = open().await;
            s.input(b"a".to_vec());
            let first = input(&listener, 1, b"a").await;
            s.input(b"b".to_vec());
            s.input(b"c".to_vec());
            let epoch = s.mode().unwrap().1;
            let stale = s.submit(b"stale".to_vec(), epoch + 1).unwrap();
            let ack = s.submit(b"paste".to_vec(), epoch).unwrap();
            s.input(vec![b'z'; MAX_INPUT]);
            s.input(b"d".to_vec());
            respond(first, 204, "").await;
            respond(input(&listener, 2, b"bc").await, 204, "").await;
            assert_eq!(stale.recv().await.unwrap(), Err("终端模式已变化，未粘入"));
            let paste = input(&listener, 3, b"paste").await;
            assert!(ack.try_recv().is_err());
            respond(paste, 204, "").await;
            assert_eq!(ack.recv().await.unwrap(), Ok(()));
            respond(input(&listener, 4, &vec![b'z'; MAX_INPUT]).await, 204, "").await;
            respond(input(&listener, 5, b"d").await, 204, "").await;

            for cols in 100..104 {
                s.resize(Size { cols, ..TEST_SIZE });
                sleep(Duration::from_millis(8)).await;
            }
            let (stream_size, _, body) =
                request(&listener, "POST /api/chat/terminals/t/resize").await;
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                json!({
                    "cols":103,"rows":20,"pixelWidth":824,"pixelHeight":320
                })
            );
            assert_eq!(s.grid.lock().unwrap().as_ref().unwrap().size, TEST_SIZE);
            respond(stream_size, 204, "").await;
            let changes = s.subscribe();
            while s.grid.lock().unwrap().as_ref().unwrap().size.cols != 103 {
                changes.recv().await.unwrap();
            }

            stream
                .write_all(&[frame(1, 3, b"old"), frame(1, 6, b"new")[..14].to_vec()].concat())
                .await
                .unwrap();
            drop(stream);
            wait_status(&s, Status::Reconnecting).await;
            assert!(s.status().live() && s.submit(vec![1], epoch).is_err());
            assert!(screen(&s).contains("old"));
            s.trigger_reconnect();
            let mut stream = attach(&listener, 3).await;
            stream
                .write_all(
                    &[
                        frame(1, 6, b"new"),
                        frame(3, 0, &[]),
                        reset(70, 1, b"reset"),
                    ]
                    .concat(),
                )
                .await
                .unwrap();
            while s.notice() != Some("断连期间部分历史输出已省略") {
                changes.recv().await.unwrap();
            }
            assert!(screen(&s).starts_with("reset"));
            drop(stream);
            wait_status(&s, Status::Reconnecting).await;
            api.remote
                .as_ref()
                .unwrap()
                .events
                .send(
                    serde_json::from_value(json!({
                        "type":"global_connected","payload":{}
                    }))
                    .unwrap(),
                )
                .unwrap();
            let _stream = timeout(Duration::from_millis(700), attach(&listener, 70))
                .await
                .unwrap();
            wait_status(&s, Status::Running).await;
            manager.close_for_instance(api.remote_id());
            assert_eq!(s.status(), Status::Closing);
            let (delete, _, _) = request(&listener, "DELETE /api/chat/terminals/t?force=0").await;
            respond(delete, 202, "").await;
            wait_status(&s, Status::Closed).await;
            assert!(manager.tabs.is_empty());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn reset_on_reconnect_prevents_stale_paste_retry() {
        timeout(Duration::from_secs(5), async {
            let (listener, _manager, _api, s, _stream) = open().await;
            let ack = s.submit(b"once".to_vec(), s.mode().unwrap().1).unwrap();
            drop(input(&listener, 1, b"once").await);
            wait_status(&s, Status::Reconnecting).await;
            s.trigger_reconnect();
            let (mut replay, _, _) = request(
                &listener, "GET /api/chat/terminals/t/stream?afterSeq=0"
            ).await;
            replay.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nX-Terminal-Protocol: 2\r\nX-Terminal-Replay-End: 500000\r\nX-Terminal-Generation: 0\r\nX-Terminal-Replay: output\r\nContent-Type: application/vnd.tuka.terminal-stream\r\n\r\n").await.unwrap();
            let reset = reset(500000,1,b"tail");
            replay.write_all(&reset[..14]).await.unwrap();
            assert!(timeout(Duration::from_millis(100), listener.accept()).await.is_err());
            assert_eq!(s.status(), Status::Reconnecting);
            replay.write_all(&reset[14..]).await.unwrap();
            assert_eq!(ack.recv().await.unwrap(), Err(WRITE_FAILED));
            assert_eq!(s.status(),Status::Running);
            s.input(b"new".to_vec());
            respond(input(&listener,1,b"new").await,204,"").await;
            replay.write_all(&frame(5,500000,br#"{"exitCode":0,"reason":"exited"}"#)).await.unwrap();
            wait_status(&s,Status::Exited(0)).await;
        }).await.unwrap();
    }

    #[tokio::test]
    async fn lost_input_response_reuses_exact_sequence_after_backoff() {
        timeout(Duration::from_secs(5), async {
            let (listener, _manager, _api, s, _stream) = open().await;
            let ack = s.submit(b"once".to_vec(), s.mode().unwrap().1).unwrap();
            drop(input(&listener, 1, b"once").await);
            wait_status(&s, Status::Reconnecting).await;
            let mut stream = attach(&listener, 0).await;
            respond(input(&listener, 1, b"once").await, 204, "").await;
            assert_eq!(ack.recv().await.unwrap(), Ok(()));
            s.input(b"next".to_vec());
            respond(input(&listener, 2, b"next").await, 204, "").await;
            stream
                .write_all(&frame(5, 0, br#"{"exitCode":0,"reason":"exited"}"#))
                .await
                .unwrap();
            wait_status(&s, Status::Exited(0)).await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn permanent_http_errors_or_new_boot_stop_retries() {
        timeout(Duration::from_secs(6), async {
            for status in [401, 403, 404, 409] {
                let (listener, _manager, _api, s, stream) = open().await;
                drop(stream);
                wait_status(&s, Status::Reconnecting).await;
                s.trigger_reconnect();
                let (stream, _, _) =
                    request(&listener, "GET /api/chat/terminals/t/stream?afterSeq=0").await;
                respond(stream, status, "").await;
                wait_status(&s, Status::Failed).await;
                assert_eq!(s.notice(), permanent_error(Some(status)));
            }

            let (_listener, _manager, api, s, stream) = open().await;
            api.remote.as_ref().unwrap().caps.write().unwrap().boot_id = "second".into();
            drop(stream);
            wait_status(&s, Status::Failed).await;
            assert_eq!(s.notice(), Some(RESTARTED));
        })
        .await
        .unwrap();
    }

    #[test]
    fn gap_discards_queries_and_waits_for_complete_replay() {
        let s = Session::new(
            1,
            Group("fixture".into(), "/".into()),
            LaunchTarget::Local { dir: "/".into() },
        );
        *s.grid.lock().unwrap() = Some(Emulator::new(TEST_SIZE));
        let mut d = Decoder::default();
        let mut last = 0;
        let meta = [1u64.to_be_bytes(), 110u64.to_be_bytes()].concat();
        d.push(&frame(4, 90, &meta), &s, &mut last).unwrap();
        d.push(&frame(4, 100, &[]), &s, &mut last).unwrap();
        assert_eq!(last, 0);
        d.push(&frame(1, 104, b"\x1b[6n"), &s, &mut last).unwrap();
        assert_eq!(s.status(), Status::Reconnecting);
        d.push(&frame(1, 110, b"abc\x1b[6"), &s, &mut last).unwrap();
        assert_eq!(s.status(), Status::Running);
        d.push(&frame(1, 115, b"n\x1b[6n"), &s, &mut last).unwrap();
        let rx = s.rx.lock().unwrap().take().unwrap();
        assert_eq!(rx.try_recv().unwrap().bytes, b"\x1b[1;4R");
        assert!(rx.try_recv().is_err());
    }
    #[tokio::test]
    async fn protocol_reply_and_bounded_close_while_offline() {
        timeout(Duration::from_secs(4), async {
            let (listener, mut manager, api, s, mut stream) = open().await;
            stream.write_all(&frame(1, 4, b"\x1b[6n")).await.unwrap();
            respond(input(&listener, 1, b"\x1b[1;1R").await, 204, "").await;
            api.remote.as_ref().unwrap().online.store(false, Release);
            manager.shutdown();
            let (_unanswered, _, _) =
                request(&listener, "DELETE /api/chat/terminals/t?force=0").await;
            timeout(Duration::from_secs(2), wait_status(&s, Status::Closed))
                .await
                .unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn detached_exit_replays_tail_without_reopening_input() {
        timeout(Duration::from_secs(5), async {
            let (listener, _manager, _api, s, mut stream) = open().await;
            stream.write_all(&frame(1, 3, b"old")).await.unwrap();
            drop(stream);
            wait_status(&s, Status::Reconnecting).await;
            s.trigger_reconnect();
            let (mut stream, _, _) =
                request(&listener, "GET /api/chat/terminals/t/stream?afterSeq=3").await;
            stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nX-Terminal-Protocol: 2\r\nX-Terminal-Replay-End: 7\r\nX-Terminal-Generation: 0\r\nX-Terminal-Replay: exit\r\nContent-Type: application/vnd.tuka.terminal-stream\r\n\r\n").await.unwrap();
            let changes = s.subscribe();
            stream.write_all(&frame(1, 7, b"tail")).await.unwrap();
            while !screen(&s).starts_with("oldtail") {
                changes.recv().await.unwrap();
            }
            assert!(s.submit(b"do not send".to_vec(), s.mode().unwrap().1).is_err());
            stream.write_all(&frame(5, 7, br#"{"exitCode":17,"reason":"exited"}"#)).await.unwrap();
            wait_status(&s, Status::Exited(17)).await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn unexpected_success_or_redirect_never_acknowledges_input_or_resize() {
        timeout(Duration::from_secs(6), async {
            for status in [302, 200] {
                let (listener, _manager, api, s, _stream) = open().await;
                let ack = s.submit(b"paste".to_vec(), s.mode().unwrap().1).unwrap();
                respond(input(&listener, 1, b"paste").await, status, "login").await;
                assert_eq!(ack.recv().await.unwrap(), Err(PROTOCOL));
                let (delete, _, _) =
                    request(&listener, "DELETE /api/chat/terminals/t?force=0").await;
                respond(delete, 202, "").await;
                wait_status(&s, Status::Failed).await;
                let (resize, _) = tokio::join!(api.resize_terminal("t", TEST_SIZE), async {
                    let (pending, _, _) =
                        request(&listener, "POST /api/chat/terminals/t/resize").await;
                    respond(pending, status, "login").await;
                });
                assert!(resize.is_err());
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn exit_releases_queued_and_in_flight_pastes() {
        timeout(Duration::from_secs(4), async {
            let (listener, _manager, _api, s, mut stream) = open().await;
            let epoch = s.mode().unwrap().1;
            let first = s.submit(b"first".to_vec(), epoch).unwrap();
            let _pending = input(&listener, 1, b"first").await;
            let queued = s.submit(b"queued".to_vec(), epoch).unwrap();
            stream
                .write_all(&frame(5, 0, br#"{"exitCode":0,"reason":"exited"}"#))
                .await
                .unwrap();
            wait_status(&s, Status::Exited(0)).await;
            assert!(!matches!(first.recv().await, Ok(Ok(()))));
            assert!(queued.recv().await.unwrap().is_err());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn input_or_resize_rejected_before_exit_preserves_tail_and_exit_code() {
        timeout(Duration::from_secs(6), async {
            for status in [404, 409] {
                let (listener, _manager, _api, s, mut stream) = open().await;
                if status == 404 {
                    let ack = s.submit(b"x".to_vec(), s.mode().unwrap().1).unwrap();
                    respond(input(&listener, 1, b"x").await, status, "").await;
                    assert!(ack.recv().await.unwrap().is_err());
                } else {
                    s.resize(Size {
                        cols: 110,
                        ..TEST_SIZE
                    });
                    let (pending, _, _) =
                        request(&listener, "POST /api/chat/terminals/t/resize").await;
                    respond(pending, status, "").await;
                }
                wait_status(&s, Status::Closing).await;
                assert!(s.submit(b"late".to_vec(), s.mode().unwrap().1).is_err());
                stream
                    .write_all(
                        &[
                            frame(1, 4, b"tail"),
                            frame(5, 4, br#"{"exitCode":17,"reason":"exited"}"#),
                        ]
                        .concat(),
                    )
                    .await
                    .unwrap();
                wait_status(&s, Status::Exited(17)).await;
                assert!(screen(&s).starts_with("tail"));
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn rejected_input_with_stalled_stream_still_terminates() {
        timeout(Duration::from_secs(5), async {
            let (listener, _manager, _api, s, _stream) = open().await;
            s.input(b"x".to_vec());
            respond(input(&listener, 1, b"x").await, 404, "").await;
            wait_status(&s, Status::Failed).await;
            assert_eq!(s.notice(), permanent_error(Some(404)));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn lost_resize_ack_retries_latest_size_even_when_reverted() {
        timeout(Duration::from_secs(6), async {
            let (listener, _manager, _api, s, _stream) = open().await;
            let changes = s.subscribe();
            let size = Size {
                cols: 110,
                ..TEST_SIZE
            };
            let path = "POST /api/chat/terminals/t/resize";
            s.resize(size);
            let (pending, _, body) = request(&listener, path).await;
            drop(pending);
            let (retry, _, retried) = request(&listener, path).await;
            assert_eq!(body, retried);
            assert_eq!(s.grid.lock().unwrap().as_ref().unwrap().size, TEST_SIZE);
            respond(retry, 204, "").await;
            while s.grid.lock().unwrap().as_ref().unwrap().size != size {
                changes.recv().await.unwrap();
            }
            s.resize(TEST_SIZE);
            let (pending, _, _) = request(&listener, path).await;
            s.resize(size);
            drop(pending);
            let (retry, _, latest) = request(&listener, path).await;
            assert_eq!(latest, body);
            respond(retry, 204, "").await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn resize_retries_are_bounded_and_reconnect_resyncs() {
        timeout(Duration::from_secs(6), async {
            let (listener, _manager, _api, s, stream) = open().await;
            let changes = s.subscribe();
            let size = Size {
                cols: 112,
                ..TEST_SIZE
            };
            let path = "POST /api/chat/terminals/t/resize";
            s.resize(size);
            for _ in 0..4 {
                let (pending, _, _) = request(&listener, path).await;
                respond(pending, 503, "").await;
            }
            while s.notice() != Some("远程终端调整大小失败") {
                changes.recv().await.unwrap();
            }
            assert_eq!(s.grid.lock().unwrap().as_ref().unwrap().size, TEST_SIZE);
            drop(stream);
            wait_status(&s, Status::Reconnecting).await;
            s.trigger_reconnect();
            let _stream = attach(&listener, 0).await;
            let (pending, _, _) = request(&listener, path).await;
            respond(pending, 204, "").await;
            while s.grid.lock().unwrap().as_ref().unwrap().size != size {
                changes.recv().await.unwrap();
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn exit_frame_finishes_without_reconnecting() {
        timeout(Duration::from_secs(3), async {
            let (_listener, _manager, _api, s, mut stream) = open().await;
            stream
                .write_all(&frame(5, 0, br#"{"exitCode":9,"reason":"exited"}"#))
                .await
                .unwrap();
            wait_status(&s, Status::Exited(9)).await;
        })
        .await
        .unwrap();
    }
}
