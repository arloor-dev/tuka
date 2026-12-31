//! Exclusive, isolated storage for the independent Tuka runtime.
#![deny(unsafe_op_in_unsafe_fn)]

mod artifacts;
mod db;
pub mod desktop;
pub mod legacy;
pub mod queue;
mod readers;
pub mod task_contract;
pub use db::Key;
pub mod media;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::{fs::File, path::Path, sync::Mutex};
use tuka_runtime::{Document, Documents, Entry, Error, Journal, Result, Scope};

/// The connection closes (and checkpoints WAL) before the lock file drops.
pub struct Store {
    readers: Option<readers::Readers>,
    conn: Mutex<Connection>,
    _locks: Vec<File>,
    desktop_projects: bool,
    encrypted: bool,
    files: Option<media::Disk>,
    logs: Option<std::sync::Arc<desktop::logs::TaskLogs>>,
}

fn database(_: rusqlite::Error) -> Error {
    Error::Storage
}

fn scope_id(conn: &Connection, scope: &Scope) -> Result<Option<i64>> {
    scope.validate()?;
    conn.query_row(
        "SELECT id FROM scopes WHERE app=? AND user=? AND session=? AND agent=?",
        params![scope.app, scope.user, scope.session, scope.agent],
        |r| r.get(0),
    )
    .optional()
    .map_err(database)
}
fn ensure(conn: &Connection, scope: &Scope) -> Result<i64> {
    if let Some(id) = scope_id(conn, scope)? {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO scopes(app,user,session,agent) VALUES(?,?,?,?)",
        params![scope.app, scope.user, scope.session, scope.agent],
    )
    .map_err(database)?;
    Ok(conn.last_insert_rowid())
}

impl Store {
    /// Open a closed native directory for offline inspection. Refuse busy
    /// writers and uncheckpointed files. SQLite enforces read-only operation.
    pub fn offline(path: impl AsRef<Path>, key: Option<&Key>) -> Result<Self> {
        let (conn, guard) = db::offline(path.as_ref(), key)?;
        Ok(Self {
            readers: None,
            conn: Mutex::new(conn),
            _locks: vec![guard],
            desktop_projects: false,
            files: None,
            logs: None,
            encrypted: key.is_some(),
        })
    }

