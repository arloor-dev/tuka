//! Process-owned Desktop configuration. Keep private input separate from
//! the wire view. Never return a config object with a blacklist of secrets.
use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
};
use tuka_provider::{Config, Profile, Provider, Thinking, Token, preset::Loaded};
use tuka_tools::skills::Sources;

pub(crate) mod catalog;
mod edit;
mod persist;
mod routes;
mod search;
use crate::connections::{Connection, Profiles, Selection};
use std::collections::BTreeMap;
#[derive(Clone)]
pub struct Settings {
    pub(crate) headless: bool,
    pub(crate) sidecar: bool,
    pub external_managed_restart: bool,
    key_file: Option<PathBuf>,
    pub(crate) mcp: Option<Arc<tuka_tools::mcp::Administration>>,
    pub(crate) oauth: Arc<tuka_provider::oauth::Accounts>,
    revision_seed: Uuid,
    pub(crate) roles: Value,
    env: Value,
    overrides: Vec<String>,
    transports: BTreeMap<String, Arc<Provider>>,
    catalogs: Arc<catalog::Cache>,
    choices: Value,
    preferred: String,
    pub(crate) dir: PathBuf,
    pub(crate) file: Value,
    workspace: PathBuf,
    home: PathBuf,
    builtin: Option<PathBuf>,
}

const BUILTIN: [(&str, Profile, &str, &str); 6] = [
    (
        "openai",
        Profile::Responses,
        "https://api.openai.com/v1",
        "gpt-5.6-terra",
    ),
    (
        "deepseek",
        Profile::Deepseek,
        "https://api.deepseek.com",
        "deepseek-flash",
    ),
    (
        "opencode-go",
        Profile::OpenCode,
        "https://opencode.ai/inference/go/openai/v1",
        "deepseek-v4.1-flash",
    ),
    ("grok", Profile::Grok, "https://api.x.ai/v1", "grok-4.6"),
    (
        "gemini",
        Profile::Vertex,
        "https://aiplatform.googleapis.com",
        "gemini-4-hydrogen",
    ),
    (
        "googleAiStudio",
        Profile::Developer,
        "https://generativelanguage.googleapis.com",
        "gemini-4-hydrogen",
    ),
];
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default().trim()
}
fn setting<'a>(v: &'a Value, k: &str, default: &'a str) -> &'a str {
    match text(v, k) {
        "" => default,
        s => s,
    }
}
fn fields(v: &Value, names: &[&str]) -> Value {
    let mut view = json!({});
    for &k in names {
        if let Some(value) = v.get(k) {
            view[k] = value.clone();
        }
    }
    view
}

impl Settings {
    pub(crate) fn remote_config(&self) -> Value {
        let mut c = self.file["remoteAccess"].clone();
        if self.headless {
            c["enabled"] = json!(c["headlessEnabled"] == true);
            c["tunnel"]["enabled"] = json!(c["tunnel"]["headlessEnabled"] == true);
        }
        c
    }
    pub fn mcp_administration(&self) -> Option<std::sync::Weak<tuka_tools::mcp::Administration>> {
        self.mcp.as_ref().map(Arc::downgrade)
    }

