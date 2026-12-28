//! Receipts always address a concrete effect of one execution segment.
use crate::{
    error::Error,
    message::{CallId, RunId},
    tool::{Invocation, Outcome, Receipt},
    usage::Usage,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub run: RunId,
    pub epoch: u64,
    pub effect: u64,
    pub attempt: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Finish {
    #[default]
    Answer,
    Thought,
    Empty,
    Search,
    Interrupted,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Completion {
    pub calls: Vec<Invocation>,
    pub finish: Finish,
    pub usage: Usage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Write {
    Model,
    Results,
    Question,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Input {
    Start,
    /// Only after verifying the persisted question, original call, and
    /// just-committed answer. Never re-dispatch its completed siblings.
    Resume {
        calls: Vec<Invocation>,
    },
    Preview,
    Retry,
    Model {
        completion: Completion,
    },
    Committed {
        revision: u64,
    },
    Uncertain,
    Returned {
        id: CallId,
        outcome: Outcome,
    },
    /// A host which joins a tool wave can return the running slots together
    /// in declaration order, with the same commit barrier as individual replies.
    ReturnedBatch {
        receipts: Vec<Receipt>,
    },
    Failed {
        error: Error,
    },
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    Generate,
    Preview,
    Reset,
    Persist { write: Write },
    Dispatch { indices: Vec<usize> },
    Collect,
    Waiting,
    Finished,
    Failed { error: Error },
    Reconcile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transition {
    pub ticket: Ticket,
    pub revision: u64,
    pub action: Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Ready,
    Generating,
    Persisting(Write),
    Tools,
    Waiting,
    Finished,
    Failed,
    Uncertain(Write),
}
