//! Independent Rust model transports. Endpoint, protocol and credential are
//! fixed by a trusted host. No part of a model response can redirect a token.
#![forbid(unsafe_code)]

mod auth;
mod catalog;
pub mod oauth;
pub use catalog::{Descriptor, inferred_levels, validate_hosted};
mod chat;
mod estimate;
mod gemini;
pub mod preset;
mod repetition;
mod responses;
mod stream;
mod wire;

use reqwest::{
    Client, Response, StatusCode, Url,
    header::{HeaderMap, HeaderValue},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    str::FromStr,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tuka_runtime::{Error, Generation, Model, Request, Result, Route, Stream, async_trait};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Chat,
    Responses,
    Oauth,
    Compatible,
    OpenCode,
    Deepseek,
    Grok,
    Developer,
    Vertex,
}
impl FromStr for Profile {
    type Err = Error;
    fn from_str(value: &str) -> Result<Self> {
        serde_json::from_value(Value::String(value.into())).map_err(|_| Error::Config)
    }
}
impl Profile {
    pub fn gemini(self) -> bool {
        matches!(self, Self::Developer | Self::Vertex)
    }
    pub fn codex(self) -> bool {
        self == Self::Oauth
    }
}

// Declaration order is increasing effort; Auto is not an explicit level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Thinking {
    #[default]
    Auto,
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}
impl FromStr for Thinking {
    type Err = Error;
    fn from_str(value: &str) -> Result<Self> {
        serde_json::from_value(Value::String(value.into())).map_err(|_| Error::Config)
    }
}
impl Thinking {
    /// Catalog order is not significant. Inferred hints can include `off` for
    /// reasoning-only models, so omit the parameter without explicit support.
    fn advertised_minimum(descriptor: Option<&Descriptor>, floor: Self) -> Self {
        descriptor
            .filter(|d| !d.inferred)
            .into_iter()
            .flat_map(|d| &d.thinking_levels)
            .filter_map(|s| s.parse::<Self>().ok())
            .filter(|level| *level >= floor)
            .min()
            .unwrap_or(Self::Auto)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

/// The host may use an existing account broker. An authorization failure
/// allows at most one refresh. No secret is serialized with model state.
#[async_trait]
pub trait Credentials: Send + Sync {
    /// Stable account slot for isolation of private replay, never a token.
    fn binding(&self) -> Option<&str> {
        None
    }
    fn vertex_project(&self) -> Result<Option<&str>> {
        Ok(None)
    }
    fn quota_project(&self) -> Option<&str> {
        None
    }
    fn anonymous(&self) -> bool {
        false
    }
    async fn token(&self) -> Result<String>;
    async fn refresh(&self, _rejected: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

pub struct Token(pub String);
#[async_trait]
impl Credentials for Token {
    async fn token(&self) -> Result<String> {
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
pub struct Config {
    pub profile: Profile,
    pub base_url: String,
    pub connection: String,
    pub model: String,
    pub thinking: Thinking,
    pub summary: bool,
    pub preserve_reasoning: bool,
    pub project: Option<String>,
    pub location: String,
    pub idle_timeout: Duration,
    pub max_request_bytes: usize,
    pub max_input_tokens: Option<u64>,
    pub trigger_ratio: f64,
}

impl Config {
    pub fn new(
        profile: Profile,
        base_url: impl Into<String>,
        connection: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            profile,
            base_url: base_url.into(),
            connection: connection.into(),
            model: model.into(),
            thinking: Thinking::Auto,
            summary: false,
            preserve_reasoning: true,
            project: None,
            location: "global".into(),
            idle_timeout: Duration::from_secs(300),
            // 64 MiB projected media, base64 overhead and JSON framing.
            max_request_bytes: 96 << 20,
            max_input_tokens: None,
            trigger_ratio: 0.95,
        }
    }
}

pub struct Provider {
    cfg: Config,
    counter: estimate::Counter,
    route: Route,
    base: Url,
    local: bool,
    client: tuka_host::proxy::Pool,
    credentials: Arc<dyn Credentials>,
}

fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b))
}

impl Provider {
    pub fn new(cfg: Config, credentials: Arc<dyn Credentials>) -> Result<Self> {
        let base = Url::parse(&cfg.base_url).map_err(|_| Error::Config)?;
        let local = base
            .host_str()
            .and_then(|name| {
                name.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .ok()
            })
            .is_some_and(|ip| ip.is_loopback())
            || cfg.profile == Profile::Compatible && base.host_str() == Some("localhost");
        // The first-party OAuth credential must never be forwarded to a
        // third-party Responses connection. Loopback is for hermetic models.
        if cfg.profile == Profile::Oauth
            && !local
            && base.as_str().trim_end_matches('/') != "https://api.openai.com/v1"
        {
            return Err(Error::Denied);
        }
        if base.host().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || !(base.scheme() == "https" || local && base.scheme() == "http")
            || cfg.connection.trim().is_empty()
            || cfg.connection.contains('\0')
            || cfg.model.trim().is_empty()
            || cfg.model.contains('\0')
            || cfg.idle_timeout.is_zero()
            || cfg.max_input_tokens == Some(0)
            || !(cfg.trigger_ratio > 0.0 && cfg.trigger_ratio <= 1.0)
            || (cfg.profile.gemini() && !valid_segment(&cfg.model))
            || (cfg.project.is_some() && cfg.profile != Profile::Vertex)
            || cfg
                .project
                .as_ref()
                .is_some_and(|p| !valid_segment(p) || !valid_segment(&cfg.location))
        {
            return Err(Error::Config);
        }
        let idle = cfg.idle_timeout;
        let client = tuka_host::proxy::Pool::new(local, move || {
            Client::builder()
                .user_agent("Tuka/tukad")
                .retry(reqwest::retry::never())
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(30))
                .read_timeout(idle)
        });
        // A connection reused for another origin must not carry private items
        // from its predecessor. Prompt-cache identity remains model/session based.
        let mut key = serde_json::to_vec(&(
            cfg.profile,
            &cfg.connection,
            base.as_str(),
            &cfg.project,
            &cfg.location,
        ))
        .map_err(|_| Error::Config)?;
        if let Some(slot) = credentials.binding() {
            key.push(0);
            key.extend_from_slice(slot.as_bytes());
        }
        let route = Route {
            provider: format!("{:x}", Sha256::digest(key)),
            model: cfg.model.clone(),
            signed_parts: cfg.profile.gemini(),
        };
        Ok(Self {
            cfg,
            counter: Default::default(),
            route,
            base,
            local,
            client,
            credentials,
        })
    }

    /// Auxiliary generation never shares continuation state or the cache
    /// identity of a conversation. Reuse the connection and credential pool.
    pub fn auxiliary(&self, model: &str, descriptor: Option<&Descriptor>) -> Result<Self> {
        let level = match self.cfg.profile {
            Profile::Compatible | Profile::OpenCode => Thinking::Auto,
            Profile::Deepseek | Profile::Chat => Thinking::Off,
            _ => Thinking::advertised_minimum(descriptor, Thinking::Off),
        };
        let mut instance = self.select(model, level, None)?;
        instance.cfg.summary = false;
        instance.cfg.preserve_reasoning = false;
        Ok(instance)
    }
    /// Standalone search prefers low, never `none` or `minimal`.
    pub fn for_search(&self, descriptor: Option<&Descriptor>) -> Result<Self> {
        let level = Thinking::advertised_minimum(descriptor, Thinking::Low);
        let mut instance = self.select(&self.route.model, level, None)?;
        instance.cfg.summary = false;
        Ok(instance)
    }
    /// Select another model on the same credential and pooled transport.
    /// The replay fence depends on provider identity, not model preference.
    pub fn select(&self, id: &str, level: Thinking, limit: Option<u64>) -> Result<Self> {
        if id.is_empty()
            || id.len() > 512
            || id.chars().any(|c| c.is_control() || c.is_whitespace())
            || self.cfg.profile.gemini() && !valid_segment(id)
            || self.cfg.profile == Profile::Deepseek && id != "deepseek-flash"
        {
            return Err(Error::Input);
        }
        let mut cfg = self.cfg.clone();
        cfg.model = id.into();
        cfg.thinking = level;
        if let Some(value) = limit.filter(|n| *n > 0) {
            cfg.max_input_tokens = Some(cfg.max_input_tokens.map_or(value, |n| n.min(value)))
        }
        let mut route = self.route.clone();
        route.model = id.into();
        Ok(Self {
            cfg,
            route,
            base: self.base.clone(),
            client: self.client.clone(),
            local: self.local,
            counter: Default::default(),
            credentials: self.credentials.clone(),
        })
    }

    fn endpoint(&self, discovery: bool) -> Result<Url> {
        let mut url = self.base.clone();
        {
            let mut path = url.path_segments_mut().map_err(|_| Error::Config)?;
            path.pop_if_empty();
            if self.cfg.profile.gemini() {
                if self.cfg.profile == Profile::Developer {
                    path.push("v1beta");
                } else {
                    path.push("v1beta1");
                    if !discovery
                        && let Some(project) = self
                            .cfg
                            .project
                            .as_deref()
                            .or(self.credentials.vertex_project()?)
                    {
                        path.extend(["projects", project, "locations", &self.cfg.location]);
                    }
                    path.extend(["publishers", "google"]);
                }
                path.push("models");
                if !discovery {
                    path.push(&format!("{}:streamGenerateContent", self.cfg.model));
                }
            } else if discovery {
                path.push("models");
            } else if self.cfg.profile == Profile::Chat {
                path.extend(["chat", "completions"]);
            } else {
                path.push("responses");
            }
        }
        if self.cfg.profile.gemini() && !discovery {
            url.set_query(Some("alt=sse"));
        }
        Ok(url)
    }

    pub fn encode(&self, request: &Request<'_>) -> Result<Value> {
        self.encode_request(request, false)
    }
    fn encode_request(&self, request: &Request<'_>, estimate: bool) -> Result<Value> {
        let auxiliary = request.purpose == tuka_runtime::Purpose::Auxiliary;
        if request.route != &self.route
            || !auxiliary && request.cache_key.is_empty()
            || auxiliary && (!request.prefix.tools.is_empty() || !request.prefix.hosted.is_empty())
        {
            return Err(Error::Conflict);
        }
        if !estimate && request.messages().next().is_none() {
            return Err(Error::Input);
        }
        for message in request.messages() {
            message.validate()?;
            if message.blocks.iter().any(|b| {
                b.replay
                    .as_ref()
                    .is_some_and(|r| r.provider != self.route.provider)
            }) {
                return Err(Error::Conflict);
            }
        }
        match self.cfg.profile {
            Profile::Chat => chat::encode(&self.cfg, request),
            Profile::Developer | Profile::Vertex => gemini::encode(&self.cfg, request, estimate),
            _ => responses::encode(&self.cfg, request),
        }
    }

    fn headers(&self, token: &str, cache_key: Option<&str>) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        if !token.trim().is_empty() {
            let google_key = self.cfg.profile.gemini()
                && self.cfg.project.is_none()
                && self.credentials.vertex_project()?.is_none();
            let (name, secret) = if google_key {
                ("x-goog-api-key", token.to_string())
            } else {
                ("authorization", format!("Bearer {token}"))
            };
            let mut secret = HeaderValue::from_str(&secret).map_err(|_| Error::Auth)?;
            secret.set_sensitive(true);
            headers.insert(name, secret);
        } else if !self.local && !self.credentials.anonymous() {
            return Err(Error::Auth);
        }
        if self.cfg.profile == Profile::Vertex
            && let Some(quota) = self.credentials.quota_project()
        {
            headers.insert(
                "x-goog-user-project",
                HeaderValue::from_str(quota).map_err(|_| Error::Config)?,
            );
        }
        if let Some(key) = cache_key {
            headers.insert("accept", HeaderValue::from_static("text/event-stream"));
            headers.insert("content-type", HeaderValue::from_static("application/json"));
            if !key.is_empty() && matches!(self.cfg.profile, Profile::Oauth | Profile::OpenCode) {
                let name = if self.cfg.profile == Profile::Oauth {
                    "session_id"
                } else {
                    "x-opencode-session"
                };
                headers.insert(name, HeaderValue::from_str(key).map_err(|_| Error::Config)?);
            }
        }
        Ok(headers)
    }

