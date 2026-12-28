//! Run local Git against a private HEAD/index snapshot. Never include the
//! source repository's config, hooks, executable filters or remotes. Share
//! only the object directory, and never fetch missing objects.
use super::*;
use crate::fs::{checked_file, descend, regular};
use cap_fs_ext::DirExt;
use cap_std::{ambient_authority, fs::Dir};
use std::{ffi::OsStr, fs, io::ErrorKind, process::Stdio};
use tempfile::TempDir;
use tokio::{io::AsyncReadExt, process::Command};

pub(super) struct Repo {
    snapshot: TempDir,
    pub root: PathBuf,
    objects: PathBuf,
    pub head: Option<String>,
    pub branch: String,
    pub unborn: bool,
    pub upstream: Option<String>,
}
fn metadata(dir: &Dir, path: &str, max: usize) -> Result<Option<Vec<u8>>> {
    let p = Path::new(path);
    if p.components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(Error::Denied);
    }
    let parent = descend(dir, p.parent().ok_or(Error::Denied)?, false);
    let Ok(dir) = parent else { return Ok(None) };
    let name = p.file_name().ok_or(Error::Denied)?;
    if dir
        .symlink_metadata(name)
        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    {
        return Ok(None);
    }
    checked_file(&dir, name, max)
        .map(|(data, _)| Some(data))
        .map_err(|_| Error::Denied)
}
fn oid(raw: &str) -> Result<String> {
    if !matches!(raw.len(), 40 | 64) || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Unsupported);
    }
    Ok(raw.to_owned())
}
fn ref_value(dir: &Dir, name: &str) -> Result<Option<String>> {
    if !name.starts_with("refs/")
        || name.contains(['\\', ':', '\0', '\n', '\r'])
        || name.split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return Err(Error::Denied);
    }
    if let Some(bytes) = metadata(dir, name, 1024)? {
        return oid(std::str::from_utf8(&bytes)
            .map_err(|_| Error::Protocol)?
            .trim())
        .map(Some);
    }
    if let Some(bytes) = metadata(dir, "packed-refs", 16 << 20)? {
        for line in bytes.split(|b| *b == b'\n') {
            if let Ok(line) = std::str::from_utf8(line)
                && let Some((hash, reference)) = line.split_once(' ')
                && reference == name
            {
                return oid(hash).map(Some);
            }
        }
    }
    Ok(None)
}
fn upstream(dir: &Dir, branch: &str) -> Option<String> {
    // Read only the two local tracking keys. No config includes, URLs or
    // remote commands are processed.
    let bytes = metadata(dir, "config", 256 << 10).ok()??;
    let title = format!("[branch \"{branch}\"]");
    let mut active = false;
    let (mut merge, mut remote) = (None, None);
    for line in std::str::from_utf8(&bytes).ok()?.lines().map(str::trim) {
        if line.starts_with('[') {
            active = line == title;
            continue;
        }
        if active && let Some((key, value)) = line.split_once('=') {
            match key.trim() {
                "remote" => remote = Some(value.trim()),
                "merge" => merge = Some(value.trim()),
                _ => (),
            }
        }
    }
    let reference = if remote? == "." {
        merge?.to_owned()
    } else {
        format!(
            "refs/remotes/{}/{}",
            remote?,
            merge?.strip_prefix("refs/heads/")?
        )
    };
    ref_value(dir, &reference).ok()?
}

// gitdir pointers may only refer to metadata for this checkout. Validate
// the reverse link instead of trusting a path found in an arbitrary file.
fn git_dirs(src: &Dir, root: &Path, linked: bool) -> Result<(Dir, PathBuf)> {
    if let Ok(git) = src.open_dir_nofollow(".git") {
        return Ok((git, root.join(".git")));
    }
    if !linked {
        return Err(Error::Unsupported);
    }
    let target = metadata(src, ".git", 16384)?.ok_or(Error::Denied)?;
    let target = std::str::from_utf8(&target)
        .map_err(|_| Error::Denied)?
        .trim()
        .strip_prefix("gitdir: ")
        .ok_or(Error::Denied)?;
    let path = root
        .join(target)
        .canonicalize()
        .map_err(|_| Error::Denied)?;
    let git = Dir::open_ambient_dir(&path, ambient_authority()).map_err(|_| Error::Denied)?;
    if let Some(pointer) = metadata(&git, "gitdir", 16384)? {
        let back = std::str::from_utf8(&pointer)
            .map_err(|_| Error::Denied)?
            .trim();
        if path.join(back).canonicalize().ok() != Some(root.join(".git")) {
            return Err(Error::Denied);
        }
        let common = metadata(&git, "commondir", 16384)?.ok_or(Error::Denied)?;
        let common = path
            .join(
                std::str::from_utf8(&common)
                    .map_err(|_| Error::Denied)?
                    .trim(),
            )
            .canonicalize()
            .map_err(|_| Error::Denied)?;
        if path.parent() != Some(common.join("worktrees").as_path()) {
            return Err(Error::Denied);
        }
        return Ok((git, common));
    }
    let config = metadata(&git, "config", 256 << 10)?.ok_or(Error::Denied)?;
    let mut core = false;
    for line in std::str::from_utf8(&config)
        .map_err(|_| Error::Denied)?
        .lines()
        .map(str::trim)
    {
        if line.starts_with('[') {
            core = line.eq_ignore_ascii_case("[core]");
            continue;
        }
        if core
            && let Some((name, value)) = line.split_once('=')
            && name.trim().eq_ignore_ascii_case("worktree")
            && path
                .join(value.trim().trim_matches('"'))
                .canonicalize()
                .as_deref()
                .ok()
                == Some(root)
        {
            return Ok((git, path));
        }
    }
    Err(Error::Denied)
}

