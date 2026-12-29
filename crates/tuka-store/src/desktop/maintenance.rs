//! The public database commands and the Desktop startup path share this
//! journal. A database is never switched until the destination is closed,
//! authenticated and compared to the checkpointed source.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{io::Read, path::PathBuf};
use zeroize::Zeroizing;

impl Credentials {
    pub fn file(path: Option<&Path>) -> Result<Self> {
        let Some(path) = path else {
            return Self::new(None, "", "");
        };
        if !db::ordinary(path)? {
            return Err(Error::Denied);
        }
        let mut bytes = Zeroizing::new(Vec::new());
        fs::File::open(path)
            .and_then(|f| f.take(257).read_to_end(&mut bytes))
            .map_err(|_| Error::Storage)?;
        let raw = std::str::from_utf8(&bytes).map_err(|_| Error::Input)?;
        let line = raw
            .strip_suffix("\r\n")
            .or_else(|| raw.strip_suffix('\n'))
            .unwrap_or(raw);
        if line.starts_with("TUKA-DB-1.") {
            let (body, checksum) = line.rsplit_once('.').ok_or(Error::Input)?;
            let (id, data) = body["TUKA-DB-1.".len()..]
                .split_once('.')
                .ok_or(Error::Input)?;
            if format!("{:x}", Sha256::digest(body)) != checksum {
                return Err(Error::Conflict);
            }
            let key = Zeroizing::new(STANDARD.decode(data).map_err(|_| Error::Input)?);
            return Self::new(
                Some(Key::new(
                    key.as_slice().try_into().map_err(|_| Error::Input)?,
                )),
                id,
                "external",
            );
        }
        Ok(Self {
            metadata: Metadata {
                version: 1,
                format: "sqlcipher4".into(),
                key_provider: "external".into(),
                database_id: String::new(),
            },
            key: Some(Key::from_hex(line)?),
        })
    }
    pub fn generate(path: &Path) -> Result<()> {
        let mut key = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *key).map_err(|_| Error::Storage)?;
        let literal = Key::new(*key).literal();
        let mut f = db::private_file(path, true)?;
        f.write_all(&literal[2..66])
            .and_then(|_| f.sync_all())
            .map_err(|_| Error::Storage)
    }
    fn target(&self) -> Result<Metadata> {
        let mut m = self.metadata.clone();
        if self.key.is_some() && m.database_id.is_empty() {
            let mut random = [0u8; 16];
            getrandom::fill(&mut random).map_err(|_| Error::Storage)?;
            m.database_id = format!("{:032x}", u128::from_be_bytes(random));
        }
        if !m.valid() {
            return Err(Error::Config);
        }
        Ok(m)
    }
}

