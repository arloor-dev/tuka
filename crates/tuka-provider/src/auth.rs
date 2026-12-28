//! Explicitly provisioned refresh grants, isolated from the Go account store.
//! A provider never obtains an issuer, redirect or client ID from the model.
use super::{Client, Config, Credentials, Profile, Provider, Token, Url};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use tuka_runtime::{Documents, Error, Result, Scope, async_trait};
use zeroize::{ZeroizeOnDrop, Zeroizing};

mod google;
mod vertex;

const OPENAI: &str = "https://auth.openai.com/api/accounts/oauth/token";
const RESOURCE: &str = "https://api.openai.com/v1";
const GOOGLE: &str = "https://oauth2.googleapis.com/token";
const KEY: &str = "refresh.v1";
const MAX: usize = 64 << 10;

#[derive(Serialize, Deserialize, ZeroizeOnDrop)]
struct Grant {
    issuer: String,
    client_id: String,
    client_secret: String,
    refresh_token: String,
    access_token: String,
    expires: u64,
    exchanging: bool,
}
#[derive(Deserialize, ZeroizeOnDrop)]
struct Issued {
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    expires_in: u64,
    #[serde(default)]
    token_type: String,
}
fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Error::Auth)
}
fn valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX && value.bytes().all(|b| b.is_ascii_graphic())
}
async fn read_issued(mut response: reqwest::Response) -> Result<Issued> {
    if !response.status().is_success() {
        return Err(Error::Auth);
    }
    let mut data = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Auth)? {
        if chunk.len() + data.len() > MAX {
            return Err(Error::Auth);
        }
        data.extend_from_slice(&chunk);
    }
    let issued: Issued = serde_json::from_slice(&data).map_err(|_| Error::Auth)?;
    if !valid(&issued.access_token)
        || issued.expires_in == 0
        || !issued.token_type.is_empty() && !issued.token_type.eq_ignore_ascii_case("bearer")
    {
        return Err(Error::Auth);
    }
    Ok(issued)
}
fn issuer_client() -> tuka_host::proxy::Pool {
    tuka_host::proxy::Pool::new(false, || {
        Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
    })
}
struct Account {
    slot: String,
    endpoint: Url,
    client: tuka_host::proxy::Pool,
    docs: Arc<dyn Documents>,
    scope: Scope,
    single: Mutex<()>,
}
impl Account {
    fn load(&self) -> Result<Option<(u64, Grant)>> {
        let Some(doc) = self.docs.get(&self.scope, KEY)? else {
            return Ok(None);
        };
        let raw = Zeroizing::new(doc.body);
        let record: Grant = serde_json::from_slice(&raw).map_err(|_| Error::Storage)?;
        if record.issuer != self.endpoint.as_str()
            || !valid(&record.client_id)
            || !valid(&record.refresh_token)
        {
            return Err(Error::Auth);
        }
        Ok(Some((doc.revision, record)))
    }
    fn save(&self, rev: u64, grant: &Grant) -> Result<u64> {
        let bytes = Zeroizing::new(serde_json::to_vec(grant).map_err(|_| Error::Storage)?);
        self.docs.put(&self.scope, KEY, rev, &bytes)
    }
    fn open(cfg: &Config, slot: &str, docs: Arc<dyn Documents>, prefix: &str) -> Result<Self> {
        if !docs.encrypted() || slot.len() > 128 || !super::valid_segment(slot) {
            return Err(Error::Denied);
        }
        let base = Url::parse(&cfg.base_url).map_err(|_| Error::Config)?;
        let issuer = match cfg.profile {
            Profile::Oauth if base.as_str().trim_end_matches('/') == RESOURCE => OPENAI,
            Profile::Vertex if vertex::permitted(cfg, &base) => GOOGLE,
            _ => return Err(Error::Denied),
        };
        let endpoint = Url::parse(issuer).map_err(|_| Error::Config)?;
        let scope = Scope {
            app: "tuka-provider".into(),
            user: "local".into(),
            session: slot.into(),
            agent: "oauth".into(),
        };
        let account = Self {
            slot: slot.into(),
            endpoint,
            docs,
            scope,
            single: Mutex::new(()),
            client: issuer_client(),
        };
        if account.load()?.is_none() {
            let env = |suffix: &str| {
                std::env::var(format!("{prefix}_OAUTH_{suffix}")).unwrap_or_default()
            };
            let grant = Grant {
                issuer: issuer.into(),
                client_id: env("CLIENT_ID"),
                client_secret: if issuer == GOOGLE {
                    env("CLIENT_SECRET")
                } else {
                    String::new()
                },
                refresh_token: env("REFRESH_TOKEN"),
                access_token: String::new(),
                expires: 0,
                exchanging: false,
            };
            if !valid(&grant.client_id)
                || !valid(&grant.refresh_token)
                || (!grant.client_secret.is_empty() && !valid(&grant.client_secret))
            {
                return Err(Error::Auth);
            }
            account.save(0, &grant)?;
        }
        Ok(account)
    }
    async fn resolve(&self, rejected: Option<&str>) -> Result<String> {
        let _guard = self.single.lock().await;
        let (revision, mut grant) = self.load()?.ok_or(Error::Auth)?;
        if grant.exchanging {
            return Err(Error::Auth);
        }
        if valid(&grant.access_token)
            && grant.expires > now()?.saturating_add(60)
            && rejected != Some(grant.access_token.as_str())
        {
            return Ok(grant.access_token.clone());
        }
        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("client_id", &grant.client_id),
            ("refresh_token", &grant.refresh_token),
        ];
        if grant.issuer == OPENAI {
            form.push(("resource", RESOURCE))
        } else if !grant.client_secret.is_empty() {
            form.push(("client_secret", &grant.client_secret))
        }
        let client = self.client.client().await.map_err(|_| Error::Transport)?;
        let request = client
            .post(self.endpoint.clone())
            .form(&form)
            .build()
            .map_err(|_| Error::Auth)?;
        // A concurrent client must lose the revision race *before* contacting
        // the issuer. Never replay a possibly rotated grant after a crash.
        grant.exchanging = true;
        let pending = self.save(revision, &grant)?;
        let response = match client.execute(request).await {
            Ok(response) => response,
            Err(e) if e.is_connect() => {
                grant.exchanging = false;
                self.save(pending, &grant)?;
                return Err(Error::Transport);
            }
            Err(_) => return Err(Error::Auth),
        };
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            grant.exchanging = false;
            self.save(pending, &grant)?;
            return Err(Error::RateLimit(None));
        }
        let mut issued = read_issued(response).await?;
        if !issued.refresh_token.is_empty() {
            if !valid(&issued.refresh_token) {
                return Err(Error::Auth);
            }
            std::mem::swap(&mut grant.refresh_token, &mut issued.refresh_token)
        }
        std::mem::swap(&mut grant.access_token, &mut issued.access_token);
        grant.expires = now()?.checked_add(issued.expires_in).ok_or(Error::Auth)?;
        grant.exchanging = false;
        self.save(pending, &grant)?;
        Ok(grant.access_token.clone())
    }
}
#[async_trait]
impl Credentials for Account {
    fn binding(&self) -> Option<&str> {
        Some(&self.slot)
    }
    async fn token(&self) -> Result<String> {
        self.resolve(None).await
    }
    async fn refresh(&self, rejected: &str) -> Result<Option<String>> {
        self.resolve(Some(rejected)).await.map(Some)
    }
}

