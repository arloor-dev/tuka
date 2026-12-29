//! Managed Desktop database identity. Input comes only from the inherited
//! pipe. The key never appears in config, logs, command arguments or HTTP.
use super::*;
use serde::{Deserialize, Serialize};
use std::{fs, io::Write};

mod bridge;
pub mod logs;
mod maintenance;
pub(crate) mod tasks;
pub(crate) use bridge::{discard_changes, flush};
pub use tasks::{SavedTask, TaskHistory};
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    pub version: u8,
    pub format: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    database_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_provider: String,
}

pub struct Credentials {
    metadata: Metadata,
    key: Option<Key>,
}
impl Credentials {
    pub fn new(key: Option<Key>, database_id: &str, key_provider: &str) -> Result<Self> {
        if key.is_some() {
            if !matches!(
                key_provider,
                "macos-keychain" | "windows-dpapi" | "external"
            ) || database_id.len() != 32
                || !database_id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                return Err(Error::Input);
            }
        } else if !database_id.is_empty() || !key_provider.is_empty() {
            return Err(Error::Input);
        }
        let format = if key.is_some() { "sqlcipher4" } else { "plain" };
        Ok(Self {
            key,
            metadata: Metadata {
                version: 1,
                format: format.into(),
                database_id: database_id.into(),
                key_provider: key_provider.into(),
            },
        })
    }
}
impl Store {
    /// Shared with previous releases. Keys and values in this table are
    /// never a source of endpoint or API-key authority.
    pub fn app_setting(&self, name: &str) -> Result<Option<String>> {
        self.reader()?
            .query_row(
                "SELECT value FROM tuka_app_settings WHERE key=?",
                [name],
                |r| r.get(0),
            )
            .optional()
            .map_err(database)
    }
    pub fn save_settings(&self, settings: &[(&str, &str)]) -> Result<()> {
        let at = chrono::Utc::now().to_rfc3339();
        self.write(|tx|{
            for (name,value) in settings {
                tx.execute("INSERT INTO tuka_app_settings(key,value,updated_at) VALUES(?,?,?)
                    ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
                    params![name,value,at]).map_err(database)?;
            }
            Ok(())
        })
    }
}
/// The lifetime of this guard covers all opens of sessions/tuka.db, including
/// command-line maintenance. Uses the same exclusive lock as deployed tukad.
pub struct Database {
    dir: std::path::PathBuf,
    runner: std::fs::File,
    writer: std::fs::File,
    dev_writer: Option<std::fs::File>,
}
impl Database {
    pub fn lock(profile: &Path) -> Result<Self> {
        let profile = profile.canonicalize().map_err(|_| Error::Storage)?;
        let dir = profile.join("sessions");
        if !dir.try_exists().map_err(|_| Error::Storage)? {
            let mut b = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                b.mode(0o700);
            }
            b.create(&dir).map_err(|_| Error::Storage)?;
        }
        if !fs::symlink_metadata(&dir)
            .map_err(|_| Error::Storage)?
            .is_dir()
        {
            return Err(Error::Denied);
        }
        let lock = dir.join("database.lock");
        let writer = db::private_file(&lock, !db::regular(&lock, false)?)?;
        writer.try_lock().map_err(|_| Error::Conflict)?;
        // The historical dispatcher can be hosted independently of the
        // database service. Claim both leases before recovery or conversion.
        let path = dir.join("tuka.db.runner.lock");
        let runner = db::private_file(&path, !db::regular(&path, false)?)?;
        runner.try_lock().map_err(|_| Error::Conflict)?;
        // Profiles created by the first Rust preview used a different name.
        let old = dir.join("runtime-v1.lock");
        let dev_writer = if db::ordinary(&old)? {
            let f = db::private_file(&old, false)?;
            f.try_lock().map_err(|_| Error::Conflict)?;
            Some(f)
        } else {
            None
        };
        for filename in [
            "tuka.db",
            "tuka.db-wal",
            "tuka.db-shm",
            "tuka.db-journal",
            "tuka.db.migrating",
            "tuka.db.migrating-journal",
            "tuka.db.migrating-wal",
            "tuka.db.migrating-shm",
            "tuka.db.pre-migration",
            "encryption.json",
            "migration.json",
        ] {
            db::regular(&dir.join(filename), false)?;
        }
        Ok(Self {
            dir,
            runner,
            writer,
            dev_writer,
        })
    }
    fn meta(dir: &Path) -> Result<Option<Metadata>> {
        let path = dir.join("encryption.json");
        if !db::regular(&path, false)? {
            return Ok(None);
        }
        let m: Metadata = serde_json::from_slice(&fs::read(path).map_err(|_| Error::Storage)?)
            .map_err(|_| Error::Storage)?;
        if !m.valid() {
            return Err(Error::Conflict);
        }
        Ok(Some(m))
    }
    fn publish(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir).map_err(|_| Error::Storage)?;
        serde_json::to_writer(&mut tmp, value).map_err(|_| Error::Storage)?;
        tmp.flush()
            .and_then(|_| tmp.as_file().sync_all())
            .map_err(|_| Error::Storage)?;
        tmp.persist(self.dir.join(name))
            .map_err(|_| Error::Storage)?;
        self.sync()
    }
    fn sync(&self) -> Result<()> {
        #[cfg(unix)]
        fs::File::open(&self.dir)
            .and_then(|d| d.sync_all())
            .map_err(|_| Error::Storage)?;
        Ok(())
    }
    fn db(&self) -> std::path::PathBuf {
        self.dir.join("tuka.db")
    }
    fn open(&self, c: &Credentials) -> Result<(Connection, bool)> {
        self.recover()?;
        let db = self.db();
        let create = !db::regular(&db, false)?;
        let meta = Self::meta(&self.dir)?;
        if let Some(m) = &meta {
            if !m.accepts(c) {
                return Err(Error::Conflict);
            }
        } else if !create && c.key.is_some() {
            return Err(Error::Conflict);
        }
        if create {
            if meta.as_ref().is_some_and(|m| m.format != "plain") {
                return Err(Error::Conflict);
            }
            self.initialize(c)?;
        }
        let meta = if create { Self::meta(&self.dir)? } else { meta };
        let mut conn = db::connect(&db, c.key.as_ref(), false)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database)?;
        let app: i64 = tx
            .query_row("PRAGMA application_id", [], |r| r.get(0))
            .map_err(database)?;
        let preview = app == db::APP;
        if preview {
            db::validate(&tx)?;
            if self.dev_writer.is_none() {
                return Err(Error::Denied);
            }
        } else if app != 0 {
            return Err(Error::Conflict);
        }
        let exists = |name: &str| tx.table_exists(None, name).map_err(database);
        let established = exists("tuka_store_version")?;
        let has_sessions = exists("sessions")?;
        if !create && !preview && !established && !has_sessions {
            // A freshly encrypted empty vault may only have its identity row.
            let tables:u32=tx.query_row("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name NOT IN ('tuka_encryption','sqlite_sequence')",[],|r|r.get(0)).map_err(database)?;
            if tables > 0 || (meta.is_none() && !exists("tuka_encryption")?) {
                return Err(Error::Conflict);
            }
        }
        if has_sessions {
            if !exists("events")? {
                return Err(Error::Conflict);
            }
            tx.prepare(&format!("SELECT {} FROM sessions LIMIT 0", legacy::SESSION))
                .map_err(|_| Error::Conflict)?;
            tx.prepare(&format!("SELECT {} FROM events LIMIT 0", legacy::EVENT))
                .map_err(|_| Error::Conflict)?;
        }
        if c.key.is_some() {
            if preview && !established && !exists("tuka_encryption")? {
                tx.execute("CREATE TABLE tuka_encryption(version INTEGER PRIMARY KEY,database_id TEXT NOT NULL)",[]).map_err(database)?;
                tx.execute(
                    "INSERT INTO tuka_encryption VALUES (1,?)",
                    [&meta.as_ref().ok_or(Error::Conflict)?.database_id],
                )
                .map_err(database)?;
            }
            let id: String = tx
                .query_row(
                    "SELECT database_id FROM tuka_encryption WHERE version=1",
                    [],
                    |r| r.get(0),
                )
                .map_err(|_| Error::Conflict)?;
            if id
                != meta
                    .as_ref()
                    .map(|m| &m.database_id)
                    .unwrap_or(&c.metadata.database_id)
                    .as_str()
            {
                return Err(Error::Conflict);
            }
        }
        if established {
            let version: i64 = tx
                .query_row("SELECT version FROM tuka_store_version", [], |r| r.get(0))
                .map_err(database)?;
            if version != 1 || !exists("scopes")? || !has_sessions {
                return Err(Error::Conflict);
            }
        } else {
            if !preview {
                tx.execute_batch(include_str!("schema.sql"))
                    .map_err(database)?;
            }
            tx.execute_batch("CREATE TABLE tuka_store_version(version INTEGER PRIMARY KEY);INSERT INTO tuka_store_version VALUES(1);").map_err(database)?;
        }
        tx.execute_batch(include_str!("legacy.sql"))
            .map_err(database)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS session_navigation (
            app_name TEXT NOT NULL,user_id TEXT NOT NULL,id TEXT NOT NULL,
            pinned INTEGER NOT NULL DEFAULT 0,archived INTEGER NOT NULL DEFAULT 0,read_ms INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(app_name,user_id,id),FOREIGN KEY(app_name,user_id,id) REFERENCES sessions(app_name,user_id,id) ON DELETE CASCADE);
            CREATE TABLE IF NOT EXISTS projects(id TEXT PRIMARY KEY,user_id TEXT NOT NULL,name TEXT NOT NULL,roots TEXT NOT NULL,updated_at TEXT NOT NULL);").map_err(database)?;
        if !preview {
            tx.prepare("SELECT id,user_id,name,roots,updated_at FROM projects LIMIT 0")
                .map_err(|_| Error::Conflict)?;
        }
        db::runtime_tables(&tx)?;
        tx.execute_batch(include_str!("desktop/run.sql"))
            .map_err(database)?;
        for (table, col, decl) in [
            (
                "tuka_run_items",
                "previous_model",
                "TEXT NOT NULL DEFAULT ''",
            ),
            ("tuka_run_items", "queued_at", "INTEGER DEFAULT 0"),
            ("tuka_run_attempts", "committed_at", "INTEGER DEFAULT 0"),
            ("tuka_run_sessions", "last_finish", "INTEGER DEFAULT 0"),
            ("tuka_run_sessions", "eligible", "INTEGER DEFAULT 0"),
            ("tuka_run_sessions", "served", "INTEGER DEFAULT 0"),
        ] {
            if !tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
                    params![table, col],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(database)?
            {
                tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"))
                    .map_err(database)?;
            }
        }
        tx.execute_batch(include_str!("desktop/evidence.sql"))
            .map_err(database)?;
        tx.execute_batch(include_str!("desktop/catalog.sql"))
            .map_err(database)?;
        tx.commit().map_err(database)?;
        db::enable_wal(&conn)?;
        bridge::observe(&conn)?;
        Ok((conn, !preview))
    }
}
impl Metadata {
    fn valid(&self) -> bool {
        self.version == 1
            && match self.format.as_str() {
                "plain" => self.database_id.is_empty() && self.key_provider.is_empty(),
                "sqlcipher4" => {
                    matches!(
                        self.key_provider.as_str(),
                        "macos-keychain" | "windows-dpapi" | "external"
                    ) && self.database_id.len() == 32
                        && self
                            .database_id
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                }
                _ => false,
            }
    }
    fn accepts(&self, c: &Credentials) -> bool {
        self.format == c.metadata.format
            && (c.metadata.database_id.is_empty() || self.database_id == c.metadata.database_id)
    }
}
impl Store {
    pub fn desktop(profile: &Path, c: &Credentials) -> Result<Self> {
        let profile = profile.canonicalize().map_err(|_| Error::Storage)?;
        let guard = Database::lock(&profile)?;
        Self::desktop_locked(guard, c)
    }
    pub fn desktop_locked(guard: Database, c: &Credentials) -> Result<Self> {
        let profile = guard.dir.parent().ok_or(Error::Storage)?;
        let (conn, desktop_projects) = guard.open(c)?;
        let files = super::media::Disk::open(profile, &conn)?;
        Ok(Self {
            files: Some(files),
            logs: logs::TaskLogs::open(profile).ok().map(std::sync::Arc::new),
            readers: Some(super::readers::Readers::open(&conn, c.key.as_ref())?),
            conn: Mutex::new(conn),
            _locks: guard
                .dev_writer
                .into_iter()
                .chain([guard.runner, guard.writer])
                .collect(),
            desktop_projects,
            encrypted: c.key.is_some(),
        })
    }
}
