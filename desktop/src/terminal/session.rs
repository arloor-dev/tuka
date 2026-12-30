use super::ghostty::{Scroll, TermMode};
use super::{
    Error, Group, LaunchTarget, Size,
    appearance::Appearance,
    emulator::Emulator,
    pty::{self, Pipes},
};
use async_channel::{Receiver, Sender, bounded};
use std::{
    io::{Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*},
    },
    thread,
    time::{Duration, Instant},
};

#[path = "remote.rs"]
mod remote;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Starting,
    Running,
    Reconnecting,
    Closing,
    Exited(u32),
    Failed,
    Closed,
}
impl Status {
    pub fn live(self) -> bool {
        matches!(
            self,
            Self::Starting | Self::Running | Self::Reconnecting | Self::Closing
        )
    }
    pub fn label(self) -> String {
        match self {
            Self::Starting => "启动中".into(),
            Self::Running => "运行中".into(),
            Self::Reconnecting => "重连中".into(),
            Self::Closing => "关闭中".into(),
            Self::Exited(code) => format!("退出 {code}"),
            Self::Failed => "启动或连接失败".into(),
            Self::Closed => "已关闭".into(),
        }
    }
}
struct Batch {
    generation: u64,
    bytes: Vec<u8>,
    epoch: Option<u64>,
    ack: Option<Sender<Result<(), Error>>>,
}
const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

struct State {
    last_activity: Instant,
    last_probe: Option<Instant>,
    busy: bool,
    status: Status,
    size: Option<Size>,
    shell: String,
    title: String,
    title_changes: tokio::sync::watch::Sender<()>,
    remote_cwd: Option<String>,
    notice: Option<Error>,
    worker: Option<thread::Thread>,
}
impl State {
    fn update_busy(&mut self, busy: bool) {
        let now = Instant::now();
        self.last_probe = Some(now);
        if self.busy != busy {
            self.busy = busy;
            self.last_activity = now;
        }
    }

