//! Deterministic attached work and message delivery. Apply each mutation on
//! the host's versioned snapshot and commit it before starting returned work.
pub mod projection;
pub mod scope;
use crate::{Error, Result, message::*, usage::Usage};
use scope::Scope;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Research,
    Reviewer,
    Coding,
    Browser,
    Computer,
    Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lifetime {
    Attached,
    Detached,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TaskSpec {
    pub id: TaskId,
    pub kind: Kind,
    pub role: String,
    pub objective: String,
    pub session: Option<ChildSessionId>,
    pub scope: Scope,
    pub lifetime: Lifetime,
    pub budget: u64,
    pub dependencies: Vec<TaskId>,
    pub requires_verification: bool,
}

/// This grant comes from the host. Explicitly delegated capabilities do not
/// follow from the role string or a declaration in the model prompt.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub scope: Scope,
    pub allow_coding: bool,
    pub allow_external: bool,
    pub concurrency: usize,
    pub budget: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Pending,
    Running,
    Cancelling,
    Succeeded,
    Failed,
    Cancelled,
    Blocked,
    Interrupted,
}
impl Status {
    pub fn terminal(self) -> bool {
        !matches!(self, Self::Pending | Self::Running | Self::Cancelling)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Task {
    spec: TaskSpec,
    status: Status,
    verified: bool,
    attempt: u32,
    seq: u64,
    result: Option<MessageId>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub message: MessageId,
    pub parent: RunId,
    pub epoch: u64,
    pub task: TaskId,
    pub attempt: u32,
    pub seq: u64,
    pub status: Status,
    pub result: Option<MessageId>,
    pub usage: Usage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Policy {
    All,
    Any,
    FirstSuccess,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Join {
    pub id: JoinId,
    pub generation: u64,
    pub members: Vec<TaskId>,
    pub policy: Policy,
}

#[derive(Clone, Serialize, Deserialize)]
struct Wait {
    join: Join,
    claimed: bool,
    delivered: Vec<TaskId>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Group {
    version: u16,
    pub id: TaskGroupId,
    parent: RunId,
    epoch: u64,
    grant: Grant,
    tasks: BTreeMap<TaskId, Task>,
    seen: BTreeSet<MessageId>,
    unread: BTreeSet<TaskId>,
    usage: Usage,
    generation: u64,
    wait: Option<Wait>,
    stopped: bool,
}

impl Group {
    pub fn new(id: TaskGroupId, parent: RunId, epoch: u64, grant: Grant) -> Result<Self> {
        id.validate()?;
        parent.validate()?;
        grant.scope.validate(&grant.scope)?;
        Ok(Self {
            version: 1,
            id,
            parent,
            epoch,
            grant,
            tasks: BTreeMap::new(),
            seen: BTreeSet::new(),
            unread: BTreeSet::new(),
            usage: Usage::default(),
            generation: 0,
            wait: None,
            stopped: false,
        })
    }

    pub fn status(&self, id: &TaskId) -> Option<Status> {
        self.tasks.get(id).map(|t| t.status)
    }
    pub fn usage(&self) -> Usage {
        self.usage
    }
    pub fn unread(&self) -> impl Iterator<Item = (&TaskId, &MessageId)> {
        self.unread
            .iter()
            .filter_map(|id| Some((id, self.tasks.get(id)?.result.as_ref()?)))
    }
    pub fn result(&self, id: &TaskId) -> Option<&MessageId> {
        self.tasks.get(id)?.result.as_ref()
    }
    pub fn can_finish(&self) -> bool {
        !self.stopped
            && self.wait.is_none()
            && self
                .tasks
                .values()
                .all(|t| t.spec.lifetime == Lifetime::Detached || t.status.terminal())
    }

    /// Dependencies must have been committed earlier. This also rules out
    /// cycles without needing a mutable graph or topological reordering.
    pub fn spawn(&mut self, caller: &RunId, spec: TaskSpec) -> Result<()> {
        if self.stopped || caller != &self.parent || self.wait.is_some() {
            return Err(Error::Denied);
        }
        spec.id.validate()?;
        if self.tasks.contains_key(&spec.id) {
            return Err(Error::Duplicate);
        }
        if spec.role.trim().is_empty() || spec.objective.trim().is_empty() {
            return Err(Error::Malformed);
        }
        match (&spec.session, spec.kind) {
            (None, Kind::Command) => (),
            (Some(_), Kind::Command) | (None, _) => return Err(Error::InvalidId),
            (Some(session), _) => {
                session.validate()?;
                if self
                    .tasks
                    .values()
                    .any(|t| t.spec.session.as_ref() == Some(session))
                {
                    return Err(Error::Conflict);
                }
            }
        }
        spec.scope.validate(&self.grant.scope)?;
        match spec.kind {
            Kind::Research | Kind::Reviewer
                if !spec.scope.writes.is_empty() || !spec.scope.exclusive.is_empty() =>
            {
                return Err(Error::Denied);
            }
            Kind::Coding if !self.grant.allow_coding => return Err(Error::Denied),
            Kind::Browser | Kind::Computer | Kind::Command if !self.grant.allow_external => {
                return Err(Error::Denied);
            }
            _ => (),
        }
        if spec.lifetime == Lifetime::Attached {
            let available = self
                .tasks
                .values()
                .filter(|t| t.spec.lifetime == Lifetime::Attached)
                .fold(self.grant.budget, |n, t| n.saturating_sub(t.spec.budget));
            if spec.budget == 0 || spec.budget > available || self.grant.concurrency == 0 {
                return Err(Error::Budget);
            }
        }
        let mut deps = BTreeSet::new();
        for dep in &spec.dependencies {
            if !deps.insert(dep)
                || !self
                    .tasks
                    .get(dep)
                    .is_some_and(|t| t.spec.lifetime == spec.lifetime)
            {
                return Err(Error::Conflict);
            }
        }
        self.tasks.insert(
            spec.id.clone(),
            Task {
                spec,
                status: Status::Pending,
                verified: false,
                attempt: 1,
                seq: 0,
                result: None,
            },
        );
        self.block_failed();
        Ok(())
    }

    fn block_failed(&mut self) {
        loop {
            let blocked: Vec<_> = self
                .tasks
                .iter()
                .filter(|(_, t)| {
                    t.status == Status::Pending
                        && t.spec.dependencies.iter().any(|id| {
                            let dep = &self.tasks[id];
                            dep.status.terminal() && dep.status != Status::Succeeded
                        })
                })
                .map(|(k, _)| k.clone())
                .collect();
            if blocked.is_empty() {
                break;
            }
            for id in blocked {
                self.tasks.get_mut(&id).unwrap().status = Status::Blocked
            }
        }
    }

    pub fn verify(&mut self, id: &TaskId, reference: &MessageId) -> Result<()> {
        let t = self.tasks.get_mut(id).ok_or(Error::InvalidId)?;
        if t.status != Status::Succeeded || t.result.as_ref() != Some(reference) {
            return Err(Error::Stale);
        }
        t.verified = true;
        Ok(())
    }

    pub fn start(&mut self, id: &TaskId) -> Result<u32> {
        let t = self.tasks.get(id).ok_or(Error::InvalidId)?;
        if self.stopped || t.status != Status::Pending {
            return Err(Error::InvalidState);
        }
        if t.spec.dependencies.iter().any(|id| {
            let dep = &self.tasks[id];
            dep.status != Status::Succeeded || (dep.spec.requires_verification && !dep.verified)
        }) {
            return Err(Error::Conflict);
        }
        let mut attached = 0;
        for other in self
            .tasks
            .values()
            .filter(|s| matches!(s.status, Status::Running | Status::Cancelling))
        {
            if t.spec.scope.conflicts(&other.spec.scope) {
                return Err(Error::Conflict);
            }
            if other.spec.lifetime == Lifetime::Attached {
                attached += 1
            }
        }
        if t.spec.lifetime == Lifetime::Attached && attached >= self.grant.concurrency {
            return Err(Error::Overloaded);
        }
        let t = self.tasks.get_mut(id).unwrap();
        t.status = Status::Running;
        Ok(t.attempt)
    }

    pub fn deliver(&mut self, sender: &TaskId, msg: Envelope) -> Result<bool> {
        if msg.parent != self.parent || msg.epoch != self.epoch || sender != &msg.task {
            return Err(Error::Stale);
        }
        msg.message.validate()?;
        let t = self.tasks.get_mut(sender).ok_or(Error::InvalidId)?;
        if msg.attempt != t.attempt || msg.seq == 0 {
            return Err(Error::Stale);
        }
        if self.seen.contains(&msg.message) || msg.seq <= t.seq {
            return Ok(false);
        }
        if !matches!(t.status, Status::Running | Status::Cancelling) {
            return Err(Error::Stale);
        }
        if !matches!(
            msg.status,
            Status::Running
                | Status::Succeeded
                | Status::Failed
                | Status::Cancelled
                | Status::Interrupted
        ) {
            return Err(Error::InvalidState);
        }
        if let Some(id) = &msg.result {
            id.validate()?
        }
        if msg.status == Status::Succeeded && msg.result.is_none() {
            return Err(Error::Malformed);
        }
        self.seen.insert(msg.message);
        t.seq = msg.seq;
        if msg.status.terminal() {
            t.status = msg.status;
            t.result = msg.result;
            if t.result.is_some() {
                self.unread.insert(sender.clone());
            }
            self.usage.add(msg.usage);
            self.block_failed();
        }
        Ok(true)
    }

    pub fn join(&mut self, id: JoinId, members: Vec<TaskId>, policy: Policy) -> Result<u64> {
        id.validate()?;
        if self.stopped || self.wait.is_some() || members.is_empty() {
            return Err(Error::InvalidState);
        }
        let mut seen = BTreeSet::new();
        for member in &members {
            let t = self.tasks.get(member).ok_or(Error::InvalidId)?;
            if t.spec.lifetime != Lifetime::Attached || !seen.insert(member) {
                return Err(Error::Conflict);
            }
        }
        self.generation = self.generation.checked_add(1).ok_or(Error::Exhausted)?;
        let join = Join {
            id,
            generation: self.generation,
            members,
            policy,
        };
        self.wait = Some(Wait {
            join,
            claimed: false,
            delivered: vec![],
        });
        Ok(self.generation)
    }

    /// A caller must persist the returned claim before starting the parent.
    /// Registration and this check operate on the same snapshot even when
    /// all results arrived before registration.
    pub fn claim(&mut self, generation: u64) -> Result<Option<Vec<TaskId>>> {
        let wait = self.wait.as_mut().ok_or(Error::Stale)?;
        if wait.join.generation != generation || self.stopped {
            return Err(Error::Stale);
        }
        if wait.claimed {
            return Ok(None);
        }
        let mut done = vec![];
        let mut success = false;
        for id in &wait.join.members {
            let t = &self.tasks[id];
            if t.status.terminal() {
                done.push(id.clone())
            }
            success |=
                t.status == Status::Succeeded && (!t.spec.requires_verification || t.verified)
        }
        if done.len() != wait.join.members.len()
            && !match wait.join.policy {
                Policy::All => false,
                Policy::Any => !done.is_empty(),
                Policy::FirstSuccess => success,
            }
        {
            return Ok(None);
        }
        wait.claimed = true;
        wait.delivered = done.clone();
        Ok(Some(done))
    }
    /// This is an intent to be reconciled with the host's durable input
    /// ledger. It is never permission to rerun a parent whose outcome is
    /// already committed or unknown.
    pub fn pending_claim(&self) -> Option<(&Join, &[TaskId])> {
        self.wait
            .as_ref()
            .filter(|w| w.claimed)
            .map(|w| (&w.join, w.delivered.as_slice()))
    }

    /// Old hosts cannot represent an unresolved attached branch or inbox.
    pub fn can_downgrade(&self) -> bool {
        self.wait.is_none()
            && self.tasks.iter().all(|(id, t)| {
                t.spec.lifetime == Lifetime::Detached
                    || (t.status.terminal() && !self.unread.contains(id))
            })
    }

    pub fn ack_detached(&mut self, id: &TaskId, result: &MessageId) -> Result<bool> {
        let task = self.tasks.get(id).ok_or(Error::InvalidId)?;
        if task.spec.lifetime != Lifetime::Detached || task.result.as_ref() != Some(result) {
            return Err(Error::Stale);
        }
        Ok(self.unread.remove(id))
    }
    pub fn ack(&mut self, generation: u64) -> Result<()> {
        let w = self.wait.as_ref().ok_or(Error::Stale)?;
        if w.join.generation != generation || !w.claimed {
            return Err(Error::Stale);
        }
        for id in &w.delivered {
            self.unread.remove(id);
        }
        self.wait = None;
        Ok(())
    }
    pub fn steer(&mut self) -> Result<()> {
        if self.stopped {
            return Err(Error::Cancelled);
        }
        self.wait = None;
        Ok(())
    }
    pub fn cancel(&mut self, id: &TaskId) -> Result<()> {
        let t = self.tasks.get_mut(id).ok_or(Error::InvalidId)?;
        t.status = match t.status {
            Status::Pending => Status::Cancelled,
            Status::Running => Status::Cancelling,
            s => s,
        };
        self.block_failed();
        Ok(())
    }
    pub fn stop(&mut self) {
        self.stopped = true;
        self.wait = None;
        for t in self
            .tasks
            .values_mut()
            .filter(|t| t.spec.lifetime == Lifetime::Attached)
        {
            t.status = match t.status {
                Status::Pending => Status::Cancelled,
                Status::Running => Status::Cancelling,
                s => s,
            };
        }
    }
    pub fn snapshot(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(|_| Error::Malformed)
    }
    pub fn restore(bytes: &[u8], parent: &RunId, epoch: u64) -> Result<Self> {
        let g: Self = serde_json::from_slice(bytes).map_err(|_| Error::Malformed)?;
        if g.version != 1 {
            return Err(Error::Version);
        }
        if &g.parent != parent || g.epoch != epoch {
            return Err(Error::Stale);
        }
        g.validate_snapshot()?;
        Ok(g)
    }

    /// Use when reopening a persisted graph. Scope, group and owner come
    /// from the trusted host, never from the snapshot being restored.
    pub fn restore_authorized(
        bytes: &[u8],
        id: &TaskGroupId,
        parent: &RunId,
        epoch: u64,
        grant: &Grant,
    ) -> Result<Self> {
        let g = Self::restore(bytes, parent, epoch)?;
        if &g.id != id || &g.grant != grant {
            return Err(Error::Denied);
        }
        Ok(g)
    }

    fn validate_snapshot(&self) -> Result<()> {
        // Re-apply registration rules in dependency order. Map iteration
        // alone cannot establish either acyclicity or the original grant.
        let mut graph = Self::new(
            self.id.clone(),
            self.parent.clone(),
            self.epoch,
            self.grant.clone(),
        )?;
        let mut pending = self.tasks.keys().collect::<BTreeSet<_>>();
        while !pending.is_empty() {
            let Some(id) = pending.iter().copied().find(|id| {
                self.tasks[*id]
                    .spec
                    .dependencies
                    .iter()
                    .all(|dep| graph.tasks.contains_key(dep))
            }) else {
                return Err(Error::Malformed);
            };
            let t = &self.tasks[id];
            if *id != t.spec.id
                || t.attempt == 0
                || (t.verified && t.status != Status::Succeeded)
                || (t.status == Status::Succeeded && t.result.is_none())
                || (t.result.is_some() && (!t.status.terminal() || t.seq == 0))
                || (matches!(t.status, Status::Failed | Status::Interrupted) && t.seq == 0)
                || (matches!(t.status, Status::Pending | Status::Blocked) && t.seq != 0)
                || (self.stopped
                    && t.spec.lifetime == Lifetime::Attached
                    && matches!(t.status, Status::Running | Status::Pending))
            {
                return Err(Error::Malformed);
            }
            if let Some(result) = &t.result {
                result.validate()?
            }
            graph.spawn(&self.parent, t.spec.clone())?;
            let failed = t.spec.dependencies.iter().any(|id| {
                let status = self.tasks[id].status;
                status.terminal() && status != Status::Succeeded
            });
            if (t.status == Status::Blocked && !failed) || (t.status == Status::Pending && failed) {
                return Err(Error::Malformed);
            }
            if t.seq > 0
                && t.spec.dependencies.iter().any(|id| {
                    let dep = &self.tasks[id];
                    dep.status != Status::Succeeded
                        || (dep.spec.requires_verification && !dep.verified)
                })
            {
                return Err(Error::Malformed);
            }
            pending.remove(id);
        }
        for id in &self.seen {
            id.validate()?
        }
        for id in &self.unread {
            if self.result(id).is_none() {
                return Err(Error::Malformed);
            }
        }
        // Active tasks must still fit their grant together, including
        // exclusive resources held by tasks awaiting cancellation.
        graph.tasks.clone_from(&self.tasks);
        let active: Vec<_> = graph
            .tasks
            .iter()
            .filter_map(|(id, t)| {
                matches!(t.status, Status::Running | Status::Cancelling).then_some(id.clone())
            })
            .collect();
        for id in &active {
            graph.tasks.get_mut(id).unwrap().status = Status::Pending;
        }
        for id in &active {
            graph.start(id)?;
        }
        if let Some(w) = &self.wait {
            if self.stopped
                || w.join.generation != self.generation
                || self.generation == 0
                || w.claimed == w.delivered.is_empty()
            {
                return Err(Error::Malformed);
            }
            graph.join(w.join.id.clone(), w.join.members.clone(), w.join.policy)?;
            let delivered: BTreeSet<_> = w.delivered.iter().collect();
            if delivered.len() != w.delivered.len()
                || w.delivered
                    .iter()
                    .any(|id| !w.join.members.contains(id) || !self.tasks[id].status.terminal())
                || !w
                    .join
                    .members
                    .iter()
                    .filter(|id| delivered.contains(id))
                    .eq(w.delivered.iter())
                || (w.claimed
                    && w.delivered.len() != w.join.members.len()
                    && match w.join.policy {
                        Policy::All => true,
                        Policy::Any => false,
                        Policy::FirstSuccess => !w.delivered.iter().any(|id| {
                            let t = &self.tasks[id];
                            t.status == Status::Succeeded
                                && (!t.spec.requires_verification || t.verified)
                        }),
                    })
            {
                return Err(Error::Malformed);
            }
        }
        Ok(())
    }
}
