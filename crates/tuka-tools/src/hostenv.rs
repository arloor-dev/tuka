//! Shared boundary for credentials owned by the daemon. Keep the same
//! exclusions for subprocesses and named MCP environment references.
use std::path::{Path, PathBuf};

pub use tuka_host::sensitive;
pub fn executable(name: &str) -> Option<PathBuf> {
    let file = Path::new(name);
    if !file.is_absolute() && file.file_name() != Some(file.as_os_str()) {
        return None;
    }
    let dirs = if file.is_absolute() {
        vec![file.parent()?.to_owned()]
    } else {
        std::env::split_paths(&tuka_host::var_os("PATH")?)
            .filter(|p| p.is_absolute())
            .collect()
    };
    for dir in dirs {
        let path = dir.join(file);
        #[cfg(windows)]
        if path.extension().is_none() {
            for ext in ["exe", "cmd"] {
                let bin = path.with_extension(ext);
                if bin.is_file() {
                    return Some(bin);
                }
            }
        }
        if !path.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if !path
                .metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
            {
                continue;
            }
        }
        return Some(path);
    }
    None
}
