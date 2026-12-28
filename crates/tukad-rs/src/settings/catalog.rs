use super::*;
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime};
use tuka_provider::Descriptor;
mod disk;
use disk::Identity;

const TTL: Duration = Duration::from_secs(6 * 3600);
struct List {
    updated: SystemTime,
    models: Arc<Vec<Descriptor>>,
}
impl List {
    fn remaining(&self) -> Duration {
        self.updated
            .elapsed()
            .ok()
            .map_or(Duration::ZERO, |age| TTL.saturating_sub(age))
    }
}
#[derive(Default)]
struct State {
    retired: bool,
    lists: HashMap<String, List>,
    failures: HashMap<String, Instant>,
}
#[derive(Default)]
pub(super) struct Cache {
    keys: BTreeMap<String, Identity>,
    generation: AtomicU64,
    dir: PathBuf,
    state: Mutex<State>,
    loading: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}
impl Cache {
    pub(super) fn prepare(s: &Settings, routes: &[Loaded]) -> Arc<Self> {
        let keys: BTreeMap<_, _> = routes
            .iter()
            .map(|r| (r.provider.clone(), s.catalog_identity(&r.provider)))
            .collect();
        if s.catalogs.keys == keys {
            return s.catalogs.clone();
        }
        let dir = s.dir.join("model-catalogs");
        let lists = keys
            .iter()
            .filter_map(|(k, id)| id.read(&dir).map(|entry| (k.clone(), entry)))
            .collect();
        Arc::new(Self {
            keys,
            generation: AtomicU64::new(0),
            dir,
            state: Mutex::new(State {
                lists,
                ..Default::default()
            }),
            loading: Default::default(),
        })
    }
    pub(super) fn retire(&self, next: &Self) {
        if std::ptr::eq(self, next) {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.retired = true;
        for (name, key) in &self.keys {
            if name.starts_with("responses-")
                && next.keys.get(name) != Some(key)
                && key.read(&self.dir).is_some()
            {
                let _ = fs::remove_file(self.dir.join(format!("{}.json", key.source)));
            }
        }
    }
    pub(super) fn lookup(&self, name: &str, id: &str) -> Option<Descriptor> {
        let state = self.state.lock().ok()?;
        let model = state
            .lists
            .get(name)?
            .models
            .iter()
            .find(|m| m.id == id || m.aliases.iter().any(|x| x == id))?;
        Some(model.clone())
    }
    fn get(&self, name: &str) -> Result<Option<Arc<Vec<Descriptor>>>> {
        let state = self.state.lock().map_err(|_| Error::Storage)?;
        if state.retired {
            return Err(Error::Conflict);
        }
        let cooling = state
            .failures
            .get(name)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(30));
        let list = state
            .lists
            .get(name)
            .filter(|v| cooling || !v.remaining().is_zero());
        if cooling && list.is_none() {
            return Err(Error::Transport);
        }
        Ok(list.map(|v| v.models.clone()))
    }
    pub(super) fn official(&self, name: &str) -> bool {
        self.keys.get(name).is_some_and(|k| k.official)
    }
}
pub(crate) fn runtime(source: &str) -> &str {
    match source {
        "openaiOAuth" | "openaioauth" => "openai",
        "googleAiStudio" | "googleaistudio" => "gemini",
        _ => source,
    }
}
pub(super) fn inferred(source: &str) -> Vec<String> {
    match source {
        "deepseek" => vec!["off", "low", "high", "max"],
        "googleAiStudio" | "gemini" => vec!["minimal", "low", "medium", "high"],
        "openai" | "openaiOAuth" => vec!["off", "minimal", "low", "medium", "high", "xhigh", "max"],
        "grok" => vec!["low", "medium", "high", "xhigh"],
        _ => vec!["auto"],
    }
    .into_iter()
    .map(String::from)
    .collect()
}
/// The UI and the runtime both use official published limits only when
/// the catalog supplies neither an input cap nor a shared window.
pub(super) fn fallback(source: &str, m: &mut Descriptor) {
    if m.input_token_limit.is_some() || m.context_window.is_some() {
        return;
    }
    let (shared, limit, output) = match (source, m.id.as_str()) {
        ("deepseek", "deepseek-flash") => (true, 1048576, 393216),
        ("openai", "gpt-5.4") => (true, 1050000, 128000),
        ("openai", "gpt-5" | "gpt-5-mini" | "gpt-5-nano" | "gpt-5.1" | "gpt-5.2") => {
            (true, 400000, 128000)
        }
        ("openai", "gpt-4.1" | "gpt-4.1-mini" | "gpt-4.1-nano") => (true, 1047576, 32768),
        ("openai", "gpt-4o" | "gpt-4o-mini") => (true, 128000, 16384),
        (
            "gemini" | "googleAiStudio",
            "gemini-4-hydrogen"
            | "gemini-4-neon"
            | "gemini-4-neon-cyber-permissive"
            | "gemini-4-carbon"
            | "gemini-4-argon",
        ) => (true, 1048576, 0),
        (
            "gemini" | "googleAiStudio",
            "gemini-3.1-pro-preview"
            | "gemini-3-flash-preview"
            | "gemini-3.1-flash-lite"
            | "gemini-3.5-flash-lite"
            | "gemini-3.5-flash"
            | "gemini-3.6-flash"
            | "gemini-3.7-flash"
            | "gemini-3.8-flash",
        ) => (false, 1048576, 65536),
        (
            "gemini" | "googleAiStudio",
            "gemini-2.5-pro" | "gemini-2.5-flash" | "gemini-2.5-flash-lite",
        ) => (false, 1048576, 65535),
        _ => return,
    };
    if shared {
        m.context_window = Some(limit)
    } else {
        m.input_token_limit = Some(limit)
    }
    if output > 0 {
        m.output_token_limit.get_or_insert(output);
    }
}

