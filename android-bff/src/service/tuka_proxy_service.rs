use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use url::Url;

use crate::app::error::{ApiError, AppResult};

/// Identity header expected by `tukad` to attribute sessions, memories, and schedules to a user.
const TUKE_USER_HEADER: &str = "x-tuke-user-id";

#[derive(Clone)]
struct TukaProxyConfig {
    base_url: Url,
    base_url_str: String,
    token: String,
}

/// Authenticated pass-through proxy for the cloud headless `tukad` daemon.
///
/// The mobile client never holds the cloud daemon's static Bearer token.
/// Instead, `/api/agent/tuka/*path` verifies the user's mobile session token
/// first, then forwards the request upstream with `TUKA_DEFAULT_TOKEN` and
/// the authenticated user's `X-Tuke-User-ID`.
#[derive(Clone)]
pub struct TukaProxyService {
    client: reqwest::Client,
    target: Option<TukaProxyConfig>,
}

impl TukaProxyService {
    pub fn new(base_url: impl AsRef<str>, token: impl Into<String>) -> AppResult<Self> {
        let parsed = parse_tuka_base_url(base_url.as_ref())?;
        let token = token.into().trim().to_string();
        if token.is_empty() {
            return Err(ApiError::server_error("TUKA_DEFAULT_TOKEN is empty"));
        }
        let base_url_str = format_normalized_base_url(&parsed);
        Ok(Self {
            client: build_proxy_client(),
            target: Some(TukaProxyConfig {
                base_url: parsed,
                base_url_str,
                token,
            }),
        })
    }

    pub fn unconfigured() -> Self {
        Self {
            client: build_proxy_client(),
            target: None,
        }
    }

    pub fn is_configured(&self) -> bool {
        self.target.is_some()
    }

    pub fn from_parts(base_url: Option<&str>, token: Option<&str>) -> AppResult<Self> {
        let base_url = base_url
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let token = token
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());

        match (base_url, token) {
            (Some(url), Some(tok)) => Self::new(url, tok),
            (Some(_), None) => Err(ApiError::server_error(
                "TUKA_DEFAULT_TOKEN is required when TUKA_DEFAULT_URL is set",
            )),
            (None, Some(_)) => Err(ApiError::server_error(
                "TUKA_DEFAULT_URL is required when TUKA_DEFAULT_TOKEN is set",
            )),
            (None, None) => Ok(Self::unconfigured()),
        }
    }

    pub fn from_env() -> AppResult<Self> {
        let base_url = std::env::var("TUKA_DEFAULT_URL").ok();
        let token = std::env::var("TUKA_DEFAULT_TOKEN").ok();
        Self::from_parts(base_url.as_deref(), token.as_deref())
    }

    pub fn validate_auth_backing(has_database: bool, service: &Self) -> AppResult<()> {
        if !has_database && service.is_configured() {
            return Err(ApiError::server_error(
                "DATABASE_URL is required when TUKA_DEFAULT_URL / TUKA_DEFAULT_TOKEN is configured",
            ));
        }
        Ok(())
    }

    pub async fn forward(
        &self,
        method: Method,
        raw_path: &str,
        raw_query: Option<&str>,
        user_id: &str,
        headers: &HeaderMap,
        body: Body,
    ) -> AppResult<Response> {
        if !matches!(
            method,
            Method::GET | Method::HEAD | Method::POST | Method::PUT | Method::PATCH | Method::DELETE
        ) {
            return Err(ApiError::method_not_allowed());
        }

        let user_id = user_id.trim();
        if user_id.is_empty() || HeaderValue::from_str(user_id).is_err() {
            return Err(ApiError::unauthorized("Invalid user identity"));
        }

        let target = self.target.as_ref().ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "云端 Tuka 服务未配置。",
            )
        })?;

        let (upstream_url, rel_path) = build_upstream_url(target, raw_path, raw_query)?;
        let reqwest_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
            .map_err(|_| ApiError::method_not_allowed())?;

        let mut builder = self
            .client
            .request(reqwest_method, upstream_url)
            .bearer_auth(&target.token)
            .header(TUKE_USER_HEADER, user_id);

        for header_name in [
            header::ACCEPT,
            header::CONTENT_TYPE,
            header::IF_NONE_MATCH,
            header::HeaderName::from_static("last-event-id"),
        ] {
            if let Some(value) = headers.get(&header_name) {
                if let Ok(value_str) = value.to_str() {
                    builder = builder.header(header_name.as_str(), value_str);
                }
            }
        }

        if method != Method::GET && method != Method::HEAD {
            builder = builder.body(reqwest::Body::wrap_stream(body.into_data_stream()));
        }

        let upstream = builder
            .send()
            .await
            .map_err(|_| ApiError::upstream_error("云端 Tuka 服务暂时不可用，请稍后重试"))?;

        let status = StatusCode::from_u16(upstream.status().as_u16())
            .unwrap_or(StatusCode::BAD_GATEWAY);
        let upstream_content_type = upstream
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let is_event_stream = upstream_content_type
            .as_deref()
            .map(|ct| ct.to_ascii_lowercase().contains("text/event-stream"))
            .unwrap_or(false);
        let is_media_path = rel_path.starts_with("media/")
            || rel_path == "image_proxy"
            || rel_path == "workspace/file";

        let mut response_builder = Response::builder().status(status);
        if let Some(ct) = upstream_content_type.as_deref() {
            if let Ok(val) = HeaderValue::from_str(ct) {
                response_builder = response_builder.header(header::CONTENT_TYPE, val);
            }
        }

        if is_event_stream {
            response_builder = response_builder
                .header(header::CACHE_CONTROL, "no-cache, no-store, no-transform")
                .header("x-accel-buffering", "no");
        } else if is_media_path {
            let mut has_cache_control = false;
            if status.is_success() || status == StatusCode::NOT_MODIFIED {
                for name in [
                    reqwest::header::CACHE_CONTROL,
                    reqwest::header::CONTENT_DISPOSITION,
                    reqwest::header::CONTENT_LENGTH,
                    reqwest::header::CONTENT_SECURITY_POLICY,
                    reqwest::header::ETAG,
                ] {
                    if let Some(val) = upstream.headers().get(&name).and_then(|v| v.to_str().ok()) {
                        if let Ok(hv) = HeaderValue::from_str(val) {
                            if name == reqwest::header::CACHE_CONTROL {
                                has_cache_control = true;
                            }
                            response_builder = response_builder.header(name.as_str(), hv);
                        }
                    }
                }
            }
            response_builder = response_builder.header("x-content-type-options", "nosniff");
            if !has_cache_control {
                response_builder = response_builder.header(header::CACHE_CONTROL, "private, no-store");
            }
        } else {
            if let Some(val) = upstream
                .headers()
                .get(reqwest::header::CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok())
            {
                if let Ok(hv) = HeaderValue::from_str(val) {
                    response_builder = response_builder.header(header::CONTENT_DISPOSITION, hv);
                }
            }
            response_builder = response_builder.header(header::CACHE_CONTROL, "no-store");
        }

        response_builder
            .body(Body::from_stream(upstream.bytes_stream()))
            .map_err(|_| ApiError::server_error("Failed to build Tuka proxy response"))
    }
}

