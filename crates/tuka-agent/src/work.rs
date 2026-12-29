//! Interactive artifacts. The durable pair (model call, successful receipt)
//! is the source of truth. A reservation does not publish a plan or todo.
mod saved;
use crate::tasks::Plans;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};
use tuka_runtime::{
    Access, Change, Error, Registry, Result, RunContext, Scope, Session, Tool, ToolContext,
    ToolResult, async_trait,
    message::{CallId, Content, MessageId, Output},
};
use tuka_store::Store;
use tuka_tools::{
    artifacts::{Exports, Version},
    declaration,
};
use uuid::Uuid;

const PLAN: &str = "implementation_plan";
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Todo {
    pub id: String,
    pub content: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    todos: Vec<Todo>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    #[serde(default)]
    id: String,
    #[serde(default)]
    source_path: String,
    #[serde(default, rename = "type")]
    kind: String,
    title: String,
    content: String,
    #[serde(default)]
    summary: String,
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Lookup {
    id: String,
    revision: Option<i64>,
    path: String,
    page: usize,
    #[serde(rename = "type")]
    kind: String,
}
#[derive(Clone, Serialize)]
pub struct Plan {
    pub artifact_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub revision: i64,
    pub title: String,
    pub content: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
    #[serde(skip)]
    pub file: String,
    #[serde(skip)]
    source: String,
    #[serde(skip)]
    version: Option<Version>,
}
impl Plan {
    pub fn markdown(&self) -> String {
        let heading = format!("# {}", self.title);
        if self.content.lines().next().map(str::trim) == Some(&heading) {
            self.content.clone()
        } else {
            format!("{heading}\n\n{}", self.content)
        }
    }
    fn digest(&self) -> String {
        format!("{:x}", Sha256::digest(self.markdown()))
    }
    fn receipt(&self) -> Value {
        let mut receipt = json!({"artifact_id":self.artifact_id,"type":PLAN,"file":self.file,"sha256":self.digest(),"revision":self.revision});
        if !self.source.is_empty() {
            receipt["source"] = json!(self.source);
        }
        receipt
    }
    fn version(&self, file: String, source: String) -> Version {
        Version {
            artifact_id: self.artifact_id.clone(),
            revision: self.revision,
            kind: PLAN.into(),
            title: self.title.clone(),
            summary: self.summary.clone(),
            file,
            sha256: self.digest(),
            header: self.markdown().len() - self.content.len(),
            created: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
            source,
        }
    }
    fn read(&self, files: Option<&Exports>) -> Result<Value> {
        if let Some(v) = self.version.as_ref()
            && let Some(files) = files
        {
            return read_version(files, v);
        }
        serde_json::to_value(self).map_err(|_| Error::Storage)
    }
}
fn read_version(files: &Exports, v: &Version) -> Result<Value> {
    let (body, changed) = files.read(v)?;
    let mut value = json!({"artifact_id":v.artifact_id,"type":v.kind,"revision":v.revision,"title":v.title,"content":body});
    if !v.summary.is_empty() {
        value["summary"] = json!(v.summary)
    }
    if changed {
        value["externally_modified"] = json!(true)
    }
    Ok(value)
}

struct Desktop {
    owner: Scope,
    store: Arc<Store>,
    files: Arc<Exports>,
}

#[derive(Default)]
struct Catalog {
    desktop: Option<Desktop>,
    plans: Vec<Plan>,
    todos: Vec<Todo>,
    pending_plan: Option<(CallId, Plan)>,
    pending_todos: Option<(CallId, Vec<Todo>)>,
    anchor: Option<MessageId>,
    saved: std::collections::HashMap<(String, String), usize>,
}
impl Catalog {
    fn find(&self, id: &str, rev: Option<i64>) -> Result<&Plan> {
        self.plans
            .iter()
            .rev()
            .find(|p| (id.is_empty() || p.artifact_id == id) && rev.is_none_or(|n| p.revision == n))
            .ok_or(Error::Input)
    }
    fn lookup(&self, input: Lookup) -> Result<Value> {
        if !input.path.is_empty() {
            if !input.id.is_empty()
                || input.revision.is_some()
                || input.page != 0
                || !matches!(input.kind.as_str(), "" | PLAN)
            {
                return Err(Error::Input);
            }
            let files = &self.desktop.as_ref().ok_or(Error::Denied)?.files;
            return read_version(files, &files.resolve(&input.path)?);
        }
        if input.page > 0 {
            if !input.id.is_empty()
                || input.revision.is_some()
                || !input.kind.is_empty()
                || input.page > 100000
            {
                return Err(Error::Input);
            }
            let mut seen = HashSet::new();
            let mut lines = vec![];
            for p in self
                .plans
                .iter()
                .rev()
                .filter(|p| seen.insert(&p.artifact_id))
                .skip((input.page - 1) * 8)
                .take(9)
            {
                if lines.len() == 8 {
                    lines.push(format!("更多：read_artifact(page={})", input.page + 1));
                    break;
                }
                let title: String = p.title.chars().take(70).collect();
                lines.push(format!("{} v{} {:?}", p.artifact_id, p.revision, title));
            }
            return Ok(json!({"content":lines.join("\n"),"type":"","revision":0,"title":""}));
        }
        if !matches!(input.kind.as_str(), "" | PLAN)
            || input.revision.is_some_and(|v| v < 0 || input.id.is_empty())
        {
            return Err(Error::Input);
        }
        self.find(&input.id, input.revision)?
            .read(self.desktop.as_ref().map(|d| d.files.as_ref()))
    }
    fn plan(&self, doc: Document, saved: Option<&Value>) -> Result<Plan> {
        let source = if doc.source_path.is_empty() {
            String::new()
        } else if let Some(saved) = saved {
            saved["source"].as_str().ok_or(Error::Conflict)?.to_owned()
        } else {
            let files = &self.desktop.as_ref().ok_or(Error::Denied)?.files;
            let v = files.resolve(&doc.source_path)?;
            files.read(&v)?;
            format!("{}/{}", v.artifact_id, v.file)
        };
        if !matches!(doc.kind.trim(), "" | PLAN)
            || doc.title.trim().is_empty()
            || doc.content.trim().is_empty()
            || doc.title.len() > 512
            || doc.content.len() > 65536
            || doc.summary.len() > 2048
        {
            return Err(Error::Input);
        }
        let (id, revision) = if doc.id.trim().is_empty() {
            (
                if let Some(saved) = saved {
                    saved["artifact_id"]
                        .as_str()
                        .ok_or(Error::Conflict)?
                        .to_owned()
                } else {
                    Uuid::new_v4().to_string()
                },
                0,
            )
        } else {
            let old = self.find(doc.id.trim(), None)?;
            (old.artifact_id.clone(), old.revision + 1)
        };
        let revision = if let Some(saved) = saved {
            saved["revision"]
                .as_i64()
                .filter(|&v| v >= revision && v <= i32::MAX as i64)
                .ok_or(Error::Conflict)?
        } else if let Some(d) = &self.desktop {
            let floor = d.files.floor(&id)?.max(revision - 1);
            d.store.reserve_artifact(&d.owner, &id, floor)?
        } else {
            revision
        };
        if Uuid::parse_str(&id).is_err() || self.find(&id, Some(revision)).is_ok() {
            return Err(Error::Conflict);
        }
        let file = if let Some(receipt) = saved {
            receipt["file"].as_str().ok_or(Error::Conflict)?.to_owned()
        } else {
            format!("{PLAN}-v{revision:04}-{}.md", Uuid::new_v4())
        };
        let mut plan = Plan {
            source,
            version: None,
            artifact_id: id,
            kind: PLAN.into(),
            revision,
            title: doc.title,
            content: doc.content,
            summary: doc.summary,
            file,
        };
        if let Some(d) = &self.desktop {
            if saved.is_none() {
                let v = plan.version(plan.file.clone(), plan.source.clone());
                d.files.stage(&v, &plan.markdown())?;
                let metadata = serde_json::to_string(&v).map_err(|_| Error::Storage)?;
                d.store
                    .store_artifact(&d.owner, &plan.artifact_id, revision, &metadata)?;
                plan.version = Some(v)
            } else if let Some(raw) =
                d.store
                    .artifact_metadata(&d.owner, &plan.artifact_id, revision)?
            {
                let v: Version = serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
                let mut expected = plan.version(plan.file.clone(), plan.source.clone());
                expected.created.clone_from(&v.created);
                if expected != v {
                    return Err(Error::Conflict);
                }
                // Repair the publication window after a committed receipt. The
                // marker is create-only and never replaces an edited document.
                let _ = d.files.commit(&v);
                plan.version = Some(v)
            }
        }
        Ok(plan)
    }
    fn todos(list: &[Todo]) -> Result<Value> {
        if !(1..=24).contains(&list.len()) {
            return Err(Error::Input);
        }
        let mut ids = HashSet::new();
        let mut size = 0;
        let mut active = false;
        let mut completed = 0;
        for todo in list {
            size += todo.content.len() + todo.reason.len();
            if todo.id.trim().is_empty()
                || todo.id.len() > 48
                || !ids.insert(&todo.id)
                || todo.content.trim().is_empty()
                || size > 8192
            {
                return Err(Error::Input);
            }
            match todo.status.as_str() {
                "pending" => (),
                "completed" => completed += 1,
                "in_progress" if !active => active = true,
                "blocked" | "cancelled" if !todo.reason.trim().is_empty() => (),
                _ => return Err(Error::Input),
            }
        }
        Ok(
            json!({"count":list.len(),"completed":completed,"active":list.iter().any(|t|!matches!(t.status.as_str(),"completed"|"cancelled"))}),
        )
    }
    fn reserve(&mut self, ctx: &ToolContext<'_>) -> Result<Value> {
        if self.anchor.as_ref() != Some(ctx.anchor) {
            self.pending_plan = None;
            self.pending_todos = None;
            self.anchor = Some(ctx.anchor.clone());
        }
        let args = &ctx.call.arguments;
        if ctx.run.origin.remote_lease.is_some()
            && matches!(ctx.call.name.as_str(), "write_artifact" | "read_artifact")
        {
            let values: Value = serde_json::from_str(args).map_err(|_| Error::Input)?;
            if ["path", "source_path"]
                .iter()
                .any(|k| values[*k].as_str().is_some_and(|s| !s.is_empty()))
            {
                return Err(Error::Denied);
            }
        }
        match ctx.call.name.as_str() {
            "read_artifact" => self.lookup(serde_json::from_str(args).map_err(|_| Error::Input)?),
            "write_artifact" if self.pending_plan.is_none() => {
                let plan =
                    self.plan(serde_json::from_str(args).map_err(|_| Error::Input)?, None)?;
                let receipt = plan.receipt();
                self.pending_plan = Some((ctx.call.id.clone(), plan));
                Ok(receipt)
            }
            "update_todos" if self.pending_todos.is_none() => {
                let List { todos } = serde_json::from_str(args).map_err(|_| Error::Input)?;
                let receipt = Self::todos(&todos)?;
                self.pending_todos = Some((ctx.call.id.clone(), todos));
                Ok(receipt)
            }
            _ => Err(Error::Conflict),
        }
    }
}
pub struct Work {
    pause_writes: bool,
    exports: Option<Arc<tuka_tools::artifacts::Exports>>,
    owner: Scope,
    book: Mutex<Catalog>,
}
impl Work {
    pub fn open(session: &Session) -> Result<Arc<Self>> {
        Self::with_exports(session, None)
    }
    pub fn with_exports(
        session: &Session,
        exports: Option<Arc<tuka_tools::artifacts::Exports>>,
    ) -> Result<Arc<Self>> {
        Self::with_store(session, exports, None, false)
    }
    pub fn with_store(
        session: &Session,
        exports: Option<Arc<Exports>>,
        index: Option<Arc<Store>>,
        pause_writes: bool,
    ) -> Result<Arc<Self>> {
        let desktop = index.zip(exports.clone()).map(|(store, files)| Desktop {
            owner: session.scope().clone(),
            store,
            files,
        });
        let mut catalog = Catalog {
            desktop,
            ..Default::default()
        };
        catalog.saved_work(session)?;
        for pair in session.entries().windows(2) {
            let Change::Results { message, .. } = &pair[1].change else {
                continue;
            };
            for (call, block) in pair[0].calls().zip(&message.blocks) {
                if !matches!(call.name.as_str(), "write_artifact" | "update_todos") {
                    continue;
                }
                let Content::Result(result) = &block.content else {
                    return Err(Error::Conflict);
                };
                let body: Value = serde_json::from_str(&result.body).map_err(|_| Error::Storage)?;
                if result.aborted || body.get("error").is_some() {
                    continue;
                }
                if call.name == "write_artifact" {
                    let doc = serde_json::from_str(&call.arguments).map_err(|_| Error::Storage)?;
                    let plan = catalog.plan(doc, Some(&body))?;
                    if plan.receipt() != body {
                        return Err(Error::Conflict);
                    }
                    catalog.plans.push(plan);
                } else {
                    let List { todos } =
                        serde_json::from_str(&call.arguments).map_err(|_| Error::Storage)?;
                    if Catalog::todos(&todos)? != body {
                        return Err(Error::Conflict);
                    }
                    catalog.todos = todos;
                }
            }
        }
        Ok(Arc::new(Self {
            pause_writes,
            exports,
            owner: session.scope().clone(),
            book: Mutex::new(catalog),
        }))
    }
    /// The path is a local UI decoration. It must not be added to the
    /// durable receipt or any provider request.
    pub fn project(&self, receipt: &mut Value) {
        let Some(exports) = self.exports.as_ref() else {
            return;
        };
        let Some(id) = receipt["artifact_id"].as_str() else {
            return;
        };
        let Some(revision) = receipt["revision"].as_i64() else {
            return;
        };
        if let Ok(plan) = self.plan(id, Some(revision))
            && *receipt == plan.receipt()
        {
            if let Some(v) = plan.version.as_ref() {
                if let Ok((_, changed)) = exports.read(v)
                    && let Ok(path) = exports.path(v)
                    && path.to_str().and_then(|p| exports.resolve(p).ok()).as_ref() == Some(v)
                {
                    receipt["file_path"] = json!(path);
                    if !changed {
                        return;
                    }
                }
                receipt["file_unavailable"] = json!(true)
            } else if let Some(path) = exports.available(id, &plan.file, revision, &plan.markdown())
            {
                receipt["file_path"] = json!(path);
            } else {
                receipt["file_unavailable"] = json!(true);
            }
        }
    }
    pub fn restore_copy(&self, id: &str, file: &str, content: &str) -> Result<std::path::PathBuf> {
        let files = self.exports.as_ref().ok_or(Error::Denied)?;
        let book = self.book.lock().map_err(|_| Error::Storage)?;
        let plan = book
            .plans
            .iter()
            .find(|p| p.artifact_id == id && p.file == file && p.content == content)
            .ok_or(Error::Conflict)?;
        let markdown = plan.markdown();
        if plan
            .version
            .as_ref()
            .is_some_and(|v| v.sha256 != plan.digest())
        {
            return Err(Error::Conflict);
        }
        if files
            .available(id, file, plan.revision, &markdown)
            .is_some()
        {
            return Err(Error::Conflict);
        }
        let copy = format!("{PLAN}-v{:04}-{}.md", plan.revision, Uuid::new_v4());
        if book.desktop.is_some() {
            let version = plan.version(copy, format!("{id}/{file}"));
            files.stage(&version, &markdown)?;
            files.commit(&version)?;
            return files.path(&version);
        }
        files.publish(id, &copy, plan.revision, &markdown)
    }
    pub fn register(self: &Arc<Self>, registry: &mut Registry) -> Result<()> {
        for name in ["write_artifact", "update_todos", "read_artifact"] {
            registry.register(declaration(name)?, Access::Interactive, false, self.clone())?;
        }
        Ok(())
    }
    pub fn plan(&self, id: &str, revision: Option<i64>) -> Result<Plan> {
        self.book
            .lock()
            .map_err(|_| Error::Storage)?
            .find(id, revision)
            .cloned()
    }
    pub fn plans(&self) -> Result<Vec<Plan>> {
        Ok(self.book.lock().map_err(|_| Error::Storage)?.plans.clone())
    }
    pub fn todos(&self) -> Result<Vec<Todo>> {
        Ok(self.book.lock().map_err(|_| Error::Storage)?.todos.clone())
    }
}
impl Plans for Work {
    fn read_plan(&self, scope: &Scope, id: &str, revision: Option<i64>) -> Result<String> {
        if scope != &self.owner || id.is_empty() {
            return Err(Error::Denied);
        }
        let plan = self.plan(id, revision)?;
        if let (Some(v), Some(files)) = (&plan.version, &self.exports) {
            let (text, changed) = files.read(v)?;
            if changed {
                return Err(Error::Conflict);
            }
            return Ok(text);
        }
        Ok(plan.content)
    }
}
#[async_trait]
impl Tool for Work {
    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        if ctx.run.scope != &self.owner {
            return ToolResult::error(Error::Denied.to_string());
        }
        // This is a maintenance interlock on new revisions only. Keep
        // inspection, reading, Todo and explicit restore-copy available.
        if self.pause_writes && ctx.call.name == "write_artifact" {
            return ToolResult::error("工作产物写入已暂停，仍可读取已保存的方案");
        }
        match self
            .book
            .lock()
            .map_err(|_| Error::Storage)
            .and_then(|mut c| c.reserve(ctx))
        {
            Ok(v) => ToolResult::json(v),
            Err(e) => ToolResult::error(e.to_string()),
        }
    }
    fn committed(&self, run: &RunContext<'_>, anchor: &MessageId, output: &Output) {
        if run.scope != &self.owner {
            return;
        }
        let Ok(mut catalog) = self.book.lock() else {
            return;
        };
        if catalog.anchor.as_ref() != Some(anchor) {
            return;
        }
        if catalog
            .pending_plan
            .as_ref()
            .is_some_and(|(id, _)| id == &output.id)
            && let Some((_, plan)) = catalog.pending_plan.take()
        {
            if let (Some(v), Some(files)) = (&plan.version, &self.exports) {
                let _ = files.commit(v);
            } else if let Some(exports) = &self.exports {
                // The catalog remains readable if an optional export fails.
                // A local client can request a new copy of the committed bytes.
                let _ = exports.publish(
                    &plan.artifact_id,
                    &plan.file,
                    plan.revision,
                    &plan.markdown(),
                );
            }
            catalog.plans.push(plan)
        }
        if catalog
            .pending_todos
            .as_ref()
            .is_some_and(|(id, _)| id == &output.id)
            && let Some((_, list)) = catalog.pending_todos.take()
        {
            catalog.todos = list
        }
    }
}
