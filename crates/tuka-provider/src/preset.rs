//! Trusted host configuration. No endpoint, credential selector or API key
//! can be supplied by a model or by a chat submission.
use crate::{Config, Profile, Provider, Thinking};
use serde::Deserialize;
use std::{collections::HashSet, sync::Arc};
use tuka_runtime::{Documents, Error, Result};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Main,
    Coding,
    Browser,
    Computer,
}

/// One preconfigured provider/model/effort. Keep it separate from the
/// user-selectable reference (just the provider name).
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Preset {
    provider: String,
    profile: Profile,
    base_url: String,
    model: String,
    #[serde(default)]
    thinking_level: Thinking,
    project: Option<String>,
    location: Option<String>,
    max_input_tokens: Option<u64>,
    oauth_slot: Option<String>,
    #[serde(default)]
    images: bool,
    #[serde(default)]
    files: bool,
    #[serde(default)]
    gemini_search: bool,
    #[serde(default)]
    gemini_code: bool,
}

pub struct Loaded {
    pub provider: String,
    pub profile: Profile,
    pub model: Arc<Provider>,
    pub thinking: String,
    pub images: bool,
    pub files: bool,
    pub gemini_search: bool,
    pub gemini_code: bool,
}

/// An alias, OAuth slot or environment prefix may belong to only one
/// configured route. There is no fallback to the parent's credentials.
pub struct Connections {
    names: HashSet<String>,
    slots: HashSet<String>,
    namespaces: HashSet<String>,
    store: Arc<dyn Documents>,
    trigger_ratio: f64,
}

impl Connections {
    pub fn new(default: &Config, slot: Option<&str>, store: Arc<dyn Documents>) -> Self {
        Self {
            names: HashSet::from([default.connection.clone()]),
            slots: slot.into_iter().map(str::to_owned).collect(),
            namespaces: HashSet::from(["TUKA".to_owned()]),
            store,
            trigger_ratio: default.trigger_ratio,
        }
    }
    pub fn load(&mut self, role: Role, json: &str) -> Result<Loaded> {
        let p: Preset = serde_json::from_str(json).map_err(|_| Error::Config)?;
        if p.provider.trim().is_empty()
            || p.provider.trim() != p.provider
            || p.provider.len() > 128
            || p.provider.chars().any(char::is_control)
            || self.names.contains(&p.provider)
            || p.oauth_slot
                .as_ref()
                .is_some_and(|s| self.slots.contains(s))
            || role != Role::Main && (p.files || p.gemini_search || p.gemini_code)
            || role == Role::Coding && p.images
            || p.files
                && !matches!(
                    p.profile,
                    Profile::Responses | Profile::Oauth | Profile::Developer | Profile::Vertex
                )
            || (p.gemini_search || p.gemini_code)
                && (!p.profile.gemini() || p.model.to_ascii_lowercase().contains("gemini-2.5"))
        {
            return Err(Error::Config);
        }
        let prefix = match role {
            Role::Coding => "TUKA_CODING".to_owned(),
            Role::Browser => "TUKA_BROWSER".to_owned(),
            Role::Computer => "TUKA_COMPUTER".to_owned(),
            Role::Main => {
                if !p
                    .provider
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    return Err(Error::Config);
                }
                format!(
                    "TUKA_ROUTE_{}",
                    p.provider.to_ascii_uppercase().replace('-', "_")
                )
            }
        };
        if self.namespaces.contains(&prefix) {
            return Err(Error::Config);
        }
        let mut cfg = Config::new(p.profile, p.base_url, &p.provider, p.model);
        cfg.project = p.project;
        if let Some(location) = p.location {
            cfg.location = location
        }
        cfg.thinking = p.thinking_level;
        cfg.max_input_tokens = p.max_input_tokens;
        cfg.trigger_ratio = self.trigger_ratio;
        cfg.summary = matches!(
            p.profile,
            Profile::Oauth | Profile::Responses | Profile::Grok
        );
        let model = Provider::from_environment(
            cfg,
            p.oauth_slot.as_deref(),
            Some(self.store.clone()),
            &prefix,
        )?;
        self.names.insert(p.provider.clone());
        self.namespaces.insert(prefix);
        if let Some(slot) = p.oauth_slot {
            self.slots.insert(slot);
        }
        let thinking = serde_json::to_value(p.thinking_level)
            .map_err(|_| Error::Config)?
            .as_str()
            .ok_or(Error::Config)?
            .to_owned();
        Ok(Loaded {
            provider: p.provider,
            profile: p.profile,
            model: Arc::new(model),
            thinking,
            images: p.images,
            files: p.files,
            gemini_search: p.gemini_search,
            gemini_code: p.gemini_code,
        })
    }
}
/// Host-approved variants of an existing connection. Options cannot override
/// the transport, credential binding, tool declarations or account.
pub struct Choice {
    pub provider: String,
    pub model: Arc<Provider>,
    pub thinking: String,
    pub max_input_tokens: Option<u64>,
}
impl Choice {
    pub fn load(main: &Provider, routes: &[Loaded], raw: &str) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields, rename_all = "camelCase")]
        struct OptionSpec {
            provider: String,
            id: String,
            #[serde(default)]
            thinking_level: Thinking,
            max_input_tokens: Option<u64>,
        }
        let spec: OptionSpec = serde_json::from_str(raw).map_err(|_| Error::Config)?;
        if spec.id.is_empty()
            || spec.id.trim() != spec.id
            || spec.id.len() > 512
            || spec.id.chars().any(char::is_control)
        {
            return Err(Error::Config);
        }
        let base = if spec.provider == main.cfg.connection {
            main
        } else {
            routes
                .iter()
                .find(|item| item.provider == spec.provider)
                .ok_or(Error::Config)?
                .model
                .as_ref()
        };
        if spec.id == base.cfg.model && spec.thinking_level == base.cfg.thinking {
            return Err(Error::Config);
        }
        let mut cfg = base.cfg.clone();
        cfg.model = spec.id;
        cfg.thinking = spec.thinking_level;
        if let Some(cap) = spec.max_input_tokens {
            cfg.max_input_tokens = Some(cap);
        }
        let thinking = serde_json::to_value(cfg.thinking)
            .map_err(|_| Error::Config)?
            .as_str()
            .ok_or(Error::Config)?
            .to_owned();
        let model = Arc::new(Provider::new(cfg, base.credentials.clone())?);
        Ok(Self {
            provider: spec.provider,
            model,
            thinking,
            max_input_tokens: spec.max_input_tokens,
        })
    }
}
