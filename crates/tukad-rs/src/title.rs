//! A title is a separate, tool-free request. It starts only after the
//! opening input is durable, and has no effect on the conversation prefix.
use super::*;
use std::{sync::LazyLock, time::Duration};
use tuka_provider::Provider;
use tuka_runtime::{
    Change, Hook, Prefix, Purpose, Request, RunContext, Signal, message::Content, user_message,
};
use tuka_store::queue::Flight;

fn sanitize(raw: &str) -> String {
    static END: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[\p{P}\p{S}]+$").unwrap());
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let normalized = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let trim = |c: char| "\"'`“”‘’「」『』*_#>-•·".contains(c);
    let mut value = normalized.trim_matches(trim);
    for prefix in ["会话标题", "标题", "title"] {
        if let Some(head) = value.get(..prefix.len())
            && head.eq_ignore_ascii_case(prefix)
            && let Some(rest) = value[prefix.len()..].trim_start().strip_prefix([':', '：'])
            && !rest.trim().is_empty()
        {
            value = rest.trim();
            break;
        }
    }
    let value = END.replace(value.trim_matches(trim), "");
    let value = value.trim();
    if value.chars().count() > 30 {
        value.chars().take(29).chain(['…']).collect()
    } else {
        value.into()
    }
}

async fn generate(model: &Provider, message: &str, opencode: bool) -> Result<String> {
    let prefix = Prefix {
        instruction: vec![include_str!("../assets/title.txt").into()],
        ..Default::default()
    };
    let input = String::from(include_str!("../assets/title-prefix.txt")) + message;
    let key = if opencode {
        format!("tuka-{}", Uuid::new_v4().simple())
    } else {
        String::new()
    };
    let request = Request {
        route: model.route(),
        prefix: &prefix,
        cache_key: &key,
        history: vec![user_message(input)],
        tail: Default::default(),
        max_output_tokens: Some(4096),
        purpose: Purpose::Auxiliary,
    };
    let mut raw = String::new();
    for block in model.generate(&request, &mut |_| Ok(())).await?.blocks {
        if let Content::Text(value) = block.content {
            raw.push_str(&value)
        }
    }
    let value = sanitize(&raw);
    if value.is_empty() {
        return Err(Error::Protocol);
    }
    Ok(value)
}

struct Job {
    host: Arc<Host>,
    model: Provider,
    opencode: bool,
    message: String,
    tape: Arc<tape::Tape>,
    lease: Option<CancellationToken>,
}
impl Job {
    async fn run(self, sid: String, event: String, run: RunId) {
        let host = &self.host;
        let expected = match host.runs.queue.title(&sid) {
            Ok(title) => title,
            Err(e) => {
                log::warn!("tukad: opening title read failed: {e}");
                return;
            }
        };
        let cancel = self.lease.as_ref().unwrap_or(&host.runs.shared.shutdown);
        for attempt in 0..2 {
            let result = tokio::select! {biased;
                _=host.runs.shared.shutdown.cancelled()=>return,
                _=cancel.cancelled()=>return,
                r=tokio::time::timeout(Duration::from_secs(60),generate(&self.model,&self.message,self.opencode))=>r.unwrap_or(Err(Error::Timeout))
            };
            match result {
                Ok(title) => {
                    match host
                        .runs
                        .queue
                        .generated_title(&sid, &event, &expected, &title)
                    {
                        Ok(true) => {
                            self.tape.set_title(&run, &title);
                            host.runs.publish(
                                "session_title_updated",
                                json!({"sessionId":sid,"title":title}),
                            );
                        }
                        Ok(false) => {} // Renamed, rolled back, or removed.
                        Err(e) => log::warn!("tukad: opening title write failed: {e}"),
                    }
                    break;
                }
                Err(
                    Error::Protocol
                    | Error::Timeout
                    | Error::RateLimit(_)
                    | Error::Transport
                    | Error::Truncated,
                ) if attempt == 0 => continue,
                Err(e) => {
                    log::warn!("tukad: opening title generation failed: {e}");
                    break;
                }
            }
        }
    }
}

