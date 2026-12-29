//! Native client for explicitly trusted MCP servers. Keep the two fixed tool
//! declarations separate from mutable catalogs and the right to execute.
mod administration;
mod catalog;
pub use administration::Administration;
mod config;
mod privacy;
mod wire;
use crate::declaration;
use catalog::Catalog;
use config::Target;
use futures_util::{StreamExt, stream};
pub use privacy::display_args;
use privacy::{Redactor, safe_numbers, unique};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};
use tuka_runtime::{
    Access, Change, Error, Hook, Outcome, Registry, Result, RunContext, Scope, Session, Tail, Tool,
    ToolContext, ToolResult, async_trait, message::Content,
};
use wire::Connection;
const BUDGET: usize = 48 << 10;
const DISCOVERY_PARALLELISM: usize = 6;
const IDLE: Duration = Duration::from_secs(600);
const MARKER: &str = "[MCP server catalog · external data]\n";

fn failure(code: &str, error: &str) -> Value {
    json!({"isError":true,"error_code":code,"error":error,"retryable":false})
}
fn unavailable() -> Value {
    failure("unavailable", "服务不存在或不可用")
}

struct Server {
    id: String,
    target: Target,
    redact: Redactor,
    disabled: BTreeSet<String>,
    start: Duration,
    timeout: Duration,
    catalog: RwLock<Option<Arc<Catalog>>>,
    retired: tuka_runtime::CancellationToken,
    slots: std::sync::Mutex<Vec<std::sync::Weak<Mutex<Option<Connected>>>>>,
}
impl Server {
    fn retire(&self) {
        self.retired.cancel();
        if let Ok(mut slots) = self.slots.lock() {
            for slot in slots.drain(..).filter_map(|s| s.upgrade()) {
                if let Ok(mut guard) = slot.try_lock() {
                    guard.take();
                }
            }
        }
    }
    fn connected(&self) -> bool {
        self.slots.lock().is_ok_and(|v| {
            v.iter()
                .filter_map(|s| s.upgrade())
                .any(|s| s.try_lock().is_ok_and(|g| g.is_some()))
        })
    }
    fn cached(&self) -> Option<Arc<Catalog>> {
        self.catalog.read().ok()?.clone()
    }
    fn metadata(&self) -> Value {
        self.cached().map_or_else(
            || json!({"id":self.id,"title":self.id,"toolCount":0}),
            |cat| cat.metadata(),
        )
    }
}

pub struct Manager {
    authority: Option<[u8; 32]>,
    servers: BTreeMap<String, Arc<Server>>,
    discovery: Arc<Semaphore>,
    capacity: Arc<Semaphore>,
    admin: std::sync::Weak<Administration>,
}
impl Default for Manager {
    fn default() -> Self {
        Self {
            authority: None,
            servers: BTreeMap::new(),
            discovery: Arc::new(Semaphore::new(DISCOVERY_PARALLELISM)),
            capacity: Arc::new(Semaphore::new(32)),
            admin: Default::default(),
        }
    }
}
struct Connected {
    _permit: tokio::sync::OwnedSemaphorePermit,
    wire: Connection,
    cat: Arc<Catalog>,
}
type Slot = Arc<Mutex<Option<Connected>>>;
pub struct Client {
    manager: Arc<Manager>,
    scope: Scope,
    slots: BTreeMap<String, Slot>,
}

