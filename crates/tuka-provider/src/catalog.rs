//! Remote catalog discovery shares the generator's origin and authentication.
//! Only descriptive fields cross this boundary. Remote prompts and tools
//! cannot alter the agent's frozen prefix.
mod gateway;
use super::{Profile, Provider, transport_error, valid_segment};
use gateway::Dialect;
pub use gateway::validate_hosted;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashSet, time::Duration};
use tuka_runtime::{Error, Result};

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Descriptor {
    pub id: String,
    pub display_name: String,
    pub input_token_limit: Option<u64>,
    pub output_token_limit: Option<u64>,
    pub context_window: Option<u64>,
    #[serde(default)]
    pub thinking_levels: Vec<String>,
    #[serde(default)]
    pub default_thinking: Option<String>,
    #[serde(default)]
    pub advertised_default_thinking: Option<String>,
    #[serde(default)]
    pub inferred: bool,
    #[serde(default)]
    pub supports_images: Option<bool>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub hosted_tools: Vec<Value>,
}

impl Provider {
    pub async fn discover(&self) -> Result<Vec<String>> {
        Ok(self.catalog().await?.into_iter().map(|d| d.id).collect())
    }

    pub async fn catalog(&self) -> Result<Vec<Descriptor>> {
        self.catalog_at("", false).await
    }

    /// The destination is from a trusted local settings record. Never
    /// attach an inference token to a cross-origin catalog by default.
    pub async fn catalog_at(
        &self,
        endpoint: &str,
        send_cross_origin: bool,
    ) -> Result<Vec<Descriptor>> {
        tokio::time::timeout(
            Duration::from_secs(12),
            self.list_pages(endpoint, send_cross_origin),
        )
        .await
        .map_err(|_| Error::Timeout)?
    }

    async fn list_pages(&self, endpoint: &str, send_cross_origin: bool) -> Result<Vec<Descriptor>> {
        let mut base = self.endpoint(true)?;
        let profile = self.cfg.profile;
        let dialect = Dialect::for_base(profile, &self.base);
        if dialect == Some(Dialect::OpenCode) {
            let path = self.base.path().trim_end_matches('/');
            if let Some(prefix) = path.strip_suffix("/openai/v1") {
                base.set_path(&format!("{prefix}/v1/models"));
            } else if path.ends_with("/inference/go") {
                base.set_path(&format!("{path}/v1/models"));
            }
        }
        let mut authenticated = true;
        if !endpoint.is_empty() {
            if profile != Profile::Compatible {
                return Err(Error::Unsupported);
            }
            let url = reqwest::Url::parse(endpoint).map_err(|_| Error::Config)?;
            let local = url
                .host_str()
                .and_then(|s| s.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
                .is_some_and(|ip| ip.is_loopback())
                || url.host_str() == Some("localhost");
            if url.host().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
                || !(url.scheme() == "https" || local && url.scheme() == "http")
            {
                return Err(Error::Denied);
            }
            authenticated = send_cross_origin || url.origin() == self.base.origin();
            base = url;
        }
        let mut url = base.clone();
        let mut models = Vec::new();
        let mut seen = HashSet::new();
        let mut tokens = HashSet::new();
        let mut total = 0;
        loop {
            let mut response = if authenticated {
                self.send(url, None).await?
            } else {
                let r = self
                    .client
                    .client()
                    .await
                    .map_err(transport_error)?
                    .get(url)
                    .header("accept", "application/json")
                    .send()
                    .await
                    .map_err(transport_error)?;
                if !r.status().is_success() {
                    return Err(super::provider_error(r, Error::Rejected).await);
                }
                r
            };
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
                total += chunk.len();
                if total > 8 << 20 || bytes.len() + chunk.len() > 4 << 20 {
                    return Err(Error::Protocol);
                }
                bytes.extend_from_slice(&chunk);
            }
            let body: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Protocol)?;
            if let Some(error) = body.get("error").filter(|e| !e.is_null()) {
                return Err(super::wire::classify(error));
            }
            let items = match profile {
                Profile::Vertex => body["publisherModels"]
                    .as_array()
                    .or_else(|| body["models"].as_array()),
                Profile::Developer => body["models"].as_array(),
                Profile::Compatible | Profile::OpenCode => body["data"]
                    .as_array()
                    .filter(|v| !v.is_empty())
                    .or_else(|| body["models"].as_array()),
                _ => body["models"]
                    .as_array()
                    .filter(|v| !v.is_empty())
                    .or_else(|| body["data"].as_array()),
            }
            .ok_or(Error::Protocol)?;
            for item in items {
                let model = if let Some(d) = dialect {
                    gateway::parse(profile, d, item, !endpoint.is_empty())?
                } else {
                    descriptor(profile, item)
                };
                if let Some(d) = model
                    && seen.insert(d.id.clone())
                {
                    models.push(d);
                }
            }
            let Some(token) = body["nextPageToken"]
                .as_str()
                .filter(|t| !t.is_empty() && profile.gemini())
            else {
                break;
            };
            if token.len() > 8192 || tokens.len() >= 63 || !tokens.insert(token.to_owned()) {
                return Err(Error::Protocol);
            }
            url = base.clone();
            url.query_pairs_mut().append_pair("pageToken", token);
        }
        if models.is_empty() {
            return Err(Error::Unsupported);
        }
        Ok(models)
    }
}

