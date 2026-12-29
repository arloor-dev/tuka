//! Independent, explicitly invoked Coding Agent. CLI and subagent hosts
//! share the same execution path and structured completion report.
#![forbid(unsafe_code)]
mod device;
pub use device::control_task;
pub mod inspection;
pub mod main_agent;
pub mod memory;
mod report;
pub mod review;
pub mod steering;
pub mod tasks;
pub mod work;

pub use report::{CodingReport, Step, Verification};
use std::sync::Arc;
use tuka_runtime::{
    Agent, CancellationToken, Config, Error, Hook, Model, Policy, Registry, Result, Scope, Session,
    Turn, user_message,
};
use tuka_tools::{CodingTools, skills::Snapshot};
use uuid::Uuid;

// Verbatim provider suffix from daemon/adkcontextcompact/compaction.go.
const CONTINUATION_PROMPT: &str = "Continue processing previous requests as instructed. Exit or provide a summary if no more outputs are needed.";
pub use tuka_store::task_contract::CODING_AGENT as NAME;
/// Frozen first system part, including the existing identity suffix.
pub const CODING_PREFIX: &str = include_str!("../assets/coding-prefix.txt");

#[derive(Default, Clone)]
pub struct Task {
    pub task: String,
    pub scope_paths: Vec<String>,
    pub verify_commands: Vec<String>,
    /// Supplied by the host after resolving a permitted plan revision.
    pub plan: Option<String>,
}
impl Task {
    fn message(&self) -> Result<String> {
        if self.task.trim().is_empty() {
            return Err(Error::Input);
        }
        let mut message = format!("Task\n{}", self.task);
        if !self.scope_paths.is_empty() {
            message += &format!("\n\nScope\n{}", self.scope_paths.join("\n"));
        }
        if !self.verify_commands.is_empty() {
            message += &format!("\n\nVerification\n{}", self.verify_commands.join("\n"));
        }
        if let Some(plan) = self.plan.as_ref().filter(|p| !p.is_empty()) {
            message += &format!("\n\nImplementation Plan\n{plan}");
        }
        Ok(message)
    }
}

pub fn coding_scope(user: impl Into<String>) -> Scope {
    Scope {
        app: NAME.into(),
        user: user.into(),
        session: Uuid::new_v4().to_string(),
        agent: NAME.into(),
    }
}

pub struct CodingAgent {
    verifier: tuka_tools::FileVerifier,
    agent: Agent,
    model: String,
    max_calls: u64,
}

impl CodingAgent {
    pub fn new(
        model: Arc<dyn Model>,
        tools: CodingTools,
        snapshot: &Snapshot,
        codex: bool,
        max_calls: u64,
    ) -> Result<Self> {
        if tools.roots.as_slice() != snapshot.roots() {
            return Err(Error::Conflict);
        }
        let mut registry = Registry::default();
        let verifier = tools.register(&mut registry, codex)?;
        let mut cfg = Config::new(
            NAME,
            vec![CODING_PREFIX.into(), snapshot.workspace_instruction()],
        );
        cfg.max_calls = max_calls;
        cfg.continuation_prompt = Some(CONTINUATION_PROMPT);
        cfg.foreground = Some(summary_policy(true, 0));
        Ok(Self {
            verifier,
            model: model.route().model.clone(),
            max_calls,
            agent: Agent::new(cfg, model, registry)?,
        })
    }
    pub fn with_hook(mut self, hook: Arc<dyn Hook>) -> Self {
        self.agent = self.agent.with_hook(hook);
        self
    }
    pub async fn run(
        &self,
        session: &mut Session,
        task: &Task,
        policy: &dyn Policy,
        cancel: CancellationToken,
    ) -> Result<CodingReport> {
        if session.scope().app != NAME || session.scope().agent != NAME {
            return Err(Error::Conflict);
        }
        let mut turn = Turn::new(user_message(task.message()?), policy);
        turn.cancel = cancel;
        self.execute(session, turn, &task.verify_commands).await
    }
    /// Persist the verification contract before the first model request.
    /// Permissions themselves always come from the current host.
    pub async fn durable(
        &self,
        session: &mut Session,
        documents: &dyn tuka_runtime::Documents,
        task: Option<&Task>,
        policy: &dyn Policy,
        cancel: CancellationToken,
    ) -> Result<CodingReport> {
        if session.scope().app != NAME || session.scope().agent != NAME {
            return Err(Error::Conflict);
        }
        let (mut turn, verify) = if let Some(task) = task {
            let turn = Turn::new(user_message(task.message()?), policy);
            let body = serde_json::to_vec(&task.verify_commands).map_err(|_| Error::Input)?;
            documents.put(session.scope(), &format!("verify/{}", turn.run.0), 0, &body)?;
            (turn, task.verify_commands.clone())
        } else {
            let tuka_runtime::Recovery::Generate(cursor) = session.recovery()? else {
                return Err(Error::Unresolved);
            };
            let doc = documents
                .get(session.scope(), &format!("verify/{}", cursor.run.0))?
                .ok_or(Error::Conflict)?;
            let verify = serde_json::from_slice(&doc.body).map_err(|_| Error::Storage)?;
            (Turn::resume(cursor, policy), verify)
        };
        turn.cancel = cancel;
        self.execute(session, turn, &verify).await
    }
    async fn execute(
        &self,
        session: &mut Session,
        turn: Turn<'_>,
        verify: &[String],
    ) -> Result<CodingReport> {
        let start = session
            .entries()
            .iter()
            .rposition(|e| e.run != turn.run)
            .map_or(0, |i| i + 1);
        let result = self.agent.run(session, turn).await;
        Ok(
            CodingReport::from_turn(session, start, &self.model, verify, result, &self.verifier)
                .await,
        )
    }
}
/// Byte-for-byte snapshots of the existing cache-safe fork templates.
pub fn summary_policy(subagent: bool, retain_turns: usize) -> tuka_runtime::SummaryPolicy<'static> {
    tuka_runtime::SummaryPolicy {
        directive: if subagent {
            include_str!("../assets/summary-subagent.txt")
        } else {
            include_str!("../assets/summary.txt")
        },
        header: include_str!("../assets/continuation-header.txt"),
        retain_turns,
        timeout: std::time::Duration::from_secs(8 * 60),
    }
}

impl CodingAgent {
    pub async fn compact(
        &self,
        session: &mut Session,
        retain_turns: usize,
        cancel: CancellationToken,
    ) -> Result<bool> {
        if session.scope().app != NAME {
            return Err(Error::Conflict);
        }
        Ok(self
            .agent
            .compact(session, summary_policy(true, retain_turns), cancel)
            .await?
            .is_some())
    }
}
