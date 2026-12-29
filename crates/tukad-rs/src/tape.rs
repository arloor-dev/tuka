//! The reconnect cursor indexes *wire events*, including previews. Journal
//! revisions index durable entries only. A stale cursor requests a reload.
use crate::view;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;
use tuka_runtime::{
    Change, Error, Hook, Result, RunContext, Session, Signal, Stop, message::RunId,
};
use tuka_store::queue::Lane;

const PAGE: usize = 128;
const LIMIT: usize = 8 << 20;

#[derive(Default)]
struct Buffer {
    run: String,
    title: Option<String>,
    announced_question: String,
    resolved_question: String,
    model_id: String,
    multiple_tools: bool,
    early: Vec<Value>,
    start: u64,
    bytes: usize,
    events: VecDeque<(usize, Arc<Value>)>,
    revision: u64,
    event: Option<String>,
    outcome: String,
    code: String,
    error: Option<Value>,
    compact: Option<Value>,
}
impl Buffer {
    fn begin_compaction(&mut self, trigger: &str, count: usize, measured: Option<u64>) {
        let id = view::compaction_id(trigger, &self.run, self.revision + 1);
        let mut result = json!({"trigger":trigger,"eventCount":count});
        if let Some(n) = measured {
            result["budgetBefore"] = json!(n)
        }
        let v = json!({"id":id,"responseId":id,"invocationId":self.run,"timestamp":view::stamp(tuka_store::queue::now_ms()),
            "author":"system","partial":true,"parts":[{"type":"compaction","callId":id,"status":"compacting","result":result}]});
        self.compact = Some(v.clone());
        self.push(v)
    }
    fn end_compaction(&mut self, final_record: Option<Value>) {
        let Some(mut event) = self.compact.take() else {
            if let Some(v) = final_record {
                self.push(v)
            }
            return;
        };
        if let Some(v) = final_record {
            event = v;
        } else {
            event["parts"][0]["status"] = json!("failed");
            event["timestamp"] = json!(view::stamp(tuka_store::queue::now_ms()));
        }
        event["partial"] = json!(false);
        self.push(event);
    }
    fn push(&mut self, v: Value) {
        let cost = v.to_string().len();
        self.bytes += cost;
        self.events.push_back((cost, Arc::new(v)));
        while self.bytes > LIMIT || self.events.len() > 4096 {
            if let Some((cost, _)) = self.events.pop_front() {
                self.bytes -= cost;
                self.start += 1;
            }
        }
    }
}
// Keep the preceding terminal runs long enough for subscribers that were
// still reading when a queued turn started. Cursors never cross runs.
#[derive(Default)]
struct Window {
    current: Buffer,
    recent: VecDeque<Buffer>,
}
impl Window {
    fn find(&self, run: &str) -> Option<&Buffer> {
        if self.current.run == run {
            Some(&self.current)
        } else {
            self.recent.iter().find(|b| b.run == run)
        }
    }
}

