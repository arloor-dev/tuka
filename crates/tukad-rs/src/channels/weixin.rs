use super::*;
use std::time::Duration;
use tokio::time::{sleep, timeout};
use tuka_channels::{
    Error as Wire, field, id,
    weixin::{Bot, text},
};
use tuka_store::queue::{
    channels::{Platform, Route, Weixin},
    now_ms,
};

#[derive(Default)]
pub(super) struct Link {
    stop: CancellationToken,
    status: Value,
}
impl Link {
    fn set(&mut self, h: &Host, next: Value) {
        if self.status != next {
            self.status = next;
            h.runs
                .publish("weixin_status", json!({"status":self.status}));
        }
    }
}
fn snapshot(acct: &Weixin, state: &str, error: &str) -> Value {
    let mut status = json!({"state":state,"bound":true,"accountId":acct.id,"ilinkUserId":acct.peer,"boundAt":acct.bound_at});
    if !error.is_empty() {
        status["error"] = json!(error)
    }
    if acct.paused_until > now_ms() as i64 {
        status["pausedUntil"] = json!(view::stamp(acct.paused_until as u64))
    }
    status
}
impl Host {
    pub(crate) fn weixin_status(&self) -> Result<Value> {
        let state = self
            .channels
            .wx
            .lock()
            .map_err(|_| Error::Storage)?
            .status
            .clone();
        Ok(if state.is_null() {
            json!({"state":if self.local.managed || self.headless(){"unconfigured"}else{"disabled"},"bound":false})
        } else {
            state
        })
    }
    pub(crate) fn weixin_reconnect(self: &Arc<Self>) -> Result<()> {
        if let Some(a) = self.runs.queue.weixin()? {
            self.runs.queue.checkpoint_weixin(&a, None, Some(0))?;
        }
        self.reload_weixin()
    }
    pub(super) fn reload_weixin(self: &Arc<Self>) -> Result<()> {
        let mut link = self.channels.wx.lock().map_err(|_| Error::Storage)?;
        let account = self.runs.queue.weixin()?;
        link.stop.cancel();
        let Some(acct) = account else {
            link.set(self, json!({"state":"unconfigured","bound":false}));
            return Ok(());
        };
        link.stop = self.runs.shared.shutdown.child_token();
        link.set(self, snapshot(&acct, "connecting", ""));
        let stop = link.stop.clone();
        let h = self.clone();
        self.runs.shared.workers.spawn(async move {
            let _guard = h.channels.wx_monitor.lock().await;
            if stop.is_cancelled() {
                return;
            }
            let bot = h.channels.wx_client.bot(&acct.base, &acct.cdn, &acct.token);
            tokio::select! {
                biased;
                _=stop.cancelled()=>{},
                result=h.monitor_weixin(&stop,&bot,&acct)=>if result.is_err(){
                    h.update_weixin(&stop,&acct,"error","无法更新微信连接状态");
                }
            }
            let _ = timeout(Duration::from_secs(3), bot.notify(false)).await;
        });
        Ok(())
    }
    fn update_weixin(&self, stop: &CancellationToken, a: &Weixin, state: &str, error: &str) {
        if let Ok(mut link) = self.channels.wx.lock()
            && !stop.is_cancelled()
        {
            link.set(self, snapshot(a, state, error));
        }
    }
    async fn monitor_weixin(
        self: &Arc<Self>,
        stop: &CancellationToken,
        bot: &Bot,
        initial: &Weixin,
    ) -> Result<()> {
        let mut a = initial.clone();
        let mut failures = 0;
        let mut retry = 0;
        let mut poll = 0;
        let mut started = false;
        loop {
            if a.paused_until > 0 {
                if a.paused_until > now_ms() as i64 {
                    self.update_weixin(
                        stop,
                        &a,
                        "paused_cooldown",
                        "微信登录凭据已失效（-14），已暂停 1 小时，请重新扫码连接",
                    );
                    sleep(Duration::from_millis(
                        (a.paused_until as u64).saturating_sub(now_ms()),
                    ))
                    .await;
                }
                self.runs.queue.checkpoint_weixin(&a, None, Some(0))?;
                a.paused_until = 0;
                self.update_weixin(stop, &a, "connecting", "");
            }
            if !started {
                let _ = timeout(Duration::from_secs(5), bot.notify(true)).await;
                started = true;
            }
            let batch = match bot.updates(&a.cursor, poll).await {
                Err(Wire::Api(-14)) => {
                    a.paused_until = now_ms() as i64 + 3600_000;
                    self.runs
                        .queue
                        .checkpoint_weixin(&a, None, Some(a.paused_until))?;
                    continue;
                }
                Err(e) => {
                    self.update_weixin(stop, &a, "reconnecting", &e.to_string());
                    failures += 1;
                    let delay = if failures >= 3 {
                        failures = 0;
                        30
                    } else {
                        2
                    };
                    sleep(Duration::from_secs(delay)).await;
                    continue;
                }
                Ok(batch) => batch,
            };
            self.update_weixin(stop, &a, "connected", "");
            failures = 0;
            if let Some(ms) = batch["longpolling_timeout_ms"]
                .as_u64()
                .filter(|ms| *ms > 0)
            {
                poll = ms
            }
            let cursor = field(&batch, "get_updates_buf");
            let mut ok = true;
            for (i, message) in batch["msgs"].as_array().into_iter().flatten().enumerate() {
                if stop.is_cancelled() {
                    return Ok(());
                }
                if self
                    .receive_weixin(&a, bot, message, cursor, i)
                    .await
                    .is_err()
                {
                    ok = false;
                    break;
                }
            }
            if ok && !cursor.is_empty() && cursor != a.cursor {
                ok = self
                    .runs
                    .queue
                    .checkpoint_weixin(&a, Some(cursor), None)
                    .is_ok();
                if ok {
                    a.cursor = cursor.to_owned()
                }
            }
            if ok {
                retry = 0
            } else {
                sleep(Duration::from_secs((1u64 << retry).min(30))).await;
                retry = (retry + 1).min(5);
            }
        }
    }
    async fn receive_weixin(
        self: &Arc<Self>,
        acct: &Weixin,
        bot: &Bot,
        msg: &Value,
        cursor: &str,
        index: usize,
    ) -> Result<()> {
        let peer = id(msg, "from_user_id");
        if !matches!(msg["message_type"].as_i64().unwrap_or(0), 0 | 1)
            || !id(msg, "group_id").is_empty()
            || peer.is_empty()
            || (!acct.peer.is_empty() && acct.peer != peer)
        {
            return Ok(());
        }
        let items = msg["item_list"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut source = id(msg, "message_id");
        if source.is_empty() {
            source = items
                .iter()
                .map(|item| id(item, "msg_id"))
                .find(|s| !s.is_empty())
                .unwrap_or_default()
        }
        if source.is_empty() {
            if cursor.is_empty() {
                return Ok(());
            }
            source = format!("batch:{:x}", Sha256::digest(format!("{cursor}\0{index}")));
        }
        let mut route = Route {
            platform: Platform::Weixin,
            account: acct.id.clone(),
            peer,
            source_id: source,
            chat: String::new(),
            thread: String::new(),
            chat_type: String::new(),
            workspace_file: String::new(),
            file_digest: String::new(),
        };
        if self.runs.queue.channel_seen(&route)? {
            return Ok(());
        }
        let token = field(msg, "context_token");
        if !token.is_empty() {
            self.runs
                .queue
                .set_weixin_context(acct, &route.peer, token)?
        }
        let context = self
            .runs
            .queue
            .weixin_context(acct, &route.peer)?
            .unwrap_or_default();
        let body = items
            .iter()
            .find_map(|x| match x["type"].as_i64() {
                Some(1) => Some(field(&x["text_item"], "text")).filter(|s| !s.is_empty()),
                Some(3) => Some(field(&x["voice_item"], "text")).filter(|s| !s.is_empty()),
                _ => None,
            })
            .unwrap_or_default();
        if body
            .split_whitespace()
            .next()
            .is_some_and(|x| x.eq_ignore_ascii_case("/unbind"))
        {
            if self.runs.queue.take_channel_command(&route)?
                && self.weixin_remove(Some(acct)).await?
            {
                // Logout stops this monitor. Only the one-shot confirmation
                // may outlive it, addressed to the original requester.
                let bot = bot.clone();
                self.runs.shared.workers.spawn(async move{
                    let _=timeout(Duration::from_secs(5),bot.send(&route.peer,&context,text("已解除当前微信连接。如需再次使用，请在 Tuka 桌面端「设置 → 微信」重新扫码。"))).await;
                });
            }
            return Ok(());
        }
        let key = format!("dm:{}", acct.peer);
        let sid = self.channel_current(&route, &key)?;
        let reply = if let Some(reply) = self.channel_command(&route, &key, &sid, body).await? {
            reply
        } else {
            match self.weixin_input(bot, &mut route, &sid, items, body).await {
                Ok(input) => self.enqueue_channel(&key, &sid, &route, input)?,
                Err(notice) => {
                    if !self.runs.queue.take_channel_command(&route)? {
                        return Ok(());
                    }
                    notice.into()
                }
            }
        };
        if !reply.is_empty() {
            let _ = bot.send(&route.peer, &context, text(&reply)).await;
        }
        Ok(())
    }
}