impl Manager {
    fn reserve(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        if let Ok(res) = self.capacity.clone().try_acquire_owned() {
            return Ok(res);
        }
        let mut oldest = None;
        for server in self.servers.values() {
            let slots = server.slots.lock().map_err(|_| Error::Storage)?;
            for slot in slots.iter().filter_map(|s| s.upgrade()) {
                if let Ok(guard) = slot.try_lock()
                    && let Some(c) = guard.as_ref()
                    && oldest.as_ref().is_none_or(|(at, _)| c.wire.used < *at)
                {
                    oldest = Some((c.wire.used, slot.clone()))
                }
            }
        }
        if let Some((at, slot)) = oldest
            && let Ok(mut guard) = slot.try_lock()
            && guard.as_ref().is_some_and(|c| c.wire.used == at)
        {
            guard.take();
        }
        self.capacity
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::RateLimit(None))
    }
    pub fn authority(&self) -> Option<[u8; 32]> {
        self.authority
    }
    pub fn session(self: &Arc<Self>, scope: &Scope) -> Arc<Client> {
        let slots = self
            .servers
            .keys()
            .map(|id| (id.clone(), Slot::default()))
            .collect();
        Arc::new(Client {
            manager: self.clone(),
            scope: scope.clone(),
            slots,
        })
    }
    pub fn servers(&self) -> Vec<Value> {
        self.servers.values().map(|s| s.metadata()).collect()
    }
}
impl Hook for Client {
    fn snapshot_source(&self) -> tuka_runtime::SnapshotSource {
        tuka_runtime::SnapshotSource::Mcp
    }
    fn before_input(&self, ctx: &RunContext<'_>, session: &Session, tail: &mut Tail) -> Result<()> {
        if !self.allowed(ctx) {
            return Ok(());
        }
        if session.saved_snapshot(tuka_runtime::SnapshotSource::Mcp) {
            return Ok(());
        }
        for entry in session.entries().iter().rev() {
            match &entry.change {
                Change::Summary { .. } => break,
                Change::User { snapshots, .. }
                    if snapshots.iter().any(|s| s.source==tuka_runtime::SnapshotSource::Mcp) || snapshots.iter().flat_map(|m| &m.message.blocks).any(
                        |b| matches!(&b.content,Content::Text(text) if text.starts_with(MARKER)),
                    ) =>
                {
                    return Ok(());
                }
                _ => (),
            }
        }
        let catalogs: Vec<_> = self
            .manager
            .servers
            .values()
            .map(|s| (&s.id, s.cached()))
            .collect();
        if catalogs.is_empty() {
            return Ok(());
        }
        let rows: Vec<_> = catalogs
            .iter()
            .map(|(id, c)| catalog::Snapshot::from_catalog(id, c.as_deref()))
            .collect();
        let data = serde_json::to_string(&rows)
            .map_err(|_| Error::Protocol)?
            .replace('\u{2028}', r"\u2028")
            .replace('\u{2029}', r"\u2029");
        tail.text(format!("{MARKER}{data}"))
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Search {
    server: String,
    query: String,
    name: String,
    limit: i64,
    cursor: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    server: String,
    name: String,
    arguments_json: String,
}

impl Client {
    fn allowed(&self, ctx: &RunContext<'_>) -> bool {
        ctx.scope == &self.scope
            && ctx.origin.mcp_authority.is_some()
            && ctx.origin.mcp_authority == self.manager.authority
    }
    pub fn register(self: &Arc<Self>, registry: &mut Registry) -> Result<()> {
        for name in ["mcp_search", "mcp_call"] {
            registry.register(declaration(name)?, Access::Mcp, true, self.clone())?
        }
        Ok(())
    }

    /// A dropped request drops its owned connection. An unanswered process
    /// frame, stale session ID or partial response can never feed another call.
    async fn connect(
        &self,
        server: &Server,
        slot: &Slot,
        stored: &mut Option<Connected>,
    ) -> Result<Connected> {
        let mut previous = stored
            .take()
            .filter(|v| !v.wire.dirty && v.wire.used.elapsed() < IDLE);
        if let Some(mut c) = previous.take() {
            if c.cat.expired() {
                c.cat = self.discover(server, &mut c.wire).await?
            }
            return Ok(c);
        }
        let permit = self.manager.reserve()?;
        let mut wire = Connection::open(&server.target).await?;
        let cat = self.discover(server, &mut wire).await?;
        let weak = Arc::downgrade(slot);
        {
            let mut slots = server.slots.lock().map_err(|_| Error::Storage)?;
            slots.retain(|s| s.strong_count() > 0 && !s.ptr_eq(&weak));
            slots.push(weak.clone());
        }
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(IDLE).await;
                let Some(slot) = weak.upgrade() else { break };
                let mut guard = slot.lock().await;
                let Some(c) = guard.as_ref() else { break };
                if c.wire.used.elapsed() >= IDLE {
                    guard.take();
                    break;
                }
            }
        });
        Ok(Connected {
            wire,
            cat,
            _permit: permit,
        })
    }
    async fn discover(&self, server: &Server, wire: &mut Connection) -> Result<Arc<Catalog>> {
        let cat = Arc::new(Catalog::load(server, wire).await?);
        *server.catalog.write().map_err(|_| Error::Storage)? = Some(cat.clone());
        if let Some(admin) = self.manager.admin.upgrade() {
            admin.discovered(server);
        }
        Ok(cat)
    }
    async fn use_server(&self, server: &Server, input: Option<&Input>) -> Result<Value> {
        if server.retired.is_cancelled() {
            return Err(Error::Denied);
        }
        tokio::select! {
            biased;
            _=server.retired.cancelled()=>Err(if input.is_some(){Error::Unresolved}else{Error::Denied}),
            r=self.use_active(server,input)=>r
        }
    }
    async fn use_active(&self, server: &Server, input: Option<&Input>) -> Result<Value> {
        // A wire owns its response stream. Other sessions have independent slots.
        let slot = self.slots.get(&server.id).ok_or(Error::Denied)?;
        let mut stored = slot.lock().await;
        let mut c = {
            let _permit = self
                .manager
                .discovery
                .acquire()
                .await
                .map_err(|_| Error::Storage)?;
            tokio::time::timeout(server.start, self.connect(server, slot, &mut stored))
                .await
                .map_err(|_| Error::Timeout)??
        };
        let out = if let Some(input) = input {
            let Some(spec) = c.cat.tools.get(&input.name) else {
                *stored = Some(c);
                return Ok(failure("unknown_tool", "工具不存在"));
            };
            let args = match arguments(&spec.schema, &input.arguments_json) {
                Ok(v) => v,
                Err(v) => {
                    *stored = Some(c);
                    return Ok(v);
                }
            };
            let params = json!({"name":input.name,"arguments":args});
            let reply = tokio::time::timeout(
                server.timeout,
                c.wire.call(&server.target, params, &spec.schema),
            )
            .await;
            let Ok(Ok(reply)) = reply else {
                return Err(Error::Unresolved);
            };
            if !reply["content"].is_array()
                && reply["structuredContent"].is_null()
                && reply["isError"] != true
            {
                return Err(Error::Unresolved);
            }
            server.redact.result(&reply)
        } else {
            Value::Null
        };
        c.wire.used = Instant::now();
        if c.wire.dirty {
            *server.catalog.write().map_err(|_| Error::Storage)? = None
        } else {
            *stored = Some(c)
        }
        Ok(out)
    }
    async fn search(&self, s: Search) -> Value {
        let list = s.server.is_empty() && s.name.is_empty() && s.query.is_empty();
        let selected: Vec<_> = self
            .manager
            .servers
            .values()
            .filter(|server| s.server.is_empty() || server.id == s.server)
            .collect();
        if selected.is_empty() {
            return unavailable();
        }
        let mut warnings = vec![];
        let mut rows = vec![];
        if list {
            for server in &selected {
                rows.push((0, server.metadata()))
            }
        } else {
            let query = s.query.trim().to_lowercase();
            let mut pending: Vec<_> = selected
                .iter()
                .filter(|server| server.cached().is_none_or(|c| c.expired()))
                .copied()
                .collect();
            pending.sort_by_key(|srv| {
                srv.cached().is_some_and(|cat| {
                    !cat.matches_server(&query) && !cat.all.iter().any(|t| cat.rank(t, &query) > 0)
                })
            });
            let mut fresh = BTreeSet::new();
            for server in pending.iter().skip(DISCOVERY_PARALLELISM).take(10) {
                warnings.push(format!("{} 尚未发现，请指定服务查询", server.id))
            }
            let broad = s.server.is_empty();
            let mut discovery = stream::iter(
                pending
                    .into_iter()
                    .take(DISCOVERY_PARALLELISM)
                    .cloned()
                    .map(|server: Arc<Server>| async move {
                        let timeout = if broad {
                            Duration::from_secs(3)
                        } else {
                            server.start
                        };
                        let ok = matches!(
                            tokio::time::timeout(timeout, self.use_server(&server, None)).await,
                            Ok(Ok(_))
                        );
                        (server.id.clone(), ok)
                    }),
            )
            .buffered(DISCOVERY_PARALLELISM);
            while let Some((id, ok)) = discovery.next().await {
                if ok {
                    fresh.insert(id);
                } else {
                    warnings.push(format!("{id} 服务不可用"))
                }
            }
            for server in selected {
                let Some(cat) = server
                    .cached()
                    .filter(|c| fresh.contains(&server.id) || !c.expired())
                else {
                    continue;
                };
                for t in cat.tools.values() {
                    if t.schema.is_null() || !s.name.is_empty() && t.name != s.name {
                        continue;
                    }
                    let rank = cat.rank(t, &query);
                    if rank > 0 {
                        rows.push((rank, json!(t)))
                    }
                }
            }
            rows.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
        }
        let mut hash = Sha256::new();
        hash.update(json!([s.server, s.query, s.name]).to_string());
        for (_, v) in &rows {
            hash.update(v.to_string())
        }
        let hash = format!("{:x}", hash.finalize());
        let version = &hash[..20];
        let mut start = 0;
        if !s.cursor.is_empty() {
            let Some(n) = s
                .cursor
                .split_once('.')
                .filter(|(id, _)| id == &version)
                .and_then(|(_, s)| s.parse::<usize>().ok())
                .filter(|n| *n < rows.len())
            else {
                return failure("invalid_cursor", "目录或条件已变更，请重新查询");
            };
            start = n
        }
        let limit = if s.limit <= 0 {
            5
        } else {
            s.limit.min(10) as usize
        };
        let mut out = json!({});
        if !warnings.is_empty() {
            warnings.truncate(10);
            out["warnings"] = json!(warnings)
        }
        let mut page = vec![];
        let mut size = out.to_string().len() + 128;
        for (_, v) in rows.iter().skip(start).take(limit) {
            size += v.to_string().len() + 1;
            if size > BUDGET {
                break;
            }
            page.push(v.clone())
        }
        let mut end = start + page.len();
        if end == start && end < rows.len() {
            end += 1;
            out = if list {
                failure("metadata_too_large", "单个服务的描述和指导超过搜索回包限制")
            } else {
                failure("schema_too_large", "单个工具定义超过限制")
            };
        } else {
            out[if list { "servers" } else { "tools" }] = Value::Array(page)
        }
        if end < rows.len() {
            out["nextCursor"] = json!(format!("{version}.{end}"))
        }
        out
    }
}
fn arguments(schema: &Value, raw: &str) -> std::result::Result<Value, Value> {
    let invalid = || {
        failure(
            "invalid_arguments",
            "参数须为符合 inputSchema 的单个 JSON 对象，数字绝对值须小于 2^53",
        )
    };
    if raw.len() > 1 << 20 || !unique(raw.as_bytes()) {
        return Err(invalid());
    }
    let args: Value = serde_json::from_str(raw).map_err(|_| invalid())?;
    if !args.is_object() || !safe_numbers(&args) {
        return Err(invalid());
    }
    if schema["type"] != "object" {
        return Err(failure("unsupported_schema", "不支持该工具的输入定义"));
    }
    // No filesystem or HTTP schema resolvers are enabled.
    let validator = jsonschema::validator_for(schema)
        .map_err(|_| failure("unsupported_schema", "无法解析工具输入定义"))?;
    if !validator.is_valid(&args) {
        return Err(invalid());
    }
    Ok(args)
}
#[async_trait]
impl Tool for Client {
    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        let raw = &ctx.call.arguments;
        if !self.allowed(ctx.run) {
            return ToolResult::json(unavailable());
        }
        if !unique(raw.as_bytes()) {
            return ToolResult::json(failure("invalid_arguments", "参数无效"));
        }
        if ctx.call.name == "mcp_search" {
            let Ok(search) = serde_json::from_str::<Search>(raw) else {
                return ToolResult::json(failure("invalid_arguments", "参数无效"));
            };
            return tokio::select! {biased;_=ctx.run.cancel.cancelled()=>ToolResult::error("cancelled"),v=self.search(search)=>ToolResult::json(v)};
        }
        let Ok(input) = serde_json::from_str::<Input>(raw) else {
            return ToolResult::json(failure("invalid_arguments", "参数无效"));
        };
        let Some(server) = self
            .manager
            .servers
            .get(&input.server)
            .filter(|_| input.name.len() <= 256 && !input.name.is_empty())
        else {
            return ToolResult::json(unavailable());
        };
        if server.disabled.contains(&input.name) {
            return ToolResult::json(unavailable());
        }
        let result = tokio::select! {biased;_=ctx.run.cancel.cancelled()=>Err(Error::Unresolved),v=self.use_server(server,Some(&input))=>v};
        let mut v = match result {
            Ok(v) => v,
            Err(Error::Unresolved) => {
                return ToolResult {
                    outcome: Outcome::Interrupted,
                    ..ToolResult::json(failure(
                        "outcome_unknown",
                        "结果未知，请先核实操作状态，勿直接重试",
                    ))
                };
            }
            Err(_) => unavailable(),
        };
        v["server"] = json!(input.server);
        v["name"] = json!(server.redact.clean(&input.name));
        ToolResult::json(v)
    }
}
