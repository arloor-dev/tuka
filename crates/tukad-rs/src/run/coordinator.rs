use super::{
    Slot,
    events::{publish_answer, publish_question},
    turn::Action,
};
use crate::{Notice, code, view};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, atomic::Ordering},
};
use tokio::sync::{Semaphore, SemaphorePermit, broadcast};
use tokio_util::task::TaskTracker;
use tuka_runtime::{CancellationToken, Error, Recovery, Result, Session, Stop, message::Output};
use tuka_store::queue::{Flight, Lane, Queue};
use tuka_tools::questions::{Resolution, resolve};
use uuid::Uuid;

pub(crate) struct ClaimedTurn<'a> {
    pub flight: Flight,
    pub action: Action,
    pub permit: Option<SemaphorePermit<'a>>,
}

/// All identities in this daemon share the same capacity and shutdown.
pub(crate) struct RunResources {
    pub(crate) boot: String,
    pub(crate) workers: TaskTracker,
    pub(crate) capacity: Semaphore,
    pub(crate) shutdown: CancellationToken,
}
impl RunResources {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            boot: Uuid::new_v4().to_string(),
            workers: TaskTracker::new(),
            capacity: Semaphore::new(16),
            shutdown: CancellationToken::new(),
        })
    }
}

pub(crate) struct RunCoordinator {
    pub(crate) queue: Queue,
    pub(super) slots: Mutex<HashMap<String, Arc<Slot>>>,
    pub(crate) updates: broadcast::Sender<Arc<Notice>>,
    pub(crate) shared: Arc<RunResources>,
}
impl RunCoordinator {
    pub(crate) fn new(queue: Queue, shared: Arc<RunResources>) -> Self {
        Self {
            queue,
            shared,
            slots: Mutex::default(),
            updates: broadcast::channel(256).0,
        }
    }
}

pub(crate) struct Settlement {
    pub lane: Lane,
    pub stop: Stop,
    error: Option<Value>,
    notice: Value,
}

