use super::*;

fn sensitive(path: &Path) -> bool {
    path.iter().any(|p| {
        p.to_str().is_some_and(|v| {
            matches!(
                v.to_ascii_lowercase().as_str(),
                ".ssh"
                    | ".gnupg"
                    | ".aws"
                    | ".azure"
                    | ".kube"
                    | ".docker"
                    | ".password-store"
                    | "keychains"
                    | ".pki"
                    | ".gcloud"
            )
        })
    })
}
impl Sources {
    /// Reopen the roots bound at submission. A removable volume may have
    /// disappeared since then, but it is never replaced by another project.
    pub fn bound_project(&self, roots: &[PathBuf]) -> Result<Self> {
        if self.desktop {
            self.desktop_project(roots, true)
        } else {
            self.project(roots)
        }
    }
    pub(super) fn desktop_project(&self, roots: &[PathBuf], allow_missing: bool) -> Result<Self> {
        if !(1..=32).contains(&roots.len()) {
            return Err(Error::Input);
        }
        let mut selected = vec![];
        for raw in roots {
            let raw = Path::new(raw.to_str().ok_or(Error::Input)?.trim());
            if !raw.is_absolute() {
                return Err(Error::Input);
            }
            let root = match raw.canonicalize() {
                Ok(path) => path,
                Err(e) if allow_missing && e.kind() == std::io::ErrorKind::NotFound => continue,
                _ => return Err(Error::Input),
            };
            if !root.is_dir() {
                return Err(Error::Input);
            }
            if self.denied.iter().any(|d| root.starts_with(d)) {
                return Err(Error::Denied);
            }
            if !selected.contains(&root) {
                selected.push(root)
            }
        }
        if selected.is_empty() {
            return Err(Error::Input);
        }
        Ok(Self {
            roots: selected,
            ..self.clone()
        })
    }
    pub fn browse_root(&self, path: &Path) -> Result<PathBuf> {
        fn network(path: &Path) -> bool {
            let value = path.to_string_lossy();
            value.starts_with("//") || value.starts_with(r"\\") && !value.starts_with(r"\\?\")
        }
        if !path.is_absolute() || network(path) {
            return Err(Error::Denied);
        }
        let path = path.canonicalize().map_err(|_| Error::Input)?;
        if network(&path) || sensitive(&path) || self.denied.iter().any(|d| path.starts_with(d)) {
            return Err(Error::Denied);
        }
        if !path.is_dir() {
            return Err(Error::Input);
        }
        Ok(path)
    }
    pub(super) fn browse(&self, raw: &str, cursor: &str, limit: usize) -> Result<Value> {
        let mut home = self.home.clone().ok_or(Error::Config)?;
        let fallback = raw.is_empty() && self.browse_root(&home).is_err();
        if fallback {
            home = self.roots.first().ok_or(Error::Config)?.clone()
        }
        let current = self.browse_root(if raw.is_empty() {
            &home
        } else {
            Path::new(raw)
        })?;
        let parent = current.parent().unwrap_or(&current);
        let mut crumbs = current
            .ancestors()
            .filter_map(|p| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .map(|name| json!({"name":name,"path":p,"selectable":true}))
            })
            .collect::<Vec<_>>();
        crumbs.reverse();
        #[cfg(windows)]
        let roots = (b'A'..=b'Z')
            .map(|letter| PathBuf::from(format!("{}:\\", letter as char)))
            .filter(|p| p.is_dir())
            .collect::<Vec<_>>();
        #[cfg(not(windows))]
        let roots = ["/"];
        let modified = current
            .metadata()
            .and_then(|m| m.modified())
            .map_err(|_| Error::Storage)?
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let prefix = format!(
            "{:x}-",
            Sha256::digest(format!("{}:{modified}", current.display()))
        );
        let offset = if cursor.is_empty() {
            0
        } else {
            cursor
                .strip_prefix(&prefix)
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|n| *n <= 1_000_000)
                .ok_or(Error::Input)?
        };
        let limit = if limit == 0 { 100 } else { limit.min(200) };
        let mut children = vec![];
        let mut scanned = offset;
        for entry in std::fs::read_dir(&current)
            .map_err(|_| Error::Denied)?
            .skip(offset)
            .take(4096)
        {
            scanned += 1;
            let entry = entry.map_err(|_| Error::Storage)?;
            if !entry
                .file_type()
                .is_ok_and(|t| t.is_dir() || t.is_symlink())
            {
                continue;
            }
            if let Ok(path) = self.browse_root(&entry.path())
                && let Ok(name) = entry.file_name().into_string()
            {
                children.push((name, path))
            }
            if children.len() == limit {
                break;
            }
        }
        let cursor = if children.len() == limit || scanned == offset + 4096 {
            format!("{prefix}{scanned}")
        } else {
            String::new()
        };
        children.sort_unstable();
        let rows = children
            .iter()
            .map(|(name, path)| json!({"name":name,"path":path,"selectable":true}))
            .collect::<Vec<_>>();
        let platform = if cfg!(target_os = "macos") {
            "darwin"
        } else {
            std::env::consts::OS
        };
        Ok(
            json!({"platform":platform,"home":home,"fallback":fallback,"breadcrumbs":crumbs,"current":current,"parent":parent,"roots":roots,"entries":rows,"nextCursor":cursor}),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReferenceKind {
    Image,
    Pdf,
    Markdown,
    Text,
}

impl ReferenceKind {
    pub fn for_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" => Some(Self::Image),
            "pdf" => Some(Self::Pdf),
            "md" | "markdown" | "mdx" => Some(Self::Markdown),
            "txt" | "csv" | "tsv" => Some(Self::Text),
            _ => None,
        }
    }
}

