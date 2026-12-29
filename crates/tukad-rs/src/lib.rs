//! Tuka daemon. The Desktop sidecar and headless server share a Runtime,
//! durable sessions, model catalog and local / paired HTTP endpoints.
#![forbid(unsafe_code)]
mod api;
pub use api::pairing_ttl;
mod channels;
mod connections;
pub use connections::hosted;
mod http;
mod idle;
mod remote;
mod retention;
pub mod settings;
mod tape;
mod telemetry;
mod terminal;
mod title;
mod tunnel;
mod view;
mod worker;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tokio::sync::{Semaphore, broadcast};
use tokio_util::task::TaskTracker;
use tuka_agent::main_agent::{APP, Local, MainAgent, PRIMARY};
use tuka_runtime::{
    CancellationToken, Documents, Error, Model, Result, Scope, Session, message::RunId,
};
use tuka_store::{
    Store,
    queue::{Lane, Queue},
};
use uuid::Uuid;

pub use api::router;
pub struct Host {
    services: Arc<Services>,
    queue: Queue,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    updates: broadcast::Sender<Arc<Notice>>,
}
// A private chat, group or topic gets its own FIFO, slot cache and events.
// All owners use the same lifecycle, permissions, capacity and live settings.
impl std::ops::Deref for Host {
    type Target = Services;
    fn deref(&self) -> &Services {
        &self.services
    }
}
pub struct Services {
    profiles: std::sync::RwLock<Arc<connections::Profiles>>,
    settings_gate: tokio::sync::Mutex<()>,
    config_generation: AtomicU64,
    store: Arc<Store>,
    terminals: Arc<terminal::Manager>,
    local: Local,
    boot: String,
    instance: String,
    secret: [u8; 32],
    ticket_salt: [u8; 32],
    workers: TaskTracker,
    capacity: Semaphore,
    uploads: Arc<Semaphore>,
    shutdown: CancellationToken,
    remote: remote::Remote,
    channels: channels::Channels,
    telemetry: std::sync::OnceLock<Option<Arc<telemetry::Telemetry>>>,
    restarting: AtomicBool,
    writes: tokio::sync::RwLock<()>,
    scanning: AtomicBool,
    retaining: AtomicBool,
}

pub(crate) struct Notice {
    kind: &'static str,
    value: Value,
}
#[derive(Default)]
struct Slot {
    scheduled: AtomicBool,
    used: AtomicU64,
    gate: Arc<tokio::sync::Mutex<()>>,
    finishing: tokio::sync::Mutex<()>,
    profile: Mutex<Option<Arc<MainAgent>>>,
    generation: AtomicU64,
    catalog_generation: AtomicU64,
    cancel: Mutex<Option<(RunId, CancellationToken)>>,
    summary: Mutex<Option<(u64, CancellationToken)>>,
    tape: Arc<tape::Tape>,
}

