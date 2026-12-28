//! Interactive shells use the desktop terminal environment. Do not share the
//! model shell's command policy, credentials or daemon environment.
use super::*;
use std::{env, ffi::OsStr};
use tuka_pty::{Pipes, Process};

#[cfg(unix)]
fn shell() -> Result<PathBuf> {
    use nix::unistd::{AccessFlags, Uid, access};
    let uid = Uid::current().to_string();
    let mut candidates = vec![];
    if let Ok(passwd) = std::fs::read_to_string("/etc/passwd") {
        for line in passwd.lines() {
            let parts: Vec<_> = line.split(':').collect();
            if parts.len() == 7 && parts[2] == uid {
                candidates.push(PathBuf::from(parts[6]));
                break;
            }
        }
    }
    candidates.extend(env::var_os("SHELL").map(PathBuf::from));
    #[cfg(target_os = "macos")]
    candidates.push("/bin/zsh".into());
    candidates.extend([PathBuf::from("/bin/bash"), PathBuf::from("/bin/sh")]);
    candidates
        .into_iter()
        .find(|p| p.is_absolute() && p.is_file() && access(p, AccessFlags::X_OK).is_ok())
        .ok_or(Error::Config)
}

#[cfg(windows)]
fn shell() -> Result<PathBuf> {
    tuka_pty::shell::executable().map_err(|_| Error::Config)
}

pub(super) fn spawn(cwd: &Path, size: PtySize) -> Result<(Pipes, String)> {
    let exe = shell()?;
    let args: &[&str] = if cfg!(windows) {
        &["-NoLogo"]
    } else {
        &["-il"]
    };
    #[cfg(windows)]
    tuka_pty::check_runtime().map_err(|_| Error::Unsupported)?;
    let pipes = Process::spawn(cwd, &exe, args, size).map_err(|_| Error::Transport)?;
    let shell = exe
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .trim_end_matches(".exe")
        .to_string();
    Ok((pipes, shell))
}
