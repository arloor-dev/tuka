//! iLink 2.4.10. Keep QR state out of the authenticated client.
use crate::{Error, Result, field, response};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{RequestBuilder, Url};
use serde_json::{Value, json};
use std::time::Duration;
use tuka_host::proxy::Pool;

mod media;
pub const BASE: &str = "https://ilinkai.weixin.qq.com";
pub const CDN: &str = "https://novac2c.cdn.weixin.qq.com/c2c";
const VERSION: &str = "2.4.10";
const LONG: Duration = Duration::from_secs(35);

#[derive(Clone)]
pub struct Service {
    http: Pool,
    info: Value,
    base: String,
}
#[derive(Clone)]
pub struct Bot {
    service: Service,
    base: String,
    cdn: String,
    token: String,
}
fn url(base: &str, path: &str) -> Result<Url> {
    let u = Url::parse(&format!("{}/{}", base.trim_end_matches('/'), path))
        .map_err(|_| Error::Protocol)?;
    if !matches!(u.scheme(), "https" | "http") || !u.username().is_empty() || u.password().is_some()
    {
        return Err(Error::Protocol);
    }
    Ok(u)
}
fn common(r: RequestBuilder) -> RequestBuilder {
    r.header("iLink-App-Id", "bot").header(
        "iLink-App-ClientVersion",
        (2u32 << 16 | 4 << 8 | 10).to_string(),
    )
}
impl Service {
    pub fn new(http: Pool, agent: &str) -> Self {
        Self {
            http,
            info: json!({"channel_version":VERSION,"bot_agent":agent}),
            base: BASE.into(),
        }
    }
    async fn post(&self, u: Url) -> Result<RequestBuilder> {
        let n = getrandom::u32().map_err(|_| Error::Transport)?;
        Ok(common(self.http.client().await?.post(u))
            .header("AuthorizationType", "ilink_bot_token")
            .header("X-WECHAT-UIN", STANDARD.encode(n.to_string()))
            .timeout(Duration::from_secs(15)))
    }
    pub async fn qr(&self, tokens: &[String]) -> Result<(String, String)> {
        let u = url(&self.base, "ilink/bot/get_bot_qrcode?bot_type=3")?;
        let v = response(
            self.post(u)
                .await?
                .json(&json!({"local_token_list":tokens})),
        )
        .await?;
        let (key, img) = (field(&v, "qrcode"), field(&v, "qrcode_img_content"));
        if key.is_empty() || img.is_empty() {
            return Err(Error::Protocol);
        }
        Ok((key.into(), img.into()))
    }
    pub async fn poll(&self, base: &str, qr: &str, verify: &str) -> Result<Value> {
        let mut u = url(
            if base.is_empty() { &self.base } else { base },
            "ilink/bot/get_qrcode_status",
        )?;
        u.query_pairs_mut().append_pair("qrcode", qr);
        if !verify.is_empty() {
            u.query_pairs_mut().append_pair("verify_code", verify);
        }
        match response(common(self.http.client().await?.get(u)).timeout(LONG)).await {
            Err(Error::Timeout | Error::Http(504 | 524)) => Ok(json!({"status":"wait"})),
            other => other,
        }
    }
    pub fn bot(&self, base: &str, cdn: &str, token: &str) -> Bot {
        Bot {
            service: self.clone(),
            base: if base.is_empty() {
                self.base.clone()
            } else {
                base.into()
            },
            cdn: if cdn.is_empty() {
                CDN.into()
            } else {
                cdn.into()
            },
            token: token.into(),
        }
    }
}

impl Bot {
    async fn call(&self, path: &str, mut body: Value, timeout: Duration) -> Result<Value> {
        let u = url(&self.base, &format!("ilink/bot/{path}"))?;
        body["base_info"] = self.service.info.clone();
        let req = self
            .service
            .post(u)
            .await?
            .bearer_auth(&self.token)
            .timeout(timeout)
            .json(&body);
        let value = response(req).await?;
        for k in ["errcode", "ret"] {
            if let Some(n) = value[k].as_i64().filter(|n| *n != 0) {
                return Err(Error::Api(n));
            }
        }
        Ok(value)
    }
    pub async fn notify(&self, start: bool) -> Result<()> {
        self.call(
            if start {
                "msg/notifystart"
            } else {
                "msg/notifystop"
            },
            json!({}),
            Duration::from_secs(10),
        )
        .await?;
        Ok(())
    }
    pub async fn updates(&self, cursor: &str, ms: u64) -> Result<Value> {
        let timeout = if ms == 0 {
            LONG
        } else {
            Duration::from_millis(ms)
        };
        match self
            .call("getupdates", json!({"get_updates_buf":cursor}), timeout)
            .await
        {
            Err(Error::Timeout) => Ok(json!({"get_updates_buf":cursor})),
            other => other,
        }
    }
    pub async fn ticket(&self, peer: &str, context: &str) -> Result<String> {
        let mut v = json!({"ilink_user_id":peer});
        if !context.is_empty() {
            v["context_token"] = json!(context)
        }
        let ticket = self.call("getconfig", v, Duration::from_secs(10)).await?;
        Ok(field(&ticket, "typing_ticket").into())
    }
    pub async fn typing(&self, peer: &str, ticket: &str, active: bool) -> Result<()> {
        self.call(
            "sendtyping",
            json!({"ilink_user_id":peer,"typing_ticket":ticket,"status":if active{1}else{2}}),
            Duration::from_secs(10),
        )
        .await?;
        Ok(())
    }
    pub async fn send(&self, peer: &str, context: &str, item: Value) -> Result<String> {
        let mut msg = json!({"to_user_id":peer,"client_id":format!("tuka-wx-{}",uuid::Uuid::new_v4()),"message_type":2,"message_state":2,"item_list":[item]});
        if !context.is_empty() {
            msg["context_token"] = json!(context)
        }
        let receipt = self
            .call("sendmessage", json!({"msg":msg}), Duration::from_secs(15))
            .await?;
        Ok(crate::id(&receipt, "message_id"))
    }
}
pub fn text(s: &str) -> Value {
    json!({"type":1,"text_item":{"text":s.trim()}})
}
mod markdown;
pub use markdown::{Part, parts};