#[derive(Serialize, Deserialize)]
struct Migration {
    phase: String,
    before: Metadata,
    after: Metadata,
}
fn suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut raw = path.as_os_str().to_owned();
    raw.push(suffix);
    raw.into()
}
fn erase(path: &Path) -> Result<()> {
    if db::regular(path, false)? {
        fs::remove_file(path).map_err(|_| Error::Storage)?
    }
    Ok(())
}
fn clean(path: &Path) -> Result<()> {
    for ext in ["-wal", "-shm", "-journal"] {
        erase(&suffix(path, ext))?;
    }
    Ok(())
}
fn new_meta() -> Metadata {
    Metadata {
        version: 1,
        format: "new".into(),
        database_id: String::new(),
        key_provider: String::new(),
    }
}
impl Database {
    pub fn status(profile: &Path) -> Result<Metadata> {
        Self::inspect(&profile.join("sessions"))
    }
    fn inspect(dir: &Path) -> Result<Metadata> {
        let meta = Self::meta(dir)?;
        let path = dir.join("tuka.db");
        if !db::regular(&path, false)? {
            if meta.is_some() {
                return Err(Error::Conflict);
            }
            for ext in ["-wal", "-shm", "-journal", ".migrating", ".pre-migration"] {
                if db::regular(&suffix(&path, ext), false)? {
                    return Err(Error::Conflict);
                }
            }
            return Ok(new_meta());
        }
        let mut header = [0u8; 16];
        fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut header))
            .map_err(|_| Error::Storage)?;
        let plain = &header == b"SQLite format 3\0";
        match meta {
            Some(m) if plain == (m.format == "plain") => Ok(m),
            None if plain => Ok(Credentials::new(None, "", "")?.metadata),
            _ => Err(Error::Conflict),
        }
    }
    pub fn recover(&self) -> Result<()> {
        let journal = self.dir.join("migration.json");
        if !db::regular(&journal, false)? {
            return Ok(());
        }
        let m: Migration = serde_json::from_slice(&fs::read(&journal).map_err(|_| Error::Storage)?)
            .map_err(|_| Error::Conflict)?;
        if !m.after.valid()
            || m.after.format == m.before.format
            || (!m.before.valid() && m.before != new_meta())
        {
            return Err(Error::Conflict);
        }
        let path = self.db();
        let tmp = suffix(&path, ".migrating");
        let bak = suffix(&path, ".pre-migration");
        match m.phase.as_str() {
            "committed" => {
                if Self::inspect(&self.dir)? != m.after {
                    return Err(Error::Conflict);
                }
                erase(&bak)?;
            }
            "preparing" | "exporting" | "checking" | "verified" | "switching" | "validating" => {
                if db::regular(&bak, false)? {
                    if m.before.format == "new"
                        || !matches!(m.phase.as_str(), "switching" | "validating")
                    {
                        return Err(Error::Conflict);
                    }
                    clean(&path)?;
                    fs::rename(&bak, &path).map_err(|_| Error::Storage)?;
                } else if m.before.format == "new" {
                    if db::regular(&path, false)? {
                        self.publish("encryption.json", &m.after)?;
                    }
                } else if !db::regular(&path, false)? {
                    return Err(Error::Conflict);
                }
                if m.before.format != "new" {
                    self.publish("encryption.json", &m.before)?;
                }
            }
            _ => return Err(Error::Conflict),
        }
        erase(&tmp)?;
        clean(&tmp)?;
        self.sync()?;
        erase(&journal)?;
        self.sync()
    }
    pub fn verify(&self, c: &Credentials) -> Result<()> {
        self.recover()?;
        let m = Self::inspect(&self.dir)?;
        if !m.accepts(c) {
            return Err(Error::Denied);
        }
        verify(&self.db(), &m, c.key.as_ref())
    }
    pub fn convert(&self, c: &Credentials, encrypt: bool) -> Result<()> {
        self.recover()?;
        let before = Self::inspect(&self.dir)?;
        let key = c.key.as_ref().ok_or(Error::Input)?;
        let (after, from, to) = if encrypt {
            if before.format != "plain" {
                return Err(Error::Conflict);
            }
            (c.target()?, None, Some(key))
        } else {
            if !before.accepts(c) {
                return Err(Error::Conflict);
            }
            (Credentials::new(None, "", "")?.metadata, Some(key), None)
        };
        self.switch(before, after, from, to)
    }
    pub(super) fn initialize(&self, c: &Credentials) -> Result<()> {
        let path = self.db();
        for ext in ["-wal", "-shm", "-journal", ".migrating", ".pre-migration"] {
            if db::regular(&suffix(&path, ext), false)? {
                return Err(Error::Conflict);
            }
        }
        self.switch(new_meta(), c.target()?, None, c.key.as_ref())
    }
}
impl Database {
    fn switch(
        &self,
        before: Metadata,
        after: Metadata,
        from: Option<&Key>,
        to: Option<&Key>,
    ) -> Result<()> {
        let path = self.db();
        let tmp = suffix(&path, ".migrating");
        let bak = suffix(&path, ".pre-migration");
        for p in [
            &bak,
            &tmp,
            &suffix(&tmp, "-wal"),
            &suffix(&tmp, "-shm"),
            &suffix(&tmp, "-journal"),
        ] {
            if db::regular(p, false)? {
                return Err(Error::Conflict);
            }
        }
        let fresh = before.format == "new";
        if !fresh {
            let mut size = 0u64;
            for file in [&path, &suffix(&path, "-wal")] {
                if db::regular(file, false)? {
                    size =
                        size.saturating_add(fs::metadata(file).map_err(|_| Error::Storage)?.len())
                }
            }
            if available(&self.dir)? < size.saturating_add(size / 2).saturating_add(128 << 20) {
                return Err(Error::Storage);
            }
            let source = db::connect(&path, from, false)?;
            check(&source, &before, from)?;
            let (busy, total, done): (i32, i32, i32) = source
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(database)?;
            if busy != 0 || total != done {
                return Err(Error::Conflict);
            }
            source.close().map_err(|_| Error::Storage)?;
        }
        let step = |phase: &str| {
            self.publish(
                "migration.json",
                &Migration {
                    phase: phase.into(),
                    before: before.clone(),
                    after: after.clone(),
                },
            )
        };
        step("preparing")?;
        let result = (|| {
            step("exporting")?;
            drop(db::private_file(&tmp, true)?);
            {
                let mut dest = db::connect(&tmp, to, false)?;
                if !fresh {
                    export(&path, from, &mut dest)?;
                }
                if to.is_some() {
                    dest.execute("CREATE TABLE tuka_encryption(version INTEGER PRIMARY KEY,database_id TEXT NOT NULL)",[]).map_err(database)?;
                    dest.execute(
                        "INSERT INTO tuka_encryption VALUES(1,?)",
                        [&after.database_id],
                    )
                    .map_err(database)?;
                } else {
                    dest.execute_batch("DROP TABLE IF EXISTS tuka_encryption")
                        .map_err(database)?;
                    if fresh {
                        dest.pragma_update(None, "user_version", 0)
                            .map_err(database)?;
                    }
                }
                dest.close().map_err(|_| Error::Storage)?;
            }
            step("checking")?;
            verify(&tmp, &after, to)?;
            if !fresh && fingerprint(&tmp, to)? != fingerprint(&path, from)? {
                return Err(Error::Conflict);
            }
            step("verified")?;
            clean(&tmp)?;
            step("switching")?;
            if !fresh {
                clean(&path)?;
                fs::rename(&path, &bak).map_err(|_| Error::Storage)?;
                self.sync()?;
            }
            fs::rename(&tmp, &path).map_err(|_| Error::Storage)?;
            self.sync()?;
            step("validating")?;
            verify(&path, &after, to)?;
            self.publish("encryption.json", &after)?;
            step("committed")
        })();
        self.recover()?;
        result
    }
}
fn check(conn: &Connection, m: &Metadata, key: Option<&Key>) -> Result<()> {
    if m.format == "sqlcipher4" {
        let id: String = conn
            .query_row(
                "SELECT database_id FROM tuka_encryption WHERE version=1",
                [],
                |r| r.get(0),
            )
            .map_err(database)?;
        if key.is_none() || id != m.database_id {
            return Err(Error::Conflict);
        }
    } else if key.is_some() {
        return Err(Error::Conflict);
    }
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(database)?;
    if integrity != "ok" {
        return Err(Error::Storage);
    }
    if key.is_some()
        && conn
            .prepare("PRAGMA cipher_integrity_check")
            .map_err(database)?
            .exists([])
            .map_err(database)?
    {
        return Err(Error::Storage);
    }
    Ok(())
}
fn verify(path: &Path, m: &Metadata, key: Option<&Key>) -> Result<()> {
    let conn = db::connect_mode(path, key, true, false)?;
    check(&conn, m, key)
}
fn export(path: &Path, key: Option<&Key>, dest: &mut Connection) -> Result<()> {
    let mut uri = url::Url::from_file_path(path).map_err(|_| Error::Input)?;
    uri.set_query(Some("mode=ro"));
    let literal = key.map(Key::literal);
    let secret = literal
        .as_ref()
        .map(|s| std::str::from_utf8(&s[..]).map_err(|_| Error::Storage))
        .transpose()?
        .unwrap_or("");
    dest.execute(
        "ATTACH DATABASE ? AS original KEY ?",
        params![uri.as_str(), secret],
    )
    .map_err(database)?;
    let tx = dest.transaction().map_err(database)?;
    tx.query_row("SELECT sqlcipher_export('main','original')", [], |_| Ok(()))
        .map_err(database)?;
    for name in ["user_version", "application_id"] {
        let n: i64 = tx
            .query_row(&format!("PRAGMA original.{name}"), [], |r| r.get(0))
            .map_err(database)?;
        tx.pragma_update(None, name, n).map_err(database)?;
    }
    tx.commit().map_err(database)?;
    dest.execute("DETACH DATABASE original", [])
        .map_err(database)?;
    Ok(())
}

