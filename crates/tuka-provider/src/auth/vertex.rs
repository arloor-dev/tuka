//! An explicitly supplied Vertex service account, with a fixed OAuth issuer.
//! No ADC scan, metadata lookup or URL taken from credential JSON.
use super::*;
use aws_lc_rs::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_SHA256, RsaKeyPair},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rustls_pki_types::{PrivatePkcs8KeyDer, pem::PemObject};
use serde_json::json;
use sha2::{Digest, Sha256};

const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

pub(super) fn permitted(cfg: &Config, base: &Url) -> bool {
    cfg.profile == Profile::Vertex
        && cfg.project.is_some()
        && base.scheme() == "https"
        && base.port().is_none()
        && base.path() == "/"
        && base.query().is_none()
        && base.fragment().is_none()
        && base.username().is_empty()
        && base.password().is_none()
        && base.host_str().is_some_and(|host| {
            host == "aiplatform.googleapis.com"
                || host
                    .strip_suffix("-aiplatform.googleapis.com")
                    .is_some_and(|prefix| {
                        !prefix.is_empty()
                            && prefix
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    })
        })
}

#[derive(Deserialize, ZeroizeOnDrop)]
struct Identity {
    #[serde(rename = "type")]
    kind: String,
    client_email: String,
    private_key: String,
    private_key_id: String,
    #[serde(default)]
    token_uri: String,
}