fn option(m: &Descriptor, private: bool) -> Value {
    let mut v = json!({"id":m.id,"defaultThinking":m.default_thinking.as_deref().unwrap_or("high"),"inferred":m.inferred});
    if !m.display_name.is_empty() {
        v["name"] = json!(m.display_name)
    }
    if !m.aliases.is_empty() {
        v["aliases"] = json!(m.aliases)
    }
    if !m.thinking_levels.is_empty() {
        v["thinkingLevels"] = json!(m.thinking_levels)
    }
    if let Some(level) = &m.advertised_default_thinking {
        v["advertisedDefaultThinking"] = json!(level)
    }
    if let Some(images) = m.supports_images {
        v["supportsImages"] = json!(images)
    }
    if private && !m.hosted_tools.is_empty() {
        v["hostedTools"] = json!(m.hosted_tools)
    }
    for (k, n) in [
        ("inputTokenLimit", m.input_token_limit),
        ("outputTokenLimit", m.output_token_limit),
        ("contextWindow", m.context_window),
    ] {
        if let Some(n) = n.filter(|n| *n > 0) {
            v["tokenLimits"][k] = json!(n)
        }
    }
    v
}
fn rank(id: &str) -> (i32, i32, i32, bool) {
    static FAMILY: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(gpt-|gemini-|grok-|o)([0-9]+)(?:\.([0-9]+))?").unwrap()
    });
    static SNAPSHOT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"-(?:202[0-9]|001(?:-|$)|exp(?:-|$)|preview(?:-|$))").unwrap()
    });
    let id = id.to_ascii_lowercase();
    let live = !SNAPSHOT.is_match(&id);
    if ["ft:", "babbage", "davinci"]
        .iter()
        .any(|p| id.starts_with(p))
    {
        return (-1, 0, 0, live);
    }
    let Some(c) = FAMILY.captures(&id) else {
        return (0, 0, 0, live);
    };
    let n = |i| c.get(i).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    let major = n(2);
    let family = match (&c[1], major) {
        ("gpt-", 5..) => 4,
        ("gpt-", 4) => 2,
        ("gpt-", _) => -1,
        ("o", _) => 3,
        _ => 4,
    };
    (family, major, n(3), live)
}
fn picker(source: &str, default: &str, models: &[Descriptor], official: bool, ttl: u64) -> Value {
    let mut sorted = models.iter().collect::<Vec<_>>();
    sorted.sort_by_cached_key(|m| {
        std::cmp::Reverse((
            !default.is_empty() && (m.id == default || m.aliases.iter().any(|a| a == default)),
            rank(&m.id),
        ))
    });
    let models = sorted
        .into_iter()
        .map(|m| {
            if official {
                let mut entry = m.clone();
                fallback(source, &mut entry);
                option(&entry, false)
            } else {
                option(m, false)
            }
        })
        .collect::<Vec<_>>();
    json!({"models":models,"defaultModel":default,"source":source,"refreshAfterSeconds":ttl})
}
fn view(source: &str, default: &str, models: &[Descriptor]) -> Value {
    picker(source, default, models, false, TTL.as_secs())
}
impl Settings {
    /// A validated custom directory can specify provider-hosted parameters.
    /// Freeze the resolved order with the first request, including the empty
    /// list. Later directory edits cannot rewrite a previously sent prefix.
    pub(crate) fn hosted_prefix(
        &self,
        session: &Session,
        selected: &mut Selection,
        store: &Store,
        active: bool,
    ) -> Result<()> {
        if !selected.name.starts_with("responses-") {
            return Ok(());
        }
        const KEY: &str = "hosted.v1";
        let local = &mut selected.local;
        if let Some(doc) = store.get(session.scope(), KEY)? {
            local.hosted = serde_json::from_slice(&doc.body).map_err(|_| Error::Storage)?;
            tuka_provider::validate_hosted(&local.hosted)?;
        } else if session.prefix().is_none() {
            let mut tools = self
                .catalogs
                .lookup(&selected.name, &selected.model.route().model)
                .map(|m| m.hosted_tools)
                .unwrap_or_default();
            for t in &local.hosted {
                if !tools.iter().any(|v| v["type"] == t["type"]) {
                    tools.push(t.clone())
                }
            }
            tuka_provider::validate_hosted(&tools)?;
            if active {
                store.put(
                    session.scope(),
                    KEY,
                    0,
                    &serde_json::to_vec(&tools).map_err(|_| Error::Storage)?,
                )?;
            }
            local.hosted = tools;
        }
        // A hosted search replaces only its locally routed counterpart, as
        // in the original Responses assembly. All other tools retain order.
        if local.hosted.iter().any(|t| t["type"] == "web_search") {
            local.search = None
        }
        Ok(())
    }
    pub(crate) fn catalog_generation(&self) -> u64 {
        self.catalogs.generation.load(Ordering::Acquire)
    }
    pub(crate) fn picker(&self, name: &str, default: &str, models: &[Descriptor]) -> Value {
        let ttl = self
            .catalogs
            .state
            .lock()
            .ok()
            .and_then(|s| s.lists.get(name).map(|v| v.remaining().as_secs()))
            .unwrap_or(TTL.as_secs());
        picker(
            self.source(name),
            default,
            models,
            self.catalogs.official(name),
            ttl,
        )
    }
    pub(crate) fn levels(&self, name: &str, id: &str) -> Vec<String> {
        if let Some(d) = self.catalogs.lookup(name, id) {
            return d.thinking_levels;
        }
        if name.starts_with("responses-") {
            return vec![];
        }
        let source = self.source(name);
        let profile = if source == "openaiOAuth" {
            Profile::Oauth
        } else if let Some((_, p, ..)) = BUILTIN.iter().find(|b| b.0 == source) {
            *p
        } else {
            return inferred(source);
        };
        tuka_provider::inferred_levels(profile, id)
    }
    pub(crate) async fn listed(&self, name: &str, cached: bool) -> Result<Arc<Vec<Descriptor>>> {
        let provider = self.transports.get(name).ok_or(Error::Input)?;
        let key = self.catalogs.keys.get(name).ok_or(Error::Input)?;
        if cached && let Some(list) = self.catalogs.get(name)? {
            return Ok(list);
        }
        let gate = self
            .catalogs
            .loading
            .lock()
            .map_err(|_| Error::Storage)?
            .entry(name.into())
            .or_default()
            .clone();
        let _guard = gate.lock().await;
        if cached && let Some(list) = self.catalogs.get(name)? {
            return Ok(list);
        }
        let item = self.third(name).unwrap_or(&Value::Null);
        let probe = provider.catalog_at(text(item, "catalogUrl"), item["catalogSendKey"] == true);
        let result = if cached {
            tokio::time::timeout(Duration::from_secs(5), probe)
                .await
                .unwrap_or(Err(Error::Timeout))
        } else {
            probe.await
        };
        if key.source == "openaiOAuth" && self.catalog_identity(name) != *key {
            return Err(Error::Conflict);
        }
        let mut state = self.catalogs.state.lock().map_err(|_| Error::Storage)?;
        if state.retired {
            return Err(Error::Conflict);
        }
        match result {
            Ok(models) => {
                state.failures.remove(name);
                let models = Arc::new(models);
                let entry = List {
                    updated: SystemTime::now(),
                    models: models.clone(),
                };
                let _ = key.write(&self.catalogs.dir, &provider.route().model, &entry);
                let changed = state
                    .lists
                    .get(name)
                    .is_none_or(|old| *old.models != *entry.models);
                state.lists.insert(name.to_owned(), entry);
                if changed {
                    self.catalogs.generation.fetch_add(1, Ordering::Release);
                }
                Ok(models)
            }
            Err(e) => {
                state.failures.insert(name.to_owned(), Instant::now());
                if cached && let Some(stale) = state.lists.get(name) {
                    return Ok(stale.models.clone());
                }
                Err(e)
            }
        }
    }
    pub(crate) async fn discover(&self, request: &Value) -> Result<Value> {
        let source = text(request, "provider");
        let draft = source == "third-party-responses";
        let base = text(request, "baseUrl");
        let key = text(request, "apiKey");
        let catalog = text(request, "catalogUrl");
        let send = request["catalogSendKey"] == true;
        if !draft && (!catalog.is_empty() || send) {
            return Err(Error::Input);
        }
        if draft {
            if base.is_empty() || (key.is_empty() && (catalog.is_empty() || send)) {
                return Err(Error::Input);
            }
            let model = Provider::new(
                Config::new(Profile::Compatible, base, "draft", "discovery"),
                Arc::new(Token(key.to_owned())),
            )?;
            return Ok(view(source, "", &model.catalog_at(catalog, send).await?));
        }
        let name = runtime(source);
        if base.is_empty()
            && key.is_empty()
            && self.transports.contains_key(name)
            && self.source(name) == source
        {
            let list = self.listed(name, request["preferCache"] == true).await?;
            return Ok(self.picker(name, &self.transports[name].route().model, &list));
        }
        if name == "openai" && source != "openai" {
            if !key.is_empty() || !base.is_empty() {
                return Err(Error::Input);
            }
            let draft = self.oauth_provider()?;
            return Ok(view(
                "openaiOAuth",
                tuka_provider::oauth::DEFAULT_MODEL,
                &draft.model.catalog().await?,
            ));
        }
        // A draft destination can never receive a saved credential.
        if !base.is_empty() && key.is_empty() {
            return Err(Error::Input);
        }
        let (id, profile, url, default) = BUILTIN
            .iter()
            .find(|(id, ..)| *id == source)
            .ok_or(Error::Input)?;
        let mut provider = self.provider_config(id);
        for k in ["baseUrl", "apiKey"] {
            if !text(request, k).is_empty() {
                provider[k] = request[k].clone();
            }
        }
        if text(&provider, "apiKey").is_empty() && *profile != Profile::Vertex {
            return Err(Error::Auth);
        }
        let draft = self.provider(id, *profile, url, default, &provider)?;
        Ok(view(source, default, &draft.model.catalog().await?))
    }
}
impl Profiles {
    pub(crate) async fn checked(
        &self,
        provider: &str,
        requested: &str,
        level: &str,
        preference: bool,
    ) -> Result<Selection> {
        let base = self.select(provider)?;
        let Some(s) = &self.settings else {
            return self.choose(provider, requested, level);
        };
        let name = &base.name;
        if !preference && requested.is_empty() {
            if !level.is_empty() {
                return Err(Error::Input);
            }
            return self.choose(name, "", "");
        }
        let default = &base.model.route().model;
        let id = if requested.is_empty() {
            default
        } else {
            requested
        };
        if id.is_empty()
            || id.len() > 256
            || id.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(Error::Input);
        }
        let changed = id != default;
        let dynamic = name.starts_with("responses-") || name == "opencode-go";
        let explicit = !level.is_empty();
        let mut level = if explicit {
            level
        } else if dynamic && (!preference || changed) {
            "auto"
        } else if preference {
            &base.local.thinking
        } else {
            return Err(Error::Input);
        };
        match name.as_str() {
            "gemini"
                if changed
                    && id.strip_prefix("gemini-").is_none_or(|suffix| {
                        suffix.is_empty()
                            || !suffix.bytes().all(|c| {
                                c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_')
                            })
                    }) =>
            {
                return Err(Error::Input);
            }
            "grok"
                if changed && id != "latest" && !id.to_ascii_lowercase().starts_with("grok-") =>
            {
                return Err(Error::Input);
            }
            "grok" if matches!(level, "minimal" | "max") => return Err(Error::Input),
            "deepseek" if changed || !inferred("deepseek").iter().any(|l| l == level) => {
                return Err(Error::Input);
            }
            "gemini" if level != "auto" && !s.levels(name, id).iter().any(|l| l == level) => {
                return Err(Error::Input);
            }
            _ => (),
        }
        if dynamic || preference && changed {
            let models = s.listed(name, true).await;
            if matches!(&models, Err(Error::Conflict)) {
                return Err(Error::Conflict);
            }
            let matched = s.catalogs.lookup(name, id);
            if changed && (preference || name.starts_with("responses-")) && matched.is_none() {
                return Err(Error::Input);
            }
            if level != "auto"
                && (dynamic
                    || matched
                        .as_ref()
                        .is_some_and(|m| !m.thinking_levels.is_empty()))
                && !s.levels(name, id).iter().any(|l| l == level)
            {
                if dynamic && preference && !explicit {
                    level = "auto"
                } else {
                    return Err(Error::Input);
                }
            }
        }
        self.choose(name, id, level)
    }
}
