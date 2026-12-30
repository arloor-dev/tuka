mod checkpoint;
mod projection;
mod recovery;
mod validation;
use crate::{
    Error, Finish, Outcome, Result, Route, Scope, Usage,
    message::{Call, CallId, Content, Message, MessageId, Output, Role, RunId, replay_owned},
    validate_user,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::SystemTime,
};
use uuid::Uuid;

/// Idle work is optimistic. The owner checks this exact queue generation
/// in the same transaction that appends the summary.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct IdleSummary {
    pub epoch: u64,
    pub queue_revision: u64,
    pub budget_before: u64,
    pub budget_after: u64,
}
impl IdleSummary {
    pub fn useful(&self) -> bool {
        self.budget_after > 0
            && self.budget_before.saturating_sub(self.budget_after)
                >= (self.budget_before / 10).max(1)
    }
}

/// Hook provenance stays out of the model request. Older native rows used
/// just the flattened message and originated with the memory hook.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotSource {
    #[default]
    Memory,
    Mcp,
    SideChat,
    Host,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct InputSnapshot {
    #[serde(default)]
    pub source: SnapshotSource,
    #[serde(flatten)]
    pub message: Message,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct FileReceipt {
    pub call_id: CallId,
    pub files: Vec<crate::FileChange>,
}

/// Closed records read from a persistent transcript. The timeline and the
/// model-facing order can differ after a checkpoint. These records are never
/// scheduled as tool calls or accepted through the journal append API.
#[derive(Clone, Serialize, Deserialize)]
pub struct SavedEvent {
    pub author: String,
    pub message: Option<Message>,
    pub input: bool,
    pub visible: bool,
    pub plan: bool,
    pub usage: Usage,
    pub response_id: String,
    pub checkpoint: Option<SavedCheckpoint>,
    #[serde(default)]
    pub snapshot: Option<SnapshotSource>,
    #[serde(default)]
    pub waiting: Option<SavedWait>,
    /// Absent for hidden, superseded or compacted content.
    pub order: Option<usize>,
    /// A provider-bound continuation or a projected context, if different.
    pub projected: Option<Message>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct SavedWait {
    pub request: MessageId,
    pub original: MessageId,
    pub call: Call,
    pub origin: crate::Origin,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct SavedCheckpoint {
    pub trigger: String,
    pub count: u64,
    pub before: u64,
    pub after: u64,
}

/// Frozen model-visible data only. Handlers, permissions and credentials
/// always come from the current host, never from a saved prefix.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "version", content = "data", rename_all = "snake_case")]
pub enum PrefixSnapshot {
    V1(Box<crate::Prefix>),
}

/// Durable runtime log. Existing client events are a separate projection.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    Saved(Box<SavedEvent>),
    User {
        /// Effective selection at commit, even when following a mutable default.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        model: String,
        message: Message,
        prefix: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frozen: Option<PrefixSnapshot>,
        declarations: String,
        origin: crate::Origin,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        snapshots: Vec<InputSnapshot>,
    },
    Model {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        context: Vec<crate::ModelContext>,
        message: Message,
        usage: Usage,
        finish: Finish,
    },
    Results {
        message: Message,
        outcomes: Vec<Outcome>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        edits: Vec<FileReceipt>,
    },
    Question {
        calls: Vec<CallId>,
    },
    /// Only the unanswered slots of the last batch. Never a second execution.
    Resolved {
        target: MessageId,
        kind_of_reply: ReplyKind,
        message: Message,
    },
    Summary {
        through: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idle: Option<IdleSummary>,
        #[serde(default)]
        event_count: u64,
        // Measured context size, independent of the summarizer's own usage.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        budget_before: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        budget_after: Option<u64>,
        /// Active turn's immutable user entry. Keep it outside the covered
        /// history, even when summarizing many tool batches in one turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        live_head: Option<MessageId>,
        message: Message,
        usage: Usage,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Entry {
    /// Present only on the last inherited event of a fork. Discard the
    /// parent's model continuation without touching its messages or signatures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_from: Option<String>,
    pub scope: Scope,
    pub id: MessageId,
    pub revision: u64,
    pub time_ms: u64,
    pub run: RunId,
    pub change: Change,
}

impl Entry {
    pub fn is_input(&self) -> bool {
        matches!(&self.change, Change::User { .. })
            || matches!(&self.change,Change::Saved(s) if s.input)
    }
    fn checkpoint(&self) -> bool {
        matches!(self.change, Change::Summary { .. })
            || matches!(&self.change, Change::Saved(s) if s.order.is_some() && s.checkpoint.is_some())
    }
    pub(crate) fn original(&self) -> bool {
        match &self.change {
            Change::Saved(s) => s.order.is_some() && s.checkpoint.is_none() && s.snapshot.is_none(),
            Change::Summary { .. } | Change::Question { .. } => false,
            _ => true,
        }
    }
    pub fn message(&self) -> Option<&Message> {
        match &self.change {
            Change::User { message, .. }
            | Change::Model { message, .. }
            | Change::Results { message, .. }
            | Change::Resolved { message, .. }
            | Change::Summary { message, .. } => Some(message),
            Change::Question { .. } => None,
            Change::Saved(record) => record.message.as_ref(),
        }
    }
    pub fn calls(&self) -> impl Iterator<Item = &Call> {
        self.message()
            .into_iter()
            .flat_map(|m| &m.blocks)
            .filter_map(|b| match &b.content {
                Content::Call(call) => Some(call),
                _ => None,
            })
    }
    pub fn cursor(&self) -> Cursor {
        Cursor {
            scope: self.scope.clone(),
            run: self.run.clone(),
            target: match &self.change {
                Change::Saved(r) if let Some(wait) = &r.waiting => wait.request.clone(),
                _ => self.id.clone(),
            },
            revision: self.revision,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub scope: Scope,
    pub run: RunId,
    pub target: MessageId,
    pub revision: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyKind {
    Answer,
    Cancelled,
    Review,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Pending {
    pub cursor: Cursor,
    pub calls: Vec<Call>,
}
#[derive(Clone, PartialEq, Eq)]
pub enum Recovery {
    Ready,
    Generate(Cursor),
    Review(Pending),
    Waiting(Pending),
    Complete,
}

/// Implementations atomically compare the previous revision and append.
/// Unknown commit outcomes are terminal: re-open and inspect before resuming.
pub trait Journal: Send + Sync {
    /// Raw media memory available to one request. When the history exceeds
    /// it the existing foreground compactor can summarize an earlier prefix.
    fn media_budget(&self) -> usize {
        64 << 20
    }
    /// Fetch an immutable, owner-scoped attachment for a model projection.
    fn resolve_media(
        &self,
        _scope: &Scope,
        _media: &crate::message::Media,
        _remaining: usize,
    ) -> Result<Vec<u8>> {
        Err(Error::Unsupported)
    }
    fn read(&self, scope: &Scope) -> Result<Vec<Entry>>;
    fn append(&self, scope: &Scope, entry: &Entry) -> Result<()>;
    /// Stores that support rollback also compare the immediately preceding
    /// event identity. A new branch can reuse a numeric revision.
    fn append_after(
        &self,
        scope: &Scope,
        entry: &Entry,
        _previous: Option<&MessageId>,
    ) -> Result<()> {
        self.append(scope, entry)
    }
}

/// Versioned host documents (task receipts, workspace snapshots and
/// artifact revisions) share the same ownership boundary as the journal.
pub struct Document {
    pub revision: u64,
    pub body: Vec<u8>,
}
pub trait Documents: Send + Sync {
    /// Only backends which verified an encrypted connection may hold tokens.
    fn encrypted(&self) -> bool {
        false
    }
    fn get(&self, scope: &Scope, key: &str) -> Result<Option<Document>>;
    /// Expected revision zero creates a new document.
    fn put(&self, scope: &Scope, key: &str, expected: u64, body: &[u8]) -> Result<u64>;
}

pub struct Session {
    scope: Scope,
    entries: Vec<Entry>,
    // Offsets belong to exactly this committed prefix. Restoring (including
    // after rollback) rebuilds them. They never reference hydrated media.
    ids: HashMap<String, usize>,
    runs: HashMap<RunId, usize>,
    inherited: usize,
    context_records: Vec<usize>,
    journal: Option<Arc<dyn Journal>>,
    summary: Option<usize>,
    // The checkpoint eligible for workspace binding, not necessarily the
    // newest checkpoint used to project the conversation.
    workspace_summary: Option<usize>,
    prefix: Option<String>,
    declarations: Option<String>,
    stale: bool,
    recovery: Recovery,
    /// Questions wait until uncertain effects in the same batch are reconciled.
    deferred: Vec<Call>,
}

impl Session {
    pub fn new(scope: Scope) -> Result<Self> {
        scope.validate()?;
        Ok(Self {
            scope,
            entries: vec![],
            ids: HashMap::new(),
            runs: HashMap::new(),
            inherited: 0,
            context_records: vec![],
            journal: None,
            summary: None,
            workspace_summary: None,
            prefix: None,
            declarations: None,
            stale: false,
            recovery: Recovery::Ready,
            deferred: vec![],
        })
    }
    pub fn scope(&self) -> &Scope {
        &self.scope
    }
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    pub fn revision(&self) -> u64 {
        self.entries.len() as u64
    }
    pub fn last(&self) -> Option<&Entry> {
        self.entries.last()
    }
    pub(crate) fn frozen_prefix(&self) -> Option<&crate::Prefix> {
        self.entries.iter().rev().find_map(|e| match &e.change {
            Change::User {
                frozen: Some(PrefixSnapshot::V1(p)),
                ..
            } => Some(p.as_ref()),
            _ => None,
        })
    }
    pub fn declarations(&self) -> Option<&str> {
        self.declarations.as_deref()
    }
    pub fn prefix(&self) -> Option<&str> {
        self.prefix.as_deref()
    }
    pub fn origin(&self, run: &RunId) -> Option<crate::Origin> {
        self.entries
            .iter()
            .rev()
            .take_while(|e| &e.run == run)
            .find_map(|e| match &e.change {
                Change::User { origin, .. } => Some(*origin),
                Change::Saved(saved) => saved.waiting.as_ref().map(|q| q.origin),
                _ => None,
            })
    }
    pub fn has_run(&self, run: &RunId) -> bool {
        self.runs.contains_key(run)
    }
    /// Physical position in this scope, including saved and inherited rows.
    pub fn event_position(&self, id: &str) -> Option<usize> {
        self.ids.get(id).copied()
    }
    /// Latest input (including steering) that originated in this session.
    pub fn local_input(&self, run: &RunId) -> Option<&Entry> {
        let i = *self.runs.get(run)?;
        let e = &self.entries[i];
        (i >= self.inherited && e.is_input()).then_some(e)
    }
    /// Committed model context and tool batches on this side of a fork.
    /// The caller interprets its own metadata, independent of the runtime.
    pub fn context_records(&self) -> impl ExactSizeIterator<Item = (usize, &Entry)> {
        self.context_records.iter().map(|&i| (i, &self.entries[i]))
    }
    /// Only a fully committed Results batch can acquire its question ID.
    /// Recovery may finish this write after a crash without dispatching tools.
    pub fn record_question(&mut self, id: MessageId) -> Result<&Entry> {
        let Recovery::Waiting(p) = self.recovery()? else {
            return Err(Error::Conflict);
        };
        let run = p.cursor.run.clone();
        let calls = p.calls.iter().map(|c| c.id.clone()).collect();
        self.append_with_id(&run, id, Change::Question { calls })
    }

    /// Match the actual resolution event, including after another turn,
    /// compaction, or restart. Call IDs alone can be reused by a later batch.
    pub fn answered(&self, request: &str) -> Option<(&Call, &Output)> {
        let (i, entry) = self.entries.iter().enumerate().rev().find(|(_, e)|
            matches!(&e.change, Change::Resolved {target, kind_of_reply: ReplyKind::Answer, ..} if target.0 == request))?;
        let Content::Result(out) = &entry.message()?.blocks.first()?.content else {
            return None;
        };
        let call = self.entries[..i]
            .iter()
            .rev()
            .take_while(|e| e.run == entry.run)
            .flat_map(Entry::calls)
            .find(|c| c.id == out.id && c.name == out.name)?;
        Some((call, out))
    }

    /// End the entire question group without asking the model to continue.
    pub fn cancel_question(&mut self, cursor: &Cursor) -> Result<&Entry> {
        let Recovery::Waiting(pending) = self.recovery()? else {
            return Err(Error::Conflict);
        };
        if &pending.cursor != cursor {
            return Err(Error::Conflict);
        }
        let outputs = pending
            .calls
            .iter()
            .map(|call| Output {
                id: call.id.clone(),
                name: call.name.clone(),
                body: r#"{"status":"cancelled"}"#.into(),
                media: vec![],
                aborted: false,
            })
            .collect();
        self.resolve(cursor, ReplyKind::Cancelled, outputs)
    }
    /// Only a trusted host, after checking external effects, may reconcile.
    /// No normal user submission or model response can take this path.
    pub fn reconcile(&mut self, cursor: &Cursor, receipts: Vec<Output>) -> Result<&Entry> {
        self.resolve(cursor, ReplyKind::Review, receipts)
    }
    pub(crate) fn resolve(
        &mut self,
        cursor: &Cursor,
        kind: ReplyKind,
        receipts: Vec<Output>,
    ) -> Result<&Entry> {
        if self.last().map(Entry::cursor).as_ref() != Some(cursor) {
            return Err(Error::Conflict);
        }
        self.append(
            &cursor.run,
            Change::Resolved {
                target: cursor.target.clone(),
                kind_of_reply: kind,
                message: Message {
                    role: Role::Tool,
                    blocks: receipts
                        .into_iter()
                        .map(|r| Content::Result(r).into())
                        .collect(),
                },
            },
        )
    }

    pub(crate) fn append(&mut self, run: &RunId, change: Change) -> Result<&Entry> {
        self.append_with_id(run, MessageId(Uuid::new_v4().to_string()), change)
    }

    pub(crate) fn append_with_id(
        &mut self,
        run: &RunId,
        id: MessageId,
        change: Change,
    ) -> Result<&Entry> {
        if matches!(change, Change::Saved(_)) {
            return Err(Error::Denied);
        }
        let entry = Entry {
            inherited_from: None,
            scope: self.scope.clone(),
            id,
            revision: self.revision() + 1,
            time_ms: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            run: run.clone(),
            change,
        };
        self.check(&entry)?;
        if let Some(journal) = &self.journal
            && let Err(error) =
                journal.append_after(&self.scope, &entry, self.last().map(|e| &e.id))
        {
            self.stale = true;
            return Err(error);
        }
        self.accept(entry);
        Ok(self.entries.last().expect("entry was appended"))
    }
}

#[cfg(test)]
#[path = "../tests/support/runtime_perf.rs"]
mod runtime_perf;

#[cfg(test)]
mod tests;
