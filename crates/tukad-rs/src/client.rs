//! Explicit dev-only external desktop launch. Uses the existing client's
//! external URL contract, bypassing sidecar discovery and database custody.
use std::{
    fs,
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::process::{Child, Command};
use tuka_runtime::{Error, Result};

fn profile(state: &Path, roots: &[PathBuf], instance: &str) -> Result<PathBuf> {
    let mut name = state.file_name().ok_or(Error::Denied)?.to_owned();
    name.push("-client");
    let dir = state.with_file_name(name);
    if roots
        .iter()
        .any(|p| dir.starts_with(p) || p.starts_with(&dir))
    {
        return Err(Error::Denied);
    }
    let marker = dir.join(".tuka-rust-client");
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(&dir) {
        Ok(()) => {
            let mut file = fs::File::create_new(&marker).map_err(|_| Error::Storage)?;
            file.write_all(instance.as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|_| Error::Storage)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(&dir).map_err(|_| Error::Denied)?;
            if !meta.is_dir() || dir.canonicalize().as_ref().ok() != Some(&dir) {
                return Err(Error::Denied);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.mode() & 0o077 != 0 {
                    return Err(Error::Denied);
                }
            }
            if !fs::symlink_metadata(&marker)
                .is_ok_and(|m| m.is_file() && m.len() == instance.len() as u64)
                || fs::read_to_string(&marker).as_deref().ok() != Some(instance)
            {
                return Err(Error::Denied);
            }
        }
        Err(_) => return Err(Error::Storage),
    }
    Ok(dir)
}

pub fn launch(
    binary: &Path,
    state: &Path,
    roots: &[PathBuf],
    instance: &str,
    addr: SocketAddr,
    token: &str,
) -> Result<Child> {
    if !binary.is_absolute() || !fs::symlink_metadata(binary).is_ok_and(|m| m.is_file()) {
        return Err(Error::Denied);
    }
    let bin = binary.canonicalize().map_err(|_| Error::Config)?;
    if bin.starts_with(state) || roots.iter().any(|r| bin.starts_with(r)) {
        return Err(Error::Denied);
    }
    let data = profile(state, roots, instance)?;
    if bin.starts_with(&data) {
        return Err(Error::Denied);
    }
    let mut command = Command::new(&bin);
    command
        .env_clear()
        .current_dir(&data)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    for name in [
        "PATH",
        "HOME",
        "USER",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "SYSTEMROOT",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "COMSPEC",
        "PATHEXT",
        "TMP",
        "TEMP",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TZ",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
    ] {
        if let Some(v) = std::env::var_os(name) {
            command.env(name, v);
        }
    }
    command
        .env("TUKA_DAEMON_URL", format!("http://{addr}"))
        .env("TUKA_DAEMON_TOKEN", token)
        .env("TUKA_DATA_DIR", &data)
        .spawn()
        .map_err(|_| Error::Transport)
}
