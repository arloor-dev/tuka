use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::app::error::{ApiError, AppResult};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use url::Url;

/// Default address of the legacy-compatible HTTP server.
pub const DEFAULT_LEGACY_AGENT_URL: &str = "http://127.0.0.1:8080";

/// Identity header the legacy upstream authenticates on (name retained for compatibility).
const USER_ID_HEADER: &str = "x-tuke-user-id";

/// The model catalog only changes when the legacy upstream is redeployed, so a short cache
/// avoids one upstream round-trip per settings/new-session request.
const MODEL_CATALOG_TTL: Duration = Duration::from_secs(60);

/// Thin forwarding client for the legacy `/api/chat/*` endpoints.
///
/// The mobile app talks to `/api/agent/*` on this service; every request is
/// proxied to the legacy upstream with the authenticated mobile user id attached.
#[derive(Clone)]
pub struct AgentService {
    client: reqwest::Client,
    base_url: String,
    internal_api_key: String,
    media_gateway: Option<MediaGatewayConfig>,
    model_catalog_cache: Arc<RwLock<Option<(Instant, ModelCatalog)>>>,
}

/// One conversation provider reported by the legacy upstream's `GET /api/chat/models`.
#[derive(Debug, Clone, Deserialize)]
pub struct ModelInfo {
    pub name: String,
    #[serde(rename = "supportsImages", default)]
    pub supports_images: bool,
    #[serde(rename = "supportsFiles", default)]
    pub supports_files: bool,
}

/// The model list is owned by the legacy upstream: it reports which providers its process
/// actually assembled. This service only forwards and caches it.
#[derive(Debug, Clone, Deserialize)]
pub struct ModelCatalog {
    #[serde(rename = "defaultModel")]
    pub default_model: String,
    pub models: Vec<ModelInfo>,
}

impl ModelCatalog {
    pub fn contains(&self, model: &str) -> bool {
        self.models.iter().any(|info| info.name == model)
    }

    pub fn info(&self, model: &str) -> Option<&ModelInfo> {
        self.models.iter().find(|info| info.name == model)
    }

    pub fn names(&self) -> Vec<String> {
        self.models.iter().map(|info| info.name.clone()).collect()
    }
}

/// Degraded catalog when the legacy upstream has never answered: DeepSeek is Tuka's own
/// baseline default, so a chat attempt still targets a plausible provider.
fn fallback_model_catalog() -> ModelCatalog {
    ModelCatalog {
        default_model: "deepseek".to_string(),
        models: vec![ModelInfo {
            name: "deepseek".to_string(),
            supports_images: true,
            supports_files: false,
        }],
    }
}