impl Slot {
    /// A terminal SSE frame or idle snapshot may already be visible while
    /// the worker is publishing its final notices. Wait only for that step,
    /// never for a model call, an active tool, or another control operation.
    async fn control_gate(&self) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        let _finishing = self.finishing.lock().await;
        self.gate
            .clone()
            .try_lock_owned()
            .map_err(|_| Error::Conflict)
    }
    fn touch(self: &Arc<Self>) -> Arc<Self> {
        self.used
            .store(tuka_store::queue::now_ms(), Ordering::Relaxed);
        self.clone()
    }
    fn idle(self: &Arc<Self>) -> bool {
        Arc::strong_count(self) == 1
            && !self.tape.subscribed()
            && self.gate.try_lock().is_ok()
            && self.profile.try_lock().is_ok_and(|profile| {
                profile.as_ref().is_none_or(|p| {
                    Arc::strong_count(p) == 1 && matches!(p.tasks.active(), Ok(false))
                })
            })
    }
    fn current(&self) -> Result<Option<Arc<MainAgent>>> {
        Ok(self.profile.lock().map_err(|_| Error::Storage)?.clone())
    }
    fn runtime(&self, host: &Host, session: &Session) -> Result<Arc<MainAgent>> {
        let mut inner = self.profile.lock().map_err(|_| Error::Storage)?;
        let generation = host.config_generation.load(Ordering::Acquire).wrapping_add(
            host.profiles()
                .settings
                .as_ref()
                .and_then(|s| s.mcp.as_ref())
                .map_or(0, |m| m.generation()),
        );
        let catalog = host
            .profiles()
            .settings
            .as_ref()
            .map_or(0, |s| s.catalog_generation());
        let mut selected = host.selected(&session.scope().session)?;
        if let Some(p) = &*inner {
            // A checkpoint invalidates the frozen prefix at the next safe
            // turn boundary. Never replace a live worker's task registry.
            let mark = session.snapshot_marker();
            if p.snapshot.checkpoint() == mark
                && self.generation.load(Ordering::Relaxed) == generation
                && self.catalog_generation.load(Ordering::Relaxed) == catalog
                && p.agent.route() == selected.model.route()
                && p.thinking == selected.local.thinking
            {
                return Ok(p.clone());
            }
        }
        if selected.name.starts_with("responses-")
            && let Some(s) = &host.profiles().settings
        {
            s.hosted_prefix(
                session,
                &mut selected,
                &host.store,
                host.queue.lane(&session.scope().session)?.running(),
            )?;
        }
        let local = host.for_session(&session.scope().session, selected.local)?;
        let main = MainAgent::bind(
            session,
            host.store.clone(),
            selected.model,
            &local,
            inner.as_deref(),
        )?
        .with_hook(self.tape.clone())
        .with_hook(Arc::new(worker::Observer {
            tape: self.tape.clone(),
            events: host.updates.clone(),
            boot: host.boot.clone(),
            queue: host.queue.clone(),
        }));
        let main = match host.queue.inherited(&session.scope().session)? {
            Some(info) => main.with_hook(Arc::new(tuka_agent::main_agent::SideChat(info))),
            None => main,
        };
        let main = Arc::new(main);
        self.tape.bind(&main)?;
        if inner.is_none() {
            host.task_events(main.tasks.book())?;
        }
        self.generation.store(generation, Ordering::Relaxed);
        self.catalog_generation.store(catalog, Ordering::Relaxed);
        *inner = Some(main.clone());
        Ok(main)
    }
    fn cancel(&self, id: &str) -> Result<()> {
        if let Some((run, token)) = &*self.cancel.lock().map_err(|_| Error::Storage)?
            && id == run.0
        {
            token.cancel();
        }
        Ok(())
    }
}
fn code(e: Error) -> &'static str {
    match e {
        Error::Quota => "quota_exhausted",
        Error::Auth => "authentication_failed",
        Error::Config => "configuration_error",
        Error::Extension => "extension_failed",
        Error::Input => "invalid_argument",
        Error::MediaMissing => e.run_code(),
        Error::Conflict => "conflict",
        Error::Storage => "storage_error",
        Error::Unresolved => "needs_review",
        Error::Denied => "forbidden",
        Error::Timeout => "timeout",
        Error::Cancelled => "cancelled",
        Error::Unsupported => "unsupported",
        Error::Rejected => "model_rejected",
        Error::RateLimit(_) | Error::Engine(tuka_runtime::KernelError::Overloaded) => {
            "rate_limited"
        }
        Error::ModelSwitch(_) | Error::NoCompactionSavings => e.run_code(),
        Error::ContextLimit => "context_exceeded",
        Error::OutputLimit => "output_limit",
        Error::Repetition => "repetition_loop",
        Error::Protocol | Error::Truncated => "provider_protocol",
        Error::Transport => "transport",
        Error::Engine(_) => "run_failed",
    }
}
impl Host {
    pub fn open(
        store: Arc<Store>,
        local: Local,
        model: Arc<dyn Model>,
        connection: String,
        token: &str,
    ) -> Result<Arc<Self>> {
        Self::with_connections(store, local, model, connection, token, vec![], vec![])
    }
    pub fn with_connections(
        store: Arc<Store>,
        mut local: Local,
        model: Arc<dyn Model>,
        connection: String,
        token: &str,
        routes: Vec<tuka_provider::preset::Loaded>,
        options: Vec<tuka_provider::preset::Choice>,
    ) -> Result<Arc<Self>> {
        if connection.trim().is_empty() || local.max_calls == 0 || local.child_max_calls == 0 {
            return Err(Error::Config);
        }
        Self::prepare(&mut local, token)?;
        // The directory is not a way to switch another workspace's conversations
        // to a different model connection. It binds to a single local profile.
        let mut binding =
            json!({"sources":local.sources,"connection":connection,"route":model.route()});
        if !matches!(local.thinking.as_str(), "" | "auto") {
            binding["thinking"] = json!(local.thinking)
        }
        if let Some(digest) = local.controllers.authority() {
            binding["controllers"] = json!(digest);
        }
        let alternates = connections::bind(&local, &connection, routes, &mut binding)?;
        let choices = connections::bind_choices(
            (&connection, &local, &model),
            &alternates,
            options,
            &mut binding,
        )?;
        let mut entries = alternates;
        entries.insert(
            connection.clone(),
            connections::Connection {
                local: local.clone(),
                model,
            },
        );
        let profiles = connections::Profiles {
            default: connection,
            entries,
            choices,
            settings: None,
        };
        Self::assemble(store, local, token, profiles, binding)
    }
    fn prepare(local: &mut Local, token: &str) -> Result<()> {
        if token.len() < 32
            || token.len() > 4096
            || !token.bytes().all(|b| b.is_ascii_graphic())
            || local.sources.roots.is_empty()
        {
            return Err(Error::Config);
        }
        if local.controllers.authority().is_some() && !local.managed {
            return Err(Error::Denied);
        }
        if local.sources.bundled.is_some() {
            use tuka_tools::control::Device;
            for (device, skill) in [
                (Device::Browser, "agent-browser"),
                (Device::Computer, "computer-use"),
            ] {
                if !local.controllers.supports(device) {
                    local.sources.excluded_builtins.insert(skill.to_owned());
                }
            }
        }
        Ok(())
    }
    fn assemble(
        store: Arc<Store>,
        local: Local,
        token: &str,
        profiles: connections::Profiles,
        binding: Value,
    ) -> Result<Arc<Self>> {
        let shared = profiles.settings.is_none()
            || std::env::var("TUKA_SESSION_RUNS_V1").map_or(true, |v| v.is_empty() || v == "1");
        let queue = Queue::new(store.clone(), APP, "local", PRIMARY)?
            .with_shared_runs(shared)
            .with_mcp_authority(local.mcp.authority().filter(|_| local.permissions.mcp));
        let owner = tuka_agent::main_agent::instance_owner();
        const KEY: &str = "instance.v1";
        let instance = if let Some(record) = store.get(&owner, KEY)? {
            let v: Value = serde_json::from_slice(&record.body).map_err(|_| Error::Storage)?;
            if v["binding"] != binding {
                return Err(Error::Conflict);
            }
            v["id"].as_str().ok_or(Error::Storage)?.to_owned()
        } else {
            let id = match &profiles.settings {
                Some(s) => remote::instance(&s.dir, None)?,
                None => Uuid::new_v4().to_string(),
            };
            let body = json!({"id":id,"binding":binding}).to_string();
            store.put(&owner, KEY, 0, body.as_bytes())?;
            id
        };
        if let Some(s) = &profiles.settings
            && remote::instance(&s.dir, Some(&instance))? != instance
        {
            return Err(Error::Conflict);
        }
        queue.recover()?;
        let remote = remote::Remote::new(local.headless.then_some((&instance, &token)));
        Ok(Arc::new(Self {
            queue,
            slots: Mutex::default(),
            updates: broadcast::channel(256).0,
            services: Arc::new(Services {
                terminals: terminal::Manager::new(
                    profiles
                        .settings
                        .as_ref()
                        .is_some_and(|s| s.terminal_enabled()),
                ),
                profiles: std::sync::RwLock::new(Arc::new(profiles)),
                settings_gate: Default::default(),
                config_generation: AtomicU64::new(1),
                store,
                local,
                instance,
                boot: Uuid::new_v4().to_string(),
                secret: Sha256::digest(token.as_bytes()).into(),
                ticket_salt: {
                    let mut salt = [0; 32];
                    getrandom::fill(&mut salt).map_err(|_| Error::Storage)?;
                    salt
                },
                workers: TaskTracker::new(),
                capacity: Semaphore::new(16),
                uploads: Arc::new(Semaphore::new(4)),
                shutdown: CancellationToken::new(),
                remote,
                channels: channels::Channels::new()?,
                telemetry: Default::default(),
                restarting: AtomicBool::new(false),
                writes: Default::default(),
                scanning: AtomicBool::new(false),
                retaining: AtomicBool::new(false),
            }),
        }))
    }
    pub fn boot_id(&self) -> &str {
        &self.boot
    }
    pub fn instance_id(&self) -> &str {
        &self.instance
    }
    pub async fn start_browser(&self) {
        self.local.controllers.start_browser().await;
    }
    pub async fn serve(self: &Arc<Self>, socket: tokio::net::TcpListener) -> Result<()> {
        http::serve(
            socket,
            router(self.clone()),
            self.shutdown.clone(),
            std::time::Duration::from_secs(10),
        )
        .await
        .map_err(|_| Error::Transport)
    }
    pub async fn stopped(&self) {
        self.shutdown.cancelled().await
    }
    fn headless(&self) -> bool {
        self.local.headless
    }
    fn restart_enabled(&self) -> bool {
        self.local.managed
            && self.profiles().settings.as_ref().is_some_and(|s| s.sidecar)
            && std::env::var("TUKA_MANAGED_RESTART_V1").as_deref() == Ok("1")
    }
    pub fn stop(&self) {
        self.remote.revoke();
        if let Some(runs) = self.local.controllers.runs() {
            runs.close()
        }
        self.terminals.disable();
        self.shutdown.cancel()
    }
    pub async fn shutdown(&self) -> Result<()> {
        self.stop();
        self.terminals.shutdown().await;
        self.workers.close();
        self.workers.wait().await;
        let all = self
            .slots
            .lock()
            .map_err(|_| Error::Storage)?
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut result = Ok(());
        for slot in all {
            if let Some(profile) = slot.current()?
                && let Err(e) = profile.tasks.shutdown().await
            {
                result = Err(e)
            }
        }
        self.local.controllers.close_browser().await;
        if let Some(Some(telemetry)) = self.telemetry.get() {
            telemetry.clone().shutdown().await;
        }
        self.store.checkpoint()?;
        result
    }
    fn slot(&self, sid: &str) -> Result<Arc<Slot>> {
        if sid.is_empty()
            || sid.len() > 128
            || !sid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(Error::Input);
        }
        if let Some(slot) = self.slots.lock().map_err(|_| Error::Storage)?.get(sid) {
            return Ok(slot.touch());
        }
        self.queue.lane(sid)?;
        let mut slots = self.slots.lock().map_err(|_| Error::Storage)?;
        // A slot is a cache of durable state. Live workers and readers pin
        // theirs. Only idle sessions can be evicted, including stale tapes.
        if !slots.contains_key(sid) {
            while slots.len() >= 24 {
                let Some(key) = slots
                    .iter()
                    .filter(|(_, s)| s.idle())
                    .min_by_key(|(_, s)| s.used.load(Ordering::Relaxed))
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                slots.remove(&key);
            }
        }
        Ok(slots.entry(sid.to_string()).or_default().touch())
    }
    fn for_session(&self, sid: &str, mut local: Local) -> Result<Local> {
        local.channel_session = self.queue.channel_session(sid)?;
        if let Some(binding) = self.queue.workspace(sid)? {
            let current = self.live_local();
            local.sources = current.sources.bound_project(&binding.roots)?;
            local.commands = local.sources.grants(&current.sources, &current.commands)?;
        }
        Ok(local)
    }
    fn session(&self, sid: &str) -> Result<Session> {
        self.queue.lane(sid)?;
        if self.profiles().settings.is_some()
            && let Ok(selected) = self.selected(sid)
        {
            self.queue.bind_history(
                sid,
                &selected.name,
                selected.model.route(),
                &selected.local.thinking,
            )?;
        }
        Session::open(self.queue.scope(sid), self.store.clone())
    }
    fn changed(&self, lane: &Lane) {
        if self.queue.shared_runs() {
            worker::publish_lane(&self.queue, &self.updates, &self.boot, lane);
        }
        if let Ok(slot) = self.slot(&lane.session) {
            if let Ok(active) = slot.summary.lock()
                && let Some((revision, token)) = &*active
                && (*revision != lane.revision || !lane.idle_ready())
            {
                token.cancel()
            }
            slot.tape.changed()
        }
    }
    fn publish(&self, kind: &'static str, mut value: Value) {
        if kind == "run_finished"
            && value["source"] != "manual_compaction"
            && value["status"] != "cancelled"
            && let Some(sid) = value["sessionId"].as_str()
            && let Ok(title) = self.queue.title(sid)
            && !title.trim().is_empty()
        {
            value["sessionTitle"] = json!(title);
        }
        if matches!(kind, "session_updated" | "run_started" | "run_finished")
            && let Some(sid) = value["sessionId"].as_str()
            && let Ok(Some(side)) = self.queue.inherited(sid)
        {
            value["parentSessionId"] = json!(side.parent_session_id)
        }
        let _ = self.updates.send(Arc::new(Notice { kind, value }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn controls_wait_for_terminal_notices_but_never_queue_behind_active_work() {
        let slot = Slot::default();
        let running = slot.gate.lock().await;
        assert!(matches!(
            futures_util::poll!(Box::pin(slot.control_gate())),
            std::task::Poll::Ready(Err(Error::Conflict))
        ));

        let finishing = slot.finishing.lock().await;
        let control = slot.control_gate();
        tokio::pin!(control);
        assert!(futures_util::poll!(&mut control).is_pending());
        drop(running);
        drop(finishing);
        let _accepted = control.await.unwrap();
        assert!(matches!(slot.control_gate().await, Err(Error::Conflict)));
    }
}