    async fn send(&self, endpoint: Url, body: Option<(Vec<u8>, &str)>) -> Result<Response> {
        let mut token = self.credentials.token().await?;
        let id = Uuid::new_v4().to_string();
        let mut refreshed = false;
        loop {
            let headers = self.headers(&token, body.as_ref().map(|(_, key)| *key))?;
            let client = self.client.client().await.map_err(transport_error)?;
            let req = if let Some((data, _)) = &body {
                client
                    .post(endpoint.clone())
                    .body(data.clone())
                    .header("x-client-request-id", &id)
            } else {
                client
                    .get(endpoint.clone())
                    .header("accept", "application/json")
            };
            let response = req.headers(headers).send().await.map_err(transport_error)?;
            match response.status() {
                s if s.is_success() => return Ok(response),
                StatusCode::UNAUTHORIZED if !refreshed => {
                    let Some(new) = self.credentials.refresh(&token).await? else {
                        return Err(Error::Auth);
                    };
                    if new.is_empty() || new == token {
                        return Err(Error::Auth);
                    }
                    token = new;
                    refreshed = true;
                }
                StatusCode::UNAUTHORIZED => return Err(Error::Auth),
                StatusCode::FORBIDDEN => return Err(provider_error(response, Error::Denied).await),
                StatusCode::TOO_MANY_REQUESTS => {
                    let delay = response
                        .headers()
                        .get("retry-after")
                        .and_then(|h| h.to_str().ok())
                        .and_then(|h| {
                            h.parse().ok().map(Duration::from_secs).or_else(|| {
                                httpdate::parse_http_date(h)
                                    .ok()?
                                    .duration_since(SystemTime::now())
                                    .ok()
                            })
                        });
                    return Err(provider_error(response, Error::RateLimit(delay)).await);
                }
                StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => {
                    return Err(Error::Timeout);
                }
                StatusCode::PAYLOAD_TOO_LARGE => return Err(Error::ContextLimit),
                StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
                    return Err(provider_error(response, Error::Rejected).await);
                }
                s if s.is_server_error() => return Err(Error::Transport),
                _ => return Err(Error::Rejected),
            }
        }
    }
}

