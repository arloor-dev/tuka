//! Resolve a path once against a host-selected directory. All data I/O is
//! relative to directory handles. Never follow an intermediate or final link.
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions, Permissions},
};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

pub(crate) type Result<T> = std::result::Result<T, &'static str>;
pub(crate) type Digest32 = [u8; 32];
pub(crate) const MAX_TEXT: usize = 16 << 20;

pub(crate) fn digest(bytes: &[u8]) -> Digest32 {
    Sha256::digest(bytes).into()
}

#[derive(Clone, Eq, PartialEq, Hash)]
pub(crate) struct FileKey {
    pub root: usize,
    pub path: PathBuf,
}

pub(crate) struct Workspace {
    pub(crate) desktop: bool,
    roots: Vec<(PathBuf, Dir)>,
    denied: Vec<PathBuf>,
}

pub(crate) fn broad_root(path: &Path) -> bool {
    if path.parent().is_none()
        || [
            "/Users",
            "/home",
            "/Volumes",
            "/var",
            "/private",
            "/tmp",
            "/private/tmp",
        ]
        .iter()
        .any(|v| path == Path::new(v))
    {
        return true;
    }
    if path.file_name().and_then(OsStr::to_str).is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "appdata" | "library" | "users"
        )
    }) {
        return true;
    }
    ["HOME", "USERPROFILE"]
        .iter()
        .filter_map(std::env::var_os)
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .any(|home| home == path || home.starts_with(path))
}

pub(crate) fn protected(part: &OsStr) -> bool {
    let Some(name) = part.to_str() else {
        return true;
    };
    let lower = name.to_ascii_lowercase();
    let key = lower.trim_end_matches([' ', '.']);
    match key {
        ".env.example" | ".env.sample" | ".env.template" | "id_rsa.pub" | "id_ed25519.pub"
        | "id_ecdsa.pub" => false,
        "" | ".git" | ".svn" | ".hg" | ".env" | ".ssh" | ".gnupg" | ".aws" | ".gcp" | ".netrc"
        | ".npmrc" | "local.properties" => true,
        _ => {
            key.starts_with(".env.")
                || key.contains(['\0', '\\', ':'])
                || ["credentials", "id_rsa", "id_ed25519", "id_ecdsa"]
                    .iter()
                    .any(|prefix| {
                        key.strip_prefix(prefix)
                            .is_some_and(|s| s.is_empty() || s.starts_with(['.', '_', '-']))
                    })
        }
    }
}

pub(crate) fn regular(
    dir: &Dir,
    name: &OsStr,
    limit: usize,
) -> Result<(cap_std::fs::File, Permissions)> {
    let meta = dir.symlink_metadata(name).map_err(|_| "file unavailable")?;
    if !meta.is_file() || meta.len() > limit as u64 {
        return Err("expected a regular file within size limit");
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NONBLOCK);
    }
    let file = dir
        .open_with(name, &options)
        .map_err(|_| "cannot open file")?;
    let meta = file.metadata().map_err(|_| "cannot inspect file")?;
    if !meta.is_file() {
        return Err("not a regular file");
    }
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err("hard links are not permitted");
        }
    }
    Ok((file, meta.permissions()))
}

pub(crate) fn checked_file(
    dir: &Dir,
    name: &OsStr,
    limit: usize,
) -> Result<(Vec<u8>, Permissions)> {
    let (file, mode) = regular(dir, name, limit)?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read file")?;
    if bytes.len() > limit {
        return Err("file exceeds size limit");
    }
    Ok((bytes, mode))
}

pub(crate) fn descend(root: &Dir, path: &Path, create: bool) -> Result<Dir> {
    descend_mode(root, path, create, false)
}
fn descend_mode(root: &Dir, path: &Path, create: bool, desktop: bool) -> Result<Dir> {
    let mut dir = root.try_clone().map_err(|_| "directory unavailable")?;
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err("invalid directory");
        };
        if !desktop && protected(name) {
            return Err("protected directory");
        }
        if create
            && dir
                .symlink_metadata(name)
                .is_err_and(|e| e.kind() == ErrorKind::NotFound)
        {
            #[cfg(unix)]
            let created = {
                use cap_std::fs::{DirBuilder, DirBuilderExt};
                dir.create_dir_with(name, DirBuilder::new().mode(0o700))
            };
            #[cfg(not(unix))]
            let created = dir.create_dir(name);
            // Parallel writes can create a common parent. Still open it nofollow below.
            if created.is_err_and(|e| e.kind() != ErrorKind::AlreadyExists) {
                return Err("cannot create directory");
            }
        }
        dir = dir
            .open_dir_nofollow(name)
            .map_err(|_| "directory unavailable or symbolic link")?;
    }
    Ok(dir)
}