    /// Refuse overlap before creating any runtime files in a project.
    pub fn isolated(
        path: impl AsRef<Path>,
        roots: &[std::path::PathBuf],
        key: Option<&Key>,
    ) -> Result<Self> {
        let path = path.as_ref();
        let full = if path.is_relative() {
            std::env::current_dir()
                .map_err(|_| Error::Storage)?
                .join(path)
        } else {
            path.to_owned()
        };
        if full
            .components()
            .any(|p| matches!(p, std::path::Component::ParentDir))
        {
            return Err(Error::Denied);
        }
        let first = full.ancestors().find(|p| p.exists()).ok_or(Error::Denied)?;
        let resolved = first
            .canonicalize()
            .map_err(|_| Error::Denied)?
            .join(full.strip_prefix(first).map_err(|_| Error::Denied)?);
        let canonical = roots
            .iter()
            .map(|p| p.canonicalize().map_err(|_| Error::Denied))
            .collect::<Result<Vec<_>>>()?;
        if canonical
            .iter()
            .any(|r| resolved.starts_with(r) || r.starts_with(&resolved))
        {
            return Err(Error::Denied);
        }
        let store = Self::open(path, key)?;
        if path.canonicalize().map_err(|_| Error::Denied)? != resolved {
            return Err(Error::Denied);
        }
        Ok(store)
    }
    /// `path` must denote a new directory or this runtime's private state
    /// directory. Never pass a daemon data directory or a user database.
    pub fn open(path: impl AsRef<Path>, key: Option<&Key>) -> Result<Self> {
        let (conn, writer) = db::open(path.as_ref(), key)?;
        Ok(Self {
            readers: Some(readers::Readers::open(&conn, key)?),
            conn: Mutex::new(conn),
            _locks: vec![writer],
            desktop_projects: false,
            files: None,
            logs: None,
            encrypted: key.is_some(),
        })
    }
    fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut conn = self.conn.lock().map_err(|_| Error::Storage)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database)?;
        let value = f(&tx)?;
        if self.files.is_some() {
            desktop::flush(&tx)?;
        }
        tx.commit().map_err(database)?;
        Ok(value)
    }
    pub fn scopes(&self, app: &str, user: &str, agent: &str) -> Result<Vec<Scope>> {
        let conn = self.reader()?;
        let mut stmt=conn.prepare("SELECT session FROM scopes WHERE app=? AND user=? AND agent=? ORDER BY updated_ms DESC,id DESC").map_err(database)?;
        stmt.query_map(params![app, user, agent], |r| {
            Ok(Scope {
                app: app.into(),
                user: user.into(),
                session: r.get(0)?,
                agent: agent.into(),
            })
        })
        .map_err(database)?
        .collect::<rusqlite::Result<_>>()
        .map_err(database)
    }
    /// Used by reconnecting clients. The stored envelope must agree with
    /// both the owner and the indexed event identity.
    pub fn after(&self, scope: &Scope, after: u64) -> Result<Vec<Entry>> {
        let conn = self.reader()?;
        if self.needs_writer(&conn, scope)? {
            drop(conn);
            let writer = self.conn.lock().map_err(|_| Error::Storage)?;
            return Self::read_entries(&writer, scope, after);
        }
        Self::read_entries(&conn, scope, after)
    }
    fn needs_writer(&self, conn: &Connection, scope: &Scope) -> Result<bool> {
        // Only an imported pending question needs the writer's connection-local
        // active_route (MCP authorization). Never replicate it to reader handles.
        Ok(self.files.is_some()
            && conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM tuka_prior_wait w JOIN scopes s ON s.id=w.scope
             WHERE s.app=? AND s.user=? AND s.session=? AND s.agent=?)",
                    params![scope.app, scope.user, scope.session, scope.agent],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(database)?)
    }

    /// Visit newest first without retaining the entire transcript. The predicate
    /// runs on a read snapshot and must not call back into the store.
    pub fn any_after(
        &self,
        scope: &Scope,
        after: u64,
        mut matches: impl FnMut(&Entry) -> bool,
    ) -> Result<bool> {
        let conn = self.reader()?;
        if self.needs_writer(&conn, scope)? {
            // Do not hold the writer while testing imported message content.
            drop(conn);
            return Ok(self.after(scope, after)?.iter().rev().any(matches));
        }
        Self::scan_entries(&conn, scope, after, |entry| matches(&entry))
    }
    fn read_entries(conn: &Connection, scope: &Scope, after: u64) -> Result<Vec<Entry>> {
        let mut entries = vec![];
        Self::scan_entries(conn, scope, after, |entry| {
            entries.push(entry);
            false
        })?;
        entries.reverse();
        Ok(entries)
    }
    fn scan_entries(
        conn: &Connection,
        scope: &Scope,
        after: u64,
        mut matches: impl FnMut(Entry) -> bool,
    ) -> Result<bool> {
        let Some(id) = scope_id(conn, scope)? else {
            return if after == 0 {
                Ok(false)
            } else {
                Err(Error::Conflict)
            };
        };
        let tip: u64 = conn
            .query_row("SELECT revision FROM scopes WHERE id=?", [id], |r| r.get(0))
            .map_err(database)?;
        // Read the native tail first so its checkpoint can suppress obsolete
        // private continuations in the imported prefix without another DB scan.
        let mut stmt = conn
            .prepare(
                "SELECT event,run,body FROM journal WHERE scope=? AND revision>? ORDER BY revision DESC",
            )
            .map_err(database)?;
        let mut rows = stmt.query(params![id, after]).map_err(database)?;
        let mut count = 0;
        let mut imported = None;
        let mut covered = 0;
        while let Some(row) = rows.next().map_err(database)? {
            let body = row
                .get_ref(2)
                .map_err(database)?
                .as_blob()
                .map_err(|_| Error::Storage)?;
            let entry: Entry = if body.is_empty() {
                if imported.is_none() {
                    imported = Some(
                        queue::saved::entries(conn, id, scope, covered)?
                            .into_iter()
                            .rev(),
                    );
                }
                imported
                    .as_mut()
                    .and_then(Iterator::next)
                    .ok_or(Error::Conflict)?
            } else {
                serde_json::from_slice(body).map_err(|_| Error::Storage)?
            };
            if let tuka_runtime::Change::Summary { through, .. } = &entry.change {
                covered = covered.max(*through);
            }
            if &entry.scope != scope
                || Some(entry.revision) != tip.checked_sub(count)
                || entry.id.0 != row.get::<_, String>(0).map_err(database)?
                || entry.run.0 != row.get::<_, String>(1).map_err(database)?
            {
                return Err(Error::Conflict);
            }
            count += 1;
            if matches(entry) {
                return Ok(true);
            }
        }
        if tip.checked_sub(count) != Some(after) {
            return Err(Error::Conflict);
        }
        Ok(false)
    }
    pub fn checkpoint(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|_| Error::Storage)?;
        let busy: i64 = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
            .map_err(database)?;
        if busy == 0 {
            Ok(())
        } else {
            Err(Error::Conflict)
        }
    }
}

