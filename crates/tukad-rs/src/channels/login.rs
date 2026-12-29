use super::*;
use std::time::Duration;
use tokio::time::{sleep, timeout};
use tuka_channels::{
    field,
    weixin::{BASE, CDN},
};

pub(super) struct Login {
    snapshot: Value,
    stop: CancellationToken,
    code: String,
    wake: Arc<tokio::sync::Notify>,
}
impl Login {
    fn update(&mut self, h: &Host, status: &str, message: &str) {
        let old = self.snapshot.clone();
        self.snapshot["status"] = json!(status);
        self.snapshot["message"] = json!(message);
        self.snapshot["needVerifyCode"] = json!(status == "need_verifycode");
        self.snapshot["verifyCodeFailed"] =
            json!(status == "need_verifycode" && !self.code.is_empty());
        self.code.clear();
        if self.snapshot != old {
            h.runs
                .publish("weixin_login_updated", json!({"login":self.snapshot}));
        }
    }
}
impl Host {
    pub(crate) fn weixin_login(&self, id: &str, code: Option<&str>) -> Result<Value> {
        let mut guard = self.channels.wx_login.lock().map_err(|_| Error::Storage)?;
        let Some(login) = guard
            .as_mut()
            .filter(|x| id.is_empty() || x.snapshot["sessionId"] == id)
        else {
            return if code.is_some() {
                Err(Error::Input)
            } else {
                Ok(json!({"sessionId":"","status":"none"}))
            };
        };
        if let Some(code) = code {
            if code.is_empty() {
                return Err(Error::Input);
            }
            login.code = code.into();
            login.snapshot["verifyCodeFailed"] = json!(false);
            login.snapshot["message"] = json!("正在提交验证码…");
            login.wake.notify_one();
        }
        Ok(login.snapshot.clone())
    }
    pub(crate) async fn weixin_start(self: &Arc<Self>) -> Result<Value> {
        let _serial = self.channels.wx_serial.lock().await;
        let (qr, url) = self
            .channels
            .wx_client
            .qr(&self.runs.queue.weixin_tokens()?)
            .await
            .map_err(|_| Error::Storage)?;
        let snapshot = json!({"sessionId":Uuid::new_v4().to_string(),"status":"wait","qrcodeUrl":url,"refreshCount":1,"message":"请使用手机微信扫描二维码"});
        let stop = self.runs.shared.shutdown.child_token();
        let wake = Arc::new(tokio::sync::Notify::new());
        let login = Login {
            snapshot: snapshot.clone(),
            stop: stop.clone(),
            code: String::new(),
            wake: wake.clone(),
        };
        let mut current = self.channels.wx_login.lock().map_err(|_| Error::Storage)?;
        if let Some(old) = current.replace(login) {
            old.stop.cancel()
        }
        self.runs
            .publish("weixin_login_updated", json!({"login":snapshot}));
        let host = self.clone();
        self.runs.shared.workers.spawn(async move {
            let outcome = tokio::select! {
                biased;
                _=stop.cancelled()=>return,
                result=timeout(Duration::from_secs(8*60),host.poll_login(&stop,qr,wake))=>result,
            };
            if let Ok(mut current) = host.channels.wx_login.lock()
                && !stop.is_cancelled()
                && let Some(login) = current.as_mut()
            {
                match outcome {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => login.update(&host, "error", e),
                    Err(_) => login.update(&host, "expired", "登录超时，请重新生成二维码"),
                }
            }
        });
        Ok(snapshot)
    }
    pub(crate) async fn weixin_remove(
        self: &Arc<Self>,
        expect: Option<&tuka_store::queue::channels::Weixin>,
    ) -> Result<bool> {
        let _serial = self.channels.wx_serial.lock().await;
        if let Some(old) = expect
            && !self
                .runs
                .queue
                .weixin()?
                .is_some_and(|a| a.id == old.id && a.token == old.token && a.peer == old.peer)
        {
            return Err(Error::Conflict);
        }
        let mut current = self.channels.wx_login.lock().map_err(|_| Error::Storage)?;
        if let Some(old) = current.take() {
            old.stop.cancel()
        }
        let removed = self.runs.queue.unbind_weixin()?;
        self.reload_weixin()?;
        Ok(removed)
    }
    async fn poll_login(
        self: &Arc<Self>,
        stop: &CancellationToken,
        mut qr: String,
        wake: Arc<tokio::sync::Notify>,
    ) -> std::result::Result<(), &'static str> {
        let mut base = String::new();
        let mut count = 1;
        let lock = || {
            self.channels
                .wx_login
                .lock()
                .map_err(|_| "微信登录状态不可用")
        };
        const REFRESH: &str = "刷新微信登录二维码失败，请重试";
        loop {
            let code = {
                let guard = lock()?;
                let Some(login) = guard.as_ref() else {
                    return Ok(());
                };
                if stop.is_cancelled() {
                    return Ok(());
                }
                if login.snapshot["status"] == "need_verifycode" && login.code.is_empty() {
                    None
                } else {
                    Some(login.code.clone())
                }
            };
            let Some(code) = code else {
                wake.notified().await;
                continue;
            };
            let v = self
                .channels
                .wx_client
                .poll(&base, &qr, &code)
                .await
                .map_err(|_| "查询扫码状态失败，请检查网络连接后重试")?;
            let status = field(&v, "status");
            let mut refresh = None;
            if matches!(status, "expired" | "verify_code_blocked") && count < 3 {
                let tokens = self.runs.queue.weixin_tokens().map_err(|_| REFRESH)?;
                let (key, url) = self
                    .channels
                    .wx_client
                    .qr(&tokens)
                    .await
                    .map_err(|_| REFRESH)?;
                qr = key;
                refresh = Some(url);
                base.clear();
                count += 1;
            }
            {
                // The same lock fences cancellation, credential writes and the visible login state.
                let mut current = lock()?;
                let Some(login) = current.as_mut() else {
                    return Ok(());
                };
                if stop.is_cancelled() {
                    return Ok(());
                }
                match status {
                    "" | "wait" => login.update(self, "wait", "等待手机微信扫码"),
                    "scaned" => login.update(self, "scaned", "已扫码，请在手机微信上确认连接"),
                    "need_verifycode" => login.update(
                        self,
                        status,
                        if code.is_empty() {
                            "请输入手机微信上显示的数字以继续连接"
                        } else {
                            "输入的数字不匹配，请重新输入手机微信上显示的数字"
                        },
                    ),
                    "scaned_but_redirect" => {
                        let host = field(&v, "redirect_host");
                        if !host.is_empty() {
                            base = format!("https://{host}");
                        }
                        login.update(self, "scaned", "已扫码，正在完成区域验证…")
                    }
                    "expired" | "verify_code_blocked" => {
                        let blocked = status == "verify_code_blocked";
                        let Some(url) = refresh else {
                            login.update(
                                self,
                                "expired",
                                if blocked {
                                    "多次输入验证码错误，请稍后重试"
                                } else {
                                    "二维码多次过期，请重新获取"
                                },
                            );
                            return Ok(());
                        };
                        login.snapshot["qrcodeUrl"] = json!(url);
                        login.snapshot["refreshCount"] = json!(count);
                        login.update(
                            self,
                            "wait",
                            if blocked {
                                "验证码多次错误，已自动刷新二维码，请重新扫码"
                            } else {
                                "二维码已过期，已自动刷新，请重新扫码"
                            },
                        )
                    }
                    "binded_redirect" => {
                        self.weixin_reconnect()
                            .map_err(|_| "恢复已绑定微信连接失败")?;
                        login.update(
                            self,
                            "already_connected",
                            "该微信已连接过当前 Tuka，已恢复连接",
                        );
                        return Ok(());
                    }
                    "confirmed" => {
                        let bot = tuka_channels::id(&v, "ilink_bot_id");
                        let peer = tuka_channels::id(&v, "ilink_user_id");
                        let token = field(&v, "bot_token");
                        if bot.is_empty() || token.is_empty() {
                            return Err("微信确认成功但未返回完整的机器人凭据");
                        }
                        let root = match field(&v, "baseurl") {
                            "" => BASE,
                            x => x,
                        };
                        self.runs
                            .queue
                            .bind_weixin(&bot, &peer, token, root, CDN)
                            .map_err(|_| "保存微信登录凭据失败")?;
                        self.reload_weixin().map_err(|_| "启动微信连接失败")?;
                        login.snapshot["accountId"] = json!(bot);
                        login.snapshot["ilinkUserId"] = json!(peer);
                        login.update(self, "confirmed", "微信连接成功");
                        return Ok(());
                    }
                    _ => {}
                }
            }
            sleep(Duration::from_secs(1)).await;
        }
    }
}
