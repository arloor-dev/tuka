use super::*;
use tuka_agent::main_agent::AgentRoute;

pub(super) fn environment() -> (Value, Vec<String>) {
    let mut env = json!({});
    // The view reports all nonempty overrides (including shadowed aliases)
    // in the same order as the clients' settings groups.
    let names = [
        "TUKA_WORKSPACE_DIR",
        "DEEPSEEK_API_KEY",
        "DEEPSEEK_BASE_URL",
        "DEEPSEEK_WEB_SEARCH_MODE",
        "DEEPSEEK_WEB_SEARCH_PRIORITY",
        "OPENAI_API_KEY",
        "OPENAI_BASE_URL",
        "OPENAI_MODEL",
        "GROK_API_KEY",
        "GROK_BASE_URL",
        "GROK_MODEL",
        "OPENCODE_API_KEY",
        "OPENCODE_MODEL",
        "VERTEX_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_VERTEX_BASE_URL",
        "GEMINI_BASE_URL",
        "GOOGLE_CLOUD_PROJECT",
        "GCP_PROJECT",
        "GOOGLE_CLOUD_LOCATION",
        "GOOGLE_CLOUD_REGION",
        "GEMINI_MODEL",
        "FEISHU_APP_ID",
        "FEISHU_APP_SECRET",
        "TUKA_MEMORY_ENABLED",
        "TUKA_IDLE_COMPACTION_ENABLED",
        "TUKA_IDLE_COMPACTION_MINUTES",
        "TUKA_IDLE_COMPACTION_MIN_TOKENS",
    ]
    .into_iter()
    .filter(|name| std::env::var(name).is_ok_and(|v| !v.trim().is_empty()))
    .map(String::from)
    .collect();
    if let Ok(name) = std::env::var("TUKA_DEFAULT_MODEL") {
        env["defaultModel"] = json!(name.trim().to_ascii_lowercase());
    }
    for (key, field) in [
        ("TUKA_IDLE_COMPACTION_MINUTES", "idleCompactionMinutes"),
        ("TUKA_IDLE_COMPACTION_MIN_TOKENS", "idleCompactionMinTokens"),
    ] {
        if let Ok(value) = std::env::var(key)
            && let Ok(n) = value.trim().parse::<i64>()
            && n > 0
        {
            env["context"][field] = json!(n)
        }
    }
    for (id, k, keys) in [
        ("feishu", "appId", "FEISHU_APP_ID"),
        ("feishu", "appSecret", "FEISHU_APP_SECRET"),
        ("openai", "apiKey", "OPENAI_API_KEY"),
        ("openai", "baseUrl", "OPENAI_BASE_URL"),
        ("openai", "model", "OPENAI_MODEL"),
        ("deepseek", "apiKey", "DEEPSEEK_API_KEY"),
        ("deepseek", "baseUrl", "DEEPSEEK_BASE_URL"),
        ("grok", "apiKey", "GROK_API_KEY"),
        ("grok", "baseUrl", "GROK_BASE_URL"),
        ("grok", "model", "GROK_MODEL"),
        ("opencode-go", "apiKey", "OPENCODE_API_KEY"),
        ("opencode-go", "model", "OPENCODE_MODEL"),
        (
            "gemini",
            "apiKey",
            "VERTEX_API_KEY GEMINI_API_KEY GOOGLE_API_KEY",
        ),
        (
            "gemini",
            "baseUrl",
            "GOOGLE_VERTEX_BASE_URL GEMINI_BASE_URL",
        ),
        ("gemini", "model", "GEMINI_MODEL"),
        ("gemini", "project", "GOOGLE_CLOUD_PROJECT GCP_PROJECT"),
        (
            "gemini",
            "location",
            "GOOGLE_CLOUD_LOCATION GOOGLE_CLOUD_REGION",
        ),
        (
            "gemini",
            "credentialsFile",
            "GOOGLE_APPLICATION_CREDENTIALS",
        ),
    ] {
        for key in keys.split_whitespace() {
            if let Ok(v) = std::env::var(key)
                && !v.trim().is_empty()
            {
                env[id][k] = json!(v.trim());
                break;
            }
        }
    }
    if let Ok(mode) = std::env::var("DEEPSEEK_WEB_SEARCH_MODE") {
        let mode = mode.trim().to_ascii_lowercase();
        if matches!(mode.as_str(), "deepseek_native" | "hosted_model") {
            env["deepseek"]["webSearchMode"] = json!(mode);
        }
    }
    if let Ok(raw) = std::env::var("DEEPSEEK_WEB_SEARCH_PRIORITY")
        && !raw.trim().is_empty()
    {
        env["deepseek"]["webSearchPriority"] = json!(raw.split(',').collect::<Vec<_>>());
    }
    for (key, section, field) in [
        ("TUKA_MEMORY_ENABLED", "memory", "enabled"),
        (
            "TUKA_IDLE_COMPACTION_ENABLED",
            "context",
            "idleCompactionEnabled",
        ),
    ] {
        if let Ok(s) = std::env::var(key) {
            if let Some(v) = match s.trim() {
                "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
                "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
                _ => None,
            } {
                env[section][field] = json!(v)
            }
        }
    }
    (env, names)
}
impl Settings {
    pub(crate) fn provider_config(&self, id: &str) -> Value {
        let mut config = self.file[id].clone();
        if let Some(env) = self.env[id].as_object() {
            for (key, v) in env {
                config[key] = v.clone()
            }
        }
        if id == "opencode-go" && config.is_object() {
            config["baseUrl"] = json!("")
        }
        config
    }
    pub(super) fn memory_enabled(&self) -> bool {
        self.env["memory"]["enabled"]
            .as_bool()
            .unwrap_or(self.file["memory"]["enabled"] == true)
    }
    pub(super) fn owner(&self, base: &Local) -> Local {
        let mut local = base.clone();
        local.sources.roots = vec![self.workspace.clone()];
        local.permissions.memory = self.memory_enabled();
        local
    }
    pub(super) fn agent_routes(&self, entries: &mut BTreeMap<String, Connection>) -> Result<()> {
        for role in ["coding", "browser", "computer"] {
            let spec = &self.roles[role];
            let provider = text(spec, "provider");
            let Some(base) = entries.get(provider) else {
                continue;
            };
            let route = Selection {
                name: provider.to_string(),
                model: base.model.clone(),
                local: base.local.clone(),
            };
            let model = if provider == "deepseek" {
                ""
            } else {
                text(spec, "model")
            };
            let level = if !model.is_empty()
                && (provider == "opencode-go" || provider.starts_with("responses-"))
            {
                setting(spec, "thinkingLevel", "auto")
            } else {
                text(spec, "thinkingLevel")
            };
            let selected = self.variant(route, model, level)?;
            let child = AgentRoute {
                provider: provider.into(),
                model: selected.model,
                images: selected.local.images,
                thinking: selected.local.thinking,
                codex: selected.local.codex,
            };
            for c in entries.values_mut() {
                match role {
                    "coding" => c.local.coding = Some(child.clone()),
                    "browser" => c.local.browser = Some(child.clone()),
                    _ => c.local.computer = Some(child.clone()),
                }
            }
        }
        Ok(())
    }
}
impl Host {
    pub(crate) fn live_local(&self) -> Local {
        let profiles = self.profiles();
        if let Some(c) = profiles.entries.get(&profiles.default) {
            return c.local.clone();
        }
        profiles
            .settings
            .as_ref()
            .map_or_else(|| self.local.clone(), |s| s.owner(&self.local))
    }
}