impl Workspace {
    /// Keep a private directory handle throughout creation, including
    /// the generated subdirectories. Never follow a redirected parent.
    pub(crate) fn private(base: &Path, child: &Path) -> Result<Self> {
        let path = base.canonicalize().map_err(|_| "invalid profile")?;
        let dir =
            Dir::open_ambient_dir(&path, ambient_authority()).map_err(|_| "profile unavailable")?;
        let handle = descend(&dir, child, true)?;
        Ok(Self {
            desktop: false,
            roots: vec![(path.join(child), handle)],
            denied: vec![],
        })
    }
    pub fn new(roots: &[PathBuf], denied: &[PathBuf]) -> Result<Self> {
        Self::bound(roots, denied, false)
    }
    /// Project browsing stays inside the chosen roots. The desktop can
    /// explicitly select its own home directory as a project.
    pub fn bound(roots: &[PathBuf], denied: &[PathBuf], desktop: bool) -> Result<Self> {
        let denied = denied
            .iter()
            .map(|p| p.canonicalize().map_err(|_| "invalid protected directory"))
            .collect::<Result<Vec<_>>>()?;
        let mut opened = vec![];
        for path in roots {
            let p = path.canonicalize().map_err(|_| "workspace unavailable")?;
            if !desktop && broad_root(&p) || denied.iter().any(|d| p.starts_with(d)) {
                return Err("workspace too broad or protected");
            }
            let dir = Dir::open_ambient_dir(&p, ambient_authority())
                .map_err(|_| "workspace unavailable")?;
            opened.push((p, dir));
        }
        if opened.is_empty() {
            return Err("workspace required");
        }
        Ok(Self {
            desktop: false,
            roots: opened,
            denied,
        })
    }
    /// A local agent has the same explicit absolute-path facility as the
    /// desktop file service. Never use this for a remote workspace preview.
    pub fn coding(roots: &[PathBuf], denied: &[PathBuf], desktop: bool) -> Result<Self> {
        let mut ws = Self::bound(roots, denied, desktop)?;
        if desktop {
            ws.desktop = true;
            #[cfg(unix)]
            let anchors = [PathBuf::from("/")];
            #[cfg(windows)]
            let anchors = (b'A'..=b'Z').map(|c| PathBuf::from(format!("{}:\\", c as char)));
            for anchor in anchors {
                if let Ok(dir) = Dir::open_ambient_dir(&anchor, ambient_authority()) {
                    ws.roots
                        .push((anchor.canonicalize().unwrap_or(anchor), dir));
                }
            }
        }
        Ok(ws)
    }
    fn canonical(&self, raw: &str) -> Result<PathBuf> {
        let path = if raw == "~" || raw.starts_with("~/") || cfg!(windows) && raw.starts_with("~\\")
        {
            std::env::home_dir()
                .ok_or("missing home directory")?
                .join(raw.get(2..).unwrap_or_default())
        } else {
            PathBuf::from(raw)
        };
        let absolute = path.is_absolute();
        let root = &self.roots[0].0;
        let mut full = if absolute {
            PathBuf::new()
        } else {
            root.clone()
        };
        for component in path.components() {
            match component {
                Component::CurDir => (),
                Component::ParentDir => {
                    full.pop();
                }
                other => full.push(other.as_os_str()),
            }
        }
        let mut ancestor = full.as_path();
        let base = loop {
            match ancestor.canonicalize() {
                Ok(v) => break v,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    if ancestor.symlink_metadata().is_ok() {
                        return Err("dangling path");
                    }
                    ancestor = ancestor.parent().ok_or("invalid path")?;
                }
                _ => return Err("cannot resolve path"),
            }
        };
        let canonical = base.join(full.strip_prefix(ancestor).map_err(|_| "invalid path")?);
        if !absolute && !canonical.starts_with(root) {
            return Err(
                "relative path escapes the working directory; use an explicit absolute path",
            );
        }
        Ok(canonical)
    }
    pub fn key(&self, raw: &str) -> Result<FileKey> {
        let owned;
        let path = if self.desktop {
            owned = self.canonical(raw)?;
            owned.as_path()
        } else {
            Path::new(raw)
        };
        let (root, relative) = if path.is_absolute() {
            self.roots
                .iter()
                .enumerate()
                .find_map(|(i, (r, _))| path.strip_prefix(r).ok().map(|p| (i, p)))
                .ok_or("path outside bound workspace")?
        } else {
            (0, path)
        };
        let mut clean = PathBuf::new();
        for component in relative.components() {
            match component {
                Component::Normal(s) if self.desktop || !protected(s) => clean.push(s),
                Component::CurDir => (),
                _ => return Err("protected or invalid path"),
            }
        }
        let key = FileKey { root, path: clean };
        if self
            .denied
            .iter()
            .any(|p| self.absolute(&key).starts_with(p))
        {
            return Err("protected path");
        }
        Ok(key)
    }
    pub fn absolute(&self, key: &FileKey) -> PathBuf {
        self.roots[key.root].0.join(&key.path)
    }
    pub fn directory(&self, key: &FileKey) -> Result<Dir> {
        descend_mode(&self.roots[key.root].1, &key.path, false, self.desktop)
    }
    /// The path must still resolve to the directory handle we authorized.
    /// This also rejects a renamed root substituted above the open handle.
    pub fn verify_directory(&self, key: &FileKey, authorized: &Dir) -> Result<()> {
        use cap_fs_ext::MetadataExt;
        let identity = |dir: &Dir| {
            dir.dir_metadata()
                .map(|m| (m.dev(), m.ino()))
                .map_err(|_| "directory unavailable")
        };
        let bound = identity(authorized)?;
        let path = self.absolute(key);
        if path.canonicalize().as_ref().ok() != Some(&path)
            || identity(&self.directory(key)?)? != bound
        {
            return Err("directory binding has changed");
        }
        let current = Dir::open_ambient_dir(&path, ambient_authority())
            .map_err(|_| "directory unavailable")?;
        if identity(&current)? != bound {
            return Err("directory binding has changed");
        }
        Ok(())
    }
    fn parent<'a>(&self, key: &'a FileKey, create: bool) -> Result<(Dir, &'a OsStr)> {
        let path = &key.path;
        let dir = descend_mode(
            &self.roots[key.root].1,
            path.parent().ok_or("missing file path")?,
            create,
            self.desktop,
        )?;
        Ok((dir, path.file_name().ok_or("missing file name")?))
    }
    pub fn read(&self, key: &FileKey, limit: usize) -> Result<Vec<u8>> {
        let (dir, name) = self.parent(key, false)?;
        Ok(checked_file(&dir, name, limit)?.0)
    }
    pub fn text(&self, key: &FileKey, limit: usize) -> Result<String> {
        let data = self.read(key, limit)?;
        if data.contains(&0) {
            return Err("not a UTF-8 text file");
        }
        String::from_utf8(data).map_err(|_| "not a UTF-8 text file")
    }
    /// Preflight without creating any directories. Even missing targets must
    /// have a valid, link-free parent chain as far as it already exists.
    pub fn exists(&self, key: &FileKey) -> Result<bool> {
        let mut dir = self.roots[key.root]
            .1
            .try_clone()
            .map_err(|_| "workspace unavailable")?;
        let mut components = key.path.iter().peekable();
        while let Some(name) = components.next() {
            match dir.symlink_metadata(name) {
                Ok(meta) if meta.is_file() && components.peek().is_none() => return Ok(true),
                Ok(meta) if meta.is_dir() && components.peek().is_some() => {
                    dir = dir
                        .open_dir_nofollow(name)
                        .map_err(|_| "directory unavailable")?;
                }
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
                _ => return Err("symbolic link or non-file target"),
            }
        }
        Err("empty path")
    }
    pub fn remove(&self, key: &FileKey, expected: Digest32) -> Result<tuka_runtime::FileChange> {
        let (dir, name) = self.parent(key, false)?;
        if digest(&checked_file(&dir, name, MAX_TEXT)?.0) != expected {
            return Err("file changed before deletion");
        }
        dir.remove_file(name).map_err(|_| "delete failed")?;
        Ok(tuka_runtime::FileChange {
            path: self.absolute(key).to_string_lossy().into_owned(),
            before: Some(expected),
            after: None,
        })
    }
    /// None means create only. Install a fresh sibling without opening the
    /// destination for writing and verify any expected preimage at rename.
    pub fn replace(
        &self,
        key: &FileKey,
        content: &[u8],
        expected: Option<Digest32>,
    ) -> Result<tuka_runtime::FileChange> {
        self.install(key, content, expected, MAX_TEXT)
    }
    pub(crate) fn install(
        &self,
        key: &FileKey,
        content: &[u8],
        expected: Option<Digest32>,
        limit: usize,
    ) -> Result<tuka_runtime::FileChange> {
        if content.len() > limit {
            return Err("file exceeds size limit");
        }
        let (dir, name) = self.parent(key, expected.is_none())?;
        let tmp = format!(".tuka-edit-{}", Uuid::new_v4());
        let mut options = OpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = dir
            .open_with(&tmp, &options)
            .map_err(|_| "cannot create staging file")?;
        let result = (|| {
            file.write_all(content).map_err(|_| "write failed")?;
            if let Some(hash) = expected {
                let (latest, mut mode) = checked_file(&dir, name, MAX_TEXT)?;
                if digest(&latest) != hash {
                    return Err("file changed before replacement");
                }
                #[cfg(unix)]
                {
                    use cap_std::fs::PermissionsExt;
                    mode.set_mode(mode.mode() & 0o777);
                }
                file.set_permissions(mode)
                    .map_err(|_| "cannot preserve file mode")?;
            }
            file.sync_all().map_err(|_| "cannot flush file")?;
            drop(file);
            if expected.is_none() {
                dir.hard_link(&tmp, &dir, name)
                    .map_err(|_| "file already exists or cannot be created")?;
            } else {
                dir.rename(&tmp, &dir, name)
                    .map_err(|_| "cannot replace file")?;
            }
            Ok(())
        })();
        if expected.is_none() || result.is_err() {
            let _ = dir.remove_file(&tmp);
        }
        result?;
        Ok(tuka_runtime::FileChange {
            path: self.absolute(key).to_string_lossy().into_owned(),
            before: expected,
            after: Some(digest(content)),
        })
    }
}
