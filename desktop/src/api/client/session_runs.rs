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
        Self::check_json(req.send().await?, None).await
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
        let mut receipt = self.submit_shared(&req, &op, epoch).await?;
        let sid = receipt.session_id.clone();
        let mut cursor = 0;
        let mut announced = false;
        let mut observed = String::new();
        loop {
            if tx.is_closed() || target != (self.generation(), self.shared_identity()) {
                return Ok(());
            }
            if !announced
                && (receipt.state == "cancelled"
                    || receipt.state == "deleted"
                    || !receipt.session_ready
                        && matches!(
                            receipt.state.as_str(),
                            "blocked" | "needs_review" | "failed" | "rolled_back"
                        ))
            {
                return Err(anyhow!("新会话提交未执行，请核对操作 {op}"));
            }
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
            if announced
                && matches!(
                    receipt.state.as_str(),
                    "completed"
                        | "cancelled"
                        | "waiting_for_user"
                        | "blocked"
                        | "needs_review"
                        | "failed"
                        | "rolled_back"
                        | "deleted"
                        | "queued"
                        | "editing"
                )
            {
                break;
            }
            if announced && !receipt.run_id.is_empty() {
                if !observed.is_empty() && observed != receipt.run_id {
                    break;
                }
                observed = receipt.run_id.clone();
                let (_, boot) = self.shared_identity();
                let page = self.attempt_events(&sid, &boot, &observed, cursor).await?;
                for event in page.events {
                    tx.send(RunStreamMessage::Event(Box::new(event))).await?;
                }
                cursor = page.next_cursor;
            }
            tokio::time::sleep(Duration::from_millis(180)).await;
            receipt = self.operation_receipt(&op).await?;
        }
        tx.send(RunStreamMessage::Done).await?;
        Ok(())
    }
    pub(crate) async fn bound_events(
        &self,
        sid: &str,
        cursor: u64,
        binding: &mut Option<(String, String)>,
    ) -> Result<RunEventsResponse> {
        if binding.is_none() {
            self.async_enabled().await;
            if !self.shared_runs() {
                return self.get_run_events(sid, cursor).await;
            }
            let state = self.run_state(sid).await?;
            let Some(run) = state.active else {
                return Ok(serde_json::from_value(json!({"running":false}))?);
            };
            *binding = Some((state.boot_id, run.run_id));
        }
        let (boot, id) = binding.as_ref().unwrap();
        self.attempt_events(sid, boot, id, cursor).await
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