fn build_proxy_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("tuka proxy reqwest client")
}

fn parse_tuka_base_url(raw: &str) -> AppResult<Url> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed)
        .map_err(|_| ApiError::server_error("TUKA_DEFAULT_URL is invalid"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(ApiError::server_error(
            "TUKA_DEFAULT_URL must be a valid http:// or https:// URL",
        ));
    }
    Ok(parsed)
}

fn format_normalized_base_url(url: &Url) -> String {
    let path = url.path().trim_end_matches('/');
    let host = url.host_str().unwrap_or_default();
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    format!("{}://{host}{port}{path}", url.scheme())
}

fn build_upstream_url(
    target: &TukaProxyConfig,
    raw_path: &str,
    raw_query: Option<&str>,
) -> AppResult<(Url, String)> {
    let cleaned = raw_path.trim_start_matches('/');
    if cleaned.is_empty()
        || cleaned.contains('\\')
        || cleaned.contains('?')
        || cleaned.contains('#')
        || cleaned.bytes().any(|b| b.is_ascii_control())
    {
        return Err(ApiError::bad_request("无效的 Tuka 接口路径。"));
    }

    for segment in cleaned.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(ApiError::bad_request("无效的 Tuka 接口路径。"));
        }
    }

    let (target_url_base, rel_path) = if cleaned == "healthz" {
        (format!("{}/healthz", target.base_url_str), "healthz".to_string())
    } else if let Some(rest) = cleaned.strip_prefix("api/chat/") {
        if rest.is_empty() {
            return Err(ApiError::bad_request("无效的 Tuka 接口路径。"));
        }
        (
            format!("{}/api/chat/{rest}", target.base_url_str),
            rest.to_string(),
        )
    } else {
        (
            format!("{}/api/chat/{cleaned}", target.base_url_str),
            cleaned.to_string(),
        )
    };

    let full_url = match raw_query {
        Some(q) if !q.is_empty() => {
            if q.bytes().any(|b| b.is_ascii_control()) {
                return Err(ApiError::bad_request("无效的查询参数。"));
            }
            format!("{target_url_base}?{q}")
        }
        _ => target_url_base,
    };

    let parsed = Url::parse(&full_url)
        .map_err(|_| ApiError::bad_request("无效的 Tuka 接口路径。"))?;
    if parsed.origin() != target.base_url.origin() {
        return Err(ApiError::bad_request("无效的 Tuka 接口路径。"));
    }

    Ok((parsed, rel_path))
}
