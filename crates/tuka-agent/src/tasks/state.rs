use super::*;
use std::{collections::BTreeMap, time::SystemTime};
use tuka_harness::orchestration::{
    Envelope, Grant, Group, Kind, Lifetime, Status, TaskSpec, scope::Scope as Resources,
};
use tuka_runtime::message::{ChildSessionId, TaskGroupId};

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub task_id: TaskId,
    pub session_id: String,
    pub invocation_id: RunId,
    pub call_id: CallId,
    pub tool: String,
    pub status: String,
    pub revision: u64,
    pub started_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    #[serde(default)]
    pub step: usize,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub stop_reason: String,
    #[serde(default)]
    pub usage: Value,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub working_directory: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub output_expired: bool,
    #[serde(default)]
    pub stdout_bytes: u64,
    #[serde(default)]
    pub stderr_bytes: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Caller {
    pub run: RunId,
    pub anchor: MessageId,
    pub call: CallId,
}
impl Caller {
    pub fn new(ctx: &ToolContext<'_>) -> Self {
        Self {
            run: ctx.run.run.clone(),
            anchor: ctx.anchor.clone(),
            call: ctx.call.id.clone(),
        }
    }
}

// A terminal observation has no group, worker, grants, or authority.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Saved {
    pub receipt: String,
    pub notice: String,
    pub ack: String,
    pub checkpoint: String,
    pub reminded: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Job {
    pub view: View,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<Saved>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<LogInfo>,
    #[serde(skip)]
    pub live_logs: Option<Capture>,
    pub creator: Caller,
    pub background: bool,
    #[serde(default)]
    pub remote: bool,
    pub claim: Option<Caller>,
    pub consumed: bool,
    pub result: Option<Value>,
    // The full local client report is never delivered to a parent model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_report: Option<Value>,
    #[serde(skip)]
    pub live_usage: Usage,
    #[serde(skip)]
    pub child_revision: u64,
    // Only malformed UTF-8 needs a separate lossless representation.
    #[serde(default)]
    pub binary: [Option<String>; 2],
}

