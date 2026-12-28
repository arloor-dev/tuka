//! Selection is independent of the agent. No path supplied by the model is
//! used as an executable or as a profile root.
use super::*;
use std::{env, fs, process::Stdio};
use tokio::process::{Child, Command};

fn setting(key: &str) -> Option<String> {
    (if key.starts_with("TUKA_") {
        env::var_os(key)
    } else {
        tuka_host::var_os(key)
    })
    .and_then(|v| v.into_string().ok())
    .map(|x| x.trim().to_string())
    .filter(|x| !x.is_empty())
}
pub(super) fn command(binary: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for key in [
        "HOME",
        "USER",
        "LOGNAME",
        "PATH",
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "DBUS_SESSION_BUS_ADDRESS",
        "LOCALAPPDATA",
        "APPDATA",
        "USERPROFILE",
        "SYSTEMROOT",
        "WINDIR",
        "SystemDrive",
        "COMSPEC",
        "PATHEXT",
        "TEMP",
        "TMP",
        "ProgramFiles",
        "ProgramFiles(x86)",
    ] {
        if let Some(v) = tuka_host::var_os(key) {
            cmd.env(key, v);
        }
    }
    for key in ["http_proxy", "https_proxy", "all_proxy"] {
        let upper = key.to_ascii_uppercase();
        if let Some(val) = setting(key).or_else(|| setting(&upper)) {
            cmd.env(&upper, setting(&upper).unwrap_or_else(|| val.clone()))
                .env(key, val);
        }
    }
    let mut exclude = setting("NO_PROXY")
        .or_else(|| setting("no_proxy"))
        .unwrap_or_default();
    for item in ["localhost", "127.0.0.1", "::1"] {
        if !exclude.split(',').any(|s| s.trim() == item) {
            if !exclude.is_empty() {
                exclude.push(',')
            }
            exclude.push_str(item)
        }
    }
    cmd.env("NO_PROXY", &exclude)
        .env("no_proxy", exclude)
        .env("AGENT_BROWSER_CONTENT_BOUNDARIES", "1")
        .env("AGENT_BROWSER_MAX_OUTPUT", "32768");
    cmd
}
pub(super) fn cli() -> Result<PathBuf> {
    let name = if cfg!(windows) {
        "agent-browser.exe"
    } else {
        "agent-browser"
    };
    let specified = setting("TUKA_AGENT_BROWSER_BIN");
    let mut candidates = vec![];
    if let Some(v) = specified {
        candidates.push(PathBuf::from(&v));
        candidates.extend(crate::hostenv::executable(&v));
    } else {
        if let Ok(p) = env::current_exe()
            && let Some(dir) = p.parent()
        {
            candidates.extend([dir.join(name), dir.join("../Resources").join(name)]);
        }
        candidates.extend(crate::hostenv::executable(name));
        if cfg!(windows) {
            if let Some(dir) = setting("APPDATA") {
                candidates.push(PathBuf::from(dir).join("npm/agent-browser.cmd"))
            }
        } else {
            candidates.extend([
                "/opt/homebrew/bin/agent-browser".into(),
                "/usr/local/bin/agent-browser".into(),
            ]);
        }
        if let Some(home) = env::home_dir() {
            for path in [".npm-global/bin", ".cargo/bin", ".local/bin"] {
                candidates.push(home.join(path).join(name));
            }
        }
    }
    for p in candidates {
        if cfg!(windows)
            && !p.extension().is_some_and(|s| s.eq_ignore_ascii_case("exe"))
            && let Some(parent) = p.parent()
        {
            let arch = if cfg!(target_arch = "aarch64") {
                "arm64"
            } else {
                "x64"
            };
            let path = parent.join(format!(
                "node_modules/agent-browser/bin/agent-browser-win32-{arch}.exe"
            ));
            if path.is_file() {
                return Ok(path);
            }
        }
        if p.is_file() {
            return p.canonicalize().map_err(|_| Error::Unsupported);
        }
    }
    Err(Error::Unsupported)
}
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Spec {
    pub kind: String,
    pub binary: PathBuf,
    pub data: PathBuf,
    pub profile: String,
}
fn find(home: &Path, edge: bool) -> Option<PathBuf> {
    let mut paths = vec![];
    let names: &[&str] = if cfg!(target_os = "macos") {
        let name = if edge {
            "Microsoft Edge"
        } else {
            "Google Chrome"
        };
        let app = format!("Applications/{name}.app/Contents/MacOS/{name}");
        paths.extend([Path::new("/").join(&app), home.join(&app)]);
        &[]
    } else if cfg!(windows) {
        let mut order = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"];
        if edge {
            order.swap(0, 1)
        }
        for var in order {
            if let Some(base) = setting(var) {
                paths.push(PathBuf::from(base).join(if edge {
                    "Microsoft/Edge/Application/msedge.exe"
                } else {
                    "Google/Chrome/Application/chrome.exe"
                }))
            }
        }
        if edge {
            &["msedge.exe", "msedge"]
        } else {
            &["chrome.exe", "chrome"]
        }
    } else if edge {
        paths.extend([
            "/usr/bin/microsoft-edge".into(),
            "/usr/bin/microsoft-edge-stable".into(),
            "/opt/microsoft/msedge/msedge".into(),
        ]);
        &["microsoft-edge", "microsoft-edge-stable"]
    } else {
        paths.extend(
            [
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
            ]
            .map(|v| Path::new("/usr/bin").join(v)),
        );
        &["google-chrome", "google-chrome-stable", "chromium"]
    };
    paths.into_iter().find(|p| p.is_file()).or_else(|| {
        names
            .iter()
            .find_map(|name| crate::hostenv::executable(name))
    })
}
fn default_data(home: &Path, edge: bool) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support").join(if edge {
            "Microsoft Edge"
        } else {
            "Google/Chrome"
        })
    } else if cfg!(windows) {
        setting("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Local"))
            .join(if edge {
                "Microsoft/Edge/User Data"
            } else {
                "Google/Chrome/User Data"
            })
    } else {
        setting("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join(if edge {
                "microsoft-edge"
            } else {
                "google-chrome"
            })
    }
}
fn read_object(p: &Path) -> Value {
    fs::File::open(p)
        .ok()
        .and_then(|f| serde_json::from_reader(f).ok())
        .unwrap_or_default()
}
fn choose(data: &Path, request: &str) -> Result<String> {
    let state = read_object(&data.join("Local State"));
    let info = state["profile"]["info_cache"].as_object();
    let safe = |name: &str| {
        !matches!(name, "" | "." | "..")
            && !name.contains(['\\', '/', '\0'])
            && Path::new(name).file_name().is_some_and(|n| n == name)
    };
    let exists =
        |name: &str| safe(name) && data.join(name).symlink_metadata().is_ok_and(|m| m.is_dir());
    let names = || {
        let mut names = fs::read_dir(data)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|v| (v == "Default" || v.starts_with("Profile ")) && exists(v))
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    if request.is_empty() {
        if let Some(last) = state["profile"]["last_used"]
            .as_str()
            .filter(|v| exists(v.trim()))
        {
            return Ok(last.trim().into());
        }
        return Ok(names()
            .into_iter()
            .next()
            .unwrap_or_else(|| "Default".into()));
    }
    if !safe(request) {
        return Err(Error::Input);
    }
    if exists(request) {
        return Ok(request.into());
    }
    let q = request.to_lowercase();
    let mut matches = info.into_iter().flatten().filter(|(dir, v)| {
        exists(dir)
            && (dir.to_lowercase() == q
                || ["name", "user_name", "gaia_name"]
                    .iter()
                    .any(|k| v[k].as_str().is_some_and(|s| s.trim().to_lowercase() == q)))
    });
    match (matches.next(), matches.next()) {
        (Some((name, _)), None) => Ok(name.clone()),
        (None, None) if info.is_none_or(|i| i.is_empty()) && names().is_empty() => {
            Ok(request.to_string())
        }
        _ => Err(Error::Input),
    }
}
impl Spec {
    pub(super) fn resolve(request: &Request) -> Result<Self> {
        let home = env::home_dir().ok_or(Error::Unsupported)?;
        let preferred = if request.browser.trim().is_empty() {
            setting("TUKA_BROWSER").unwrap_or_default()
        } else {
            request.browser.trim().into()
        }
        .to_ascii_lowercase();
        let kinds: &[&str] = match preferred.as_str() {
            "" | "auto" => &["edge", "chrome"],
            "edge" => &["edge"],
            "chrome" => &["chrome"],
            _ => return Err(Error::Input),
        };
        let (kind, binary) = if let Some(exe) = setting("TUKA_BROWSER_EXECUTABLE") {
            if !Path::new(&exe).is_file() {
                return Err(Error::Unsupported);
            }
            let kind = if kinds.len() == 1 {
                kinds[0]
            } else if exe.to_lowercase().contains("edge") {
                "edge"
            } else {
                "chrome"
            };
            (kind, exe.into())
        } else {
            kinds
                .iter()
                .find_map(|k| find(&home, *k == "edge").map(|p| (*k, p)))
                .ok_or(Error::Unsupported)?
        };
        let data = setting("TUKA_BROWSER_USER_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_data(&home, kind == "edge"));
        let requested = if request.profile.trim().is_empty() {
            setting("TUKA_BROWSER_PROFILE").unwrap_or_default()
        } else {
            request.profile.trim().into()
        };
        let profile = choose(&data, &requested)?;
        Ok(Self {
            kind: kind.into(),
            binary,
            data,
            profile,
        })
    }
    pub(super) fn installed(&self, ext: &Path) -> bool {
        let Ok(ext) = ext.canonicalize() else {
            return false;
        };
        ["Preferences", "Secure Preferences"].iter().any(|name| {
            let data = read_object(&self.data.join(&self.profile).join(name));
            data["extensions"]["settings"]
                .as_object()
                .is_some_and(|obj| {
                    obj.values().any(|v| {
                        v["state"] != 0
                            && v["path"]
                                .as_str()
                                .and_then(|s| Path::new(s).canonicalize().ok())
                                .is_some_and(|p| p == ext)
                    })
                })
        })
    }
    pub(super) fn wake(&self) {
        let mut cmd = command(&self.binary);
        if cfg!(target_os = "macos")
            && let Some(bundle) = self
                .binary
                .ancestors()
                .find(|p| p.extension().is_some_and(|s| s == "app"))
        {
            cmd = command(Path::new("/usr/bin/open"));
            cmd.arg("-a").arg(bundle).arg("--args");
        }
        cmd.arg(format!("--user-data-dir={}", self.data.display()))
            .arg(format!("--profile-directory={}", self.profile));
        if let Ok(mut child) = cmd.spawn() {
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
    }
}
/// The staging area is private to this browser, removed after the owned child
/// exits and never merged into the user's live browser data.
fn copy(src: &Path, dst: &Path, remaining: &mut u64) {
    let Ok(meta) = src.symlink_metadata() else {
        return;
    };
    if *remaining == 0 {
        return;
    }
    if meta.is_dir() {
        if fs::create_dir(dst).is_err() {
            return;
        }
        for e in fs::read_dir(src).into_iter().flatten().flatten() {
            let name = e.file_name();
            let lower = name.to_string_lossy().to_lowercase();
            if [
                "lock",
                "singletonlock",
                "singletoncookie",
                "singletonsocket",
                "cache",
                "code cache",
                "gpucache",
                "grshadercache",
                "shadercache",
                "dawngraphitecache",
                "dawnwebgpucache",
                "graphitedawncache",
                "service worker",
                "crashpad",
                "browsermetrics",
            ]
            .contains(&lower.as_str())
                || lower.starts_with("singleton")
                || lower.ends_with(".lock")
                || lower.ends_with(".tmp")
            {
                continue;
            }
            copy(&e.path(), &dst.join(&name), remaining);
        }
    } else if meta.is_file() && meta.len() <= (*remaining).min(128 << 20) {
        use std::io::Read;
        if let Ok(file) = fs::File::open(src)
            && let Ok(mut out) = fs::File::create(dst)
        {
            *remaining -= meta.len();
            let _ = std::io::copy(&mut file.take(meta.len()), &mut out);
        }
    }
}
fn stage(spec: &Spec) -> std::io::Result<tempfile::TempDir> {
    let dir = super::private_temp("tuka-browser-", false)
        .map_err(|_| std::io::Error::other("create private browser directory"))?;
    let dst = dir.path().join(&spec.profile);
    fs::create_dir(&dst)?;
    let src = spec.data.join(&spec.profile);
    if src.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        let mut budget = 512 << 20;
        copy(
            &spec.data.join("Local State"),
            &dir.path().join("Local State"),
            &mut budget,
        );
        for name in [
            "Cookies",
            "Cookies-journal",
            "Cookies-wal",
            "Cookies-shm",
            "Preferences",
            "Secure Preferences",
            "Web Data",
            "Web Data-journal",
            "Web Data-wal",
            "Web Data-shm",
            "Login Data",
            "Login Data-journal",
            "Login Data-wal",
            "Login Data-shm",
            "Extension Cookies",
            "Extension Cookies-journal",
            "Extension Cookies-wal",
            "Extension Cookies-shm",
            "DIPS",
            "DIPS-journal",
            "DIPS-wal",
            "DIPS-shm",
            "Trust Tokens",
            "Trust Tokens-journal",
            "Trust Tokens-wal",
            "Trust Tokens-shm",
            "SharedStorage",
            "SharedStorage-wal",
            "SharedStorage-shm",
            "Bookmarks",
            "TransportSecurity",
            "Affiliation Database",
            "Affiliation Database-journal",
            "Network",
            "Local Storage",
            "Session Storage",
            "Storage",
            "Sync Extension Settings",
        ] {
            copy(&src.join(name), &dst.join(name), &mut budget)
        }
    }
    Ok(dir)
}
pub(super) async fn discover(data: &Path) -> Option<String> {
    let raw = tokio::fs::read_to_string(data.join("DevToolsActivePort"))
        .await
        .ok()?;
    let mut lines = raw.lines();
    let port = lines
        .next()?
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)?;
    let path = lines.next()?.trim();
    if !path.starts_with("/devtools/browser/") || path.contains(['\\', '?', '#']) {
        return None;
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(1500))
        .build()
        .ok()?;
    if !client
        .get(format!("http://127.0.0.1:{port}/json/version"))
        .send()
        .await
        .ok()?
        .status()
        .is_success()
    {
        return None;
    }
    Some(format!("ws://127.0.0.1:{port}{path}"))
}
pub(super) struct Owned {
    pub process: Child,
    _dir: tempfile::TempDir,
}
pub(super) async fn launch(spec: &Spec, headed: bool) -> Result<(String, Owned)> {
    let clone = spec.clone();
    let dir = tokio::task::spawn_blocking(move || stage(&clone))
        .await
        .map_err(|_| Error::Storage)?
        .map_err(|_| Error::Storage)?;
    let mut cmd = command(&spec.binary);
    cmd.kill_on_drop(true)
        .arg("--remote-debugging-port=0")
        .arg(format!("--user-data-dir={}", dir.path().display()))
        .arg(format!("--profile-directory={}", spec.profile))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-backgrounding-occluded-windows",
            "--disable-component-update",
            "--disable-default-apps",
            "--disable-extensions",
            "--disable-hang-monitor",
            "--disable-popup-blocking",
            "--disable-prompt-on-repost",
            "--disable-sync",
            "--disable-features=Translate",
            "--metrics-recording-only",
            "--window-size=1280,800",
        ]);
    if !headed {
        cmd.arg("--headless=new");
    }
    let mut process = cmd
        .arg("about:blank")
        .spawn()
        .map_err(|_| Error::Unsupported)?;
    let url = tokio::time::timeout(Duration::from_secs(15), async {
        let mut poll = tokio::time::interval(Duration::from_millis(100));
        loop {
            tokio::select! {
                _=process.wait()=>return Err(Error::Unsupported),
                _=poll.tick()=>if let Some(url)=discover(dir.path()).await{return Ok(url)}
            }
        }
    })
    .await
    .map_err(|_| Error::Timeout)??;
    Ok((url, Owned { process, _dir: dir }))
}