    pub fn load(dir: &Path, workspace: Option<PathBuf>, builtin: Option<PathBuf>) -> Result<Self> {
        Self::service(dir, workspace, builtin, false, true)
    }
    pub fn service(
        dir: &Path,
        workspace: Option<PathBuf>,
        builtin: Option<PathBuf>,
        headless: bool,
        sidecar: bool,
    ) -> Result<Self> {
        let path = dir.join("config.json");
        let file = Self::read(&path)?;
        // Sources::freeze validates canonical host bindings. Temporary macOS
        // homes often use /var or /tmp aliases, and Windows uses extended paths.
        let home = std::env::home_dir()
            .ok_or(Error::Config)?
            .canonicalize()
            .map_err(|_| Error::Config)?;
        let builtin = builtin
            .map(|dir| dir.canonicalize())
            .transpose()
            .map_err(|_| Error::Config)?;
        let workspace = workspace.unwrap_or_else(|| match text(&file, "workspaceDir") {
            "" => home.join("tuka-workspace"),
            p => p.into(),
        });
        if !workspace.is_absolute() {
            return Err(Error::Config);
        }
        fs::create_dir_all(&workspace).map_err(|_| Error::Storage)?;
        let workspace = workspace.canonicalize().map_err(|_| Error::Config)?;
        if workspace.starts_with(dir) {
            return Err(Error::Denied);
        }
        let (env, overrides) = routes::environment();
        Ok(Self {
            headless,
            sidecar,
            external_managed_restart: false,
            key_file: None,
            roles: json!({}),
            env,
            overrides,
            revision_seed: Uuid::new_v4(),
            oauth: tuka_provider::oauth::Accounts::open(dir)?,
            mcp: if headless || !sidecar {
                None
            } else {
                match tuka_tools::mcp::Administration::open(dir) {
                    Ok(v) => Some(v),
                    Err(_) => {
                        log::warn!("Cannot safely read mcp.json");
                        None
                    }
                }
            },
            transports: BTreeMap::new(),
            catalogs: Default::default(),
            choices: json!({}),
            preferred: String::new(),
            dir: dir.to_owned(),
            file,
            workspace,
            home,
            builtin,
        })
    }
    pub fn exclude_key_file(&mut self, path: PathBuf) {
        self.key_file = Some(path)
    }
    pub(super) fn telemetry(&self) -> &Value {
        &self.file["telemetry"]
    }
    pub(super) fn export_address(&self, provider: &str) -> String {
        let source = self.source(provider);
        let base = match source {
            "openaiOAuth" => tuka_provider::oauth::RESOURCE.to_owned(),
            s if s.starts_with("responses-") || s == "opencode-go" => return String::new(),
            _ => setting(
                &self.provider_config(source),
                "baseUrl",
                BUILTIN
                    .iter()
                    .find(|(id, ..)| *id == source)
                    .map_or("", |t| t.2),
            )
            .to_owned(),
        };
        // Never include credentials, path parameters, query strings or fragments.
        url::Url::parse(&base)
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default()
    }
    pub(crate) fn terminal_enabled(&self) -> bool {
        self.file["remoteAccess"]["allowRemoteTerminal"]
            .as_bool()
            .unwrap_or(true)
    }
    pub(crate) fn validate_disk(&self) -> Result<()> {
        Self::read(&self.dir.join("config.json")).map(|_| ())
    }
    fn idle_limits(&self, overrides: &Value) -> (u64, u64) {
        let configured = &self.file["context"];
        let positive = |name: &str, default| {
            overrides[name]
                .as_u64()
                .filter(|v| *v > 0)
                .or_else(|| configured[name].as_u64().filter(|v| *v > 0))
                .unwrap_or(default)
        };
        (
            positive("idleCompactionMinutes", 20).clamp(1, 1440),
            positive("idleCompactionMinTokens", 85000).clamp(5000, 500000),
        )
    }
    pub fn idle(&self) -> Option<(u64, u64)> {
        self.env["context"]["idleCompactionEnabled"]
            .as_bool()
            .unwrap_or(self.file["context"]["idleCompactionEnabled"] == true)
            .then(|| self.idle_limits(&self.env["context"]))
    }
    pub(crate) fn third(&self, id: &str) -> Option<&Value> {
        self.file["thirdPartyResponses"]
            .as_array()?
            .iter()
            .find(|c| text(c, "id") == id)
    }
    pub(crate) fn feishu(&self) -> tuka_channels::feishu::Config {
        let raw = &self.file["feishu"];
        let env = &self.env["feishu"];
        tuka_channels::feishu::Config {
            app: setting(env, "appId", text(raw, "appId")).to_owned(),
            secret: setting(env, "appSecret", text(raw, "appSecret")).to_owned(),
            unbound_dm: raw["allowUnboundDm"] == true,
            groups: raw["allowedGroupChatIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }
    pub(crate) fn view(&self, default: &str) -> Value {
        let cfg = &self.file;
        let (minutes, minimum) = self.idle_limits(&Value::Null);
        let mut view = json!({"memory":{"enabled":cfg["memory"]["enabled"]==true},
            "context":fields(&cfg["context"],&["triggerRatio","idleCompactionEnabled"]),
            "useGoogleAiStudio":cfg["useGoogleAiStudio"]==true,
            "telemetry":fields(&cfg["telemetry"],&["serviceName","endpoint","traceContent"])});
        view["context"]["idleCompactionMinutes"] = json!(minutes);
        view["context"]["idleCompactionMinTokens"] = json!(minimum);
        let telemetry_key = text(&cfg["telemetry"], "apiKey");
        if !telemetry_key.is_empty() {
            view["telemetry"]["apiKey"] = json!(remote::masked(telemetry_key));
        }
        let fs = &cfg["feishu"];
        let secret = text(fs, "appSecret");
        view["feishu"] = json!({"appId":text(fs,"appId"),"hasAppSecret":!secret.is_empty(),"appSecretMasked":remote::masked(secret),
            "allowUnboundDm":fs["allowUnboundDm"]==true,"allowedGroupChatIds":fs["allowedGroupChatIds"].as_array().cloned().unwrap_or_default()});
        view["remoteAccess"] = remote::view(&self.remote_config());
        view["revision"] = json!(self.revision());
        view["subagentModels"] = self.roles.clone();
        view["webSearch"] = self.search_view();
        view["environmentOverrides"] = json!(
            self.overrides
                .iter()
                .filter(
                    |v| self.file["webSearch"].is_null() || !v.starts_with("DEEPSEEK_WEB_SEARCH_")
                )
                .collect::<Vec<_>>()
        );
        if let Ok(status) = self.oauth.status() {
            view["openAiOAuth"] = status
        }
        view["dataDir"] = json!(self.dir);
        view["workspaceDir"] = json!(self.workspace);
        view["defaultModel"] = json!(default);
        for (id, profile, _, default) in BUILTIN {
            let p = &cfg[id];
            let mut item = fields(
                p,
                &[
                    "authMode",
                    "baseUrl",
                    "model",
                    "thinkingLevel",
                    "project",
                    "location",
                    "credentialsFile",
                    "maxInputTokens",
                    "maxOutputTokens",
                    "oauthModel",
                    "oauthThinkingLevel",
                    "webSearchMode",
                    "webSearchPriority",
                ],
            );
            let key = text(p, "apiKey");
            item["hasApiKey"] = json!(!key.is_empty());
            if !key.is_empty() {
                item["apiKeyMasked"] = json!(remote::masked(key));
            }
            let default = setting(&self.env[id], "model", default);
            item["defaultModel"] = json!(default);
            self.merge_choice(&mut item, id);
            if id == "openai" {
                let (oauth_id, level, legacy) = self.oauth_settings();
                if legacy && text(p, "authMode") == "chatgpt_oauth" {
                    item["oauthModel"] = json!(oauth_id);
                    item["oauthThinkingLevel"] = json!(level);
                }
                item["oauthDefaultModel"] = json!(tuka_provider::oauth::DEFAULT_MODEL);
                self.merge_choice(&mut item, "openaiOAuth");
                let oauth_id = setting(
                    &item,
                    "oauthModel",
                    if oauth_id.is_empty() {
                        tuka_provider::oauth::DEFAULT_MODEL
                    } else {
                        oauth_id
                    },
                );
                item["oauthThinkingLevels"] =
                    json!(tuka_provider::inferred_levels(Profile::Oauth, oauth_id));
            } else if id == "deepseek" {
                item["model"] = json!(default)
            } else if id == "opencode-go" && text(&item, "thinkingLevel").is_empty() {
                item["thinkingLevel"] = json!("auto")
            }
            let model = setting(&item, "model", default);
            let effective = if id == "opencode-go" {
                model
            } else {
                setting(&self.env[id], "model", model)
            };
            let levels = tuka_provider::inferred_levels(profile, effective);
            if !levels.is_empty() {
                item["thinkingLevels"] = json!(levels);
            }
            if matches!(id, "deepseek" | "opencode-go") {
                item["webSearchMode"] = json!(search::mode(p));
                item["webSearchPriority"] = json!(search::priority(p));
            }
            view[id] = item;
        }
        view["thirdPartyResponses"] = Value::Array(
            cfg["thirdPartyResponses"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let mut public = fields(
                        c,
                        &[
                            "id",
                            "name",
                            "baseUrl",
                            "catalogUrl",
                            "catalogSendKey",
                            "model",
                            "thinkingLevel",
                            "maxInputTokens",
                            "maxOutputTokens",
                            "hostedTools",
                        ],
                    );
                    self.merge_choice(&mut public, text(c, "id"));
                    if text(&public, "thinkingLevel").is_empty() {
                        public["thinkingLevel"] = json!("auto");
                    }
                    public["hasApiKey"] = json!(!text(c, "apiKey").is_empty());
                    public
                })
                .collect(),
        );
        view
    }
    fn provider(
        &self,
        name: &str,
        profile: Profile,
        base: &str,
        default: &str,
        item: &Value,
    ) -> Result<Loaded> {
        let id = if profile == Profile::Deepseek {
            default
        } else {
            setting(item, "model", default)
        };
        let mut cfg = Config::new(profile, setting(item, "baseUrl", base), name, id);
        cfg.thinking = setting(
            item,
            "thinkingLevel",
            if matches!(profile, Profile::Compatible | Profile::OpenCode) {
                "auto"
            } else {
                "high"
            },
        )
        .parse::<Thinking>()?;
        // A product turn accepts four 50 MiB documents; include space for
        // base64 and the rest of the structured request.
        cfg.max_request_bytes = 1 << 30;
        cfg.summary = matches!(profile, Profile::Oauth | Profile::Responses | Profile::Grok);
        cfg.max_input_tokens = item["maxInputTokens"].as_u64().filter(|v| *v > 0);
        cfg.trigger_ratio = self.file["context"]["triggerRatio"]
            .as_f64()
            .filter(|v| *v > 0.0)
            .unwrap_or(0.95);
        if profile == Profile::Vertex {
            cfg.location = setting(item, "location", "global").to_string();
            cfg.project = item["project"]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(String::from);
        }
        let thinking = json!(cfg.thinking)
            .as_str()
            .ok_or(Error::Config)?
            .to_owned();
        let model = if profile == Profile::Vertex {
            cfg.base_url = text(item, "baseUrl").into();
            Provider::vertex(
                cfg,
                text(item, "apiKey"),
                text(item, "credentialsFile"),
                &self.home,
            )?
        } else {
            let credentials: Arc<dyn tuka_provider::Credentials> = if profile == Profile::Oauth {
                self.oauth.credentials()?.ok_or(Error::Auth)?
            } else {
                Arc::new(Token(text(item, "apiKey").to_owned()))
            };
            Provider::new(cfg, credentials)?
        };
        let model = Arc::new(model);
        Ok(Loaded {
            model,
            provider: name.into(),
            profile,
            thinking,
            images: !matches!(profile, Profile::OpenCode),
            files: matches!(
                profile,
                Profile::Responses | Profile::Oauth | Profile::Developer | Profile::Vertex
            ),
            gemini_search: false,
            gemini_code: false,
        })
    }
    fn oauth_settings(&self) -> (&str, &str, bool) {
        let p = &self.file["openai"];
        let legacy = ["oauthModel", "apiKey", "baseUrl"]
            .iter()
            .all(|k| text(p, k).is_empty());
        let id = if legacy {
            text(p, "model")
        } else {
            text(p, "oauthModel")
        };
        let level = setting(
            p,
            "oauthThinkingLevel",
            if legacy {
                setting(p, "thinkingLevel", "high")
            } else {
                "high"
            },
        );
        (id, level, legacy)
    }
    fn oauth_provider(&self) -> Result<Loaded> {
        let (id, level, _) = self.oauth_settings();
        let item = json!({"model":id,"thinkingLevel":level,"maxInputTokens":self.file["openai"]["maxInputTokens"]});
        self.provider(
            "openai",
            Profile::Oauth,
            tuka_provider::oauth::RESOURCE,
            tuka_provider::oauth::DEFAULT_MODEL,
            &item,
        )
    }
    fn providers(&self) -> Result<Vec<Loaded>> {
        let mut routes = vec![];
        let studio = self.file["useGoogleAiStudio"] == true;
        for (id, p, base, model) in BUILTIN {
            if p.gemini() && (p == Profile::Developer) != studio {
                continue;
            }
            let config = self.provider_config(id);
            let item = &config;
            if id == "openai" && text(item, "authMode") == "chatgpt_oauth" {
                if self.oauth.credentials()?.is_some() {
                    routes.push(self.oauth_provider()?)
                }
                continue;
            }
            if text(item, "apiKey").is_empty()
                && !(p == Profile::Vertex
                    && ["credentialsFile", "project", "baseUrl"]
                        .iter()
                        .any(|k| !text(item, k).is_empty()))
            {
                continue;
            }
            routes.push(self.provider(
                if p.gemini() { "gemini" } else { id },
                p,
                base,
                model,
                item,
            )?);
        }
        for item in self.file["thirdPartyResponses"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if text(item, "apiKey").is_empty() {
                continue;
            }
            let name = text(item, "id");
            if !name.starts_with("responses-") {
                return Err(Error::Config);
            }
            routes.push(self.provider(name, Profile::Compatible, "", "", item)?);
        }
        Ok(routes)
    }
}

impl Settings {
    pub(super) fn prepare(mut self, owner: &Local) -> Result<Profiles> {
        let mut entries = BTreeMap::new();
        let owner = self.owner(owner);
        if owner.permissions.memory
            && let Some(d) = &owner.notebook
        {
            d.enable()?;
        }
        self.transports.clear();
        let routes = self.providers()?;
        self.catalogs = catalog::Cache::prepare(&self, &routes);
        for route in routes {
            let name = route.provider;
            let mut local = owner.clone();
            local.codex = route.profile.codex();
            local.thinking = route.thinking;
            local.images = route.images;
            local.files = route.files;
            local.max_image_dimension = (route.profile == Profile::Deepseek).then_some(8192);
            local.hosted = hosted(route.profile, route.gemini_search, route.gemini_code);
            let item = self.third(&name).unwrap_or(
                &self.file[if route.profile == Profile::Oauth {
                    "openai"
                } else {
                    self.source(&name)
                }],
            );
            local.max_output_tokens = item["maxOutputTokens"]
                .as_u64()
                .filter(|v| *v > 0)
                .and_then(|v| v.try_into().ok());
            if route.profile == Profile::Compatible
                && item["hostedTools"]
                    .as_array()
                    .is_some_and(|tools| tools.iter().any(|v| v == "web_search"))
            {
                local.hosted = vec![json!({"type":"web_search"})];
            }
            self.transports.insert(name.clone(), route.model.clone());
            let base = Selection {
                name: name.clone(),
                model: route.model,
                local,
            };
            let choice = &self.choices[self.source(&name)];
            let effective =
                self.variant(base, text(choice, "model"), text(choice, "thinkingLevel"))?;
            let c = Connection {
                local: effective.local,
                model: effective.model,
            };
            if entries.insert(name, c).is_some() {
                return Err(Error::Conflict);
            }
        }
        self.assign_search(&mut entries)?;
        self.agent_routes(&mut entries)?;
        let default = [
            self.preferred.as_str(),
            text(&self.file, "defaultModel"),
            text(&self.env, "defaultModel"),
        ]
        .into_iter()
        .find(|k| entries.contains_key(*k))
        .map(String::from)
        .or_else(|| {
            self.presentation_order()
                .find(|name| entries.contains_key(*name))
                .map(String::from)
        })
        .unwrap_or_default();
        Ok(Profiles {
            entries,
            default,
            settings: Some(self),
            choices: vec![],
        })
    }
    pub(super) fn auxiliary(&self, provider: &str, model: &str) -> Result<Provider> {
        self.transports
            .get(provider)
            .ok_or(Error::Config)?
            .auxiliary(model, self.catalogs.lookup(provider, model).as_ref())
    }
    pub(super) fn model_metadata(&self, name: &str, id: &str) -> Option<tuka_provider::Descriptor> {
        self.catalogs.lookup(name, id)
    }
    pub(super) fn presentation_order(&self) -> impl Iterator<Item = &str> {
        ["openai", "deepseek", "opencode-go", "gemini", "grok"]
            .into_iter()
            .chain(
                self.file["thirdPartyResponses"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| text(c, "id")),
            )
    }
    pub(crate) fn source<'a>(&self, name: &'a str) -> &'a str {
        match name {
            "gemini" if self.file["useGoogleAiStudio"] == true => "googleAiStudio",
            "openai" if self.file["openai"]["authMode"] == "chatgpt_oauth" => "openaiOAuth",
            _ => name,
        }
    }
    pub(crate) fn variant(&self, mut base: Selection, id: &str, level: &str) -> Result<Selection> {
        let id = if id.is_empty() {
            &base.model.route().model
        } else {
            id
        };
        let level = if level.is_empty() {
            base.local.thinking.as_str()
        } else {
            level
        };
        let mut descriptor = self.catalogs.lookup(&base.name, id);
        if self.catalogs.official(&base.name) {
            let d = descriptor.get_or_insert_with(|| tuka_provider::Descriptor {
                id: id.into(),
                ..Default::default()
            });
            catalog::fallback(self.source(&base.name), d);
        }
        if base.name.starts_with("responses-") || base.name == "opencode-go" {
            base.local.images = descriptor
                .as_ref()
                .and_then(|d| d.supports_images)
                .unwrap_or(base.name == "opencode-go" && id == "deepseek-v4.1-flash");
        }
        let limit = descriptor.as_ref().and_then(|d| {
            d.input_token_limit
                .into_iter()
                .chain(d.context_window)
                .min()
        });
        let config = self.third(&base.name).unwrap_or(
            &self.file[if self.source(&base.name) == "openaiOAuth" {
                "openai"
            } else {
                self.source(&base.name)
            }],
        );
        base.local.max_output_tokens = config["maxOutputTokens"]
            .as_u64()
            .filter(|v| *v > 0)
            .and_then(|n| n.try_into().ok());
        let owner = self.transports.get(&base.name).ok_or(Error::Unsupported)?;
        let model = owner.select(id, level.parse().map_err(|_| Error::Input)?, limit)?;
        base.local.thinking = level.to_owned();
        if let Some(d) = descriptor {
            if let Some(images) = d.supports_images {
                base.local.images = images
            }
            if let Some(v) = d.output_token_limit.and_then(|v| u32::try_from(v).ok()) {
                base.local.max_output_tokens =
                    Some(base.local.max_output_tokens.map_or(v, |n| n.min(v)));
            }
        }
        base.model = Arc::new(model);
        Ok(base)
    }
}
impl Host {
    pub fn desktop(store: Arc<Store>, mut settings: Settings, token: &str) -> Result<Arc<Self>> {
        settings.restore_edits(&store)?;
        settings.preferred = store.app_setting("default_model")?.unwrap_or_default();
        if let Some(raw) = store.app_setting("model_choices")? {
            settings.choices = serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
            if !settings.choices.is_object() {
                return Err(Error::Storage);
            }
        }
        let initial = settings.clone();
        crate::tunnel::provision(&mut settings.file)?;
        if settings.file != initial.file {
            settings.save(&initial, &store)?;
        }
        let sources = Sources {
            desktop: true,
            roots: vec![settings.workspace.clone()],
            home: Some(settings.home.clone()),
            bundled: settings.builtin.clone(),
            denied: std::iter::once(settings.dir.clone())
                .chain(settings.key_file.iter().cloned())
                .collect(),
            ..Default::default()
        };
        let mut local = Local::new(sources);
        // Keep the existing operator setting. The service never inherits
        // the small, fixed budgets used by the isolated development CLI.
        let limit = match std::env::var("ADK_MAX_LLM_CALLS") {
            Ok(raw) if !raw.is_empty() => raw.parse::<i64>().unwrap_or(500).max(0) as u64,
            _ => 0,
        };
        local.max_calls = limit;
        local.child_max_calls = limit;
        local.managed = !settings.headless;
        local.headless = settings.headless;
        local.notebook = Some(Arc::new(tuka_tools::notebook::Directory::new(
            &settings.dir,
        )));
        store.init_artifacts()?;
        local.artifact_index = Some(store.clone());
        local.pause_artifact_writes = match std::env::var("TUKA_PAUSE_ARTIFACT_WRITES")
            .unwrap_or_default()
            .trim()
        {
            "1" | "true" | "TRUE" | "True" | "t" | "T" => true,
            "" | "0" | "false" | "FALSE" | "False" | "f" | "F" => false,
            _ => {
                log::warn!("TUKA_PAUSE_ARTIFACT_WRITES must be a boolean");
                return Err(Error::Config);
            }
        };
        local.exports = Some(Arc::new(tuka_tools::artifacts::Exports::desktop(
            &settings.dir,
            APP,
            "local",
        )?));
        local.web = Arc::new(tuka_tools::web::Web::desktop());
        local.permissions.network = true;
        local.permissions.mcp = settings.mcp.is_some();
        if let Some(m) = &settings.mcp {
            local.mcp = m.manager()
        }
        if let Some(git) = tuka_tools::hostenv::executable("git") {
            local.git = tuka_tools::git::Reader::new(&git, &[]).ok().map(Arc::new);
        }
        if !settings.headless {
            local.controllers = tuka_tools::control::Controllers::desktop(&settings.dir);
            local.permissions.control = true;
        }
        local.permissions.command = true;
        local.permissions.write = true;
        local.permissions.delegate = true;
        local.permissions.memory = settings.memory_enabled();
        Self::prepare(&mut local, token)?;
        let models = settings.prepare(&local)?;
        Self::assemble(store, local, token, models, json!({"mode":"desktop"}))
    }
    fn publish_profiles(&self, profiles: Profiles) {
        let mut current = self.profiles.write().unwrap_or_else(|e| e.into_inner());
        if let Some(settings) = profiles.settings.as_ref() {
            if let Some(old) = &current.settings {
                old.catalogs.retire(&settings.catalogs);
            }
            if settings.terminal_enabled() && !self.runs.shared.shutdown.is_cancelled() {
                self.terminals.enable()
            } else {
                self.terminals.disable()
            }
        }
        let changed = current.default != profiles.default;
        *current = Arc::new(profiles);
        self.config_generation.fetch_add(1, Ordering::Release);
        if changed {
            self.runs.publish(
                "default_model_updated",
                json!({"defaultModel":current.default}),
            );
        }
    }
}
impl Host {
    pub(crate) fn save_choice(
        &self,
        previous: &Profiles,
        selected: Selection,
        default: &str,
    ) -> Result<Value> {
        let mut s = previous.settings.clone().ok_or(Error::Denied)?;
        let source = s.source(&selected.name).to_owned();
        let id = &selected.model.route().model;
        s.choices[&source] = json!({"model":id,"thinkingLevel":selected.local.thinking});
        if !default.is_empty() {
            s.preferred = default.to_string()
        }
        let raw = s.choices.to_string();
        let next = s.prepare(&self.local)?;
        let current = next.select(&selected.name)?.info(&next);
        let response = json!({"provider":selected.name,"defaultModel":next.default,"chatModel":current["chatModel"]});
        let mut notice = json!({"provider":selected.name,"catalogProvider":source,"model":id,"thinkingLevel":selected.local.thinking,"defaultModel":next.default});
        let mut updates = vec![("model_choices", raw.as_str())];
        if !default.is_empty() {
            notice["defaultProvider"] = json!(default);
            updates.push(("default_model", default));
        }
        self.store.save_settings(&updates)?;
        self.publish_profiles(next);
        self.runs.publish("chat_model_updated", notice);
        Ok(response)
    }
}
impl Host {
    pub(crate) fn remote_token(&self, rotate: bool) -> Result<Value> {
        let profiles = self.profiles();
        let before = profiles.settings.as_ref().ok_or(Error::Denied)?;
        let old = &before.remote_config();
        if !rotate && text(old, "token").len() >= 32 {
            return Ok(old.clone());
        }
        let mut next = before.clone();
        next.file["remoteAccess"]["token"] = json!(remote::token()?);
        let config = next.remote_config();
        let next = next.prepare(&self.local)?;
        next.settings
            .as_ref()
            .ok_or(Error::Config)?
            .save(before, &self.store)?;
        self.publish_profiles(next);
        self.runs.publish("instance_settings_changed", Value::Null);
        Ok(config)
    }
}
