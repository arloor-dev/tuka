//! Public record adapters and offline archive interchange. Archive reads
//! never open the source for writing. Full rows remain opaque on copy,
//! including provider extensions, control events, timestamps and metadata.
//! Channel state, delivery queues and global user/app state are out of scope.
mod content;
mod continuation;
pub(crate) mod handoff;
pub(crate) mod interchange;
mod projection;
use crate::{Key, database, db};
use chrono::{DateTime, NaiveDateTime, Utc};
pub use content::{decode_content, encode_content};
pub use interchange::{Binding, Context};
use rusqlite::{OptionalExtension, params, params_from_iter, types::Value as Field};
use serde_json::Value;
use std::{fs, path::Path};
use tuka_runtime::{Error, Result, Scope};

/// A desktop handoff can retain its prior snapshot even if current
/// workspace files have changed. Do not fall through to a native document.
pub(crate) struct FrozenContext(&'static str);
impl FrozenContext {
    pub fn for_key(key: &str) -> Option<Self> {
        match key {
            "calendar.saved" => Some(Self("$._tukeCalendarContextV1")),
            "workspace.saved" => Some(Self("$._tukeWorkspaceContextV1")),
            _ => None,
        }
    }
    pub fn read(
        self,
        conn: &rusqlite::Connection,
        scope: &Scope,
        id: i64,
    ) -> Result<Option<tuka_runtime::Document>> {
        conn.query_row("SELECT CAST(json_extract(state,?1) AS BLOB) FROM sessions WHERE app_name=?2 AND user_id=?3 AND id=?4
                AND json_type(state,?1)='text' AND length(json_extract(state,?1))>0
                AND EXISTS(SELECT 1 FROM tuka_history WHERE scope=?5 AND imported>0)",params![self.0,scope.app,scope.user,scope.session,id],
                |r|Ok(tuka_runtime::Document{revision:1,body:r.get(0)?})).optional().map_err(database)
    }
}

pub(super) const SESSION: &str = "app_name,user_id,id,state,create_time,update_time";
pub(super) const EVENT: &str = "id,app_name,user_id,session_id,invocation_id,author,actions,long_running_tool_ids_json,routes_json,output_json,node_info_json,requested_input_json,branch,isolation_scope,timestamp,content,grounding_metadata,custom_metadata,usage_metadata,citation_metadata,input_transcription,output_transcription,cache_metadata,partial,turn_complete,error_code,error_message,interrupted";

fn fields(row: &rusqlite::Row<'_>) -> rusqlite::Result<Vec<Field>> {
    (0..row.as_ref().column_count())
        .map(|i| row.get(i))
        .collect()
}
fn str_field(field: &Field) -> Result<&str> {
    match field {
        Field::Text(text) => Ok(text.as_str()),
        Field::Blob(bytes) => std::str::from_utf8(bytes).map_err(|_| Error::Storage),
        Field::Null => Ok(""),
        _ => Err(Error::Storage),
    }
}
fn json_field(field: &Field) -> Result<Value> {
    let value = str_field(field)?;
    if value.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(value).map_err(|_| Error::Storage)
}
pub(crate) fn timestamp(s: &str) -> Result<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.to_utc());
    }
    if let Ok(dt) = DateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f%:z") {
        return Ok(dt.to_utc());
    }
    NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f")
        .map(|dt| dt.and_utc())
        .map_err(|_| Error::Storage)
}

/// No Debug or Serialize impl. Complete rows may contain private data.
pub struct Archive {
    scope: Scope,
    session: Vec<Field>,
    events: Vec<Vec<Field>>,
    native: Option<(Vec<u8>, Vec<u8>)>,
}