fn copy_index(git: &Dir, dst: &Path) -> Result<()> {
    use std::io::Read;
    if git
        .symlink_metadata("index")
        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    {
        return Ok(());
    }
    const LIMIT: usize = 64 << 20;
    let src = regular(git, OsStr::new("index"), LIMIT)
        .map_err(|_| Error::Denied)?
        .0
        .into_std();
    let modified = src
        .metadata()
        .and_then(|m| m.modified())
        .map_err(|_| Error::Storage)?;
    let mut dest = fs::File::create_new(dst.join("index")).map_err(|_| Error::Storage)?;
    if std::io::copy(&mut src.take(LIMIT as u64 + 1), &mut dest).map_err(|_| Error::Storage)?
        > LIMIT as u64
    {
        return Err(Error::Unsupported);
    }
    // A newer timestamp defeats Git's racy-clean check and hides edits of
    // the same size made during the original index write.
    dest.set_modified(modified).map_err(|_| Error::Storage)
}

impl Repo {
    pub fn open(root: &Path, linked: bool) -> Result<Option<Self>> {
        if root.canonicalize().as_deref().ok() != Some(root) {
            return Err(Error::Denied);
        }
        let src = Dir::open_ambient_dir(root, ambient_authority()).map_err(|_| Error::Denied)?;
        if src
            .symlink_metadata(".git")
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
        {
            return Ok(None);
        }
        let (git, shared) = git_dirs(&src, root, linked)?;
        let common =
            Dir::open_ambient_dir(&shared, ambient_authority()).map_err(|_| Error::Denied)?;
        let objects = common
            .open_dir_nofollow("objects")
            .map_err(|_| Error::Denied)?;
        match objects.open_dir_nofollow("info") {
            Ok(info) => {
                if !info
                    .symlink_metadata("alternates")
                    .is_err_and(|e| e.kind() == ErrorKind::NotFound)
                {
                    return Err(Error::Denied);
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(_) => return Err(Error::Denied),
        }
        let head = metadata(&git, "HEAD", 4096)?.ok_or(Error::Protocol)?;
        let raw = std::str::from_utf8(&head)
            .map_err(|_| Error::Protocol)?
            .trim();
        let (branch, commit, tracking) = if let Some(reference) = raw.strip_prefix("ref: ") {
            let branch = reference
                .strip_prefix("refs/heads/")
                .ok_or(Error::Unsupported)?;
            (
                branch.to_owned(),
                ref_value(&common, reference)?,
                upstream(&common, branch),
            )
        } else {
            let hash = oid(raw)?;
            (format!("detached@{}", &hash[..7]), Some(hash), None)
        };
        let mut temp = tempfile::Builder::new();
        temp.prefix("tuka-git-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.permissions(fs::Permissions::from_mode(0o700));
        }
        let snapshot = temp.tempdir().map_err(|_| Error::Storage)?;
        let dst = snapshot.path();
        if dst.starts_with(root) {
            return Err(Error::Denied);
        }
        for dir in ["objects", "refs"] {
            fs::create_dir(dst.join(dir)).map_err(|_| Error::Storage)?
        }
        fs::write(
            dst.join("HEAD"),
            format!(
                "{}\n",
                commit.as_deref().unwrap_or("ref: refs/heads/unborn")
            ),
        )
        .map_err(|_| Error::Storage)?;
        copy_index(&git, dst)?;
        if commit.as_ref().is_some_and(|v| v.len() == 64) {
            fs::write(
                dst.join("config"),
                "[core]\nrepositoryFormatVersion = 1\n[extensions]\nobjectFormat = sha256\n",
            )
            .map_err(|_| Error::Storage)?;
        }
        Ok(Some(Self {
            snapshot,
            root: root.to_owned(),
            branch,
            unborn: commit.is_none(),
            head: commit,
            objects: shared.join("objects"),
            upstream: tracking,
        }))
    }

    pub async fn run(&self, binary: &Path, args: &[&str], limit: usize) -> Result<Vec<u8>> {
        let mut command = Command::new(binary);
        let git = self.snapshot.path();
        command
            .env_clear()
            .current_dir(git)
            .env("GIT_CONFIG_GLOBAL", git.join("no-global"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_DIR", git)
            .env("GIT_OBJECT_DIRECTORY", &self.objects)
            .env("GIT_WORK_TREE", &self.root)
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .args([
                "--literal-pathspecs",
                "--no-pager",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "protocol.allow=never",
                "-c",
                "core.quotePath=false",
            ])
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .stdin(Stdio::null())
            .kill_on_drop(true);
        for key in [OsStr::new("SYSTEMROOT"), OsStr::new("TMPDIR")] {
            if let Some(v) = std::env::var_os(key) {
                command.env(key, v);
            }
        }
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut child = command.spawn().map_err(|_| Error::Transport)?;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .ok_or(Error::Transport)?
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| Error::Transport)?;
        if bytes.len() > limit {
            let _ = child.kill().await;
            if limit == DIFF_LIMIT {
                return Ok(bytes);
            }
            return Err(Error::Unsupported);
        }
        if !child.wait().await.is_ok_and(|s| s.success()) {
            return Err(Error::Protocol);
        }
        Ok(bytes)
    }
}
