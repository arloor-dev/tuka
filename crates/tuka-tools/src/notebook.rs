//! File operations for the local Markdown memory service. Keep the directory
//! lease for the life of the daemon. A pending journal is replayed before any
//! read or mutation. MEMORY.md is a derived view, never an input to the model.
use crate::fs::{checked_file, descend};
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::File,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};
use tuka_runtime::{Error, Result};
use uuid::Uuid;

const LIMIT: usize = 32 << 10;
const TX: &str = "transaction.json";
const INDEX: &str = "MEMORY.md";

pub struct Directory {
    profile: PathBuf,
    lease: Mutex<Option<Lease>>,
}
struct Lease {
    _lock: File,
    root: Dir,
}
pub struct Notebook<'a> {
    _guard: MutexGuard<'a, Option<Lease>>,
    root: Dir,
    notes: Dir,
    state: Dir,
}
#[derive(Serialize, Deserialize)]
struct Transaction {
    files: BTreeMap<String, Option<String>>,
}

pub fn valid_path(path: &str) -> bool {
    path.len() <= 200
        && path.strip_prefix("notes/").is_some_and(|n| {
            n.ends_with(".md")
                && !n.starts_with('.')
                && !n.contains(['/', '\\', '\0', '\n', '\r', ':'])
        })
}
fn hash(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
fn file_options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    opts.write(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(nix::libc::O_NONBLOCK);
    }
    opts
}
fn exists(dir: &Dir, name: &str) -> Result<bool> {
    match dir.symlink_metadata(name) {
        Ok(m) if m.is_file() => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        _ => Err(Error::Denied),
    }
}
fn flush(_dir: &Dir) -> Result<()> {
    #[cfg(unix)]
    _dir.open(".")
        .and_then(|d| d.sync_all())
        .map_err(|_| Error::Storage)?;
    Ok(())
}
fn replace(dir: &Dir, name: &str, data: &[u8]) -> Result<()> {
    exists(dir, name)?;
    let tmp = format!(".tmp-{}", Uuid::new_v4());
    let mut f = dir
        .open_with(&tmp, file_options().create_new(true))
        .map_err(|_| Error::Storage)?;
    let result = (|| {
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        dir.rename(&tmp, dir, name)
    })();
    if result.is_err() {
        let _ = dir.remove_file(&tmp);
        return Err(Error::Storage);
    }
    flush(dir)
}

impl Directory {
    pub fn new(profile: &Path) -> Self {
        Self {
            profile: profile.into(),
            lease: Mutex::new(None),
        }
    }

    pub fn enable(&self) -> Result<()> {
        let mut lease = self.lease.lock().map_err(|_| Error::Storage)?;
        if lease.is_some() {
            return Ok(());
        }
        let base =
            Dir::open_ambient_dir(&self.profile, ambient_authority()).map_err(|_| Error::Denied)?;
        let root = descend(&base, Path::new("sessions/memory"), true).map_err(|_| Error::Denied)?;
        exists(&root, ".lock")?;
        let lock = root
            .open_with(".lock", file_options().read(true).create(true))
            .map_err(|_| Error::Storage)?
            .into_std();
        let meta = lock.metadata().map_err(|_| Error::Storage)?;
        if !meta.is_file() {
            return Err(Error::Denied);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return Err(Error::Denied);
            }
        }
        lock.try_lock().map_err(|_| Error::Conflict)?;
        *lease = Some(Lease { _lock: lock, root });
        Ok(())
    }
    pub fn user(&self, app: &str, user: &str) -> Result<Notebook<'_>> {
        if app.is_empty() || user.is_empty() || user.starts_with("feishu:") {
            return Err(Error::Denied);
        }
        let guard = self.lease.lock().map_err(|_| Error::Storage)?;
        let dir = &guard.as_ref().ok_or(Error::Denied)?.root;
        let root = descend(dir, &PathBuf::from(hash(app)).join(hash(user)), true)
            .map_err(|_| Error::Denied)?;
        let notes = descend(&root, Path::new("notes"), true).map_err(|_| Error::Denied)?;
        let state = descend(&root, Path::new(".state"), true).map_err(|_| Error::Denied)?;
        let book = Notebook {
            root,
            notes,
            state,
            _guard: guard,
        };
        book.replay()?;
        Ok(book)
    }
}
impl Notebook<'_> {
    fn replay(&self) -> Result<()> {
        if !exists(&self.state, TX)? {
            return Ok(());
        }
        let (data, _) =
            checked_file(&self.state, OsStr::new(TX), 64 << 20).map_err(|_| Error::Storage)?;
        let tx: Transaction = serde_json::from_slice(&data).map_err(|_| Error::Storage)?;
        for (path, body) in &tx.files {
            if !valid_path(path) || body.as_ref().is_some_and(|v| v.len() > LIMIT) {
                return Err(Error::Denied);
            }
            exists(&self.notes, &path[6..])?;
        }
        for (path, body) in tx.files {
            let name = &path[6..];
            if let Some(text) = body {
                replace(&self.notes, name, text.as_bytes())?;
            } else if exists(&self.notes, name)? {
                self.notes.remove_file(name).map_err(|_| Error::Storage)?;
                flush(&self.notes)?;
            }
        }
        Ok(())
    }
    pub fn files(&self) -> Result<BTreeMap<String, String>> {
        let mut result = BTreeMap::new();
        for entry in self.notes.entries().map_err(|_| Error::Storage)? {
            let entry = entry.map_err(|_| Error::Storage)?;
            let name = entry.file_name().into_string().map_err(|_| Error::Denied)?;
            if name.starts_with(".tmp-")
                || matches!(
                    name.to_ascii_lowercase().as_str(),
                    ".ds_store" | "thumbs.db" | "desktop.ini"
                ) && entry.file_type().is_ok_and(|m| !m.is_dir())
            {
                continue;
            }
            let path = format!("notes/{name}");
            if !valid_path(&path) {
                return Err(Error::Denied);
            }
            let (data, _) =
                checked_file(&self.notes, OsStr::new(&name), LIMIT).map_err(|_| Error::Storage)?;
            result.insert(path, String::from_utf8(data).map_err(|_| Error::Input)?);
        }
        Ok(result)
    }
    pub fn index(&self, index: &str) -> Result<()> {
        let matches = exists(&self.root, INDEX)?
            && checked_file(&self.root, OsStr::new(INDEX), index.len())
                .is_ok_and(|v| v.0 == index.as_bytes());
        if !matches {
            replace(&self.root, INDEX, index.as_bytes())?;
        }
        if exists(&self.state, TX)? {
            self.state.remove_file(TX).map_err(|_| Error::Storage)?;
            flush(&self.state)?;
        }
        Ok(())
    }
    pub fn commit(&self, path: &str, body: Option<String>, index: &str) -> Result<()> {
        if !valid_path(path) || exists(&self.state, TX)? {
            return Err(Error::Conflict);
        }
        if body.as_ref().is_some_and(|v| v.len() > LIMIT) {
            return Err(Error::OutputLimit);
        }
        let tx = Transaction {
            files: BTreeMap::from([(path.into(), body)]),
        };
        replace(
            &self.state,
            TX,
            &serde_json::to_vec(&tx).map_err(|_| Error::Storage)?,
        )?;
        self.replay()?;
        self.index(index)
    }
}
