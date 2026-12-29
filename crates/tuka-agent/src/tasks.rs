//! Explicitly authorized in-process coding children. Workers can only
//! publish to their own session and task record. Only an active parent
//! invocation can read a result into the parent model's history.
mod delivery;
mod retention;
pub use retention::{Eviction, Retention};
mod inline;
mod saved;
mod state;
use base64::{Engine as _, engine::general_purpose::STANDARD};
pub use state::View;
use state::{Caller, State};
use tuka_store::desktop::logs::{Capture, LogInfo, TaskLogs};

use crate::{CodingAgent, CodingReport, NAME, Task};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tuka_runtime::{
    Access, CancellationToken, Change, Documents, Error, Hook, Journal, Permissions, Registry,
    Result, RunContext, Scope, Session, Signal, Tool, ToolContext, ToolResult, Usage, async_trait,
    message::{CallId, Content, MessageId, Output, RunId, TaskId},
};
use tuka_runtime::{Outcome, Policy};
use tuka_tools::{AuthorizedCommand, Background, CommandLogs, declaration};

use crate::device;
use tuka_runtime::{
    Request, Tail,
    message::{Message, Role},
};
use tuka_tools::control::{Device, Selected};
pub fn child_name(tool: &str) -> Option<&'static str> {
    if tool == "coding_agent" {
        Some(NAME)
    } else {
        Device::named(tool).map(Device::agent)
    }
}

enum Work {
    Control(device::Job),
    Coding(Task),
    Shell(AuthorizedCommand, CommandLogs),
}
enum Completed {
    Control(device::Response),
    Coding(Box<CodingReport>),
    Shell(Value),
}
use uuid::Uuid;

const KEY: &str = "coding-tasks.v1";

/// The artifact service resolves exact plan revisions under the parent
/// identity. Paths or arbitrary plan text from a model are never accepted.
pub trait Plans: Send + Sync {
    fn read_plan(&self, scope: &Scope, id: &str, revision: Option<i64>) -> Result<String>;
}

#[derive(Default)]
pub struct Options {
    pub permissions: Permissions,
    pub sessions: Option<Arc<dyn Journal>>,
    pub records: Option<Arc<dyn Documents>>,
    pub logs: Option<Arc<TaskLogs>>,
    pub plans: Option<Arc<dyn Plans>>,
    /// Reuse this lease across parents operating on the same roots.
    pub writes: Arc<AsyncMutex<()>>,
}