    fn set_title(&mut self, title: &str) {
        if self.title != title {
            self.title.clear();
            self.title.push_str(title);
            self.title_changes.send_replace(());
        }
    }
    fn set_shell(&mut self, shell: String) {
        if self.shell != shell {
            self.shell = shell;
            if self.title.trim().is_empty() {
                self.title_changes.send_replace(());
            }
        }
    }
}
pub struct Session {
    pub id: u64,
    pub group: Group,
    target: LaunchTarget,
    resized: tokio::sync::Notify,
    reconnect: tokio::sync::Notify,
    pub grid: Mutex<Option<Emulator>>,
    views: AtomicUsize,
    state: Mutex<State>,
    writes: Sender<Batch>,
    rx: Mutex<Option<Receiver<Batch>>>,
    generation: AtomicU64,
    stop: AtomicBool,
    pending_appearance: Mutex<Option<Arc<Appearance>>>,
    watchers: Mutex<Vec<Sender<()>>>,
}
impl Session {
    pub(super) fn new(id: u64, group: Group, target: LaunchTarget) -> Arc<Self> {
        // A slot includes the entire paste (including both markers); at most 32 * 65548 bytes.
        let (writes, rx) = bounded(32);
        Arc::new(Self {
            id,
            group,
            target,
            resized: Default::default(),
            reconnect: Default::default(),
            grid: Mutex::new(None),
            state: Mutex::new(State {
                status: Status::Starting,
                last_activity: Instant::now(),
                last_probe: None,
                busy: false,
                size: None,
                shell: "Shell".into(),
                title: String::new(),
                title_changes: tokio::sync::watch::Sender::new(()),
                remote_cwd: None,
                notice: None,
                worker: None,
            }),
            writes,
            rx: Mutex::new(Some(rx)),
            generation: AtomicU64::new(0),
            views: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            pending_appearance: Mutex::new(None),
            watchers: Mutex::new(vec![]),
        })
    }
    // Immutable launch directory for routing and reopening. State frames may
    // report a different resolved directory for display.
    pub fn cwd(&self) -> &str {
        match &self.target {
            LaunchTarget::Local { dir } => dir.to_str().unwrap_or_default(),
            LaunchTarget::Remote { cwd, .. } => cwd,
        }
    }
    pub fn display_cwd(&self) -> String {
        if self.is_remote() {
            self.state
                .lock()
                .unwrap()
                .remote_cwd
                .clone()
                .unwrap_or_else(|| self.cwd().to_owned())
        } else {
            crate::ui::chat_view::abbreviate_home(self.cwd())
        }
    }
    pub fn is_remote(&self) -> bool {
        matches!(self.target, LaunchTarget::Remote { .. })
    }
    pub fn instance_id(&self) -> &str {
        &self.group.0
    }
    pub fn instance_label(&self) -> &str {
        match &self.target {
            LaunchTarget::Local { .. } => "本机",
            LaunchTarget::Remote { instance_label, .. } => instance_label,
        }
    }
    pub fn remote_platform(&self) -> Option<&str> {
        match &self.target {
            LaunchTarget::Local { .. } => None,
            LaunchTarget::Remote { platform, .. } => Some(platform),
        }
    }
    pub fn trigger_reconnect(&self) {
        if self.status() == Status::Reconnecting {
            if let LaunchTarget::Remote { api, .. } = &self.target
                && !api.online()
                && let Some(remote) = &api.remote
            {
                remote.retry.notify_one();
            }
            self.reconnect.notify_one();
        }
    }
    pub async fn wait_until_stopped(&self) {
        self.writes.closed().await;
    }
    pub fn attach_view(&self) {
        self.views.fetch_add(1, AcqRel);
    }
    pub fn detach_view(&self) -> bool {
        self.views.fetch_sub(1, AcqRel) == 1
    }
    // Always run off the UI thread. A new attachment may have won the race;
    // check again under the mutex before discarding reconstructible data.
    pub fn release_hidden_viewport(&self) {
        let mut grid = self.grid.lock().unwrap();
        if self.views.load(Acquire) == 0
            && let Some(em) = grid.as_mut()
        {
            em.term.release_viewport();
        }
    }
    pub fn subscribe(&self) -> Receiver<()> {
        let (tx, rx) = bounded(1);
        let mut w = self.watchers.lock().unwrap();
        w.retain(|s| !s.is_closed());
        w.push(tx);
        rx
    }
    fn dirty(&self) {
        self.watchers
            .lock()
            .unwrap()
            .retain(|s| !matches!(s.try_send(()), Err(async_channel::TrySendError::Closed(_))))
    }
    pub fn status(&self) -> Status {
        self.state.lock().unwrap().status
    }
    pub fn name(&self) -> String {
        format!("{} {}", self.state.lock().unwrap().shell, self.id)
    }
    pub fn shell_name(&self) -> String {
        self.state.lock().unwrap().shell.clone()
    }
    pub fn subscribe_title(&self) -> tokio::sync::watch::Receiver<()> {
        self.state.lock().unwrap().title_changes.subscribe()
    }
    pub fn notice(&self) -> Option<Error> {
        self.state.lock().unwrap().notice
    }
    pub fn warn(&self, e: Error) {
        self.state.lock().unwrap().notice = Some(e);
        self.dirty()
    }
    #[cfg(test)]
    pub(super) fn mark_exited_for_test(&self, code: u32) {
        self.state.lock().unwrap().status = Status::Exited(code);
    }
    pub fn clear_notice(&self) {
        if self.state.lock().unwrap().notice.take().is_some() {
            self.dirty()
        }
    }
    pub fn queue_appearance(&self, appearance: &Arc<Appearance>) {
        *self.pending_appearance.lock().unwrap() = Some(appearance.clone());
    }
    // Hidden tabs still answer OSC queries. Consume changes before the next
    // output chunk, without blocking the UI on a busy grid.
    pub fn apply_pending_appearance(&self, em: &mut Emulator) {
        if let Some(style) = self.pending_appearance.lock().unwrap().take() {
            em.set_appearance(&style);
        }
    }
    pub fn has_foreground_job(&self) -> bool {
        let st = self.state.lock().unwrap();
        if !st.status.live() {
            return false;
        }
        if st.status == Status::Starting || st.busy {
            return true;
        }
        drop(st);
        self.mode()
            .is_ok_and(|(m, _)| m.contains(TermMode::ALT_SCREEN))
    }
    pub fn scroll_display(&self, scroll: Scroll) {
        if let Some(e) = self.grid.lock().unwrap().as_mut() {
            e.term.scroll_display(scroll);
            self.dirty()
        }
    }
    pub fn select_all(&self) {
        if let Some(e) = self.grid.lock().unwrap().as_mut() {
            e.term.select(4, 0, 0);
            self.dirty()
        }
    }
    pub fn clear_screen_and_history(&self) {
        let send_ctrl_l = {
            let mut guard = self.grid.lock().unwrap();
            let Some(e) = guard.as_mut() else {
                return;
            };
            let alt = e.term.mode().contains(TermMode::ALT_SCREEN);
            e.term.select(0, 0, 0);
            e.term.scroll_display(Scroll::Bottom);
            if !alt {
                e.feed(b"\x1b[3J\x1b[2J");
            }
            !alt
        };
        self.dirty();
        if send_ctrl_l && self.status() == Status::Running {
            let _ = self.enqueue(Batch {
                generation: self.generation.load(Acquire),
                bytes: vec![0x0c],
                epoch: None,
                ack: None,
            });
        }
    }
    pub fn closed(&self) -> bool {
        self.stop.load(Acquire)
    }
    pub fn finished_closing(&self) -> bool {
        self.status() == Status::Closed
    }
    pub fn mark_activity(&self) {
        self.state.lock().unwrap().last_activity = Instant::now();
    }
    pub(super) fn close_if_idle(&self, now: Instant, visible: bool) -> bool {
        if visible {
            self.mark_activity();
            return false;
        }
        // Same lock order as feed(). Never wait on a decoder on the UI thread.
        let Ok(grid) = self.grid.try_lock() else {
            return false;
        };
        let Some(em) = grid.as_ref() else {
            return false;
        };
        let st = self.state.lock().unwrap();
        if st.status != Status::Running
            || st.busy
            || now.saturating_duration_since(st.last_activity) < IDLE_TIMEOUT
            || st
                .last_probe
                .is_none_or(|at| now.saturating_duration_since(at) > Duration::from_secs(90))
            || em.term.mode().contains(TermMode::ALT_SCREEN)
        {
            return false;
        }
        self.close_locked(st);
        true
    }
    pub fn close(&self) {
        self.close_locked(self.state.lock().unwrap());
    }
    fn close_locked(&self, mut st: std::sync::MutexGuard<'_, State>) {
        self.stop.store(true, Release);
        self.writes.close();
        st.status = if (st.worker.is_some() || (self.is_remote() && st.size.is_some()))
            && st.status.live()
        {
            Status::Closing
        } else {
            Status::Closed
        };
        if let Some(w) = &st.worker {
            w.unpark()
        }
        drop(st);
        self.dirty()
    }
    // Only explicit open registers a session. The first nonempty layout releases its launch latch.
    pub fn resize(self: &Arc<Self>, s: Size) {
        let mut st = self.state.lock().unwrap();
        if s.cols < 2 || s.rows == 0 || st.size == Some(s) || self.closed() || !st.status.live() {
            return;
        }
        let first = st.size.replace(s).is_none();
        if let LaunchTarget::Remote { rt, .. } = &self.target {
            if first {
                rt.spawn(self.clone().run_remote(s));
            } else {
                self.resized.notify_one();
            }
        } else if first {
            let session = self.clone();
            match thread::Builder::new()
                .name("terminal-control".into())
                .spawn(move || session.run(s))
            {
                Ok(h) => st.worker = Some(h.thread().clone()),
                Err(_) => {
                    st.status = Status::Failed;
                    self.dirty()
                }
            }
        } else if let Some(w) = &st.worker {
            w.unpark()
        }
    }
    pub(crate) fn input_grid(&self) -> std::sync::MutexGuard<'_, Option<Emulator>> {
        #[cfg(feature = "timeline-bench")]
        let started = Instant::now();
        let guard = self.grid.lock().unwrap();
        #[cfg(feature = "timeline-bench")]
        crate::ui::chat_view::bench::INPUT_WAIT.with(|total| {
            total.set(total.get() + started.elapsed());
        });
        guard
    }
    pub fn mode(&self) -> Result<(TermMode, u64), Error> {
        let guard = self.input_grid();
        let e = guard.as_ref().ok_or("终端未就绪")?;
        Ok((e.term.mode(), e.epoch))
    }
    pub fn paste_mode(&self, staged: bool) -> Result<(TermMode, u64), Error> {
        let guard = self.grid.lock().unwrap();
        let e = guard.as_ref().ok_or("终端未就绪")?;
        if staged && e.paste_unconfirmed {
            return Err("输出有缺失，等待终端重新启用括号粘贴后再粘入待输入命令");
        }
        Ok((e.term.mode(), e.epoch))
    }
    pub fn title(&self) -> String {
        self.state.lock().unwrap().title.clone()
    }
    pub fn has_selection(&self) -> bool {
        self.grid
            .try_lock()
            .ok()
            .is_some_and(|g| g.as_ref().is_some_and(|e| e.term.has_selection()))
    }
    pub fn selection(&self) -> Option<String> {
        self.grid
            .lock()
            .unwrap()
            .as_ref()?
            .term
            .selection_to_string()
    }
    #[cfg(test)]
    pub(crate) fn queued_inputs(&self) -> usize {
        self.writes.len()
    }
    fn enqueue(&self, b: Batch) -> Result<(), Error> {
        if b.bytes.len() > 65548 {
            return Err("单次输入过大");
        }
        let mut st = self.state.lock().unwrap();
        if st.status != Status::Running {
            return Err("终端未运行");
        }
        self.writes.try_send(b).map_err(|_| "终端输入忙，未写入")?;
        st.last_activity = Instant::now();
        Ok(())
    }
    pub fn input(&self, bytes: Vec<u8>) {
        if self.status() == Status::Reconnecting {
            return;
        }
        if let Err(e) = self.enqueue(Batch {
            generation: self.generation.load(Acquire),
            bytes,
            epoch: None,
            ack: None,
        }) {
            self.warn(e)
        } else {
            self.bottom()
        }
    }
    fn bottom(&self) {
        if let Some(e) = self.input_grid().as_mut() {
            e.term.select(0, 0, 0);
            e.term.scroll_display(Scroll::Bottom)
        }
        self.dirty()
    }
    pub fn submit(&self, bytes: Vec<u8>, epoch: u64) -> Result<Receiver<Result<(), Error>>, Error> {
        let (tx, rx) = bounded(1);
        self.enqueue(Batch {
            generation: self.generation.load(Acquire),
            bytes,
            epoch: Some(epoch),
            ack: Some(tx),
        })?;
        self.bottom();
        Ok(rx)
    }
    fn parse(&self, bytes: &[u8]) {
        if let Some(reply) = self.feed(bytes) {
            self.finish_output(reply);
        }
    }
    fn feed(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        let mut guard = self.grid.lock().unwrap();
        let e = guard.as_mut()?;
        if bytes.is_empty() && !e.sync_due() {
            return None;
        }
        self.apply_pending_appearance(e);
        let reply = e.feed(bytes);
        // A tab must keep its last title while the next image is decoded under the grid lock.
        let mut st = self.state.lock().unwrap();
        if !bytes.is_empty() {
            st.last_activity = Instant::now();
        }
        st.set_title(&e.title);
        Some(reply)
    }
    pub fn finish_output(&self, reply: Vec<u8>) {
        if !reply.is_empty()
            && self
                .enqueue(Batch {
                    generation: self.generation.load(Acquire),
                    bytes: reply,
                    epoch: None,
                    ack: None,
                })
                .is_err()
            && !self.closed()
        {
            self.warn("终端忙，协议应答未送达")
        }
        self.dirty()
    }
    fn run(self: Arc<Self>, s: Size) {
        let result = self.drive(s);
        self.writes.close();
        let mut st = self.state.lock().unwrap();
        st.worker = None;
        st.status = if self.closed() {
            Status::Closed
        } else {
            match result {
                Ok(code) => Status::Exited(code),
                Err(_) => Status::Failed,
            }
        };
        drop(st);
        if self.closed() {
            self.grid.lock().unwrap().take();
        }
        self.dirty()
    }
    fn drive(self: &Arc<Self>, s: Size) -> anyhow::Result<u32> {
        let LaunchTarget::Local { dir } = &self.target else {
            unreachable!()
        };
        #[cfg(test)]
        let exe = std::env::current_exe()?;
        #[cfg(test)]
        let args: &[&str] = &[
            "--exact",
            "terminal::pty::tests::fixture",
            "--ignored",
            "--nocapture",
        ];
        #[cfg(all(not(test), not(all(target_os = "macos", feature = "timeline-bench"))))]
        let exe = super::shell::executable()?;
        #[cfg(not(test))]
        let args: &[&str] = if cfg!(windows) {
            &["-NoLogo"]
        } else {
            &["-il"]
        };
        #[cfg(all(not(test), target_os = "macos", feature = "timeline-bench"))]
        let id = self.id.to_string();
        #[cfg(all(not(test), target_os = "macos", feature = "timeline-bench"))]
        let (exe, args): (_, &[&str]) = if crate::terminal_lab::active() {
            anyhow::ensure!(dir.starts_with(crate::terminal_lab::home()));
            (
                std::env::current_exe()?,
                &["--timeline-bench", "--pty-child", &id],
            )
        } else {
            (super::shell::executable()?, args)
        };
        anyhow::ensure!(!self.closed());
        let em = Emulator::try_new(s).map_err(|error| {
            self.warn(error);
            anyhow::anyhow!(error)
        })?;
        let Pipes {
            mut process,
            mut reader,
            mut writer,
        } = pty::spawn(dir, &exe, args, s)?;
        *self.grid.lock().unwrap() = Some(em);
        {
            let mut st = self.state.lock().unwrap();
            anyhow::ensure!(!self.closed());
            st.status = Status::Running;
            st.last_activity = Instant::now();
            st.set_shell(
                exe.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        self.dirty();
        let rx = self.rx.lock().unwrap().take().unwrap();
        let this = self.clone();
        let read = thread::Builder::new()
            .name("terminal-read".into())
            .spawn(move || {
                let mut bytes = [0; 8192];
                loop {
                    match reader.read(&mut bytes) {
                        Ok(0) => break,
                        Ok(n) => {
                            // Keep draining the master during shutdown. On macOS
                            // the session leader can wait for pending output to
                            // drain before waitpid reports its exit.
                            if !cfg!(unix) || !this.closed() {
                                this.parse(&bytes[..n]);
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }
            })?;
        let this = self.clone();
        let write = thread::Builder::new()
            .name("terminal-write".into())
            .spawn(move || {
                while let Ok(b) = rx.recv_blocking() {
                    let res = if this.closed()
                        || this.writes.is_closed()
                        || this.status() != Status::Running
                    {
                        Err("终端已关闭")
                    } else if b.epoch.is_some_and(|v| this.mode().map(|m| m.1) != Ok(v)) {
                        Err("终端模式已变化，未粘入")
                    } else {
                        writer
                            .write_all(&b.bytes)
                            .map_err(|_| "写入失败，可能已输入部分内容，请检查终端")
                    };
                    if let Some(tx) = b.ack {
                        let _ = tx.try_send(res);
                    }
                    if let Err(e) = res {
                        this.warn(e);
                        if this.closed() {
                            break;
                        }
                    }
                }
            })?;
        let mut last = s;
        let mut closing = None;
        let code = loop {
            if self.closed() {
                let since = closing.get_or_insert_with(Instant::now);
                process.terminate(since.elapsed() > Duration::from_millis(700));
            }
            if let Some(code) = process.poll()? {
                self.state.lock().unwrap().busy = false;
                break code;
            }
            let busy = process.has_foreground_job();
            let size = {
                let mut st = self.state.lock().unwrap();
                st.update_busy(busy);
                st.size.unwrap()
            };
            if size != last {
                last = size;
                if process.resize(size.into()).is_ok() {
                    self.grid.lock().unwrap().as_mut().unwrap().resize(size);
                    self.dirty()
                } else {
                    self.warn("终端调整大小失败")
                }
            }
            self.parse(&[]);
            thread::park_timeout(Duration::from_millis(if self.closed() { 20 } else { 100 }));
        };
        self.writes.close();
        drop(process);
        let start = Instant::now();
        while !(read.is_finished() && write.is_finished())
            && start.elapsed() < Duration::from_millis(500)
        {
            thread::sleep(Duration::from_millis(5))
        }
        if !read.is_finished() || !write.is_finished() {
            self.warn("终端流尚未完全关闭");
            anyhow::bail!("PTY stream shutdown timed out")
        }
        anyhow::ensure!(read.join().is_ok() && write.join().is_ok());
        Ok(code)
    }
}

#[cfg(feature = "timeline-bench")]
impl Session {
    pub fn fixture_images(&self) {
        assert!(self.rx.lock().unwrap().is_some());
        let png = super::graphics::test_frame();
        for _ in 0..1000 {
            for chunk in png.chunks(8192) {
                self.parse(chunk);
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
    pub fn fixture_hidden_output(&self) {
        assert!(self.rx.lock().unwrap().is_some());
        self.parse(b"\x1b[2;1HHIDDEN-TAIL");
    }
    pub fn fixture_burst(&self) {
        assert!(self.rx.lock().unwrap().is_some());
        self.parse(b"\x1b_Ga=d,d=I,i=49376,q=2;\x1b\\");
        let block = "\x1b[36m可见输出\x1b[0m\r\n".repeat(100);
        for i in 0..1000 {
            self.parse(block.as_bytes());
            if i % 20 == 0 {
                thread::sleep(Duration::from_millis(3));
            }
        }
        self.parse(b"END-OF-BURST");
        let grid = self.grid.lock().unwrap();
        let term = &grid.as_ref().unwrap().term;
        assert_eq!(term.history_size(), 5000);
        assert!(
            term.snapshot()
                .cells()
                .map(|c| c.c)
                .collect::<String>()
                .contains("END-OF-BURST")
        );
    }
    pub fn fixture(&self) {
        let size = Size {
            cols: 96,
            rows: 20,
            width: 8,
            height: 16,
        };
        let mut e = Emulator::new(size);
        for chunk in super::graphics::test_frame().chunks(8192) {
            assert!(e.feed(chunk).is_empty());
        }
        assert!(e.picture().is_some());
        e.feed(b"\x1b[HREADY\x1b[?2004h");
        *self.grid.lock().unwrap() = Some(e);
        let mut st = self.state.lock().unwrap();
        assert!(st.worker.is_none());
        st.size = Some(size);
        st.status = Status::Running;
    }
    pub fn take_fixture_input(&self) -> Option<Vec<u8>> {
        let b = self.rx.lock().unwrap().as_ref()?.try_recv().ok()?;
        if let Some(ack) = b.ack {
            ack.try_send(Ok(())).unwrap()
        }
        Some(b.bytes)
    }
}

#[test]
fn idle_reaping_requires_continuous_background_inactivity() {
    let mut manager = super::Manager::default();
    let group = Group("test".into(), "/".into());
    let other = manager.open(group.clone(), "/".into()).unwrap();
    let s = manager.open(group.clone(), "/".into()).unwrap();
    *s.grid.lock().unwrap() = Some(Emulator::new(super::emulator::TEST_SIZE));
    let now = Instant::now();
    let old = now - IDLE_TIMEOUT;
    {
        let mut st = s.state.lock().unwrap();
        st.last_activity = old;
        st.update_busy(false);
    }
    assert!(!manager.close_idle(&[])); // starting
    s.state.lock().unwrap().status = Status::Running;
    assert!(!s.close_if_idle(now - Duration::from_millis(1), false));
    assert!(!manager.close_idle(&[s.id]));
    assert!(!manager.close_idle(&[]));

    s.state.lock().unwrap().last_activity = old;
    s.input(vec![b'x']);
    assert!(!manager.close_idle(&[]));
    s.state.lock().unwrap().last_activity = old;
    s.parse(b"output");
    assert!(!manager.close_idle(&[]));
    s.parse(b"\x1b[?1049h");
    s.state.lock().unwrap().last_activity = old;
    assert!(!manager.close_idle(&[]));
    s.parse(b"\x1b[?1049l");

    {
        let mut st = s.state.lock().unwrap();
        st.update_busy(true);
        st.last_activity = old;
    }
    assert!(!manager.close_idle(&[]));
    s.state.lock().unwrap().update_busy(false);
    assert!(!manager.close_idle(&[]));
    {
        let mut st = s.state.lock().unwrap();
        st.last_activity = old;
        st.last_probe = Some(old);
    }
    assert!(!manager.close_idle(&[]));
    s.state.lock().unwrap().update_busy(false);
    s.parse(&[]); // periodic parser maintenance is not output
    assert!(manager.close_idle(&[]));
    assert!(s.finished_closing() && manager.get(s.id).is_none());
    assert_eq!(manager.active(&group).unwrap().id, other.id);
}

#[test]
fn tab_title_survives_busy_grid_and_tracks_explicit_osc_changes() {
    let s = Session::new(
        1,
        Group("x".into(), "/".into()),
        LaunchTarget::Local { dir: "/".into() },
    );
    *s.grid.lock().unwrap() = Some(Emulator::new(super::emulator::TEST_SIZE));
    let mut changes = s.subscribe_title();
    s.state.lock().unwrap().set_shell("zsh".into());
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    assert_eq!(s.shell_name(), "zsh");
    s.parse(b"\x1b]2;Codex\x07");
    assert_eq!(s.title(), "Codex");
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    s.parse(b"\x1b]2;Codex\x07");
    for chunk in super::graphics::test_frame().chunks(8192) {
        s.parse(chunk);
        // Simulate rendering the tab while the PTY reader owns the grid.
        let _busy = s.grid.lock().unwrap();
        assert_eq!(s.title(), "Codex");
    }
    s.parse(b"\x1b]0;Next");
    assert_eq!(s.title(), "Codex");
    assert!(!changes.has_changed().unwrap());
    s.parse(b"\x1b\\");
    assert_eq!(s.title(), "Next");
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    s.parse(b"\x1b]2;\x07");
    assert!(s.title().is_empty());
    assert!(changes.has_changed().unwrap());
}

#[cfg(test)]
fn wait_for_grid(s: &Session, marker: &str) -> String {
    let start = Instant::now();
    loop {
        if let Some(e) = s.grid.lock().unwrap().as_ref() {
            let text = e.term.snapshot().cells().map(|c| c.c).collect::<String>();
            if text.contains(marker) {
                return text;
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(40) && s.status().live(),
            "missing {marker} ({})",
            s.status().label()
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_system_tui_and_repl() {
    let dir = std::env::temp_dir().join(format!("tuka 终端 tui {}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let file = dir.join("sample.txt");
    std::fs::write(
        &file,
        format!("FIRST-ROW\n{}LAST-ROW\n", "body\n".repeat(80)),
    )
    .unwrap();
    let mut manager = super::Manager::default();
    for name in ["vim", "less", "bc"] {
        let group = Group("fixture".into(), name.into());
        let s = manager.open(group, dir.clone()).unwrap();
        s.resize(super::emulator::TEST_SIZE);
        wait_for_grid(&s, "READY");
        s.input(format!("{name}\r").into_bytes());
        if name == "bc" {
            s.input(b"123*456\r".to_vec());
            wait_for_grid(&s, "56088");
            s.input(b"quit\r".to_vec());
        } else {
            wait_for_grid(&s, "FIRST-ROW");
            assert!(s.mode().unwrap().0.contains(TermMode::ALT_SCREEN), "{name}");
            s.input(b"G".to_vec());
            wait_for_grid(&s, "LAST-ROW");
            s.input(if name == "vim" {
                b":q!\r".to_vec()
            } else {
                b"q".to_vec()
            });
        }
        let start = Instant::now();
        while s.status().live() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "{name} did not exit"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            s.status() == Status::Exited(0),
            "{name}: {}",
            s.status().label()
        );
        assert!(!s.mode().unwrap().0.contains(TermMode::ALT_SCREEN));
        manager.close(s.id);
    }
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn close_reaps_hup_ignoring_foreground_job() {
    let dir = std::env::temp_dir().join(format!("tuka 终端 fg {}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let mut manager = super::Manager::default();
    let group = Group("fixture".into(), "foreground".into());
    let s = manager.open(group, dir.canonicalize().unwrap()).unwrap();
    s.resize(super::emulator::TEST_SIZE);
    wait_for_grid(&s, "READY");
    s.input(b"foreground\r".to_vec());
    let text = wait_for_grid(&s, "END");
    let (pid, _) = text.split_once("FG").unwrap().1.split_once("END").unwrap();
    let pid: i32 = pid.parse().unwrap();
    assert!(pid > 1);
    assert_eq!(unsafe { libc::getpgid(pid) }, pid);
    let start = Instant::now();
    manager.close(s.id);
    loop {
        if s.finished_closing() && unsafe { libc::kill(pid, 0) } == -1 {
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "foreground job survived close"
        );
        thread::sleep(Duration::from_millis(10));
    }
    manager.reap();
    assert!(manager.tabs.is_empty());
    assert_eq!(s.notice(), None);
    std::fs::remove_dir(dir).unwrap();
}

#[test]
#[ignore]
fn terminal_idle_population() {
    let dir = std::env::temp_dir().join(format!("tuka 终端 idle {}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let mut manager = super::Manager::default();
    let group = Group("fixture".into(), "idle".into());
    let mut sessions = Vec::new();
    for count in [1, 4, 16] {
        while sessions.len() < count {
            let session = manager.open(group.clone(), dir.clone()).unwrap();
            session.resize(super::emulator::TEST_SIZE);
            sessions.push(session);
        }
        for session in &sessions {
            wait_for_grid(session, "READY");
            session.release_hidden_viewport();
        }
        println!("terminal-idle: live={count}");
        thread::sleep(Duration::from_secs(4));
        assert!(sessions.iter().all(|s| s.status() == Status::Running));
    }
    for session in &sessions {
        manager.close(session.id);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while sessions.iter().any(|s| !s.finished_closing()) {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    manager.reap();
    assert!(manager.tabs.is_empty());
    drop(sessions);
    println!("terminal-idle: live=0");
    thread::sleep(Duration::from_secs(2));
    std::fs::remove_dir(dir).unwrap();
}

#[test]
#[ignore]
fn terminal_native_stress() {
    let dir = std::env::temp_dir().join(format!("tuka 终端 stress {}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let mut manager = super::Manager::default();
    let group = Group("fixture".into(), "stress".into());
    let mut us = Vec::new();
    for i in 0..100 {
        let s = manager.open(group.clone(), dir.clone()).unwrap();
        let rx = s.subscribe();
        s.resize(super::emulator::TEST_SIZE);
        wait_for_grid(&s, "READY");
        drop(rx);
        if i == 0 {
            let start = Instant::now();
            s.input(b"stress\r".to_vec());
            wait_for_grid(&s, "STRESS-END");
            let e = s.grid.lock().unwrap();
            let history = e.as_ref().unwrap().term.history_size();
            assert_eq!(history, 5000);
            println!(
                "terminal: 100000 lines {:?}, history={history}",
                start.elapsed()
            );
        }
        assert!(s.watchers.lock().unwrap().iter().all(|w| w.is_closed()));
        let rx = s.subscribe();
        let start = Instant::now();
        s.input(b"ping\r".to_vec());
        wait_for_grid(&s, "ACK");
        if i < 30 {
            us.push(start.elapsed().as_micros());
        }
        assert_eq!(rx.len(), 1);
        drop(rx);
        if i % 2 == 0 {
            s.input(b"exit\r".to_vec());
            wait_for_grid(&s, "TAIL");
        } else {
            s.input(vec![3]);
        }
        manager.close(s.id);
        let start = Instant::now();
        while !s.finished_closing() {
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "close exceeded 3s"
            );
            thread::sleep(Duration::from_millis(10));
        }
        manager.reap();
        assert!(manager.tabs.is_empty());
    }
    us.sort();
    println!(
        "terminal: 30 sessions, echo p50={}us p95={}us",
        us[14], us[28]
    );
    std::fs::remove_dir(dir).unwrap();
    println!("terminal-lifecycle: sessions=100 remaining=0");
    #[cfg(feature = "timeline-bench")]
    {
        terminal_snapshot_profile();
        terminal_contention_profile();
    }
}

#[test]
fn bounded_writes_late_resize_and_final_wake() {
    let s = Session::new(
        1,
        Group("instance".into(), "group".into()),
        LaunchTarget::Local {
            dir: "fixture".into(),
        },
    );
    let wakes = s.subscribe();
    assert!(s.submit(vec![0], 0).is_err());
    s.state.lock().unwrap().status = Status::Running;
    for _ in 0..32 {
        assert!(s.submit(vec![0; 65548], 0).is_ok());
    }
    assert!(s.submit(vec![1], 0).is_err());
    assert_eq!(wakes.len(), 1);
    wakes.try_recv().unwrap();
    s.close();
    s.close();
    s.resize(super::emulator::TEST_SIZE);
    assert!(s.finished_closing());
    assert!(s.state.lock().unwrap().worker.is_none());
    assert!(s.grid.lock().unwrap().is_none());
    assert_eq!(wakes.len(), 1);
}

#[cfg(target_os = "macos")]
#[test]
fn blocked_writer_exit_and_reopen() {
    let dir = std::env::temp_dir().join(format!("tuka 终端 blocked {}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let mut m = super::Manager::default();
    let group = Group("A".into(), dir.to_str().unwrap().into());
    let s = m.open(group.clone(), dir.clone()).unwrap();
    s.resize(super::emulator::TEST_SIZE);
    wait_for_grid(&s, "READY");
    let (mode, old) = s.mode().unwrap();
    s.input(b"toggle\r".to_vec());
    wait_for_grid(&s, "TOGGLED");
    let (new, epoch) = s.mode().unwrap();
    assert_eq!(mode, new);
    assert_ne!(epoch, old);
    let ack = s.submit(b"stale".to_vec(), old).unwrap();
    assert_eq!(ack.recv_blocking().unwrap(), Err("终端模式已变化，未粘入"));
    s.input(b"block\r".to_vec());
    wait_for_grid(&s, "BLOCKED");
    let mut pending = vec![];
    for _ in 0..40 {
        match s.submit(vec![b'x'; 65536], epoch) {
            Ok(rx) => pending.push(rx),
            Err(e) => {
                assert_eq!(e, "终端输入忙，未写入");
                break;
            }
        }
    }
    assert!((32..=33).contains(&pending.len()));
    let deadline = Instant::now() + Duration::from_secs(3);
    while s.status().live() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(s.status() == Status::Exited(0));
    assert!(
        pending
            .iter()
            .all(|rx| !matches!(rx.try_recv(), Ok(Ok(()))))
    );
    assert!(s.notice().is_some());
    // An exited tab leaves the entire instance quota available in the same workspace.
    for _ in 0..super::MAX_LIVE_TABS {
        m.open(group.clone(), dir.clone()).unwrap();
    }
    assert!(m.open(group.clone(), dir.clone()).is_err());
    // Closing one live tab frees a live slot for reopening in `group`.
    let live_id = m
        .tabs
        .iter()
        .find(|t| t.id != s.id && t.status().live())
        .unwrap()
        .id;
    m.close(live_id);
    m.close(s.id);
    let fresh = m.open(group, dir.clone()).unwrap();
    fresh.resize(super::emulator::TEST_SIZE);
    wait_for_grid(&fresh, "READY");
    fresh.input(b"ping\r".to_vec());
    wait_for_grid(&fresh, "ACK");
    assert_ne!(fresh.id, s.id);
    // Positive control: the fixture really observes terminated lines. Leave the
    // second copy in the line discipline, where a spurious CR would release it.
    fresh.input(b"sentinel\r".to_vec());
    wait_for_grid(&fresh, "FIRED");
    let marker = dir.join("sentinel-fired");
    std::fs::remove_file(&marker).unwrap();
    let (_, epoch) = fresh.mode().unwrap();
    fresh
        .submit(b"sentinel".to_vec(), epoch)
        .unwrap()
        .recv_blocking()
        .unwrap()
        .unwrap();
    m.shutdown();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !fresh.finished_closing() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!marker.exists(), "close delivered an unfinished line");
    std::fs::remove_dir(dir).unwrap();
}

// Separately runnable without a display. Never substitute these timings for input-to-paint.
#[cfg(feature = "timeline-bench")]
#[test]
#[ignore]
fn terminal_snapshot_profile() {
    use super::emulator::TEST_SIZE;
    use std::hint::black_box;
    for (cols, rows) in [(96, 20), (200, 60)] {
        let mut e = Emulator::new(Size {
            cols,
            rows,
            ..TEST_SIZE
        });
        e.feed(
            b"\x1b[36mconsole output\x1b[0m\r\n"
                .repeat(rows as usize - 1)
                .as_slice(),
        );
        for case in ["edit", "cursor", "idle"] {
            let mut times = Vec::with_capacity(1000);
            let mut converted = 0;
            for i in 0..1050 {
                match case {
                    "edit" => {
                        e.feed(if i % 2 == 0 {
                            b"\x1b[2;5HA"
                        } else {
                            b"\x1b[2;5HB"
                        });
                    }
                    "cursor" => {
                        e.feed(if i % 2 == 0 {
                            b"\x1b[3;2H"
                        } else {
                            b"\x1b[3;3H"
                        });
                    }
                    _ => (),
                }
                let start = Instant::now();
                let screen = black_box(e.term.snapshot());
                let elapsed = start.elapsed().as_nanos();
                if i >= 50 {
                    times.push(elapsed);
                    converted += screen.converted;
                }
            }
            times.sort_unstable();
            println!(
                "terminal-profile: {cols}x{rows} {case} n={} ns={}/{}/{} converted={converted}",
                times.len(),
                times[499],
                times[949],
                times[989]
            );
        }
    }
}

#[cfg(feature = "timeline-bench")]
#[test]
#[ignore]
fn terminal_contention_profile() {
    // Same mutex as mode()/encode_key(), independent of GPUI scheduling.
    let s = Session::new(
        1,
        Group("probe".into(), "/".into()),
        LaunchTarget::Local { dir: "/".into() },
    );
    s.fixture();
    let producer = s.clone();
    let worker = thread::spawn(move || producer.fixture_images());
    let mut waits = Vec::new();
    while !worker.is_finished() {
        let start = Instant::now();
        let grid = s.grid.lock().unwrap();
        waits.push(start.elapsed().as_micros());
        std::hint::black_box(grid.as_ref().unwrap().term.mode());
        drop(grid);
        thread::sleep(Duration::from_micros(500));
    }
    worker.join().unwrap();
    waits.sort_unstable();
    let n = waits.len();
    println!(
        "terminal-contention: images=1000 n={n} wait_us={}/{}/{}",
        waits[n / 2],
        waits[95 * n / 100],
        waits[99 * n / 100]
    );
}

#[test]
fn terminal_hidden_release_preserves_output_and_skips_reattached_views() {
    let s = Session::new(
        1,
        Group("test".into(), "group".into()),
        LaunchTarget::Local { dir: ".".into() },
    );
    *s.grid.lock().unwrap() = Some(Emulator::new(super::emulator::TEST_SIZE));
    let snapshot = || s.grid.lock().unwrap().as_ref().unwrap().term.snapshot();
    s.attach_view();
    s.attach_view();
    let frame = snapshot();
    assert!(!s.detach_view());
    assert!(s.detach_view());
    s.attach_view();
    s.release_hidden_viewport();
    assert_eq!(snapshot().converted, 0);
    assert!(s.detach_view());
    s.release_hidden_viewport();
    s.parse(b"tail");
    s.attach_view();
    let restored = snapshot();
    assert_eq!(restored.converted, frame.converted);
    assert_eq!(restored.rows[0][0].c, 't');
    assert!(s.detach_view());
}
