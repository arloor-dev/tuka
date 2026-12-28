//! Local developer environment and HTTP proxy policy for tukad.
//! Never mutate the process environment after starting worker threads.
#![forbid(unsafe_code)]
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::{OsStr, OsString},
    path::PathBuf,
    sync::{Arc, OnceLock},
};
use tokio::sync::watch;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
pub fn sensitive(key: &str) -> bool {
    let key = key.trim().to_ascii_uppercase();
    key.is_empty()
        || key.starts_with("TUKA_")
        || key.starts_with("AGENT_BROWSER_")
            && !matches!(
                key.as_str(),
                "AGENT_BROWSER_CONTENT_BOUNDARIES"
                    | "AGENT_BROWSER_EXECUTABLE_PATH"
                    | "AGENT_BROWSER_MAX_OUTPUT"
            )
        || matches!(
            key.as_str(),
            "DEEPSEEK_API_KEY"
                | "OPENAI_API_KEY"
                | "GROK_API_KEY"
                | "OPENCODE_API_KEY"
                | "GEMINI_API_KEY"
                | "VERTEX_API_KEY"
                | "GOOGLE_API_KEY"
                | "GOOGLE_APPLICATION_CREDENTIALS"
                | "ANTHROPIC_API_KEY"
                | "WEB_SEARCH_API_KEY"
                | "FEISHU_APP_SECRET"
                | "OBSERVABILITY_OPENTELEMETRY_APMPLUS_API_KEY"
        )
}
pub type Environment = BTreeMap<OsString, OsString>;
struct Snapshot {
    values: Arc<Environment>,
    ready: bool,
}
static LOCAL: OnceLock<watch::Sender<Snapshot>> = OnceLock::new();

fn process() -> Environment {
    env::vars_os()
        .filter(|(k, _)| k.to_str().is_some_and(|k| !sensitive(k)))
        .collect()
}

fn lookup<'a>(env: &'a Environment, key: &str) -> Option<&'a OsString> {
    #[cfg(windows)]
    {
        env.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(OsStr::new(key)))
            .map(|(_, v)| v)
    }
    #[cfg(not(windows))]
    env.get(OsStr::new(key))
}

/// Only the local product host opts in. Headless servers and standalone
/// commands inherit the launching environment without running login scripts.
pub fn start() {
    if env::var_os("TUKA_HOSTENV_PROBE").is_some_and(|v| !v.is_empty()) {
        return;
    }
    LOCAL.get_or_init(|| {
        let mut values = process();
        #[cfg(unix)]
        unix::fallback(&mut values);
        #[cfg(windows)]
        windows::refresh(&mut values);
        let (tx, _) = watch::channel(Snapshot {
            values: Arc::new(values),
            ready: !cfg!(unix),
        });
        #[cfg(unix)]
        {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut values = process();
                if let Some(captured) = unix::login().await {
                    unix::merge(&mut values, captured);
                } else {
                    unix::fallback(&mut values);
                }
                tx.send_replace(Snapshot {
                    values: Arc::new(values),
                    ready: true,
                });
            });
        }
        tx
    });
}
pub async fn ready() {
    if let Some(snapshot) = LOCAL.get() {
        let mut rx = snapshot.subscribe();
        let _ = rx.wait_for(|v| v.ready).await;
    }
}

pub fn local() -> Arc<Environment> {
    if let Some(snapshot) = LOCAL.get() {
        #[cfg(windows)]
        windows::update(snapshot);
        snapshot.borrow().values.clone()
    } else {
        Arc::new(process())
    }
}
pub fn var_os(key: &str) -> Option<OsString> {
    if LOCAL.get().is_none() {
        return env::var_os(key);
    }
    lookup(&local(), key).cloned()
}

// Preserve launcher-only directories (e.g. a virtualenv) followed by
// the user's exact order. Fall back to standard locations only at the end.
fn merge_path(current: &OsStr, preferred: &OsStr, extra: Vec<PathBuf>) -> Option<OsString> {
    fn key(path: &std::path::Path) -> OsString {
        #[cfg(windows)]
        {
            path.to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase()
                .into()
        }
        #[cfg(not(windows))]
        path.as_os_str().to_owned()
    }
    let wanted = env::split_paths(preferred)
        .map(|p| key(&p))
        .collect::<BTreeSet<_>>();
    let mut used = BTreeSet::new();
    let paths = env::split_paths(current)
        .filter(|p| !wanted.contains(&key(p)))
        .chain(env::split_paths(preferred))
        .chain(extra)
        .filter(|p| !p.as_os_str().is_empty() && used.insert(key(p)));
    env::join_paths(paths).ok().filter(|p| !p.is_empty())
}

#[cfg(unix)]
pub use unix::print_host_env;
pub mod proxy;
