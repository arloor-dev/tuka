//! Desktop controller discovery is deliberately lazy. The tool declaration
//! does not change when a browser exits or a controller is unavailable.
use super::*;
use std::env;
use tuka_runtime::CancellationToken;

pub(super) struct Desktop {
    pub runs: Arc<Runs>,
    pub browser: Arc<browser::Manager>,
    pub root: PathBuf,
}
pub(super) struct Managed {
    pub lease: Arc<Lease>,
    pub shots: PathBuf,
    pub browser: Option<browser::Active>,
    pub journal: journal::Journal,
    pub overlay: overlay::Session,
}
fn executable(explicit: &str, name: &str, extra: &[&str]) -> Result<PathBuf> {
    fn resolve(p: PathBuf) -> Option<PathBuf> {
        let p = p.canonicalize().ok()?;
        p.is_file().then_some(p)
    }
    if let Some(path) = env::var_os(explicit).filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(&path);
        return resolve(candidate)
            .or_else(|| crate::hostenv::executable(path.to_str()?))
            .ok_or(Error::Unsupported);
    }
    let mut paths = vec![];
    if let Ok(bin) = env::current_exe()
        && let Some(dir) = bin.parent()
    {
        if name == "mac-ctl" {
            paths.push(dir.join("../Helpers").join(name))
        }
        paths.push(dir.join(name));
        paths.push(dir.join("../Resources").join(name));
    }
    if let Ok(cwd) = env::current_dir() {
        for suffix in extra {
            for root in [cwd.clone(), cwd.join("..")] {
                paths.push(root.join(suffix).join(name))
            }
        }
    }
    if let Some(home) = env::home_dir() {
        for sub in [".local/bin", "bin", ".cargo/bin"] {
            paths.push(home.join(sub).join(name))
        }
    }
    paths
        .into_iter()
        .find_map(resolve)
        .or_else(|| crate::hostenv::executable(name))
        .ok_or(Error::Unsupported)
}
fn computer() -> Result<PathBuf> {
    if cfg!(target_os = "macos") {
        let version = std::process::Command::new("/usr/bin/sw_vers")
            .arg("-productVersion")
            .output()
            .map_err(|_| Error::Unsupported)?;
        if !version.status.success()
            || String::from_utf8_lossy(&version.stdout)
                .trim()
                .split('.')
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0)
                < 14
        {
            return Err(Error::Unsupported);
        }
        executable(
            "TUKA_COMPUTER_CTL_BIN",
            "mac-ctl",
            &["computer-use/macos/.build/release", "computer-use/bin"],
        )
    } else if cfg!(windows) {
        executable(
            "TUKA_COMPUTER_CTL_BIN",
            "win-ctl.exe",
            &["computer-use/windows/target/release", "computer-use/bin"],
        )
    } else {
        Err(Error::Unsupported)
    }
}

impl Desktop {
    pub(super) fn screenshots(&self, parent: &Scope, device: Device, id: &str) -> Result<PathBuf> {
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::Input);
        }
        let dir = match device {
            Device::Computer => "computer-runs",
            Device::Browser => "browser-runs",
        };
        let mut path = self.root.clone();
        let user_session = format!(
            "{:x}",
            Sha256::digest(format!("{}\0{}", parent.user, parent.session))
        );
        for part in [dir, &user_session[..32], id, "screenshots"] {
            path.push(part);
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            if let Err(e) = builder.create(&path)
                && e.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(Error::Storage);
            }
            if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                return Err(Error::Denied);
            }
        }
        Ok(path)
    }
}
impl Controllers {
    pub fn desktop(root: &Path) -> Self {
        Self {
            desktop: Some(Arc::new(Desktop {
                root: root.into(),
                runs: Arc::default(),
                browser: Arc::default(),
            })),
            ..Self::default()
        }
    }
    pub fn managed(&self) -> bool {
        self.desktop.is_some()
    }
    pub fn supports(&self, device: Device) -> bool {
        self.driver(device).is_some() || self.managed()
    }
    pub fn runs(&self) -> Option<&Arc<Runs>> {
        self.desktop.as_ref().map(|d| &d.runs)
    }
    pub async fn computer(
        &self,
        parent: &Scope,
        id: &str,
        target: String,
        cancel: &CancellationToken,
    ) -> Result<Arc<Driver>> {
        let Some(desktop) = &self.desktop else {
            return self.driver(Device::Computer).ok_or(Error::Denied);
        };
        let app = target.clone();
        let lease = desktop
            .runs
            .begin(parent, Device::Computer, target, String::new(), cancel)
            .await?;
        let binary = tokio::task::spawn_blocking(computer)
            .await
            .map_err(|_| Error::Storage)??;
        let shots = desktop.screenshots(parent, Device::Computer, id)?;
        let overlay = overlay::Session::default();
        if cfg!(windows) {
            overlay.address(&binary, &lease, &app).await;
        }
        Ok(Arc::new(Driver {
            binary,
            managed: Some(Managed {
                journal: journal::Journal::open(&shots, id)?,
                overlay,
                lease,
                shots,
                browser: None,
            }),
            ..Default::default()
        }))
    }
}
impl Driver {
    pub fn lease(&self) -> Option<&Arc<Lease>> {
        self.managed.as_ref().map(|m| &m.lease)
    }
}
