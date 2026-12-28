//! Optional local export. Only a server-issued immutable version can be
//! published or restored. Original files are never overwritten, including
//! after an external edit. The application journal is authoritative.
use crate::fs::{FileKey, Workspace};
use std::path::{Path, PathBuf};
use tuka_runtime::{Error, Result};
use uuid::Uuid;

pub struct Exports {
    files: Workspace,
}
impl Exports {
    pub fn open(path: &Path, private: &Path, roots: &[PathBuf]) -> Result<Self> {
        let root = path.canonicalize().map_err(|_| Error::Config)?;
        for excluded in roots.iter().map(|p| p.as_path()).chain([private]) {
            let excluded = excluded.canonicalize().map_err(|_| Error::Config)?;
            if root.starts_with(&excluded) || excluded.starts_with(&root) {
                return Err(Error::Denied);
            }
        }
        let files = Workspace::new(&[root], &[]).map_err(|_| Error::Denied)?;
        Ok(Self { files })
    }
    fn version(&self, id: &str, file: &str, revision: i64) -> Result<FileKey> {
        let suffix = file
            .strip_prefix(&format!("implementation_plan-v{revision:04}-"))
            .and_then(|s| s.strip_suffix(".md"))
            .ok_or(Error::Input)?;
        for uuid in [id, suffix] {
            if Uuid::parse_str(uuid).map_err(|_| Error::Input)?.to_string() != uuid {
                return Err(Error::Input);
            }
        }
        self.files
            .key(&format!("{id}/{file}"))
            .map_err(|_| Error::Denied)
    }
    pub fn publish(&self, id: &str, file: &str, revision: i64, markdown: &str) -> Result<PathBuf> {
        let key = self.version(id, file, revision)?;
        if markdown.is_empty() || markdown.len() > 66560 {
            return Err(Error::Input);
        }
        self.files
            .replace(&key, markdown.as_bytes(), None)
            .map_err(|_| Error::Conflict)?;
        Ok(self.files.absolute(&key))
    }
    pub fn available(
        &self,
        id: &str,
        file: &str,
        revision: i64,
        markdown: &str,
    ) -> Option<PathBuf> {
        let key = self.version(id, file, revision).ok()?;
        let bytes = self.files.read(&key, 66560).ok()?;
        (bytes == markdown.as_bytes()).then(|| self.files.absolute(&key))
    }
}
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
pub struct Version {
    pub artifact_id: String,
    pub revision: i64,
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    pub file: String,
    pub sha256: String,
    #[serde(default)]
    pub header: usize,
    pub created: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

impl Exports {
    pub fn desktop(data: &Path, app: &str, user: &str) -> Result<Self> {
        let digest = format!("{:x}", Sha256::digest(format!("{app}\0{user}")));
        let dir = Path::new("artifacts").join("v1").join(&digest[..32]);
        Ok(Self {
            files: Workspace::private(data, &dir).map_err(|_| Error::Denied)?,
        })
    }
    pub fn floor(&self, id: &str) -> Result<i64> {
        if Uuid::parse_str(id).map_err(|_| Error::Input)?.to_string() != id {
            return Err(Error::Input);
        }
        let key = self.files.key(id).map_err(|_| Error::Denied)?;
        let Ok(dir) = self.files.directory(&key) else {
            if self.files.exists(&key) == Ok(false) {
                return Ok(-1);
            }
            return Err(Error::Denied);
        };
        let mut latest = -1;
        for entry in dir.entries().map_err(|_| Error::Storage)? {
            let name = entry.map_err(|_| Error::Storage)?.file_name();
            let Some(file) = name.to_str() else { continue };
            let Some(tail) = file.strip_prefix("implementation_plan-v") else {
                continue;
            };
            let (version, _) = tail.split_once('-').ok_or(Error::Conflict)?;
            let revision = version.parse::<u32>().map_err(|_| Error::Conflict)? as i64;
            self.version(id, file.strip_suffix(".json").unwrap_or(file), revision)?;
            latest = latest.max(revision);
        }
        Ok(latest)
    }
    fn sidecar(&self, v: &Version) -> Result<FileKey> {
        self.version(&v.artifact_id, &v.file, v.revision)?;
        self.files
            .key(&format!("{}/{}.json", v.artifact_id, v.file))
            .map_err(|_| Error::Denied)
    }
    pub fn path(&self, v: &Version) -> Result<PathBuf> {
        let key = self.version(&v.artifact_id, &v.file, v.revision)?;
        Ok(self.files.absolute(&key))
    }
    pub fn stage(&self, v: &Version, body: &str) -> Result<()> {
        if self
            .files
            .exists(&self.sidecar(v)?)
            .map_err(|_| Error::Denied)?
            || format!("{:x}", Sha256::digest(body)) != v.sha256
        {
            return Err(Error::Conflict);
        }
        self.publish(&v.artifact_id, &v.file, v.revision, body)?;
        Ok(())
    }
    pub fn commit(&self, v: &Version) -> Result<()> {
        let key = self.sidecar(v)?;
        if let Ok(bytes) = self.files.read(&key, 32768) {
            let existing: Version = serde_json::from_slice(&bytes).map_err(|_| Error::Conflict)?;
            return if &existing == v {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        if self.read(v)?.1 {
            return Err(Error::Conflict);
        }
        let bytes = serde_json::to_vec(v).map_err(|_| Error::Input)?;
        if bytes.len() > 32768 {
            return Err(Error::Input);
        }
        self.files
            .replace(&key, &bytes, None)
            .map_err(|_| Error::Storage)?;
        Ok(())
    }
    pub fn resolve(&self, path: &str) -> Result<Version> {
        let target = Path::new(path);
        let file = target
            .file_name()
            .and_then(|p| p.to_str())
            .ok_or(Error::Denied)?;
        let id = target
            .parent()
            .and_then(Path::file_name)
            .and_then(|p| p.to_str())
            .ok_or(Error::Denied)?;
        let key = self
            .files
            .key(&format!("{id}/{file}.json"))
            .map_err(|_| Error::Denied)?;
        if !target.is_absolute()
            || self.files.absolute(&key).as_os_str()
                != std::ffi::OsStr::new(&format!("{path}.json"))
        {
            return Err(Error::Denied);
        }
        let bytes = self.files.read(&key, 32768).map_err(|_| Error::Denied)?;
        let v: Version = serde_json::from_slice(&bytes).map_err(|_| Error::Conflict)?;
        if v.kind != "implementation_plan"
            || v.artifact_id != id
            || v.file != file
            || self.path(&v)? != target
        {
            return Err(Error::Denied);
        }
        Ok(v)
    }
    pub fn read(&self, v: &Version) -> Result<(String, bool)> {
        let key = self.version(&v.artifact_id, &v.file, v.revision)?;
        let bytes = self.files.read(&key, 66560).map_err(|_| Error::Storage)?;
        let changed = format!("{:x}", Sha256::digest(&bytes)) != v.sha256;
        let start = if changed { 0 } else { v.header };
        let text = std::str::from_utf8(bytes.get(start..).ok_or(Error::Storage)?)
            .map_err(|_| Error::Storage)?;
        Ok((text.into(), changed))
    }
}