struct Book {
    state: State,
    revision: u64,
    unavailable: bool,
    tokens: HashMap<TaskId, CancellationToken>,
    logs: HashMap<TaskId, CommandLogs>,
    inline: HashMap<TaskId, (View, CommandLogs)>,
    images: HashMap<TaskId, Vec<Selected>>,
    ready: Vec<(RunId, Selected)>,
    closed: bool,
}
/// Transient child activity. Preview deltas never advance a task's revision
/// and are not persisted in its report.
pub struct ChildActivity<'a> {
    pub task: View,
    pub signal: &'a Signal<'a>,
    pub child_revision: u64,
    pub compaction: Option<Value>,
}
type ActivityHandler = dyn Fn(ChildActivity<'_>) + Send + Sync;

pub struct TaskBook {
    scope: Scope,
    book: Mutex<Book>,
    records: Option<Arc<dyn Documents>>,
    changed: watch::Sender<u64>,
    activity: OnceLock<Box<ActivityHandler>>,
}
impl TaskBook {
    fn read<T>(&self, f: impl FnOnce(&Book) -> Result<T>) -> Result<T> {
        let book = self.book.lock().map_err(|_| Error::Storage)?;
        if book.unavailable {
            return Err(Error::Storage);
        }
        f(&book)
    }
    /// Keep state, persistence and notification ordered. Failure to commit
    /// disables this owner until it is explicitly reopened and reconciled.
    fn edit<T>(&self, f: impl FnOnce(&mut Book) -> Result<T>) -> Result<T> {
        let mut b = self.book.lock().map_err(|_| Error::Storage)?;
        if b.unavailable {
            return Err(Error::Storage);
        }
        let value = f(&mut b)?;
        let committed = if let Some(documents) = &self.records {
            serde_json::to_vec(&b.state)
                .map_err(|_| Error::Storage)
                .and_then(|body| documents.put(&self.scope, KEY, b.revision, &body))
        } else {
            Ok(b.revision + 1)
        };
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
        match committed {
            Ok(rev) => {
                b.revision = rev;
                Ok(value)
            }
            Err(e) => {
                b.unavailable = true;
                for token in b.tokens.values() {
                    token.cancel();
                }
                Err(e)
            }
        }
    }
}
impl Hook for TaskBook {
    fn observe(&self, ctx: &RunContext<'_>, signal: &Signal<'_>) {
        if ctx.scope.user != self.scope.user || ctx.scope.app != ctx.scope.agent {
            return;
        }
        let id = TaskId(ctx.scope.session.clone());
        let Ok(mut b) = self.book.lock() else { return };
        let Some(job) = b.state.jobs.get_mut(&id).filter(|j| j.active()) else {
            return;
        };
        if child_name(&job.view.tool) != Some(ctx.scope.agent.as_str()) {
            return;
        }
        let client = job.client_report.get_or_insert_with(
            || json!({"subagent_session_id":id,"subagent_app_name":ctx.scope.agent,"step_records":[]}),
        );
        let mut changed = true;
        match signal {
            Signal::ToolStarted(call) => {
                job.view.step += 1;
                // Live activity on the public task does not include arguments.
                job.view.action = call.name.clone();
                if let Some(records) = client["step_records"].as_array_mut() {
                    let args: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
                    records.push(json!(crate::Step::from_call(job.view.step, call, &args)));
                }
            }
            Signal::Compacting { count, measured } => {
                let n = client["compaction"]["count"].as_u64().unwrap_or_default();
                client["compaction"] = json!({"status":"compacting","count":n,"eventCount":count});
                if let Some(value) = measured {
                    client["compaction"]["budgetBefore"] = json!(value);
                }
            }
            Signal::CompactionFailed(e) => {
                client["compaction"]["status"] = json!("failed");
                client["compaction"]["error"] = json!(e.to_string());
            }
            Signal::Committed(e) => {
                job.child_revision = e.revision;
                match e.change {
                    Change::Summary {
                        usage, event_count, ..
                    } => {
                        let n = client["compaction"]["count"].as_u64().unwrap_or_default() + 1;
                        client["compaction"] =
                            json!({"count":n,"status":"completed","eventCount":event_count});
                        job.live_usage.add(usage);
                    }
                    Change::Model { usage, .. } => job.live_usage.add(usage),
                    _ => changed = false,
                }
                if changed {
                    job.view.usage = crate::report::usage(job.live_usage);
                }
            }
            Signal::Preview(..) if job.view.tool == "coding_agent" => changed = false,
            _ => return,
        }
        if changed {
            job.view.revision += 1;
            self.changed.send_modify(|n| *n = n.wrapping_add(1));
        }
        if let Some(publish) = self.activity.get() {
            let activity = ChildActivity {
                task: job.view.clone(),
                child_revision: job.child_revision,
                signal,
                compaction: client.get("compaction").cloned(),
            };
            drop(b);
            publish(activity);
        }
    }
}

impl TaskBook {
    pub fn on_activity(
        &self,
        publish: impl Fn(ChildActivity<'_>) + Send + Sync + 'static,
    ) -> Result<()> {
        self.activity
            .set(Box::new(publish))
            .map_err(|_| Error::Conflict)
    }
    /// Reads never reconstruct executors or restart a persisted task.
    pub fn snapshot(scope: &Scope, records: Arc<dyn Documents>) -> Result<Arc<Self>> {
        Self::load(scope.clone(), Some(records))
    }
    fn load(scope: Scope, records: Option<Arc<dyn Documents>>) -> Result<Arc<Self>> {
        let (state, revision) = match records
            .as_ref()
            .map(|d| d.get(&scope, KEY))
            .transpose()?
            .flatten()
        {
            Some(d) => (State::restore(&scope, &d.body)?, d.revision),
            None => (State::new(scope.clone()), 0),
        };
        let shared = Arc::new(Self {
            scope,
            book: Mutex::new(Book {
                state,
                revision,
                unavailable: false,
                tokens: HashMap::new(),
                logs: HashMap::new(),
                inline: HashMap::new(),
                images: HashMap::new(),
                ready: vec![],
                closed: false,
            }),
            records,
            changed: watch::channel(0).0,
            activity: OnceLock::new(),
        });
        Ok(shared)
    }
}
impl std::ops::Deref for Tasks {
    type Target = TaskBook;
    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}
#[derive(Clone)]
pub struct Tasks {
    shared: Arc<TaskBook>,
    options: Arc<Options>,
    coding: Arc<CodingAgent>,
    devices: Option<Arc<device::Devices>>,
}
impl Tasks {
    pub fn open(parent: &Session, agent: CodingAgent, options: Options) -> Result<Self> {
        Self::bind(parent, agent, options, None)
    }
    pub fn book(&self) -> &Arc<TaskBook> {
        &self.shared
    }
    // Rebuilding model and tool bindings must not recover live workers as
    // crashed tasks. A task keeps the options under which it was launched.
    pub(crate) fn bind(
        parent: &Session,
        agent: CodingAgent,
        options: Options,
        previous: Option<&Tasks>,
    ) -> Result<Self> {
        let scope = parent.scope();
        if scope.agent == NAME || options.permissions.delegate {
            return Err(Error::Config);
        }
        let shared = if let Some(prior) = previous {
            if &prior.shared.scope != scope
                || !matches!((&prior.shared.records,&options.records),(Some(a),Some(b)) if Arc::ptr_eq(a,b))
            {
                return Err(Error::Conflict);
            }
            prior.shared.clone()
        } else {
            TaskBook::load(scope.clone(), options.records.clone())?
        };
        let tasks = Self {
            coding: Arc::new(agent.with_hook(shared.clone())),
            shared,
            options: Arc::new(options),
            devices: None,
        };
        if previous.is_none() {
            tasks.recover(parent)?;
        }
        Ok(tasks)
    }
    fn recover(&self, parent: &Session) -> Result<()> {
        let needs = self.shared.read(|b| {
            Ok(b.state
                .jobs
                .values()
                .any(|j| j.active() || j.claim.is_some()))
        })?;
        if !needs {
            return Ok(());
        }
        self.shared.edit(|b| b.state.recover(parent.entries()))
    }
    pub(crate) fn attach_devices(
        &mut self,
        local: &crate::main_agent::Local,
        model: Arc<dyn tuka_runtime::Model>,
    ) {
        if local.controllers.authority().is_some() || local.controllers.managed() {
            self.devices = Some(Arc::new(device::Devices::from_local(local, model)))
        }
    }
    pub(crate) fn register_devices(&self, registry: &mut Registry) -> Result<()> {
        if let Some(devices) = &self.devices {
            for d in [Device::Browser, Device::Computer] {
                if devices.configured.supports(d) {
                    registry.register(
                        declaration(d.parent())?,
                        Access::Control,
                        false,
                        Arc::new(self.clone()),
                    )?;
                }
            }
        }
        Ok(())
    }
    pub fn register_coding(&self, registry: &mut Registry) -> Result<()> {
        registry.serialize_writes(self.options.writes.clone())?;
        registry.register(
            declaration("coding_agent")?,
            Access::Delegate,
            false,
            Arc::new(self.clone()),
        )
    }
    pub fn register_controls(&self, registry: &mut Registry) -> Result<()> {
        for name in ["await_task", "cancel_task"] {
            registry.register(
                declaration(name)?,
                Access::Read,
                false,
                Arc::new(self.clone()),
            )?;
        }
        Ok(())
    }
}
impl TaskBook {
    /// Prepare the task side of a leased history edit, without changing
    /// the in-memory book until the journal and task CAS have both committed.
    pub fn retirement(
        &self,
        entries: &[tuka_runtime::Entry],
    ) -> Result<Option<tuka_store::queue::Retirement>> {
        self.read(|b| {
            if !b.tokens.is_empty() || b.state.jobs.values().any(|j| j.active()) {
                return Err(Error::Conflict);
            }
            if b.revision == 0 {
                return Ok(None);
            }
            let runs = entries.iter().map(|e| &e.run).collect();
            let mut state = b.state.clone();
            let children = state.retain(&runs);
            let retained = serde_json::to_vec(&state).map_err(|_| Error::Storage)?;
            Ok(Some(tuka_store::queue::Retirement {
                name: KEY,
                revision: b.revision,
                retained,
                children,
            }))
        })
    }
    pub fn active(&self) -> Result<bool> {
        self.read(|b| Ok(!b.tokens.is_empty() || b.state.jobs.values().any(|j| j.active())))
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
    pub fn list(&self) -> Result<Vec<View>> {
        self.read(|b| {
            let mut views = b
                .state
                .jobs
                .values()
                .filter(|j| j.background)
                .map(|j| {
                    let mut view = j.view.clone();
                    if let Some(logs) = b.logs.get(&view.task_id) {
                        [view.stdout_bytes, view.stderr_bytes] = logs.counts();
                    }
                    view
                })
                .collect::<Vec<_>>();
            views.sort_by_key(|j| j.started_at);
            Ok(views)
        })
    }
    /// Client snapshots are independent of result delivery to the model.
    /// Unknown IDs and IDs belonging to other sessions look identical.
    pub fn subagent_updates(&self, ids: &[TaskId]) -> Result<Vec<Value>> {
        self.read(|b| Ok(ids.iter().map(|id| {
            if let Some(job)=b.state.jobs.get(id).filter(|j| j.background && child_name(&j.view.tool).is_some()) {
                job.update()
            } else {
                json!({"sessionId":self.scope.session,"taskId":id,"status":"expired","completed":true,
                    "result":{"task_id":id,"background":true,"completed":true,"status":"expired","summary":"后台子代理执行记录已过期。"}})
            }
        }).collect()))
    }
    /// Resolve the exact occurrence. Providers may reuse call IDs across
    /// model requests in the same invocation.
    pub fn client_result(&self, run: &str, anchor: &str, call: &str) -> Result<Option<Value>> {
        self.read(|b| {
            Ok(b.state
                .jobs
                .values()
                .find(|j| {
                    child_name(&j.view.tool).is_some()
                        && j.creator.run.0 == run
                        && j.creator.anchor.0 == anchor
                        && j.creator.call.0 == call
                })
                .and_then(|job| {
                    if job.background {
                        Some(job.update()["result"].take())
                    } else {
                        job.client_report.clone()
                    }
                }))
        })
    }
    pub fn child(&self, id: &TaskId) -> Result<View> {
        self.read(|b| {
            b.state
                .jobs
                .get(id)
                .filter(|j| child_name(&j.view.tool).is_some())
                .map(|j| j.view.clone())
                .or_else(|| b.state.children.get(id).cloned())
                .ok_or(Error::Denied)
        })
    }
    pub fn cancel(&self, id: &TaskId) -> Result<View> {
        self.edit(|b| {
            let job = b
                .state
                .jobs
                .get_mut(id)
                .filter(|j| j.background)
                .ok_or(Error::Denied)?;
            if let Some(token) = b.tokens.get(id)
                && job.active()
            {
                token.cancel();
                job.view.status = "cancelling".into();
                job.view.revision += 1;
            }
            Ok(job.view.clone())
        })
    }
}
impl Tasks {
    pub async fn shutdown(&self) -> Result<()> {
        let mut updates = self.subscribe();
        {
            let mut book = self.shared.book.lock().map_err(|_| Error::Storage)?;
            book.closed = true;
            for token in book.tokens.values() {
                token.cancel();
            }
        }
        while !self
            .shared
            .book
            .lock()
            .map_err(|_| Error::Storage)?
            .tokens
            .is_empty()
        {
            updates.changed().await.map_err(|_| Error::Storage)?;
        }
        self.shared.read(|_| Ok(()))
    }

    async fn worker(
        &self,
        id: &TaskId,
        task: Work,
        token: CancellationToken,
    ) -> Result<(Completed, Usage)> {
        if token.is_cancelled() {
            return Err(Error::Cancelled);
        }
        self.shared.edit(|b| b.state.begin(id))?;
        if let Work::Shell(job, logs) = task {
            let result = job.run(&token, logs).await;
            if result.outcome == Outcome::Interrupted && !token.is_cancelled() {
                return Err(Error::Unresolved);
            }
            if token.is_cancelled() {
                return Err(Error::Cancelled);
            }
            return Ok((Completed::Shell(result.body), Usage::default()));
        }
        let name = match &task {
            Work::Coding(_) => NAME,
            Work::Control(job) => job.device.agent(),
            Work::Shell(..) => unreachable!(),
        };
        let scope = Scope {
            app: name.into(),
            agent: name.into(),
            user: self.shared.scope.user.clone(),
            session: id.0.clone(),
        };
        let mut session = if let Some(j) = &self.options.sessions {
            Session::open(scope, j.clone())?
        } else {
            Session::new(scope)?
        };
        if session.revision() != 0 {
            return Err(Error::Conflict);
        }
        let result = match task {
            Work::Coding(task) => Completed::Coding(Box::new(
                self.coding
                    .run(&mut session, &task, &self.options.permissions, token)
                    .await?,
            )),
            Work::Control(job) => Completed::Control(
                self.devices
                    .as_ref()
                    .ok_or(Error::Denied)?
                    .run(
                        job,
                        &self.shared.scope,
                        &mut session,
                        self.shared.clone(),
                        token,
                    )
                    .await?,
            ),
            Work::Shell(..) => unreachable!(),
        };
        let mut usage = Usage::default();
        for entry in session.entries() {
            if let Change::Model { usage: u, .. } | Change::Summary { usage: u, .. } = entry.change
            {
                usage.add(u);
            }
        }
        Ok((result, usage))
    }

    async fn start(&self, ctx: &ToolContext<'_>) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            task: String,
            plan_artifact_id: Option<String>,
            plan_revision: Option<i64>,
            scope_paths: Option<Vec<String>>,
            verify_commands: Option<Vec<String>>,
            background: Option<bool>,
        }
        if ctx.run.origin.plan || !ctx.run.origin.coding_requested {
            return Err(Error::Denied);
        }
        let input: Input = serde_json::from_str(&ctx.call.arguments).map_err(|_| Error::Input)?;
        if input.task.trim().is_empty() || input.plan_revision.is_some_and(|r| r < 0) {
            return Err(Error::Input);
        }
        let plan = match input.plan_artifact_id {
            Some(id) if !id.trim().is_empty() => Some(
                self.options
                    .plans
                    .as_ref()
                    .ok_or(Error::Denied)?
                    .read_plan(ctx.run.scope, &id, input.plan_revision)?,
            ),
            _ if input.plan_revision.is_some() => return Err(Error::Input),
            _ => None,
        };
        let task = Task {
            task: input.task,
            plan,
            scope_paths: input.scope_paths.unwrap_or_default(),
            verify_commands: input.verify_commands.unwrap_or_default(),
        };
        if input.background == Some(true) && !ctx.run.origin.async_tasks {
            return Err(Error::Denied);
        }
        self.launch(
            ctx,
            Work::Coding(task),
            input.background.unwrap_or(ctx.run.origin.async_tasks),
        )
        .await
    }

    async fn launch(&self, ctx: &ToolContext<'_>, task: Work, background: bool) -> Result<Value> {
        if ctx.run.scope != &self.shared.scope
            || ctx.run.origin.plan
            || ctx.run.cancel.is_cancelled()
        {
            return Err(Error::Denied);
        }
        let caller = Caller::new(ctx);
        let id = TaskId(Uuid::new_v4().to_string());
        let token = ctx.run.cancel.child_token();
        let receipt = self
            .shared
            .edit(|b| {
                if b.closed {
                    return Err(Error::Cancelled);
                }
                let mut receipt = b.state.reserve(
                    id.clone(),
                    caller.clone(),
                    background,
                    self.coding.max_calls,
                    &task,
                )?;
                b.state.jobs.get_mut(&id).ok_or(Error::Conflict)?.remote =
                    ctx.run.origin.remote_lease.is_some();
                if let Work::Shell(_, logs) = &task {
                    if let Some(root) = &self.options.logs
                        && let Ok((capture, pipes)) = root.start(&self.shared.scope.session, &id.0)
                    {
                        logs.attach(pipes);
                        let job = b.state.jobs.get_mut(&id).ok_or(Error::Conflict)?;
                        job.logs = Some(capture.info());
                        job.live_logs = Some(capture);
                        receipt = job.receipt();
                    }
                    b.logs.insert(id.clone(), logs.clone());
                }
                b.tokens.insert(id.clone(), token.clone());
                Ok(receipt)
            })
            .inspect_err(|_| {
                if let Ok(mut b) = self.shared.book.lock() {
                    b.tokens.remove(&id);
                    b.logs.remove(&id);
                    self.shared.changed.send_modify(|n| *n = n.wrapping_add(1));
                }
            })?;
        let tasks = self.clone();
        let child = id.clone();
        let worker = tokio::spawn(async move {
            // Release only after the terminal group transition. A waiting
            // sibling must not race the previous child's terminal receipt.
            let _permit = tokio::select! {
                biased;
                _=token.cancelled()=>None,
                guard=tasks.options.writes.lock()=>Some(guard),
            };
            let result = AssertUnwindSafe(tasks.worker(&child, task, token))
                .catch_unwind()
                .await
                .unwrap_or(Err(Error::Unresolved));
            let (mut report, usage) = match result {
                Ok((r, u)) => (Ok(r), u),
                Err(e) => (Err(e), Usage::default()),
            };
            let saved = tasks.shared.edit(|b| {
                if let Some(logs)=b.logs.get(&child){
                    let job=b.state.jobs.get_mut(&child).ok_or(Error::Conflict)?;
                    [job.view.stdout_bytes,job.view.stderr_bytes]=logs.counts();
                    if let Some(cap)=job.live_logs.take(){job.logs=Some(cap.info())}
                    for (i,value) in job.binary.iter_mut().enumerate(){
                        let (raw,_)=logs.raw(i==1);
                        if std::str::from_utf8(&raw).is_err(){*value=Some(STANDARD.encode(raw))}
                    }
                    if report.is_err(){
                        job.result=Some(json!({"stdout":logs.snapshot(false).0,"stderr":logs.snapshot(true).0,"partial":true}));
                    }
                }
                if let Ok(Completed::Control(done))=&mut report && !done.images.is_empty(){
                    // Selected screenshots stay in memory and expire with the
                    // task registry. Keep a small bounded number of receipts.
                    if b.images.len()>=8 && let Some(key)=b.images.keys().next().cloned(){b.images.remove(&key);}
                    b.images.insert(child.clone(),std::mem::take(&mut done.images));
                }
                b.state.finish(&child, report, usage)
            });
            if let Ok(mut b) = tasks.shared.book.lock() {
                b.tokens.remove(&child);
                b.logs.remove(&child);
                tasks.shared.changed.send_modify(|n| *n = n.wrapping_add(1));
            }
            saved
        });
        if background {
            return Ok(receipt);
        }
        worker
            .await
            .map_err(|_| Error::Unresolved)?
            .map_err(|_| Error::Unresolved)?;
        self.shared.edit(|b| {
            let job = b.state.jobs.get_mut(&id).ok_or(Error::Unresolved)?;
            Ok(job.payload(&caller)["result"].take())
        })
    }

    async fn wait(&self, ctx: &ToolContext<'_>) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wait {
            task_ids: Vec<TaskId>,
            wait_for: Option<String>,
            timeout_seconds: Option<u64>,
        }
        let Wait {
            task_ids: ids,
            wait_for,
            timeout_seconds,
        } = serde_json::from_str(&ctx.call.arguments).map_err(|_| Error::Input)?;
        let all = match wait_for.as_deref().unwrap_or("") {
            "any" | "" => false,
            "all" => true,
            _ => return Err(Error::Input),
        };
        let seconds = timeout_seconds.unwrap_or(60);
        if !(1..=8).contains(&ids.len())
            || seconds > 300
            || ids.iter().collect::<HashSet<_>>().len() != ids.len()
        {
            return Err(Error::Input);
        }
        let mut watch = self.subscribe();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
        let expired = loop {
            let ready = self.shared.read(|b| {
                let mut n = 0;
                for id in &ids {
                    let job = b
                        .state
                        .jobs
                        .get(id)
                        .filter(|j| j.background)
                        .ok_or(Error::Denied)?;
                    n += usize::from(!job.active());
                }
                Ok(n == ids.len() || (!all && n > 0))
            })?;
            if ready {
                break false;
            }
            if seconds == 0 {
                break true;
            }
            tokio::select! {
                biased;
                _=ctx.run.cancel.cancelled()=>return Err(Error::Cancelled),
                _=tokio::time::sleep_until(deadline)=>break true,
                result=watch.changed()=>result.map_err(|_|Error::Storage)?,
            }
        };
        let caller = Caller::new(ctx);
        self.shared.edit(|b| {
            let mut rows = vec![];
            let mut notices = vec![];
            for id in ids {
                let job = b.state.jobs.get_mut(&id).ok_or(Error::Conflict)?;
                rows.push(job.payload(&caller));
                if job.claim.as_ref() == Some(&caller) {
                    notices.push(job.notice().to_owned())
                }
            }
            Ok(json!({"tasks":rows,"notice_ids":notices,"timed_out":expired}))
        })
    }

    async fn handle(&self, ctx: &ToolContext<'_>) -> Result<Value> {
        if ctx.run.scope != &self.shared.scope {
            return Err(Error::Denied);
        }
        match ctx.call.name.as_str() {
            "coding_agent" => self.start(ctx).await,
            name if Device::named(name).is_some() => {
                let mut job = self
                    .devices
                    .as_ref()
                    .ok_or(Error::Denied)?
                    .task(name, &ctx.call.arguments)?;
                job.trace["invocation_id"] = json!(ctx.run.run);
                job.trace["call_id"] = json!(ctx.call.id);
                let background = job.background;
                if background && !ctx.run.origin.async_tasks {
                    return Err(Error::Denied);
                }
                self.launch(ctx, Work::Control(job), background).await
            }
            "await_task" => self.wait(ctx).await,
            "cancel_task" if !ctx.run.origin.plan => {
                #[derive(Deserialize)]
                struct Cancel {
                    task_id: TaskId,
                }
                let c: Cancel =
                    serde_json::from_str(&ctx.call.arguments).map_err(|_| Error::Input)?;
                serde_json::to_value(self.cancel(&c.task_id)?).map_err(|_| Error::Protocol)
            }
            _ => Err(Error::Denied),
        }
    }
}
#[async_trait]
impl Tool for Tasks {
    fn authorize_arguments(&self, ctx: &ToolContext<'_>, policy: &dyn Policy) -> Result<()> {
        if child_name(&ctx.call.name).is_some() {
            return Ok(());
        }
        if !ctx.run.origin.async_tasks || ctx.run.scope != &self.shared.scope {
            return Err(Error::Denied);
        }
        #[derive(Deserialize)]
        struct Ids {
            #[serde(default)]
            task_ids: Vec<TaskId>,
            task_id: Option<TaskId>,
        }
        let ids: Ids = serde_json::from_str(&ctx.call.arguments).map_err(|_| Error::Input)?;
        let ids = if ctx.call.name == "await_task" {
            ids.task_ids
        } else {
            vec![ids.task_id.ok_or(Error::Input)?]
        };
        if !(1..=8).contains(&ids.len()) {
            return Err(Error::Input);
        }
        let (commands, agents, devices) = self.shared.read(|b| {
            let (mut commands, mut agents, mut devices) = (false, false, false);
            for id in ids {
                let job = b
                    .state
                    .jobs
                    .get(&id)
                    .filter(|j| j.background)
                    .ok_or(Error::Denied)?;
                if job.view.tool == "shell" {
                    commands = true
                } else if Device::named(&job.view.tool).is_some() {
                    devices = true
                } else {
                    agents = true
                }
            }
            Ok((commands, agents, devices))
        })?;
        if commands {
            policy.authorize(ctx, Access::Command)?
        }
        if devices {
            policy.authorize(ctx, Access::Control)?
        }
        if agents {
            policy.authorize(ctx, Access::Delegate)?
        }
        Ok(())
    }

    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        match self.handle(ctx).await {
            Ok(value) => ToolResult::json(value),
            Err(Error::Unresolved | Error::Storage) => ToolResult {
                outcome: tuka_runtime::Outcome::Interrupted,
                ..ToolResult::error("task outcome unknown")
            },
            Err(e) => ToolResult::error(e.to_string()),
        }
    }
    fn committed(&self, run: &RunContext<'_>, anchor: &MessageId, output: &Output) {
        if run.scope != &self.shared.scope
            || (output.name != "await_task" && child_name(&output.name).is_none())
        {
            return;
        }
        let who = Caller {
            run: run.run.clone(),
            anchor: anchor.clone(),
            call: output.id.clone(),
        };
        if self
            .shared
            .read(|b| {
                Ok(b.state
                    .jobs
                    .values()
                    .any(|j| j.claim.as_ref() == Some(&who)))
            })
            .unwrap_or(false)
        {
            let _ = self.shared.edit(|b| {
                for (id, job) in &b.state.jobs {
                    if job.claim.as_ref() == Some(&who)
                        && let Some(images) = b.images.remove(id)
                    {
                        b.ready
                            .extend(images.into_iter().map(|img| (who.run.clone(), img)));
                    }
                }
                b.state.acknowledge(&who)
            });
        }
    }
}
pub struct TaskOutput {
    pub logs: Option<LogInfo>,
    pub view: View,
    pub bytes: Vec<u8>,
    pub total: u64,
    pub result: Option<Value>,
}
impl TaskBook {
    /// Live bounded UTF-8 logs and their durable final snapshot share the
    /// session's access check. No model-supplied filesystem paths are opened.
    pub fn output(&self, id: &TaskId, stream: &str) -> Result<TaskOutput> {
        let stderr = match stream {
            "" | "stdout" => false,
            "stderr" => true,
            _ => return Err(Error::Input),
        };
        self.read(|b| {
            let job = b
                .state
                .jobs
                .get(id)
                .filter(|j| j.background)
                .ok_or(Error::Denied)?;
            let mut view = job.view.clone();
            if view.output_expired {
                return Ok(TaskOutput {
                    logs: None,
                    view,
                    bytes: vec![],
                    total: 0,
                    result: None,
                });
            }
            if view.tool != "shell" {
                if stderr {
                    return Err(Error::Input);
                }
                return Ok(TaskOutput {
                    logs: None,
                    view,
                    bytes: vec![],
                    total: 0,
                    result: Some(job.update()["result"].take()),
                });
            }
            let (bytes, total) = if let Some(logs) = b.logs.get(id) {
                [view.stdout_bytes, view.stderr_bytes] = logs.counts();
                logs.raw(stderr)
            } else {
                let key = if stderr { "stderr" } else { "stdout" };
                let bytes = if let Some(raw) = &job.binary[usize::from(stderr)] {
                    STANDARD.decode(raw).map_err(|_| Error::Storage)?
                } else {
                    job.result
                        .as_ref()
                        .and_then(|r| r[key].as_str())
                        .unwrap_or_default()
                        .as_bytes()
                        .to_vec()
                };
                let total = if stderr {
                    view.stderr_bytes
                } else {
                    view.stdout_bytes
                };
                (bytes, total)
            };
            Ok(TaskOutput {
                logs: job
                    .live_logs
                    .as_ref()
                    .map(Capture::info)
                    .or_else(|| job.logs.clone()),
                view,
                bytes,
                total,
                result: None,
            })
        })
    }
}
#[async_trait]
impl Background for Tasks {
    fn command_lease(&self) -> Option<&Arc<AsyncMutex<()>>> {
        // launch() acquires this exact lease in the worker, before begin().
        Some(&self.options.writes)
    }

