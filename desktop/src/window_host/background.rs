use super::*;
use crate::api::types::GlobalEvent;
use tokio::sync::broadcast::{Receiver, error::RecvError};
use tokio::time::{Instant, sleep_until, timeout};

const GRACE: Duration = Duration::from_secs(60);
const RECONCILE: Duration = Duration::from_secs(300);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(6);

pub(crate) struct Connection {
    pub api: ApiClient,
    pub(super) policy: BackgroundPolicy,
    pub(super) monitor: Option<tokio::task::AbortHandle>,
}

impl Connection {
    pub(super) fn cancel_monitor(&mut self) {
        if let Some(handle) = self.monitor.take() {
            handle.abort();
        }
    }
}

impl MainWindowHost {
    pub(crate) fn change_background(
        &mut self,
        key: &str,
        policy: BackgroundPolicy,
        cx: &mut gpui::App,
    ) {
        if let Some(connection) = self.windows.connected.get_mut(key) {
            connection.policy = policy;
            self.park_remote(key, HashSet::new(), cx);
        }
    }

    pub(crate) fn park_remote(&mut self, key: &str, known: HashSet<String>, cx: &mut gpui::App) {
        if self.quitting || self.windows.in_use(key) {
            return;
        }
        let Some(connection) = self.windows.connected.get_mut(key) else {
            return;
        };
        connection.cancel_monitor();
        match connection.policy {
            BackgroundPolicy::Disconnect => return self.disconnect_remote(key, cx),
            BackgroundPolicy::Always => return,
            BackgroundPolicy::Smart => {}
        }
        let Some(remote) = &connection.api.remote else {
            return;
        };
        // Subscribe before the snapshot, including when the last window is gone.
        let events = remote.events.subscribe();
        // No new terminal can be launched on a parked profile. Reopening
        // cancels this monitor and the next park takes a fresh snapshot.
        let terminals = self
            .terminals
            .borrow()
            .tabs
            .iter()
            .filter(|s| s.instance_id() == key && !s.closed() && s.status().live())
            .cloned()
            .collect();
        let job = self.rt.spawn(wait_for_idle(
            connection.api.clone(),
            known,
            events,
            terminals,
        ));
        let id = job.id();
        connection.monitor = Some(job.abort_handle());
        let key = key.to_owned();
        cx.spawn(async move |cx| {
            if job.await.is_err() {
                return;
            }
            cx.update(|cx| {
                let Some(host) = cx.try_global::<MainWindowHost>() else {
                    return;
                };
                // The same profile can have been opened, parked again, or replaced
                // while this completion was queued on the GPUI thread.
                if !host.quitting
                    && !host.windows.in_use(&key)
                    && !host.terminals.borrow().has_live_for_instance(&key)
                    && host
                        .windows
                        .connected
                        .get(&key)
                        .and_then(|c| c.monitor.as_ref())
                        .is_some_and(|h| h.id() == id)
                {
                    disconnect(&key, cx);
                    notify_all_views(cx);
                }
            });
        })
        .detach();
    }
}

#[derive(Default)]
struct Activity {
    terminals: bool,
    runs: HashSet<String>,
    questions: HashMap<String, String>,
    idle_since: Option<Instant>,
}

impl Activity {
    fn busy(&self) -> bool {
        self.terminals || !self.runs.is_empty() || !self.questions.is_empty()
    }

    fn deadline(&self, uncertain_since: Option<Instant>, now: Instant) -> Option<Instant> {
        if self.busy() {
            return None;
        }
        Some(
            self.idle_since
                .or(uncertain_since)
                .map_or(now, |start| start + GRACE),
        )
    }

    fn transition(&mut self, was_busy: bool, now: Instant) {
        if self.busy() {
            self.idle_since = None;
        } else if was_busy {
            self.idle_since = Some(now);
        }
    }

