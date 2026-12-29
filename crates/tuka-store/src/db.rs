use rusqlite::{Connection, OpenFlags, ffi};
use std::{
    ffi::c_void,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    time::Duration,
};
use tuka_runtime::{Error, Result};
use zeroize::Zeroizing;

/// A 32-byte random SQLCipher key. No display, debug or serialization.
pub struct Key(Zeroizing<[u8; 32]>);
impl Key {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }
    pub fn from_hex(input: &str) -> Result<Self> {
        if !input.is_ascii() || input.len() != 64 {
            return Err(Error::Config);
        }
        let mut key = Self::new([0; 32]);
        for (i, b) in key.0.iter_mut().enumerate() {
            *b = u8::from_str_radix(&input[2 * i..2 * i + 2], 16).map_err(|_| Error::Config)?;
        }
        Ok(key)
    }
    pub(super) fn literal(&self) -> Zeroizing<[u8; 67]> {
        // Match the existing raw key contract, without putting secrets into
        // a URI, SQL statement or the connection's statement cache.
        let mut raw = Zeroizing::new([0u8; 67]);
        raw[..2].copy_from_slice(b"x'");
        raw[66] = b'\'';
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for (i, &b) in self.0.iter().enumerate() {
            raw[2 + 2 * i] = HEX[usize::from(b >> 4)];
            raw[3 + 2 * i] = HEX[usize::from(b & 15)];
        }
        raw
    }
    fn apply(&self, conn: &Connection) -> Result<()> {
        let raw = self.literal();
        // SAFETY: the new connection is exclusively owned by this call and
        // has executed no SQL. SQLCipher copies the key synchronously. A null
        // database name selects main. The byte slice lives across the call.
        let result = unsafe {
            ffi::sqlite3_key_v2(
                conn.handle(),
                std::ptr::null(),
                raw.as_ptr().cast::<c_void>(),
                raw.len() as i32,
            )
        };
        if result != ffi::SQLITE_OK {
            return Err(Error::Storage);
        }
        Ok(())
    }
    pub fn from_env(name: &str) -> Result<Option<Self>> {
        match std::env::var(name) {
            Ok(text) => Self::from_hex(&Zeroizing::new(text)).map(Some),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(_) => Err(Error::Config),
        }
    }
}

const NAME: &str = "runtime-v1.sqlite3";
const LOCK: &str = "runtime-v1.lock";
pub(super) const APP: i64 = 0x54554b52;
const VERSION: i64 = 1;

pub(super) fn ordinary(path: &Path) -> Result<bool> {
    regular(path, true)
}
pub(super) fn regular(path: &Path, private: bool) -> Result<bool> {
    #[cfg(not(unix))]
    let _ = private;
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.nlink() != 1 || (private && m.mode() & 0o077 != 0) {
                    return Err(Error::Denied);
                }
            }
            Ok(true)
        }
        Ok(_) => Err(Error::Denied),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Error::Storage),
    }
}
pub(super) fn private_file(path: &Path, new: bool) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).read(true).create_new(new);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map_err(|_| Error::Storage)
}

fn directory(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(Error::Config);
    }
    if !path.try_exists().map_err(|_| Error::Storage)? {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .recursive(true)
            .create(path)
            .map_err(|_| Error::Storage)?;
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| Error::Storage)?;
    if !metadata.is_dir() {
        return Err(Error::Denied);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o077 != 0 {
            return Err(Error::Denied);
        }
    }
    let path = path.canonicalize().map_err(|_| Error::Storage)?;
    // Never adopt a Tuka data directory or an existing arbitrary SQLite DB.
    for file in fs::read_dir(&path).map_err(|_| Error::Storage)? {
        let file = file.map_err(|_| Error::Storage)?;
        if !matches!(
            file.file_name().to_str(),
            Some(
                NAME | LOCK
                    | "runtime-v1.sqlite3-shm"
                    | "runtime-v1.sqlite3-wal"
                    | "runtime-v1.sqlite3-journal"
            )
        ) {
            return Err(Error::Denied);
        }
        ordinary(&file.path())?;
    }
    Ok(path)
}

