use super::*;
use std::time::Duration;
use tokio::time::{MissedTickBehavior, interval};
use tuka_agent::tasks::{Eviction, Retention};
use tuka_store::queue::now_ms;

impl Host {
    /// Start once before opening the listener. Registry recovery must not
    /// race the first worker. No model or workspace snapshot is needed.
    pub fn start_task_retention(self: &Arc<Self>) -> Result<()> {
        if self.retaining.swap(true, Ordering::AcqRel) || self.shutdown.is_cancelled() {
            return Err(Error::Conflict);
        }
        let mut retention = Retention::recover(&self.queue, &self.store)?;
        for plan in retention.plan(&self.queue, &self.store, now_ms())? {
            plan.apply(&*self.store, None)?;
        }
        self.store.prune_task_logs()?;
        let host = self.clone();
        self.workers.spawn(async move {
            let mut tick = interval(Duration::from_secs(60));
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            tick.reset();
            loop {
                tokio::select! {biased;_=host.shutdown.cancelled()=>return,_=tick.tick()=>{}}
                let owner = host.clone();
                let Ok((next, result)) = tokio::task::spawn_blocking(move || {
                    let result = owner.prune(&mut retention);
                    (retention, result)
                })
                .await
                else {
                    log::warn!("task retention worker failed");
                    return;
                };
                retention = next;
                if let Err(e) = result {
                    log::warn!("task retention deferred: {e}")
                }
            }
        });
        Ok(())
    }
    fn prune(&self, retention: &mut Retention) -> Result<()> {
        for plan in retention.plan(&self.queue, &self.store, now_ms())? {
            if self.shutdown.is_cancelled() {
                break;
            }
            // A busy owner, a replaced profile or a newer task revision
            // wins. Re-evaluate that one book on the next pass.
            match self.evict(plan) {
                Ok(()) | Err(Error::Conflict) => (),
                Err(e) => return Err(e),
            }
        }
        self.store.prune_task_logs()
    }
    fn evict(&self, plan: Eviction) -> Result<()> {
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
            plan.apply(&*self.store, profile.as_ref().map(|m| &m.tasks))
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