    fn apply(&mut self, event: &GlobalEvent, now: Instant) {
        let was_busy = self.busy();
        let payload = &event.payload;
        let sid = payload["sessionId"].as_str().unwrap_or_default();
        match event.event_type.as_str() {
            "user_question_requested" => {
                let q = &payload["question"];
                if let (Some(sid), Some(request)) =
                    (q["sessionId"].as_str(), q["requestId"].as_str())
                {
                    self.questions.insert(sid.to_owned(), request.to_owned());
                }
            }
            "user_question_resolved" => {
                if self
                    .questions
                    .get(sid)
                    .is_some_and(|id| Some(id.as_str()) == payload["requestId"].as_str())
                {
                    self.questions.remove(sid);
                }
            }
            "run_started" if !sid.is_empty() => {
                self.runs.insert(sid.to_owned());
            }
            "run_finished" if payload["status"] == "waiting_for_user" => {
                self.runs.remove(sid);
            }
            "run_finished" | "session_deleted" => {
                self.runs.remove(sid);
                self.questions.remove(sid);
            }
            _ => return,
        }
        self.transition(was_busy, now);
    }
}

async fn wait_for_idle(
    api: ApiClient,
    known: HashSet<String>,
    mut events: Receiver<GlobalEvent>,
    terminals: Vec<Arc<terminal::Session>>,
) {
    let stopped = futures_util::future::join_all(terminals.iter().map(|s| s.wait_until_stopped()));
    tokio::pin!(stopped);
    let mut state = Activity {
        runs: known,
        terminals: !terminals.is_empty(),
        ..Default::default()
    };
    let mut refresh = Instant::now();
    let mut uncertain_since = None;
    loop {
        if Instant::now() >= refresh {
            let was_busy = state.busy();
            let snapshot = timeout(SNAPSHOT_TIMEOUT, api.remote_activity(&state.runs)).await;
            let now = Instant::now();
            if let Ok(Ok((runs, questions))) = snapshot {
                state.runs = runs;
                state.questions = questions
                    .into_iter()
                    .map(|q| (q.session_id, q.request_id))
                    .collect();
                state.transition(was_busy, now);
                uncertain_since = None;
                refresh = now + RECONCILE;
            } else {
                // A single failed probe isn't evidence of idleness. Bound retries
                // for unknown state; a known active run survives transient outages.
                uncertain_since.get_or_insert(now);
                refresh = now + Duration::from_secs(15);
            }
        }
        let now = Instant::now();
        let deadline = state.deadline(uncertain_since, now);
        tokio::select! {
            biased;
            _ = &mut stopped, if state.terminals => {
                state.terminals = false;
                state.transition(true, Instant::now());
            }
            event = events.recv() => match event {
                Ok(event) if event.event_type == "global_connected" => refresh = Instant::now(),
                Ok(event) => state.apply(&event, Instant::now()),
                Err(RecvError::Lagged(_)) => refresh = Instant::now(),
                Err(RecvError::Closed) => return,
            },
            _ = sleep_until(deadline.unwrap_or(refresh).min(refresh)) => {
                if deadline.is_some_and(|end| Instant::now() >= end) { return; }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    fn event(kind: &str, payload: serde_json::Value) -> GlobalEvent {
        serde_json::from_value(json!({"type":kind, "payload":payload})).unwrap()
    }

    #[test]
    fn idle_close_is_immediate_but_only_the_last_finish_starts_grace() {
        let mut state = Activity::default();
        let now = Instant::now();
        assert_eq!(state.deadline(None, now), Some(now));
        assert_eq!(state.deadline(Some(now), now), Some(now + GRACE));
        for sid in ["first", "second"] {
            state.apply(&event("run_started", json!({"sessionId":sid})), now);
        }
        state.apply(&event("run_finished", json!({"sessionId":"first"})), now);
        assert_eq!(state.deadline(None, now), None);
        state.apply(
            &event("session_deleted", json!({"sessionId":"second"})),
            now,
        );
        let later = now + Duration::from_secs(59);
        assert_eq!(
            state.deadline(None, later),
            Some(now + Duration::from_secs(60))
        );
        state.apply(&event("run_started", json!({"sessionId":"new"})), later);
        assert_eq!(state.deadline(None, later), None);
        state.apply(&event("run_finished", json!({"sessionId":"new"})), later);
        assert_eq!(state.deadline(None, later), Some(later + GRACE));
    }

    #[tokio::test]
    async fn smart_policy_keeps_terminal_until_last_close_then_starts_grace() {
        let mut manager = terminal::Manager::default();
        let group = terminal::Group("host".into(), "/workspace".into());
        let a = manager.open(group.clone(), "/".into()).unwrap();
        let b = manager.open(group, "/".into()).unwrap();
        let mut state = Activity {
            terminals: true,
            ..Default::default()
        };
        let now = Instant::now();
        state.apply(&event("run_finished", json!({"sessionId":"s"})), now);
        assert_eq!(state.deadline(None, now), None);
        let stopped = futures_util::future::join(a.wait_until_stopped(), b.wait_until_stopped());
        tokio::pin!(stopped);
        manager.close(a.id);
        assert!(futures_util::poll!(&mut stopped).is_pending());
        assert!(manager.has_live_for_instance("host"));
        assert!(!manager.has_live_for_instance("other"));
        manager.close_for_instance("host");
        timeout(Duration::from_secs(1), stopped).await.unwrap();
        state.terminals = false;
        state.transition(true, now);
        assert_eq!(state.deadline(None, now), Some(now + GRACE));
    }

    #[test]
    fn pending_reply_survives_stale_resolution() {
        let mut state = Activity::default();
        let now = Instant::now();
        for request in ["old", "new"] {
            state.apply(
                &event(
                    "user_question_requested",
                    json!({
                        "question":{"sessionId":"s", "requestId":request}
                    }),
                ),
                now,
            );
        }
        state.apply(&event("run_finished", json!({"sessionId":"s", "status":"waiting_for_user"})), now);
        assert_eq!(state.questions.get("s").map(String::as_str), Some("new"));
        state.apply(
            &event(
                "user_question_resolved",
                json!({"sessionId":"s", "requestId":"old"}),
            ),
            now,
        );
        assert_eq!(state.deadline(None, now), None);
        state.apply(
            &event(
                "user_question_resolved",
                json!({"sessionId":"s", "requestId":"new"}),
            ),
            now,
        );
        assert_eq!(state.deadline(None, now), Some(now + GRACE));
    }

    #[tokio::test]
    async fn smart_monitor_reconciles_after_reconnect_and_can_be_cancelled() -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let sidecar =
            SidecarManager::new_unmanaged_for_test(&format!("http://{}", listener.local_addr()?));
        let api = ApiClient::new(sidecar.endpoint());
        let (tx, rx) = tokio::sync::broadcast::channel(8);
        let job = tokio::spawn(wait_for_idle(api.clone(), HashSet::new(), rx, vec![]));
        let mut connection = Connection {
            api,
            policy: BackgroundPolicy::Smart,
            monitor: Some(job.abort_handle()),
        };
        for (path, body) in [
            (
                "questions?includeRunning=1",
                r#"{"questions":[],"runningSessionIds":["remote"]}"#,
            ),
            ("questions?includeRunning=1", r#"{"questions":[]}"#),
            (
                "sessions?limit=100",
                r#"{"sessions":[{"id":"remote","running":false}]}"#,
            ),
        ] {
            let (stream, _) = timeout(Duration::from_secs(3), listener.accept()).await??;
            let mut socket = BufReader::new(stream);
            let mut line = String::new();
            socket.read_line(&mut line).await?;
            assert!(line.starts_with(&format!("GET /api/chat/{path} ")));
            loop {
                line.clear();
                if socket.read_line(&mut line).await? == 0 || line == "\r\n" {
                    break;
                }
            }
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await?;
            if body.contains("runningSessionIds") {
                tx.send(event("global_connected", json!({})))?;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !job.is_finished(),
            "reconnected idle snapshot must start grace"
        );
        connection.cancel_monitor();
        assert!(job.await.unwrap_err().is_cancelled());
        assert_eq!(tx.receiver_count(), 0);
        Ok(())
    }
}