// Compare typed cells without materializing whole transcripts, media or tables.
// The key identity is the sole intentional difference between the two files.
fn fingerprint(path: &Path, key: Option<&Key>) -> Result<[u8; 32]> {
    use rusqlite::types::ValueRef as V;
    let conn = db::connect_mode(path, key, true, false)?;
    let mut h = Sha256::new();
    let mut digest = |sql: &str| -> Result<()> {
        h.update((sql.len() as u64).to_le_bytes());
        h.update(sql);
        let mut stmt = conn.prepare(sql).map_err(database)?;
        let columns = stmt.column_count();
        let mut rows = stmt.query([]).map_err(database)?;
        let mut count = 0u64;
        while let Some(row) = rows.next().map_err(database)? {
            for i in 0..columns {
                match row.get_ref(i).map_err(database)? {
                    V::Null => h.update([0]),
                    V::Integer(n) => {
                        h.update([1]);
                        h.update(n.to_le_bytes())
                    }
                    V::Real(n) => {
                        h.update([2]);
                        h.update(n.to_le_bytes())
                    }
                    v @ (V::Text(b) | V::Blob(b)) => {
                        h.update([if matches!(v, V::Text(_)) { 3 } else { 4 }]);
                        h.update((b.len() as u64).to_le_bytes());
                        h.update(b)
                    }
                }
            }
            count += 1
        }
        h.update(count.to_le_bytes());
        Ok(())
    };
    for q in [
        "PRAGMA user_version",
        "PRAGMA application_id",
        "PRAGMA foreign_key_check",
        "SELECT type,name,tbl_name,sql FROM sqlite_schema WHERE tbl_name!='tuka_encryption' AND name NOT LIKE 'sqlite_stat%' ORDER BY type,name",
    ] {
        digest(q)?
    }
    let mut list=conn.prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name!='tuka_encryption' AND name NOT LIKE 'sqlite_stat%' ORDER BY name").map_err(database)?;
    for name in list
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(database)?
    {
        let table = name.map_err(database)?;
        let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        let mut fields = vec![];
        let mut order = vec![];
        let mut columns = conn
            .prepare("SELECT name,pk FROM pragma_table_info(?) ORDER BY cid")
            .map_err(database)?;
        for pair in columns
            .query_map([&table], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i32>(1)?))
            })
            .map_err(database)?
        {
            let (name, pk) = pair.map_err(database)?;
            fields.push(quote(&name));
            if pk > 0 {
                order.push(quote(&name))
            }
        }
        if order.is_empty() {
            order.clone_from(&fields)
        }
        digest(&format!(
            "SELECT {} FROM {} ORDER BY {}",
            fields.join(","),
            quote(&table),
            order.join(",")
        ))?;
    }
    Ok(h.finalize().into())
}

#[cfg(unix)]
fn available(dir: &Path) -> Result<u64> {
    let stat = rustix::fs::statvfs(dir).map_err(|_| Error::Storage)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}
#[cfg(windows)]
fn available(dir: &Path) -> Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    let path = dir.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let mut bytes = 0;
    // SAFETY: NUL-terminated path and valid output pointer, no retained buffers.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(Error::Storage);
    }
    Ok(bytes)
}