impl Job {
    pub fn notice(&self) -> &str {
        self.saved
            .as_ref()
            .map_or(self.view.task_id.0.as_str(), |s| s.notice.as_str())
    }
    pub fn active(&self) -> bool {
        self.view.finished_at.is_none()
    }
    pub(super) fn elapsed(&self) -> u64 {
        self.view
            .finished_at
            .unwrap_or_else(now)
            .saturating_sub(self.view.started_at)
    }
    pub fn log_path(&self, stream: &str) -> String {
        if let Some(info) = &self.logs
            && !info.logs_expired
            && !info.path(stream == "stderr").is_empty()
        {
            return info.path(stream == "stderr").to_owned();
        }
        format!("tuka-task://{}/{stream}", self.view.task_id.0)
    }
    pub fn receipt(&self) -> Value {
        let mut value = json!({
            "task_id":self.view.task_id,
            "status":self.view.status,"background":true,"completed":false,"reason":"background",
            "elapsed_ms":self.elapsed(),"revision":self.view.revision
        });
        if self.view.tool == "shell" {
            value["stdout_path"] = json!(self.log_path("stdout"));
            value["stderr_path"] = json!(self.log_path("stderr"));
            value["stdout_bytes"] = json!(self.view.stdout_bytes);
            value["stderr_bytes"] = json!(self.view.stderr_bytes);
        } else {
            value["subagent_session_id"] = json!(self.view.task_id);
        }
        if self.view.step > 0 {
            value["step"] = json!(self.view.step);
        }
        if !self.view.action.is_empty() {
            value["action"] = json!(self.view.action);
        }
        value
    }
    pub fn update(&self) -> Value {
        let v = &self.view;
        let completed = !self.active();
        let mut result = self
            .client_report
            .clone()
            .or_else(|| self.result.clone())
            .unwrap_or_else(|| json!({}));
        result["task_id"] = json!(v.task_id);
        result["subagent_session_id"] = json!(v.task_id);
        result["status"] = json!(v.status);
        result["background"] = json!(true);
        result["completed"] = json!(completed);
        result["revision"] = json!(v.revision);
        if v.output_expired {
            result["output_expired"] = json!(true);
        }
        if !v.stop_reason.is_empty() && v.stop_reason != "completed" {
            result["partial"] = json!(true);
            result["stop_reason"] = json!(v.stop_reason);
        }
        if !v.action.is_empty() {
            result["action"] = json!(v.action);
        }
        if v.step > 0 {
            result["steps"] = json!(v.step);
        }
        if !v.usage.is_null() {
            result["usage"] = v.usage.clone();
        }
        json!({"sessionId":v.session_id,"invocationId":v.invocation_id,"callId":v.call_id,
             "tool":v.tool,"taskId":v.task_id,"subagentSessionId":v.task_id,
             "status":v.status,"completed":completed,"revision":v.revision,"result":result})
    }
    pub fn payload(&mut self, caller: &Caller) -> Value {
        let mut row = json!({"task_id":self.view.task_id,"tool":self.view.tool,"status":self.view.status,"elapsed_ms":self.elapsed(),"revision":self.view.revision});
        if self.active() {
            row["step"] = json!(self.view.step);
            row["action"] = json!(self.view.action);
        } else if self.view.output_expired {
            if !self.consumed && self.claim.is_none() {
                self.claim = Some(caller.clone());
            }
            row["output_expired"] = json!(true);
        } else if self.consumed || self.claim.as_ref().is_some_and(|c| c != caller) {
            row["already_delivered"] = json!(true);
        } else if let Some(result) = &self.result {
            self.claim = Some(caller.clone());
            row["result"] = result.clone();
        }
        if !self.view.stop_reason.is_empty() && self.view.stop_reason != "completed" {
            row["stop_reason"] = json!(self.view.stop_reason);
        }
        row
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct State {
    pub owner: Scope,
    pub jobs: BTreeMap<TaskId, Job>,
    // The child journal belongs to the conversation. Removing a task card
    // must neither delete history nor lose its binding for a later rollback.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) children: BTreeMap<TaskId, View>,
    groups: BTreeMap<RunId, Group>,
    #[serde(default)]
    commands: BTreeMap<RunId, Group>,
}
fn grant(command: bool) -> Grant {
    // restore_authorized compares the entire grant with persisted groups.
    // Keep the legacy ceiling; detached tasks need not claim its exclusive resource.
    Grant {
        scope: Resources {
            exclusive: ["workspace".to_owned()].into_iter().collect(),
            ..Default::default()
        },
        allow_coding: !command,
        allow_external: command,
        concurrency: 1,
        budget: 0,
    }
}
impl State {
    pub fn new(owner: Scope) -> Self {
        Self {
            owner,
            jobs: BTreeMap::new(),
            children: BTreeMap::new(),
            groups: BTreeMap::new(),
            commands: BTreeMap::new(),
        }
    }
    pub fn restore(scope: &Scope, body: &[u8]) -> Result<Self> {
        let mut state: Self = serde_json::from_slice(body).map_err(|_| Error::Storage)?;
        if &state.owner != scope {
            return Err(Error::Conflict);
        }
        for (command, groups) in [(false, &mut state.groups), (true, &mut state.commands)] {
            for (run, group) in groups {
                *group = Group::restore_authorized(
                    &group.snapshot()?,
                    &TaskGroupId(if command {
                        format!("shell/{}", run.0)
                    } else {
                        run.0.clone()
                    }),
                    run,
                    1,
                    &grant(command),
                )?;
            }
        }
        for (id, v) in &state.children {
            if &v.task_id != id
                || v.session_id != scope.session
                || v.finished_at.is_none()
                || child_name(&v.tool).is_none()
                || state.jobs.contains_key(id)
            {
                return Err(Error::Conflict);
            }
        }
        for (id, job) in &state.jobs {
            let groups = match job.view.tool.as_str() {
                "shell" | "browser_agent" | "computer_agent" => &state.commands,
                "coding_agent" => &state.groups,
                _ => return Err(Error::Conflict),
            };
            let terminal = if job.saved.is_some() {
                true
            } else {
                groups
                    .get(&job.creator.run)
                    .and_then(|g| g.status(id))
                    .ok_or(Error::Conflict)?
                    .terminal()
            };
            if &job.view.task_id != id
                || job.view.session_id != scope.session
                || job.creator.run != job.view.invocation_id
                || job.view.call_id != job.creator.call
                || job.active() == terminal
            {
                return Err(Error::Conflict);
            }
        }
        Ok(state)
    }
    pub fn reserve(
        &mut self,
        id: TaskId,
        creator: Caller,
        background: bool,
        budget: u64,
        task: &Work,
    ) -> Result<Value> {
        if self.jobs.len() >= 512
            || self.jobs.values().filter(|j| j.active()).count() >= 16
            || self
                .jobs
                .values()
                .filter(|j| j.creator.run == creator.run)
                .count()
                >= 32
        {
            return Err(tuka_harness::Error::Overloaded.into());
        }
        if self.children.contains_key(&id)
            || self.jobs.contains_key(&id)
            || self.jobs.values().any(|j| j.creator == creator)
        {
            return Err(Error::Conflict);
        }
        let run = &creator.run;
        let shell = matches!(task, Work::Shell(..));
        let external = !matches!(task, Work::Coding(_));
        let (kind, tool, role) = match task {
            Work::Shell(..) => (Kind::Command, "shell", "shell"),
            Work::Coding(_) => (Kind::Coding, "coding_agent", NAME),
            Work::Control(c) => {
                let d = c.device;
                (
                    if d == Device::Browser {
                        Kind::Browser
                    } else {
                        Kind::Computer
                    },
                    d.parent(),
                    d.agent(),
                )
            }
        };
        let groups = if external {
            &mut self.commands
        } else {
            &mut self.groups
        };
        let (command, working_directory, timeout_seconds) = match task {
            Work::Shell(job, _) => {
                let (cmd, dir, t) = job.description();
                (cmd, dir, Some(t))
            }
            Work::Coding(_) | Work::Control(_) => (String::new(), String::new(), None),
        };
        if !groups.contains_key(run) {
            groups.insert(
                run.clone(),
                Group::new(
                    TaskGroupId(if external {
                        format!("shell/{}", run.0)
                    } else {
                        run.0.clone()
                    }),
                    run.clone(),
                    1,
                    grant(external),
                )?,
            );
        }
        let group = groups.get_mut(run).ok_or(Error::Conflict)?;
        group.spawn(
            run,
            TaskSpec {
                id: id.clone(),
                kind,
                role: role.into(),
                objective: creator.anchor.0.clone(),
                session: (!shell).then(|| ChildSessionId(id.0.clone())),
                scope: Resources::default(),
                lifetime: Lifetime::Detached,
                budget,
                dependencies: vec![],
                requires_verification: false,
            },
        )?;
        let view = View {
            task_id: id.clone(),
            session_id: self.owner.session.clone(),
            invocation_id: run.clone(),
            call_id: creator.call.clone(),
            tool: tool.into(),
            command,
            working_directory,
            timeout_seconds,
            exit_code: None,
            status: "queued".into(),
            revision: 1,
            started_at: now(),
            finished_at: None,
            step: 0,
            action: String::new(),
            summary: String::new(),
            stop_reason: String::new(),
            usage: Value::Null,
            output_expired: false,
            stdout_bytes: 0,
            stderr_bytes: 0,
        };
        let job = Job {
            view,
            saved: None,
            logs: None,
            live_logs: None,
            creator,
            background,
            remote: false,
            claim: None,
            consumed: false,
            result: None,
            client_report: None,
            live_usage: Usage::default(),
            child_revision: 0,
            binary: Default::default(),
        };
        let receipt = job.receipt();
        self.jobs.insert(id, job);
        Ok(receipt)
    }
    pub fn retain(&mut self, runs: &HashSet<&RunId>) -> Vec<Scope> {
        self.groups.retain(|run, _| runs.contains(run));
        self.commands.retain(|run, _| runs.contains(run));
        let mut removed = vec![];
        self.children.retain(|id, v| {
            if runs.contains(&v.invocation_id) {
                return true;
            }
            if let Some(name) = child_name(&v.tool) {
                removed.push(Scope {
                    app: name.into(),
                    agent: name.into(),
                    user: self.owner.user.clone(),
                    session: id.0.clone(),
                });
            }
            false
        });
        self.jobs.retain(|id, job| {
            if runs.contains(&job.creator.run) {
                return true;
            }
            if let Some(name) = child_name(&job.view.tool) {
                removed.push(Scope {
                    app: name.into(),
                    agent: name.into(),
                    user: self.owner.user.clone(),
                    session: id.0.clone(),
                });
            }
            false
        });
        removed
    }
    pub fn begin(&mut self, id: &TaskId) -> Result<()> {
        let job = self.jobs.get_mut(id).ok_or(Error::Conflict)?;
        let groups = if job.view.tool != "coding_agent" {
            &mut self.commands
        } else {
            &mut self.groups
        };
        groups
            .get_mut(&job.creator.run)
            .ok_or(Error::Conflict)?
            .start(id)?;
        job.view.status = "running".into();
        job.view.revision += 1;
        Ok(())
    }
    pub fn finish(&mut self, id: &TaskId, report: Result<Completed>, usage: Usage) -> Result<()> {
        let job = self.jobs.get_mut(id).ok_or(Error::Conflict)?;
        if !job.active() {
            return Err(Error::Conflict);
        }
        let groups = if job.view.tool != "coding_agent" {
            &mut self.commands
        } else {
            &mut self.groups
        };
        let group = groups.get_mut(&job.creator.run).ok_or(Error::Conflict)?;
        let (status, reason) = match &report {
            Ok(Completed::Shell(v)) if v["timed_out"] == true => (Status::Failed, "timeout"),
            Ok(Completed::Shell(v)) if v["exit_code"] == 0 => (Status::Succeeded, "completed"),
            Ok(Completed::Shell(_)) => (Status::Failed, "error"),
            Ok(Completed::Control(r)) => (
                match r.reason {
                    "completed" => Status::Succeeded,
                    "cancelled" | "human_takeover" => Status::Cancelled,
                    "interrupted" => Status::Interrupted,
                    _ => Status::Failed,
                },
                r.reason,
            ),
            Ok(Completed::Coding(r)) if !r.partial => (Status::Succeeded, "completed"),
            Ok(Completed::Coding(r)) if r.stop_reason == "cancelled" => {
                (Status::Cancelled, "cancelled")
            }
            Ok(Completed::Coding(r)) if r.stop_reason == "interrupted" => {
                (Status::Interrupted, "interrupted")
            }
            Ok(Completed::Coding(r)) => (Status::Failed, r.stop_reason.as_str()),
            Err(Error::Cancelled) => (Status::Cancelled, "cancelled"),
            Err(Error::Unresolved) => (Status::Interrupted, "interrupted"),
            Err(_) => (Status::Failed, "error"),
        };
        if group.status(id) == Some(Status::Pending) {
            // A queued, never-dispatched task has no external result to acknowledge.
            group.cancel(id)?;
        } else {
            group.deliver(
                id,
                Envelope {
                    message: MessageId(Uuid::new_v4().to_string()),
                    parent: job.creator.run.clone(),
                    epoch: 1,
                    task: id.clone(),
                    attempt: 1,
                    seq: 1,
                    status,
                    result: Some(MessageId(Uuid::new_v4().to_string())),
                    usage,
                },
            )?;
        }
        job.view.status = match status {
            Status::Succeeded => "succeeded",
            Status::Cancelled => "cancelled",
            Status::Interrupted => "interrupted",
            _ => "failed",
        }
        .into();
        job.view.stop_reason = reason.into();
        job.view.revision += 1;
        job.view.finished_at = Some(now());
        job.view.action.clear();
        match report {
            Ok(Completed::Control(r)) => {
                job.view.summary = r.body["summary"].as_str().unwrap_or_default().to_owned();
                job.view.usage = crate::report::usage(usage);
                let mut detail = r.body.clone();
                if let Some(progress) = job.client_report.take() {
                    for key in ["step_records", "compaction"] {
                        if let Some(v) = progress.get(key)
                            && detail.get(key).is_none()
                        {
                            detail[key] = v.clone()
                        }
                    }
                }
                detail["usage"] = job.view.usage.clone();
                job.client_report = Some(detail);
                let mut result = r.body;
                if let Some(obj) = result.as_object_mut() {
                    for k in [
                        "steps",
                        "step",
                        "action",
                        "step_records",
                        "verification",
                        "usage",
                        "compaction",
                        "run_id",
                        "subagent_app_name",
                        "subagent_session_id",
                        "model",
                        "trace_path",
                        "profile",
                        "mode",
                        "browser",
                        "platform",
                        "screenshots",
                    ] {
                        obj.remove(k);
                    }
                }
                job.result = Some(result)
            }
            Ok(Completed::Coding(r)) => {
                job.client_report = Some(serde_json::to_value(&r).map_err(|_| Error::Storage)?);
                job.result = Some(r.for_parent());
                job.view.summary = r.summary;
                job.view.usage = r.usage;
            }
            Ok(Completed::Shell(v)) => {
                job.view.exit_code = v["exit_code"].as_i64();
                job.result = Some(v)
            }
            Err(_) => {
                let v = job.result.get_or_insert_with(|| json!({"partial":true}));
                v["stop_reason"] = json!(job.view.stop_reason);
            }
        }
        Ok(())
    }
    pub fn acknowledge(&mut self, caller: &Caller) -> Result<()> {
        for (id, job) in &mut self.jobs {
            if job.claim.as_ref() != Some(caller) {
                continue;
            }
            let groups = if job.view.tool != "coding_agent" {
                &mut self.commands
            } else {
                &mut self.groups
            };
            if job.saved.is_none() {
                let group = groups.get_mut(&job.creator.run).ok_or(Error::Conflict)?;
                if let Some(result) = group.result(id).cloned() {
                    group.ack_detached(id, &result)?;
                }
            }
            job.claim = None;
            job.consumed = true;
        }
        Ok(())
    }
}

impl State {
    pub(super) fn recover(&mut self, entries: &[tuka_runtime::Entry]) -> Result<()> {
        let active: Vec<_> = self
            .jobs
            .iter()
            .filter(|(_, j)| j.active())
            .map(|(id, _)| id.clone())
            .collect();
        for id in active {
            self.finish(&id, Err(Error::Unresolved), Usage::default())?;
        }
        // A crash between the parent append and acknowledgement is safe:
        // the journal, never a worker's memory, proves prior delivery.
        let mut anchors = HashMap::new();
        for e in entries {
            match &e.change {
                Change::Model { .. } => {
                    anchors.insert(&e.run, &e.id);
                }
                Change::Results { message, .. } | Change::Resolved { message, .. } => {
                    if let Some(anchor) = anchors.get(&e.run) {
                        for block in &message.blocks {
                            if let Content::Result(o) = &block.content
                                && !o.aborted
                                && (o.name == "await_task" || child_name(&o.name).is_some())
                            {
                                self.acknowledge(&Caller {
                                    run: e.run.clone(),
                                    anchor: (*anchor).clone(),
                                    call: o.id.clone(),
                                })?;
                            }
                        }
                    }
                }
                _ => (),
            }
        }
        for job in self.jobs.values_mut() {
            job.claim = None;
        }
        Ok(())
    }
}
impl State {
    pub(super) fn expire(&mut self, ids: &HashMap<TaskId, bool>) -> Result<()> {
        for (id, delete) in ids {
            let job = self.jobs.get_mut(id).ok_or(Error::Conflict)?;
            if job.active() || job.claim.is_some() {
                return Err(Error::Conflict);
            }
            if *delete {
                let mut view = self.jobs.remove(id).ok_or(Error::Conflict)?.view;
                if child_name(&view.tool).is_some() {
                    view.summary.clear();
                    view.output_expired = true;
                    self.children.insert(id.clone(), view);
                }
            } else {
                job.view.output_expired = true;
                job.view.revision += 1;
                job.view.summary.clear();
                job.result = None;
                job.client_report = None;
                job.binary = Default::default();
                job.logs = None;
            }
        }
        let runs: HashSet<_> = self.jobs.values().map(|j| &j.creator.run).collect();
        self.groups.retain(|run, _| runs.contains(run));
        self.commands.retain(|run, _| runs.contains(run));
        Ok(())
    }
}

#[test]
fn detached_coding_budget_survives_restore_and_counts_completed_jobs() {
    let scope = Scope {
        app: "app".into(),
        user: "local".into(),
        agent: "main".into(),
        session: "parent".into(),
    };
    let mut state = State::new(scope.clone());
    let task = Work::Coding(Task {
        task: "independent".into(),
        scope_paths: vec![],
        verify_commands: vec![],
        plan: None,
    });
    let reserve = |state: &mut State, n: usize| {
        let caller = Caller {
            run: "run".into(),
            anchor: "anchor".into(),
            call: CallId(format!("call-{n}")),
        };
        let id = TaskId(format!("child-{n}"));
        state.reserve(id.clone(), caller, true, 4, &task)?;
        state.begin(&id)?;
        Ok::<_, Error>(id)
    };
    for offset in [0, 16] {
        let ids: Vec<_> = (offset..offset + 16)
            .map(|n| reserve(&mut state, n).unwrap())
            .collect();
        state = State::restore(&scope, &serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(state.jobs.values().filter(|j| j.active()).count(), 16);
        assert_eq!(
            reserve(&mut state, 32),
            Err(Error::Engine(tuka_harness::Error::Overloaded))
        );
        for id in ids {
            state
                .finish(&id, Err(Error::Cancelled), Usage::default())
                .unwrap();
        }
    }
    assert_eq!(
        reserve(&mut state, 32),
        Err(Error::Engine(tuka_harness::Error::Overloaded))
    );
}