impl Journal for Store {
    fn media_budget(&self) -> usize {
        // Match the host's attachment working set. A full turn (four
        // independent 50 MiB objects) must fit even before compaction.
        queue::MEDIA_BUDGET
    }
    fn resolve_media(
        &self,
        scope: &Scope,
        m: &tuka_runtime::message::Media,
        remaining: usize,
    ) -> Result<Vec<u8>> {
        let id = media::reference(&m.uri).ok_or(Error::Input)?;
        let metadata = self.media_info(&scope.app, &scope.user, id)?;
        if metadata.mime != m.mime {
            return Err(Error::Conflict);
        }
        if metadata.size > remaining {
            return Err(Error::ContextLimit);
        }
        self.media_bytes(&scope.app, &scope.user, &metadata)
    }
    fn read(&self, scope: &Scope) -> Result<Vec<Entry>> {
        self.after(scope, 0)
    }
    fn append(&self, scope: &Scope, entry: &Entry) -> Result<()> {
        self.commit_entry(scope, entry, None)
    }
    fn append_after(
        &self,
        scope: &Scope,
        entry: &Entry,
        previous: Option<&tuka_runtime::message::MessageId>,
    ) -> Result<()> {
        if previous.is_none() != (entry.revision == 1) {
            return Err(Error::Conflict);
        }
        self.commit_entry(scope, entry, previous)
    }
}
impl Store {
    fn commit_entry(
        &self,
        scope: &Scope,
        entry: &Entry,
        previous: Option<&tuka_runtime::message::MessageId>,
    ) -> Result<()> {
        if matches!(entry.change, tuka_runtime::Change::Saved(_))
            || scope != &entry.scope
            || entry.revision == 0
            || entry.inherited_from.is_some()
        {
            return Err(Error::Conflict);
        }
        entry.id.validate()?;
        entry.run.validate()?;
        let bytes = serde_json::to_vec(entry).map_err(|_| Error::Input)?;
        self.write(|tx|{
            let id=ensure(tx,scope)?;
            if let Some(prev)=previous {
                let matched:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM journal WHERE scope=? AND revision=? AND event=?)",
                    params![id,entry.revision-1,prev.0],|r|r.get(0)).map_err(database)?;
                if !matched {return Err(Error::Conflict)}
            }
            let changed=tx.execute("UPDATE scopes SET revision=revision+1, updated_ms=MAX(updated_ms,?) WHERE id=? AND revision=?",
                params![entry.time_ms,id,entry.revision-1]).map_err(database)?;
            if changed==0{
                // Retrying the very same write after a lost acknowledgement
                // is safe. A second writer with an older tip cannot proceed.
                let same:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM journal j JOIN scopes s ON s.id=j.scope WHERE j.scope=? AND j.revision=? AND s.revision=j.revision AND j.body=?)",
                    params![id,entry.revision,bytes],|r|r.get(0)).map_err(database)?;
                return if same {Ok(())}else{Err(Error::Conflict)}
            }
            tx.execute("INSERT INTO journal(scope,revision,event,run,body) VALUES(?,?,?,?,?)",
                params![id,entry.revision,entry.id.0,entry.run.0,bytes]).map_err(database)?;
            queue::committed(tx,id,entry)
        })
    }
}
impl Documents for Store {
    fn encrypted(&self) -> bool {
        self.encrypted
    }
    fn get(&self, scope: &Scope, key: &str) -> Result<Option<Document>> {
        let conn = self.reader()?;
        let Some(id) = scope_id(&conn, scope)? else {
            return Ok(None);
        };
        if self.files.is_some()
            && let Some(context) = legacy::FrozenContext::for_key(key)
        {
            return context.read(&conn, scope, id);
        }
        conn.query_row(
            "SELECT revision,body FROM documents WHERE scope=? AND name=?",
            params![id, key],
            |r| {
                Ok(Document {
                    revision: r.get(0)?,
                    body: r.get(1)?,
                })
            },
        )
        .optional()
        .map_err(database)
    }
    fn put(&self, scope: &Scope, key: &str, expected: u64, body: &[u8]) -> Result<u64> {
        if key.trim().is_empty() || key.len() > 1024 || key.contains('\0') {
            return Err(Error::Input);
        }
        self.write(|tx|{
            let id=ensure(tx,scope)?;
            let n=if expected==0{
                tx.execute("INSERT INTO documents(scope,name,revision,body) VALUES(?,?,1,?) ON CONFLICT DO NOTHING",params![id,key,body])
            }else{
                tx.execute("UPDATE documents SET revision=revision+1,body=? WHERE scope=? AND name=? AND revision=?",params![body,id,key,expected])
            }.map_err(database)?;
            if n!=1{return Err(Error::Conflict)}
            if self.files.is_some()&&key==crate::task_contract::DOCUMENT { desktop::tasks::sync(tx,id,body)?; }
            Ok(expected+1)
        })
    }
}