impl RunCoordinator {
    pub(crate) fn reserve_waiter(&self, sid: &str) -> Result<Option<Arc<Slot>>> {
        let slot = self.slot(sid)?;
        let lane = self.queue.lane(sid)?;
        self.changed(&lane);
        if self.shared.shutdown.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if !lane.dispatchable() || slot.scheduled.swap(true, Ordering::AcqRel) {
            return Ok(None);
        }
        Ok(Some(slot))
    }
    pub(crate) fn worker_error(&self, sid: &str, e: Error) {
        self.publish("run_error", json!({"sessionId":sid,"code":code(e)}));
        if let Ok(lane) = self.queue.lane(sid) {
            self.changed(&lane)
        }
    }
    /// An unclaimed message still belongs to the editable FIFO. If it is
    /// paused or removed while all workers are busy, release its session
    /// without waiting for an unrelated turn to finish.
    async fn queue_permit(&self, sid: &str, slot: &Slot) -> Result<Option<SemaphorePermit<'_>>> {
        if self.shared.shutdown.is_cancelled() {
            return Ok(None);
        }
        if let Ok(permit) = self.shared.capacity.try_acquire() {
            return Ok(Some(permit));
        }
        let mut changes = slot.tape.subscribe();
        let permit = self.shared.capacity.acquire();
        tokio::pin!(permit);
        while self.queue.lane(sid)?.dispatchable() {
            tokio::select! {
                biased;
                _ = self.shared.shutdown.cancelled() => break,
                p = &mut permit => return p.map(Some).map_err(|_| Error::Cancelled),
                change = changes.changed() => change.map_err(|_| Error::Storage)?,
            }
        }
        Ok(None)
    }
    pub(crate) async fn next<'a>(
        &'a self,
        sid: &str,
        slot: &Slot,
        initial: Option<(Flight, Action)>,
    ) -> Result<Option<ClaimedTurn<'a>>> {
        let (flight, action, permit) = if let Some((flight, action)) = initial {
            (flight, action, None)
        } else {
            let Some(permit) = self.queue_permit(sid, slot).await? else {
                return Ok(None);
            };
            let Some(flight) = self.queue.claim(sid)? else {
                return Ok(None);
            };
            (flight, Action::Input, Some(permit))
        };
        Ok(Some(ClaimedTurn {
            flight,
            action,
            permit,
        }))
    }
    // Already-reserved work opens its tape and registers cancellation first.
    pub(crate) async fn permit<'a>(
        &'a self,
        permit: Option<SemaphorePermit<'a>>,
        cancel: &CancellationToken,
    ) -> Result<SemaphorePermit<'a>> {
        if let Some(permit) = permit {
            return Ok(permit);
        }
        tokio::select! {biased;
            _=cancel.cancelled()=>Err(Error::Cancelled),
            p=self.shared.capacity.acquire()=>p.map_err(|_|Error::Cancelled),
        }
    }
    pub(crate) fn begin(
        &self,
        sid: &str,
        slot: &Slot,
        flight: &Flight,
        cancel: &CancellationToken,
    ) -> Result<Lane> {
        slot.register(&flight.run, cancel)?;
        let lane = slot
            .tape
            .begin(&flight.run, flight.event.clone())
            .and_then(|_| self.queue.lane(sid))
            .inspect_err(|_| {
                let _ = slot.unregister();
            })?;
        if lane.active.as_ref().is_some_and(|a| a.phase == "stopping") {
            cancel.cancel()
        }
        self.changed(&lane);
        Ok(lane)
    }
    pub(crate) fn started(&self, lane: &Lane, flight: &Flight, connection: String) -> Value {
        let sid = &lane.session;
        let manual = flight.kind == "manual_compaction";
        let source = if manual {
            "manual_compaction"
        } else {
            flight.source()
        };
        let notice = json!({"sessionId":sid,"runId":flight.run,"model":connection,
                "bootId":self.shared.boot,"source":source,"kind":flight.kind,
                "historyEpoch":lane.epoch,"revision":lane.revision});
        self.publish("run_started", notice.clone());
        notice
    }
    /// Called under the slot's finishing guard. Host channel cleanup (if
    /// needed) stays between the durable finish and the terminal tape frame.
    pub(crate) fn settle(
        &self,
        committed: &Session,
        flight: &Flight,
        stop: Stop,
        lease_expired: bool,
        switch_error: Option<Value>,
        notice: Value,
    ) -> Result<Settlement> {
        let sid = &committed.scope().session;
        let error = switch_error.or_else(|| match stop {
            Stop::Failed(e) if e != Error::Cancelled => {
                Some(view::run_error(e.run_code(), Some(e)))
            }
            _ => None,
        });
        let schedule =
            self.queue
                .finish_run(committed, &flight.run, &stop, lease_expired, error.as_ref())?;
        if let Some(event) = schedule {
            self.publish("schedule_finished", event);
        }
        let lane = self.queue.lane(sid)?;

        Ok(Settlement {
            lane,
            stop,
            error,
            notice,
        })
    }

    pub(crate) fn finished(
        &self,
        slot: &Slot,
        committed: &Session,
        flight: &Flight,
        settled: Settlement,
    ) -> bool {
        let Settlement {
            lane,
            mut stop,
            error,
            mut notice,
        } = settled;
        if lane.last_cancelled() {
            stop = Stop::Failed(Error::Cancelled);
        }
        let sid = &committed.scope().session;
        let outcome = slot.tape.finish(&lane, &stop, error);
        self.changed(&lane);
        if let Some(q) = view::pending_question(committed, &lane) {
            publish_question(&self.queue, &self.updates, &slot.tape, q);
        } else if outcome == "needs_review"
            && lane.early.is_none()
            && let Some(request) = slot.tape.take_interrupted_question()
        {
            self.publish(
                "user_question_resolved",
                json!({"sessionId":sid,"requestId":request,"status":"needs_review"}),
            );
        }
        notice["status"] = json!(outcome);
        notice["revision"] = json!(lane.revision);
        notice["historyEpoch"] = json!(lane.epoch);
        if matches!(outcome, "error" | "needs_review")
            && let Some(error) = slot.tape.error(&flight.run.0)
        {
            notice["error"] = error;
        }
        if flight.kind == "manual_compaction" && outcome == "completed" {
            self.publish(
                "session_updated",
                json!({"sessionId":sid,"source":"manual_compaction"}),
            );
        }
        self.publish("run_finished", notice);
        matches!(stop, Stop::Complete) && lane.dispatchable()
    }
    /// The channel event and the parked question are claimed atomically.
    /// A Feishu callback must ACK before any network I/O of the resumed turn.
    pub(crate) fn claim_parked_answer(
        &self,
        session: &Session,
        target: &str,
        input: Resolution,
        route: Option<&tuka_store::queue::channels::Route>,
    ) -> Result<(Flight, Output)> {
        let sid = session.scope().session.as_str();
        let Recovery::Waiting(p) = session.recovery()? else {
            return Err(Error::Conflict);
        };
        if p.cursor.target.0 != target {
            return Err(Error::Conflict);
        }
        let call = p.calls.first().ok_or(Error::Conflict)?;
        let output = resolve(call, input)?;
        if let Some((_, _, pending)) = self
            .queue
            .saved_answers()?
            .into_iter()
            .find(|(s, key, _)| s == sid && key == target)
        {
            let original = serde_json::from_value(pending.ok_or(Error::Conflict)?)
                .map_err(|_| Error::Storage)?;
            if resolve(call, original)? != output {
                return Err(Error::Conflict);
            }
        }
        let mut flight = self.queue.claim_channel_answer(sid, target, route)?;
        flight.restore_lease(session);
        Ok((flight, output))
    }
    pub(crate) fn accept_early(
        &self,
        sid: &str,
        slot: &Slot,
        target: &str,
        input: &Resolution,
    ) -> Result<bool> {
        let early = || Ok::<_, Error>(self.queue.lane(sid)?.early.filter(|q| q.request == target));
        if let Some(q) = early()? {
            let output = resolve(&q.call, input.clone())?;
            let compare = |prior: Output| {
                if prior == output {
                    Ok(())
                } else {
                    Err(Error::Conflict)
                }
            };
            if let Some(prior) = q.answer {
                return compare(prior).map(|()| true);
            }
            match self.queue.accept_early(sid, target, &output) {
                Ok(first) => {
                    if first {
                        publish_answer(&self.updates, &slot.tape, sid, target, &output);
                        self.changed(&self.queue.lane(sid)?);
                    }
                    return Ok(true);
                }
                Err(Error::Conflict) => {
                    if let Some(prior) = early()?.and_then(|q| q.answer) {
                        return compare(prior).map(|()| true);
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    }
}
