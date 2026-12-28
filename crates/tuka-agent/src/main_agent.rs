//! The local interactive profile. One owner per session, including while
//! parked on a question or while detached coding jobs are still running.
use crate::{
    CodingAgent,
    memory::Memory,
    steering::Steering,
    tasks::{Options, Tasks},
    work::Work,
};
use serde_json::Value;
use std::sync::Arc;
use tuka_runtime::{
    Access, Agent, Config, Documents, Error, Hook, Journal, Model, Permissions, Registry, Result,
    Session,
};
use tuka_tools::{
    CodingTools, CommandGrant, CurrentTime, declaration,
    questions::AskUser,
    skills::{Snapshot, Sources},
    vision::Vision,
    web::{Web, WebSearch},
};

pub const APP: &str = "tuka";

pub fn instance_owner() -> tuka_runtime::Scope {
    tuka_runtime::Scope {
        app: APP.into(),
        user: "local".into(),
        agent: "tuka_rust_host".into(),
        session: "config".into(),
    }
}
pub const PRIMARY: &str = "tuka_general_agent";

/// The host selects a fixed child route. No tool argument can redirect it.
#[derive(Clone)]
pub struct AgentRoute {
    pub images: bool,
    pub provider: String,
    pub model: Arc<dyn Model>,
    pub thinking: String,
    pub codex: bool,
}

#[derive(Clone)]
pub struct Local {
    pub thinking: String,
    pub coding: Option<AgentRoute>,
    pub browser: Option<AgentRoute>,
    pub computer: Option<AgentRoute>,
    pub sources: Sources,
    pub controllers: tuka_tools::control::Controllers,
    pub notebook: Option<Arc<tuka_tools::notebook::Directory>>,
    pub artifact_index: Option<Arc<tuka_store::Store>>,
    pub pause_artifact_writes: bool,
    pub exports: Option<Arc<tuka_tools::artifacts::Exports>>,
    pub commands: Vec<CommandGrant>,
    pub mcp: Arc<tuka_tools::mcp::Manager>,
    pub permissions: Permissions,
    pub codex: bool,
    pub images: bool,
    pub files: bool,
    pub max_image_dimension: Option<u32>,
    pub managed: bool,
    pub headless: bool,
    /// Creation-time channel profile, immutable across transports and permission changes.
    pub channel_session: bool,
    pub git: Option<Arc<tuka_tools::git::Reader>>,
    pub hosted: Vec<Value>,
    pub web: Arc<Web>,
    pub search: Option<Arc<WebSearch>>,
    pub writes: Arc<tokio::sync::Mutex<()>>,
    pub max_calls: u64,
    pub child_max_calls: u64,
    pub max_output_tokens: Option<u32>,
}
impl Local {
    pub fn new(sources: Sources) -> Self {
        Self {
            sources,
            controllers: Default::default(),
            exports: None,
            artifact_index: None,
            pause_artifact_writes: false,
            notebook: None,
            thinking: "auto".into(),
            coding: None,
            browser: None,
            computer: None,
            commands: vec![],
            mcp: Arc::default(),
            permissions: Permissions {
                interactive: true,
                ..Permissions::default()
            },
            codex: false,
            images: false,
            files: false,
            max_image_dimension: None,
            managed: false,
            headless: false,
            channel_session: false,
            git: None,
            hosted: vec![],
            web: Arc::default(),
            search: None,
            writes: Arc::default(),
            max_calls: 64,
            child_max_calls: 32,
            max_output_tokens: None,
        }
    }
}
pub struct MainAgent {
    pub thinking: String,
    pub agent: Agent,
    pub work: Arc<Work>,
    pub tasks: Tasks,
    pub steering: Arc<Steering>,
    pub snapshot: Arc<Snapshot>,
    pub memory: Arc<Memory>,
}

fn calendar(session: &Session, docs: &dyn Documents) -> Result<String> {
    const KEY: &str = "calendar.v1";
    if let Some(record) = docs.get(session.scope(), KEY)? {
        return String::from_utf8(record.body).map_err(|_| Error::Storage);
    }
    if session
        .entries()
        .iter()
        .any(|e| !matches!(e.change, tuka_runtime::Change::Saved(_)))
    {
        return Err(Error::Conflict);
    }
    let value = match docs.get(session.scope(), "calendar.saved")? {
        Some(doc) => String::from_utf8(doc.body).map_err(|_| Error::Storage)?,
        None => CurrentTime::calendar(),
    };
    docs.put(session.scope(), KEY, 0, value.as_bytes())?;
    Ok(value)
}

