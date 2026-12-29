use anyhow::{Result, ensure};
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};

pub fn directory(dir: &Path) -> Result<PathBuf> {
    ensure!(dir.is_absolute() && dir.is_dir(), "启动目录不存在");
    let path = dir.canonicalize()?;
    std::fs::read_dir(&path)?;
    Ok(path)
}

fn allowed(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    matches!(
        key.as_str(),
        "PATH"
            | "HOME"
            | "USER"
            | "LOGNAME"
            | "LANG"
            | "TMP"
            | "TEMP"
            | "TMPDIR"
            | "TZ"
            | "USERPROFILE"
            | "USERNAME"
            | "USERDOMAIN"
            | "SYSTEMROOT"
            | "SYSTEMDRIVE"
            | "COMSPEC"
            | "WINDIR"
            | "APPDATA"
            | "LOCALAPPDATA"
            | "PROGRAMFILES"
            | "PROGRAMFILES(X86)"
            | "PROGRAMW6432"
            | "PROGRAMDATA"
            | "HOMEDRIVE"
            | "HOMEPATH"
            | "PATHEXT"
            | "PSMODULEPATH"
            | "COMMONPROGRAMFILES"
            | "PROCESSOR_ARCHITECTURE"
            | "NUMBER_OF_PROCESSORS"
            | "PUBLIC"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "ALL_PROXY"
            | "NO_PROXY"
            | "GOPATH"
            | "GOROOT"
            | "CARGO_HOME"
            | "RUSTUP_HOME"
            | "JAVA_HOME"
            | "SSH_AUTH_SOCK"
            | "XDG_CONFIG_HOME"
            | "XDG_DATA_HOME"
            | "LC_ALL"
            | "LC_CTYPE"
            | "LC_MESSAGES"
            | "LC_TIME"
    )
}
pub fn environment(exe: &Path) -> Vec<(OsString, OsString)> {
    let mut vars: Vec<_> = env::vars_os()
        .filter(|(k, _)| k.to_str().is_some_and(allowed))
        .collect();
    for (k, v) in [
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("TERM_PROGRAM", "ghostty"),
    ] {
        vars.push((k.into(), v.into()));
    }
    if cfg!(unix) {
        vars.push(("SHELL".into(), exe.into()));
        if env::var_os("LANG").is_none() {
            vars.push(("LANG".into(), "en_US.UTF-8".into()));
        }
    }
    vars.sort_by_key(|(k, _)| k.to_ascii_uppercase());
    vars
}
#[cfg(unix)]
pub fn executable() -> Result<PathBuf> {
    use std::{ffi::CStr, os::unix::ffi::OsStrExt, os::unix::fs::PermissionsExt};
    let mut buf = vec![0u8; 16384];
    let mut pw = unsafe { std::mem::zeroed() };
    let mut ptr = std::ptr::null_mut();
    // getpwuid_r writes the referenced strings into buf; copy before it goes out of scope.
    if unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pw,
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut ptr,
        )
    } == 0
        && !ptr.is_null()
        && !pw.pw_shell.is_null()
    {
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(
            unsafe { CStr::from_ptr(pw.pw_shell) }.to_bytes(),
        ));
        if path.is_absolute()
            && path.is_file()
            && path.metadata()?.permissions().mode() & 0o111 != 0
        {
            return Ok(path);
        }
    }
    Ok("/bin/zsh".into())
}
#[cfg(windows)]
pub fn executable() -> Result<PathBuf> {
    let system =
        PathBuf::from(env::var_os("SystemRoot").ok_or_else(|| anyhow::anyhow!("SystemRoot"))?);
    let fallback = system.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let path = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|d| d.is_absolute())
        .map(|d| d.join("pwsh.exe"))
        .find(|p| p.is_file())
        .unwrap_or(fallback);
    ensure!(path.is_absolute() && path.is_file(), "PowerShell 不可用");
    Ok(path)
}
#[test]
fn private_environment() {
    for k in [
        "TuKa_TOKEN",
        "OPENAI_API_KEY",
        "GPUI_KIT_DRIVER",
        "RUST_LOG",
        "DYLD_INSERT_LIBRARIES",
    ] {
        assert!(!allowed(k))
    }
    assert!(allowed("https_proxy"));
    assert!(directory(Path::new(".")).is_err())
}
#[test]
fn user_shell_is_absolute() {
    let shell = executable().unwrap();
    assert!(shell.is_absolute() && shell.is_file());
}