impl Provider {
    pub fn from_env(
        cfg: Config,
        slot: Option<&str>,
        storage: Option<Arc<dyn Documents>>,
    ) -> Result<Self> {
        Self::from_environment(cfg, slot, storage, "TUKA")
    }

    pub(crate) fn from_environment(
        cfg: Config,
        slot: Option<&str>,
        storage: Option<Arc<dyn Documents>>,
        prefix: &str,
    ) -> Result<Self> {
        let account = std::env::var_os(format!("{prefix}_VERTEX_SERVICE_ACCOUNT_JSON"));
        let credentials: Arc<dyn Credentials> = if let Some(raw) = account {
            let raw = Zeroizing::new(raw.into_string().map_err(|_| Error::Config)?);
            if slot.is_some()
                || std::env::var_os(format!("{prefix}_MODEL_TOKEN")).is_some_and(|s| !s.is_empty())
            {
                return Err(Error::Config);
            }
            Arc::new(vertex::ServiceAccount::open(&cfg, &raw)?)
        } else if let Some(slot) = slot {
            Arc::new(Account::open(
                &cfg,
                slot,
                storage.ok_or(Error::Denied)?,
                prefix,
            )?)
        } else {
            Arc::new(Token(
                std::env::var(format!("{prefix}_MODEL_TOKEN")).unwrap_or_default(),
            ))
        };
        Self::new(cfg, credentials)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tuka_store::{Key, Store};

    #[tokio::test]
    async fn rotate_once_across_concurrent_rejections_and_block_ambiguous_replay() {
        let root = tempfile::tempdir().unwrap();
        let plain = Arc::new(Store::open(root.path().join("plain"), None).unwrap());
        let cfg = Config::new(Profile::Oauth, RESOURCE, "local", "fixture");
        assert!(matches!(
            Account::open(&cfg, "local", plain, "TUKA"),
            Err(Error::Denied)
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Url::parse(&format!(
            "http://{}/refresh",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let app = Router::new().route(
            "/refresh",
            post(move |body: String| async move {
                assert!(body.contains("refresh_token=synthetic1"));
                count.fetch_add(1, Ordering::SeqCst);
                Json(
                    json!({"access_token":"issued","refresh_token":"synthetic2","expires_in":3600}),
                )
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let docs =
            Arc::new(Store::open(root.path().join("vault"), Some(&Key::new([7; 32]))).unwrap());
        let grant = Grant {
            issuer: endpoint.to_string(),
            client_id: "fixture".into(),
            client_secret: String::new(),
            refresh_token: "synthetic1".into(),
            access_token: "old".into(),
            expires: now().unwrap() + 3600,
            exchanging: false,
        };
        let scope = Scope {
            app: "test".into(),
            user: "local".into(),
            session: "one".into(),
            agent: "issuer".into(),
        };
        let account = Account {
            slot: "one".into(),
            endpoint,
            client: tuka_host::proxy::Pool::new(true, Client::builder),
            docs,
            scope,
            single: Mutex::new(()),
        };
        account.save(0, &grant).unwrap();
        let (a, b) = tokio::join!(account.refresh("old"), account.refresh("old"));
        assert_eq!(a.unwrap().as_deref(), Some("issued"));
        assert_eq!(b.unwrap().as_deref(), Some("issued"));
        let (revision, mut stored) = account.load().unwrap().unwrap();
        assert!(stored.refresh_token == "synthetic2");
        stored.exchanging = true;
        account.save(revision, &stored).unwrap();
        assert!(matches!(account.token().await, Err(Error::Auth)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        server.abort();
    }
}