#[derive(Clone)]
struct MediaGatewayConfig {
    upload_base_url: Url,
    secret: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UploadedMedia {
    pub sha256: String,
    pub url: String,
    #[serde(rename = "contentType")]
    pub content_type: String,
    pub size: u64,
    pub deduplicated: bool,
    #[serde(rename = "expiresAt")]
    pub expires_at: String,
}

impl AgentService {
    pub fn new(base_url: impl Into<String>, internal_api_key: impl Into<String>) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .expect("agent reqwest client");
        Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            internal_api_key: internal_api_key.into(),
            media_gateway: None,
            model_catalog_cache: Arc::new(RwLock::new(None)),
        }
    }

    /// Return the legacy upstream's model catalog, cached briefly. On upstream failure the
    /// last known catalog (or a DeepSeek-only fallback) keeps chat usable.
    pub async fn model_catalog(&self) -> ModelCatalog {
        {
            let cache = self.model_catalog_cache.read().await;
            if let Some((fetched_at, catalog)) = cache.as_ref() {
                if fetched_at.elapsed() < MODEL_CATALOG_TTL {
                    return catalog.clone();
                }
            }
        }
        match self.fetch_model_catalog().await {
            Ok(catalog) => {
                *self.model_catalog_cache.write().await =
                    Some((Instant::now(), catalog.clone()));
                catalog
            }
            Err(error) => {
                tracing::warn!(?error, "load legacy model catalog failed");
                let cache = self.model_catalog_cache.read().await;
                cache
                    .as_ref()
                    .map(|(_, catalog)| catalog.clone())
                    .unwrap_or_else(fallback_model_catalog)
            }
        }
    }

    async fn fetch_model_catalog(&self) -> AppResult<ModelCatalog> {
        let url = format!("{}/api/chat/models", self.base_url);
        let response = self
            .client
            .get(&url)
            .bearer_auth(&self.internal_api_key)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|_| ApiError::upstream_error("AI 助手服务暂时不可用，请稍后重试"))?;
        if !response.status().is_success() {
            return Err(ApiError::upstream_error(format!(
                "模型列表加载失败({})",
                response.status().as_u16()
            )));
        }
        let mut catalog: ModelCatalog = response
            .json()
            .await
            .map_err(|_| ApiError::upstream_error("AI 助手服务返回了无效的模型列表"))?;
        for info in &mut catalog.models {
            info.name = info.name.trim().to_ascii_lowercase();
        }
        catalog.models.retain(|info| !info.name.is_empty());
        if catalog.models.is_empty() {
            return Err(ApiError::upstream_error("AI 助手服务返回了空的模型列表"));
        }
        if !catalog.contains(&catalog.default_model) {
            catalog.default_model = catalog.models[0].name.clone();
        }
        Ok(catalog)
    }

    pub fn with_media_gateway(
        mut self,
        base_url: impl AsRef<str>,
        secret: impl Into<String>,
    ) -> AppResult<Self> {
        let base_url = base_url.as_ref().trim();
        let parsed = Url::parse(base_url)
            .map_err(|_| ApiError::server_error("MEDIA_GATEWAY_URL is invalid"))?;
        self.media_gateway = Some(MediaGatewayConfig {
            upload_base_url: parsed,
            secret: secret.into(),
        });
        Ok(self)
    }

    pub fn from_env() -> AppResult<Self> {
        let base_url = std::env::var("TUKE_AGENT_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_LEGACY_AGENT_URL.to_string());
        let internal_api_key = std::env::var("TUKE_INTERNAL_API_KEY")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ApiError::server_error("TUKE_INTERNAL_API_KEY is required"))?;
        let media_gateway_url = std::env::var("MEDIA_GATEWAY_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ApiError::server_error("MEDIA_GATEWAY_URL is required"))?;
        let parsed_media_url = Url::parse(&media_gateway_url)
            .map_err(|_| ApiError::server_error("MEDIA_GATEWAY_URL is invalid"))?;
        if parsed_media_url.scheme() != "https" || parsed_media_url.host_str().is_none() {
            return Err(ApiError::server_error("MEDIA_GATEWAY_URL must use HTTPS"));
        }
        let media_gateway_secret = std::env::var("MEDIA_GATEWAY_SECRET")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| value.len() >= 32)
            .ok_or_else(|| {
                ApiError::server_error("MEDIA_GATEWAY_SECRET must contain at least 32 characters")
            })?;
        Self::new(base_url, internal_api_key)
            .with_media_gateway(media_gateway_url, media_gateway_secret)
    }

    pub async fn upload_media(
        &self,
        name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
    ) -> AppResult<UploadedMedia> {
        let config = self
            .media_gateway
            .as_ref()
            .ok_or_else(|| ApiError::server_error("media gateway is not configured"))?;
        let upload_url = config
            .upload_base_url
            .join("/v1/media")
            .map_err(|_| ApiError::server_error("MEDIA_GATEWAY_URL is invalid"))?;
        let file = reqwest::multipart::Part::bytes(bytes)
            .file_name(name.to_string())
            .mime_str(mime_type)
            .map_err(|_| ApiError::bad_request("文件 MIME 类型无效。"))?;
        let response = self
            .client
            .post(upload_url)
            .bearer_auth(&config.secret)
            .multipart(reqwest::multipart::Form::new().part("file", file))
            .send()
            .await
            .map_err(|_| ApiError::upstream_error("文件上传服务暂时不可用，请稍后重试"))?;
        if !response.status().is_success() {
            return Err(ApiError::upstream_error(format!(
                "文件上传失败({})",
                response.status().as_u16()
            )));
        }
        let uploaded: UploadedMedia = response
            .json()
            .await
            .map_err(|_| ApiError::upstream_error("文件上传服务返回了无效响应"))?;
        let stable_url = Url::parse(&uploaded.url)
            .map_err(|_| ApiError::upstream_error("文件上传服务返回了无效 URL"))?;
        if !valid_stable_media_url(&stable_url)
            || stable_url.query().is_some()
            || stable_url.fragment().is_some()
        {
            return Err(ApiError::upstream_error("文件上传服务返回了无效 URL"));
        }
        Ok(uploaded)
    }

    pub fn validate_media_url(&self, raw: &str) -> AppResult<String> {
        if self.media_gateway.is_none() {
            return Err(ApiError::server_error("media gateway is not configured"));
        }
        let url = Url::parse(raw)
            .map_err(|_| ApiError::bad_request("附件稳定 URL 无效，请重新上传。"))?;
        if !valid_stable_media_url(&url) || url.query().is_some() || url.fragment().is_some() {
            return Err(ApiError::bad_request("附件稳定 URL 无效，请重新上传。"));
        }
        Ok(url.to_string())
    }

    /// Forward one request to the legacy upstream and return the streaming upstream
    /// response untouched; callers decide how to project status and body.
    pub async fn forward(
        &self,
        method: reqwest::Method,
        path: &str,
        user_id: &str,
        accept: &str,
        body: Option<Vec<u8>>,
    ) -> AppResult<reqwest::Response> {
        let url = format!("{}{}", self.base_url, path);
        let mut request = self
            .client
            .request(method, &url)
            .bearer_auth(&self.internal_api_key)
            .header(USER_ID_HEADER, user_id)
            .header(reqwest::header::ACCEPT, accept);
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        // SSE responses stay open; reqwest performs no buffering here, so the
        // caller receives a live stream.
        request.send().await.map_err(|error| {
            if error.is_connect() || error.is_timeout() {
                ApiError::upstream_error("AI 助手服务暂时不可用，请稍后重试")
            } else {
                ApiError::from(error)
            }
        })
    }
}

fn valid_stable_media_url(url: &Url) -> bool {
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let token = match url.path().rsplit_once("/v1/media/") {
        Some((_, value)) => value,
        None => return false,
    };
    token.len() == 43
        && token
            .bytes()
            .all(|value| value.is_ascii_alphanumeric() || value == b'_' || value == b'-')
}
