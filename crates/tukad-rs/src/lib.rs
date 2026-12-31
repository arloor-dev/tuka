//! Tuka daemon. The Desktop sidecar and headless server share a Runtime,
//! durable sessions, model catalog and local / paired HTTP endpoints.
#![forbid(unsafe_code)]
mod api;
pub use api::pairing_ttl;
mod channels;
mod connections;
pub use connections::hosted;
pub mod discovery;
mod http;
mod idle;
mod remote;
mod retention;
mod run;
pub mod settings;
mod tape;
mod telemetry;
mod terminal;
mod title;
mod tunnel;
mod view;
mod worker;
use run::{RunCoordinator, RunResources, Slot};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tokio::sync::Semaphore;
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
    runs: RunCoordinator,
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
    instance: String,
    secret: [u8; 32],
    ticket_salt: [u8; 32],
    uploads: Arc<Semaphore>,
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
        let remote = remote::Remote::new(local.headless.then_some((&instance, token)));
        Ok(Arc::new(Self {
            runs: RunCoordinator::new(queue, RunResources::new()),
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
                secret: Sha256::digest(token.as_bytes()).into(),
                ticket_salt: {
                    let mut salt = [0; 32];
                    getrandom::fill(&mut salt).map_err(|_| Error::Storage)?;
                    salt
                },
                uploads: Arc::new(Semaphore::new(4)),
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
        &self.runs.shared.boot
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
            self.runs.shared.shutdown.clone(),
            std::time::Duration::from_secs(10),
        )
        .await
        .map_err(|_| Error::Transport)
    }
    pub async fn stopped(&self) {
        self.runs.shared.shutdown.cancelled().await
    }
    fn headless(&self) -> bool {
        self.local.headless
    }
    fn restart_enabled(&self) -> bool {
        self.profiles().settings.as_ref().is_some_and(|s| {
            if s.headless {
                s.external_managed_restart
            } else {
                self.local.managed
                    && s.sidecar
                    && std::env::var("TUKA_MANAGED_RESTART_V1").as_deref() == Ok("1")
            }
        })
    }
    pub fn stop(&self) {
        self.remote.revoke();
        if let Some(runs) = self.local.controllers.runs() {
            runs.close()
        }
        self.terminals.disable();
        self.runs.shared.shutdown.cancel()
    }
    pub async fn shutdown(&self) -> Result<()> {
        self.stop();
        self.terminals.shutdown().await;
        self.runs.shared.workers.close();
        self.runs.shared.workers.wait().await;
        let result = self.runs.shutdown_tasks().await;
        self.local.controllers.close_browser().await;
        if let Some(Some(telemetry)) = self.telemetry.get() {
            telemetry.clone().shutdown().await;
        }
        self.store.checkpoint()?;
        result
    }
    fn runtime(&self, slot: &Slot, session: &Session) -> Result<Arc<MainAgent>> {
        let mut inner = slot.profile.lock().map_err(|_| Error::Storage)?;
        let sid = &session.scope().session;
        // Read the generation first. A concurrent settings publication can
        // invalidate this binding, never label an older profile as current.
        let generation = self.config_generation.load(Ordering::Acquire);
        let profiles = self.profiles();
        let settings = profiles.settings.as_ref();
        let mut binding = run::Binding {
            generation: generation.wrapping_add(
                settings
                    .and_then(|s| s.mcp.as_ref())
                    .map_or(0, |m| m.generation()),
            ),
            catalog: settings.map_or(0, |s| s.catalog_generation()),
            selected: self.selected_from(sid, &profiles)?,
        };
        if let Some(main) = inner.as_ref()
            && binding.reusable(slot, session, main)
        {
            return Ok(main.clone());
        }
        if binding.selected.name.starts_with("responses-")
            && let Some(s) = settings
        {
            s.hosted_prefix(
                session,
                &mut binding.selected,
                &self.store,
                self.runs.queue.lane(sid)?.running(),
            )?;
        }
        binding.selected.local = self.for_session(sid, binding.selected.local)?;
        let main = binding.bind(
            slot,
            session,
            &self.runs,
            self.store.clone(),
            inner.as_deref(),
        )?;
        *inner = Some(main.clone());
        Ok(main)
    }
    fn for_session(&self, sid: &str, mut local: Local) -> Result<Local> {
        local.channel_session = self.runs.queue.channel_session(sid)?;
        if let Some(binding) = self.runs.queue.workspace(sid)? {
            let current = self.live_local();
            local.sources = current.sources.bound_project(&binding.roots)?;
            local.commands = local.sources.grants(&current.sources, &current.commands)?;
        }
        Ok(local)
    }
    fn session(&self, sid: &str) -> Result<Session> {
        self.runs.queue.lane(sid)?;
        if self.profiles().settings.is_some()
            && let Ok(selected) = self.selected(sid)
        {
            self.runs.queue.bind_history(
                sid,
                &selected.name,
                selected.model.route(),
                &selected.local.thinking,
            )?;
        }
        Session::open(self.runs.queue.scope(sid), self.store.clone())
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
