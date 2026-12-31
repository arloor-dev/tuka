use super::RunCoordinator;
use crate::tape;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tuka_agent::main_agent::MainAgent;
use tuka_runtime::{CancellationToken, Error, Result, message::RunId};

#[derive(Default)]
pub(crate) struct Slot {
    pub(crate) scheduled: AtomicBool,
    used: AtomicU64,
    pub(crate) gate: Arc<tokio::sync::Mutex<()>>,
    pub(crate) finishing: tokio::sync::Mutex<()>,
    pub(crate) profile: Mutex<Option<Arc<MainAgent>>>,
    pub(super) generation: AtomicU64,
    pub(super) catalog_generation: AtomicU64,
    cancel: Mutex<Option<(RunId, CancellationToken)>>,
    pub(crate) summary: Mutex<Option<(u64, CancellationToken)>>,
    pub(crate) tape: Arc<tape::Tape>,
}

impl Slot {
    /// A terminal SSE frame or idle snapshot may already be visible while
    /// the worker is publishing its final notices. Wait only for that step,
    /// never for a model call, an active tool, or another control operation.
    pub(crate) async fn control_gate(&self) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        let _finishing = self.finishing.lock().await;
        self.gate
            .clone()
            .try_lock_owned()
            .map_err(|_| Error::Conflict)
    }
    pub(super) fn touch(self: &Arc<Self>) -> Arc<Self> {
        self.used
            .store(tuka_store::queue::now_ms(), Ordering::Relaxed);
        self.clone()
    }
    pub(super) fn idle(self: &Arc<Self>) -> bool {
        Arc::strong_count(self) == 1
            && !self.tape.subscribed()
            && self.gate.try_lock().is_ok()
            && self.profile.try_lock().is_ok_and(|profile| {
                profile.as_ref().is_none_or(|p| {
                    Arc::strong_count(p) == 1 && matches!(p.tasks.active(), Ok(false))
                })
            })
    }
    pub(crate) fn reset_history(&self) -> Result<()> {
        *self.profile.lock().map_err(|_| Error::Storage)? = None;
        self.tape.reset()
    }
    pub(crate) fn current(&self) -> Result<Option<Arc<MainAgent>>> {
        Ok(self.profile.lock().map_err(|_| Error::Storage)?.clone())
    }
    pub(super) fn register(&self, run: &RunId, token: &CancellationToken) -> Result<()> {
        *self.cancel.lock().map_err(|_| Error::Storage)? = Some((run.clone(), token.clone()));
        Ok(())
    }
    pub(crate) fn unregister(&self) -> Result<()> {
        *self.cancel.lock().map_err(|_| Error::Storage)? = None;
        Ok(())
    }
    pub(crate) async fn scheduled_gate(
        &self,
        shutdown: &CancellationToken,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let guard = tokio::select! {
            biased;
            _ = shutdown.cancelled() => None,
            g = self.gate.clone().lock_owned() => Some(g),
        };
        self.scheduled.store(false, Ordering::Release);
        guard
    }
    pub(crate) fn cancel(&self, id: &str) -> Result<()> {
        if let Some((run, token)) = &*self.cancel.lock().map_err(|_| Error::Storage)?
            && id == run.0
        {
            token.cancel();
        }
        Ok(())
    }
}

impl RunCoordinator {
    pub(crate) fn slot(&self, sid: &str) -> Result<Arc<Slot>> {
        if sid.is_empty()
            || sid.len() > 128
            || !sid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(Error::Input);
        }
        if let Some(slot) = self.slots.lock().map_err(|_| Error::Storage)?.get(sid) {
            return Ok(slot.touch());
        }
        self.queue.lane(sid)?;
        let mut slots = self.slots.lock().map_err(|_| Error::Storage)?;
        // A slot is a cache of durable state. Live workers and readers pin
        // theirs. Only idle sessions can be evicted, including stale tapes.
        if !slots.contains_key(sid) {
            while slots.len() >= 24 {
                let Some(key) = slots
                    .iter()
                    .filter(|(_, s)| s.idle())
                    .min_by_key(|(_, s)| s.used.load(Ordering::Relaxed))
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                slots.remove(&key);
            }
        }
        Ok(slots.entry(sid.to_string()).or_default().touch())
    }

    pub(crate) fn busy_for_restart(&self) -> Result<bool> {
        for slot in self.slots.lock().map_err(|_| Error::Storage)?.values() {
            let Ok(_guard) = slot.gate.try_lock() else {
                return Ok(true);
            };
            if slot.scheduled.load(Ordering::Acquire)
                || slot.summary.lock().map_err(|_| Error::Storage)?.is_some()
                || slot
                    .current()?
                    .is_some_and(|main| main.tasks.active().unwrap_or(true))
            {
                return Ok(true);
            }
        }
        self.queue.busy_for_restart()
    }

    pub(crate) async fn shutdown_tasks(&self) -> Result<()> {
        let all = self
            .slots
            .lock()
            .map_err(|_| Error::Storage)?
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut result = Ok(());
        for slot in all {
            if let Some(profile) = slot.current()?
                && let Err(e) = profile.tasks.shutdown().await
            {
                result = Err(e)
            }
        }
        result
    }

    pub(crate) fn evict_tasks(
        &self,
        plan: tuka_agent::tasks::Eviction,
        store: &dyn tuka_runtime::Documents,
    ) -> Result<()> {
        let sid = plan.session().to_owned();
        let slot = self
            .slots
            .lock()
            .map_err(|_| Error::Storage)?
            .entry(sid.clone())
            .or_default()
            .clone();
        let result = (|| {
            let _guard = slot.gate.try_lock().map_err(|_| Error::Conflict)?;
            let profile = slot.profile.try_lock().map_err(|_| Error::Conflict)?;
            plan.apply(store, profile.as_ref().map(|m| &m.tasks))
        })();
        // Do not evict another session's SSE replay buffer to prune a
        // cold book. Remove the placeholder if no reader attached to it.
        if slot.used.load(Ordering::Relaxed) == 0 {
            let mut slots = self.slots.lock().map_err(|_| Error::Storage)?;
            if Arc::strong_count(&slot) == 2 && slot.used.load(Ordering::Relaxed) == 0 {
                slots.remove(&sid);
            }
        }
        result
    }
}