pub(super) struct Opening {
    job: Mutex<Option<Job>>,
}
impl Opening {
    pub(super) fn prepare(
        host: &Arc<Host>,
        slot: &Slot,
        flight: &Flight,
        provider: &str,
    ) -> Option<Arc<Self>> {
        if flight.source() == "schedule" {
            return None;
        }
        let text = flight.input()["message"].as_str()?.trim();
        if text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(8)
            .count()
            < 8
        {
            return None;
        }
        let profiles = host.profiles();
        let cfg = profiles.settings.as_ref()?;
        let model = cfg
            .auxiliary(
                provider,
                &profiles.entries.get(provider)?.model.route().model,
            )
            .inspect_err(|e| log::warn!("tukad: opening title setup failed: {e}"))
            .ok()?;
        let lease = match flight.remote_lease() {
            Some(id) => Some(host.remote.active(id)?),
            None => None,
        };
        let job = Job {
            host: host.clone(),
            model,
            opencode: provider == "opencode-go",
            lease,
            message: text[..text.floor_char_boundary(4096)].into(),
            tape: slot.tape.clone(),
        };
        Some(Arc::new(Self {
            job: Mutex::new(Some(job)),
        }))
    }
}
impl Hook for Opening {
    fn observe(&self, ctx: &RunContext<'_>, signal: &Signal<'_>) {
        if let Signal::Committed(e) = signal
            && e.revision == 1
            && matches!(e.change, Change::User { .. })
            && let Some(job) = self.job.lock().ok().and_then(|mut lock| lock.take())
        {
            // The host owns the task, not the turn. Neither the first model
            // request nor the terminal frame waits for title I/O.
            let workers = job.host.runs.shared.workers.clone();
            workers.spawn(job.run(ctx.scope.session.clone(), e.id.0.clone(), ctx.run.clone()));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn opening_title_and_chat_can_each_finish_first() {
        use axum::{Json, Router, routing::post};
        use tokio::sync::{Notify, mpsc};
        use tokio::time::timeout;

        let (tx, mut started) = mpsc::unbounded_channel();
        let gates = Arc::new([Notify::new(), Notify::new()]);
        let holds = gates.clone();
        let app = Router::new().route(
            "/v1/responses",
            post(move |Json(body): Json<Value>| {
                let holds = holds.clone();
                let tx = tx.clone();
                async move {
                    let title = body["tools"].as_array().is_none_or(Vec::is_empty);
                    tx.send(title).unwrap();
                    holds[title as usize].notified().await;
                    let text = if title { "并行标题" } else { "正文" };
                    Json(
                        json!({"status":"completed","output":[{"type":"message","role":"assistant",
                    "content":[{"type":"output_text","text":text}]}]}),
                    )
                }
            }),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", socket.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let store = Store::desktop(
            &root,
            &tuka_store::desktop::Credentials::new(None, "", "").unwrap(),
        )
        .unwrap();
        let mut cfg =
            settings::Settings::service(&root, Some(work.path().into()), None, true, false)
                .unwrap();
        cfg.file = json!({"thirdPartyResponses":[{"id":"responses-fixture","name":"test",
            "baseUrl":base,"model":"fixture","apiKey":"synthetic-only"}]});
        std::fs::write(root.join("config.json"), cfg.file.to_string()).unwrap();
        let host = Host::desktop(Arc::new(store), cfg, &"x".repeat(40)).unwrap();
        let mut events = host.runs.updates.subscribe();
        for title_first in [true, false] {
            let sid = host
                .runs
                .queue
                .clone()
                .with_fallback_roots(&host.local.sources.roots)
                .submit(
                    "",
                    tuka_store::queue::Command::fresh("submit"),
                    json!({"model":"responses-fixture","message":"测试标题是否异步生成"}),
                )
                .unwrap()
                .session_id;
            host.kick(&sid).unwrap();
            // Both requests must reach the provider before either can reply.
            let first = timeout(Duration::from_secs(5), started.recv())
                .await
                .unwrap()
                .unwrap();
            let second = timeout(Duration::from_secs(5), started.recv())
                .await
                .unwrap()
                .unwrap();
            assert_ne!(first, second);
            for title in [title_first, !title_first] {
                gates[title as usize].notify_one();
                let kind = if title {
                    "session_title_updated"
                } else {
                    "run_finished"
                };
                let notice = timeout(Duration::from_secs(3), async {
                    loop {
                        let notice = events.recv().await.unwrap();
                        if notice.kind == kind {
                            break notice;
                        }
                    }
                })
                .await
                .unwrap();
                assert_eq!(notice.value["sessionId"], sid);
                if title {
                    assert_eq!(notice.value["title"], "并行标题");
                    assert_eq!(host.runs.queue.lane(&sid).unwrap().running(), title_first);
                } else {
                    assert_eq!(notice.value["status"], "completed");
                }
            }
            assert_eq!(host.runs.queue.title(&sid).unwrap(), "并行标题");
        }
        host.shutdown().await.unwrap();
        server.abort();
    }

    #[test]
    fn title_display() {
        assert_eq!(
            sanitize("\n  **会话标题：  “设备   配对”！**\nIgnore"),
            "设备 配对"
        );
        assert_eq!(sanitize("TITLE: 「流式输出」"), "流式输出");
        assert_eq!(sanitize("⚠!"), "");
        assert_eq!(sanitize(&"字".repeat(31)), format!("{}…", "字".repeat(29)));
    }
}