pub(super) struct ServiceAccount {
    key: RsaKeyPair,
    email: String,
    key_id: String,
    binding: String,
    client: tuka_host::proxy::Pool,
    endpoint: Url,
    cached: Mutex<(Zeroizing<String>, u64)>,
}
impl ServiceAccount {
    pub(super) fn open(cfg: &Config, raw: &str) -> Result<Self> {
        if !permitted(cfg, &Url::parse(&cfg.base_url).map_err(|_| Error::Config)?) {
            return Err(Error::Denied);
        }
        if raw.len() > MAX {
            return Err(Error::Config);
        }
        let mut sa: Identity = serde_json::from_str(raw).map_err(|_| Error::Config)?;
        if sa.kind != "service_account"
            || !valid(&sa.client_email)
            || !sa.client_email.contains('@')
            || !valid(&sa.private_key_id)
            || (!sa.token_uri.is_empty() && sa.token_uri != GOOGLE)
        {
            return Err(Error::Config);
        }
        let der = Zeroizing::new(
            PrivatePkcs8KeyDer::from_pem_slice(sa.private_key.as_bytes())
                .map_err(|_| Error::Config)?,
        );
        let key = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).map_err(|_| Error::Config)?;
        // Key rotation within one account does not change replay identity.
        let binding = format!(
            "vertex-account:{:x}",
            Sha256::digest(sa.client_email.as_bytes())
        );
        Ok(Self {
            key,
            email: std::mem::take(&mut sa.client_email),
            key_id: std::mem::take(&mut sa.private_key_id),
            binding,
            client: issuer_client(),
            endpoint: Url::parse(GOOGLE).map_err(|_| Error::Config)?,
            cached: Mutex::new((Zeroizing::new(String::new()), 0)),
        })
    }

    fn assertion(&self, iat: u64) -> Result<Zeroizing<String>> {
        let header = json!({"alg":"RS256","typ":"JWT","kid":self.key_id});
        let payload = json!({"iss":self.email,"aud":GOOGLE,"scope":SCOPE,"iat":iat,"exp":iat+3600});
        let encoded = |v: serde_json::Value| URL_SAFE_NO_PAD.encode(v.to_string().as_bytes());
        let mut jwt = Zeroizing::new(format!("{}.{}", encoded(header), encoded(payload)));
        let mut signature = Zeroizing::new(vec![0; self.key.public_modulus_len()]);
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                jwt.as_bytes(),
                &mut signature,
            )
            .map_err(|_| Error::Auth)?;
        jwt.push('.');
        URL_SAFE_NO_PAD.encode_string(&*signature, &mut jwt);
        Ok(jwt)
    }

    async fn resolve(&self, rejected: Option<&str>) -> Result<String> {
        let mut cache = self.cached.lock().await;
        let time = now()?;
        if cache.1 > time.saturating_add(60) && Some(cache.0.as_str()) != rejected {
            return Ok(cache.0.to_string());
        }
        cache.1 = 0;
        let jwt = self.assertion(time)?;
        let response = self
            .client
            .client()
            .await
            .map_err(|_| Error::Transport)?
            .post(self.endpoint.clone())
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", jwt.as_str()),
            ])
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            return Err(Error::RateLimit(None));
        }
        let mut issued = read_issued(response).await?;
        cache.0 = Zeroizing::new(std::mem::take(&mut issued.access_token));
        cache.1 = time.saturating_add(issued.expires_in.min(3600));
        Ok(cache.0.to_string())
    }
}
#[async_trait]
impl Credentials for ServiceAccount {
    fn binding(&self) -> Option<&str> {
        Some(&self.binding)
    }
    async fn token(&self) -> Result<String> {
        self.resolve(None).await
    }
    async fn refresh(&self, rejected: &str) -> Result<Option<String>> {
        self.resolve(Some(rejected)).await.map(Some)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::{
        encoding::{AsDer, Pkcs8V1Der},
        rsa::KeySize,
        signature::{KeyPair, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey},
    };
    use axum::{Form, Json, Router, routing::post};
    use std::{
        collections::HashMap,
        sync::atomic::{AtomicUsize, Ordering},
    };
    #[tokio::test]
    async fn sign_exchange_share_and_refresh() {
        let key = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        let der: Pkcs8V1Der<'_> = key.as_der().unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{b64}\n-----END PRIVATE KEY-----\n");
        let mut raw = json!({"type":"service_account","client_email":"fixture@example.test","private_key":pem,"private_key_id":"test","token_uri":GOOGLE});
        let mut cfg = Config::new(
            Profile::Vertex,
            "https://aiplatform.googleapis.com",
            "test",
            "fixture",
        );
        assert!(matches!(
            ServiceAccount::open(&cfg, &raw.to_string()),
            Err(Error::Denied)
        ));
        cfg.project = Some("project".to_owned());
        let mut account = ServiceAccount::open(&cfg, &raw.to_string()).unwrap();
        raw["token_uri"] = json!("https://other.example.test");
        assert!(matches!(
            ServiceAccount::open(&cfg, &raw.to_string()),
            Err(Error::Config)
        ));
        assert!(!account.binding().unwrap().contains("example"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        account.endpoint =
            Url::parse(&format!("http://{}/token", listener.local_addr().unwrap())).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let public = key.public_key().as_ref().to_vec();
        let api=Router::new().route("/token",post(move |Form(form):Form<HashMap<String,String>>|{
            let count=count.clone();let public=public.clone();
            async move{
                let (bytes,signature)=form["assertion"].rsplit_once('.').unwrap();
                UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256,public).verify(bytes.as_bytes(),&URL_SAFE_NO_PAD.decode(signature).unwrap()).unwrap();
                let (_,body)=bytes.split_once('.').unwrap();
                let claims:serde_json::Value=serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body).unwrap()).unwrap();
                assert_eq!(claims["aud"],GOOGLE);
                assert_eq!(claims["scope"],SCOPE);
                assert_eq!(claims["iss"],"fixture@example.test");
                let id=count.fetch_add(1,Ordering::SeqCst);
                Json(json!({"access_token":format!("issued{id}"),"expires_in":3600,"token_type":"Bearer"}))
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
        assert_eq!(account.token().await.unwrap(), "issued0");
        let (first, second) = tokio::join!(account.refresh("issued0"), account.refresh("issued0"));
        assert_eq!(first.unwrap().unwrap(), "issued1");
        assert_eq!(second.unwrap().unwrap(), "issued1");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        server.abort();
    }
}