/// The product binary uses cmd/tukad's original BuildInstruction options.
/// The standalone profile and existing preview sessions keep their original
/// defaults. Bind the launch choice once so hot edits cannot rewrite it.
fn root_instruction(session: &Session, docs: &dyn Documents, local: &Local) -> Result<String> {
    const KEY: &str = "launcher.v1";
    let saved = docs.get(session.scope(), KEY)?;
    if saved.is_none() && (session.prefix().is_some() || (!local.managed && !local.headless)) {
        return Ok(if local
            .controllers
            .supports(tuka_tools::control::Device::Browser)
        {
            include_str!("../assets/main-browser-prefix.txt")
        } else {
            include_str!("../assets/main-prefix.txt")
        }
        .to_owned());
    }
    let initial = match saved {
        Some(v) => v.body,
        None => {
            // The third byte freezes the memory tool's existing instruction.
            // Earlier Rust previews did not include it.
            let bytes = vec![
                u8::from(local.headless),
                u8::from(local.permissions.memory),
                1,
            ];
            docs.put(session.scope(), KEY, 0, &bytes)?;
            bytes
        }
    };
    let (base, identity) = match initial.as_slice() {
        [0, 0..=1] | [0, 0..=1, 1] => (
            include_str!("../assets/desktop-instruction.txt"),
            include_str!("../assets/desktop-identity.txt"),
        ),
        [1, 0..=1] | [1, 0..=1, 1] => (
            include_str!("../assets/headless-instruction.txt"),
            include_str!("../assets/headless-identity.txt"),
        ),
        _ => return Err(Error::Storage),
    };
    let mut root = base.to_owned();
    if initial[1] == 1 {
        root += include_str!("../assets/memory-instruction.txt")
    }
    root += identity;
    if initial[1] == 1 && initial.get(2) == Some(&1) {
        root += include_str!("../assets/load-memory-instruction.txt");
    }
    Ok(root)
}
fn instruction(
    snapshot: &Snapshot,
    calendar: &str,
    mut root: String,
    channel: bool,
) -> Vec<String> {
    if snapshot.catalog().next().is_some() {
        root += include_str!("../assets/skill-prefix.txt");
        root += &snapshot.xml()
    }
    root.truncate(root.trim_end_matches('\n').len());
    root += "\n\n";
    root += calendar;
    let mut parts = vec![root, snapshot.workspace_instruction()];
    if !channel {
        parts.push(include_str!("../assets/work.txt").into())
    }
    parts
}
impl MainAgent {
    pub fn open<S: Documents + Journal + 'static>(
        session: &Session,
        store: Arc<S>,
        model: Arc<dyn Model>,
        local: &Local,
    ) -> Result<Self> {
        Self::bind(session, store, model, local, None)
    }
    /// Refresh a session's bindings at a turn boundary. Existing detached
    /// work and its receipt stream stay with that session.
    pub fn bind<S: Documents + Journal + 'static>(
        session: &Session,
        store: Arc<S>,
        model: Arc<dyn Model>,
        local: &Local,
        previous: Option<&Self>,
    ) -> Result<Self> {
        let owner = session.scope();
        if owner.app != APP
            || owner.agent != PRIMARY
            || (owner.user.starts_with("feishu:") && !local.channel_session)
        {
            return Err(Error::Denied);
        }
        if local.search.is_some() && local.hosted.iter().any(|v| v["type"] == "web_search") {
            return Err(Error::Config);
        }
        let snapshot = Arc::new(local.sources.persisted(session, store.as_ref())?);
        let day = calendar(session, store.as_ref())?;
        let mut cfg = Config::new(
            PRIMARY,
            instruction(
                &snapshot,
                &day,
                root_instruction(session, store.as_ref(), local)?,
                local.channel_session,
            ),
        );
        cfg.max_calls = local.max_calls;
        cfg.continuation_prompt = Some(crate::CONTINUATION_PROMPT);
        cfg.foreground = Some(crate::summary_policy(false, 0));
        cfg.max_output_tokens = local.max_output_tokens;
        cfg.hosted = local.hosted.clone();
        let mut registry = Registry::default();
        AskUser { interactive: true }.register(&mut registry)?;
        registry.register(
            declaration("current_time")?,
            Access::Read,
            true,
            Arc::new(CurrentTime),
        )?;
        registry.register(
            declaration("web_fetch")?,
            Access::Network,
            false,
            local.web.clone(),
        )?;
        let tools = CodingTools {
            desktop: local.sources.desktop,
            roots: local.sources.roots.clone(),
            denied: local.sources.denied.clone(),
            commands: local.commands.clone(),
        };
        let (executor, codex) = match &local.coding {
            Some(route) => (route.model.clone(), route.codex),
            None => (model.clone(), local.codex),
        };
        let coding = CodingAgent::new(
            executor,
            tools.clone(),
            &snapshot,
            codex,
            local.child_max_calls,
        )?;
        let work = Work::with_store(
            session,
            local.exports.clone(),
            local.artifact_index.clone(),
            local.pause_artifact_writes,
        )?;
        let mut tasks = Tasks::bind(
            session,
            coding,
            Options {
                permissions: Permissions {
                    write: local.permissions.write,
                    command: local.permissions.command,
                    ..Default::default()
                },
                sessions: Some(store.clone()),
                records: Some(store.clone()),
                logs: local.artifact_index.as_ref().and_then(|s| s.task_logs()),
                plans: if local.channel_session {
                    None
                } else {
                    Some(work.clone())
                },
                writes: local.writes.clone(),
            },
            previous.map(|p| &p.tasks),
        )?;
        tasks.attach_devices(local, model.clone());
        tools.register_with_background(
            &mut registry,
            local.codex,
            Some(Arc::new(tasks.clone())),
        )?;
        tasks.register_controls(&mut registry)?;
        let memory = Arc::new(
            Memory::new(owner, store)
                .with_directory(local.notebook.clone(), local.permissions.memory),
        );
        memory.register(&mut registry)?;
        let mcp = local.mcp.session(owner);
        mcp.register(&mut registry)?;
        if let Some(search) = &local.search {
            registry.register(
                declaration("web_search")?,
                Access::Network,
                false,
                search.clone(),
            )?;
        }
        // The product registry always declares inspect_image. A catalog
        // change only affects attachment admission, never the tool prefix.
        let vision = if local.managed || local.headless || local.images {
            let handler = Arc::new(Vision::with_access(
                owner.clone(),
                local.sources.desktop,
                &local.sources.roots,
                &local.sources.denied,
                local.web.clone(),
            )?);
            registry.register(
                declaration("inspect_image")?,
                Access::Read,
                false,
                handler.clone(),
            )?;
            Some(handler)
        } else {
            None
        };
        tasks.register_devices(&mut registry)?;
        snapshot.clone().register(&mut registry)?;
        // The original interactive work toolset includes coding_agent.
        // Bind the whole set once for the session's creation profile,
        // independent of the client, mode and current permissions.
        if local.channel_session {
            registry.serialize_writes(local.writes.clone())?;
        } else {
            work.register(&mut registry)?;
            tasks.register_coding(&mut registry)?;
        }
        let steering = Arc::new(Steering::new(owner.clone()));
        let mut agent = Agent::new(cfg, model, registry)?
            .with_hook(memory.clone())
            .with_hook(mcp)
            .with_hook(steering.clone());
        if let Some(vision) = vision {
            agent = agent.with_hook(vision)
        }
        agent = agent.with_hook(Arc::new(tasks.clone()));
        Ok(Self {
            agent,
            thinking: local.thinking.clone(),
            work,
            tasks,
            steering,
            snapshot,
            memory,
        })
    }
    pub fn with_hook(mut self, hook: Arc<dyn Hook>) -> Self {
        self.agent = self.agent.with_hook(hook);
        self
    }
}
/// Unchanged notices from daemon/internal/agentapp/sidechat.go. The
/// inherited prefix is immutable. Retry, resume and tool rounds never
/// append a second boundary to the same turn.
pub struct SideChat(pub tuka_store::queue::Fork);
impl Hook for SideChat {
    fn snapshot_source(&self) -> tuka_runtime::SnapshotSource {
        tuka_runtime::SnapshotSource::SideChat
    }
    fn before_input(
        &self,
        _: &tuka_runtime::RunContext<'_>,
        session: &Session,
        tail: &mut tuka_runtime::Tail,
    ) -> Result<()> {
        let boundary = self.0.boundary;
        let (parent, own) = session
            .entries()
            .split_at_checked(boundary)
            .ok_or(Error::Conflict)?;
        if let Some(last) = parent.last()
            && (last.id.0 != self.0.fork_after_event_id
                || last.inherited_from.as_deref() != Some(&self.0.parent_session_id))
        {
            return Err(Error::Conflict);
        }
        let mut reminder = parent.is_empty();
        for e in own.iter().rev() {
            match e.change {
                _ if e.is_input() => return Ok(()),
                tuka_runtime::Change::Saved(ref data) if data.checkpoint.is_some() => {
                    reminder = true;
                    break;
                }
                tuka_runtime::Change::Summary { .. } => {
                    reminder = true;
                    break;
                }
                _ => (),
            }
        }
        tail.text(if reminder {
            include_str!("../assets/side-chat-reminder.txt")
        } else {
            include_str!("../assets/side-chat-boundary.txt")
        })
    }
}
