//! Read-only workspace services for the host. Resolve project selections
//! against the same directory handles and path rules as the file tools.
use crate::{
    CommandGrant,
    fs::{self, Workspace},
    skills::Sources,
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tuka_runtime::{Error, Result};

const MAX_VISITED: usize = 6000;
const SKIP: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".turbo",
    ".cache",
    "vendor",
    ".venv",
    "venv",
    "__pycache__",
    ".idea",
    ".gradle",
];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct File {
    root: PathBuf,
    root_name: String,
    rel_path: String,
    full_path: PathBuf,
    name: String,
    is_markdown: bool,
}

impl Sources {
    fn workspace(&self) -> Result<Workspace> {
        if self
            .roots
            .iter()
            .any(|r| r.canonicalize().as_ref().ok() != Some(r))
        {
            return Err(Error::Denied);
        }
        Workspace::bound(&self.roots, &self.denied, self.desktop).map_err(|_| Error::Denied)
    }

    /// Narrow the instance roots. Project configuration is not a new grant.
    /// Validate stored bindings again before any filesystem operation.
    pub fn project(&self, roots: &[PathBuf]) -> Result<Self> {
        if !(1..=32).contains(&roots.len()) {
            return Err(Error::Input);
        }
        if self.desktop {
            return self.desktop_project(roots, false);
        }
        let ws = self.workspace()?;
        let mut selected = Vec::new();
        for root in roots {
            if !root.is_absolute() || fs::broad_root(root) {
                return Err(Error::Denied);
            }
            let key = ws
                .key(root.to_str().ok_or(Error::Input)?)
                .map_err(|_| Error::Denied)?;
            ws.directory(&key).map_err(|_| Error::Denied)?;
            let path = ws.absolute(&key);
            if path.canonicalize().as_ref().ok() != Some(&path) {
                return Err(Error::Denied);
            }
            if !selected.contains(&path) {
                selected.push(path)
            }
        }
        Ok(Self {
            roots: selected,
            ..self.clone()
        })
    }

    /// A relative grant is relative to the *original* working directory.
    pub fn grants(
        &self,
        original: &Sources,
        commands: &[CommandGrant],
    ) -> Result<Vec<CommandGrant>> {
        if commands.is_empty() {
            return Ok(vec![]);
        }
        let outer = original.workspace()?;
        let inner = self.workspace()?;
        let mut grants = Vec::new();
        for c in commands {
            let key = outer.key(&c.directory).map_err(|_| Error::Denied)?;
            let path = outer.absolute(&key);
            let absolute = path.to_str().ok_or(Error::Input)?;
            if inner.key(absolute).is_ok() {
                grants.push(CommandGrant {
                    directory: absolute.into(),
                    ..c.clone()
                })
            }
        }
        Ok(grants)
    }

    pub fn file(&self, name: &str) -> Result<(PathBuf, Vec<u8>)> {
        let ws = self.workspace()?;
        let key = ws.key(name).map_err(|_| Error::Denied)?;
        if key.path.as_os_str().is_empty() {
            return Err(Error::Input);
        }
        let path = ws.absolute(&key);
        let data = ws.read(&key, 50 << 20).map_err(|_| Error::Denied)?;
        Ok((path, data))
    }

