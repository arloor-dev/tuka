use super::*;
use crate::state::session_runs::Snapshot;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Receipt {
    pub session_id: String,
    pub state: String,
    #[serde(default)]
    pub session_ready: bool,
    #[serde(default)]
    pub run_id: String,
}
pub(crate) fn operation() -> String {
    format!("{:032x}", rand::random::<u128>())
}
pub(super) fn issued() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
#[derive(Debug)]
pub(crate) struct RunRpcError {
    pub status: reqwest::StatusCode,
    pub error: ErrorView,
}

impl std::fmt::Display for RunRpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.error.message.is_empty() {
            write!(f, "HTTP {} {}", self.status, self.error.code)
        } else {
            f.write_str(&self.error.message)
        }
    }
}
impl std::error::Error for RunRpcError {}

pub(crate) fn rejected(err: &anyhow::Error) -> bool {
    err.downcast_ref::<RunRpcError>()
        .is_some_and(|e| e.status.is_client_error())
}

#[derive(Default)]
pub(super) struct StreamState<'a> {
    pub binding: Option<(&'a str, &'a str)>,
    cursor: u64,
    committed: bool,
}

impl StreamState<'_> {
    pub(super) async fn dispatch(
        &mut self,
        name: &str,
        data: &str,
        tx: &async_channel::Sender<RunStreamMessage>,
    ) -> Result<bool> {
        use RunStreamMessage::*;
        let msg = match name {
            "session" => {
                // The submission receipt already announced this session. A read-only
                // subscription must never replace the title or model with empty data.
                if let Some((boot, id)) = self.binding {
                    let frame: Value = serde_json::from_str(data)?;
                    if frame["bootId"] != boot || frame["runId"] != id {
                        tx.send(Reset(id.into())).await?;
                        return Ok(true);
                    }
                    return Ok(false);
                }
                Session(serde_json::from_str(data)?)
            }
            "input_committed" => {
                let frame: Value = serde_json::from_str(data)?;
                if self.committed || !frame["eventId"].is_string() {
                    return Ok(false);
                }
                self.committed = true;
                InputCommitted
            }
            "event" => {
                self.cursor += 1;
                Event(serde_json::from_str(data)?)
            }
            "cursor" => {
                let raw: Value = serde_json::from_str(data)?;
                let page: RunEventsResponse = serde_json::from_value(raw.clone())?;
                self.cursor = page.next_cursor;
                let has_continuation = raw.get("pendingQuestion").is_some()
                    || raw.get("earlyToolResults").is_some()
                    || raw.get("pendingSteers").is_some();
                if !has_continuation {
                    return Ok(false);
                }
                Continuation(Box::new(page))
            }
            "reset" => {
                let page: RunEventsResponse = serde_json::from_str(data)?;
                Reset(page.run_id)
            }
            "done" | "error" if self.binding.is_some() => {
                let page: RunEventsResponse = serde_json::from_str(data)?;
                if page.reset_required {
                    Reset(page.run_id)
                } else {
                    let frame: Value = serde_json::from_str(data)?;
                    let status = frame["status"].as_str().unwrap_or_default();
                    let error = if name == "error" || failed(status) {
                        let mut e: ErrorView = serde_json::from_value(frame.clone())?;
                        if e.code.is_empty() {
                            e.code = status.into();
                        }
                        if e.message.is_empty() {
                            e.message = format!("运行未正常完成（{}）", e.code);
                        }
                        Some(e)
                    } else {
                        page.error.clone()
                    };
                    if !page.early_tool_results.is_empty()
                        || page.pending_question.is_some()
                        || !page.pending_steers.is_empty()
                    {
                        tx.send(Continuation(Box::new(page))).await?;
                    }
                    error.map_or(Done, Error)
                }
            }
            "done" => Done,
            "error" => Error(serde_json::from_str(data)?),
            _ => return Ok(false),
        };
        let terminal = matches!(msg, Done | Error(_) | Reset(_));
        tx.send(msg).await?;
        Ok(terminal)
    }
}

fn failed(state: &str) -> bool {
    matches!(state, "error" | "failed" | "blocked" | "needs_review")
}

