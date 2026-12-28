//! Desktop-only browser manager. An existing extension and its explicitly
//! leased tab take precedence over a live DevTools port or a private browser.
use super::*;
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;
use tuka_runtime::CancellationToken;
mod cli;
mod group;
mod profile;
mod relay;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Request {
    pub task: String,
    pub url: String,
    pub tab_group: String,
    pub browser: String,
    pub profile: String,
    pub headed: Option<bool>,
    pub require_live: bool,
    pub close_after: bool,
    pub background: bool,
}
impl Request {
    fn accepts(&self, kind: &str) -> bool {
        let requested = self.browser.trim();
        !kind.is_empty()
            && (requested.is_empty()
                || requested.eq_ignore_ascii_case("auto")
                || requested.eq_ignore_ascii_case(kind))
    }
}
#[derive(Default)]
pub(super) struct Manager {
    hub: OnceCell<Option<Arc<relay::Hub>>>,
    stop: CancellationToken,
    idle: Mutex<HashMap<String, (Arc<Session>, Instant)>>,
    wake: Mutex<HashMap<profile::Spec, Instant>>,
}
struct Session {
    cli: PathBuf,
    spec: profile::Spec,
    name: String,
    url: String,
    headed: bool,
    bridge: Option<Arc<relay::Bridge>>,
    socket: Option<tempfile::TempDir>,
    owned: tokio::sync::Mutex<Option<profile::Owned>>,
}
const EXT: &str = "extension_bridge";
const LIVE: &str = "attached";
const STAGED: &str = "staged_profile";
impl Session {
    fn mode(&self) -> &'static str {
        if self.bridge.is_some() {
            EXT
        } else if self.headed && self.name.starts_with("tuka-live-") {
            LIVE
        } else {
            STAGED
        }
    }
    async fn dispose(&self, shutdown: bool) -> bool {
        let closed = if self.mode() == STAGED
            || self.socket.is_some()
            || shutdown && self.bridge.is_some()
        {
            self.close().await
        } else {
            true
        };
        if let Some(mut owned) = self.owned.lock().await.take() {
            let _ = owned.process.kill().await;
        }
        closed
    }
}
fn private_temp(prefix: &str, socket: bool) -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
        // agent-browser appends the session name and .sock. Leave room for
        // the platform limit even when the host has a long per-user TMPDIR.
        if socket
            && std::env::temp_dir().as_os_str().as_encoded_bytes().len() + prefix.len() + 6 + 28
                > 103
        {
            return builder.tempdir_in("/tmp").map_err(|_| Error::Storage);
        }
    }
    #[cfg(not(unix))]
    let _ = socket;
    builder.tempdir().map_err(|_| Error::Storage)
}
fn name(prefix: &str, key: &str) -> String {
    format!(
        "tuka-{prefix}-{}",
        &format!("{:x}", Sha256::digest(key.as_bytes()))[..12]
    )
}
pub(super) struct Active {
    manager: Arc<Manager>,
    key: String,
    group: Value,
    close_after: bool,
    session: Arc<Session>,
    worker: Mutex<Option<relay::Worker>>,
    lease: Arc<Lease>,
    finished: AtomicBool,
}
impl Active {
    async fn finish(&self, complete: bool) -> Option<&'static str> {
        if self.finished.load(Ordering::Acquire) {
            return None;
        }
        let mut failure = None;
        let s = &self.session;
        let mut keep = s.socket.is_none()
            && !(complete && self.close_after)
            && !self.manager.stop.is_cancelled();
        if let Some(bridge) = &s.bridge {
            if bridge.release(&self.lease).await.is_err() {
                failure = Some("浏览器控制权释放未确认");
                keep = false
            }
        }
        if keep {
            let mut idle = self.manager.idle.lock().unwrap();
            if !self.manager.stop.is_cancelled() {
                idle.insert(self.key.clone(), (s.clone(), Instant::now()));
            } else {
                keep = false;
            }
        }
        if !keep && !s.dispose(self.manager.stop.is_cancelled()).await && s.socket.is_some() {
            failure.get_or_insert("浏览器会话清理未确认");
        }
        self.worker.lock().unwrap().take();
        self.finished.store(true, Ordering::Release);
        failure
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        if self.finished.load(Ordering::Acquire) {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let session = self.session.clone();
            let lease = self.lease.clone();
            let worker = self.worker.lock().unwrap().take();
            handle.spawn(async move {
                if let Some(b) = &session.bridge {
                    let _ = b.release(&lease).await;
                }
                session.dispose(false).await;
                drop(worker);
            });
        }
    }
}
impl Controllers {
    pub async fn start_browser(&self) {
        let Some(desktop) = &self.desktop else { return };
        let m = &desktop.browser;
        m.hub.get_or_init(||async{
            let addr=std::env::var("TUKA_BROWSER_RELAY_ADDR").unwrap_or_default();
            let hub=relay::Hub::listen(&desktop.root,&addr,m.stop.child_token()).await;
            if hub.is_err(){log::warn!("browser extension relay unavailable, direct CDP and staged profiles are still available");}
            let weak=Arc::downgrade(m);
            let stop=m.stop.clone();
            tokio::spawn(async move{
                let mut poll=tokio::time::interval(Duration::from_secs(60));
                loop{
                    tokio::select!{_=stop.cancelled()=>break,_=poll.tick()=>{}}
                    let Some(m)=weak.upgrade()else{break};
                    m.reap(false).await;
                }
            });
            hub.ok()
        }).await;
    }
    pub async fn close_browser(&self) {
        if let Some(d) = &self.desktop {
            d.browser.stop.cancel();
            d.browser.reap(true).await;
        }
    }
    pub fn bridge_connected(&self) -> Option<bool> {
        self.desktop
            .as_ref()?
            .browser
            .hub
            .get()?
            .as_ref()
            .map(|h| !h.main.hello().kind.is_empty())
    }
    pub async fn browser(
        &self,
        parent: &Scope,
        id: &str,
        req: &Request,
        cancel: &CancellationToken,
    ) -> Result<Arc<Driver>> {
        let Some(desktop) = &self.desktop else {
            return self.driver(Device::Browser).ok_or(Error::Denied);
        };
        if req.require_live && !req.profile.trim().is_empty() {
            return Err(Error::Input);
        }
        self.start_browser().await;
        let m = &desktop.browser;
        let group = group::resolve(req);
        let title = group["title"].as_str().unwrap_or("Tuka");
        let hub = m.hub.get().and_then(|v| v.as_ref());
        let parallel = hub.filter(|h| {
            let hello = h.main.hello();
            req.profile.trim().is_empty() && req.accepts(&hello.kind) && hello.has("parallel_runs")
        });
        let group_key = if parallel.is_some() {
            title.into()
        } else {
            String::new()
        };
        let lease = desktop
            .runs
            .begin(
                parent,
                Device::Browser,
                format!("浏览器 · {title}"),
                group_key,
                cancel,
            )
            .await?;
        let shots = desktop.screenshots(parent, Device::Browser, id)?;
        let key = format!("{}\0{}", parent.user.trim(), parent.session.trim());
        let token = lease.token();
        let connect = async {
            let cli = profile::cli()?;
            let spec = profile::Spec::resolve(req)?;
            let worker = if let Some(hub) = parallel {
                let kind = hub.main.hello().kind;
                if !req.accepts(&kind) {
                    return Err(Error::Unsupported);
                }
                Some(hub.worker(&group, &kind).await?)
            } else {
                None
            };
            let session = m
                .open(&desktop.root, &key, cli, spec, req, worker.as_ref(), &lease)
                .await?;
            let active = Active {
                manager: m.clone(),
                key,
                group,
                close_after: req.close_after,
                session: session.clone(),
                worker: Mutex::new(worker),
                lease: lease.clone(),
                finished: AtomicBool::new(false),
            };
            if let Some(bridge) = &session.bridge {
                bridge.takeover()?;
                if let Err(e) = session.select_group(&active.group, &token).await
                    && session.socket.is_some()
                {
                    return Err(e);
                }
            }
            Ok(Arc::new(Driver {
                binary: session.cli.clone(),
                session: session.name.clone(),
                browser: session.spec.kind.clone(),
                profile: session.spec.profile.clone(),
                managed: Some(desktop::Managed {
                    journal: journal::Journal::open(&shots, id)?,
                    overlay: Default::default(),
                    lease: lease.clone(),
                    shots,
                    browser: Some(active),
                }),
                ..Default::default()
            }))
        };
        tokio::select! {
            biased;
            _=token.cancelled()=>Err(Error::Cancelled),
            result=connect=>result,
        }
    }
}
impl Manager {
    async fn reap(&self, all: bool) {
        let expired = {
            let mut m = self.idle.lock().unwrap();
            m.extract_if(|_, (_, last)| all || last.elapsed() > Duration::from_secs(1800))
                .map(|(_, v)| v.0)
                .collect::<Vec<_>>()
        };
        for s in expired {
            s.dispose(all).await;
        }
    }
}
impl Driver {
    fn active(&self) -> Option<&Active> {
        self.managed.as_ref()?.browser.as_ref()
    }
    pub fn browser_details(&self) -> (&str, bool, &str) {
        self.active()
            .map(|a| {
                (
                    a.session.mode(),
                    a.session.headed,
                    a.group["title"].as_str().unwrap_or_default(),
                )
            })
            .unwrap_or((LIVE, true, ""))
    }
    pub async fn finish_browser(&self, complete: bool) -> std::result::Result<bool, &'static str> {
        let Some(a) = self.active() else {
            return Ok(false);
        };
        if let Some(reason) = a.finish(complete).await {
            return Err(reason);
        }
        Ok(complete && a.close_after)
    }
}
// A cancel can arrive while agent-browser is still connecting. Revoke the
// extension grant even when there is no finished session to return to the caller.
struct Grant(Option<(Arc<relay::Bridge>, Arc<Lease>)>);
impl Drop for Grant {
    fn drop(&mut self) {
        if let Some((bridge, owner)) = self.0.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let _ = bridge.release(&owner).await;
            });
        }
    }
}
impl Manager {
    async fn open(
        &self,
        root: &Path,
        key: &str,
        cli: PathBuf,
        spec: profile::Spec,
        req: &Request,
        worker: Option<&relay::Worker>,
        lease: &Arc<Lease>,
    ) -> Result<Arc<Session>> {
        let active = req.profile.trim().is_empty();
        let headed = req.headed != Some(false);
        let token = lease.token();
        let hub = self.hub.get().and_then(|v| v.as_ref());
        let mut bridge = worker.map(|w| w.bridge.clone());
        if worker.is_none() {
            let existing = self.idle.lock().unwrap().remove(key);
            if let Some((old, _)) = existing {
                let upgrade =
                    active && headed && hub.is_some_and(|h| req.accepts(&h.main.hello().kind));
                if old.spec == spec && old.cli == cli {
                    match old.mode() {
                        STAGED if !req.require_live && !upgrade && old.headed == headed => {
                            let alive = old
                                .owned
                                .lock()
                                .await
                                .as_mut()
                                .is_some_and(|o| matches!(o.process.try_wait(), Ok(None)));
                            if alive {
                                return Ok(old);
                            }
                        }
                        LIVE if active
                            && !upgrade
                            && profile::discover(&spec.data).await.as_deref() == Some(&old.url) =>
                        {
                            return Ok(old);
                        }
                        _ => (),
                    }
                }
                old.dispose(false).await;
            }
            if active && let Some(hub) = hub {
                let b = &hub.main;
                let hello = b.hello();
                if hello.kind.is_empty() && hello.seen {
                    let _ = b.wait_connected(Duration::from_secs(3)).await;
                }
                if b.hello().kind.is_empty()
                    && headed
                    && req.accepts(&spec.kind)
                    && (hello.seen || spec.installed(&root.join("browser-extension")))
                {
                    let wake = {
                        let mut since = self.wake.lock().unwrap();
                        since.retain(|_, t| t.elapsed() < Duration::from_secs(15));
                        since.insert(spec.clone(), Instant::now()).is_none()
                    };
                    if wake {
                        spec.wake()
                    }
                    let _ = b.wait_connected(Duration::from_secs(10)).await;
                }
                if req.accepts(&b.hello().kind) && b.probe().await.is_ok() {
                    bridge = Some(b.clone());
                }
            }
        }
        if let Some(b) = bridge {
            let mut spec = spec.clone();
            spec.kind = b.hello().kind;
            if !req.accepts(&spec.kind) {
                return Err(Error::Denied);
            }
            let mut guard = Grant(Some((b.clone(), lease.clone())));
            b.grant(lease, false).await?;
            let socket = if worker.is_some() {
                Some(private_temp("tuka-ab-", true)?)
            } else {
                None
            };
            let session = Arc::new(Session {
                cli: cli.clone(),
                url: b.url(),
                name: name(
                    "ext",
                    &format!("{}\0{}", spec.kind, b.identity(worker.is_some())),
                ),
                spec,
                headed: true,
                bridge: Some(b.clone()),
                socket,
                owned: Default::default(),
            });
            let result = session.connect(&token).await;
            if result.is_ok() {
                guard.0.take();
                return Ok(session);
            }
            b.release(lease).await?;
            guard.0.take();
            if worker.is_some() {
                session.dispose(false).await;
                result?;
            }
        }
        if active && let Some(url) = profile::discover(&spec.data).await {
            let session = Arc::new(Session {
                cli: cli.clone(),
                url,
                name: name("live", &format!("{}\0{}", spec.kind, spec.data.display())),
                spec: spec.clone(),
                headed: true,
                bridge: None,
                socket: None,
                owned: Default::default(),
            });
            if session.connect(&token).await.is_ok() {
                return Ok(session);
            }
        }
        if req.require_live {
            return Err(Error::Unsupported);
        }
        let (url, owned) = profile::launch(&spec, headed).await?;
        let session = Arc::new(Session {
            cli,
            url,
            name: format!(
                "{}-{}",
                name("br", key),
                &uuid::Uuid::new_v4().simple().to_string()[..8]
            ),
            spec,
            headed,
            bridge: None,
            socket: None,
            owned: tokio::sync::Mutex::new(Some(owned)),
        });
        if let Err(e) = session.connect(&token).await {
            session.dispose(false).await;
            return Err(e);
        }
        Ok(session)
    }
}