pub(super) fn connect(path: &Path, key: Option<&Key>, read_only: bool) -> Result<Connection> {
    connect_mode(path, key, read_only, read_only)
}
pub(super) fn connect_mode(
    path: &Path,
    key: Option<&Key>,
    read_only: bool,
    immutable: bool,
) -> Result<Connection> {
    let mode = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let flags = mode | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = if read_only {
        let mut url = url::Url::from_file_path(path).map_err(|_| Error::Config)?;
        url.set_query(Some(if immutable {
            "mode=ro&immutable=1"
        } else {
            "mode=ro"
        }));
        Connection::open_with_flags(url.as_str(), flags | OpenFlags::SQLITE_OPEN_URI)
    } else {
        Connection::open_with_flags(path, flags)
    }
    .map_err(|_| Error::Storage)?;
    if let Some(key) = key {
        key.apply(&conn)?;
    }
    let version: String = conn
        .query_row("PRAGMA cipher_version", [], |r| r.get(0))
        .map_err(|_| Error::Storage)?;
    if !version.starts_with("4.") {
        return Err(Error::Unsupported);
    }
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|_| Error::Storage)?;
    conn.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
        .map_err(|_| Error::Storage)?;
    let status: String = conn
        .query_row("PRAGMA cipher_status", [], |r| r.get(0))
        .map_err(|_| Error::Storage)?;
    if status != if key.is_some() { "1" } else { "0" } {
        return Err(Error::Storage);
    }
    conn.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY;",
    )
    .map_err(|_| Error::Storage)?;
    if read_only {
        conn.execute_batch("PRAGMA query_only=ON")
            .map_err(|_| Error::Storage)?;
    }
    Ok(conn)
}

pub(super) fn open(path: &Path, key: Option<&Key>) -> Result<(Connection, File)> {
    let root = directory(path)?;
    let filename = NAME;
    let lock = root.join(LOCK);
    let exists = ordinary(&lock)?;
    let db = root.join(filename);
    let was_present = ordinary(&db)?;
    if was_present && !exists {
        return Err(Error::Denied);
    }
    let writer = private_file(&lock, !exists)?;
    writer.try_lock().map_err(|_| Error::Conflict)?;
    let create = !ordinary(&db)?;
    if create {
        drop(private_file(&db, true)?);
    }
    let mut conn = connect(&db, key, false)?;
    if create {
        let tx = conn.transaction().map_err(|_| Error::Storage)?;
        tx.execute_batch(include_str!("schema.sql"))
            .map_err(|_| Error::Storage)?;
        tx.pragma_update(None, "application_id", APP)
            .map_err(|_| Error::Storage)?;
        tx.pragma_update(None, "user_version", VERSION)
            .map_err(|_| Error::Storage)?;
        tx.commit().map_err(|_| Error::Storage)?;
    }
    validate(&conn)?;
    runtime_tables(&conn)?;
    enable_wal(&conn)?;
    Ok((conn, writer))
}

