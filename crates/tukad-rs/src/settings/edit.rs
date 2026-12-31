use super::*;
use std::collections::HashSet;
use url::Url;

fn normalized(raw: &str, catalog: bool) -> Result<String> {
    if raw.is_empty() && catalog {
        return Ok(String::new());
    }
    if raw.len() > 2048 || raw.contains(['\\', '#']) || raw.chars().any(char::is_control) {
        return Err(Error::Input);
    }
    let u = Url::parse(raw).map_err(|_| Error::Input)?;
    let local = match u.host() {
        Some(url::Host::Ipv4(a)) => a.is_loopback(),
        Some(url::Host::Ipv6(a)) => a.is_loopback(),
        Some(url::Host::Domain(d)) => d == "localhost",
        None => return Err(Error::Input),
    };
    if !(u.scheme() == "https" || u.scheme() == "http" && local)
        || !u.username().is_empty()
        || u.password().is_some()
    {
        return Err(Error::Input);
    }
    if catalog {
        return Ok(u.to_string());
    }
    let path = u.path().trim_end_matches('/').to_ascii_lowercase();
    if u.query().is_some()
        || ["/responses", "/models", "/chat/completions"]
            .iter()
            .any(|tail| path.ends_with(tail))
    {
        return Err(Error::Input);
    }
    Ok(u.as_str().trim_end_matches('/').to_string())
}
fn valid_id(id: &str) -> bool {
    id.strip_prefix("responses-").is_some_and(|v| {
        v.len() == 32
            && v.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}
fn model_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && !id.chars().any(|c| c.is_whitespace() || c.is_control())
}
fn items<'a>(v: &'a Value, k: &str) -> Result<&'a [Value]> {
    if v[k].is_null() {
        return Ok(&[]);
    }
    v[k].as_array().map(Vec::as_slice).ok_or(Error::Input)
}
fn patch(
    dst: &mut Value,
    value: &Value,
    strings: &[&str],
    bools: &[&str],
    ints: &[&str],
) -> Result<()> {
    if !value.is_object() {
        return Err(Error::Input);
    }
    if dst.is_null() {
        *dst = json!({})
    }
    if !dst.is_object() {
        return Err(Error::Config);
    }
    for &k in strings {
        if !value[k].is_null() {
            let s = value[k].as_str().ok_or(Error::Input)?.trim();
            if k == "apiKey" && s.is_empty() {
                continue;
            }
            if (k == "thinkingLevel" || k == "oauthThinkingLevel")
                && !s.is_empty()
                && s.parse::<Thinking>().is_err()
            {
                return Err(Error::Input);
            }
            if (k == "model" || k == "oauthModel") && !s.is_empty() && !model_id(s) {
                return Err(Error::Input);
            }
            dst[k] = json!(s);
        }
    }
    for &k in bools {
        if !value[k].is_null() {
            dst[k] = json!(value[k].as_bool().ok_or(Error::Input)?);
        }
    }
    for &k in ints {
        if !value[k].is_null() {
            dst[k] = json!(value[k].as_i64().ok_or(Error::Input)?);
        }
    }
    Ok(())
}

const ROLES: [&str; 3] = ["coding", "browser", "computer"];
fn reset_model(v: &mut Value, p: &Value, field: &str, level: &str, default: &str) {
    if !p[field].is_null() && text(p, field) != text(v, field) && p[level].is_null() {
        v[level] = json!(default)
    }
}
fn override_choice(choices: &mut Value, id: &str, p: &Value, field: &str, level: &str) {
    if let Some(c) = choices.get_mut(id) {
        if !p[field].is_null() && id != "deepseek" && text(p, field) != text(c, "model") {
            c["model"] = json!(text(p, field));
            c["thinkingLevel"] = json!("");
        }
        if !p[level].is_null() {
            c["thinkingLevel"] = json!(text(p, level))
        }
    }
}
fn secret(v: &mut Value, p: &Value) -> Result<()> {
    let clear = p
        .get("clearApiKey")
        .filter(|v| !v.is_null())
        .map(|v| v.as_bool().ok_or(Error::Input))
        .transpose()?
        .unwrap_or_default();
    if clear {
        if !text(p, "apiKey").is_empty() {
            return Err(Error::Input);
        }
        v["apiKey"] = json!("");
    }
    Ok(())
}