impl Sources {
    /// Only for an exact destination already authorized by the session. Do not
    /// turn the destination's parent into a new project or a tool grant.
    pub fn referenced_file(&self, raw: &str) -> Result<(PathBuf, Vec<u8>)> {
        use std::path::Component;
        let path = if let Some(rest) = raw.strip_prefix("~/") {
            let rest = Path::new(rest);
            if rest.has_root() || !matches!(rest.components().next(), Some(Component::Normal(_))) {
                return Err(Error::Denied);
            }
            self.home.as_ref().ok_or(Error::Denied)?.join(rest)
        } else {
            PathBuf::from(raw)
        };
        if !self.desktop
            || !path.is_absolute()
            || raw.starts_with("//")
            || raw.starts_with(r"\\")
            || raw.chars().any(char::is_control)
            || sensitive(&path)
            || path.components().any(|part| match part {
                Component::Normal(name) => {
                    fs::protected(name) || name.to_string_lossy().ends_with([' ', '.'])
                }
                Component::ParentDir => true,
                #[cfg(windows)]
                Component::Prefix(p) => !matches!(
                    p.kind(),
                    std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
                ),
                _ => false,
            })
        {
            return Err(Error::Denied);
        }
        let kind = ReferenceKind::for_path(&path).ok_or(Error::Denied)?;
        // Walk every component without following links. Only the system-owned
        // macOS /tmp and /var aliases may be resolved before the walk.
        let anchor = path.ancestors().last().ok_or(Error::Denied)?;
        #[cfg(target_os = "macos")]
        let anchor = [Path::new("/tmp"), Path::new("/var")]
            .into_iter()
            .find(|p| path.starts_with(p))
            .unwrap_or(anchor);
        let ws = Workspace::bound(&[anchor.to_owned()], &self.denied, true)
            .map_err(|_| Error::Denied)?;
        let relative = path
            .strip_prefix(anchor)
            .ok()
            .and_then(Path::to_str)
            .ok_or(Error::Denied)?;
        let key = ws.key(relative).map_err(|_| Error::Denied)?;
        // Denied locations are canonical. Recheck filesystem aliases (notably
        // case-insensitive volumes), but still open the original path no-follow.
        if !ws.exists(&key).map_err(|_| Error::Denied)? {
            return Err(Error::Denied);
        }
        let canonical = path.canonicalize().map_err(|_| Error::Denied)?;
        if sensitive(&canonical) || self.denied.iter().any(|dir| canonical.starts_with(dir)) {
            return Err(Error::Denied);
        }
        let bytes = ws.read(&key, 50 << 20).map_err(|_| Error::Denied)?;
        let valid = match kind {
            ReferenceKind::Image => {
                crate::attachments::image_header(&bytes).is_some_and(|(mime, _, _)| {
                    matches!(
                        mime,
                        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                    )
                })
            }
            ReferenceKind::Pdf => bytes.starts_with(b"%PDF-"),
            ReferenceKind::Text | ReferenceKind::Markdown => {
                !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok()
            }
        };
        if !valid {
            return Err(Error::Denied);
        }
        Ok((path, bytes))
    }

    pub fn preview_file(&self, raw: &str, external_markdown: bool) -> Result<(PathBuf, Vec<u8>)> {
        let file = if raw
            .get(..7)
            .is_some_and(|s| s.eq_ignore_ascii_case("file://"))
        {
            reqwest::Url::parse(raw)
                .ok()
                .and_then(|url| url.to_file_path().ok())
                .ok_or(Error::Input)?
        } else {
            PathBuf::from(raw.trim())
        };
        if file.as_os_str().is_empty() {
            return Err(Error::Input);
        }
        let raw = file.to_str().ok_or(Error::Input)?;
        if let Ok(data) = self.file(raw) {
            return Ok(data);
        }
        if file.is_relative() {
            for root in self.roots.iter().skip(1) {
                if let Some(path) = root.join(&file).to_str()
                    && let Ok(data) = self.file(path)
                {
                    return Ok(data);
                }
            }
        }
        let permitted = |p: &Path| {
            let raw = p.as_os_str().to_string_lossy();
            p.is_absolute()
                && !raw.starts_with("//")
                && !raw.starts_with(r"\\")
                && !sensitive(p)
                && ReferenceKind::for_path(p) == Some(ReferenceKind::Markdown)
                && !self.denied.iter().any(|dir| p.starts_with(dir))
        };
        if !self.desktop || !external_markdown || !permitted(&file) {
            return Err(Error::Denied);
        }
        let path = file.canonicalize().map_err(|_| Error::Input)?;
        if !permitted(&path) {
            return Err(Error::Denied);
        }
        let parent = path.parent().ok_or(Error::Input)?;
        let ws = Workspace::bound(&[parent.to_owned()], &self.denied, true)
            .map_err(|_| Error::Denied)?;
        let key = ws
            .key(path.to_str().ok_or(Error::Input)?)
            .map_err(|_| Error::Denied)?;
        let bytes = ws.read(&key, 50 << 20).map_err(|_| Error::Denied)?;
        Ok((path, bytes))
    }
}