pub(super) fn runtime_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS media(
      app TEXT NOT NULL, user TEXT NOT NULL, id TEXT NOT NULL,
      metadata BLOB NOT NULL, content BLOB NOT NULL,
      PRIMARY KEY(app,user,id)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS projects(
        app TEXT NOT NULL,user TEXT NOT NULL,agent TEXT NOT NULL,
        id TEXT NOT NULL,name TEXT NOT NULL,roots BLOB NOT NULL,updated INTEGER NOT NULL,
        PRIMARY KEY(app,user,agent,id)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS model_bindings(
        scope INTEGER PRIMARY KEY REFERENCES scopes(id) ON DELETE CASCADE,
        connection TEXT NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS tuka_app_settings (
        key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS tuka_run_operations(app TEXT,user TEXT,namespace TEXT,op TEXT,digest TEXT,sid TEXT,item TEXT,run TEXT,result TEXT,issued INTEGER,PRIMARY KEY(app,user,namespace,op));
    CREATE TABLE IF NOT EXISTS tuka_run_deliveries(app TEXT,user TEXT,run TEXT,destination TEXT,part INTEGER,state TEXT,receipt TEXT,updated INTEGER,PRIMARY KEY(app,user,run,destination,part));
    CREATE TABLE IF NOT EXISTS tuka_scheduled_tasks (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	user_id TEXT NOT NULL,
	name TEXT NOT NULL,
	prompt TEXT NOT NULL,
	schedule_kind TEXT NOT NULL,
	time_of_day TEXT NOT NULL,
	weekday INTEGER NULL,
	timezone TEXT NOT NULL,
	enabled INTEGER NOT NULL DEFAULT 1,
	last_run_at TEXT NULL,
	next_run_at TEXT NULL,
	last_status TEXT NOT NULL DEFAULT '',
	last_error TEXT NOT NULL DEFAULT '',
	last_session_id TEXT NOT NULL DEFAULT '',
	created_at TEXT NOT NULL,
	updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_tuka_scheduled_tasks_user ON tuka_scheduled_tasks (user_id);
CREATE INDEX IF NOT EXISTS idx_tuka_scheduled_tasks_due ON tuka_scheduled_tasks (enabled, next_run_at);
CREATE TABLE IF NOT EXISTS tuka_schedule_occurrences(occurrence TEXT PRIMARY KEY,owner TEXT,task INTEGER,at TEXT,status TEXT,sid TEXT DEFAULT '');
CREATE INDEX IF NOT EXISTS tuka_occurrence_task ON tuka_schedule_occurrences(owner,task);
    CREATE INDEX IF NOT EXISTS tuka_occurrence_session ON tuka_schedule_occurrences(owner,sid);
    CREATE TABLE IF NOT EXISTS tuka_weixin_accounts (
	account_id TEXT PRIMARY KEY,
	owner_user_id TEXT NOT NULL,
	ilink_user_id TEXT NOT NULL,
	bot_token TEXT NOT NULL,
	base_url TEXT NOT NULL,
	cdn_base_url TEXT NOT NULL,
	sync_buf TEXT NOT NULL DEFAULT '',
	paused_until INTEGER NOT NULL DEFAULT 0,
	bound_at TEXT NOT NULL,
	updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_tuka_weixin_accounts_owner ON tuka_weixin_accounts (owner_user_id, updated_at DESC);
CREATE TABLE IF NOT EXISTS tuka_weixin_context_tokens (
	account_id TEXT NOT NULL,
	peer_user_id TEXT NOT NULL,
	context_token TEXT NOT NULL,
	updated_at INTEGER NOT NULL,
	PRIMARY KEY (account_id, peer_user_id)
);
CREATE TABLE IF NOT EXISTS tuka_weixin_session_selections (
	scope_key TEXT NOT NULL,
	owner_user_id TEXT NOT NULL,
	session_id TEXT NOT NULL,
	updated_at INTEGER NOT NULL,
	PRIMARY KEY (scope_key, owner_user_id)
);
CREATE TABLE IF NOT EXISTS tuka_feishu_bindings (
	open_id TEXT PRIMARY KEY,
	user_id TEXT NOT NULL UNIQUE,
	bound_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS tuka_feishu_bind_tokens (
	token TEXT PRIMARY KEY,
	open_id TEXT NOT NULL,
	expires_at TEXT NOT NULL,
	created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_tuka_feishu_bind_tokens_open_id ON tuka_feishu_bind_tokens (open_id);
CREATE INDEX IF NOT EXISTS idx_tuka_feishu_bind_tokens_expires_at ON tuka_feishu_bind_tokens (expires_at);

    -- tuke_ is the historical Feishu spelling in deployed databases.
    CREATE TABLE IF NOT EXISTS tuke_feishu_session_selections(
       scope_key TEXT NOT NULL,owner_user_id TEXT NOT NULL,session_id TEXT NOT NULL,updated_at INTEGER NOT NULL,
       PRIMARY KEY(scope_key,owner_user_id)
    );
    CREATE TABLE IF NOT EXISTS session_sources(
       scope INTEGER PRIMARY KEY REFERENCES scopes(id) ON DELETE CASCADE, source TEXT NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS channel_sessions(
        scope INTEGER PRIMARY KEY REFERENCES scopes(id) ON DELETE CASCADE
    ) STRICT;
    CREATE TABLE IF NOT EXISTS chat_turns(
        scope INTEGER NOT NULL,revision INTEGER NOT NULL,model TEXT NOT NULL,thinking TEXT NOT NULL,
        PRIMARY KEY(scope,revision), FOREIGN KEY(scope,revision) REFERENCES journal(scope,revision) ON DELETE CASCADE
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS chat_choices(
        scope INTEGER PRIMARY KEY REFERENCES scopes(id) ON DELETE CASCADE,
        model TEXT NOT NULL, thinking TEXT NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS workspace_bindings(
        scope INTEGER PRIMARY KEY REFERENCES scopes(id) ON DELETE CASCADE,
        project TEXT NOT NULL, roots BLOB NOT NULL
    ) STRICT;
    CREATE INDEX IF NOT EXISTS by_project ON workspace_bindings(project);
    CREATE TABLE IF NOT EXISTS side_chats(
        scope INTEGER PRIMARY KEY REFERENCES scopes(id) ON DELETE CASCADE,
        parent INTEGER NOT NULL REFERENCES scopes(id) ON DELETE RESTRICT,
        boundary INTEGER NOT NULL, event TEXT NOT NULL, turns INTEGER NOT NULL,
        CHECK(scope<>parent)
    ) STRICT;
    CREATE INDEX IF NOT EXISTS side_chats_parent ON side_chats(parent);
    CREATE TABLE IF NOT EXISTS navigation(
        scope INTEGER PRIMARY KEY REFERENCES scopes(id) ON DELETE CASCADE,
        title TEXT NOT NULL DEFAULT '新会话', renamed INTEGER NOT NULL DEFAULT 0,
        pinned INTEGER NOT NULL DEFAULT 0, archived INTEGER NOT NULL DEFAULT 0,
        read_ms INTEGER NOT NULL DEFAULT 0, activity INTEGER NOT NULL, running INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX IF NOT EXISTS nav_activity ON navigation(archived,pinned DESC,activity DESC);
    CREATE INDEX IF NOT EXISTS nav_idle ON navigation(activity DESC) WHERE NOT running AND NOT archived;",
    )
    .map_err(|_| Error::Storage)?;
    Ok(())
}
pub(super) fn enable_wal(conn: &Connection) -> Result<()> {
    let mode: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
        .map_err(|_| Error::Storage)?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(Error::Storage);
    }
    conn.execute_batch("PRAGMA synchronous=FULL; PRAGMA wal_autocheckpoint=512;")
        .map_err(|_| Error::Storage)?;
    Ok(())
}

pub(super) fn validate(conn: &Connection) -> Result<()> {
    let app: i64 = conn
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .map_err(|_| Error::Storage)?;
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|_| Error::Storage)?;
    if app != APP || version != VERSION {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(super) fn offline(path: &Path, key: Option<&Key>) -> Result<(Connection, File)> {
    if !path.try_exists().map_err(|_| Error::Storage)? {
        return Err(Error::Denied);
    }
    let root = directory(path)?;
    let lock = root.join(LOCK);
    let db = root.join(NAME);
    if !ordinary(&lock)? || !ordinary(&db)? {
        return Err(Error::Denied);
    }
    let file = File::open(lock).map_err(|_| Error::Storage)?;
    file.try_lock_shared().map_err(|_| Error::Conflict)?;
    // immutable=1 intentionally ignores WALs. Refuse even an empty sidecar.
    for ext in ["-shm", "-wal", "-journal"] {
        if root
            .join(format!("{NAME}{ext}"))
            .try_exists()
            .map_err(|_| Error::Storage)?
        {
            return Err(Error::Conflict);
        }
    }
    let conn = connect(&db, key, true)?;
    validate(&conn)?;
    Ok((conn, file))
}