#[derive(Default)]
pub struct Tape {
    inner: Mutex<Window>,
    profile: Mutex<std::sync::Weak<crate::MainAgent>>,
    updates: watch::Sender<u64>,
}
impl Tape {
    pub fn bind(&self, profile: &Arc<crate::MainAgent>) -> Result<()> {
        *self.profile.lock().map_err(|_| Error::Storage)? = Arc::downgrade(profile);
        Ok(())
    }
    pub fn reset(&self) -> Result<()> {
        *self.inner.lock().map_err(|_| Error::Storage)? = Window::default();
        self.changed();
        Ok(())
    }
    pub fn matches(&self, id: &str) -> bool {
        self.inner.lock().is_ok_and(|w| w.find(id).is_some())
    }
    pub fn subscribed(&self) -> bool {
        self.updates.receiver_count() > 0
    }
    pub fn set_title(&self, run: &RunId, title: &str) {
        if let Ok(mut w) = self.inner.lock()
            && w.current.run == run.0
        {
            w.current.title = Some(title.to_owned());
            drop(w);
            self.changed();
        }
    }
    pub fn title(&self, run: &str) -> Option<String> {
        self.inner.lock().ok()?.find(run)?.title.clone()
    }
    // A parallel ask can be visible before Results commit. The later
    // waiting_for_user transition must not trigger another desktop alert.
    pub fn first_question_notice(&self, id: &str) -> bool {
        let Ok(mut w) = self.inner.lock() else {
            return false;
        };
        if w.current.announced_question == id {
            return false;
        }
        w.current.announced_question = id.to_owned();
        true
    }
    pub fn first_answer_notice(&self, id: &str) -> bool {
        let Ok(mut w) = self.inner.lock() else {
            return false;
        };
        if w.current.resolved_question == id {
            return false;
        }
        w.current.resolved_question = id.to_owned();
        true
    }
    /// An interrupted sibling invalidates the early request. If owner review
    /// makes it answerable later, the settlement entry supplies a new ID.
    pub fn take_interrupted_question(&self) -> Option<String> {
        let mut w = self.inner.lock().ok()?;
        let b = &mut w.current;
        if b.announced_question.is_empty() || b.announced_question == b.resolved_question {
            return None;
        }
        b.resolved_question.clone_from(&b.announced_question);
        Some(b.announced_question.clone())
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.updates.subscribe()
    }
    pub fn changed(&self) {
        self.updates.send_modify(|n| *n = n.wrapping_add(1))
    }
    pub fn tool_completed(&self, run: &RunId, status: &Value) {
        if let Ok(mut w) = self.inner.lock()
            && w.current.run == run.0
            && w.current.multiple_tools
        {
            w.current.early.push(status.clone());
            drop(w);
            self.changed();
        }
    }
    pub fn early_tools(&self, run: &RunId) -> Result<Vec<Value>> {
        let w = self.inner.lock().map_err(|_| Error::Storage)?;
        Ok(if w.current.run == run.0 {
            w.current.early.clone()
        } else {
            vec![]
        })
    }
    /// Cancellation may arrive after the original stream parked. A replay
    /// must see the resolution and the new terminal state for that same run.
    pub fn question_cancelled(&self, entry: &tuka_runtime::Entry) {
        if let Ok(mut w) = self.inner.lock()
            && w.current.run == entry.run.0
        {
            let b = &mut w.current;
            if let Some(event) = view::event(entry) {
                b.push(event);
            }
            b.revision = entry.revision;
            b.outcome = "cancelled".into();
            b.early.clear();
            b.error = None;
            b.code.clear();
            drop(w);
            self.changed();
        }
    }
    pub fn begin(&self, id: &RunId, committed: Option<String>) -> Result<()> {
        let mut w = self.inner.lock().map_err(|_| Error::Storage)?;
        if w.current.run != id.0 {
            let prior = std::mem::take(&mut w.current);
            if !prior.outcome.is_empty() {
                w.recent.push_front(prior);
                while w.recent.len() > 4 || w.recent.iter().map(|b| b.bytes).sum::<usize>() > LIMIT
                {
                    w.recent.pop_back();
                }
            }
            w.current.run = id.0.clone();
        }
        let b = &mut w.current;
        b.outcome.clear();
        b.code.clear();
        b.error = None;
        b.event = committed;
        self.changed();
        Ok(())
    }
    pub fn compacting(
        &self,
        run: &RunId,
        count: usize,
        revision: u64,
        measured: Option<u64>,
    ) -> Result<()> {
        let mut window = self.inner.lock().map_err(|_| Error::Storage)?;
        let b = &mut window.current;
        if run.0 != b.run {
            return Err(Error::Conflict);
        }
        b.revision = revision;
        b.begin_compaction("manual", count, measured);
        drop(window);
        self.changed();
        Ok(())
    }
    pub fn finish(&self, lane: &Lane, stop: &Stop, error: Option<Value>) -> &'static str {
        let (outcome, code) = match stop {
            _ if lane.gate == "needs_review" => ("needs_review", "interrupted"),
            _ if lane.gate == "waiting_for_user" => ("waiting_for_user", ""),
            Stop::Complete => ("completed", ""),
            // Cancellation is a terminal status, not a retryable run error.
            Stop::Failed(Error::Cancelled) => ("cancelled", ""),
            Stop::Failed(e) => (
                "error",
                lane.last_error_code().unwrap_or_else(|| e.run_code()),
            ),
            Stop::Waiting => ("waiting_for_user", ""),
        };
        if let Ok(mut w) = self.inner.lock() {
            let b = &mut w.current;
            b.end_compaction(None);
            // A failed/cancelled stream has no committed Model event to
            // replace the preview. Retract only that response, also on replay.
            if let Some((_, last)) = b.events.back()
                && last["partial"] == true
                && last["reset"] != true
            {
                b.push(json!({"id":last["id"],"responseId":last["responseId"],
                    "author":last["author"],"invocationId":b.run,"timestamp":view::stamp(tuka_store::queue::now_ms()),
                    "partial":true,"reset":true,"parts":[]}));
            }
            b.early.clear();
            b.outcome = outcome.into();
            b.code = code.into();
            b.error = (!code.is_empty()).then(|| {
                error.filter(|v| v["code"] == code).unwrap_or_else(|| {
                    view::run_error(
                        code,
                        (outcome == "needs_review").then_some(Error::Unresolved),
                    )
                })
            });
        }
        self.changed();
        outcome
    }
    pub fn error(&self, run: &str) -> Option<Value> {
        self.inner.lock().ok()?.find(run)?.error.clone()
    }
    pub fn page(
        &self,
        lane: &Lane,
        requested: Option<&str>,
        boot: &str,
        expected: &str,
        cursor: u64,
    ) -> Result<Value> {
        let w = self.inner.lock().map_err(|_| Error::Storage)?;
        let active = lane.active.as_ref().map(|f| f.run.0.as_str());
        let run = requested.or(active).unwrap_or_default();
        // A session-only poll attaches to the active run, never to a retained
        // terminal run. Admission can precede installation of its buffer.
        let Some(b) = w.find(run).filter(|_| !run.is_empty()) else {
            let reset =
                requested.is_some() && (boot != expected || active != Some(run) || cursor != 0);
            return Ok(
                json!({"runId":run,"bootId":boot,"revision":lane.revision,"historyEpoch":lane.epoch,
                "events":[],"nextCursor":0,"running":!reset && lane.running(),
                "hasMore":false,"resetRequired":reset}),
            );
        };
        let end = b.start + b.events.len() as u64;
        let outside = cursor < b.start || cursor > end;
        let reset = requested.is_some() && (boot != expected || outside);
        // After an eviction the legacy poll is also the desktop's recovery
        // snapshot. Return the entire retained suffix and its live tail.
        let cursor = if outside { b.start } else { cursor };
        let limit = if requested.is_some() {
            PAGE
        } else {
            b.events.len()
        };
        let events = if reset {
            vec![]
        } else {
            b.events
                .iter()
                .skip((cursor - b.start) as usize)
                .take(limit)
                .map(|(_, v)| v.clone())
                .collect()
        };
        let next = if reset {
            0
        } else {
            cursor + events.len() as u64
        };
        let mut page = json!({"runId":run,"bootId":boot,"revision":lane.revision,"historyEpoch":lane.epoch,
            "nextCursor":next,"running":!reset && b.outcome.is_empty(),
            "hasMore":!reset && next<end,"resetRequired":reset});
        if !reset {
            page["earlyToolResults"] = json!(b.early);
            if let Some(e) = &b.event {
                page["eventId"] = json!(e)
            }
            if !b.outcome.is_empty() {
                page["status"] = json!(b.outcome);
                page["code"] = json!(b.code);
                if !b.code.is_empty() {
                    page["error"] = b
                        .error
                        .clone()
                        .unwrap_or_else(|| view::run_error(&b.code, None))
                }
            }
        }
        // A recovery page can contain the whole ring. Only copy the Arc
        // handles under the lock so producers can keep publishing deltas.
        drop(w);
        page["events"] = Value::Array(events.into_iter().map(Arc::unwrap_or_clone).collect());
        Ok(page)
    }
}
impl Hook for Tape {
    fn before_run(&self, _: &RunContext<'_>, session: &Session) -> Result<()> {
        self.inner
            .lock()
            .map_err(|_| Error::Storage)?
            .current
            .revision = session.revision();
        Ok(())
    }
    fn observe(&self, ctx: &RunContext<'_>, signal: &Signal<'_>) {
        let Ok(mut window) = self.inner.lock() else {
            return;
        };
        let b = &mut window.current;
        if b.run != ctx.run.0 {
            return;
        }
        match signal {
            Signal::Compacting { count, measured } => {
                b.begin_compaction("threshold", *count, *measured)
            }
            Signal::CompactionFailed(_) => b.end_compaction(None),
            Signal::Preview(_, id, p) => {
                let Some(evt) = view::preview(&b.run, b.revision + 1, id, p) else {
                    return;
                };
                b.push(evt)
            }
            Signal::Committed(e) => {
                b.revision = e.revision;
                if matches!(e.change, Change::Model { .. }) {
                    b.model_id = e.id.0.clone();
                    b.multiple_tools = e.calls().nth(1).is_some();
                }
                if matches!(e.change, Change::Results { .. }) {
                    b.early.clear();
                    b.multiple_tools = false;
                }
                if matches!(&e.change, Change::User { origin,.. } if !origin.steered) {
                    b.event = Some(e.id.0.clone())
                }
                if matches!(e.change, Change::Summary { .. }) {
                    b.end_compaction(view::event(e));
                } else if let Some(mut v) = view::event(e) {
                    if matches!(e.change, Change::Results { .. })
                        && let Some(main) = self.profile.lock().ok().and_then(|p| p.upgrade())
                    {
                        view::project_tools(&mut v, &b.model_id, &main.work, &main.tasks, false);
                    }
                    b.push(v)
                }
            }
            _ => return,
        }
        drop(window);
        self.changed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_batch_retracts_only_an_outstanding_question_once() {
        let tape = Tape::default();
        tape.begin(&RunId("first".into()), None).unwrap();
        assert!(tape.first_question_notice("answered"));
        assert!(tape.first_answer_notice("answered"));
        assert_eq!(tape.take_interrupted_question(), None);
        assert!(tape.first_question_notice("pending"));
        assert_eq!(tape.take_interrupted_question().as_deref(), Some("pending"));
        assert_eq!(tape.take_interrupted_question(), None);
        assert!(tape.first_question_notice("after-review"));
        tape.begin(&RunId("second".into()), None).unwrap();
        assert_eq!(tape.take_interrupted_question(), None);
    }
}
