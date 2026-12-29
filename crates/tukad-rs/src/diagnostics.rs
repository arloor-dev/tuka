//! Product sidecar logs. stdout belongs exclusively to the handshake.
//! Avoid third-party request dumps, panic payloads and request bodies.
use chrono::{Local, SecondsFormat};
use log::{Level, LevelFilter, Log, Metadata, Record};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

const LIMIT: u64 = 5 << 20;
struct FileLog {
    path: PathBuf,
    file: Option<File>,
    written: u64,
}
impl FileLog {
    fn new(dir: &Path, name: &str) -> io::Result<Self> {
        let path = dir.join(name);
        let mut log = Self {
            path,
            file: None,
            written: 0,
        };
        log.open()?;
        if log.written >= LIMIT {
            log.rotate()?
        }
        Ok(log)
    }
    fn open(&mut self) -> io::Result<()> {
        if self.path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use nix::fcntl::OFlag;
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits());
        }
        let file = options.open(&self.path)?;
        let meta = file.metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if !meta.is_file() || meta.nlink() != 1 {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            if meta.mode() & 0o077 != 0 {
                file.set_permissions(fs::Permissions::from_mode(0o600))?
            }
        }
        self.written = meta.len();
        self.file = Some(file);
        Ok(())
    }
    fn rotate(&mut self) -> io::Result<()> {
        self.file.take();
        fs::rename(&self.path, self.path.with_extension("log.1"))?;
        self.open()
    }
    fn line(&mut self, line: &str) -> io::Result<()> {
        if self.written + line.len() as u64 > LIMIT {
            self.rotate()?
        }
        if let Some(f) = &mut self.file {
            f.write_all(line.as_bytes())?;
            self.written += line.len() as u64;
        }
        Ok(())
    }
}
struct DaemonLog(Mutex<Option<FileLog>>);
impl Log for DaemonLog {
    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        meta.level() <= Level::Info
            && matches!(
                meta.target().split("::").next(),
                Some(
                    "tukad"
                        | "tukad_rs"
                        | "tuka_tools"
                        | "tuka_provider"
                        | "tuka_channels"
                        | "tuka_agent"
                        | "tuka_store"
                )
            )
    }
    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let now = Local::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let message = record.args().to_string();
        let line = format!("time={now} level={} msg={message:?}\n", record.level());
        let _ = io::stderr().lock().write_all(line.as_bytes());
        if let Ok(mut guard) = self.0.lock()
            && let Some(log) = guard.as_mut()
            && log.line(&line).is_err()
        {
            *guard = None;
        }
    }
    fn flush(&self) {}
}
fn private_dir(root: &Path) -> io::Result<PathBuf> {
    let dir = root.join("logs");
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if let Err(err) = builder.create(&dir)
        && err.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(err);
    }
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(dir)
}
pub(super) fn start(data: Option<&Path>) {
    static LOGGER: OnceLock<DaemonLog> = OnceLock::new();
    let dir = data.and_then(|root| private_dir(root).ok());
    let service = dir
        .as_ref()
        .and_then(|dir| FileLog::new(dir, "tukad.log").ok());
    let logger = LOGGER.get_or_init(|| DaemonLog(Mutex::new(service)));
    if log::set_logger(logger).is_ok() {
        log::set_max_level(LevelFilter::Info)
    }
    if let Some(crash) = dir.and_then(|d| FileLog::new(&d, "tukad-crash.log").ok()) {
        let crash = Mutex::new(crash);
        std::panic::set_hook(Box::new(move |info| {
            let now = Local::now().to_rfc3339_opts(SecondsFormat::Millis, true);
            let location = info.location().map(|l| l.to_string()).unwrap_or_default();
            let trace = std::backtrace::Backtrace::force_capture();
            let line = format!(
                "time={now} level=ERROR msg=\"tukad panic\" at={location:?} version={}\n{trace}\n",
                env!("APP_VERSION")
            );
            let _ = io::stderr().lock().write_all(line.as_bytes());
            if let Ok(mut log) = crash.try_lock() {
                let _ = log.line(&line);
            }
        }));
    }
}
