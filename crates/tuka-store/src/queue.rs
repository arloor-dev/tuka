//! Durable user FIFO. A worker owns a run only after claim commits. The
//! User journal append changes "claimed" to "running" in that same SQLite
//! transaction. Resume and control actions never consume a queued message.
mod actions;
pub mod catalog;
pub mod channels;
pub(crate) mod durable;
mod fork;
mod handoff;
mod history;
pub mod projects;
mod receipts;
pub(super) mod saved;
pub mod schedules;
use crate::{Store, database, ensure, scope_id};
pub use fork::{Fork, SideChat};
pub use history::{HistoryEdit, Retirement, RollbackStop};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::SystemTime};
use tuka_runtime::{Change, Entry, Error, Recovery, Result, Scope, Session, Stop, message::RunId};
use uuid::Uuid;

pub(crate) const MEDIA_BUDGET: usize = 1 << 30;
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn new_id() -> String {
    Uuid::new_v4().to_string()
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub operation_id: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub item_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    pub state: String,
    pub revision: u64,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Command {
    #[serde(skip)]
    pub submission_digest: Option<String>,
    // Derived by the host from owner-scoped media metadata, never from the request.
    #[serde(skip)]
    pub media_bytes: usize,
    pub operation_id: String,
    pub issued_at: u64,
    pub history_epoch: u64,
    pub expected_revision: u64,
    pub item_id: String,
    pub item_version: u64,
    pub edit_id: String,
    pub target_run_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target_event_id: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub target_event_revision: u64,
    pub target_question_id: String,
    pub target_operation_id: String,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<Value>,
    pub action: String,
}
fn is_zero(n: &u64) -> bool {
    *n == 0
}
impl Command {
    fn fingerprint(&self, sid: &str, input: Option<&Value>) -> Result<String> {
        let now = now_ms();
        if self.operation_id.trim().is_empty()
            || self.operation_id.len() > 128
            || self.operation_id.contains('\0')
            || self.issued_at > now + 300_000
            || now.saturating_sub(self.issued_at) > 7 * 86_400_000
        {
            return Err(Error::Input);
        }
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(sid, self, input)).map_err(|_| Error::Input)?)
        ))
    }
    pub fn fresh(action: &str) -> Self {
        Self {
            operation_id: new_id(),
            issued_at: now_ms(),
            action: action.into(),
            ..Default::default()
        }
    }
}
#[derive(Default, Clone, Serialize, Deserialize)]
struct Item {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<channels::Route>,
    id: String,
    position: u64,
    version: u64,
    state: String,
    input: Value,
    #[serde(default)]
    media_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mcp_authority: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    inherited_mcp: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote_lease: Option<[u8; 16]>,
    error: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    previous_model: String,
    editor: String,
    expires: u64,
}
impl Item {
    fn owned_by(&self, q: &Queue) -> bool {
        self.origin.is_empty()
            && self.remote_lease == q.remote_lease
            && (self.remote_lease.is_some()
                || (self.mcp_authority.is_some() || self.inherited_mcp)
                    == q.mcp_authority.is_some())
    }
    fn can_take_over(&self, q: &Queue) -> bool {
        self.origin.is_empty() && self.remote_lease.is_some() && q.remote_lease.is_some()
    }
    fn steerable(&self) -> bool {
        let text = self.input["message"].as_str().unwrap_or_default();
        let has_media = ["images", "files"]
            .iter()
            .any(|k| self.input[*k].as_array().is_some_and(|v| !v.is_empty()));
        (!text.trim().is_empty() || has_media)
            && text.len() <= 65536
            && !text.contains('\0')
            && !matches!(
                text.split_whitespace().next(),
                Some("/plan" | "/approve" | "/keep")
            )
            && self.input["mode"] != "plan"
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Flight {
    pub run: RunId,
    pub kind: String,
    pub phase: String,
    pub event: Option<String>,
    item: Item,
}
impl Flight {
    fn permits_steering(&self, q: &Queue) -> bool {
        self.phase == "running"
            && self.kind != "manual_compaction"
            && self.source() == "client"
            && if self.item.id.is_empty() && self.kind != "legacy" {
                q.remote_lease.is_none()
            } else {
                self.item.owned_by(q)
            }
    }
    fn manual(run: RunId) -> Self {
        Self {
            run,
            kind: "manual_compaction".into(),
            phase: "running".into(),
            event: None,
            item: Item::default(),
        }
    }
    fn resuming(tx: &Transaction<'_>, id: i64, run: RunId) -> Result<Self> {
        let input: String = tx
            .query_row(
                "SELECT event FROM journal WHERE scope=? AND run=? ORDER BY revision LIMIT 1",
                params![id, run.0],
                |r| r.get(0),
            )
            .map_err(database)?;
        Ok(Self {
            run,
            kind: "resume".into(),
            phase: "running".into(),
            event: Some(input),
            item: Item::default(),
        })
    }
    pub fn restore_lease(&mut self, session: &Session) {
        if self.item.remote_lease.is_none() {
            self.item.remote_lease = session.origin(&self.run).and_then(|o| o.remote_lease)
        }
    }
    pub fn remote_lease(&self) -> Option<[u8; 16]> {
        self.item.remote_lease
    }
    pub fn mcp_authority(&self) -> Option<[u8; 32]> {
        self.item.mcp_authority
    }
    pub fn input(&self) -> &Value {
        &self.item.input
    }
    pub fn source(&self) -> &str {
        if self.item.origin.is_empty() {
            "client"
        } else {
            &self.item.origin
        }
    }
    pub fn item_id(&self) -> &str {
        &self.item.id
    }
    // A reviewed turn can resume without the original FIFO payload. Recover
    // just the receipt identity, never the input or its execution authority.
    fn submission_id(&self, tx: &Transaction<'_>, scope: &Scope) -> Result<String> {
        if self.kind != "resume" || !self.item.id.is_empty() {
            return Ok(self.item.id.clone());
        }
        Ok(tx.query_row(
            "SELECT item FROM operations WHERE app=? AND user=? AND agent=? AND session=? AND run=? AND state='accepted'",
            params![scope.app, scope.user, scope.agent, scope.session, self.run.0],
            |row| row.get(0),
        ).optional().map_err(database)?.unwrap_or_default())
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Wait {
    flight: Flight,
    target: String,
}
/// Temporary durable inbox. Once Resolved commits the journal is the receipt.
#[derive(Clone, Serialize, Deserialize)]
pub struct EarlyQuestion {
    pub run: RunId,
    pub request: String,
    pub call: tuka_runtime::message::Call,
    pub created: u64,
    pub answer: Option<tuka_runtime::message::Output>,
    #[serde(default)]
    pub closed: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Lane {
    pub session: String,
    pub revision: u64,
    pub epoch: u64,
    pub active: Option<Flight>,
    pub pause: String,
    pub gate: String,
    pub last_finish: u64,
    queue: Vec<Item>,
    position: u64,
    waiting: Option<Wait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub early: Option<EarlyQuestion>,
    priority: String,
    last_error: Option<(RunId, String)>,
    // Only the sanitized error returned to clients. The live tape is evictable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_error_detail: Option<Value>,
    // The outcome belongs to the attempt, even when there is no FIFO to pause.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    last_cancelled: bool,
}

impl Lane {
    fn empty(session: String) -> Self {
        Self {
            session,
            revision: 0,
            epoch: 0,
            active: None,
            pause: String::new(),
            gate: "ready".into(),
            last_finish: 0,
            queue: vec![],
            position: 0,
            waiting: None,
            early: None,
            priority: String::new(),
            last_error: None,
            last_error_detail: None,
            last_cancelled: false,
        }
    }
    pub fn question(&self) -> Option<&str> {
        self.waiting.as_ref().map(|w| w.target.as_str())
    }
    pub fn stopping_question(&self) -> Option<&str> {
        self.waiting
            .as_ref()
            .filter(|w| w.flight.phase == "stopping")
            .map(|w| w.target.as_str())
    }
    /// A visible question can precede the durable tool barrier. It ceases
    /// to be actionable as soon as the answer or a targeted stop wins.
    pub fn pending_question(&self) -> Option<&str> {
        if self.stopping_question().is_some()
            || self.active.as_ref().is_some_and(|a| a.phase == "stopping")
        {
            return None;
        }
        match &self.early {
            Some(q) => q.answer.is_none().then_some(q.request.as_str()),
            None => self.question(),
        }
    }
    pub fn dispatchable(&self) -> bool {
        self.eligible().is_some()
    }
    pub fn idle_ready(&self) -> bool {
        self.active.is_none()
            && self.gate == "ready"
            && self.queue.is_empty()
            && self.pause.is_empty()
            && self.waiting.is_none()
            && self.last_error.is_none()
    }
    pub fn running(&self) -> bool {
        self.active.is_some()
    }
    pub fn last_cancelled(&self) -> bool {
        self.last_cancelled
    }
    pub fn last_error_code(&self) -> Option<&str> {
        self.last_error.as_ref().map(|(_, code)| code.as_str())
    }
    pub fn last_run_error(&self) -> Option<Value> {
        let (run, code) = self.last_error.as_ref()?;
        let mut error = self.last_error_detail.clone().unwrap_or_else(|| json!({}));
        error["runId"] = json!(run);
        error["code"] = json!(code);
        Some(error)
    }
    pub fn conversion_input(&self, id: &str) -> Result<&Value> {
        self.queue
            .iter()
            .find(|i| i.id == id && i.state == "converting")
            .map(|i| &i.input)
            .ok_or(Error::Conflict)
    }
    pub fn pending(&self) -> usize {
        self.queue.len()
    }
    fn settle_stop_receipts(
        &self,
        tx: &Transaction<'_>,
        scope: &Scope,
        run: &RunId,
        outcome: &str,
    ) -> Result<()> {
        // A live stop and a parked-question cancellation reserve different
        // states. A worker can also stop with effects still to be reviewed.
        tx.execute(
            "UPDATE operations SET state=?,revision=?
             WHERE app=? AND user=? AND agent=? AND session=? AND run=? AND state IN ('stopping','cancelling')",
            params![outcome, self.revision + 1, scope.app, scope.user, scope.agent, scope.session, run.0],
        ).map_err(database)?;
        tx.execute(
            "UPDATE tuka_run_operations SET result=?
             WHERE app=? AND user=? AND sid=? AND namespace='client' AND run=? AND result IN ('stopping','cancelling')",
            params![outcome, scope.app, scope.user, scope.session, run.0],
        ).map_err(database)?;
        Ok(())
    }
    fn mark_cancelled(&mut self, tx: &Transaction<'_>, scope: &Scope, run: &RunId) -> Result<()> {
        self.settle_stop_receipts(tx, scope, run, "cancelled")?;
        self.last_cancelled = true;
        self.last_error = None;
        self.pause = if self.queue.is_empty() {
            String::new()
        } else {
            "stopped".into()
        };
        Ok(())
    }
    fn remove_item(&mut self, index: usize) -> Item {
        let item = self.queue.remove(index);
        if self.priority == item.id {
            self.priority.clear();
        }
        if self.queue.is_empty() && self.gate != "needs_review" {
            self.pause.clear();
        }
        item
    }
    pub fn snapshot(&self, q: &Queue, boot: &str, instance: &str, can_steer: bool) -> Value {
        let enabled = q.shared_runs;
        let can_steer = can_steer
            && enabled
            && self.question().is_none()
            && self.early.is_none()
            && self.active.as_ref().is_some_and(|a| a.permits_steering(q));
        let mut allowed = if enabled { vec!["enqueue"] } else { vec![] };
        if enabled && let Some(head) = self.queue.first() {
            if self.pause.is_empty() {
                allowed.push("pause")
            } else if self.gate == "ready" && head.state == "queued" {
                allowed.push("resume")
            }
        }
        let active=self.active.as_ref().map(|a|{
            let stop=a.phase!="stopping";
            let steer=can_steer&&a.phase=="running";
            if enabled && stop{allowed.push("stop")}
            if steer{allowed.push("steer")}
            let mut v=json!({"runId":a.run,"historyEpoch":self.epoch,"kind":a.kind,"phase":a.phase,"canStop":stop,"canSteer":steer});
            // A snapshot may reach the sender before input_committed. Only
            // the matching submission should claim this turn's user event.
            if !a.item.id.is_empty() && a.item.origin.is_empty(){v["itemId"]=json!(a.item.id);}
            if let Some(event)=&a.event{v["committedEventId"]=json!(event);}
            v
        });
        let mut priority =
            self.active.is_none() && self.gate == "ready" && self.priority.is_empty();
        let queue:Vec<_>=self.queue.iter().map(|item|{
            priority &= item.state=="queued";
            let own=enabled && item.owned_by(q);
            let mut actions=vec![];
            if !matches!(self.gate.as_str(),"mutating"|"deleted"){
                match item.state.as_str(){
                    "editing" if own=>actions.extend(["save_edit","abort_edit"]),
                    "needs_review"=>actions.push("resolve_review"),
                    "queued"|"blocked"=>{
                        actions.push("remove");
                        if enabled && item.state=="blocked"{
                            match item.error.as_str(){
                                "lease_expired"=>{if item.can_take_over(q){actions.push("take_over")}},
                                "model_switch_context_exceeded"=>{if own{actions.push("retry_previous_model")}},
                                _=>actions.push("retry_blocked"),
                            }
                        }
                        if own{actions.push("edit")}
                        if enabled && priority{actions.push("send_now");}
                        if can_steer && own && item.state=="queued" && item.steerable(){actions.push("convert_to_steer");}
                    }
                    _=>{}
                }
            }
            let mut v=json!({"itemId":item.id,"itemVersion":item.version,"position":item.position,
                "state":item.state,"origin":if item.origin.is_empty(){"client"}else{&item.origin},"allowedActions":actions,"input":item.input});
            if !item.error.is_empty(){v["errorCode"]=json!(item.error);}
            if !item.previous_model.is_empty(){v["previousModel"]=json!(item.previous_model);}
            v
        }).collect();
        let mut view = json!({"sessionId":self.session,"historyEpoch":self.epoch,"revision":self.revision,
            "gate":self.gate,"active":active,"queue":queue,"bootId":boot,"instanceId":instance,"allowedActions":allowed});
        if let Some(q) = self.pending_question() {
            view["questionId"] = json!(q);
        }
        if !self.pause.is_empty() {
            view["pauseReason"] = json!(self.pause);
        }
        if self.last_finish > 0 {
            view["lastFinishAt"] = json!(self.last_finish);
        }
        if let Some(error) = self.last_run_error() {
            view["lastRunError"] = error;
        }
        view
    }
    fn eligible(&self) -> Option<usize> {
        if self.running()
            || self.gate != "ready"
            || (!self.pause.is_empty() && self.priority.is_empty())
        {
            return None;
        }
        self.queue
            .iter()
            .take_while(|i| i.state == "queued")
            .position(|i| self.priority.is_empty() || i.id == self.priority)
    }
    fn expire(&mut self) -> bool {
        let mut changed = false;
        for item in &mut self.queue {
            if item.state == "editing" && item.expires <= now_ms() {
                item.editor.clear();
                item.expires = 0;
                item.state = if item.error.is_empty() {
                    "queued"
                } else {
                    "blocked"
                }
                .into();
                item.version += 1;
                changed = true;
            }
        }
        if changed {
            self.priority.clear();
            if self.pause.is_empty() {
                self.pause = "edit_expired".into();
            }
        }
        changed
    }
}
fn load(conn: &Connection, id: i64) -> Result<Option<Lane>> {
    let row: Option<(Vec<u8>, u64)> = conn
        .query_row(
            "SELECT state,revision FROM lanes WHERE scope=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(database)?;
    row.map(|(body, revision)| {
        let state: Lane = serde_json::from_slice(&body).map_err(|_| Error::Storage)?;
        if state.revision != revision {
            return Err(Error::Conflict);
        }
        Ok(state)
    })
    .transpose()
}
fn save(tx: &Transaction<'_>, id: i64, lane: &mut Lane) -> Result<()> {
    if lane.running() {
        lane.last_error = None;
        lane.last_cancelled = false;
    }
    if lane.last_error.is_none() {
        lane.last_error_detail = None;
    }
    lane.revision += 1;
    let body = serde_json::to_vec(lane).map_err(|_| Error::Storage)?;
    let rows=tx.execute("INSERT INTO lanes(scope,state,revision,pending,updated_ms) VALUES(?,?,?,?,?)
        ON CONFLICT(scope) DO UPDATE SET state=excluded.state,revision=excluded.revision,pending=excluded.pending,updated_ms=excluded.updated_ms
        WHERE lanes.revision+1=excluded.revision",params![id,body,lane.revision,lane.pending(),now_ms()]).map_err(database)?;
    if rows != 1 {
        return Err(Error::Conflict);
    }
    catalog::save_lane(tx, id, lane)
}

// Keep the native submission receipt after the item leaves the FIFO. The
// last error displayed on a session can be cleared by a later attempt.
fn finish_item(tx: &Transaction<'_>, scope: &Scope, item: &str, state: &str) -> Result<()> {
    // Review can open another question on this same submission.
    if !item.is_empty() && state != "needs_review" {
        tx.execute("UPDATE operations SET state=? WHERE app=? AND user=? AND agent=? AND session=? AND item=? AND state='accepted'",
            params![state, scope.app, scope.user, scope.agent, scope.session, item]).map_err(database)?;
    }
    Ok(())
}

pub(super) fn committed(tx: &Transaction<'_>, id: i64, entry: &Entry) -> Result<()> {
    let Some(mut lane) = load(tx, id)? else {
        return Ok(());
    };
    catalog::committed(tx, id, entry)?;
    if let Change::Summary {
        idle: Some(fence), ..
    } = &entry.change
    {
        let visible:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM navigation WHERE scope=? AND NOT archived AND NOT running)",[id],|r|r.get(0)).map_err(database)?;
        if !visible
            || !lane.idle_ready()
            || lane.epoch != fence.epoch
            || lane.revision != fence.queue_revision
            || !fence.useful()
        {
            return Err(Error::Conflict);
        }
        return Ok(());
    }
    if matches!(entry.change, Change::Summary { .. })
        && lane.active.is_none()
        && lane.gate == "ready"
    {
        return Ok(());
    }
    if let Change::Resolved {
        kind_of_reply: tuka_runtime::ReplyKind::Review,
        target,
        ..
    } = &entry.change
    {
        if lane.gate != "needs_review"
            || lane.running()
            || !lane
                .last_error
                .as_ref()
                .is_some_and(|(run, _)| run == &entry.run)
        {
            return Err(Error::Conflict);
        }
        // A question may have shared this batch with an interrupted tool.
        // Rebuild the waiting gate in the *same* transaction as the receipt.
        let previous: Vec<u8> = tx
            .query_row(
                "SELECT body FROM journal WHERE scope=? AND revision=? AND event=? AND run=?",
                params![id, entry.revision - 1, target.0, entry.run.0],
                |r| r.get(0),
            )
            .optional()
            .map_err(database)?
            .ok_or(Error::Conflict)?;
        let previous: Entry = serde_json::from_slice(&previous).map_err(|_| Error::Storage)?;
        lane.last_error = None;
        lane.early = None;
        lane.pause = if lane.pending() == 0 {
            String::new()
        } else {
            "manual".into()
        };
        lane.gate = "ready".into();
        if matches!(&previous.change, Change::Results{outcomes,..} if outcomes.contains(&tuka_runtime::Outcome::Question))
        {
            lane.gate = "waiting_for_user".into();
            lane.waiting = Some(Wait {
                flight: Flight::resuming(tx, id, entry.run.clone())?,
                target: entry.id.0.clone(),
            });
        }
        return save(tx, id, &mut lane);
    }
    if let Change::Resolved {
        kind_of_reply: tuka_runtime::ReplyKind::Cancelled,
        target,
        ..
    } = &entry.change
    {
        if lane.gate != "waiting_for_user"
            || lane.question() != Some(&target.0)
            || lane.running()
            || !lane
                .waiting
                .as_ref()
                .is_some_and(|w| w.flight.run == entry.run)
        {
            return Err(Error::Conflict);
        }
        let wait = lane.waiting.take().ok_or(Error::Conflict)?;
        let s = &entry.scope;
        finish_item(tx, s, &wait.flight.submission_id(tx, s)?, "cancelled")?;
        lane.early = None;
        lane.gate = "ready".into();
        lane.mark_cancelled(tx, s, &entry.run)?;
        lane.last_finish = now_ms().max(lane.last_finish + 1);
        return save(tx, id, &mut lane);
    }
    if let Change::Resolved { target, .. } = &entry.change
        && lane
            .early
            .as_ref()
            .is_some_and(|q| q.run == entry.run && q.request == target.0)
    {
        lane.early = None;
        save(tx, id, &mut lane)?;
    }
    let flight = lane
        .active
        .as_mut()
        .filter(|f| f.run == entry.run)
        .ok_or(Error::Conflict)?;
    if flight.kind == "manual_compaction" {
        if !matches!(
            entry.change,
            Change::Summary {
                live_head: None,
                ..
            }
        ) || flight.phase != "running"
            || flight.event.is_some()
        {
            return Err(Error::Conflict);
        }
        flight.event = Some(entry.id.0.clone());
        save(tx, id, &mut lane)?;
    } else if matches!(&entry.change, Change::User { origin,.. } if !origin.steered) {
        if flight.event.is_some() || flight.phase != "claimed" {
            return Err(Error::Conflict);
        }
        flight.event = Some(entry.id.0.clone());
        flight.phase = "running".into();
        // Bind an override to this User append, never to an unexecuted
        // submission. Rollback removes the binding with the journal row.
        if let Some(chat) = flight.item.input.get("chatModel").filter(|v| !v.is_null()) {
            let model = chat["id"].as_str().ok_or(Error::Input)?;
            let level = chat["thinkingLevel"].as_str().ok_or(Error::Input)?;
            tx.execute(
                "INSERT INTO chat_turns(scope,revision,model,thinking) VALUES(?,?,?,?)",
                params![id, entry.revision, model, level],
            )
            .map_err(database)?;
        }
        save(tx, id, &mut lane)?;
    } else if flight.event.is_none() {
        return Err(Error::Conflict);
    }
    Ok(())
}

#[derive(Clone)]
pub struct Queue {
    store: Arc<Store>,
    app: String,
    user: String,
    agent: String,
    shared_runs: bool,
    fallback_roots: Vec<std::path::PathBuf>,
    mcp_authority: Option<[u8; 32]>,
    remote_lease: Option<[u8; 16]>,
}
impl Queue {
    pub fn new(store: Arc<Store>, app: &str, user: &str, agent: &str) -> Result<Self> {
        let q = Self {
            store,
            app: app.into(),
            user: user.into(),
            agent: agent.into(),
            shared_runs: true,
            fallback_roots: vec![],
            mcp_authority: None,
            remote_lease: None,
        };
        q.scope("validate").validate()?;
        if q.store.files.is_some() {
            q.index_saved()?;
        }
        q.initialize_catalog()?;
        Ok(q)
    }
    pub fn with_shared_runs(mut self, enabled: bool) -> Self {
        self.shared_runs = enabled;
        self
    }
    pub fn shared_runs(&self) -> bool {
        self.shared_runs
    }
    pub fn with_fallback_roots(mut self, roots: &[std::path::PathBuf]) -> Self {
        self.fallback_roots = roots.to_owned();
        self
    }
    pub fn with_remote_lease(mut self, id: [u8; 16]) -> Self {
        self.remote_lease = Some(id);
        self.mcp_authority = None;
        self
    }
    pub fn with_mcp_authority(mut self, authority: Option<[u8; 32]>) -> Self {
        self.mcp_authority = authority;
        self
    }
    pub fn owner(&self) -> &str {
        &self.user
    }
    pub fn scope(&self, sid: &str) -> Scope {
        Scope {
            app: self.app.clone(),
            user: self.user.clone(),
            agent: self.agent.clone(),
            session: sid.into(),
        }
    }
    pub fn sessions(&self) -> Result<Vec<Scope>> {
        self.store.scopes(&self.app, &self.user, &self.agent)
    }
    /// Allocation precedes committing the first event. Only the public
    /// session (or a materialized standalone journal) is navigable.
    pub fn session_ready(&self, sid: &str) -> Result<bool> {
        let db = self.store.reader()?;
        if self.store.files.is_some() {
            return db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE app_name=? AND user_id=? AND id=?)",
                    params![self.app, self.user, sid],
                    |r| r.get(0),
                )
                .map_err(database);
        }
        db.query_row("SELECT EXISTS(SELECT 1 FROM scopes WHERE app=? AND user=? AND agent=? AND session=? AND (revision>0 OR updated_ms>0))",params![self.app,self.user,self.agent,sid],|r|r.get(0)).map_err(database)
    }
    /// Only report the paused head of an uncreated session. The recovery
    /// picker never receives attachment references, queued tails or channel bodies.
    pub fn uncreated(&self) -> Result<Vec<Lane>> {
        let db = self.store.reader()?;
        let mut stmt=db.prepare("SELECT s.id FROM lanes l JOIN scopes s ON s.id=l.scope
            WHERE s.app=? AND s.user=? AND s.agent=? AND l.pending>0 AND s.revision=0 AND s.updated_ms=0
            AND NOT EXISTS(SELECT 1 FROM side_chats WHERE scope=s.id) ORDER BY l.updated_ms,s.session").map_err(database)?;
        let mut out = vec![];
        for id in stmt
            .query_map(params![self.app, self.user, self.agent], |r| {
                r.get::<_, i64>(0)
            })
            .map_err(database)?
        {
            let Some(mut lane) = load(&db, id.map_err(database)?)? else {
                continue;
            };
            if lane.running()
                || lane.pause.is_empty()
                || !matches!(lane.gate.as_str(), "ready" | "needs_review")
            {
                continue;
            }
            if self.store.files.is_some()&&db.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE app_name=? AND user_id=? AND id=?)",params![self.app,self.user,lane.session],|r|r.get::<_,bool>(0)).map_err(database)?{continue}
            lane.queue.truncate(1);
            let Some(head) = lane.queue.first_mut() else {
                continue;
            };
            if !matches!(
                head.state.as_str(),
                "queued" | "blocked" | "needs_review" | "editing"
            ) {
                continue;
            }
            head.input = if head.origin.is_empty()
                && let Some(text) = head.input["message"].as_str().filter(|s| !s.is_empty())
            {
                json!({"message":text.chars().take(100).collect::<String>()})
            } else {
                Value::Null
            };
            out.push(lane);
        }
        Ok(out)
    }
    pub fn lane(&self, sid: &str) -> Result<Lane> {
        let conn = self.store.reader()?;
        let id = scope_id(&conn, &self.scope(sid))?.ok_or(Error::Input)?;
        let mut lane = load(&conn, id)?.unwrap_or_else(|| Lane::empty(sid.into()));
        if lane.session != sid {
            return Err(Error::Conflict);
        }
        if !lane.expire() {
            return Ok(lane);
        }
        drop(conn);
        self.store.write(|tx| {
            let mut lane = load(tx, id)?.ok_or(Error::Conflict)?;
            if lane.expire() {
                save(tx, id, &mut lane)?;
            }
            Ok(lane)
        })
    }
    fn update<T>(&self, sid: &str, f: impl FnOnce(&mut Lane) -> Result<T>) -> Result<T> {
        self.update_in(sid, |_, lane| f(lane))
    }
    fn update_in<T>(
        &self,
        sid: &str,
        f: impl FnOnce(&Transaction<'_>, &mut Lane) -> Result<T>,
    ) -> Result<T> {
        self.store.write(|tx| {
            let id = scope_id(tx, &self.scope(sid))?.ok_or(Error::Input)?;
            let mut lane = load(tx, id)?.ok_or(Error::Conflict)?;
            if lane.session != sid {
                return Err(Error::Conflict);
            }
            lane.expire();
            let out = f(tx, &mut lane)?;
            save(tx, id, &mut lane)?;
            Ok(out)
        })
    }
}
impl Queue {
    pub fn claim(&self, sid: &str) -> Result<Option<Flight>> {
        self.store.write(|tx|{
            let id=scope_id(tx,&self.scope(sid))?.ok_or(Error::Input)?;
            let Some(mut lane)=load(tx,id)? else{return Ok(None)};
            let expired=lane.expire();
            let Some(index)=lane.eligible() else{
                if expired{save(tx,id,&mut lane)?;}
                return Ok(None)
            };
            if !self.shared_runs && lane.queue[index].origin.is_empty(){return Ok(None)}
            let mut item=lane.remove_item(index);
            if item.inherited_mcp{item.mcp_authority=self.mcp_authority;item.inherited_mcp=false;}
            item.version+=1;item.state="claimed".into();
            let flight=Flight{run:RunId(new_id()),kind:if item.origin.is_empty(){"message".into()}else{item.origin.clone()},phase:"claimed".into(),event:None,item};
            tx.execute("UPDATE operations SET run=? WHERE app=? AND user=? AND agent=? AND item=? AND state='accepted'",
                params![flight.run.0,self.app,self.user,self.agent,flight.item.id]).map_err(database)?;
            lane.priority.clear();lane.active=Some(flight.clone());
            save(tx,id,&mut lane)?;
            Ok(Some(flight))
        })
    }
    pub fn open_question(&self, sid: &str, question: EarlyQuestion) -> Result<()> {
        self.update(sid, |lane| {
            if lane.early.is_some()
                || !lane.active.as_ref().is_some_and(|f| {
                    f.run == question.run && f.phase == "running" && f.source() == "client"
                })
            {
                return Err(Error::Conflict);
            }
            lane.early = Some(question);
            Ok(())
        })
    }

    /// Serialize acceptance with close_question. A caller losing that race can
    /// still submit to the normal parked question under the worker lock.
    pub fn accept_early(
        &self,
        sid: &str,
        target: &str,
        output: &tuka_runtime::message::Output,
    ) -> Result<bool> {
        self.update(sid, |lane| {
            let q = lane.early.as_mut().ok_or(Error::Conflict)?;
            if q.closed
                || q.request != target
                || q.call.id != output.id
                || q.call.name != output.name
                || !lane
                    .active
                    .as_ref()
                    .is_some_and(|f| f.run == q.run && f.phase == "running")
                || q.answer.as_ref().is_some_and(|prior| prior != output)
            {
                return Err(Error::Conflict);
            }
            Ok(q.answer.replace(output.clone()).is_none())
        })
    }
    /// Close early admission at the tool barrier. If accepted, retain the
    /// receipt until the resolution is committed in the journal transaction.
    pub fn close_question(
        &self,
        sid: &str,
        pending: &tuka_runtime::Pending,
    ) -> Result<Option<tuka_runtime::message::Output>> {
        self.update(sid, |lane| {
            let Some(q) = &mut lane.early else {
                return Ok(None);
            };
            if q.request != pending.cursor.target.0
                || q.run != pending.cursor.run
                || pending.calls.first() != Some(&q.call)
            {
                return Err(Error::Conflict);
            }
            // Keep the visible request and its stop target until finish_run
            // installs the parked question. New answers wait on the worker.
            q.closed = true;
            Ok(q.answer.clone())
        })
    }

    /// Resume the same invocation and its budget. A pending question is
    /// addressed by a session-bound event id, never by FIFO position.
    pub fn claim_answer(&self, sid: &str, target: &str) -> Result<Flight> {
        self.claim_channel_answer(sid, target, None)
    }
    pub fn claim_channel_answer(
        &self,
        sid: &str,
        target: &str,
        route: Option<&channels::Route>,
    ) -> Result<Flight> {
        self.update_in(sid, |tx, lane| {
            if let Some(route) = route {
                if !lane.waiting_channel().is_some_and(|r| r.matches(route))
                    || !self.reserve_channel_message(tx, route)?
                {
                    return Err(Error::Denied);
                }
            }
            if lane.gate != "waiting_for_user"
                || lane.question() != Some(target)
                || lane.running()
                || lane.stopping_question().is_some()
            {
                return Err(Error::Conflict);
            }
            let mut active = lane.waiting.take().ok_or(Error::Conflict)?.flight;
            active.kind = "resume".into();
            active.phase = "running".into();
            lane.active = Some(active.clone());
            lane.gate = "ready".into();
            Ok(active)
        })
    }
    pub fn finish(&self, session: &Session, run: &RunId, stop: &Stop) -> Result<()> {
        self.finish_run(session, run, stop, false, None).map(|_| ())
    }
    pub fn finish_run(
        &self,
        session: &Session,
        run: &RunId,
        stop: &Stop,
        lease_expired: bool,
        error_detail: Option<&Value>,
    ) -> Result<Option<Value>> {
        if session.scope() != &self.scope(&session.scope().session) {
            return Err(Error::Denied);
        }
        let recovery = session.recovery()?;
        self.update_in(&session.scope().session, |tx, lane| {
            let mut active = lane
                .active
                .take()
                .filter(|a| &a.run == run)
                .ok_or(Error::Conflict)?;
            let scheduled = active.source() == "schedule";
            let item_id = active.submission_id(tx, session.scope())?;
            lane.last_finish = now_ms().max(lane.last_finish + 1);
            lane.last_error = None;
            lane.last_error_detail = None;
            match recovery {
                Recovery::Waiting(p) if &p.cursor.run == run => {
                    lane.gate = "waiting_for_user".into();
                    lane.waiting = Some(Wait {
                        flight: active,
                        target: p.cursor.target.0.clone(),
                    });
                }
                Recovery::Review(_) => {
                    if active.phase == "stopping" {
                        lane.settle_stop_receipts(tx, session.scope(), run, "needs_review")?;
                    }
                    lane.gate = "needs_review".into();
                    lane.pause = "needs_review".into();
                    lane.last_error = Some((run.clone(), "interrupted".into()));
                }
                _ if active.phase == "stopping" || *stop == Stop::Failed(Error::Cancelled) => {
                    lane.mark_cancelled(tx, session.scope(), run)?;
                }
                _ if matches!(stop, Stop::Complete) && active.event.is_some() => (),
                _ => {
                    let code = match stop {
                        Stop::Failed(Error::Unresolved)
                            if active.channel().is_some() || scheduled =>
                        {
                            "delivery_unknown"
                        }
                        Stop::Failed(Error::Denied) if lease_expired && active.event.is_none() => {
                            "lease_expired"
                        }
                        Stop::Failed(Error::Denied) if active.event.is_none() => "forbidden",
                        Stop::Failed(e) => e.run_code(),
                        _ => "run_failed",
                    };
                    lane.last_error = Some((run.clone(), code.into()));
                    // The admission/transport layer can supply a more precise code
                    // (e.g. an expired lease instead of a provider permission error).
                    lane.last_error_detail = error_detail.filter(|v| v["code"] == code).cloned();
                    if !scheduled && active.event.is_none() && !active.item.id.is_empty() {
                        active.item.state = "blocked".into();
                        active.item.version += 1;
                        active.item.error = code.into();
                        active.item.previous_model = lane
                            .last_error_detail
                            .as_ref()
                            .and_then(|v| v["previousModel"].as_str())
                            .unwrap_or_default()
                            .into();
                        lane.requeue(active.item);
                    }
                    lane.pause = if lane.queue.is_empty() {
                        String::new()
                    } else {
                        "error".into()
                    };
                }
            }
            if lane.waiting.is_none() && !lane.queue.iter().any(|i| i.id == item_id) {
                let state = if lane.last_cancelled {
                    "cancelled"
                } else if lane.gate == "needs_review" {
                    "needs_review"
                } else if lane.last_error.is_some() {
                    "error"
                } else {
                    "completed"
                };
                finish_item(tx, session.scope(), &item_id, state)?;
            }
            if !lane.early.as_ref().is_some_and(|q| {
                q.answer.is_some()
                    && (lane.question() == Some(&q.request) || lane.gate == "needs_review")
                    && q.run == *run
            }) {
                lane.early = None;
            }
            if scheduled && lane.waiting.is_none() {
                let (status, err) = match stop {
                    Stop::Complete if lane.last_error.is_none() => ("success", String::new()),
                    Stop::Failed(Error::Cancelled) => ("error", "任务已取消".to_string()),
                    Stop::Failed(e) => ("error", e.to_string()),
                    _ => ("error", "定时任务执行失败".to_string()),
                };
                return schedules::settle(tx, &self.user, &lane.session, status, &err);
            }
            Ok(None)
        })
    }

    /// Only at process startup, under the database's exclusive writer lock.
    /// Never reconstruct a tool dispatch or automatically run a paused item.
    pub fn recover(&self) -> Result<usize> {
        self.store.write(|tx|{
            tx.execute("UPDATE tuka_run_deliveries SET state='delivery_unknown' WHERE app=? AND user=? AND state='sending'",params![self.app,self.user]).map_err(database)?;
            Ok(())
        })?;
        let mut recovered = 0;
        for scope in self.sessions()? {
            let old = self.lane(&scope.session)?;
            if !old.running()
                && (old.pending() == 0 || !old.pause.is_empty())
                && !old.queue.iter().any(|i| i.state == "converting")
            {
                continue;
            }
            let mut session = Session::open(scope.clone(), self.store.clone())?;
            if let Some(q) = &old.early
                && old.active.as_ref().is_some_and(|f| f.run == q.run)
                && matches!(
                    session.last().map(|e| &e.change),
                    Some(Change::Results { .. })
                )
                && matches!(session.recovery()?, Recovery::Waiting(p) if p.cursor.run == q.run && p.calls.first() == Some(&q.call))
            {
                session.record_question(q.request.as_str().into())?;
            }
            self.update_in(&scope.session, |tx, lane| {
                if lane.revision != old.revision {
                    return Err(Error::Conflict);
                }
                for item in &mut lane.queue {
                    if item.state == "converting" {
                        item.state = "needs_review".into();
                        item.error = "interrupted".into();
                        item.version += 1;
                    }
                }
                if lane.pause.is_empty() && lane.pending() > 0 {
                    lane.pause = "restart".into();
                }
                lane.priority.clear();
                let Some(mut a) = lane.active.take() else {
                    return Ok(());
                };
                if a.item.id.is_empty() && a.event.is_none() {
                    // Manual and immediate legacy attempts have no FIFO item to replay.
                    lane.last_finish = now_ms().max(lane.last_finish + 1);
                    if a.phase == "stopping" {
                        lane.mark_cancelled(tx, &scope, &a.run)?;
                    } else {
                        lane.last_error = Some((a.run, "interrupted".into()));
                    }
                    return Ok(());
                }
                let schedule = a.source() == "schedule";
                let item_id = a.submission_id(tx, &scope)?;
                // CardKit creates the first visible card before generation.
                // Losing the process at this point does not make a rerun safe.
                let unknown:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM tuka_run_deliveries WHERE app=? AND user=? AND run=? AND state='delivery_unknown')",params![self.app,self.user,a.run.0],|r|r.get(0)).map_err(database)?;
                if a.event.is_none() {
                    if unknown{
                        if a.phase == "stopping" {
                            lane.settle_stop_receipts(tx, &scope, &a.run, "error")?;
                        }
                        if schedule{schedules::settle(tx,&self.user,&lane.session,"error","delivery_unknown")?;}
                        lane.last_finish=now_ms().max(lane.last_finish+1);
                        lane.last_error=Some((a.run,"delivery_unknown".into()));
                        finish_item(tx, &scope, &item_id, "error")?;
                        if lane.pending()==0{lane.pause.clear()}
                        return Ok(());
                    }
                    if a.phase == "stopping" {
                        if schedule {
                            schedules::settle(tx, &self.user, &lane.session, "skipped", "")?;
                        }
                        lane.last_finish = now_ms().max(lane.last_finish + 1);
                        lane.mark_cancelled(tx, &scope, &a.run)?;
                        finish_item(tx, &scope, &item_id, "cancelled")?;
                    } else {
                        a.item.state = "queued".into();
                        a.item.version += 1;
                        lane.requeue(a.item);
                        if lane.pause.is_empty() {
                            lane.pause = "restart".into();
                        }
                    }
                    return Ok(());
                }
                lane.last_finish = now_ms().max(lane.last_finish + 1);
                if !lane.early.as_ref().is_some_and(|q| q.answer.is_some() &&
                    (matches!(session.recovery(), Ok(Recovery::Waiting(p)) if p.cursor.run == q.run && p.cursor.target.0 == q.request && p.calls.first() == Some(&q.call))
                    || matches!(session.recovery(), Ok(Recovery::Review(p)) if p.cursor.run == q.run))) {
                    lane.early = None;
                }
                match session.recovery()? {
                    Recovery::Waiting(p) if p.cursor.run == a.run => {
                        lane.gate = "waiting_for_user".into();
                        lane.waiting = Some(Wait {
                            flight: a,
                            target: p.cursor.target.0.clone(),
                        });
                    }
                    Recovery::Ready | Recovery::Generate(_) | Recovery::Complete
                        if a.phase == "stopping" && !unknown => {
                        lane.mark_cancelled(tx, &scope, &a.run)?;
                        finish_item(tx, &scope, &item_id, "cancelled")?;
                        if schedule {
                            schedules::settle(tx,&self.user,&lane.session,"skipped","")?;
                        }
                    }
                    Recovery::Complete if session.last().is_some_and(|e| e.run == a.run) => {
                        if unknown{
                            if a.phase == "stopping" {
                                lane.settle_stop_receipts(tx, &scope, &a.run, "error")?;
                            }
                            lane.last_error=Some((a.run,"delivery_unknown".into()));
                            if schedule{schedules::settle(tx,&self.user,&lane.session,"error","delivery_unknown")?;}
                        }else if schedule {
                            schedules::settle(tx, &self.user, &lane.session, "success", "")?;
                        }
                        finish_item(tx, &scope, &item_id, if unknown { "error" } else { "completed" })?;
                    }
                    recovery => {
                        if schedule {
                            schedules::settle(
                                tx,
                                &self.user,
                                &lane.session,
                                "error",
                                "interrupted",
                            )?;
                        }
                        let state = if matches!(recovery, Recovery::Review(_)) {
                            lane.gate = "needs_review".into();
                            lane.pause = "needs_review".into();
                            "needs_review"
                        } else {
                            "error"
                        };
                        if a.phase == "stopping" {
                            lane.settle_stop_receipts(tx, &scope, &a.run, state)?;
                        }
                        lane.last_error = Some((a.run, "interrupted".into()));
                        finish_item(tx, &scope, &item_id, state)?;
                    }
                }
                Ok(())
            })?;
            recovered += 1;
        }
        Ok(recovered)
    }
}
impl Lane {
    fn requeue(&mut self, item: Item) {
        let i = self.queue.partition_point(|x| x.position < item.position);
        self.queue.insert(i, item);
    }
}
pub(crate) fn question_route(tx: &Transaction<'_>, id: i64) -> Result<Option<channels::Route>> {
    Ok(load(tx, id)?.and_then(|lane| lane.active.and_then(|a| a.item.channel)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_requires_an_explicit_resume_and_invalidates_priority() {
        let mut lane = Lane::empty("sid".into());
        lane.queue.push(Item {
            id: "draft".into(),
            state: "editing".into(),
            editor: "editor".into(),
            expires: now_ms() - 1,
            version: 2,
            ..Item::default()
        });
        lane.queue.push(Item {
            id: "later".into(),
            state: "queued".into(),
            ..Item::default()
        });
        lane.priority = "later".into();
        assert!(lane.expire());
        assert!(!lane.dispatchable());
        assert_eq!(lane.pause, "edit_expired");
        assert!(lane.priority.is_empty());
        assert_eq!(lane.queue[0].version, 3);
        assert_eq!(lane.queue[0].state, "queued");
        assert!(!lane.expire());
    }
}
