//! Local-admin edits use the installed client's mcp.json schema. A server
//! object is a revision-scoped lease. Replacing that revision cancels its
//! active calls and retires cached connections even in an older agent.
mod cache;
mod records;
use super::{config::Spec, *};
use records::{File, Import, Record, merge, revision, write};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Administration {
    dir: PathBuf,
    state: std::sync::Mutex<State>,
    epoch: AtomicU64,
}
struct State {
    file: File,
    entries: BTreeMap<String, Entry>,
    current: Arc<Manager>,
}
#[derive(Default)]
struct Entry {
    server: Option<Arc<Server>>,
    digest: [u8; 32],
    cached: Option<Arc<Catalog>>,
    error: String,
    busy: bool,
    date: String,
}
impl Entry {
    fn catalog(&self) -> Option<Arc<Catalog>> {
        self.server
            .as_ref()
            .and_then(|s| s.cached())
            .or_else(|| self.cached.clone())
    }
    fn view(&self, id: &str, r: &Record) -> Value {
        let c = &r.config;
        let state = if self.busy {
            "discovering"
        } else if !self.error.is_empty() {
            "failed"
        } else if !r.trust.is_empty() && !r.enabled {
            "disabled"
        } else if !r.enabled {
            "untrusted"
        } else if self.server.as_ref().is_some_and(|s| s.connected()) {
            "connected"
        } else {
            "idle"
        };
        let preview = c
            .args
            .iter()
            .take(12)
            .map(|v| match v.as_str() {
                "-y" | "--yes" | "--stdio" | "stdio" | "--no-install" | "--quiet" | "mcp" => {
                    v.as_str()
                }
                _ => "•••",
            })
            .collect::<Vec<_>>();
        let mut v = json!({"id":id,"title":id,"summary":"","state":state,"revision":r.revision,"trusted":!r.trust.is_empty(),"enabled":r.enabled,
            "argCount":c.args.len(),"argPreview":preview,"keepArgs":!c.args.is_empty(),"keepEnv":c.env.keys().collect::<Vec<_>>(),
            "keepHeaders":c.headers.keys().collect::<Vec<_>>(),"references":c.references(),"toolCount":0,"lastError":self.error,
            "type":c.kind,"command":c.command,"cwd":c.cwd,"url":c.url,"disabledTools":c.disabled_tools,
            "startupTimeoutSeconds":c.startup_timeout_seconds,"timeoutSeconds":c.timeout_seconds});
        if let Some(cat) = self.catalog() {
            let m = cat.metadata();
            for k in ["title", "description", "version", "instructions"] {
                if m[k].is_string() {
                    v[k] = m[k].clone()
                }
            }
            v["summary"] = json!(v["description"].as_str().unwrap_or_default());
            if v["summary"] != "" {
                v["descriptionSource"] = json!("description")
            }
            v["lastDiscoveredAt"] = json!(self.date);
            v["toolCount"] = json!(
                cat.all
                    .iter()
                    .filter(|s| !c.disabled_tools.contains(&s.name))
                    .count()
            );
        }
        v
    }
}
impl State {
    fn apply(&mut self, dir: &Path, next: File, save: bool) -> Result<()> {
        let mut ids = BTreeSet::new();
        if !next
            .servers
            .keys()
            .all(|id| ids.insert(id.to_ascii_lowercase()))
        {
            return Err(Error::Conflict);
        }
        if save {
            write(&dir.join("mcp.json"), &next)?
        }
        let mut entries = BTreeMap::new();
        let mut servers = BTreeMap::new();
        let mut digest = Sha256::new();
        for (id, r) in &next.servers {
            let prev = self.file.servers.get(id);
            let retry = !save
                && r.enabled
                && self
                    .entries
                    .get(id)
                    .is_some_and(|e| e.server.is_none() && !e.busy);
            let mut e = if !retry && prev.is_some_and(|p| p.revision == r.revision) {
                self.entries.remove(id).unwrap_or_default()
            } else {
                let mut e = Entry::default();
                if let Some(old) = self.entries.get(id)
                    && prev.is_some_and(|p| p.config.binding().ok() == r.config.binding().ok())
                {
                    e.cached = old.catalog();
                    e.date = old.date.clone()
                }
                if r.enabled {
                    match r.config.resolve(id, dir) {
                        Ok((server, hash)) => {
                            e.digest = hash;
                            if let Some(c) = &e.cached {
                                let cat = c.filtered(&r.config.disabled_tools);
                                *server.catalog.write().unwrap_or_else(|e| e.into_inner()) =
                                    Some(Arc::new(cat));
                            }
                            e.server = Some(server)
                        }
                        Err(_) => e.error = "无法解析 MCP 配置，请检查启动程序和环境变量".into(),
                    }
                }
                e
            };
            if let Some(server) = &e.server {
                digest.update(id.as_bytes());
                digest.update(r.revision.as_bytes());
                digest.update(e.digest);
                servers.insert(id.clone(), server.clone());
                e.cached = None;
            }
            entries.insert(id.clone(), e);
        }
        for e in self.entries.values() {
            if let Some(s) = &e.server {
                s.retire()
            }
        }
        self.entries = entries;
        self.file = next;
        self.current = Arc::new(Manager {
            authority: (!servers.is_empty()).then(|| digest.finalize().into()),
            servers,
            capacity: self.current.capacity.clone(),
            discovery: self.current.discovery.clone(),
            admin: self.current.admin.clone(),
        });
        Ok(())
    }
    fn entry(&self, id: &str) -> Result<(&Record, &Entry)> {
        Ok((
            self.file.servers.get(id).ok_or(Error::Unsupported)?,
            self.entries.get(id).ok_or(Error::Unsupported)?,
        ))
    }
    fn view(&self, id: &str) -> Result<Value> {
        let (r, e) = self.entry(id)?;
        Ok(e.view(id, r))
    }
    fn list(&self) -> Result<Value> {
        Ok(
            json!({"servers":self.entries.keys().map(|id|self.view(id)).collect::<Result<Vec<_>>>()?}),
        )
    }
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
struct Action {
    confirm: bool,
    disabled_tools: Option<Vec<String>>,
}
fn config_json(bytes: &[u8]) -> Result<Value> {
    // Configuration fields are case-insensitive in the installed format.
    // RPC argument objects use JSON's ordinary case-sensitive key rules.
    fn valid(v: &Value, depth: usize) -> bool {
        if depth > 96 {
            return false;
        }
        match v {
            Value::Null => false,
            Value::Object(m) => {
                let mut keys = BTreeSet::new();
                m.iter()
                    .all(|(k, v)| keys.insert(k.to_lowercase()) && valid(v, depth + 1))
            }
            Value::Array(a) => a.iter().all(|v| valid(v, depth + 1)),
            _ => true,
        }
    }
    if !unique(bytes) {
        return Err(Error::Input);
    }
    let v = serde_json::from_slice(bytes).map_err(|_| Error::Input)?;
    if !valid(&v, 0) {
        return Err(Error::Input);
    }
    Ok(v)
}
fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_value(config_json(bytes)?).map_err(|_| Error::Input)
}
impl Administration {
    pub fn open(dir: &Path) -> Result<Arc<Self>> {
        let mut state = State {
            current: Arc::default(),
            file: File {
                schema_version: 1,
                servers: BTreeMap::new(),
            },
            entries: BTreeMap::new(),
        };
        state.apply(dir, File::read(dir)?, false)?;
        state.warm(dir);
        Ok(Arc::new_cyclic(|weak| {
            Arc::get_mut(&mut state.current)
                .expect("exclusive during construction")
                .admin = weak.clone();
            Self {
                dir: dir.to_path_buf(),
                state: std::sync::Mutex::new(state),
                epoch: AtomicU64::new(1),
            }
        }))
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.state.lock().map_err(|_| Error::Storage)
    }
    /// Resolve only previously missing executables or references once the
    /// login shell is ready. Never retarget a live server or rewrite trust.
    pub fn retry_unresolved(&self) -> Result<()> {
        let mut state = self.lock()?;
        if !state.file.servers.iter().any(|(id, record)| {
            record.enabled
                && state
                    .entries
                    .get(id)
                    .is_some_and(|e| e.server.is_none() && !e.busy)
        }) {
            return Ok(());
        }
        let next = state.file.clone();
        state.apply(&self.dir, next, false)?;
        self.epoch.fetch_add(1, Ordering::Release);
        Ok(())
    }
    pub fn manager(&self) -> Arc<Manager> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current
            .clone()
    }
    pub fn generation(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
    pub fn list(&self) -> Result<Value> {
        self.lock()?.list()
    }
    pub fn view(&self, id: &str) -> Result<Value> {
        self.lock()?.view(id)
    }
    pub fn page(&self, id: &str, offset: usize) -> Result<Value> {
        let s = self.lock()?;
        let (r, e) = s.entry(id)?;
        let cat = e.catalog();
        let all = cat.as_ref().map(|c| c.all.as_slice()).unwrap_or_default();
        if offset > all.len() {
            return Err(Error::Input);
        }
        let tools = all
            .iter()
            .skip(offset)
            .take(25)
            .map(|t| {
                let mut row = json!(t);
                row["disabled"] = json!(r.config.disabled_tools.contains(&t.name));
                row
            })
            .collect::<Vec<_>>();
        Ok(json!({"tools":tools,"total":all.len()}))
    }
    fn save(&self, s: &mut State, file: File) -> Result<()> {
        s.apply(&self.dir, file, true)?;
        s.cache(&self.dir);
        self.epoch.fetch_add(1, Ordering::Release);
        Ok(())
    }
    pub fn import(&self, single: Option<(&str, &str)>, raw: &[u8]) -> Result<Value> {
        let req = if let Some((id, rev)) = single {
            if rev.is_empty() {
                return Err(Error::Conflict);
            }
            Import {
                mcp_servers: BTreeMap::from([(id.to_owned(), decode(raw)?)]),
                revisions: BTreeMap::from([(id.to_owned(), rev.to_string())]),
            }
        } else {
            decode(raw)?
        };
        if req.mcp_servers.is_empty() {
            return Err(Error::Input);
        }
        let mut s = self.lock()?;
        let mut next = s.file.clone();
        for (id, v) in req.mcp_servers {
            let prev = s.file.servers.get(&id);
            if prev.map(|r| r.revision.as_str()).unwrap_or_default()
                != req
                    .revisions
                    .get(&id)
                    .map(String::as_str)
                    .unwrap_or_default()
            {
                return Err(Error::Conflict);
            }
            let record = merge(&id, &self.dir, v, prev)?;
            next.servers.insert(id, record);
        }
        self.save(&mut s, next)?;
        match single {
            Some((id, _)) => s.view(id),
            None => s.list(),
        }
    }
}
struct Probe<'a> {
    admin: &'a Administration,
    id: &'a str,
    revision: String,
}
impl Drop for Probe<'_> {
    fn drop(&mut self) {
        if let Ok(mut s) = self.admin.lock()
            && s.file
                .servers
                .get(self.id)
                .is_some_and(|r| r.revision == self.revision)
            && let Some(e) = s.entries.get_mut(self.id)
        {
            e.busy = false
        }
    }
}
impl Administration {
    pub async fn change(&self, id: &str, rev: &str, op: &str, raw: &[u8]) -> Result<Value> {
        tuka_host::ready().await;
        let action = if raw.is_empty() {
            Action::default()
        } else {
            decode(raw)?
        };
        let (probe, server, manager) = {
            let mut s = self.lock()?;
            let (old, e) = s.entry(id)?;
            if rev != old.revision {
                return Err(Error::Conflict);
            }
            if e.busy && matches!(op, "test" | "refresh" | "enable") {
                return Err(Error::Conflict);
            }
            let mut next = s.file.clone();
            let r = next.servers.get_mut(id).ok_or(Error::Unsupported)?;
            match op {
                "enable" | "test" => {
                    if !action.confirm && r.trust.is_empty() {
                        return Err(Error::Input);
                    }
                    if op == "enable" {
                        r.trust = r.config.binding()?;
                        r.enabled = true
                    }
                }
                "disable" => r.enabled = false,
                "delete" => {
                    next.servers.remove(id);
                    self.save(&mut s, next)?;
                    return Ok(json!({}));
                }
                "refresh" => {
                    if !r.enabled {
                        return Err(Error::Unsupported);
                    }
                }
                "disabled-tools" => {
                    let names = action.disabled_tools.ok_or(Error::Input)?;
                    if names.len() > 1000 {
                        return Err(Error::Input);
                    }
                    r.config.disabled_tools = names.into_iter().collect();
                    r.config.validate(id, &self.dir)?;
                }
                _ => return Err(Error::Input),
            }
            if !matches!(op, "test" | "refresh") {
                r.revision = revision();
                self.save(&mut s, next)?;
            }
            if !matches!(op, "test" | "enable" | "refresh") {
                return s.view(id);
            }
            let (record, e) = s.entry(id)?;
            let server = if let Some(server) = &e.server {
                server.clone()
            } else {
                match record.config.resolve(id, &self.dir) {
                    Ok((server, _)) => server,
                    Err(_) => {
                        s.entries.get_mut(id).unwrap().error =
                            "无法解析 MCP 配置，请检查启动程序和环境变量".into();
                        return s.view(id);
                    }
                }
            };
            let probe = Probe {
                admin: self,
                id,
                revision: record.revision.clone(),
            };
            s.entries.get_mut(id).unwrap().busy = true;
            (probe, server, s.current.clone())
        };
        // A management probe never shares a model session's stdio/HTTP
        // session or sends a tool call. Disabling the revision cancels it.
        let result = tokio::select! {
            biased;
            _=server.retired.cancelled()=>return Err(Error::Conflict),
            r=async{
                let _permit=manager.discovery.acquire().await.map_err(|_|Error::Storage)?;
                let _guard=server.serial.lock().await;
                let _capacity=manager.reserve()?;
                tokio::time::timeout(server.start,async{
                    let mut connection=Connection::open(&server.target).await?;
                    Catalog::load(&server,&mut connection).await
                }).await.map_err(|_|Error::Timeout)?
            }=>r
        };
        let mut s = self.lock()?;
        if !s
            .file
            .servers
            .get(id)
            .is_some_and(|r| r.revision == probe.revision)
        {
            return Err(Error::Conflict);
        }
        let e = s.entries.get_mut(id).ok_or(Error::Conflict)?;
        e.busy = false;
        match result {
            Ok(c) => {
                e.error.clear();
                e.date = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                if e.server.is_some() {
                    *server.catalog.write().map_err(|_| Error::Storage)? = Some(Arc::new(c));
                } else {
                    e.cached = Some(Arc::new(c))
                }
            }
            Err(Error::Timeout) => e.error = "MCP 连接超时，请检查服务状态".into(),
            Err(_) => e.error = "MCP 连接或协议失败，请检查服务状态".into(),
        }
        s.cache(&self.dir);
        s.view(id)
    }
}