    pub fn files(&self, query: &str, markdown: bool, limit: usize) -> Result<Vec<File>> {
        if query.len() > 4096 {
            return Err(Error::Input);
        }
        let query = query.trim().to_lowercase();
        let ws = self.workspace()?;
        let mut files = Vec::new();
        let mut seen = HashSet::new();
        let mut visited = 0;
        let deadline = Instant::now() + Duration::from_secs(8);
        for root in &self.roots {
            let root_name = root
                .file_name()
                .and_then(|p| p.to_str())
                .ok_or(Error::Input)?;
            let mut dirs = vec![root.clone()];
            while let Some(path) = dirs.pop() {
                if visited >= MAX_VISITED || Instant::now() >= deadline {
                    break;
                }
                let Ok(key) = ws.key(path.to_str().ok_or(Error::Input)?) else {
                    continue;
                };
                let Ok(dir) = ws.directory(&key) else {
                    continue;
                };
                let Ok(entries) = dir.entries() else { continue };
                let mut nested = Vec::new();
                for item in entries.take(MAX_VISITED - visited) {
                    visited += 1;
                    let Ok(item) = item else { continue };
                    let name = item.file_name();
                    if fs::protected(&name) {
                        continue;
                    }
                    let Some(name) = name.to_str().filter(|s| !s.chars().any(char::is_control))
                    else {
                        continue;
                    };
                    let file = path.join(name);
                    if ws.key(file.to_str().ok_or(Error::Input)?).is_err() {
                        continue;
                    }
                    let Ok(meta) = dir.symlink_metadata(name) else {
                        continue;
                    };
                    if meta.is_dir() {
                        if !SKIP.contains(&name) {
                            nested.push(file)
                        }
                        continue;
                    }
                    if !meta.is_file() {
                        continue;
                    }
                    #[cfg(unix)]
                    {
                        use cap_std::fs::MetadataExt;
                        if meta.nlink() != 1 {
                            continue;
                        }
                    }
                    let is_markdown =
                        file.extension()
                            .and_then(|v| v.to_str())
                            .is_some_and(|ext| {
                                matches!(
                                    ext.to_ascii_lowercase().as_str(),
                                    "md" | "markdown" | "mdx"
                                )
                            });
                    if markdown && !is_markdown {
                        continue;
                    }
                    let rel_path = file
                        .strip_prefix(root)
                        .map_err(|_| Error::Denied)?
                        .to_string_lossy()
                        .replace(std::path::MAIN_SEPARATOR, "/");
                    if !query.is_empty()
                        && !format!("{root_name}/{rel_path}")
                            .to_lowercase()
                            .contains(&query)
                    {
                        continue;
                    }
                    if seen.insert(file.clone()) {
                        files.push(File {
                            root: root.clone(),
                            root_name: root_name.into(),
                            name: name.into(),
                            rel_path,
                            full_path: file,
                            is_markdown,
                        })
                    }
                }
                nested.sort_unstable_by(|a, b| b.cmp(a));
                dirs.extend(nested);
            }
        }
        files.sort_by_cached_key(|f| {
            (
                !query.is_empty() && !f.name.to_lowercase().contains(&query),
                !f.is_markdown,
                f.rel_path.len(),
                f.rel_path.clone(),
            )
        });
        files.truncate(if limit == 0 { 60 } else { limit.min(200) });
        Ok(files)
    }

    pub fn directories(&self, raw: &str, cursor: &str, limit: usize) -> Result<Value> {
        if self.desktop {
            return self.browse(raw, cursor, limit);
        }
        let ws = self.workspace()?;
        let key = ws.key(raw).map_err(|_| Error::Denied)?;
        let dir = ws.directory(&key).map_err(|_| Error::Denied)?;
        let current = ws.absolute(&key);
        let root = &self.roots[key.root];
        let mut crumbs = Vec::new();
        let mut path = root.clone();
        let item = |p: &Path| json!({"name":p.file_name().and_then(|s|s.to_str()),"path":p,"selectable":true});
        crumbs.push(item(&path));
        for c in &key.path {
            path.push(c);
            crumbs.push(item(&path))
        }
        let mut children = Vec::new();
        for (n, e) in dir.entries().map_err(|_| Error::Denied)?.enumerate() {
            if n >= 50000 {
                return Err(Error::OutputLimit);
            }
            let Ok(e) = e else { continue };
            let name = e.file_name();
            if fs::protected(&name) || !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let child = current.join(name);
            if child
                .to_str()
                .is_some_and(|p| !p.chars().any(char::is_control) && ws.key(p).is_ok())
            {
                children.push(child)
            }
        }
        children.sort_unstable();
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(&current, &children)).map_err(|_| Error::Input)?)
        );
        let start = if cursor.is_empty() {
            0
        } else {
            let (stamp, offset) = cursor.split_once('.').ok_or(Error::Input)?;
            if digest != stamp {
                return Err(Error::Conflict);
            }
            offset
                .parse::<usize>()
                .ok()
                .filter(|n| *n < children.len())
                .ok_or(Error::Input)?
        };
        let end = children
            .len()
            .min(start + if limit == 0 { 100 } else { limit.min(500) });
        let next = if end < children.len() {
            format!("{digest}.{end}")
        } else {
            String::new()
        };
        let page = children[start..end]
            .iter()
            .map(|p| item(p))
            .collect::<Vec<_>>();
        let platform = if cfg!(target_os = "macos") {
            "darwin"
        } else {
            std::env::consts::OS
        };
        let parent = if &current == root {
            Path::new("")
        } else {
            current.parent().ok_or(Error::Input)?
        };
        Ok(
            json!({"platform":platform,"fallback":false,"current":current,"parent":parent,"roots":self.roots,
            "home":self.roots[0],"entries":page,"breadcrumbs":crumbs,"nextCursor":next}),
        )
    }
}
mod desktop;
pub use desktop::ReferenceKind;