fn apply_connection(c: &mut Value, p: &Value, create: bool, remote: bool) -> Result<()> {
    if !p.is_object() {
        return Err(Error::Input);
    }
    let base = if p["baseUrl"].is_null() {
        normalized(text(c, "baseUrl"), false)?
    } else {
        normalized(text(p, "baseUrl"), false)?
    };
    if !create && normalized(text(c, "baseUrl"), false)? != base {
        return Err(Error::Input);
    }
    let prev_catalog = normalized(text(c, "catalogUrl"), true)?;
    let catalog = if p["catalogUrl"].is_null() {
        prev_catalog.clone()
    } else {
        normalized(text(p, "catalogUrl"), true)?
    };
    let changed = catalog != prev_catalog;
    if changed {
        c["catalogSendKey"] = json!(false)
    }
    let trusted = c["catalogSendKey"] == true && !changed;
    let same = catalog.is_empty()
        || Url::parse(&base).map_err(|_| Error::Input)?.origin()
            == Url::parse(&catalog).map_err(|_| Error::Input)?.origin();
    if remote
        && !trusted
        && !same
        && p["catalogSendKey"] == true
        && !text(c, "apiKey").is_empty()
        && p["clearApiKey"] != true
        && (text(p, "apiKey").is_empty() || text(c, "apiKey") == text(p, "apiKey"))
    {
        return Err(Error::Denied);
    }
    reset_model(c, p, "model", "thinkingLevel", "auto");
    patch(
        c,
        p,
        &["name", "model", "apiKey", "thinkingLevel"],
        &["catalogSendKey"],
        &["maxInputTokens", "maxOutputTokens"],
    )?;
    c["baseUrl"] = json!(base);
    c["catalogUrl"] = json!(catalog);
    if same {
        c["catalogSendKey"] = json!(false)
    }
    if text(c, "thinkingLevel").is_empty() {
        c["thinkingLevel"] = json!("auto")
    }
    if !p["hostedTools"].is_null() {
        let mut tools = vec![];
        for tool in items(p, "hostedTools")? {
            if tool.as_str().map(str::trim) != Some("web_search") {
                return Err(Error::Input);
            }
            if tools.is_empty() {
                tools.push("web_search")
            }
        }
        c["hostedTools"] = json!(tools);
    }
    secret(c, p)?;
    let key = text(c, "apiKey");
    if !model_id(text(c, "model"))
        || key.len() > 16384
        || key.contains(['\r', '\n', '\t', ' '])
        || create && key.is_empty()
    {
        return Err(Error::Input);
    }
    for k in ["maxInputTokens", "maxOutputTokens"] {
        if !c[k].is_null() && !c[k].as_u64().is_some_and(|v| v <= 100_000_000) {
            return Err(Error::Input);
        }
    }
    Ok(())
}