impl ApiClient {
    pub fn shared_runs(&self) -> bool {
        if self.remote.is_some() {
            return self.caps().features.get("sessionRunsV1") == Some(&true);
        }
        self.local_async
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|v| v.3)
    }
    pub fn shared_identity(&self) -> (String, String) {
        if self.remote.is_some() {
            let c = self.caps();
            return (c.instance_id, c.boot_id);
        }
        self.local_async
            .read()
            .unwrap()
            .as_ref()
            .map(|v| (v.4.clone(), v.5.clone()))
            .unwrap_or_default()
    }
    async fn runs_rpc<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let mut req = self
            .request(method, &format!("/api/chat/{path}"))
            .await?
            .timeout(SESSION_RPC_TIMEOUT);
        if let Some(data) = body {
            req = req.json(&data)
        }
        let response = req.send().await?;
        let status = response.status();
        if !status.is_success() {
            let error = response.json::<ErrorView>().await.unwrap_or_default();
            return Err(RunRpcError { status, error }.into());
        }
        Self::check_json(response, None).await
    }
    pub async fn run_state(&self, sid: &str) -> Result<Snapshot> {
        self.runs_rpc(&format!("sessions/{}/run-state", url_encode(sid)), None)
            .await
    }
    pub async fn pending_sessions(&self) -> Result<Vec<Snapshot>> {
        self.runs_rpc("pending-sessions", None).await
    }
    pub async fn run_action(&self, sid: &str, mut body: Value) -> Result<()> {
        if body["operationId"].is_null() {
            body["operationId"] = json!(operation());
        }
        body["issuedAt"] = json!(issued());
        let _: Value = self
            .runs_rpc(
                &format!("sessions/{}/queue-actions", url_encode(sid)),
                Some(body),
            )
            .await?;
        Ok(())
    }
    pub async fn cancel_operation(&self, id: &str) -> Result<()> {
        let _: Value = self
            .runs_rpc(
                &format!("operations/{id}/cancel"),
                Some(json!({"operationId":operation(),"issuedAt":issued()})),
            )
            .await?;
        Ok(())
    }
    pub(crate) async fn operation_receipt(&self, id: &str) -> Result<Receipt> {
        self.runs_rpc(&format!("operations/{id}"), None).await
    }
    pub(crate) async fn submit_shared(
        &self,
        req: &RunSSERequest,
        id: &str,
        epoch: u64,
    ) -> Result<Receipt> {
        let mut body = serde_json::to_value(req)?;
        body["operationId"] = json!(id);
        body["issuedAt"] = json!(issued());
        body["historyEpoch"] = json!(epoch);
        body["asyncTasksV1"] = json!(self.async_enabled().await);
        match self.runs_rpc("submissions", Some(body)).await {
            Ok(r) => Ok(r),
            Err(e) if rejected(&e) => Err(e),
            Err(e) => self.operation_receipt(id).await.map_err(|_| e),
        }
    }
    pub async fn attempt_events(
        &self,
        sid: &str,
        boot: &str,
        id: &str,
        cursor: u64,
    ) -> Result<RunEventsResponse> {
        self.runs_rpc(
            &format!(
                "sessions/{}/run_events?bootId={}&runId={}&cursor={cursor}",
                url_encode(sid),
                url_encode(boot),
                url_encode(id)
            ),
            None,
        )
        .await
    }
    // Used for the first message of a new conversation. The command is sent
    // exactly once; everything after its receipt is read-only.
    pub(crate) async fn read_shared(
        &self,
        req: RunSSERequest,
        tx: async_channel::Sender<RunStreamMessage>,
        op: String,
    ) -> Result<()> {
        let target = (self.generation(), self.shared_identity());
        let epoch = if let Some(sid) = &req.session_id {
            self.run_state(sid).await?.history_epoch
        } else {
            0
        };
        let mut receipt = match self.submit_shared(&req, &op, epoch).await {
            Err(e) if rejected(&e) => {
                let mut error = e.downcast_ref::<RunRpcError>().unwrap().error.clone();
                if error.message.is_empty() {
                    error.message = e.to_string();
                }
                if error.code.is_empty() {
                    error.code = "rejected".into();
                }
                tx.send(RunStreamMessage::Error(error)).await?;
                return Ok(());
            }
            other => other?,
        };
        let mut announced = false;
        loop {
            if tx.is_closed() || target != (self.generation(), self.shared_identity()) {
                return Ok(());
            }
            let sid = &receipt.session_id;
            if !announced && receipt.session_ready {
                tx.send(RunStreamMessage::Session(SessionSSEEvent {
                    session_id: sid.clone(),
                    title: String::new(),
                    model: req.model.clone().unwrap_or_default(),
                    is_new: req.session_id.is_none(),
                }))
                .await?;
                announced = true;
            }
            let state = receipt.state.as_str();
            if failed(state) {
                tx.send(RunStreamMessage::Error(ErrorView {
                    code: state.into(),
                    message: "运行未完成，请核对共享队列和会话历史".into(),
                    ..Default::default()
                }))
                .await?;
                return Ok(());
            }
            if announced && !receipt.run_id.is_empty() && !matches!(state, "queued" | "editing") {
                return self
                    .stream_run_events(sid, &target.1.1, &receipt.run_id, 0, tx)
                    .await;
            }
            if matches!(
                state,
                "completed" | "cancelled" | "waiting_for_user" | "rolled_back" | "deleted"
            ) {
                let msg = if announced {
                    RunStreamMessage::Done
                } else {
                    RunStreamMessage::Error(ErrorView {
                        code: state.into(),
                        message: "新会话未创建，请核对提交结果".into(),
                        ..Default::default()
                    })
                };
                tx.send(msg).await?;
                return Ok(());
            }
            tokio::select! {
                _ = tx.closed() => return Ok(()),
                _ = tokio::time::sleep(Duration::from_millis(150)) => {}
            }
            receipt = self.operation_receipt(&op).await?;
        }
    }

    pub(crate) async fn stream_run_events(
        &self,
        sid: &str,
        boot: &str,
        id: &str,
        cursor: u64,
        tx: async_channel::Sender<RunStreamMessage>,
    ) -> Result<()> {
        let generation = self.generation();
        let mut state = StreamState {
            binding: Some((boot, id)),
            cursor,
            ..Default::default()
        };
        let path = format!(
            "sessions/{}/run-stream?bootId={}&runId={}",
            url_encode(sid),
            url_encode(boot),
            url_encode(id)
        );
        let mut failures = 0;
        loop {
            anyhow::ensure!(
                generation == self.generation() && self.shared_identity().1 == boot,
                "服务连接已变更"
            );
            let cursor_before = state.cursor;
            let request = self
                .request(
                    Method::GET,
                    &format!("/api/chat/{path}&cursor={cursor_before}"),
                )
                .await?;
            let result = async {
                let response = tokio::time::timeout(
                    SESSION_RPC_TIMEOUT,
                    request.header("Accept", "text/event-stream").send(),
                )
                .await??;
                if matches!(response.status().as_u16(), 404 | 405 | 501) {
                    return self
                        .bound_events(sid, Some((boot, id)), state.cursor, &tx)
                        .await;
                }
                self.consume_run_sse(
                    response.error_for_status()?,
                    generation,
                    tx.clone(),
                    &mut state,
                )
                .await
            };
            let result = tokio::select! {
                _ = tx.closed() => return Ok(()),
                r = result => r,
            };
            if state.cursor > cursor_before {
                failures = 0;
            }
            if result.is_ok() || failures >= 3 {
                return result;
            }
            failures += 1;
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    }

    pub(crate) async fn bound_events(
        &self,
        sid: &str,
        binding: Option<(&str, &str)>,
        mut cursor: u64,
        tx: &async_channel::Sender<RunStreamMessage>,
    ) -> Result<()> {
        let mut failures = 0;
        while !tx.is_closed() {
            let result = match binding {
                Some((boot, id)) => self.attempt_events(sid, boot, id, cursor).await,
                None => self.get_run_events(sid, cursor).await,
            };
            let mut page = match result {
                Ok(page) => page,
                Err(_) if failures < 3 => {
                    failures += 1;
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    continue;
                }
                Err(e) => return Err(e),
            };
            failures = 0;
            if page.reset_required || page.has_more && page.next_cursor <= cursor {
                tx.send(RunStreamMessage::Reset(page.run_id)).await?;
                break;
            }
            cursor = page.next_cursor;
            let more = page.has_more;
            let running = page.running;
            let error = page.error.take();
            for event in std::mem::take(&mut page.events) {
                tx.send(RunStreamMessage::Event(Box::new(event))).await?;
            }
            tx.send(RunStreamMessage::Continuation(Box::new(page)))
                .await?;
            if more {
                continue;
            }
            if !running {
                tx.send(error.map_or(RunStreamMessage::Done, RunStreamMessage::Error))
                    .await?;
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Ok(())
    }
    pub(super) async fn fork_body(&self, sid: &str, mut body: Value) -> Result<Value> {
        self.async_enabled().await;
        if self.shared_runs() {
            if body["operationId"].is_null() {
                body["operationId"] = json!(operation());
            }
            body["issuedAt"] = json!(issued());
            body["historyEpoch"] = json!(self.run_state(sid).await?.history_epoch);
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    async fn fixture(
        routes: Vec<(&'static str, u16, &'static str)>,
    ) -> (ApiClient, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let api = ApiClient::new(DaemonEndpoint {
            base_url: base_url.clone(),
            token: "fixture".into(),
            managed: false,
            data_dir: String::new(),
        });
        *api.local_async.write().unwrap() = Some((
            base_url,
            "fixture".into(),
            false,
            true,
            "instance".into(),
            "boot".into(),
        ));
        let server = tokio::spawn(async move {
            for (expected, status, body) in routes {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert_eq!(line, format!("{expected} HTTP/1.1\r\n"));
                let mut len = 0;
                loop {
                    line.clear();
                    assert!(stream.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap();
                    }
                }
                stream.read_exact(&mut vec![0; len]).await.unwrap();
                stream.write_all(format!("HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
        });
        (api, server)
    }

    fn request() -> RunSSERequest {
        RunSSERequest {
            project_id: None,
            session_id: None,
            mode: None,
            model: None,
            chat_model: None,
            message: "test".into(),
            images: vec![],
            files: vec![],
        }
    }

    #[tokio::test]
    async fn queued_receipt_announces_once_and_waits_for_stream() -> Result<()> {
        let (api,server) = fixture(vec![
            ("POST /api/chat/submissions",202,r#"{"sessionId":"s","sessionReady":true,"state":"queued"}"#),
            ("GET /api/chat/operations/op",200,r#"{"sessionId":"s","sessionReady":true,"state":"claimed","runId":"r"}"#),
            ("GET /api/chat/sessions/s/run-stream?bootId=boot&runId=r&cursor=0",200,concat!(
                "event: session\r\ndata: {\"sessionId\":\"s\",\"bootId\":\"boot\",\"runId\":\"r\"}\r\n\r\n",
                "event: input_committed\ndata: {\"eventId\":\"e\",\"runId\":\"r\"}\n\n",
                "event: event\ndata: {\"id\":\"回答\"}\n\n",
                "event: cursor\ndata: {\"nextCursor\":1,\"revision\":3}\n\n",
                "event: done\ndata: {\"status\":\"completed\",\"earlyToolResults\":[{\"callId\":\"c\"}]}\n\n"
            )),
        ]).await;
        let (tx, rx) = async_channel::unbounded();
        api.read_shared(request(), tx, "op".into()).await?;
        assert!(
            matches!(rx.recv().await?, RunStreamMessage::Session(e) if e.session_id=="s" && e.is_new)
        );
        assert!(matches!(rx.recv().await?, RunStreamMessage::InputCommitted));
        assert!(matches!(rx.recv().await?, RunStreamMessage::Event(e) if e.id=="回答"));
        assert!(
            matches!(rx.recv().await?, RunStreamMessage::Continuation(p) if p.early_tool_results[0].call_id=="c")
        );
        assert!(matches!(rx.recv().await?, RunStreamMessage::Done));
        server.await?;
        Ok(())
    }

    #[tokio::test]
    async fn unavailable_stream_drains_pages_then_reports_reset() -> Result<()> {
        let (api,server) = fixture(vec![
            ("GET /api/chat/sessions/s/run-stream?bootId=boot&runId=r&cursor=0",404,"{}"),
            ("GET /api/chat/sessions/s/run_events?bootId=boot&runId=r&cursor=0",200,
                r#"{"running":false,"hasMore":true,"nextCursor":1,"events":[{"id":"1"}],"pendingQuestion":{"sessionId":"s","requestId":"q"},"pendingSteers":[{"text":"hint"}]}"#),
            ("GET /api/chat/sessions/s/run_events?bootId=boot&runId=r&cursor=1",200,
                r#"{"resetRequired":true,"runId":"r","running":false}"#),
        ]).await;
        let (tx, rx) = async_channel::unbounded();
        api.stream_run_events("s", "boot", "r", 0, tx).await?;
        assert!(matches!(rx.recv().await?, RunStreamMessage::Event(e) if e.id=="1"));
        assert!(
            matches!(rx.recv().await?, RunStreamMessage::Continuation(p) if p.pending_question.is_some() && p.pending_steers[0].text=="hint")
        );
        assert!(matches!(rx.recv().await?, RunStreamMessage::Reset(id) if id=="r"));
        assert!(rx.is_empty());
        server.await?;
        Ok(())
    }

    #[tokio::test]
    async fn stream_reset_and_terminal_errors_are_not_done() -> Result<()> {
        let mut state = StreamState {
            binding: Some(("boot", "r")),
            ..Default::default()
        };
        let (tx, rx) = async_channel::unbounded();
        assert!(
            !state
                .dispatch("cursor", r#"{"nextCursor":17}"#, &tx)
                .await?
        );
        assert_eq!(state.cursor, 17);
        assert!(rx.is_empty());
        assert!(
            state
                .dispatch("reset", r#"{"runId":"r","resetRequired":true}"#, &tx)
                .await?
        );
        assert!(matches!(rx.recv().await?,RunStreamMessage::Reset(id) if id=="r"));
        for status in ["error", "failed", "blocked", "needs_review"] {
            assert!(
                state
                    .dispatch(
                        "error",
                        &json!({"code":"media_missing","status":status}).to_string(),
                        &tx
                    )
                    .await?
            );
            assert!(
                matches!(rx.recv().await?,RunStreamMessage::Error(e) if e.code=="media_missing" && !e.message.is_empty())
            );
            assert!(failed(status));
        }
        assert!(!failed("queued"));
        Ok(())
    }

    #[tokio::test]
    async fn rejected_submission_keeps_server_error_and_only_unknown_queries_receipt() -> Result<()>
    {
        let (api, server) = fixture(vec![
            (
                "POST /api/chat/submissions",
                409,
                r#"{"code":"stale_revision","message":"版本已变化"}"#,
            ),
            (
                "POST /api/chat/sessions/s/queue-actions",
                403,
                r#"{"code":"forbidden","message":"无权操作"}"#,
            ),
            ("POST /api/chat/submissions", 503, "{}"),
            ("GET /api/chat/operations/op", 404, "{}"),
        ])
        .await;
        let e = api.submit_shared(&request(), "op", 1).await.err().unwrap();
        assert!(rejected(&e));
        assert_eq!(e.to_string(), "版本已变化");
        assert_eq!(
            e.downcast_ref::<RunRpcError>().unwrap().error.code,
            "stale_revision"
        );
        let e = api
            .run_action("s", json!({"action":"pause"}))
            .await
            .unwrap_err();
        assert!(rejected(&e));
        assert_eq!(e.to_string(), "无权操作");
        let e = api.submit_shared(&request(), "op", 1).await.err().unwrap();
        assert!(!rejected(&e));
        assert!(!rejected(&anyhow!("timeout")));
        server.await?;
        Ok(())
    }
}
