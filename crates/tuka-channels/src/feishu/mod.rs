//! Feishu internal app API. Never expose secrets, signed gateway URLs, or
//! tenant access tokens in daemon error messages or persisted route metadata.
use super::*;
use reqwest::{Client as Http, Method, RequestBuilder};
use serde_json::json;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
mod cards;
mod gateway;
pub use cards::{Card, CardReceipt, Target, images};
pub use gateway::{Event, Reconnect, Socket};

const BASE: &str = "https://open.feishu.cn";
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub app: String,
    pub secret: String,
    pub unbound_dm: bool,
    pub groups: Vec<String>,
}
impl Config {
    pub fn enabled(&self) -> bool {
        !self.app.is_empty() && !self.secret.is_empty()
    }
}
struct Token {
    key: String,
    until: Instant,
}
#[derive(Clone)]
pub struct Client {
    http: tuka_host::proxy::Pool,
    cfg: Arc<Config>,
    token: Arc<Mutex<Option<Token>>>,
}
fn valid(id: &str) -> Result<&str> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))
        || matches!(id, "." | "..")
    {
        return Err(Error::Protocol);
    }
    Ok(id)
}
fn check(v: Value) -> Result<Value> {
    let code = v["code"].as_i64().ok_or(Error::Protocol)?;
    if code == 0 {
        Ok(v)
    } else {
        Err(Error::Api(code))
    }
}
impl Client {
    pub fn new(cfg: Config) -> Result<Self> {
        if !cfg.enabled() {
            return Err(Error::Protocol);
        }
        let http = tuka_host::proxy::Pool::new(false, || {
            Http::builder()
                .http1_only()
                .connect_timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
        });
        Ok(Self {
            http,
            cfg: Arc::new(cfg),
            token: Default::default(),
        })
    }
    pub fn config(&self) -> &Config {
        &self.cfg
    }
    async fn token(&self, rejected: Option<&str>) -> Result<String> {
        let mut guard = self.token.lock().await;
        if let Some(t) = guard.as_ref()
            && Some(t.key.as_str()) != rejected
            && t.until > Instant::now()
        {
            return Ok(t.key.clone());
        }
        let data = check(
            response(
                self.http
                    .client()
                    .await?
                    .post(format!(
                        "{BASE}/open-apis/auth/v3/tenant_access_token/internal"
                    ))
                    .json(&json!({"app_id":self.cfg.app,"app_secret":self.cfg.secret}))
                    .timeout(Duration::from_secs(15)),
            )
            .await?,
        )?;
        let key = field(&data, "tenant_access_token");
        if key.is_empty() {
            return Err(Error::Protocol);
        }
        let ttl = data["expire"].as_u64().unwrap_or(7200).saturating_sub(60);
        *guard = Some(Token {
            key: key.into(),
            until: Instant::now()
                .checked_add(Duration::from_secs(ttl))
                .ok_or(Error::Protocol)?,
        });
        Ok(key.into())
    }
    async fn request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        Ok(self
            .http
            .client()
            .await?
            .request(method, format!("{BASE}/open-apis/{path}"))
            .timeout(Duration::from_secs(30)))
    }
    async fn call(&self, method: Method, path: &str, payload: Option<Value>) -> Result<Value> {
        let mut token = self.token(None).await?;
        for attempt in 0..2 {
            let mut r = self
                .request(method.clone(), path)
                .await?
                .bearer_auth(&token);
            if let Some(body) = &payload {
                r = r.json(body)
            }
            let res = r.send().await?;
            // CardKit reports an active interaction as HTTP 400, not just
            // as an application error in a successful HTTP response.
            if res.status() == reqwest::StatusCode::BAD_REQUEST && path.starts_with("cardkit/") {
                let body = read_body(res, 8 << 20).await?;
                if let Ok(value) = serde_json::from_slice::<Value>(&body)
                    && let Err(e @ Error::Api(_)) = check(value)
                {
                    return Err(e);
                }
                return Err(Error::Http(400));
            }
            let result = read(res, 8 << 20).await.and_then(|body| {
                check(serde_json::from_slice(&body).map_err(|_| Error::Protocol)?)
            });
            match result {
                Err(Error::Api(99991661 | 99991663 | 99991668) | Error::Http(401))
                    if attempt == 0 =>
                {
                    token = self.token(Some(&token)).await?
                }
                other => return other,
            }
        }
        Err(Error::Protocol)
    }
    pub async fn bot_id(&self) -> Result<String> {
        let v = self.call(Method::GET, "bot/v3/info", None).await?;
        Ok(valid(field(&v["bot"], "open_id"))?.to_owned())
    }
    pub async fn download(&self, message: &str, key: &str) -> Result<Vec<u8>> {
        let path = format!(
            "im/v1/messages/{}/resources/{}?type=image",
            valid(message)?,
            valid(key)?
        );
        let r = self
            .request(Method::GET, &path)
            .await?
            .bearer_auth(self.token(None).await?)
            .send()
            .await?;
        read(r, 10 << 20).await
    }
    pub async fn upload(&self, bytes: Vec<u8>) -> Result<String> {
        use reqwest::multipart::{Form, Part};
        let form = Form::new()
            .text("image_type", "message")
            .part("image", Part::bytes(bytes).file_name("image"));
        let r = self
            .request(Method::POST, "im/v1/images")
            .await?
            .bearer_auth(self.token(None).await?)
            .multipart(form);
        let v = check(response(r).await?)?;
        Ok(valid(field(&v["data"], "image_key"))?.to_owned())
    }
}
mod incoming;
pub use incoming::{Inbound, member_text};