impl Settings {
    fn connections(&mut self, edits: &Value, remote: bool) -> Result<()> {
        if !edits.is_object() {
            return Err(Error::Input);
        }
        let mut rows = items(&self.file, "thirdPartyResponses")?.to_vec();
        let mut seen = HashSet::new();
        for id in items(edits, "remove")? {
            let id = id.as_str().ok_or(Error::Input)?;
            if !valid_id(id) || !seen.insert(id) || self.third(id).is_none() {
                return Err(Error::Input);
            }
            rows.retain(|c| text(c, "id") != id);
            self.choices
                .as_object_mut()
                .ok_or(Error::Storage)?
                .remove(id);
            for role in ROLES {
                if text(&self.roles[role], "provider") == id {
                    self.roles[role] = json!({})
                }
            }
        }
        for p in items(edits, "update")? {
            let id = text(p, "id");
            if !valid_id(id) || !seen.insert(id) {
                return Err(Error::Input);
            }
            let c = rows
                .iter_mut()
                .find(|c| text(c, "id") == id)
                .ok_or(Error::Input)?;
            apply_connection(c, p, false, remote)?;
            override_choice(&mut self.choices, id, p, "model", "thinkingLevel");
        }
        for p in items(edits, "create")? {
            if !text(p, "id").is_empty() {
                return Err(Error::Input);
            }
            let mut c = json!({"id":format!("responses-{}",Uuid::new_v4().simple())});
            apply_connection(&mut c, p, true, remote)?;
            rows.push(c)
        }
        let mut names = HashSet::new();
        for c in &rows {
            let name = text(c, "name").to_lowercase();
            if name.is_empty()
                || name.len() > 128
                || name.chars().any(char::is_control)
                || !names.insert(name)
            {
                return Err(Error::Input);
            }
        }
        self.file["thirdPartyResponses"] = json!(rows);
        Ok(())
    }
}
impl Settings {
    fn builtin(&mut self, id: &str, p: &Value, remote: bool) -> Result<()> {
        let v = &mut self.file[id];
        if !v.is_null() && !v.is_object() {
            return Err(Error::Config);
        }
        if remote
            && !p["baseUrl"].is_null()
            && text(p, "baseUrl").trim_end_matches('/') != text(v, "baseUrl").trim_end_matches('/')
            && (!text(v, "apiKey").is_empty()
                && p["clearApiKey"] != true
                && (text(p, "apiKey").is_empty() || text(p, "apiKey") == text(v, "apiKey"))
                || !text(v, "credentialsFile").is_empty()
                    && (p["credentialsFile"].is_null()
                        || text(p, "credentialsFile") == text(v, "credentialsFile"))
                || !self.env[id]["apiKey"].is_null()
                || !self.env[id]["credentialsFile"].is_null())
        {
            return Err(Error::Denied);
        }
        if id == "openai" {
            let split = !p["oauthModel"].is_null()
                || !p["oauthThinkingLevel"].is_null()
                || !text(p, "apiKey").is_empty()
                || !text(p, "baseUrl").is_empty()
                || (!p["authMode"].is_null() && text(p, "authMode") != "chatgpt_oauth");
            if split
                && text(v, "authMode") == "chatgpt_oauth"
                && text(v, "oauthModel").is_empty()
                && text(v, "apiKey").is_empty()
                && text(v, "baseUrl").is_empty()
            {
                v["oauthModel"] = json!(text(v, "model"));
                v["oauthThinkingLevel"] =
                    json!(setting(v, "oauthThinkingLevel", text(v, "thinkingLevel")));
                v["model"] = json!("");
                v["thinkingLevel"] = json!("");
            }
            reset_model(v, p, "oauthModel", "oauthThinkingLevel", "");
            patch(
                v,
                p,
                &["authMode", "oauthModel", "oauthThinkingLevel"],
                &[],
                &[],
            )?;
            if !p["authMode"].is_null() && text(v, "authMode") != "chatgpt_oauth" {
                v["authMode"] = json!("api_key")
            }
            override_choice(
                &mut self.choices,
                "openaiOAuth",
                p,
                "oauthModel",
                "oauthThinkingLevel",
            );
        }
        if id != "deepseek" {
            reset_model(v, p, "model", "thinkingLevel", "");
            patch(v, p, &["model"], &[], &[])?
        }
        if id != "opencode-go" {
            patch(v, p, &["baseUrl"], &[], &[])?
        }
        patch(
            v,
            p,
            &[
                "apiKey",
                "thinkingLevel",
                "project",
                "location",
                "credentialsFile",
                "webSearchMode",
            ],
            &[],
            &["maxInputTokens", "maxOutputTokens"],
        )?;
        secret(v, p)?;
        if !p["webSearchMode"].is_null() {
            if !matches!(
                text(p, "webSearchMode").to_ascii_lowercase().as_str(),
                "" | "deepseek_native" | "hosted_model"
            ) {
                return Err(Error::Input);
            }
            v["webSearchMode"] = json!(search::mode(p));
        }
        if !p["webSearchPriority"].is_null() {
            let list = items(p, "webSearchPriority")?;
            if list
                .iter()
                .any(|v| !matches!(v.as_str(), Some("grok" | "openai" | "gemini")))
            {
                return Err(Error::Input);
            }
            v["webSearchPriority"] = json!(search::priority(p));
        }
        if id == "deepseek"
            && !text(v, "thinkingLevel").is_empty()
            && !catalog::inferred("deepseek").contains(&text(v, "thinkingLevel").to_string())
        {
            return Err(Error::Input);
        }
        override_choice(&mut self.choices, id, p, "model", "thinkingLevel");
        Ok(())
    }
    fn roles(&mut self, specs: &Value) -> Result<()> {
        if !specs.is_object() {
            return Err(Error::Input);
        }
        for role in ROLES {
            let p = &specs[role];
            if p.is_null() {
                continue;
            }
            let item = &mut self.roles[role];
            if !p["provider"].is_null() && text(p, "provider") != text(item, "provider") {
                *item = json!({})
            }
            reset_model(item, p, "model", "thinkingLevel", "");
            patch(item, p, &["provider", "model", "thinkingLevel"], &[], &[])?;
            let provider = text(item, "provider").to_ascii_lowercase();
            if provider.is_empty() {
                *item = json!({});
                continue;
            }
            if !matches!(
                provider.as_str(),
                "openai" | "deepseek" | "grok" | "opencode-go" | "gemini"
            ) && !valid_id(&provider)
            {
                return Err(Error::Input);
            }
            if provider == "deepseek" {
                item["model"] = json!("")
            }
            item["provider"] = json!(provider);
        }
        self.file["subagentModels"] = self.roles.clone();
        Ok(())
    }
    fn update(&mut self, input: &Value, remote: bool) -> Result<()> {
        let map = input.as_object().ok_or(Error::Input)?;
        for key in map.keys() {
            if !matches!(
                key.as_str(),
                "workspaceDir"
                    | "defaultModel"
                    | "thirdPartyResponses"
                    | "useGoogleAiStudio"
                    | "context"
                    | "memory"
                    | "remoteAccess"
                    | "feishu"
                    | "subagentModels"
                    | "webSearch"
            ) && !BUILTIN.iter().any(|(name, ..)| name == key)
            {
                return Err(Error::Unsupported);
            }
        }
        if !input["workspaceDir"].is_null() {
            let val = input["workspaceDir"].as_str().ok_or(Error::Input)?.trim();
            let path = if val.is_empty() {
                self.home.join("tuka-workspace")
            } else {
                PathBuf::from(val)
            };
            if !path.is_absolute() {
                return Err(Error::Input);
            }
            let path = path.canonicalize().map_err(|_| Error::Input)?;
            if !path.is_dir() || path.starts_with(&self.dir) {
                return Err(Error::Denied);
            }
            self.file["workspaceDir"] = json!(val);
            self.workspace = path;
        }
        if !input["webSearch"].is_null() {
            let mut set = HashSet::new();
            let mut sources = vec![];
            for item in items(&input["webSearch"], "sources")? {
                let id = text(item, "id");
                if !matches!(id, "openai" | "deepseek_native" | "gemini" | "grok")
                    || !set.insert(id)
                {
                    return Err(Error::Input);
                }
                sources.push(
                    json!({"id":id,"enabled":item["enabled"].as_bool().ok_or(Error::Input)?}),
                );
            }
            if set.len() != 4 {
                return Err(Error::Input);
            }
            self.file["webSearch"] = json!({"sources":sources});
        }
        for (id, ..) in BUILTIN {
            if !input[id].is_null() {
                if matches!(id, "deepseek" | "opencode-go")
                    && !self.file["webSearch"].is_null()
                    && (!input[id]["webSearchPriority"].is_null()
                        || !input[id]["webSearchMode"].is_null())
                {
                    return Err(Error::Conflict);
                }
                self.builtin(id, &input[id], remote)?;
            }
        }
        patch(&mut self.file, input, &[], &["useGoogleAiStudio"], &[])?;
        if !input["feishu"].is_null() {
            let p = &input["feishu"];
            let cfg = &mut self.file["feishu"];
            let old = text(cfg, "appSecret").to_owned();
            if remote
                && p["appId"]
                    .as_str()
                    .is_some_and(|id| id != text(cfg, "appId"))
                && (!text(&self.env["feishu"], "appSecret").is_empty()
                    || !old.is_empty()
                        && p["clearAppSecret"] != true
                        && (text(p, "appSecret").is_empty() || text(p, "appSecret") == old))
            {
                return Err(Error::Denied);
            }
            patch(cfg, p, &["appId"], &["allowUnboundDm"], &[])?;
            for key in ["clearAppSecret", "hasAllowedGroups"] {
                if !p[key].is_null() && !p[key].is_boolean() {
                    return Err(Error::Input);
                }
            }
            if p["clearAppSecret"] == true && !old.is_empty() {
                cfg["appSecret"] = json!("")
            } else if !p["appSecret"].is_null() {
                let secret = p["appSecret"].as_str().ok_or(Error::Input)?.trim();
                if !secret.is_empty() {
                    cfg["appSecret"] = json!(secret)
                }
            }
            if p["hasAllowedGroups"] == true || !p["allowedGroupChatIds"].is_null() {
                let mut ids = Vec::new();
                if !p["allowedGroupChatIds"].is_null() {
                    for id in p["allowedGroupChatIds"].as_array().ok_or(Error::Input)? {
                        let s = id.as_str().ok_or(Error::Input)?.trim();
                        if !s.is_empty() {
                            ids.push(s)
                        }
                    }
                }
                cfg["allowedGroupChatIds"] = json!(ids);
            }
        }
        if !input["remoteAccess"].is_null() {
            let p = &input["remoteAccess"];
            let mut effective = self.remote_config();
            let c = &mut effective;
            patch(
                c,
                p,
                &["addr", "publicBaseUrl"],
                &["enabled", "allowRemoteTerminal"],
                &[],
            )?;
            c["addr"] = json!(crate::remote::addr(c));
            c["publicBaseUrl"] = json!(text(c, "publicBaseUrl").trim_end_matches('/'));
            if !p["addr"].is_null() && !crate::remote::safe_addr(crate::remote::addr(c))
                || !p["publicBaseUrl"].is_null()
                    && crate::remote::public_base(c) != text(c, "publicBaseUrl")
            {
                return Err(Error::Input);
            }
            if p["hasAllowedOrigins"] == true || !p["allowedOrigins"].is_null() {
                let mut origins = vec![];
                if let Some(list) = p["allowedOrigins"].as_array() {
                    for v in list {
                        let value = v.as_str().ok_or(Error::Input)?.trim().trim_end_matches('/');
                        if !value.is_empty() {
                            origins.push(value)
                        }
                    }
                } else if !p["allowedOrigins"].is_null() {
                    return Err(Error::Input);
                }
                c["allowedOrigins"] = json!(origins)
            }
            if !p["tunnel"].is_null() {
                crate::tunnel::update(&mut c["tunnel"], &p["tunnel"])?;
            }
            if (c["enabled"] == true || c["tunnel"]["enabled"] == true)
                && text(c, "token").len() < 32
            {
                c["token"] = json!(crate::remote::token()?)
            }
            if self.headless {
                let old = &self.file["remoteAccess"];
                // Reverse remote_config's projection. Only an explicit toggle
                // may opt in a headless endpoint; preserve both desktop flags.
                let persist_switch = |entry: &mut Value, prior: &Value, patch: &Value| {
                    if let Some(enabled) = patch["enabled"].as_bool() {
                        entry["headlessEnabled"] = json!(enabled);
                    }
                    if let Some(v) = prior.get("enabled") {
                        entry["enabled"] = v.clone();
                    } else if let Some(obj) = entry.as_object_mut() {
                        obj.remove("enabled");
                    }
                };
                persist_switch(c, old, p);
                persist_switch(&mut c["tunnel"], &old["tunnel"], &p["tunnel"]);
            }
            self.file["remoteAccess"] = effective;
        }
        if !input["memory"].is_null() {
            patch(
                &mut self.file["memory"],
                &input["memory"],
                &[],
                &["enabled"],
                &[],
            )?;
        }
        let context = &input["context"];
        if !context.is_null() {
            let v = &mut self.file["context"];
            patch(
                v,
                context,
                &[],
                &["idleCompactionEnabled"],
                &["idleCompactionMinutes", "idleCompactionMinTokens"],
            )?;
            for (k, min, max, default) in [
                ("idleCompactionMinutes", 1, 1440, 20),
                ("idleCompactionMinTokens", 5000, 500000, 85000),
            ] {
                if let Some(n) = context[k].as_i64() {
                    v[k] = json!(if n > 0 { n.clamp(min, max) } else { default })
                }
            }
            if !context["triggerRatio"].is_null() {
                let n = context["triggerRatio"].as_f64().ok_or(Error::Input)?;
                if !(0.0..=1.0).contains(&n) {
                    return Err(Error::Input);
                }
                v["triggerRatio"] = json!(n);
            }
        }
        if !input["subagentModels"].is_null() {
            self.roles(&input["subagentModels"])?
        }
        if !input["thirdPartyResponses"].is_null() {
            self.connections(&input["thirdPartyResponses"], remote)?;
            let selected = setting(&self.file, "defaultModel", "").to_owned();
            if valid_id(&selected)
                && self
                    .third(&selected)
                    .is_none_or(|v| text(v, "apiKey").is_empty())
            {
                self.file["defaultModel"] = json!("")
            }
            if valid_id(&self.preferred)
                && self
                    .third(&self.preferred)
                    .is_none_or(|v| text(v, "apiKey").is_empty())
            {
                self.preferred.clear()
            }
            if !self.file["subagentModels"].is_null() {
                self.file["subagentModels"] = self.roles.clone()
            }
        }
        if !input["defaultModel"].is_null() {
            self.preferred = input["defaultModel"]
                .as_str()
                .ok_or(Error::Input)?
                .trim()
                .to_ascii_lowercase();
            self.file["defaultModel"] = json!(self.preferred);
        }
        if !input["thirdPartyResponses"].is_null()
            || BUILTIN
                .iter()
                .any(|(provider, ..)| !input[*provider].is_null())
            || !input["useGoogleAiStudio"].is_null()
        {
            self.catalogs = Default::default();
        }
        Ok(())
    }
}
impl Host {
    pub(crate) fn edit_settings(
        &self,
        input: &Value,
        expected: &str,
        remote: bool,
    ) -> Result<Value> {
        let profiles = self.profiles();
        let before = profiles.settings.as_ref().ok_or(Error::Denied)?;
        if (remote || !expected.is_empty()) && expected != before.revision() {
            return Err(Error::Conflict);
        }
        let mut next = before.clone();
        next.update(input, remote)?;
        let wanted = next.preferred.clone();
        let next = next.prepare(&self.local).map_err(|e| {
            if matches!(e, Error::Config) {
                Error::Input
            } else {
                e
            }
        })?;
        if !input["defaultModel"].is_null() && !wanted.is_empty() && next.default != wanted {
            return Err(Error::Input);
        }
        let s = next.settings.as_ref().ok_or(Error::Config)?;
        s.save(before, &self.store)?;
        let result = json!({"settings":s.view(&next.default),"restartRequired":false});
        self.publish_profiles(next);
        self.runs.publish("instance_settings_changed", Value::Null);
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn desktop_preferences_and_public_fields() {
        let root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let mut cfg = Settings::load(root.path(), Some(work.path().into()), None).unwrap();
        cfg.env = json!({"defaultModel":"deepseek","openai":{"model":"gpt-5-pro"},"context":{"idleCompactionMinutes":7}});
        cfg.file = json!({"openai":{"apiKey":"synthetic-preference-key","model":"gpt-5.4"},
            "deepseek":{"apiKey":"synthetic-only"},
            "context":{"idleCompactionEnabled":true,"idleCompactionMinutes":20000},
            "telemetry":{"apiKey":"synthetic-exporter-secret","traceContent":false,"private":"do-not-share"}});
        let profiles = cfg
            .clone()
            .prepare(&Local::new(Sources::default()))
            .unwrap();
        assert_eq!(profiles.default, "deepseek");
        assert_eq!(profiles.all_models().next().unwrap().name, "openai");
        let view = cfg.view(&profiles.default);
        assert_eq!(view["openai"]["apiKeyMasked"], "syn••••-key");
        assert_eq!(view["openai"]["thinkingLevels"], json!(["high"]));
        assert_eq!(view["context"]["idleCompactionMinutes"], 1440);
        assert_eq!(cfg.idle(), Some((7, 85000)));
        assert_eq!(
            view["telemetry"],
            json!({"apiKey":"syn••••cret","traceContent":false})
        );
        assert!(!view.to_string().contains("synthetic-"));
        cfg.file["defaultModel"] = json!("openai");
        assert_eq!(
            cfg.prepare(&Local::new(Sources::default()))
                .unwrap()
                .default,
            "openai"
        );
    }

    #[tokio::test]
    async fn conditional_updates_preserve_secrets_and_children() {
        let root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let store = Arc::new(
            Store::desktop(
                &root.path().canonicalize().unwrap(),
                &tuka_store::desktop::Credentials::new(None, "", "").unwrap(),
            )
            .unwrap(),
        );
        let mut config = Settings::load(root.path(), Some(work.path().into()), None).unwrap();
        config.env = json!({});
        let host = Host::desktop(store.clone(), config, &"t".repeat(40)).unwrap();
        let mut events = host.runs.updates.subscribe();
        let rev = host.profiles().settings.as_ref().unwrap().revision();
        let first=host.edit_settings(&json!({"thirdPartyResponses":{"create":[{"name":"local","baseUrl":"http://localhost:9099/v1","apiKey":"isolated-test-key","model":"alpha"}]}}),&rev,true).unwrap();
        assert!(!first.to_string().contains("isolated-test-key"));
        let id = text(&first["settings"], "defaultModel");
        assert!(valid_id(id));
        let default = events.try_recv().unwrap();
        assert_eq!(default.kind, "default_model_updated");
        assert_eq!(default.value, json!({"defaultModel":id}));
        assert_eq!(events.try_recv().unwrap().kind, "instance_settings_changed");
        let rev2 = text(&first["settings"], "revision");
        assert_eq!(
            host.edit_settings(&json!({"memory":{"enabled":true}}), &rev, true),
            Err(Error::Conflict)
        );
        assert_eq!(host.edit_settings(&json!({"thirdPartyResponses":{"update":[{"id":id,"catalogUrl":"https://other.example/models","catalogSendKey":true}]}}),rev2,true),Err(Error::Denied));
        let second=host.edit_settings(&json!({"thirdPartyResponses":{"update":[{"id":id,"name":"renamed"}]},"subagentModels":{"coding":{"provider":id,"model":"beta"}},"memory":{"enabled":true}}),rev2,true).unwrap();
        let c = host.live_local();
        assert_eq!(events.try_recv().unwrap().kind, "instance_settings_changed");
        assert!(events.try_recv().is_err());
        assert!(c.permissions.memory);
        assert_eq!(c.coding.unwrap().model.route().model, "beta");
        let saved = Settings::read(&root.path().join("config.json")).unwrap();
        assert_eq!(
            saved["thirdPartyResponses"][0]["apiKey"],
            "isolated-test-key"
        );
        let last = host
            .edit_settings(
                &json!({"thirdPartyResponses":{"remove":[id]}}),
                text(&second["settings"], "revision"),
                true,
            )
            .unwrap();
        assert!(host.profiles().entries.is_empty());
        assert_eq!(last["settings"]["subagentModels"]["coding"], json!({}));
        assert!(
            !Settings::read(&root.path().join("config.json"))
                .unwrap()
                .to_string()
                .contains("isolated-test-key")
        );
    }
}