impl Archive {
    /// The caller must supply an offline copy. Immutable mode skips WAL
    /// discovery and does not create shared memory on a read-only volume.
    pub fn read_copy(path: impl AsRef<Path>, scope: &Scope, key: Option<&Key>) -> Result<Self> {
        scope.validate()?;
        let path = path.as_ref();
        if !fs::symlink_metadata(path)
            .map_err(|_| Error::Storage)?
            .is_file()
        {
            return Err(Error::Denied);
        }
        let path = path.canonicalize().map_err(|_| Error::Storage)?;
        for suffix in ["-wal", "-journal", "-shm"] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            if Path::new(&side).try_exists().map_err(|_| Error::Storage)? {
                return Err(Error::Conflict);
            }
        }
        let conn = db::connect(&path, key, true)?;
        Self::load(&conn, scope, i64::MAX)
    }
    pub(super) fn load(conn: &rusqlite::Connection, scope: &Scope, count: i64) -> Result<Self> {
        let session = conn
            .query_row(
                &format!("SELECT {SESSION} FROM sessions WHERE app_name=? AND user_id=? AND id=?"),
                params![scope.app, scope.user, scope.session],
                fields,
            )
            .optional()
            .map_err(database)?
            .ok_or(Error::Conflict)?;
        let mut stmt=conn.prepare(&format!("SELECT {EVENT} FROM events WHERE app_name=? AND user_id=? AND session_id=? ORDER BY timestamp,id LIMIT ?")).map_err(database)?;
        let events = stmt
            .query_map(params![scope.app, scope.user, scope.session, count], fields)
            .map_err(database)?
            .collect::<rusqlite::Result<_>>()
            .map_err(database)?;
        let native = if conn
            .table_exists(None, "tuka_runtime_v1")
            .map_err(database)?
        {
            conn.query_row(
                "SELECT seal,entries FROM tuka_runtime_v1 WHERE app_name=? AND user_id=? AND session_id=? AND agent=?",
                params![scope.app,scope.user,scope.session,scope.agent],
                |r| Ok((r.get(0)?,r.get(1)?))
            ).optional().map_err(database)?
        } else {
            None
        };
        Ok(Self {
            native,
            scope: scope.clone(),
            session,
            events,
        })
    }
    pub fn len(&self) -> usize {
        self.events.len()
    }
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
    pub fn state(&self) -> Result<Value> {
        json_field(&self.session[3])
    }

    /// Write only this session's rows to a distinct, newly-created DB.
    /// Nothing is installed into an existing Tuka profile.
    pub fn write_new(&self, path: impl AsRef<Path>, key: Option<&Key>) -> Result<()> {
        let path = path.as_ref();
        if path.try_exists().map_err(|_| Error::Storage)? {
            return Err(Error::Conflict);
        }
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()
            .map_err(|_| Error::Storage)?;
        let tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| Error::Storage)?;
        {
            let mut conn = db::connect(tmp.path(), key, false)?;
            let tx = conn.transaction().map_err(database)?;
            tx.execute_batch(include_str!("legacy.sql"))
                .map_err(database)?;
            tx.execute(
                "INSERT INTO sessions VALUES(?,?,?,?,?,?)",
                params_from_iter(&self.session),
            )
            .map_err(database)?;
            let slots = std::iter::repeat_n("?", EVENT.split(',').count())
                .collect::<Vec<_>>()
                .join(",");
            {
                let mut insert = tx
                    .prepare(&format!("INSERT INTO events ({EVENT}) VALUES({slots})"))
                    .map_err(database)?;
                for row in &self.events {
                    insert.execute(params_from_iter(row)).map_err(database)?;
                }
            }
            if let Some((seal, entries)) = &self.native {
                tx.execute_batch("CREATE TABLE tuka_runtime_v1 (app_name TEXT,user_id TEXT,session_id TEXT,agent TEXT,seal BLOB NOT NULL,entries BLOB NOT NULL,PRIMARY KEY(app_name,user_id,session_id,agent))").map_err(database)?;
                let s = &self.scope;
                tx.execute(
                    "INSERT INTO tuka_runtime_v1 VALUES(?,?,?,?,?,?)",
                    params![s.app, s.user, s.session, s.agent, seal, entries],
                )
                .map_err(database)?;
            }
            tx.commit().map_err(database)?;
        }
        tmp.persist_noclobber(path).map_err(|_| Error::Storage)?;
        Ok(())
    }
}
