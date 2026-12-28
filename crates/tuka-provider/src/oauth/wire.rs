use super::*;
use reqwest::{RequestBuilder, Url};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(super) struct Endpoints {
    pub authorize: String,
    pub token: String,
    pub revoke: String,
    keys: String,
}
impl Endpoints {
    fn default_for(issuer: &str) -> Self {
        Self {
            authorize: format!("{issuer}/api/accounts/authorize"),
            token: format!("{issuer}/api/accounts/oauth/token"),
            revoke: format!("{issuer}/api/accounts/oauth/revoke"),
            keys: format!("{issuer}/.well-known/jwks.json"),
        }
    }
}
async fn request(req: RequestBuilder) -> Result<(u16, Value)> {
    request_limit(req, 1 << 20).await
}
pub(super) async fn request_limit(req: RequestBuilder, limit: usize) -> Result<(u16, Value)> {
    let mut r = req
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| Error::Transport)?;
    let status = r.status().as_u16();
    let mut raw = zeroize::Zeroizing::new(vec![]);
    while let Some(chunk) = r.chunk().await.map_err(|_| Error::Transport)? {
        if raw.len() + chunk.len() > limit {
            return Err(Error::Transport);
        }
        raw.extend_from_slice(&chunk);
    }
    match serde_json::from_slice(&raw) {
        Ok(v) => Ok((status, v)),
        Err(_) if !(200..300).contains(&status) => Ok((status, Value::Null)),
        Err(_) => Err(Error::Transport),
    }
}
pub(super) struct Wire {
    pub client: tuka_host::proxy::Pool,
    issuer: String,
    discovery: tokio::sync::Mutex<Option<(Instant, Endpoints)>>,
    keys: tokio::sync::Mutex<Option<(Instant, Value)>>,
}
impl Wire {
    pub(super) fn new(issuer: &str) -> Result<Self> {
        if issuer != ISSUER && (!cfg!(test) || !issuer.starts_with("http://127.0.0.1:")) {
            return Err(Error::Denied);
        }
        let client = tuka_host::proxy::Pool::new(issuer != ISSUER, || {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
        });
        Ok(Self {
            issuer: issuer.into(),
            client,
            discovery: Default::default(),
            keys: Default::default(),
        })
    }
    async fn discover(&self) -> Result<Endpoints> {
        let (code, v) = request(
            self.client
                .client()
                .await
                .map_err(|_| Error::Transport)?
                .get(format!("{}/.well-known/openid-configuration", self.issuer)),
        )
        .await?;
        if code != 200
            || !v.is_object()
            || !text(&v, "issuer").is_empty()
                && text(&v, "issuer").trim_end_matches('/') != self.issuer
        {
            return Err(Error::Auth);
        }
        let origin = Url::parse(&self.issuer)
            .map_err(|_| Error::Config)?
            .origin();
        let mut d = Endpoints::default_for(&self.issuer);
        for (name, item) in [
            ("authorization_endpoint", &mut d.authorize),
            ("token_endpoint", &mut d.token),
            ("revocation_endpoint", &mut d.revoke),
            ("jwks_uri", &mut d.keys),
        ] {
            if !text(&v, name).is_empty() {
                let u = Url::parse(text(&v, name)).map_err(|_| Error::Auth)?;
                if u.origin() != origin
                    || !u.username().is_empty()
                    || u.password().is_some()
                    || u.fragment().is_some()
                {
                    return Err(Error::Auth);
                }
                *item = u.to_string()
            }
        }
        Ok(d)
    }
    pub(super) async fn endpoints(&self) -> Endpoints {
        let mut cached = self.discovery.lock().await;
        if let Some((at, d)) = &*cached
            && at.elapsed() < Duration::from_secs(1800)
        {
            return d.clone();
        }
        match self.discover().await {
            Ok(d) => {
                *cached = Some((Instant::now(), d.clone()));
                d
            }
            Err(_) => Endpoints::default_for(&self.issuer),
        }
    }
    async fn keys(&self, force: bool) -> Result<Value> {
        let mut cached = self.keys.lock().await;
        if !force
            && let Some((at, k)) = &*cached
            && at.elapsed() < Duration::from_secs(900)
        {
            return Ok(k.clone());
        }
        let (code, v) = request(
            self.client
                .client()
                .await
                .map_err(|_| Error::Transport)?
                .get(self.endpoints().await.keys),
        )
        .await?;
        if code != 200 || !v["keys"].is_array() {
            return Err(Error::Auth);
        }
        *cached = Some((Instant::now(), v.clone()));
        Ok(v)
    }
    pub(super) async fn identity(&self, raw: &str, client: &str, nonce: &str) -> Result<Identity> {
        let (body, sig) = raw.rsplit_once('.').ok_or(Error::Auth)?;
        let (hdr, claims) = body.split_once('.').ok_or(Error::Auth)?;
        let hdr: Value = decode_part(hdr)?;
        if text(&hdr, "alg") != "RS256" {
            return Err(Error::Auth);
        }
        let kid = text(&hdr, "kid");
        let sig = URL_SAFE_NO_PAD.decode(sig).map_err(|_| Error::Auth)?;
        for retry in [false, true] {
            let doc = self.keys(retry).await?;
            if doc["keys"].as_array().ok_or(Error::Auth)?.iter().any(|k| {
                if text(k, "kty") != "RSA" || !kid.is_empty() && text(k, "kid") != kid {
                    return false;
                }
                let (Ok(n), Ok(e)) = (
                    URL_SAFE_NO_PAD.decode(text(k, "n")),
                    URL_SAFE_NO_PAD.decode(text(k, "e")),
                ) else {
                    return false;
                };
                use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
                RsaPublicKeyComponents { n, e }
                    .verify(&RSA_PKCS1_2048_8192_SHA256, body.as_bytes(), &sig)
                    .is_ok()
            }) {
                let c = decode_part(claims)?;
                let aud = &c["aud"];
                let many = aud.as_array().is_some_and(|v| v.len() > 1);
                if text(&c, "sub").is_empty()
                    || text(&c, "iss").trim_end_matches('/') != self.issuer
                    || !(aud == client
                        || aud
                            .as_array()
                            .is_some_and(|v| v.iter().any(|id| id == client)))
                    || (many || !text(&c, "azp").is_empty()) && text(&c, "azp") != client
                    || c["exp"].as_i64().unwrap_or(0) < now() - 120
                    || !nonce.is_empty() && text(&c, "nonce") != nonce
                {
                    return Err(Error::Auth);
                }
                let auth = &c["https://api.openai.com/auth"];
                return Ok(Identity {
                    sub: text(&c, "sub").into(),
                    chatgpt_account_id: text(auth, "chatgpt_account_id").into(),
                    plan_type: text(auth, "chatgpt_plan_type").into(),
                    email: text(&c, "email").into(),
                    name: text(&c, "name").into(),
                });
            }
        }
        Err(Error::Auth)
    }
    pub(super) async fn exchange(&self, form: &[(&str, &str)]) -> Result<Value> {
        let (code, t) = request(
            self.client
                .client()
                .await
                .map_err(|_| Error::Transport)?
                .post(self.endpoints().await.token)
                .form(form),
        )
        .await?;
        if !(200..300).contains(&code) {
            return Err(
                if code == 401
                    || matches!(
                        text(&t, "error"),
                        "invalid_grant"
                            | "invalid_client"
                            | "unauthorized_client"
                            | "access_denied"
                            | "invalid_refresh_token"
                            | "token_expired"
                            | "refresh_token_expired"
                            | "refresh_token_invalidated"
                            | "refresh_token_reused"
                    )
                {
                    Error::Auth
                } else {
                    Error::Transport
                },
            );
        }
        if text(&t, "access_token").is_empty() && text(&t, "id_token").is_empty() {
            return Err(Error::Transport);
        }
        Ok(t)
    }
    pub(super) async fn revoke(&self, a: &Account) {
        if a.client_id.is_empty() || a.refresh_token.is_empty() {
            return;
        }
        let endpoint = self.endpoints().await.revoke;
        for _ in 0..2 {
            if let Ok(client) = self.client.client().await
                && let Ok(res) = client
                    .post(&endpoint)
                    .form(&[
                        ("token", &a.refresh_token[..]),
                        ("token_type_hint", "refresh_token"),
                        ("client_id", &a.client_id),
                    ])
                    .send()
                    .await
                && !res.status().is_server_error()
            {
                break;
            }
        }
    }
}
pub(super) fn decode_part(raw: &str) -> Result<Value> {
    let bytes = URL_SAFE_NO_PAD.decode(raw).map_err(|_| Error::Auth)?;
    serde_json::from_slice(&bytes).map_err(|_| Error::Auth)
}
