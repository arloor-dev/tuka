use super::*;
use std::{fmt::Write, time::Duration};
use tokio::time::{sleep, timeout};
use tuka_channels::weixin::{Bot, Part, parts, text};
use tuka_runtime::{Change, Stop, message::Content};
use tuka_store::queue::{
    Flight,
    channels::{Platform, Weixin},
    now_ms,
};

pub(super) struct WxReply {
    account: Weixin,
    peer: String,
    bot: Bot,
    context: String,
    stop: CancellationToken,
}
impl Drop for WxReply {
    fn drop(&mut self) {
        self.stop.cancel()
    }
}
impl WxReply {
    fn typing(&self, h: &Host) {
        let stop = self.stop.clone();
        let bot = self.bot.clone();
        let peer = self.peer.clone();
        let context = self.context.clone();
        h.runs.shared.workers.spawn(async move {
            let ticket = tokio::select! {
                _=stop.cancelled()=>return,
                r=bot.ticket(&peer,&context)=>r.unwrap_or_default(),
            };
            if ticket.is_empty() {
                return;
            }
            loop {
                tokio::select! {
                    _=stop.cancelled()=>break,
                    _=bot.typing(&peer,&ticket,true)=>{}
                }
                tokio::select! {_=stop.cancelled()=>break,_=sleep(Duration::from_secs(5))=>{}}
            }
            let _ = timeout(Duration::from_secs(3), bot.typing(&peer, &ticket, false)).await;
        });
    }
    async fn post(
        &self,
        h: &Host,
        sid: &str,
        run: &RunId,
        dest: &str,
        items: Vec<Part>,
    ) -> Result<()> {
        let mut failed = false;
        for (i, part) in items.into_iter().enumerate() {
            let item = match part {
                Part::Text(s) => text(&s),
                Part::Image(url) => {
                    let Ok(img) = h.outgoing_image(sid, &url).await else {
                        failed = true;
                        continue;
                    };
                    let Ok(item) = self.bot.image(&self.peer, &img).await else {
                        failed = true;
                        continue;
                    };
                    item
                }
            };
            if !h.runs.queue.weixin()?.is_some_and(|x| {
                x.id == self.account.id
                    && x.token == self.account.token
                    && x.peer == self.account.peer
            }) {
                return Err(Error::Denied);
            }
            h.runs.queue.delivery(run, dest, i, None)?;
            let receipt = self
                .bot
                .send(&self.peer, &self.context, item)
                .await
                .map_err(|_| Error::Unresolved)?;
            h.runs.queue.delivery(
                run,
                dest,
                i,
                Some(if receipt.is_empty() { "sent" } else { &receipt }),
            )?;
        }
        if failed {
            return Err(Error::Unresolved);
        }
        Ok(())
    }
}
/// No SDK events, request credentials, thoughts or scratch messages are forwarded.
pub(super) fn answer(session: &Session, run: &RunId) -> String {
    session
        .entries()
        .iter()
        .rev()
        .filter(|e| &e.run == run)
        .find_map(|e| {
            let Change::Model { message, .. } = &e.change else {
                return None;
            };
            let raw = message
                .blocks
                .iter()
                .filter_map(|b| match &b.content {
                    Content::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect::<String>();
            let s = raw.trim();
            (!s.is_empty()).then(|| s.to_owned())
        })
        .unwrap_or_default()
}
pub(super) fn failure(error: &Error) -> &'static str {
    match error {
        Error::Config | Error::Unsupported => {
            "当前模型不可用，请检查模型设置，或发送 /model 切换模型。"
        }
        Error::Conflict => "会话正在处理另一条消息，请稍后再试。",
        Error::Timeout => "响应超时，请稍后重试。",
        Error::Cancelled => "请求已取消。",
        Error::Rejected | Error::Input => "模型服务未接受当前请求，请调整内容后重试。",
        Error::Transport | Error::Truncated => "模型上游服务暂时不可用或连接中断，请稍后重试。",
        Error::RateLimit(_) => "模型上游请求过多，请稍后重试。",
        Error::Auth | Error::Denied => "模型服务鉴权失败，请检查桌面端设置中的 API 凭据。",
        Error::OutputLimit => "回答达到模型输出上限，请缩小问题范围后重试。",
        _ => "处理消息失败，请稍后重试。",
    }
}
pub(super) fn question(session: &Session) -> Result<(String, String)> {
    let tuka_runtime::Recovery::Waiting(p) = session.recovery()? else {
        return Err(Error::Conflict);
    };
    let items = tuka_tools::questions::questions(p.calls.first().ok_or(Error::Conflict)?)?;
    let mut out = "【需要你的回复】\n".to_owned();
    for (i, q) in items.iter().enumerate() {
        if i > 0 {
            out.push('\n')
        }
        if items.len() > 1 {
            let _ = write!(out, "{}. ", i + 1);
        }
        if !q.header.is_empty() {
            let _ = write!(out, "[{}] ", q.header);
        }
        out += &q.question;
        if q.multi_select {
            out += "（可多选，例如回复 1,2）"
        }
        out.push('\n');
        for (j, opt) in q.options.iter().enumerate() {
            let _ = write!(out, "  {}) {}", j + 1, opt.label);
            if !opt.description.is_empty() {
                let _ = write!(out, " — {}", opt.description);
            }
            out.push('\n')
        }
    }
    out += "\n直接回复选项编号或自定义内容即可继续；回复「跳过」让 Agent 自行决定，或发送 /stop 中止。";
    Ok((p.cursor.target.0.clone(), out))
}
pub(crate) struct Delivery {
    fs: Option<super::feishu::Cards>,
    wx: Option<WxReply>,
    schedule: Option<String>,
}
impl Delivery {
    pub(crate) fn hook(&self) -> Option<Arc<dyn tuka_runtime::Hook>> {
        self.fs.as_ref().map(|fs| fs.hook())
    }
}
impl Host {
    fn wx_reply(&self, account: Weixin, peer: &str, cancel: &CancellationToken) -> Result<WxReply> {
        let context = self
            .runs
            .queue
            .weixin_context(&account, peer)?
            .ok_or(Error::Unsupported)?;
        let bot = self
            .channels
            .wx_client
            .bot(&account.base, &account.cdn, &account.token);
        Ok(WxReply {
            account,
            bot,
            peer: peer.into(),
            context,
            stop: cancel.child_token(),
        })
    }
    pub(crate) async fn begin_delivery(
        self: &Arc<Self>,
        sid: &str,
        f: &Flight,
        cancel: &CancellationToken,
    ) -> Result<Delivery> {
        let mut send = Delivery {
            fs: None,
            wx: None,
            schedule: None,
        };
        if let Some(route) = f.channel() {
            if route.platform == Platform::Weixin {
                if !(self.local.managed || self.headless()) {
                    return Err(Error::Denied);
                }
                let a = self
                    .runs
                    .queue
                    .weixin()?
                    .filter(|a| {
                        a.id == route.account && (a.peer.is_empty() || a.peer == route.peer)
                    })
                    .ok_or(Error::Denied)?;
                if !route.workspace_file.is_empty() {
                    let local = self.channel_local(sid)?;
                    let (file, digest) = (route.workspace_file.clone(), route.file_digest.clone());
                    tokio::task::spawn_blocking(move || {
                        tuka_tools::attachments::inbound_file(
                            &local.sources.roots,
                            &local.sources.denied,
                            &file,
                            None,
                            &digest,
                            25 << 20,
                        )
                    })
                    .await
                    .map_err(|_| Error::Storage)??;
                }
                let reply = self.wx_reply(a, &route.peer, cancel)?;
                reply.typing(self);
                send.wx = Some(reply);
            } else {
                send.fs = super::feishu::Cards::start(self, sid, f, None).await?;
            }
        } else if f.source() == "schedule" {
            send.schedule = Some(self.runs.queue.title(sid)?);
            if self.local.managed || self.headless() {
                send.fs =
                    super::feishu::Cards::start(self, sid, f, send.schedule.as_deref()).await?;
            }
            if (self.local.managed || self.headless())
                && let Some(a) = self.runs.queue.weixin()?
                && !a.peer.is_empty()
                && a.paused_until <= now_ms() as i64
            {
                let peer = a.peer.clone();
                match self.wx_reply(a, &peer, cancel) {
                    Ok(reply) => send.wx = Some(reply),
                    Err(Error::Unsupported) => (),
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(send)
    }
    pub(crate) async fn finish_delivery(
        &self,
        send: Delivery,
        sid: &str,
        session: &Session,
        f: &Flight,
        stop: &Stop,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let fs = if let Some(fs) = send.fs {
            fs.finish(session, stop).await
        } else {
            Ok(())
        };
        if cancel.is_cancelled() || *stop == Stop::Failed(Error::Cancelled) {
            return Ok(());
        }
        if let Some(wx) = send.wx {
            let (dest, items, secs) = if let Some(name) = send.schedule {
                if !matches!(stop, Stop::Complete) {
                    return fs;
                }
                let answer = answer(session, &f.run);
                if answer.is_empty() {
                    return fs;
                }
                let body = format!("【定时任务 · {}】\n\n{answer}", name.trim());
                let footer = "\n\n本条定时任务推送不支持直接续聊。请发送 /sessions，再用 /use 序号 手动切换到对应的定时任务会话。";
                ("weixin".into(), parts(&body, footer), 30)
            } else if *stop == Stop::Waiting {
                let (id, body) = question(session)?;
                (format!("weixin:question:{id}"), vec![Part::Text(body)], 45)
            } else {
                let body = match stop {
                    Stop::Failed(e) => failure(e).into(),
                    _ => {
                        let s = answer(session, &f.run);
                        if s.is_empty() {
                            "Agent 已完成处理，但没有生成文本回复。".into()
                        } else {
                            s
                        }
                    }
                };
                ("weixin".into(), parts(&body, ""), 45)
            };
            tokio::select! {
                _=cancel.cancelled()=>return Err(Error::Cancelled),
                r=timeout(Duration::from_secs(secs),wx.post(self,sid,&f.run,&dest,items))=>r.map_err(|_|Error::Unresolved)??,
            }
        }
        fs
    }
}
