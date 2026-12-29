use crate::{
    Error, Finish, Outcome, Result, Route, Scope, Usage,
    message::{Call, CallId, Content, Message, MessageId, Output, Role, RunId, replay},
    validate_user,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc, time::SystemTime};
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
    ids: HashSet<MessageId>,
    runs: HashSet<RunId>,
    journal: Option<Arc<dyn Journal>>,
    summary: Option<usize>,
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
            ids: HashSet::new(),
            runs: HashSet::new(),
            journal: None,
            summary: None,
            prefix: None,
            declarations: None,
            stale: false,
            recovery: Recovery::Ready,
            deferred: vec![],
        })
    }
    pub fn open(scope: Scope, journal: Arc<dyn Journal>) -> Result<Self> {
        scope.validate()?;
        let entries = journal.read(&scope)?;
        let mut session = Self::restore(scope, entries)?;
        session.journal = Some(journal);
        Ok(session)
    }
    pub fn restore(scope: Scope, entries: Vec<Entry>) -> Result<Self> {
        let mut session = Self::new(scope)?;
        for entry in entries {
            session.check(&entry)?;
            let inherited = entry.inherited_from.as_ref();
            if let Some(parent) = inherited {
                if parent.trim().is_empty()
                    || parent.contains('\0')
                    || parent == &session.scope.session
                    || session.entries.iter().any(|e| e.inherited_from.is_some())
                {
                    return Err(Error::Conflict);
                }
                session.accept(entry);
                if session.unresolved() {
                    return Err(Error::Unresolved);
                }
                session.recovery = Recovery::Complete;
            } else {
                session.accept(entry);
            }
        }
        Ok(session)
    }
    /// Copy only closed effects. A user message or a completed tool batch
    /// may predate the parent's next model step. A fork never owns that step.
    pub fn fork(&self, id: &str) -> Result<Self> {
        if id == self.scope.session || self.entries.iter().any(|e| e.inherited_from.is_some()) {
            return Err(Error::Conflict);
        }
        let mut scope = self.scope.clone();
        scope.session = id.to_string();
        let end = match self.recovery()? {
            Recovery::Review(_) | Recovery::Waiting(_) => self
                .entries
                .iter()
                .rposition(|e| {
                    matches!(e.change, Change::Model { .. } | Change::Saved(_))
                        && e.calls().next().is_some()
                })
                .ok_or(Error::Conflict)?,
            _ => self.entries.len(),
        };
        let mut inherited = self.entries[..end].to_vec();
        for e in &mut inherited {
            e.scope = scope.clone();
        }
        if let Some(last) = inherited.last_mut() {
            last.inherited_from = Some(self.scope.session.clone())
        }
        Self::restore(scope, inherited)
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
    pub fn compaction(&self) -> Option<&Entry> {
        self.summary.map(|i| &self.entries[i])
    }
    // ADK markers may follow excluded events and can overlap. Only native
    // summaries replace one contiguous range of physical journal rows.
    pub(crate) fn native_start(&self) -> usize {
        match self.compaction().map(|e| &e.change) {
            Some(Change::Summary { through, .. }) => *through as usize,
            _ => 0,
        }
    }
    pub fn through(&self) -> usize {
        if matches!(self.compaction().map(|e| &e.change), Some(Change::Saved(_))) {
            return self
                .entries
                .iter()
                .position(|e| {
                    !matches!(&e.change,
                        Change::Saved(s) if s.order.is_none() || s.checkpoint.is_some()
                    )
                })
                .unwrap_or(self.entries.len());
        }
        self.native_start()
    }

    /// Saved records can be reordered, hidden or covered by overlapping
    /// windows. The model projection and the compaction fence use one order.
    pub(crate) fn effective(entries: &[Entry]) -> impl Iterator<Item = &Entry> {
        let saved = entries.partition_point(|e| matches!(e.change, Change::Saved(_)));
        let mut ordered = entries[..saved]
            .iter()
            .filter_map(|e| {
                let Change::Saved(r) = &e.change else {
                    return None;
                };
                Some((r.order?, e))
            })
            .collect::<Vec<_>>();
        ordered.sort_by_key(|(order, _)| *order);
        ordered.into_iter().map(|(_, e)| e).chain(
            entries[saved..]
                .iter()
                .filter(|e| !matches!(e.change, Change::Summary { .. })),
        )
    }

    pub(crate) fn compactable_range(&self, through: usize, head: Option<&MessageId>) -> bool {
        let continuing = head.is_some() || self.live_head().is_some();
        self.entries[self.through()..through]
            .iter()
            .any(|e| Some(&e.id) != head && e.original() && (continuing || e.is_input()))
    }

    pub fn can_compact(&self) -> Result<bool> {
        Ok(
            matches!(self.recovery()?, Recovery::Complete | Recovery::Generate(_))
                && self.compactable_range(self.entries.len(), None),
        )
    }

    /// A shortened summary may end only at a completed turn or after an
    /// entire tool batch. Never split confirmations, answers or a call chain.
    pub(crate) fn compact_boundary(&self, cutoff: usize, foreground: bool) -> bool {
        if cutoff <= self.native_start() || cutoff > self.entries.len() {
            return false;
        }
        if cutoff == self.entries.len() {
            return true;
        }
        if self.entries[cutoff].is_input() && self.entries[cutoff].original() {
            // A physical cut must also be a prefix of the ADK projection.
            if let Change::Saved(s) = &self.entries[cutoff].change {
                let order = s.order.unwrap();
                return !self.entries[self.native_start()..cutoff].iter().any(|e|
                    matches!(&e.change, Change::Saved(r) if r.order.is_some_and(|o| o >= order)))
                    && !self.entries[cutoff..].iter().any(|e|
                    matches!(&e.change, Change::Saved(r) if r.order.is_some_and(|o| o < order)));
            }
            return true;
        }
        if !foreground {
            return false;
        }
        match &self.entries[cutoff - 1].change {
            Change::Results { outcomes, .. } => outcomes
                .iter()
                .all(|o| matches!(o, Outcome::Continue | Outcome::Final)),
            Change::Resolved { .. } => !matches!(
                self.entries[cutoff].change,
                Change::Resolved { .. } | Change::Question { .. }
            ),
            _ => false,
        }
    }

    pub fn live_head(&self) -> Option<&Entry> {
        let Change::Summary {
            live_head: Some(id),
            ..
        } = &self.compaction()?.change
        else {
            return None;
        };
        self.entries[..self.through()]
            .iter()
            .rev()
            .find(|e| &e.id == id)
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
    /// The snapshot for an unfinished turn is the generation at its input,
    /// even if that run already published a foreground summary.
    pub fn snapshot_marker(&self) -> &str {
        let end = if self.prefix.is_some() {
            self.entries
                .iter()
                .rposition(|e| matches!(e.change, Change::User { .. }))
                .unwrap_or_default()
        } else {
            self.entries.len()
        };
        self.entries[..end]
            .iter()
            .rev()
            // Imported history owns the initial workspace.v1 document,
            // including its public ADK compaction marker.
            .find(|e| matches!(e.change, Change::Summary { .. }))
            .map_or("", |e| e.id.0.as_str())
    }
    pub fn saved_snapshot(&self, source: SnapshotSource) -> bool {
        self.entries[self.through()..].iter().take_while(|e|matches!(e.change,Change::Saved(_)))
            .any(|e|matches!(&e.change, Change::Saved(r) if r.order.is_some()&&r.snapshot==Some(source)))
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
        self.runs.contains(run)
    }
    pub fn recovery(&self) -> Result<&Recovery> {
        if self.stale {
            Err(Error::Conflict)
        } else {
            Ok(&self.recovery)
        }
    }
    pub fn unresolved(&self) -> bool {
        self.stale || matches!(self.recovery, Recovery::Review(_) | Recovery::Waiting(_))
    }

    pub fn history(&self, route: &Route) -> Result<Vec<Message>> {
        let mut view = self.project(route, self.entries.len())?;
        self.hydrate(&mut view)?;
        Ok(view)
    }

    pub(crate) fn project(&self, route: &Route, end: usize) -> Result<Vec<Message>> {
        let mut history = Vec::new();
        if let Some(Entry {
            change: Change::Summary { message, .. },
            ..
        }) = self.compaction()
        {
            history.push(message.clone());
            if let Some(head) = self.live_head() {
                history.push(head.message().ok_or(Error::Conflict)?.clone());
            }
        }
        self.project_range(route, self.native_start(), end, history)
    }

    pub(crate) fn project_range(
        &self,
        route: &Route,
        start: usize,
        end: usize,
        mut history: Vec<Message>,
    ) -> Result<Vec<Message>> {
        for e in Self::effective(self.entries.get(start..end).ok_or(Error::Conflict)?) {
            match &e.change {
                Change::User {
                    snapshots, message, ..
                } => {
                    history.extend(snapshots.iter().map(|s| s.message.clone()));
                    history.push(message.clone());
                }
                Change::Model {
                    context, message, ..
                } => {
                    history.extend(context.iter().map(|item| item.message.clone()));
                    history.push(message.clone());
                }
                Change::Saved(r) => {
                    if let Some(m) = r.projected.as_ref().or(r.message.as_ref()) {
                        history.push(m.clone())
                    }
                }
                Change::Question { .. } | Change::Summary { .. } => (),
                Change::Resolved { message, .. } => {
                    // A waiting batch was never sent to the model. Materialize
                    // its final results once, in the model's original order.
                    if let Some(last) = history.last_mut().filter(|m| m.role == Role::Tool) {
                        for b in &message.blocks {
                            let Content::Result(reply) = &b.content else {
                                return Err(Error::Conflict);
                            };
                            if let Some(slot) = last
                                .blocks
                                .iter_mut()
                                .find(|o| matches!(&o.content,Content::Result(r) if r.id==reply.id))
                            {
                                *slot = b.clone();
                            } else {
                                last.blocks.push(b.clone());
                            }
                        }
                    } else {
                        history.push(message.clone());
                    }
                }
                _ => history.push(e.message().ok_or(Error::Conflict)?.clone()),
            }
        }
        Ok(replay(&history, &route.provider, route.signed_parts)?)
    }

    /// Hooks inspect stable references. Only the provider projection needs
    /// bytes, and a prefix may fit even when the full conversation does not.
    pub(crate) fn hydrate(&self, view: &mut [Message]) -> Result<()> {
        let mut remaining = self
            .journal
            .as_ref()
            .map_or(0, |store| store.media_budget());
        for message in view {
            if message.role != Role::User {
                continue;
            }
            for b in &mut message.blocks {
                if let Content::Media(m) = &mut b.content
                    && m.uri.starts_with("tuka-media://")
                {
                    if !m.bytes.is_empty() {
                        return Err(Error::Conflict);
                    }
                    m.bytes = self.journal.as_ref().ok_or(Error::Storage)?.resolve_media(
                        &self.scope,
                        m,
                        remaining,
                    )?;
                    remaining = remaining
                        .checked_sub(m.bytes.len())
                        .ok_or(Error::ContextLimit)?;
                }
            }
        }
        Ok(())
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

    fn check(&self, next: &Entry) -> Result<()> {
        if self.stale
            || next.scope != self.scope
            || next.revision != self.revision() + 1
            || self.ids.contains(&next.id)
        {
            return Err(Error::Conflict);
        }
        next.id.validate()?;
        next.run.validate()?;
        if let Some(message) = next.message() {
            message.validate()?;
        }
        let last = self.last();
        let same_run = last.is_some_and(|e| e.run == next.run);
        match &next.change {
            Change::Saved(record) => {
                if last.is_some_and(|e| !matches!(e.change, Change::Saved(_))) {
                    return Err(Error::Conflict);
                }
                if let Some(wait) = &record.waiting {
                    wait.request.validate()?;
                    if wait.call.name != "ask_user"
                        || !self.entries.iter().rev().any(|e| {
                            e.run == next.run
                                && e.id == wait.original
                                && e.calls().any(|c| c == &wait.call)
                        })
                    {
                        return Err(Error::Conflict);
                    }
                }
                if let Some(m) = &record.projected {
                    m.validate()?
                }
            }
            Change::User {
                message,
                prefix,
                frozen,
                declarations,
                snapshots,
                origin,
                ..
            } => {
                validate_user(message)?;
                if origin.steered {
                    let mut prior = self.origin(&next.run).ok_or(Error::Conflict)?;
                    prior.steered = true;
                    if !same_run
                        || &prior != origin
                        || !snapshots.is_empty()
                        // validate_user already restricts blocks to text and media.
                        // Steering only accepts saved references, never inline data.
                        || message.blocks.iter().any(|b| {
                            matches!(&b.content, Content::Media(m) if !m.uri.starts_with("tuka-media://") || !m.bytes.is_empty())
                        })
                    {
                        return Err(Error::Conflict);
                    }
                }
                // Per-input snapshots (e.g. a fork boundary or first authorized
                // MCP discovery) are append-only. Frozen declarations and
                // system messages are still checked by their fingerprints.
                for s in snapshots {
                    validate_user(&s.message)?;
                }
                if self.unresolved() {
                    return Err(Error::Unresolved);
                }
                if let Some(PrefixSnapshot::V1(p)) = frozen
                    && (p.fingerprint()? != *prefix || p.declarations_hash()? != *declarations)
                {
                    return Err(Error::Conflict);
                }
                if prefix.is_empty()
                    || declarations.is_empty()
                    || self.declarations().is_some_and(|d| d != declarations)
                    || self.has_run(&next.run) != origin.steered
                    || self.prefix().is_some_and(|p| p != prefix)
                {
                    return Err(Error::Conflict);
                }
            }
            Change::Model {
                message,
                context,
                finish,
                ..
            } => {
                for note in context {
                    note.validate()?;
                }
                if !same_run
                    || !matches!(self.recovery, Recovery::Generate(_))
                    || message.role != Role::Assistant
                    || (*finish == Finish::Answer && message.blocks.is_empty())
                    || message.blocks.iter().any(|b| {
                        matches!(b.content, Content::Result(_) | Content::HistoricalResult(_))
                    })
                {
                    return Err(Error::Conflict);
                }
                let mut ids = HashSet::new();
                for call in next.calls() {
                    if *finish != Finish::Answer || !ids.insert(&call.id) {
                        return Err(Error::Protocol);
                    }
                }
            }
            Change::Results {
                message,
                outcomes,
                edits,
            } => {
                let model = last
                    .filter(|e| matches!(e.change, Change::Model { .. }))
                    .ok_or(Error::Conflict)?;
                if !same_run || message.blocks.len() != outcomes.len() {
                    return Err(Error::Conflict);
                }
                validate_outputs(message, model.calls(), Some(outcomes))?;
                // Receipts must be an ordered subsequence of this result batch.
                let mut outputs = message.blocks.iter();
                for edit in edits {
                    if edit.files.is_empty()
                        || edit
                            .files
                            .iter()
                            .any(|f| f.path.is_empty() || (f.before.is_none() && f.after.is_none()))
                        || !outputs.any(
                            |b| matches!(&b.content,Content::Result(o) if o.id == edit.call_id),
                        )
                    {
                        return Err(Error::Conflict);
                    }
                }
            }
            Change::Question { calls } => {
                let Recovery::Waiting(pending) = &self.recovery else {
                    return Err(Error::Conflict);
                };
                if !same_run
                    || !matches!(last.map(|e| &e.change), Some(Change::Results { .. }))
                    || pending.calls.iter().map(|c| &c.id).ne(calls)
                {
                    return Err(Error::Conflict);
                }
            }
            Change::Resolved {
                target,
                kind_of_reply,
                message,
            } => {
                let pending = match (kind_of_reply, &self.recovery) {
                    (ReplyKind::Review, Recovery::Review(p))
                    | (ReplyKind::Answer | ReplyKind::Cancelled, Recovery::Waiting(p)) => p,
                    _ => return Err(Error::Unresolved),
                };
                if !same_run || &pending.cursor.target != target {
                    return Err(Error::Conflict);
                }
                if *kind_of_reply == ReplyKind::Answer && message.blocks.len() == 1 {
                    let Content::Result(output) = &message.blocks[0].content else {
                        return Err(Error::Conflict);
                    };
                    let call = pending
                        .calls
                        .iter()
                        .find(|c| c.id == output.id)
                        .ok_or(Error::Conflict)?;
                    validate_outputs(message, std::iter::once(call), None)?;
                } else {
                    validate_outputs(message, pending.calls.iter(), None)?;
                }
            }
            Change::Summary {
                through,
                message,
                live_head,
                idle,
                ..
            } => {
                if idle.is_some_and(|record| {
                    live_head.is_some() || !record.useful() || *through != self.revision()
                }) {
                    return Err(Error::Conflict);
                }
                // Old Rust builds could append a redundant summary over a
                // fully covered ADK window. Validate its original physical
                // fence on replay. New plans require effective content.
                if self.unresolved()
                    || *through <= self.native_start() as u64
                    || *through > self.revision()
                {
                    return Err(Error::Conflict);
                }
                validate_user(message)?;
                let cutoff = *through as usize;
                if let Some(id) = live_head {
                    if !same_run
                        || !self.compact_boundary(cutoff, true)
                        || !matches!(self.recovery, Recovery::Generate(_))
                        || !self
                            .entries
                            .iter()
                            .rev()
                            .take_while(|e| e.run == next.run)
                            .find(|e| matches!(e.change, Change::User { .. }))
                            .is_some_and(|head| &head.id == id)
                        || !self.entries[self.native_start()..cutoff]
                            .iter()
                            .any(|e| e.id != *id && !matches!(e.change, Change::Summary { .. }))
                    {
                        return Err(Error::Conflict);
                    }
                    return Ok(());
                }
                if self.has_run(&next.run)
                    || (idle.is_some() && !matches!(self.recovery, Recovery::Complete))
                {
                    return Err(Error::Conflict);
                }
                if !self.compact_boundary(cutoff, false) {
                    return Err(Error::Conflict);
                }
                if self.live_head().is_none()
                    && !self.entries[self.native_start()..cutoff]
                        .iter()
                        .any(Entry::is_input)
                {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(())
    }
    fn accept(&mut self, entry: Entry) {
        let cursor = entry.cursor();
        if entry.checkpoint() {
            self.summary = Some(self.entries.len());
        }
        self.recovery = match &entry.change {
            Change::Saved(record) => match &record.waiting {
                Some(wait) => Recovery::Waiting(Pending {
                    cursor,
                    calls: vec![wait.call.clone()],
                }),
                None => Recovery::Complete,
            },
            Change::User {
                prefix,
                declarations,
                ..
            } => {
                self.declarations = Some(declarations.clone());
                self.prefix = Some(prefix.clone());
                Recovery::Generate(cursor)
            }
            Change::Model { finish, .. } => {
                let calls: Vec<_> = entry.calls().cloned().collect();
                if !calls.is_empty() {
                    Recovery::Review(Pending { cursor, calls })
                } else if matches!(finish, Finish::Answer | Finish::Interrupted) {
                    Recovery::Complete
                } else {
                    Recovery::Generate(cursor)
                }
            }
            Change::Results { outcomes, .. } => {
                let mut uncertain = vec![];
                for (i, call) in self.entries.last().unwrap().calls().enumerate() {
                    match outcomes.get(i) {
                        Some(Outcome::Question) => self.deferred.push(call.clone()),
                        None | Some(Outcome::Interrupted) => uncertain.push(call.clone()),
                        _ => (),
                    }
                }
                if !uncertain.is_empty() {
                    Recovery::Review(Pending {
                        cursor,
                        calls: uncertain,
                    })
                } else if !self.deferred.is_empty() {
                    Recovery::Waiting(Pending {
                        cursor,
                        calls: std::mem::take(&mut self.deferred),
                    })
                } else if outcomes.contains(&Outcome::Final) {
                    Recovery::Complete
                } else {
                    Recovery::Generate(cursor)
                }
            }
            Change::Question { .. } => {
                let Recovery::Waiting(p) = &self.recovery else {
                    unreachable!()
                };
                Recovery::Waiting(Pending {
                    cursor,
                    calls: p.calls.clone(),
                })
            }
            Change::Resolved {
                kind_of_reply: ReplyKind::Cancelled,
                ..
            } => Recovery::Complete,
            Change::Resolved { message, .. } => {
                if let Recovery::Waiting(pending) = &self.recovery
                    && pending.calls.len() > message.blocks.len()
                    && let Content::Result(answer) = &message.blocks[0].content
                {
                    self.deferred
                        .extend(pending.calls.iter().filter(|c| c.id != answer.id).cloned());
                }
                if self.deferred.is_empty() {
                    Recovery::Generate(cursor)
                } else {
                    Recovery::Waiting(Pending {
                        cursor,
                        calls: std::mem::take(&mut self.deferred),
                    })
                }
            }
            Change::Summary { live_head, .. } => {
                if live_head.is_some() {
                    Recovery::Generate(cursor)
                } else {
                    self.prefix = None;
                    Recovery::Complete
                }
            }
        };
        // Finish the live turn with its original frozen workspace. Only a
        // subsequent turn may refresh the snapshot after foreground compaction.
        if matches!(self.recovery, Recovery::Complete)
            && self
                .summary
                .is_some_and(|i| self.entries.get(i).is_some_and(|e| e.run == entry.run))
        {
            self.prefix = None;
        }
        self.runs.insert(entry.run.clone());
        self.ids.insert(entry.id.clone());
        self.entries.push(entry);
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

fn validate_outputs<'a>(
    message: &Message,
    mut calls: impl Iterator<Item = &'a Call>,
    outcomes: Option<&[Outcome]>,
) -> Result<()> {
    if message.role != Role::Tool || message.blocks.is_empty() {
        return Err(Error::Conflict);
    }
    for (i, block) in message.blocks.iter().enumerate() {
        let Content::Result(o) = &block.content else {
            return Err(Error::Conflict);
        };
        if block.replay.is_some()
            || !calls
                .next()
                .is_some_and(|c| c.id == o.id && c.name == o.name)
            || o.aborted != outcomes.is_some_and(|v| v[i] == Outcome::Interrupted)
            || serde_json::from_str::<serde_json::Value>(&o.body).is_err()
        {
            return Err(Error::Conflict);
        }
    }
    if calls.next().is_some() && !outcomes.is_some_and(|v| v.contains(&Outcome::Interrupted)) {
        return Err(Error::Unresolved);
    }
    Ok(())
}
