use crate::api::client::ApiClient;
use crate::api::types::{GlobalEvent, PendingQuestion};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
pub mod permission;
#[cfg(windows)]
pub mod windows;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationKind {
    RunFinished { failed: bool },
    Question,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopNotification {
    pub kind: NotificationKind,
    pub session_id: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum NotificationCommand {
    Show(DesktopNotification),
    Dismiss(String),
    #[cfg(windows)]
    ClearSource,
    ConnectionChanged,
}

pub type NotificationSender = async_channel::Sender<(ApiClient, NotificationCommand, Instant)>;

#[derive(Debug, PartialEq, Eq)]
pub struct NotificationTarget {
    pub key: String,
    pub instance: Option<String>,
    pub session: String,
}

impl NotificationTarget {
    pub fn tag(api: &ApiClient, session: &str) -> String {
        if api.remote.is_none() {
            return session.to_owned();
        }
        format!(
            "remote:{}",
            serde_json::json!([api.remote_id(), api.identity(), session])
        )
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        let (key, instance, session) = if let Some(remote) = tag.strip_prefix("remote:") {
            let (key, instance, session): (String, String, String) =
                serde_json::from_str(remote).ok()?;
            if key.is_empty() || key == "local" || instance.is_empty() {
                return None;
            }
            (key, Some(instance), session)
        } else {
            ("local".to_owned(), None, tag.to_owned())
        };
        (!session.trim().is_empty()).then_some(Self {
            key,
            instance,
            session,
        })
    }
}

#[derive(Default)]
struct NotificationState {
    // Only outstanding questions need tracking. Completion replaces the same tag.
    questions: HashMap<String, String>,
}

fn normalize_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn session_title(payload: &Value) -> Option<String> {
    payload["sessionTitle"]
        .as_str()
        .map(normalize_text)
        .filter(|title| !title.is_empty())
}

fn notification_for_run_finished(session_id: &str, payload: &Value) -> Option<DesktopNotification> {
    let status = payload.get("status").and_then(Value::as_str);
    let error = payload.get("error").filter(|value| !value.is_null());
    let error_code = error
        .and_then(|err| err.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if status == Some("cancelled") || error_code.eq_ignore_ascii_case("cancelled") {
        return None;
    }
    let failed = status == Some("error") || error.is_some();
    let (title, body) = if failed {
        let message = error
            .and_then(|err| err.get("message"))
            .and_then(Value::as_str)
            .map(normalize_text)
            .unwrap_or_default();
        let body = if message.is_empty() {
            "AI 任务未能完成，点击查看详情".to_string()
        } else {
            truncate_text(&message, 120)
        };
        let title = session_title(payload)
            .map(|title| format!("对话失败 · {}", truncate_text(&title, 48)))
            .unwrap_or_else(|| "Tuka 对话失败".to_owned());
        (title, body)
    } else if status == Some("completed") {
        let body = session_title(payload)
            .map(|title| truncate_text(&title, 120))
            .unwrap_or_else(|| "AI 回复已完成，点击返回对话".to_owned());
        ("Tuka 对话已完成".to_owned(), body)
    } else {
        // Older channel events carry no outcome. Do not announce success.
        return None;
    };
    Some(DesktopNotification {
        kind: NotificationKind::RunFinished { failed },
        session_id: session_id.to_string(),
        title,
        body,
    })
}

fn notification_for_question(pending: &PendingQuestion, payload: &Value) -> DesktopNotification {
    let questions: Vec<_> = pending
        .questions
        .iter()
        .map(|item| normalize_text(&item.question))
        .filter(|text| !text.is_empty())
        .collect();
    let mut title = if questions.len() > 1 {
        format!("{} 个问题待回复", questions.len())
    } else {
        "需要你的回复".to_owned()
    };
    if let Some(session) = session_title(payload) {
        title.push_str(&format!(" · {}", truncate_text(&session, 48)));
    }
    let body = if questions.is_empty() {
        "AI 正在等待你的回复，点击返回对话".to_owned()
    } else {
        truncate_text(&questions.join(" · "), 120)
    };
    DesktopNotification {
        kind: NotificationKind::Question,
        session_id: pending.session_id.trim().to_owned(),
        title,
        body,
    }
}

impl NotificationState {
    // The global stream does not replay events missed during a disconnect.
    fn reconcile(&mut self, pending: &[PendingQuestion]) -> Vec<NotificationCommand> {
        let mut commands = Vec::new();
        self.questions.retain(|sid, request| {
            let live = pending
                .iter()
                .any(|q| q.session_id == *sid && q.request_id == *request);
            if !live {
                commands.push(NotificationCommand::Dismiss(sid.clone()));
            }
            live
        });
        commands
    }

    fn handle(&mut self, event: &GlobalEvent) -> Option<NotificationCommand> {
        let payload = &event.payload;
        if event.event_type == "user_question_requested" {
            let pending: PendingQuestion =
                serde_json::from_value(payload.get("question")?.clone()).ok()?;
            if pending.session_id.trim().is_empty() || pending.request_id.trim().is_empty() {
                return None;
            }
            let notification = notification_for_question(&pending, payload);
            self.questions
                .insert(notification.session_id.clone(), pending.request_id);
            return Some(NotificationCommand::Show(notification));
        }
        let sid = payload.get("sessionId")?.as_str()?.trim();
        if sid.is_empty() {
            return None;
        }
        match event.event_type.as_str() {
            "user_question_resolved" => {
                // A late resolution must not dismiss the next question or a result.
                if self.questions.get(sid)? != payload.get("requestId")?.as_str()? {
                    return None;
                }
            }
            "run_finished" if payload["status"] == "waiting_for_user" => return None,
            "run_finished" if payload["source"] != "manual_compaction" => {
                if let Some(notification) = notification_for_run_finished(sid, payload) {
                    self.questions.remove(sid);
                    return Some(NotificationCommand::Show(notification));
                }
            }
            #[cfg(not(windows))]
            "run_started" => {}
            #[cfg(windows)]
            "run_started" => {
                self.questions.remove(sid);
                return Some(NotificationCommand::Dismiss(sid.to_owned()));
            }
            "session_deleted" => {
                self.questions.remove(sid);
                return Some(NotificationCommand::Dismiss(sid.to_owned()));
            }
            _ => return None,
        }
        self.questions
            .remove(sid)
            .map(|_| NotificationCommand::Dismiss(sid.to_owned()))
    }
}

/// Subscribes to the daemon's global event stream independently from any window so that
/// notifications still fire when the main window has been parked in the menu bar/tray.
pub fn spawn_event_watcher(
    rt: tokio::runtime::Handle,
    api: ApiClient,
    notifications: NotificationSender,
) -> tokio::task::AbortHandle {
    rt.spawn(async move {
        let (event_tx, event_rx) = async_channel::bounded::<GlobalEvent>(64);
        let stream = async {
            loop {
                if let Err(err) = api.subscribe_global_events(event_tx.clone(), true).await {
                    tracing::debug!(error = %err, "notification event stream disconnected");
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        };
        tokio::select! {
            _ = stream => {},
            _ = forward_events(api.clone(), event_rx, notifications) => {},
        }
    })
    .abort_handle()
}

pub async fn forward_events(
    api: ApiClient,
    events: async_channel::Receiver<GlobalEvent>,
    notifications: NotificationSender,
) {
    let mut state = NotificationState::default();
    while let Ok(event) = events.recv().await {
        let received = event.received_at;
        if api.remote.is_some()
            && matches!(
                event.event_type.as_str(),
                "global_connected" | "global_disconnected"
            )
        {
            // Only a redraw hint. Never stall the stream on a status update.
            let _ = notifications.try_send((
                api.clone(),
                NotificationCommand::ConnectionChanged,
                received,
            ));
        }
        #[cfg(windows)]
        if api.remote.is_some() && event.event_type == "connection_error" {
            state.questions.clear();
            if notifications
                .send((api.clone(), NotificationCommand::ClearSource, received))
                .await
                .is_err()
            {
                return;
            }
            continue;
        }
        // Reconcile before handling buffered events so a newer question
        // or completion cannot be removed by an older snapshot.
        if event.event_type == "global_connected" && !state.questions.is_empty() {
            let snapshot = api.list_pending_questions();
            if let Ok(Ok(pending)) = tokio::time::timeout(Duration::from_secs(3), snapshot).await {
                for command in state.reconcile(&pending) {
                    if notifications
                        .send((api.clone(), command, received))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
            continue;
        }
        if let Some(command) = state.handle(&event)
            && notifications
                .send((api.clone(), command, received))
                .await
                .is_err()
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(event_type: &str, payload: Value) -> GlobalEvent {
        GlobalEvent {
            event_type: event_type.to_string(),
            payload,
            timestamp: String::new(),
            received_at: std::time::Instant::now(),
        }
    }

    fn notification_for_event(event: &GlobalEvent) -> Option<DesktopNotification> {
        match NotificationState::default().handle(event) {
            Some(NotificationCommand::Show(notification)) => Some(notification),
            _ => None,
        }
    }

    #[test]
    fn run_finished_creates_completion_notification() {
        let notif = notification_for_event(&event(
            "run_finished",
            json!({"sessionId": "s1", "source": "desktop", "status": "completed"}),
        ))
        .expect("notification");
        assert_eq!(notif.kind, NotificationKind::RunFinished { failed: false });
        assert_eq!(notif.session_id, "s1");
        assert_eq!(notif.title, "Tuka 对话已完成");
        assert!(notif.body.contains("点击"));
    }

    #[test]
    fn run_finished_uses_title_without_hiding_errors() {
        let mut payload =
            json!({"sessionId": "s1", "sessionTitle": "  修复\n登录问题 ", "status": "completed"});
        let completed = notification_for_event(&event("run_finished", payload.clone())).unwrap();
        assert_eq!(completed.body, "修复 登录问题");
        payload["status"] = json!("error");
        payload["error"] = json!({"message": "请求超时"});
        let failed = notification_for_event(&event("run_finished", payload)).unwrap();
        assert_eq!(failed.kind, NotificationKind::RunFinished { failed: true });
        assert_eq!(failed.title, "对话失败 · 修复 登录问题");
        assert_eq!(failed.body, "请求超时");
    }

    #[test]
    fn run_finished_skips_manual_compaction_and_cancelled_runs() {
        for payload in [
            json!({"sessionId": "s1", "source": "manual_compaction", "status": "completed"}),
            json!({"sessionId": "s1", "source": "desktop", "status": "cancelled"}),
            json!({"sessionId": "s1", "status": "error", "error": {"code": "cancelled", "message": "stopped"}}),
            json!({"sessionId": "", "status": "completed"}),
            json!({"sessionId": "s1", "source": "schedule"}),
            json!({"sessionId": "s1", "status": "unknown"}),
        ] {
            assert_eq!(
                notification_for_event(&event("run_finished", payload)),
                None
            );
        }
    }

    #[test]
    fn run_finished_reports_failure_message() {
        let notif = notification_for_event(&event(
            "run_finished",
            json!({
                "sessionId": "s2",
                "status": "error",
                "error": {"code": "provider_error", "message": "模型请求失败\n请稍后重试"}
            }),
        ))
        .expect("notification");
        assert_eq!(notif.title, "Tuka 对话失败");
        assert_eq!(notif.body, "模型请求失败 请稍后重试");
    }

    #[test]
    fn question_event_shows_session_and_multiple_questions() {
        let notif = notification_for_event(&event(
            "user_question_requested",
            json!({
                "sessionId": "s3",
                "sessionTitle": "服务升级",
                "requestId": "q1",
                "question": {
                    "requestId": "q1",
                    "sessionId": "s3",
                    "questions": [
                        {"id": "1", "question": "  是否继续部署？  "},
                        {"id": "2", "question": "部署到哪个环境？"}
                    ]
                }
            }),
        ))
        .expect("notification");
        assert_eq!(notif.kind, NotificationKind::Question);
        assert_eq!(notif.session_id, "s3");
        assert_eq!(notif.title, "2 个问题待回复 · 服务升级");
        assert_eq!(notif.body, "是否继续部署？ · 部署到哪个环境？");
    }

    #[test]
    fn question_without_session_title_keeps_the_question_visible() {
        let notif = notification_for_event(&event(
            "user_question_requested",
            json!({
                "sessionTitle": " \n ",
                "question": {"sessionId":"s", "requestId":"q", "questions":[
                    {"id":"1", "question":" "},
                    {"id":"2", "question":"保留\n旧配置吗？"}
                ]}
            }),
        ))
        .unwrap();
        assert_eq!(notif.title, "需要你的回复");
        assert_eq!(notif.body, "保留 旧配置吗？");
    }

    #[test]
    fn question_event_falls_back_when_question_text_is_missing() {
        let notif = notification_for_event(&event(
            "user_question_requested",
            json!({
                "question": {
                    "requestId": "q1",
                    "sessionId": "s4",
                    "questions": []
                }
            }),
        ))
        .expect("notification");
        assert!(notif.body.contains("等待你的回复"));
    }

    #[test]
    fn unknown_and_malformed_events_are_ignored() {
        assert_eq!(
            notification_for_event(&event("run_started", json!({"sessionId": "s1"}))),
            None
        );
        assert_eq!(
            notification_for_event(&event("user_question_requested", json!({}))),
            None
        );
    }

    #[test]
    fn only_the_current_question_can_be_dismissed_by_resolution() {
        let mut state = NotificationState::default();
        let requested = |id: &str| {
            event(
                "user_question_requested",
                json!({
                    "question": {"sessionId": "s", "requestId": id, "questions": []}
                }),
            )
        };
        let resolved = |id: &str| {
            event(
                "user_question_resolved",
                json!({"sessionId": "s", "requestId": id}),
            )
        };
        for id in ["a", "b"] {
            assert!(matches!(
                state.handle(&requested(id)),
                Some(NotificationCommand::Show(_))
            ));
        }
        // The initial SSE segment ended, but the pending card remains actionable.
        assert_eq!(state.handle(&event("run_finished", json!({"sessionId":"s", "status":"waiting_for_user"}))), None);
        assert_eq!(state.handle(&resolved("a")), None);
        assert_eq!(
            state.handle(&resolved("b")),
            Some(NotificationCommand::Dismiss("s".into()))
        );
        assert_eq!(state.handle(&resolved("b")), None);
        state.handle(&requested("c"));
        assert!(matches!(
            state.handle(&event(
                "run_finished",
                json!({"sessionId": "s", "status": "completed"})
            )),
            Some(NotificationCommand::Show(_))
        ));
        assert_eq!(state.handle(&resolved("c")), None);
    }

    #[test]
    fn cancellation_retracts_a_pending_question_even_without_resolution() {
        for payload in [
            json!({"sessionId":"s", "status":"cancelled"}),
            json!({"sessionId":"s", "status":"error", "error":{"code":"cancelled"}}),
            json!({"sessionId":"s", "source":"schedule"}),
        ] {
            let mut state = NotificationState::default();
            state.handle(&event(
                "user_question_requested",
                json!({"question":{"sessionId":"s", "requestId":"q"}}),
            ));
            assert_eq!(
                state.handle(&event("run_finished", payload)),
                Some(NotificationCommand::Dismiss("s".into()))
            );
            assert!(state.questions.is_empty());
        }
    }

    #[test]
    fn reconnect_only_retracts_questions_no_longer_pending() {
        let mut state = NotificationState::default();
        for sid in ["a", "b"] {
            state.handle(&event(
                "user_question_requested",
                json!({
                    "question": {"sessionId": sid, "requestId": "q"}
                }),
            ));
        }
        let live = serde_json::from_value(json!({"sessionId":"b", "requestId":"q"})).unwrap();
        assert_eq!(
            state.reconcile(&[live]),
            [NotificationCommand::Dismiss("a".into())]
        );
        assert_eq!(
            state.reconcile(&[]),
            [NotificationCommand::Dismiss("b".into())]
        );
        assert!(state.reconcile(&[]).is_empty());
    }

    #[test]
    fn truncates_long_text_with_ellipsis() {
        let text = "一".repeat(130);
        let truncated = truncate_text(&text, 120);
        assert_eq!(truncated.chars().count(), 121);
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn event_watcher_forwards_notifications_from_global_sse() {
        use crate::api::client::ApiClient;
        use crate::sidecar::DaemonEndpoint;
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake daemon");
        let addr = listener.local_addr().expect("fake daemon addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept event stream client");
            let mut titles_requested = false;
            for line in BufReader::new(&stream).lines() {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                titles_requested |= line.eq_ignore_ascii_case("x-tuka-notification-titles: 1");
            }
            assert!(titles_requested);
            let payload = r#"{"type":"run_finished","timestamp":"","payload":{"sessionId":"s-live","sessionTitle":"测试对话","source":"desktop","status":"completed"}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: run_finished\ndata: {payload}\n\n"
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });

        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build test runtime");
        let api = ApiClient::new(DaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: "test-token".to_string(),
            data_dir: String::new(),
            managed: false,
        });
        let (tx, rx) = async_channel::unbounded();
        spawn_event_watcher(rt.handle().clone(), api, tx);
        let notification = rt
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), rx.recv())
                    .await
                    .expect("notification timeout")
            })
            .expect("notification channel closed");
        let (_, NotificationCommand::Show(notification), _) = notification else {
            panic!("expected a completion notification");
        };
        assert_eq!(notification.session_id, "s-live");
        assert_eq!(notification.title, "Tuka 对话已完成");
        assert_eq!(notification.body, "测试对话");
        server.join().expect("fake daemon thread");
        rt.shutdown_background();
    }
}
