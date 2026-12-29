//! One observer per flight. Nothing below contributes to the model input,
//! the durable transcript or the identity of the cached agent.
use super::super::delivery::failure;
use super::questions::Prompt;
use super::*;
use std::time::Instant;
use tokio::{sync::mpsc, task::JoinHandle};
use tuka_channels::feishu::{Card, Target, images};
use tuka_runtime::{Change, Hook, Preview, RunContext, Signal, Stop, message::Content};
use tuka_store::queue::Flight;

enum Update {
    Delta(String),
    Reset,
    Response(String),
    Resolved(String, &'static str),
    Question(Prompt),
    Finish(Option<String>),
}
struct Feed(mpsc::UnboundedSender<Update>);
impl Hook for Feed {
    fn observe(&self, _: &RunContext<'_>, signal: &Signal<'_>) {
        let update = match signal {
            Signal::Preview(_, _, Preview::Text(text)) if !text.is_empty() => {
                Update::Delta(text.clone())
            }
            Signal::Preview(_, _, Preview::Reset) | Signal::ModelError(_, _) => Update::Reset,
            Signal::Committed(entry)
                if let Change::Resolved {
                    target,
                    kind_of_reply: tuka_runtime::ReplyKind::Answer,
                    message,
                } = &entry.change =>
            {
                let Some(Content::Result(out)) = message.blocks.first().map(|b| &b.content) else {
                    return;
                };
                let skipped = serde_json::from_str::<Value>(&out.body)
                    .is_ok_and(|v| v["status"] == "dismissed");
                Update::Resolved(target.0.clone(), if skipped { "已跳过" } else { "已回答" })
            }
            Signal::Committed(entry) => {
                let Change::Model { message, .. } = &entry.change else {
                    return;
                };
                Update::Response(
                    message
                        .blocks
                        .iter()
                        .filter_map(|b| match &b.content {
                            Content::Text(text) => Some(text.as_str()),
                            _ => None,
                        })
                        .collect(),
                )
            }
            _ => return,
        };
        let _ = self.0.send(update);
    }
}
pub(crate) struct Cards {
    feed: Arc<Feed>,
    done: JoinHandle<Result<()>>,
}
#[derive(Clone)]
struct Address {
    host: Arc<Host>,
    client: Client,
    route: Option<Route>,
    followup: Target,
    session: String,
}
impl Address {
    /// A queued response must never follow a changed binding or app secret.
    fn check(&self) -> Result<()> {
        let h = &self.host;
        let cfg = h.feishu_config();
        if cfg.app != self.client.config().app || cfg.secret != self.client.config().secret {
            return Err(Error::Denied);
        }
        if let Some(r) = &self.route {
            h.feishu_client(r)?;
        } else if let Target::Open(open) = &self.followup {
            if h.runs.queue.feishu_recipient()?.as_ref() != Some(open) {
                return Err(Error::Denied);
            }
        } else {
            return Err(Error::Denied);
        }
        Ok(())
    }
    async fn upload(&self, url: &str) -> Result<String> {
        self.check()?;
        let data = self.host.outgoing_image(&self.session, url).await?;
        let _permit = self
            .host
            .uploads
            .acquire()
            .await
            .map_err(|_| Error::Cancelled)?;
        self.check()?;
        self.client.upload(data).await.map_err(|_| Error::Transport)
    }
}
enum Upload {
    Pending(JoinHandle<Result<String>>),
    Ready(Option<String>),
}
struct Stream {
    address: Address,
    run: RunId,
    destination: String,
    card: Option<Card>,
    part: usize,
    body: String,
    committed: bool,
    previous_question: Option<Prompt>,
    uploads: HashMap<String, Upload>,
}
impl Cards {
    pub(in crate::channels) async fn start(
        h: &Arc<Host>,
        sid: &str,
        f: &Flight,
        schedule: Option<&str>,
    ) -> Result<Option<Self>> {
        let (client, first, followup, title) = if let Some(r) = f.channel() {
            let client = h.feishu_client(r)?;
            let first = Target::Reply(r.source_id.clone());
            let next = if r.thread.is_empty() {
                Target::Chat(r.chat.clone())
            } else {
                first.clone()
            };
            (client, first, next, String::new())
        } else {
            let Some(name) = schedule else {
                return Ok(None);
            };
            let Some(open) = h.runs.queue.feishu_recipient()? else {
                return Ok(None);
            };
            let link = h.channels.fs.lock().map_err(|_| Error::Storage)?;
            let Some(client) = link.current.clone().filter(|_| !link.token.is_cancelled()) else {
                return Ok(None);
            };
            (
                client,
                Target::Open(open.clone()),
                Target::Open(open),
                format!("定时任务 · {}", name.trim()),
            )
        };
        let address = Address {
            host: h.clone(),
            client,
            route: f.channel().cloned(),
            followup,
            session: sid.into(),
        };
        address.check()?;
        let (destination, previous_question) = if f.kind == "resume" || f.kind == "answer" {
            let session = h.session(sid)?;
            (
                format!("feishu:resume:{}", session.revision()),
                Prompt::from_session(&session).ok(),
            )
        } else {
            ("feishu".into(), None)
        };
        h.runs.queue.delivery(&f.run, &destination, 0, None)?;
        let card = match timeout(Duration::from_secs(10), address.client.card(&first, &title)).await
        {
            Ok(Ok(c)) => c,
            _ => {
                if let Some(r) = &address.route
                    && address.check().is_ok()
                {
                    let _ = address
                        .client
                        .notice(
                            &r.source_id,
                            "无法创建流式回复，请确认应用已开通并发布 cardkit:card:write 权限。",
                        )
                        .await;
                }
                return Err(Error::Unresolved);
            }
        };
        let stream = Stream {
            address,
            run: f.run.clone(),
            destination,
            card: Some(card),
            part: 0,
            body: String::new(),
            committed: false,
            previous_question,
            uploads: HashMap::new(),
        };
        let (tx, rx) = mpsc::unbounded_channel();
        Ok(Some(Self {
            feed: Arc::new(Feed(tx)),
            done: h.runs.shared.workers.spawn(stream.consume(rx)),
        }))
    }
    pub(in crate::channels) fn hook(&self) -> Arc<dyn Hook> {
        self.feed.clone()
    }
    pub(in crate::channels) async fn finish(
        mut self,
        session: &Session,
        stop: &Stop,
    ) -> Result<()> {
        let update = match stop {
            Stop::Waiting => Update::Question(Prompt::from_session(session)?),
            Stop::Failed(e) => Update::Finish(Some(failure(e).into())),
            Stop::Complete => Update::Finish(None),
        };
        let _ = self.feed.0.send(update);
        match timeout(Duration::from_secs(30), &mut self.done).await {
            Ok(Ok(r)) => r,
            _ => {
                self.done.abort();
                Err(Error::Unresolved)
            }
        }
    }
}
impl Stream {
    async fn markdown(&mut self, complete: bool) -> Result<String> {
        let (text, links) = images(&self.body, complete);
        if links.is_empty() {
            return Ok(text.into());
        }
        // Start transfers together. A slow image does not stall text previews.
        for link in &links {
            if !self.uploads.contains_key(link.source) {
                let dest = self.address.clone();
                let raw = link.source.to_owned();
                let task = self.address.host.runs.shared.workers.spawn(async move {
                    timeout(Duration::from_secs(20), dest.upload(&raw))
                        .await
                        .map_err(|_| Error::Timeout)?
                });
                self.uploads
                    .insert(link.source.to_owned(), Upload::Pending(task));
            }
        }
        let mut buf = String::with_capacity(text.len());
        let mut pos = 0;
        for image in links {
            buf += &text[pos..image.range.start];
            pos = image.range.end;
            let entry = self.uploads.get_mut(image.source).ok_or(Error::Storage)?;
            if let Upload::Pending(task) = entry
                && (complete || task.is_finished())
            {
                *entry = Upload::Ready(task.await.ok().and_then(Result::ok));
            }
            if let Upload::Ready(Some(key)) = entry {
                buf += &format!("![{}]({key})", image.alt);
            } else {
                let label = if image.alt.trim().is_empty() {
                    "图片"
                } else {
                    image.alt.trim()
                };
                let lower = image.source.to_ascii_lowercase();
                let remote = lower.starts_with("http://") || lower.starts_with("https://");
                if remote {
                    buf += &format!("[{label}]({})", image.original)
                } else {
                    buf += label
                }
                match entry {
                    Upload::Pending(_) if !remote => buf += "（图片上传中）",
                    Upload::Ready(_) => buf += "（图片上传失败）",
                    _ => {}
                }
            }
        }
        buf += &text[pos..];
        Ok(buf)
    }
    async fn flush(&mut self, close: bool, prompt: Option<&Prompt>) -> Result<()> {
        self.address.check()?;
        if self.card.is_none() {
            self.part += 1;
            self.address
                .host
                .runs
                .queue
                .delivery(&self.run, &self.destination, self.part, None)?;
            self.card = Some(
                self.address
                    .client
                    .card(&self.address.followup, "")
                    .await
                    .map_err(|_| Error::Unresolved)?,
            );
        }
        let full = self.markdown(close).await?;
        self.address.check()?;
        if close {
            let mut card = self.card.take().ok_or(Error::Conflict)?;
            let fallback = prompt.map(|q| q.fallback(&full));
            card.close(fallback.as_deref().unwrap_or(&full))
                .await
                .map_err(|_| Error::Unresolved)?;
            self.address.host.runs.queue.delivery(
                &self.run,
                &self.destination,
                self.part,
                Some(&card.message),
            )?;
            if let (Some(prompt), Some(route)) = (prompt, &self.address.route) {
                self.address.check()?;
                prompt
                    .install(
                        &self.address.host,
                        &self.run,
                        route,
                        &self.address.session,
                        card,
                        &full,
                    )
                    .await?;
            }
            self.body.clear();
            self.committed = false;
        } else if let Some(card) = &mut self.card {
            card.content(&full).await.map_err(|_| Error::Transport)?;
        }
        Ok(())
    }
    async fn consume(mut self, mut rx: mpsc::UnboundedReceiver<Update>) -> Result<()> {
        let mut pending = 0;
        let mut last = Instant::now();
        while let Some(msg) = rx.recv().await {
            match msg {
                Update::Delta(s) => {
                    if self.committed {
                        self.flush(true, None).await?;
                    }
                    pending += s.chars().count();
                    self.body += &s;
                    if pending >= 50 || last.elapsed() >= Duration::from_millis(100) {
                        self.flush(false, None).await?;
                        pending = 0;
                        last = Instant::now();
                    }
                }
                Update::Reset => {
                    if !self.committed {
                        self.body.clear();
                        pending = 0;
                    }
                }
                Update::Response(s) => {
                    if self.committed {
                        if s.is_empty() {
                            continue;
                        }
                        self.flush(true, None).await?;
                    }
                    self.body = s;
                    self.committed = !self.body.is_empty();
                    pending = 0;
                    if self.committed {
                        self.flush(false, None).await?;
                    }
                }
                Update::Resolved(request, status) => {
                    if let Some(route) = &self.address.route
                        && let Some(prompt) = self.previous_question.take()
                        && prompt.request == request
                    {
                        self.address.host.finish_feishu_question(
                            route,
                            &self.run,
                            &request,
                            &prompt.summary(status),
                        );
                    }
                }
                Update::Question(prompt) => return self.flush(true, Some(&prompt)).await,
                Update::Finish(notice) => {
                    if let Some(notice) = notice {
                        if !self.body.is_empty() {
                            self.body += "\n\n"
                        }
                        self.body += &notice;
                    } else if self.body.trim().is_empty() {
                        self.body = "Agent 已完成处理，但没有生成文本回复。".into();
                    }
                    if self.address.route.is_none() {
                        self.body += "\n\n本条定时任务推送不支持直接续聊。请发送 `/sessions`，手动切换到对应的定时任务会话后再提问。";
                    }
                    return self.flush(true, None).await;
                }
            }
        }
        Err(Error::Unresolved)
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        for entry in self.uploads.values() {
            if let Upload::Pending(t) = entry {
                t.abort()
            }
        }
    }
}