    async fn inline(&self, ctx: &ToolContext<'_>, job: AuthorizedCommand) -> ToolResult {
        let Ok((_registration, logs)) = self.observe_inline(ctx, &job) else {
            return ToolResult::error("foreground command unavailable");
        };
        job.run_inline(ctx.run, logs).await
    }
    async fn dispatch(&self, ctx: &ToolContext<'_>, job: AuthorizedCommand) -> ToolResult {
        if ctx.call.name != "shell"
            || !ctx.run.origin.async_tasks
            || !self.options.permissions.command
        {
            return ToolResult::error("permission denied");
        }
        match self
            .launch(
                ctx,
                Work::Shell(
                    job,
                    CommandLogs::rolling().with_updates(self.shared.changed.clone()),
                ),
                true,
            )
            .await
        {
            Ok(v) => ToolResult::json(v),
            Err(Error::Unresolved | Error::Storage) => ToolResult {
                outcome: Outcome::Interrupted,
                ..ToolResult::error("task outcome unknown")
            },
            Err(e) => ToolResult::error(e.to_string()),
        }
    }
    fn read_log(&self, scope: &Scope, path: &str) -> Option<String> {
        if scope != &self.shared.scope || !self.options.permissions.command {
            return None;
        }
        if !path.starts_with("tuka-task://") {
            use std::io::Read;
            let (id, stderr) = self
                .shared
                .read(|book| {
                    book.state
                        .jobs
                        .iter()
                        .find_map(|(id, j)| {
                            let info = j.logs.as_ref()?;
                            (!j.view.output_expired
                                && !info.logs_expired
                                && j.background
                                && j.view.tool == "shell"
                                && !path.is_empty()
                                && (info.stdout_path == path || info.stderr_path == path))
                                .then_some((id.clone(), info.stderr_path == path))
                        })
                        .ok_or(Error::Denied)
                })
                .ok()?;
            let mut bytes = vec![];
            self.options
                .logs
                .as_ref()?
                .file(&scope.session, &id.0, stderr)
                .ok()?
                .take(16 << 20)
                .read_to_end(&mut bytes)
                .ok()?;
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
        let (id, key) = path.strip_prefix("tuka-task://")?.split_once('/')?;
        if !matches!(key, "stdout" | "stderr") {
            return None;
        }
        let out = self.output(&TaskId(id.into()), key).ok()?;
        (out.view.tool == "shell" && !out.view.output_expired)
            .then(|| String::from_utf8_lossy(&out.bytes).into_owned())
    }
}
impl Hook for Tasks {
    fn model_context(
        &self,
        ctx: &RunContext<'_>,
        session: &Session,
        limit: usize,
    ) -> Result<Option<tuka_runtime::ModelContext>> {
        self.delivery(ctx, session, limit)
    }
    fn before_model(
        &self,
        ctx: &RunContext<'_>,
        request: &Request<'_>,
        tail: &mut Tail,
    ) -> Result<()> {
        if ctx.scope != &self.shared.scope {
            return Err(Error::Conflict);
        }
        let mut book = self.shared.book.lock().map_err(|_| Error::Storage)?;
        if book.unavailable {
            return Err(Error::Storage);
        }
        let mut blocks = vec![];
        for (_, image) in book
            .ready
            .drain(..)
            .filter(|(r, _)| r == ctx.run)
            .take(2usize.saturating_sub(request.temporary_images()))
        {
            blocks.push(Content::Text(image.header).into());
            blocks.push(Content::Media(image.media).into());
        }
        // Auto-delivered screenshots are ephemeral and become consumed only
        // by a committed model event. Failed attempts can offer them again.
        let capacity = 2usize.saturating_sub(request.temporary_images() + blocks.len() / 2);
        for image in request
            .context()
            .iter()
            .filter(|note| note.source == "tuka_async_delivery")
            .flat_map(|note| note.metadata["terminal"].as_array().into_iter().flatten())
            .filter_map(|v| book.images.get(&TaskId(v.as_str()?.to_owned())))
            .flatten()
            .take(capacity)
        {
            blocks.push(Content::Text(image.header.clone()).into());
            blocks.push(Content::Media(image.media.clone()).into());
        }
        if !blocks.is_empty() {
            tail.push(Message {
                role: Role::User,
                blocks,
            })?
        }
        Ok(())
    }
    fn observe(&self, ctx: &RunContext<'_>, signal: &Signal<'_>) {
        if let Signal::Committed(e) = signal
            && let Change::Model { context, .. } = &e.change
            && let Ok(mut b) = self.shared.book.lock()
        {
            for id in context
                .iter()
                .filter(|n| n.source == "tuka_async_delivery")
                .flat_map(|note| note.metadata["terminal"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
            {
                b.images.remove(&TaskId(id.to_owned()));
            }
        }
        if matches!(signal, Signal::Stopped(_))
            && let Ok(mut book) = self.shared.book.lock()
        {
            book.ready.retain(|(run, _)| run != ctx.run)
        }
    }
}