/// A quota or subscription rejection is terminal, even under HTTP 429.
/// Do not retry a failed auth decision just because reading its body failed.
async fn provider_error(mut response: Response, fallback: Error) -> Error {
    let mut data = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if chunk.len() + data.len() <= 64 << 10 => {
                data.extend_from_slice(&chunk)
            }
            Ok(None) => break,
            _ => return fallback,
        }
    }
    let Ok(value) = serde_json::from_slice::<Value>(&data) else {
        return fallback;
    };
    match wire::classify(
        value
            .get("error")
            .filter(|v| v.is_object())
            .unwrap_or(&value),
    ) {
        Error::Rejected => fallback,
        Error::RateLimit(None) if matches!(fallback, Error::RateLimit(_)) => fallback,
        error => error,
    }
}

fn transport_error(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::Timeout
    } else if error.is_builder() {
        Error::Config
    } else {
        Error::Transport
    }
}

#[async_trait]
impl Model for Provider {
    fn route(&self) -> &Route {
        &self.route
    }
    fn input_limit(&self) -> Option<u64> {
        // Match product defaults on known connections. Custom endpoints
        // can publish their own cap or rely on classified context errors.
        let default = match self.cfg.profile {
            Profile::Developer | Profile::Vertex => Some(800_000),
            Profile::Deepseek | Profile::Grok => Some(500_000),
            Profile::Oauth | Profile::Responses => Some(270_000),
            _ => None,
        };
        self.cfg.max_input_tokens.or(default)
    }
    fn budget(&self, request: &Request<'_>) -> Result<Option<tuka_runtime::InputBudget>> {
        let Some(limit) = self.input_limit() else {
            return Ok(None);
        };
        // An empty projection measures the stable prefix for idle compaction.
        // Sending such a request remains invalid.
        let (prompt, measured) = self
            .counter
            .estimate(&self.encode_request(request, true)?)?;
        let mut budget = tuka_runtime::InputBudget::new(measured, limit, self.cfg.trigger_ratio)?;
        budget.prompt = prompt;
        Ok(Some(budget))
    }
    async fn generate(
        &self,
        request: &Request<'_>,
        preview: &mut Stream<'_>,
    ) -> Result<Generation> {
        let body = serde_json::to_vec(&self.encode(request)?).map_err(|_| Error::Input)?;
        if body.len() > self.cfg.max_request_bytes {
            return Err(Error::ContextLimit);
        }
        let response = self
            .send(self.endpoint(false)?, Some((body, request.cache_key)))
            .await?;
        let doubao = self.cfg.profile == Profile::Compatible
            && request.prefix.hosted.iter().any(|tool| {
                tool["type"] == "web_search"
                    && tool["sources"]
                        .as_array()
                        .is_some_and(|a| a.len() == 1 && a[0] == "doubao")
            });
        let mut guard = repetition::Guard::default();
        let answer = stream::decode(
            response,
            self.cfg.profile,
            &self.route.provider,
            doubao,
            &mut |p| {
                guard.observe(&p)?;
                preview(p)
            },
        )
        .await?;
        repetition::Guard::finish(&answer)?;
        Ok(answer)
    }
}
