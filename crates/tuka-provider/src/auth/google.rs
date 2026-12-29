//! Desktop Vertex uses Application Default Credentials or a selected file.
//! Build an account on first use so an unrelated connection remains usable
//! while the user is configuring Google authentication.
use super::*;
use google_cloud_auth::credentials::{self as auth, AccessTokenCredentials};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

struct AnonymousGateway;
#[async_trait]
impl Credentials for AnonymousGateway {
    async fn token(&self) -> Result<String> {
        Ok(String::new())
    }
    fn anonymous(&self) -> bool {
        true
    }
}
struct Application {
    file: Option<PathBuf>,
    project: Option<String>,
    slot: String,
    details: OnceLock<Details>,
    account: Mutex<Option<AccessTokenCredentials>>,
}
struct Details {
    project: String,
    quota: Option<String>,
}
fn field<'a>(raw: &'a Value, k: &str) -> Option<&'a str> {
    raw[k].as_str().map(str::trim).filter(|s| !s.is_empty())
}
fn metadata(path: &Path) -> Result<Value> {
    let stat = path.metadata().map_err(|_| Error::Auth)?;
    if !stat.is_file() {
        return Err(Error::Auth);
    }
    let bytes = Zeroizing::new(std::fs::read(path).map_err(|_| Error::Auth)?);
    serde_json::from_slice(&bytes).map_err(|_| Error::Auth)
}
impl Application {
    fn details(&self) -> Result<&Details> {
        if let Some(v) = self.details.get() {
            return Ok(v);
        }
        let item = if let Some(file) = &self.file {
            metadata(file)?
        } else {
            Value::Null
        };
        let quota = std::env::var("GOOGLE_CLOUD_QUOTA_PROJECT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| field(&item, "quota_project_id").map(str::to_owned));
        let project = self
            .project
            .clone()
            .or_else(|| field(&item, "project_id").map(str::to_owned))
            .or_else(|| quota.clone())
            .filter(|s| crate::valid_segment(s))
            .ok_or(Error::Auth)?;
        Ok(self.details.get_or_init(|| Details { project, quota }))
    }
    fn build(&self) -> Result<AccessTokenCredentials> {
        self.details()?;
        let Some(file) = &self.file else {
            return auth::Builder::default()
                .with_scopes([SCOPE])
                .build_access_token_credentials()
                .map_err(|_| Error::Auth);
        };
        let data = metadata(file)?;
        match field(&data, "type") {
            Some("service_account") => auth::service_account::Builder::new(data)
                .with_access_specifier(auth::service_account::AccessSpecifier::from_scopes([SCOPE]))
                .build_access_token_credentials(),
            Some("authorized_user") => auth::user_account::Builder::new(data)
                .with_scopes([SCOPE])
                .build_access_token_credentials(),
            Some("impersonated_service_account") => auth::impersonated::Builder::new(data)
                .with_scopes([SCOPE])
                .build_access_token_credentials(),
            Some("external_account") => auth::external_account::Builder::new(data)
                .with_scopes([SCOPE])
                .build_access_token_credentials(),
            _ => return Err(Error::Auth),
        }
        .map_err(|_| Error::Auth)
    }
    async fn resolve(&self, rejected: Option<&str>) -> Result<String> {
        let mut account = self.account.lock().await;
        if let Some(source) = account.as_ref() {
            let token = source.access_token().await.map_err(|_| Error::Auth)?.token;
            if rejected != Some(&token) {
                return Ok(token);
            }
        }
        let source = self.build()?;
        let token = source.access_token().await.map_err(|_| Error::Auth)?.token;
        *account = Some(source);
        Ok(token)
    }
}
#[async_trait]
impl Credentials for Application {
    fn binding(&self) -> Option<&str> {
        Some(&self.slot)
    }
    fn vertex_project(&self) -> Result<Option<&str>> {
        Ok(Some(&self.details()?.project))
    }
    fn quota_project(&self) -> Option<&str> {
        self.details.get().and_then(|d| d.quota.as_deref())
    }
    async fn token(&self) -> Result<String> {
        self.resolve(None).await
    }
    async fn refresh(&self, rejected: &str) -> Result<Option<String>> {
        self.resolve(Some(rejected)).await.map(Some)
    }
}

impl Provider {
    pub fn vertex(mut cfg: Config, api_key: &str, file: &str, home: &Path) -> Result<Self> {
        if cfg.profile != Profile::Vertex {
            return Err(Error::Config);
        }
        let custom = !cfg.base_url.trim().is_empty();
        if !custom {
            cfg.base_url = "https://aiplatform.googleapis.com".into()
        }
        if !api_key.is_empty() {
            cfg.project = None;
            return Self::new(cfg, Arc::new(Token(api_key.into())));
        }
        if cfg.project.is_none() && file.is_empty() {
            if !custom {
                return Err(Error::Config);
            }
            return Self::new(cfg, Arc::new(AnonymousGateway));
        }
        cfg.location = cfg.location.trim().to_ascii_lowercase();
        if cfg.location.is_empty() {
            cfg.location = "global".into()
        }
        if !crate::valid_segment(&cfg.location) {
            return Err(Error::Config);
        }
        if !custom {
            cfg.base_url = match cfg.location.as_str() {
                "global" => cfg.base_url,
                loc @ ("us" | "eu") => format!("https://aiplatform.{loc}.rep.googleapis.com"),
                loc => format!("https://{loc}-aiplatform.googleapis.com"),
            };
        }
        let path = if file.is_empty() {
            None
        } else if file == "~" {
            Some(home.to_owned())
        } else if let Some(s) = file.strip_prefix("~/").or_else(|| file.strip_prefix("~\\")) {
            Some(home.join(s))
        } else {
            Some(PathBuf::from(file))
        };
        let slot = format!(
            "google-adc:{:x}",
            Sha256::digest(
                path.as_deref()
                    .unwrap_or(Path::new(""))
                    .as_os_str()
                    .as_encoded_bytes()
            )
        );
        let source = Application {
            file: path,
            project: cfg.project.clone(),
            slot,
            details: OnceLock::new(),
            account: Default::default(),
        };
        Self::new(cfg, Arc::new(source))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vertex_modes_kept_separate() {
        let home = tempfile::tempdir().unwrap();
        let mut cfg = Config::new(Profile::Vertex, "", "gemini", "test-model");
        cfg.location = "eu".into();
        cfg.project = Some("test-project".into());
        let express = Provider::vertex(cfg.clone(), "synthetic", "~/unread", home.path()).unwrap();
        assert_eq!(
            express.headers("synthetic", None).unwrap()["x-goog-api-key"],
            "synthetic"
        );
        assert_eq!(
            express.endpoint(false).unwrap().host_str(),
            Some("aiplatform.googleapis.com")
        );
        cfg.project = None;
        let adc = Provider::vertex(cfg.clone(), "", "~/synthetic.json", home.path()).unwrap();
        assert!(adc.endpoint(false).is_err());
        std::fs::write(home.path().join("synthetic.json"),br#"{"type":"authorized_user","project_id":"fixture","quota_project_id":"billing","client_id":"synthetic","client_secret":"synthetic","refresh_token":"synthetic"}"#).unwrap();
        let url = adc.endpoint(false).unwrap();
        assert_eq!(url.host_str(), Some("aiplatform.eu.rep.googleapis.com"));
        assert!(url.path().contains("/projects/fixture/locations/eu/"));
        let headers = adc.headers("synthetic", None).unwrap();
        assert_eq!(headers["authorization"], "Bearer synthetic");
        assert_eq!(headers["x-goog-user-project"], "billing");
        cfg.base_url = "https://gateway.invalid".into();
        let gateway = Provider::vertex(cfg, "", "", home.path()).unwrap();
        assert!(
            !gateway
                .headers("", None)
                .unwrap()
                .contains_key("authorization")
        );
    }
}
