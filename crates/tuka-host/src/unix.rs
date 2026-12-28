use super::*;
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    io::Write,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

const START: &[u8] = b"__TUKA_HOSTENV_START__\0";
const END: &[u8] = b"__TUKA_HOSTENV_END__\0";

/// Private login shell child. Framing survives banners, newlines in
/// values, non-UTF8 paths and arbitrary shell startup diagnostics.
pub fn print_host_env() -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(START)?;
    for (k, v) in process() {
        out.write_all(k.as_bytes())?;
        out.write_all(b"=")?;
        out.write_all(v.as_bytes())?;
        out.write_all(&[0])?;
    }
    out.write_all(END)?;
    out.flush()
}

fn parse(bytes: &[u8]) -> Option<Environment> {
    let begin = bytes.windows(START.len()).rposition(|v| v == START)? + START.len();
    let bytes = &bytes[begin..];
    let end = bytes.windows(END.len()).position(|v| v == END)?;
    let mut vars = Environment::new();
    for entry in bytes[..end].split(|b| *b == 0) {
        let Some(i) = entry.iter().position(|b| *b == b'=') else {
            continue;
        };
        let Ok(name) = std::str::from_utf8(&entry[..i]) else {
            continue;
        };
        if sensitive(name)
            || matches!(
                name.to_ascii_uppercase().as_str(),
                "_" | "SHLVL" | "PWD" | "OLDPWD" | "PS1" | "PS2" | "PROMPT" | "RPROMPT"
            )
        {
            continue;
        }
        vars.insert(name.into(), OsString::from_vec(entry[i + 1..].to_vec()));
    }
    (!vars.is_empty()).then_some(vars)
}

pub(super) fn fallback(vars: &mut Environment) {
    let current = lookup(vars, "PATH").cloned().unwrap_or_default();
    let mut dirs = vec![];
    if cfg!(target_os = "macos") {
        dirs.extend([
            PathBuf::from("/opt/homebrew/bin"),
            "/opt/homebrew/sbin".into(),
        ]);
    }
    dirs.extend([PathBuf::from("/usr/local/bin"), "/usr/local/sbin".into()]);
    if let Some(home) = lookup(vars, "HOME").filter(|v| !v.is_empty()) {
        dirs.extend(
            [".local/bin", "go/bin", ".cargo/bin", "bin"].map(|dir| Path::new(home).join(dir)),
        );
    }
    dirs.retain(|d| d.is_dir());
    let minimal = cfg!(target_os = "macos")
        && env::split_paths(&current).all(|p| {
            matches!(
                p.to_str(),
                Some("" | "/usr/bin" | "/bin" | "/sbin" | "/usr/sbin")
            )
        });
    let path = if minimal {
        dirs.extend(env::split_paths(&current));
        merge_path(OsStr::new(""), OsStr::new(""), dirs)
    } else {
        merge_path(&current, OsStr::new(""), dirs)
    };
    if let Some(path) = path {
        vars.insert("PATH".into(), path);
    }
}

pub(super) fn merge(vars: &mut Environment, mut login: Environment) {
    if let Some(wanted) = login.remove(OsStr::new("PATH")).filter(|v| !v.is_empty()) {
        let fallback = [
            "/usr/local/sbin",
            "/usr/local/bin",
            "/usr/sbin",
            "/usr/bin",
            "/sbin",
            "/bin",
        ]
        .map(PathBuf::from)
        .to_vec();
        let current = lookup(vars, "PATH").cloned().unwrap_or_default();
        if let Some(path) = merge_path(&current, &wanted, fallback) {
            vars.insert("PATH".into(), path);
        }
    } else {
        fallback(vars);
    }
    for (k, v) in login {
        if vars
            .get(&k)
            .is_none_or(|v| v.to_string_lossy().trim().is_empty())
        {
            vars.insert(k, v);
        }
    }
}

pub(super) async fn login() -> Option<Environment> {
    let shell = env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file())
        .or_else(|| {
            let paths = if cfg!(target_os = "macos") {
                ["/bin/zsh", "/bin/bash", "/bin/sh"]
            } else {
                ["/bin/bash", "/bin/zsh", "/bin/sh"]
            };
            paths.into_iter().map(PathBuf::from).find(|p| p.is_file())
        })?;
    let name = shell.file_name()?.to_str()?;
    let me = env::current_exe().ok()?;
    for flag in ["-ilc", "-lc"] {
        if flag == "-ilc" && !matches!(name, "zsh" | "bash") {
            continue;
        }
        let mut cmd = Command::new(&shell);
        cmd.arg(flag);
        if name == "fish" {
            cmd.arg("exec $argv[1] --print-host-env");
        } else {
            cmd.args([r#"exec "$1" --print-host-env"#, "_"]);
        }
        // No bearer, database key or model credential should reach rc files.
        cmd.arg(&me)
            .env_clear()
            .envs(process())
            .env("TUKA_HOSTENV_PROBE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        let Ok(mut child) = cmd.spawn() else { continue };
        let mut pipe = child.stdout.take()?.take(4 << 20);
        let mut data = Vec::new();
        let outcome = tokio::time::timeout(Duration::from_secs(5), async {
            pipe.read_to_end(&mut data).await?;
            child.wait().await
        })
        .await;
        if !matches!(outcome, Ok(Ok(_))) {
            if let Some(pid) = child.id() {
                let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
                let _ = child.kill().await;
            }
        }
        if let Some(captured) = parse(&data) {
            return Some(captured);
        }
    }
    None
}

#[test]
fn login_banner_does_not_replace_launcher_or_import_secrets() {
    let capture=parse(b"startup noise\n__TUKA_HOSTENV_START__\0PATH=/tools:/bin\0FOO=a=b\nc\0HOME=/login\0TUKA_DAEMON_TOKEN=no\0OPENAI_API_KEY=no\0PWD=/dir\0__TUKA_HOSTENV_END__\0").unwrap();
    let mut env = Environment::from([
        ("HOME".into(), "/owner".into()),
        ("PATH".into(), "/venv:/bin".into()),
    ]);
    merge(&mut env, capture);
    assert_eq!(env.len(), 3);
    assert!(
        lookup(&env, "PATH")
            .unwrap()
            .to_string_lossy()
            .starts_with("/venv:/tools:/bin:")
    );
    assert_eq!(lookup(&env, "FOO").unwrap(), "a=b\nc");
    assert_eq!(lookup(&env, "HOME").unwrap(), "/owner");
    assert!(parse(b"bad\0__TUKA_HOSTENV_START__\0X=v\0").is_none());
}
