//! A capability-gated snapshot for host adapters. Authorization and
//! owner/session selection happen before this bounded public projection.
use super::{Group, Join, Kind, Lifetime, Status};
use crate::{Error, Result, message::*};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCard {
    pub id: TaskId,
    pub role: String,
    pub kind: Kind,
    pub status: Status,
    pub lifetime: Lifetime,
    pub attempt: u32,
    pub seq: u64,
    pub dependencies: Vec<TaskId>,
    pub result: Option<MessageId>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskTree {
    pub group: TaskGroupId,
    pub parent: RunId,
    pub epoch: u64,
    pub revision: u64,
    pub waiting: Option<Join>,
    pub stopped: bool,
    pub cards: Vec<TaskCard>,
}

impl Group {
    pub fn project(&self, revision: u64, supported: bool) -> Option<TaskTree> {
        supported.then(|| TaskTree {
            group: self.id.clone(),
            parent: self.parent.clone(),
            epoch: self.epoch,
            revision,
            waiting: self.wait.as_ref().map(|w| w.join.clone()),
            stopped: self.stopped,
            cards: self
                .tasks
                .values()
                .map(|t| TaskCard {
                    id: t.spec.id.clone(),
                    role: t.spec.role.clone(),
                    kind: t.spec.kind,
                    status: t.status,
                    lifetime: t.spec.lifetime,
                    attempt: t.attempt,
                    seq: t.seq,
                    dependencies: t.spec.dependencies.clone(),
                    result: t.result.clone(),
                })
                .collect(),
        })
    }

    /// Execute with the same version as the conditional host commit.
    pub fn cancel_from(&mut self, view: &TaskTree, revision: u64, id: &TaskId) -> Result<()> {
        if view.parent != self.parent
            || view.epoch != self.epoch
            || view.group != self.id
            || view.revision != revision
        {
            return Err(Error::Stale);
        }
        if !view.cards.iter().any(|c| &c.id == id) {
            return Err(Error::InvalidId);
        }
        self.cancel(id)
    }
}

impl TaskTree {
    /// A reconnect transfers a full snapshot, so gaps are allowed. Duplicate
    /// revisions carrying different facts must be reconciled by the host.
    pub fn replace(&mut self, next: Self) -> Result<bool> {
        if self.parent != next.parent || self.epoch != next.epoch || self.group != next.group {
            return Err(Error::Stale);
        }
        if next.revision == self.revision && next != *self {
            return Err(Error::Conflict);
        }
        if next.revision <= self.revision {
            return Ok(false);
        }
        *self = next;
        Ok(true)
    }
}