fn descriptor(profile: Profile, item: &Value) -> Option<Descriptor> {
    let string = |key: &str| item[key].as_str().map(str::trim).filter(|s| !s.is_empty());
    let limit = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| item[k].as_u64().filter(|n| *n > 0))
    };
    let id = if profile.gemini() {
        let id = string("name")?.rsplit('/').next()?;
        if !id.starts_with("gemini-")
            || !valid_segment(id)
            || ["image", "embedding", "-tts", "-live", "-audio", "-banana"]
                .iter()
                .any(|s| id.contains(s))
            || profile == Profile::Developer
                && item["supportedGenerationMethods"]
                    .as_array()
                    .or_else(|| item["supportedActions"].as_array())
                    .is_some_and(|methods| {
                        !methods.is_empty() && !methods.iter().any(|m| m == "generateContent")
                    })
        {
            return None;
        }
        id
    } else {
        let id = string("slug").or_else(|| string("id"))?;
        let lower = id.to_ascii_lowercase();
        if string("visibility").is_some_and(|v| v != "list")
            || profile == Profile::Deepseek && id != "deepseek-flash"
            || profile == Profile::Grok
                && (lower != "latest" && !lower.starts_with("grok-")
                    || !item["image_price"].is_null()
                    || item["pricing"].as_array().is_some_and(|a| !a.is_empty()))
            || item["supports_tools"] == false
            || item["supported_parameters"]
                .as_array()
                .is_some_and(|v| !v.is_empty() && !v.iter().any(|p| p == "tools"))
            || item["output_modalities"]
                .as_array()
                .is_some_and(|v| !v.iter().any(|p| p == "text"))
            || [
                "embedding",
                "-image",
                "-audio",
                "-realtime",
                "tts-",
                "-tts",
                "-transcribe",
                "-imagine",
                "-video",
                "moderation",
                "whisper-",
                "dall-e",
                "sora-",
            ]
            .iter()
            .any(|s| lower.contains(s))
        {
            return None;
        }
        id
    };
    if id.len() > 256 || id.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return None;
    }
    let deep = profile == Profile::Deepseek;
    let grok = profile == Profile::Grok && item["capabilities"]["reasoning_effort"].is_array();
    let (levels, secondary, mut default) = if deep {
        (
            &item["effort"]["supported_levels"],
            &Value::Null,
            item["effort"]["default_level"].as_str().and_then(effort),
        )
    } else if grok {
        let caps = &item["capabilities"];
        (
            &caps["reasoning_effort"],
            &Value::Null,
            caps["default_reasoning_effort"].as_str().and_then(effort),
        )
    } else {
        let levels = if item["supported_reasoning_levels"].is_array() {
            &item["supported_reasoning_levels"]
        } else {
            &item["thinkingLevels"]
        };
        (
            &item["reasoning_efforts"],
            levels,
            string("default_reasoning_level")
                .or_else(|| string("defaultThinking"))
                .and_then(effort),
        )
    };
    let inferred = profile.gemini() || !levels.is_array() && !secondary.is_array();
    let mut thinking_levels = Vec::new();
    if inferred {
        if profile != Profile::Developer
            || item["thinking"] == true
            || ["gemini-4", "gemini-3", "gemini-2.5"]
                .iter()
                .any(|prefix| id.starts_with(prefix))
        {
            thinking_levels = inferred_levels(profile, id);
        }
    } else {
        let mut requested = false;
        for v in [levels, secondary]
            .into_iter()
            .filter_map(Value::as_array)
            .flatten()
        {
            requested = true;
            let Some(level) = level_name(v) else { continue };
            if profile == Profile::Grok && matches!(level.as_str(), "minimal" | "max")
                || deep && level == "minimal"
            {
                continue;
            }
            if !grok && default.is_none() && v["default"] == true {
                default = Some(level.clone())
            }
            if !thinking_levels.contains(&level) {
                thinking_levels.push(level)
            }
        }
        if requested && !grok && thinking_levels.is_empty() {
            return None;
        }
        if deep && !thinking_levels.iter().any(|x| x == "off") {
            thinking_levels.insert(0, "off".into())
        }
    }
    let default_thinking = Some(
        default
            .filter(|d| thinking_levels.contains(d))
            .unwrap_or_else(|| {
                if !grok && thinking_levels.iter().any(|l| l == "high") {
                    "high".into()
                } else {
                    "auto".into()
                }
            }),
    );
    let aliases = item["aliases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| {
            s.len() <= 256 && !s.contains(char::is_whitespace) && !s.contains(char::is_control)
        })
        .take(32)
        .map(String::from)
        .collect();
    Some(Descriptor {
        inferred,
        thinking_levels,
        default_thinking,
        advertised_default_thinking: None,
        supports_images: None,
        aliases,
        hosted_tools: vec![],
        id: id.into(),
        display_name: string("displayName")
            .or_else(|| string("display_name"))
            .or_else(|| string("name").filter(|_| !profile.gemini()))
            .filter(|s| s.len() <= 512 && !s.chars().any(char::is_control))
            .unwrap_or(id)
            .into(),
        input_token_limit: limit(&["inputTokenLimit", "input_token_limit", "max_input_tokens"]),
        output_token_limit: limit(&["outputTokenLimit", "max_output_tokens"]),
        context_window: limit(&["context_length", "context_window"]),
    })
}
/// Conservative offline hints apply only in the absence of an advertised
/// list. An explicitly empty list never inherits these values.
pub fn inferred_levels(profile: Profile, id: &str) -> Vec<String> {
    let name = id.to_ascii_lowercase();
    let id = name.as_str();
    let standard = &["low", "medium", "high"][..];
    let levels: &[&str] = match profile {
        Profile::Compatible => &[],
        Profile::OpenCode => {
            if id == "deepseek-v4.1-flash" {
                &["low", "high", "max"]
            } else {
                &[]
            }
        }
        Profile::Deepseek => &["off", "low", "high", "max"],
        Profile::Grok if id.starts_with("grok-4.3") => &["off", "low", "medium"],
        Profile::Grok if id.starts_with("grok-4.5") => standard,
        Profile::Grok if id.starts_with("grok-4.6") || id.starts_with("grok-4.7") => {
            &["low", "medium", "high", "xhigh"]
        }
        Profile::Grok if id.starts_with("grok-3-mini") => &["low", "high"],
        Profile::Grok => &[],
        Profile::Vertex | Profile::Developer => {
            if id.contains("gemini-4-hydrogen") || id.contains("gemini-4-neon") {
                &["low", "medium", "high", "xhigh"]
            } else if id.contains("gemini-3-pro") {
                &["low", "high"]
            } else if id.contains("gemini-3") && id.contains("flash") && !id.contains("gemini-3.8")
            {
                &["minimal", "low", "medium", "high"]
            } else if id.contains("gemini-2.5-flash") {
                &["off", "low", "medium", "high"]
            } else if id.contains("gemini-2.0") {
                &[]
            } else {
                standard
            }
        }
        _ if ["o1", "o3", "o4"].iter().any(|s| id.starts_with(s)) => standard,
        _ if id.starts_with("gpt-5-pro") => &["high"],
        _ if id.starts_with("gpt-5.1") => &["off", "low", "medium", "high"],
        _ if id.starts_with("gpt-5.") || id.starts_with("gpt-6") => {
            if id.contains("-pro") {
                &["medium", "high", "xhigh"]
            } else if id.contains("-codex") {
                &["low", "medium", "high", "xhigh"]
            } else {
                &["off", "low", "medium", "high", "xhigh"]
            }
        }
        _ if id.starts_with("gpt-5") => &["minimal", "low", "medium", "high"],
        _ => &[],
    };
    levels.iter().map(|v| v.to_string()).collect()
}
fn level_name(v: &Value) -> Option<String> {
    v.as_str()
        .or_else(|| {
            ["effort", "id", "value", "level"]
                .iter()
                .find_map(|k| v[*k].as_str().filter(|s| !s.is_empty()))
        })
        .and_then(effort)
        .filter(|s| s != "auto")
}
fn effort(level: &str) -> Option<String> {
    let raw = level.trim().to_lowercase();
    let level = raw.as_str();
    match level {
        "none" | "disabled" | "off" => Some("off".into()),
        "auto" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" => Some(level.to_owned()),
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Token};
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn title_and_search_use_advertised_effort_without_changing_chat() {
        use tuka_runtime::{Model, Prefix, Purpose, Request, user_message};

        for profile in [Profile::Oauth, Profile::Responses] {
            let id = "gpt-6.3-astra";
            let mut config = Config::new(profile, "http://127.0.0.1:1", "fixture", id);
            config.thinking = crate::Thinking::High;
            config.summary = true;
            let main = Provider::new(config, Arc::new(Token(String::new()))).unwrap();
            let encode = |p: &Provider, purpose| {
                p.encode(&Request {
                    route: p.route(),
                    prefix: &Prefix::default(),
                    cache_key: if purpose == Purpose::Auxiliary {
                        ""
                    } else {
                        "chat"
                    },
                    history: vec![user_message("test")],
                    tail: Default::default(),
                    purpose,
                    max_output_tokens: None,
                })
                .unwrap()
            };
            for (catalog, title, search) in [
                (
                    json!({"id":id,"supported_reasoning_levels":[{"effort":"high"},{"effort":"low"}]}),
                    Some("low"),
                    Some("low"),
                ),
                (
                    json!({"id":id,"reasoning_efforts":["high","none","low"]}),
                    Some("none"),
                    Some("low"),
                ),
                (
                    json!({"id":id,"reasoning_efforts":["low","minimal"]}),
                    Some("minimal"),
                    Some("low"),
                ),
                (
                    json!({"id":id,"reasoning_efforts":["high","medium"]}),
                    Some("medium"),
                    Some("medium"),
                ),
                (
                    json!({"id":id,"reasoning_efforts":["high"]}),
                    Some("high"),
                    Some("high"),
                ),
                (
                    json!({"id":id,"reasoning_efforts":["none","minimal"]}),
                    Some("none"),
                    None,
                ),
                (json!({"id":id,"reasoning_efforts":[]}), None, None),
                (json!({"id":id}), None, None), // inferred levels
                (Value::Null, None, None),
            ] {
                let d = descriptor(profile, &catalog);
                let aux = main.auxiliary(id, d.as_ref()).unwrap();
                let hosted = main.for_search(d.as_ref()).unwrap();
                for (model, purpose, expected) in [
                    (&aux, Purpose::Auxiliary, title),
                    (&hosted, Purpose::Generate, search),
                ] {
                    let body = encode(model, purpose);
                    assert_eq!(body["reasoning"]["effort"].as_str(), expected, "{catalog}");
                    assert_eq!(body.get("reasoning").is_some(), expected.is_some());
                    assert!(body["reasoning"]["summary"].is_null());
                    assert_eq!(
                        body.get("prompt_cache_key").is_none(),
                        purpose == Purpose::Auxiliary
                    );
                }
            }
            let chat = encode(&main, Purpose::Generate);
            assert_eq!(chat["reasoning"], json!({"effort":"high","summary":"auto"}));
            assert_eq!(chat["prompt_cache_key"], "chat");
        }
    }

    #[test]
    fn vertex_catalog_and_generation_have_distinct_scopes() {
        let mut cfg = Config::new(
            Profile::Vertex,
            "https://example.org",
            "catalog",
            "gemini-test",
        );
        cfg.project = Some("private-project".into());
        let p = Provider::new(cfg, Arc::new(Token(String::new()))).unwrap();
        assert_eq!(
            p.endpoint(true).unwrap().path(),
            "/v1beta1/publishers/google/models"
        );
        assert_eq!(
            p.endpoint(false).unwrap().path(),
            "/v1beta1/projects/private-project/locations/global/publishers/google/models/gemini-test:streamGenerateContent"
        );
        let item = json!({"name":"publishers/google/models/gemini-test","supportedActions":{"deploy": {}},"inputTokenLimit":5000});
        assert_eq!(
            descriptor(Profile::Vertex, &item)
                .unwrap()
                .input_token_limit,
            Some(5000)
        );
        assert!(
            descriptor(
                Profile::Developer,
                &json!({"name":"models/gemini-test","supportedGenerationMethods":["embedContent"]})
            )
            .is_none()
        );
        assert!(
            descriptor(
                Profile::Compatible,
                &json!({"slug":"hidden","visibility":"hidden"})
            )
            .is_none()
        );
    }
}
