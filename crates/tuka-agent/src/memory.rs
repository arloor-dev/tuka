//! User memory is independent of per-session history. Changes update the
//! current user catalog by CAS, never an earlier model-visible snapshot.
mod catalog;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};
use tuka_runtime::{
    Access, Documents, Error, Hook, Outcome, Registry, Result, RunContext, Scope, Tail, Tool,
    ToolContext, ToolResult, async_trait,
};
use tuka_tools::{
    declaration,
    notebook::{Directory, Notebook, valid_path},
};
use uuid::Uuid;

const KEY: &str = "notes.v1";
const MAX_BYTES: usize = 32 << 10;
const MAX_NOTES: usize = 200;

fn clip(text: &str, n: usize) -> &str {
    &text[..text.floor_char_boundary(n.min(text.len()))]
}
fn compact(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

#[derive(Serialize, Deserialize)]
struct Header {
    name: String,
    summary: String,
    category: String,
    scope: String,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    #[serde(alias = "session_id")]
    session_id: String,
    #[serde(alias = "event_id")]
    event_id: String,
}
#[derive(Serialize, Deserialize)]
struct Note {
    #[serde(flatten)]
    meta: Header,
    revision: String,
    updated_at: DateTime<Utc>,
    sources: Vec<Source>,
    body: String,
    #[serde(skip)]
    original: Option<String>,
}
impl Note {
    fn parse(text: &str, source: Option<Source>) -> Result<Self> {
        if text.len() > MAX_BYTES {
            return Err(Error::OutputLimit);
        }
        if text.contains('\0') {
            return Err(Error::Input);
        }
        let content = text.replace("\r\n", "\n");
        let (front, body) = content
            .strip_prefix("---\n")
            .and_then(|s| s.split_once("\n---\n"))
            .ok_or(Error::Input)?;
        let meta: Header = serde_saphyr::from_str(front).map_err(|_| Error::Input)?;
        if meta.name.trim().is_empty()
            || meta.name.len() > 200
            || meta.summary.trim().is_empty()
            || meta.summary.len() > 1024
            || meta.scope.trim().is_empty()
            || meta.scope.len() > 256
            || body.trim().is_empty()
            || !matches!(
                meta.category.as_str(),
                "preference" | "feedback" | "fact" | "project"
            )
            || meta.category == "project" && meta.scope == "global"
        {
            return Err(Error::Input);
        }
        let note = Self {
            meta,
            revision: Uuid::new_v4().to_string(),
            updated_at: Utc::now(),
            sources: source.into_iter().collect(),
            body: body.trim().to_owned(),
            original: None,
        };
        if note.markdown()?.len() > MAX_BYTES {
            return Err(Error::OutputLimit);
        }
        Ok(note)
    }
    fn saved(text: String) -> Result<Self> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Metadata {
            revision: String,
            updated_at: Option<DateTime<Utc>>,
            sources: Option<Vec<Source>>,
        }
        let mut n = Self::parse(&text, None)?;
        let normalized = text.replace("\r\n", "\n");
        let (front, _) = normalized[4..].split_once("\n---\n").ok_or(Error::Input)?;
        let meta: Metadata = serde_saphyr::from_str(front).map_err(|_| Error::Input)?;
        n.revision = meta.revision;
        n.updated_at = meta.updated_at.unwrap_or(DateTime::UNIX_EPOCH);
        n.sources = meta.sources.unwrap_or_default();
        n.original = Some(text);
        Ok(n)
    }
    fn public(&self, path: &str) -> Value {
        json!({"path":path,"name":self.meta.name,"summary":self.meta.summary,"scope":self.meta.scope,
            "category":self.meta.category,"revision":self.revision,"updatedAt":self.updated_at,"sources":self.sources})
    }
    fn markdown(&self) -> Result<String> {
        if let Some(raw) = &self.original {
            return Ok(raw.clone());
        }
        let header = json!({"name":self.meta.name,"summary":self.meta.summary,"category":self.meta.category,
            "scope":self.meta.scope,"revision":self.revision,"updated_at":self.updated_at,
            "sources":self.sources.iter().map(|s|json!({"session_id":s.session_id,"event_id":s.event_id})).collect::<Vec<_>>()});
        let raw = serde_saphyr::to_string(&header).map_err(|_| Error::Storage)?;
        Ok(format!("---\n{}\n---\n\n{}\n", raw.trim_end(), self.body))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Notes(BTreeMap<String, Note>);
impl Notes {
    fn load_files(book: &Notebook<'_>) -> Result<Self> {
        let mut notes = Notes::default();
        for (path, body) in book.files()? {
            notes.0.insert(path, Note::saved(body)?);
        }
        book.index(&notes.index())?;
        Ok(notes)
    }
    fn index(&self) -> String {
        let mut out = String::from(
            "# Memory index (generated; edit notes/*.md)\n\n## Core preferences (global)\n\n",
        );
        for (path, n) in &self.0 {
            if n.meta.category == "preference" && n.meta.scope == "global" {
                out += &format!("- {}: {} ({path})\n", n.meta.name, n.meta.summary);
            }
        }
        out += "\n## Topics\n\n";
        for (path, n) in &self.0 {
            out += &format!(
                "- {path} — {} | {} | scope={} | revision={}\n",
                n.meta.name, n.meta.summary, n.meta.scope, n.revision
            );
        }
        out
    }
    fn read(&self, path: &str, offset: usize, limit: usize) -> Result<Value> {
        if limit > MAX_BYTES {
            return Err(Error::Input);
        }
        let limit = if limit == 0 { MAX_BYTES } else { limit };
        let (text, rev) = if path == "MEMORY.md" {
            let index = self.index();
            let rev = hash(&index);
            (index, rev)
        } else {
            if !valid_path(path) {
                return Err(Error::Denied);
            }
            let note = self.0.get(path).ok_or(Error::Denied)?;
            (note.markdown()?, note.revision.clone())
        };
        let part = clip(text.get(offset..).ok_or(Error::Input)?, limit);
        if part.is_empty() && offset < text.len() {
            return Err(Error::Input);
        }
        Ok(
            json!({"path":path,"content":part,"revision":rev,"offset":offset,"nextOffset":offset+part.len(),"totalBytes":text.len()}),
        )
    }
}

pub struct Memory {
    scope: Scope,
    store: Arc<dyn Documents>,
    directory: Option<Arc<Directory>>,
    enabled: bool,
}
impl Memory {
    pub fn new(owner: &Scope, store: Arc<dyn Documents>) -> Self {
        Self {
            scope: Scope {
                app: owner.app.clone(),
                user: owner.user.clone(),
                agent: "tuka_memory".into(),
                session: "notes".into(),
            },
            store,
            directory: None,
            enabled: true,
        }
    }
    pub fn with_directory(mut self, directory: Option<Arc<Directory>>, enabled: bool) -> Self {
        self.enabled = directory.is_none() || enabled;
        self.directory = directory;
        self
    }
    fn disk(&self) -> Result<Option<Notebook<'_>>> {
        if !self.enabled {
            return Err(Error::Denied);
        }
        self.directory
            .as_ref()
            .map(|d| d.user(&self.scope.app, &self.scope.user))
            .transpose()
    }
    pub fn register(self: &Arc<Self>, r: &mut Registry) -> Result<()> {
        for name in [
            "load_memory",
            "memory_list",
            "memory_read",
            "memory_write",
            "memory_delete",
        ] {
            let mutable = matches!(name, "memory_write" | "memory_delete");
            r.register(
                declaration(name)?,
                if mutable {
                    Access::Memory
                } else {
                    Access::Read
                },
                !mutable,
                self.clone(),
            )?;
        }
        Ok(())
    }
    fn authorize(&self, owner: &Scope) -> Result<()> {
        if self.scope.user != owner.user
            || self.scope.app != owner.app
            || owner.user.starts_with("feishu:")
        {
            return Err(Error::Denied);
        }
        Ok(())
    }
    fn load(&self) -> Result<(u64, Notes)> {
        if let Some(book) = self.disk()? {
            return Ok((0, Notes::load_files(&book)?));
        }
        if let Some(doc) = self.store.get(&self.scope, KEY)? {
            Ok((
                doc.revision,
                serde_json::from_slice(&doc.body).map_err(|_| Error::Storage)?,
            ))
        } else {
            Ok((0, Notes::default()))
        }
    }
    pub fn list(&self) -> Result<Value> {
        let notes = self.load()?.1;
        let entries = notes.0.iter().map(|(p, n)| n.public(p)).collect::<Vec<_>>();
        Ok(json!({"index":"MEMORY.md","notes":entries}))
    }
    pub fn search(&self, query: &str) -> Result<Value> {
        self.load()?.1.search(query, None)
    }
    /// Edits from a trusted owner never accept a fabricated model source.
    pub fn edit(&self, path: &str, expected: &str, content: Option<&str>) -> Result<Value> {
        self.change(path, expected, content, None)
    }
    fn change(
        &self,
        path: &str,
        expected: &str,
        content: Option<&str>,
        source: Option<Source>,
    ) -> Result<Value> {
        if !valid_path(path) {
            return Err(Error::Denied);
        }
        let disk = self.disk()?;
        let (revision, mut notes) = if let Some(book) = &disk {
            (0, Notes::load_files(book)?)
        } else {
            self.load()?
        };
        if match notes.0.get(path) {
            Some(n) => expected.is_empty() || n.revision != expected,
            None => !expected.is_empty(),
        } {
            return Err(Error::Conflict);
        }
        let output = if let Some(text) = content {
            if expected.is_empty() && notes.0.len() >= MAX_NOTES {
                return Err(Error::OutputLimit);
            }
            let note = Note::parse(text, source)?;
            let public = note.public(path);
            notes.0.insert(path.into(), note);
            public
        } else {
            if notes.0.remove(path).is_none() {
                return Err(Error::Conflict);
            }
            json!({"deleted":true})
        };
        if let Some(book) = disk {
            book.commit(
                path,
                notes.0.get(path).map(Note::markdown).transpose()?,
                &notes.index(),
            )?;
            return Ok(output);
        }
        let data = serde_json::to_vec(&notes).map_err(|_| Error::Storage)?;
        self.store.put(&self.scope, KEY, revision, &data)?;
        Ok(output)
    }
    pub fn page(&self, cursor: &str, limit: usize) -> Result<Value> {
        self.load()?.1.list(cursor, limit)
    }
    pub fn read(&self, path: &str, offset: usize, limit: usize) -> Result<Value> {
        self.load()?.1.read(path, offset, limit)
    }
    fn execute(&self, ctx: &ToolContext<'_>) -> Result<Value> {
        self.authorize(ctx.run.scope)?;
        let args: Value = serde_json::from_str(&ctx.call.arguments).map_err(|_| Error::Input)?;
        let text = |k: &str| args[k].as_str().ok_or(Error::Input);
        let number = |k: &str| {
            args.get(k).map_or(Ok(0), |v| {
                v.as_u64()
                    .and_then(|x| usize::try_from(x).ok())
                    .ok_or(Error::Input)
            })
        };
        match ctx.call.name.as_str() {
            "memory_list" => self.page(args["cursor"].as_str().unwrap_or(""), number("limit")?),
            "memory_read" => self.read(text("path")?, number("offset")?, number("limit")?),
            "load_memory" => self
                .load()?
                .1
                .search(text("query")?, Some(&ctx.run.scope.agent)),
            "memory_write" | "memory_delete" => self.change(
                text("path")?,
                text("expected_revision")?,
                if ctx.call.name == "memory_write" {
                    Some(text("content")?)
                } else {
                    None
                },
                Some(Source {
                    session_id: ctx.run.scope.session.clone(),
                    event_id: ctx.input.0.clone(),
                }),
            ),
            _ => Err(Error::Input),
        }
    }
}
impl Hook for Memory {
    fn snapshot_source(&self) -> tuka_runtime::SnapshotSource {
        tuka_runtime::SnapshotSource::Memory
    }
    fn snapshot(&self, ctx: &RunContext<'_>, tail: &mut Tail) -> Result<()> {
        if self.authorize(ctx.scope).is_ok()
            && let Ok((_, notes)) = self.load()
        {
            tail.text(notes.snapshot())?;
        }
        Ok(())
    }
}
#[async_trait]
impl Tool for Memory {
    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        match self.execute(ctx) {
            Ok(v) => ToolResult::json(v),
            Err(Error::Storage)
                if matches!(ctx.call.name.as_str(), "memory_write" | "memory_delete") =>
            {
                ToolResult {
                    outcome: Outcome::Interrupted,
                    ..ToolResult::error("memory outcome unknown")
                }
            }
            Err(Error::Conflict) => {
                ToolResult::error("memory revision conflict; read the current version and retry")
            }
            Err(e) => ToolResult::error(e.to_string()),
        }
    }
}
