//! Only the process owner provides model endpoints and credentials. Each
//! session chooses a preset once. Replies, resumes, queued work, compaction
//! and side chats resolve through the same durable binding.
use super::*;
use std::collections::BTreeMap;
use tuka_provider::{Profile, preset::Loaded};

#[derive(Clone)]
pub(crate) struct Connection {
    pub(super) model: Arc<dyn Model>,
    pub(super) local: Local,
}
pub(crate) struct Profiles {
    pub default: String,
    pub entries: BTreeMap<String, Connection>,
    pub choices: Vec<Choice>,
    pub settings: Option<settings::Settings>,
}
#[derive(Clone)]
pub(crate) struct Selection {
    pub name: String,
    pub model: Arc<dyn Model>,
    pub local: Local,
}
impl Selection {
    fn new(name: &str, c: &Connection) -> Self {
        Self {
            name: name.to_owned(),
            model: c.model.clone(),
            local: c.local.clone(),
        }
    }
    pub fn info(&self, profiles: &Profiles) -> Value {
        let third = profiles.settings.as_ref().and_then(|s| s.third(&self.name));
        let id = &self.model.route().model;
        let mut info = json!({"name":self.name,
            "supportsImages":self.local.images,"supportsFiles":self.local.files,
            "chatModel":{"id":id,"catalogProvider":profiles.settings.as_ref().map_or(self.name.as_str(),|s|s.source(&self.name)),"thinkingLevel":self.local.thinking,
            "thinkingLevels":profiles.levels(&self.name,id)}});
        if let Some(cfg) = third {
            info["displayName"] = cfg["name"].clone();
            info["providerType"] = json!("third-party-responses");
            info["chatModel"]["supportsImages"] = json!(self.local.images);
            if let Some(d) = profiles
                .settings
                .as_ref()
                .and_then(|s| s.model_metadata(&self.name, id))
            {
                info["chatModel"]["inferred"] = json!(d.inferred);
                info["chatModel"]["advertisedDefaultThinking"] =
                    json!(d.advertised_default_thinking.unwrap_or_default());
                if let Some(images) = d.supports_images {
                    info["supportsImages"] = json!(images);
                    info["chatModel"]["supportsImages"] = json!(images);
                }
            }
        }
        info
    }
}
pub fn hosted(profile: Profile, search: bool, code: bool) -> Vec<Value> {
    match profile {
        Profile::Developer | Profile::Vertex => {
            let mut tools = vec![];
            if search {
                tools.push(json!({"type":"web_search"}))
            }
            if code {
                tools.push(json!({"type":"code_interpreter"}))
            }
            tools
        }
        Profile::Responses | Profile::Oauth => vec![json!({"type":"web_search"})],
        Profile::Grok => vec![
            json!({"type":"web_search","enable_image_understanding":true,"enable_image_search":true}),
            json!({"type":"x_search","enable_image_understanding":true,"enable_video_understanding":true}),
            json!({"type":"code_interpreter"}),
        ],
        _ => vec![],
    }
}

pub(super) fn bind(
    owner: &Local,
    default: &str,
    routes: Vec<Loaded>,
    binding: &mut Value,
) -> Result<BTreeMap<String, Connection>> {
    let mut connections = BTreeMap::new();
    for (kind, child) in [
        ("coding", &owner.coding),
        ("browser", &owner.browser),
        ("computer", &owner.computer),
    ] {
        if let Some(child) = child {
            if child.provider == default || child.provider.trim().is_empty() {
                return Err(Error::Config);
            }
            binding[kind] = json!({"provider":child.provider,"route":child.model.route()});
            if kind != "coding" {
                binding[kind]["images"] = json!(child.images)
            }
        }
    }
    for p in routes {
        if p.provider == default || connections.contains_key(&p.provider) {
            return Err(Error::Config);
        }
        let mut local = owner.clone();
        local.codex = p.profile.codex();
        local.thinking = p.thinking;
        local.images = p.images;
        local.files = p.files;
        local.max_image_dimension = (p.profile == Profile::Deepseek).then_some(8192);
        local.hosted = hosted(p.profile, p.gemini_search, p.gemini_code);
        // An additional connection cannot inherit the default search
        // credential. Keep the public web_search declaration where required.
        local.search = matches!(
            p.profile,
            Profile::OpenCode | Profile::Deepseek | Profile::Compatible
        )
        .then(|| Arc::new(tuka_tools::web::WebSearch::default()));
        binding["routes"][&p.provider] = json!({"route":p.model.route(),"thinking":local.thinking,
            "images":local.images,"files":local.files,"hosted":local.hosted});
        connections.insert(
            p.provider,
            Connection {
                model: p.model,
                local,
            },
        );
    }
    Ok(connections)
}

