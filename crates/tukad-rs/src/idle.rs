//! Optional low-priority compaction. There is no active run or FIFO item
//! during the fork. A foreground submission always wins.
use super::*;
use std::time::Duration;
use tokio::time::{MissedTickBehavior, interval};
use tuka_store::queue::{catalog::Candidate, now_ms};

struct Scanner {
    delay: u64,
    minimum: u64,
    after: Option<Candidate>,
    attempted: HashMap<String, (u64, u64, u64)>,
}
struct Reservation<'a>(&'a Slot);
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.0.summary.lock() {
            *pending = None
        }
    }
}

impl Scanner {
    fn new(minutes: u64, minimum: u64) -> Result<Self> {
        if !(1..=10_080).contains(&minutes) || minimum == 0 {
            return Err(Error::Config);
        }
        Ok(Self {
            delay: minutes * 60_000,
            minimum,
            after: None,
            attempted: HashMap::new(),
        })
    }

    async fn scan(&mut self, host: &Host, now: u64) -> Result<()> {
        let max_age = (4 * self.delay)
            .max(self.delay + 7_200_000)
            .min(86_400_000u64.max(self.delay + 7_200_000));
        let earliest = now.saturating_sub(max_age);
        let latest = now.saturating_sub(self.delay);
        self.attempted.retain(|_, (_, _, at)| *at >= earliest);
        let mut emitted = 0;
        for _ in 0..8 {
            let items = host
                .queue
                .idle_candidates(earliest, latest, self.after.as_ref())?;
            let end = items.len() < 32;
            for item in items {
                if host.shutdown.is_cancelled() || host.capacity.available_permits() < 2 {
                    return Ok(());
                }
                let key = (item.queue_revision, item.revision, item.activity);
                self.after = Some(item.clone());
                if self.attempted.get(&item.session) == Some(&key) {
                    continue;
                }
                let result = host.summarize_idle(&item, self.minimum).await;
                match result {
                    Ok(true) => emitted += 1,
                    // A busy slot or child may be free on the next scan.
                    Err(Error::Conflict | Error::Unresolved | Error::Cancelled) => continue,
                    Err(e) => log::warn!("idle summary skipped: {e}"),
                    Ok(false) => (),
                }
                if self.attempted.len() >= 2048
                    && let Some(id) = self
                        .attempted
                        .iter()
                        .min_by_key(|(_, v)| v.2)
                        .map(|(k, _)| k.clone())
                {
                    self.attempted.remove(&id);
                }
                self.attempted.insert(item.session, key);
                if emitted >= 8 {
                    return Ok(());
                }
            }
            if end {
                self.after = None;
                return Ok(());
            }
        }
        Ok(())
    }
}
impl Host {
    pub fn start_idle_compaction(self: &Arc<Self>, minutes: u64, minimum: u64) -> Result<()> {
        let mut scanner = Scanner::new(minutes, minimum)?;
        if self.shutdown.is_cancelled() || self.scanning.swap(true, Ordering::AcqRel) {
            return Err(Error::Conflict);
        }
        let host = self.clone();
        self.workers.spawn(async move {
            let mut tick = interval(Duration::from_secs(30));
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _=host.shutdown.cancelled()=>break,
                    _=tick.tick()=>{}
                }
                if host.restarting.load(Ordering::Acquire) {
                    break;
                }
                if let Some(s) = &host.profiles().settings {
                    let Some((minutes, minimum)) = s.idle() else {
                        continue;
                    };
                    if scanner.delay != minutes * 60_000 || scanner.minimum != minimum {
                        scanner.delay = minutes * 60_000;
                        scanner.minimum = minimum;
                        scanner.attempted.clear();
                        scanner.after = None;
                    }
                }
                if let Err(e) = scanner.scan(&host, now_ms()).await {
                    log::warn!("idle catalog unavailable: {e}")
                }
            }
        });
        Ok(())
    }

    async fn summarize_idle(&self, item: &Candidate, minimum: u64) -> Result<bool> {
        let sid = &item.session;
        let slot = self.slot(sid)?;
        let cancel = self.shutdown.child_token();
        let _permit = self.capacity.try_acquire().map_err(|_| Error::Conflict)?;
        let plan = {
            let _gate = slot.gate.try_lock().map_err(|_| Error::Conflict)?;
            let lane = self.queue.lane(sid)?;
            if !lane.idle_ready() || lane.revision != item.queue_revision {
                return Err(Error::Conflict);
            }
            let session = self.session(sid)?;
            if session.revision() != item.revision {
                return Err(Error::Conflict);
            }
            if session
                .last()
                .is_none_or(|e| matches!(e.change, tuka_runtime::Change::Summary { .. }))
            {
                return Ok(false);
            }
            let main = slot.runtime(self, &session)?;
            if main.tasks.active()? {
                return Err(Error::Unresolved);
            }
            let Some(plan) = main.agent.prepare_idle(
                &session,
                tuka_agent::summary_policy(false, 0),
                minimum,
                lane.epoch,
                lane.revision,
            )?
            else {
                return Ok(false);
            };
            let mut pending = slot.summary.lock().map_err(|_| Error::Storage)?;
            if pending.is_some() {
                return Err(Error::Conflict);
            }
            *pending = Some((lane.revision, cancel.clone()));
            plan
        };
        let _reservation = Reservation(&slot);
        if self.queue.lane(sid)?.revision != item.queue_revision {
            return Err(Error::Conflict);
        }
        let Some(draft) = plan.generate(cancel).await? else {
            return Ok(false);
        };
        let _gate = slot.gate.try_lock().map_err(|_| Error::Conflict)?;
        let mut latest = self.session(sid)?;
        // The journal verifies the queue generation atomically with append.
        // A concurrent delete, ABA after rollback, or even an enqueued input
        // not yet delivered to the runner invalidates this fork.
        if slot.runtime(self, &latest)?.tasks.active()? {
            return Err(Error::Unresolved);
        }
        let cursor = draft.commit(&mut latest)?;
        self.publish(
            "session_updated",
            json!({"sessionId":sid,"eventId":cursor.target,"trigger":"idle"}),
        );
        Ok(true)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use tuka_runtime::{
        Change, Finish, Generation, InputBudget, Purpose, Request, Route, Stream, async_trait,
        message::Content,
    };
    use tuka_store::queue::Command;

    struct ShortAnswer(Route);
    #[async_trait]
    impl Model for ShortAnswer {
        fn route(&self) -> &Route {
            &self.0
        }
        fn budget(&self, r: &Request<'_>) -> Result<Option<InputBudget>> {
            let measured = serde_json::to_vec(&r.history).unwrap().len() as u64;
            Ok(Some(InputBudget::new(measured, 90_000, 0.95)?))
        }
        async fn generate(&self, r: &Request<'_>, _: &mut Stream<'_>) -> Result<Generation> {
            let text = if r.purpose == Purpose::Summarize {
                "short summary"
            } else {
                "done"
            };
            Ok(Generation {
                blocks: vec![Content::Text(text.into()).into()],
                usage: Default::default(),
                finish: Finish::Answer,
                continuation: Default::default(),
            })
        }
    }
    async fn with_history(dir: &tempfile::TempDir) -> (Arc<Host>, String) {
        let store = Arc::new(Store::open(dir.path().join("state"), None).unwrap());
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let local = Local::new(tuka_tools::skills::Sources {
            roots: vec![project.canonicalize().unwrap()],
            ..Default::default()
        });
        let model = Arc::new(ShortAnswer(Route {
            provider: "local".into(),
            model: "test".into(),
            signed_parts: false,
        }));
        let host = Host::open(store, local, model, "local".into(), &"x".repeat(32)).unwrap();
        let mut events = host.updates.subscribe();
        let input = json!({"message":"history ".repeat(1500)});
        let first = host
            .queue
            .submit("", Command::fresh("submit"), input)
            .unwrap();
        let sid = first.session_id.as_str();
        host.kick(sid).unwrap();
        while events.recv().await.unwrap().kind != "run_finished" {}
        (host, first.session_id)
    }

    #[tokio::test]
    async fn saturated_workers_allow_removal_and_cancellation_before_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let (host, sid) = with_history(&dir).await;
        let slot = host.slot(&sid).unwrap();
        let before = host.session(&sid).unwrap().revision();
        let _occupied = host
            .capacity
            .try_acquire_many(host.capacity.available_permits() as u32)
            .unwrap();
        let queued = host
            .queue
            .submit(&sid, Command::fresh("submit"), json!({"message":"queued"}))
            .unwrap();
        host.kick(&sid).unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while slot.scheduled.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
            let mut remove = Command::fresh("remove");
            remove.item_id = queued.item_id;
            remove.item_version = 1;
            remove.expected_revision = queued.revision;
            host.queue.act(&sid, remove).unwrap();
            host.kick(&sid).unwrap();
            drop(slot.gate.lock().await);

            let run = host
                .compact(&sid, Command::fresh("manual_compaction"))
                .await
                .unwrap()
                .unwrap();
            let mut stop = Command::fresh("stop");
            stop.target_run_id = run.run.0;
            let receipt = host.queue.act(&sid, stop).unwrap();
            slot.cancel(&receipt.run_id).unwrap();
            host.kick(&sid).unwrap();
            drop(slot.gate.lock().await);
            let settled = host.queue.lookup(&receipt.operation_id).unwrap().unwrap();
            assert_eq!(settled.state, "cancelled");
            assert!(!host.queue.lane(&sid).unwrap().running());
            assert_eq!(host.session(&sid).unwrap().revision(), before);
        })
        .await
        .expect("stopping waited for an unrelated session");
        host.shutdown().await.unwrap()
    }

    #[tokio::test]
    async fn idle_loses_to_queued_input_and_preserves_activity() {
        let dir = tempfile::tempdir().unwrap();
        let (host, id) = with_history(&dir).await;
        let sid = id.as_str();
        let mut events = host.updates.subscribe();
        let input = json!({"message":"history ".repeat(1500)});
        let first = host
            .queue
            .idle_candidates(0, now_ms(), None)
            .unwrap()
            .pop()
            .unwrap();
        let mut scanner = Scanner::new(20, 2500).unwrap();
        scanner
            .scan(&host, first.activity + 1_200_000)
            .await
            .unwrap();
        let session = host.session(sid).unwrap();
        assert!(
            matches!(&session.last().unwrap().change,Change::Summary{idle:Some(i),..} if i.useful())
        );
        let next = host
            .queue
            .idle_candidates(0, now_ms(), None)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(first.activity, next.activity);
        host.queue
            .submit(sid, Command::fresh("submit"), input.clone())
            .unwrap();
        host.kick(sid).unwrap();
        while events.recv().await.unwrap().kind != "run_finished" {}
        let mut second = host.session(sid).unwrap();
        let slot = host.slot(sid).unwrap();
        let main = slot.runtime(&host, &second).unwrap();
        let lane = host.queue.lane(sid).unwrap();
        let plan = main
            .agent
            .prepare_idle(
                &second,
                tuka_agent::summary_policy(false, 0),
                2500,
                lane.epoch,
                lane.revision,
            )
            .unwrap()
            .unwrap();
        let draft = plan
            .generate(CancellationToken::new())
            .await
            .unwrap()
            .unwrap();
        host.queue
            .submit(sid, Command::fresh("submit"), input)
            .unwrap();
        assert!(matches!(draft.commit(&mut second), Err(Error::Conflict)));
        assert_eq!(host.session(sid).unwrap().revision(), 5);
        assert_eq!(host.queue.lane(sid).unwrap().pending(), 1);
        host.shutdown().await.unwrap()
    }
}