impl Host {
    pub(crate) fn profiles(&self) -> Arc<Profiles> {
        self.profiles
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub(crate) fn connection_name(&self, sid: &str) -> Result<String> {
        let saved = self.runs.queue.session_model(sid)?;
        Ok(if saved.connection.is_empty() {
            self.profiles().default.clone()
        } else {
            saved.connection
        })
    }
    pub(crate) fn selected(&self, sid: &str) -> Result<Selection> {
        self.selected_from(sid, &self.profiles())
    }
    pub(super) fn selected_from(&self, sid: &str, profiles: &Profiles) -> Result<Selection> {
        let saved = self.runs.queue.session_model(sid)?;
        let mut selected = profiles.choose(&saved.connection, &saved.model, &saved.thinking)?;
        if let Some(m) = profiles.settings.as_ref().and_then(|s| s.mcp.as_ref()) {
            selected.local.mcp = m.manager()
        }
        Ok(selected)
    }
}
pub(super) struct Choice {
    provider: String,
    connection: Connection,
}

pub(super) fn bind_choices(
    (owner, local, model): (&str, &Local, &Arc<dyn Model>),
    routes: &BTreeMap<String, Connection>,
    options: Vec<tuka_provider::preset::Choice>,
    binding: &mut Value,
) -> Result<Vec<Choice>> {
    let mut choices = vec![];
    for option in options {
        let (base, parent) = if option.provider == owner {
            (local, model)
        } else {
            let alt = routes.get(&option.provider).ok_or(Error::Config)?;
            (&alt.local, &alt.model)
        };
        let route = option.model.route();
        if route.provider != parent.route().provider
            || !base.hosted.is_empty() && route.model.to_ascii_lowercase().contains("gemini-2.5")
            || (route.model == parent.route().model && option.thinking == base.thinking)
            || !binding["choices"][&option.provider][&route.model][&option.thinking].is_null()
        {
            return Err(Error::Config);
        }
        binding["choices"][&option.provider][&route.model][&option.thinking] =
            json!({"maxInputTokens":option.max_input_tokens});
        let mut selected = base.clone();
        selected.thinking = option.thinking;
        choices.push(Choice {
            provider: option.provider,
            connection: Connection {
                model: option.model,
                local: selected,
            },
        });
    }
    Ok(choices)
}

impl Profiles {
    pub fn select(&self, name: &str) -> Result<Selection> {
        let name = if name.is_empty() { &self.default } else { name };
        let (id, c) = self.entries.get_key_value(name).ok_or(Error::Unsupported)?;
        Ok(Selection::new(id, c))
    }
    pub fn all_models(&self) -> impl Iterator<Item = Selection> + '_ {
        let mut models = Vec::with_capacity(self.entries.len());
        if let Some(s) = &self.settings {
            models.extend(
                s.presentation_order()
                    .filter_map(|name| self.entries.get(name).map(|c| Selection::new(name, c))),
            );
        } else {
            models.extend(self.entries.iter().map(|(name, c)| Selection::new(name, c)));
            models.sort_by_key(|m| m.name != self.default);
        }
        models.into_iter()
    }
    fn variants(&self) -> impl Iterator<Item = Selection> + '_ {
        self.choices
            .iter()
            .map(|c| Selection::new(&c.provider, &c.connection))
    }
    pub fn choose(&self, provider: &str, id: &str, thinking: &str) -> Result<Selection> {
        let base = self.select(provider)?;
        if let Some(s) = &self.settings {
            return s.variant(base, id, thinking);
        }
        if (id.is_empty() || id == base.model.route().model)
            && (thinking.is_empty() || thinking == base.local.thinking)
        {
            return Ok(base);
        }
        let id = if id.is_empty() {
            &base.model.route().model
        } else {
            id
        };
        self.variants()
            .find(|s| {
                s.name == base.name
                    && s.model.route().model == id
                    && (thinking.is_empty() || s.local.thinking == thinking)
            })
            .ok_or(Error::Unsupported)
    }
    pub fn levels(&self, provider: &str, id: &str) -> Vec<String> {
        if let Some(settings) = &self.settings {
            return settings.levels(provider, id);
        }
        self.all_models()
            .chain(self.variants())
            .filter(|s| s.name == provider && s.model.route().model == id)
            .map(|s| s.local.thinking)
            .collect()
    }
    /// Client discovery is limited to the models users can actually select.
    /// Upstream catalogs are not an authorization source.
    pub(crate) fn catalog(&self, provider: &str) -> Result<Value> {
        if provider.trim().is_empty() {
            return Err(Error::Input);
        }
        let primary = self.select(provider)?;
        let mut models = vec![];
        let mut seen = std::collections::HashSet::new();
        for s in self
            .all_models()
            .chain(self.variants())
            .filter(|s| s.name == provider)
        {
            let id = &s.model.route().model;
            if seen.insert(id.clone()) {
                models.push(json!({"id":id,"name":id,"thinkingLevels":self.levels(provider,id),
                    "defaultThinking":s.local.thinking,"supportsImages":s.local.images,"inferred":false}));
            }
        }
        Ok(
            json!({"source":primary.name,"defaultModel":primary.model.route().model,
            "refreshAfterSeconds":300,"models":models}),
        )
    }
}
