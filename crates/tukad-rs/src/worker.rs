use super::*;
use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;
use tokio::sync::OwnedMutexGuard;
use tuka_runtime::{Change, Hook, Recovery, Stop, message::Output};
use tuka_store::queue::Flight;
use tuka_tools::questions::{Resolution, resolve};

use crate::run::turn::{self, Action};

pub(super) struct CompactStart {
    pub run: RunId,
    pub count: usize,
    pub budget: Option<u64>,
}
impl Host {
    pub(super) fn start_legacy(
        self: &Arc<Self>,
        sid: &str,
        slot: Arc<Slot>,
        run: &str,
    ) -> Result<()> {
        let lane = self.runs.queue.lane(sid)?;
        self.runs.changed(&lane);
        let flight = lane
            .active
            .filter(|a| a.kind == "legacy" && a.run.0 == run)
            .ok_or(Error::Conflict)?;
        let sid = sid.to_owned();
        let host = self.clone();
        self.runs.shared.workers.spawn(async move {
            let guard = slot.gate.clone().lock_owned().await;
            if let Err(e) = host
                .drain(&sid, &slot, guard, Some((flight, Action::Input)))
                .await
            {
                host.runs.worker_error(&sid, e)
            }
        });
        Ok(())
    }
    /// One scheduled waiter per session is sufficient. An active worker checks
    /// the queue after finish commits, so submissions during a run are covered.
    pub(super) fn kick(self: &Arc<Self>, sid: &str) -> Result<()> {
        let Some(slot) = self.runs.reserve_waiter(sid)? else {
            return Ok(());
        };
        let sid = sid.to_owned();
        let host = self.clone();
        self.runs.shared.workers.spawn(async move {
            let Some(guard) = slot.scheduled_gate(&host.runs.shared.shutdown).await else {
                return;
            };
            if let Err(e) = host.drain(&sid, &slot, guard, None).await {
                host.runs.worker_error(&sid, e);
            }
        });
        Ok(())
    }
    async fn drain(
        self: &Arc<Self>,
        sid: &str,
        slot: &Slot,
        guard: OwnedMutexGuard<()>,
        mut initial: Option<(Flight, Action)>,
    ) -> Result<()> {
        loop {
            let Some(run::ClaimedTurn {
                flight,
                action,
                permit,
            }) = self.runs.next(sid, slot, initial.take()).await?
            else {
                return Ok(());
            };
            let lease = flight.remote_lease();
            let cancel = match lease {
                Some(id) => self.remote.active(id).unwrap_or_else(|| {
                    let token = CancellationToken::new();
                    token.cancel();
                    token
                }),
                None => self.runs.shared.shutdown.child_token(),
            };
            let lane = self.runs.begin(sid, slot, &flight, &cancel)?;
            let connection = self.selected(sid).map(|s| s.name).unwrap_or_default();
            let notice = self.runs.started(&lane, &flight, connection);
            let result = AssertUnwindSafe(async {
                let _permit = self.runs.permit(permit, &cancel).await.map_err(|e| {
                    if cancel.is_cancelled()
                        && lease.is_some_and(|id| self.remote.active(id).is_none())
                    {
                        Error::Denied
                    } else {
                        e
                    }
                })?;
                let delivery = self.begin_delivery(sid, &flight, &cancel).await?;
                let (mut result, switch_error) = self
                    .run(sid, slot, &flight, action, cancel.clone(), delivery.hook())
                    .await
                    .unwrap_or_else(|e| (Stop::Failed(e), None));
                if flight.channel().is_some() || flight.source() == "schedule" {
                    let session = self.session(sid)?;
                    if let Err(e) = self
                        .finish_delivery(delivery, sid, &session, &flight, &result, &cancel)
                        .await
                        && matches!(result, Stop::Complete)
                    {
                        result = Stop::Failed(if e == Error::Cancelled {
                            e
                        } else {
                            Error::Unresolved
                        })
                    }
                }
                Ok::<_, Error>((result, switch_error))
            })
            .catch_unwind()
            .await;
            let (stop, switch_error) = match result {
                Ok(Ok(result)) => result,
                Ok(Err(e)) => (Stop::Failed(e), None),
                Err(_) => (Stop::Failed(Error::Unresolved), None),
            };
            slot.unregister()?;
            if let Stop::Failed(error) = &stop {
                log::warn!("tukad: turn stopped with {error}");
            }
            let mut committed = self.session(sid)?;
            let lease_expired = matches!(stop, Stop::Failed(Error::Denied))
                && lease.is_some_and(|id| self.remote.active(id).is_none());
            // Keep the final notices ordered before the next turn. Control
            // requests can observe the committed idle lane from this point.
            let _finishing = slot.finishing.lock().await;
            let mut settled = self.runs.settle(
                &committed,
                &flight,
                stop,
                lease_expired,
                switch_error,
                notice,
            )?;
            if let Some(request) = settled.lane.stopping_question() {
                self.cancel_waiting(slot, &mut committed, request)?;
                settled.lane = self.runs.queue.lane(sid)?;
                settled.stop = Stop::Failed(Error::Cancelled);
            }
            if !self.runs.finished(slot, &committed, &flight, settled) {
                drop(guard);
                return Ok(());
            }
        }
    }
    async fn run(
        self: &Arc<Self>,
        sid: &str,
        slot: &Slot,
        flight: &Flight,
        action: Action,
        cancel: CancellationToken,
        hook: Option<Arc<dyn Hook>>,
    ) -> Result<(Stop, Option<Value>)> {
        let mut session = self.session(sid)?;
        if cancel.is_cancelled()
            && flight
                .remote_lease()
                .or_else(|| session.origin(&flight.run)?.remote_lease)
                .is_some_and(|id| self.remote.active(id).is_none())
        {
            return Err(Error::Denied);
        }
        if let Action::Compact(plan) = action {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if plan.run_id() != flight.run || plan.revision() != session.revision() {
                return Err(Error::Conflict);
            }
            slot.tape.compacting(
                &flight.run,
                plan.count(),
                plan.revision(),
                plan.budget_before(),
            )?;
            let draft = plan.generate(cancel).await?;
            draft.commit(&mut session)?;
            return Ok((Stop::Complete, None));
        }
        if let Action::Input = &action
            && let Some(settings) = &self.profiles().settings
        {
            // Resolve the catalog once at the turn boundary. A probe failure
            // falls back to the previous snapshot or the configured limits.
            let name = self.connection_name(sid)?;
            tokio::select! {biased;_=cancel.cancelled()=>return Err(Error::Cancelled),result=settings.listed(&name,true)=>{
                if matches!(result,Err(Error::Conflict)){return Err(Error::Conflict)}
            }}
        }
        let profile = self
            .runtime(slot, &session)
            .inspect_err(|e| log::warn!("tukad: opening agent failed with {e}"))?;
        let selected = self.selected(sid)?;
        let permissions = &selected.local.permissions;
        let opening = if session.revision() == 0 && matches!(action, Action::Input) {
            title::Opening::prepare(self, slot, flight, &selected.name)
        } else {
            None
        };
        let is_input = matches!(action, Action::Input);
        let (attachments, channel) = if is_input {
            let input = flight.input();
            input["message"].as_str().ok_or(Error::Input)?;
            (
                self.resolve_attachments(input, &selected.local, false)?,
                self.runs.queue.channel_session(sid)?,
            )
        } else {
            (vec![], false)
        };
        let mut turn = action.admit(
            flight,
            &session,
            permissions,
            cancel.clone(),
            attachments,
            channel,
        )?;
        let target = selected.model.route().model.clone();
        let mut previous = None;
        if is_input
            && session.revision() > 0
            && (!selected.local.images || selected.model.input_limit().is_some())
        {
            let prior = self.runs.queue.previous_model(&session)?;
            previous = turn::model_switch(&mut turn, prior, &selected, &self.profiles())?;
        }
        let rebound;
        let agent = if self.profiles().settings.is_some()
            || profile.agent.route() != selected.model.route()
            || profile.thinking != selected.local.thinking
        {
            rebound = profile
                .agent
                .with_model(selected.model, selected.local.max_output_tokens)?;
            &rebound
        } else {
            &profile.agent
        };
        let traced;
        let agent = if let Some(Some(telemetry)) = self.telemetry.get() {
            let addr = self
                .profiles()
                .settings
                .as_ref()
                .map_or_else(String::new, |s| s.export_address(&selected.name));
            let observer = telemetry.hook(
                session.scope(),
                agent.route(),
                addr,
                flight.input()["message"].as_str().unwrap_or_default(),
            );
            traced = agent.clone().with_hook(observer);
            &traced
        } else {
            agent
        };
        let observed;
        let agent = if let Some(hook) = hook {
            observed = agent.clone().with_hook(hook);
            &observed
        } else {
            agent
        };
        let titled;
        let agent = if let Some(opening) = opening {
            titled = agent.clone().with_hook(opening);
            &titled
        } else {
            agent
        };
        let report = self
            .runs
            .drive_turn(&mut session, turn, agent, &profile.steering, flight, slot)
            .await?;
        let switch_error =
            match (&report.stop, previous) {
                (Stop::Failed(Error::ModelSwitch(estimate)), Some(old)) => Some(
                    view::switch_error(&old.model, &old.thinking, &target, *estimate),
                ),
                _ => None,
            };
        Ok((report.stop, switch_error))
    }
    /// Called with the worker gate held. The worker and a concurrent stop
    /// request may observe the same transition from a live to a parked question.
    pub(super) fn cancel_waiting(
        &self,
        slot: &Slot,
        session: &mut Session,
        target: &str,
    ) -> Result<()> {
        if matches!(session.last().map(|e| &e.change),
            Some(Change::Resolved { kind_of_reply: tuka_runtime::ReplyKind::Cancelled, target: id, .. }) if id.0 == target)
        {
            return Ok(());
        }
        let Recovery::Waiting(p) = session.recovery()? else {
            return Err(Error::Conflict);
        };
        if p.cursor.target.0 != target {
            return Err(Error::Conflict);
        }
        let cursor = p.cursor.clone();
        let lane = self.runs.queue.lane(&cursor.scope.session).ok();
        let entry = session.cancel_question(&cursor)?;
        if let Some(route) = lane.as_ref().and_then(Lane::waiting_channel) {
            self.finish_feishu_question(route, &cursor.run, target, "**已停止**");
        }
        slot.tape.question_cancelled(entry);
        self.runs.publish(
            "user_question_resolved",
            json!({"sessionId":entry.scope.session,"requestId":target,"status":"cancelled"}),
        );
        Ok(())
    }
    /// Answers acknowledged by the previous process have already passed the
    /// owner's authorization. They may cross only the checked input barrier.
    pub async fn recover_questions(self: &Arc<Self>) -> Result<()> {
        for scope in self.runs.queue.sessions()? {
            let sid = &scope.session;
            let lane = self.runs.queue.lane(sid)?;
            if let Some(target) = lane.stopping_question() {
                let slot = self.runs.slot(sid)?;
                let _guard = slot.gate.lock().await;
                self.cancel_waiting(&slot, &mut self.session(sid)?, target)?;
                continue;
            }
            if let Some(q) = &lane.early
                && let Some(output) = &q.answer
                && lane.question() == Some(&q.request)
            {
                let slot = self.runs.slot(sid)?;
                let guard = slot.gate.clone().lock_owned().await;
                let session = self.session(sid)?;
                if !matches!(session.recovery()?, Recovery::Waiting(p)
                    if p.cursor.run == q.run && p.cursor.target.0 == q.request && p.calls.first() == Some(&q.call))
                {
                    continue;
                }
                let mut flight = self.runs.queue.claim_answer(sid, &q.request)?;
                flight.restore_lease(&session);
                self.resume_answer(sid, slot, guard, flight, output.clone());
            }
        }
        for (sid, request, answer) in self.runs.queue.saved_answers()? {
            let result = if let Some(raw) = answer {
                let reply = serde_json::from_value(raw).map_err(|_| Error::Storage)?;
                self.answer(&sid, &request, reply).await
            } else {
                let mut session = self.session(&sid)?;
                let Recovery::Waiting(p) = session.recovery()? else {
                    continue;
                };
                if p.cursor.target.0 != request {
                    continue;
                }
                let cursor = p.cursor.clone();
                session.cancel_question(&cursor).map(|_| ())
            };
            if let Err(error) = result {
                log::warn!("tukad: could not resume stored answer ({error})");
            }
        }
        Ok(())
    }

    pub(super) fn resume_answer(
        self: &Arc<Self>,
        sid: &str,
        slot: Arc<Slot>,
        guard: OwnedMutexGuard<()>,
        flight: Flight,
        output: Output,
    ) {
        self.start_reserved(sid, slot, guard, flight, Action::Answer(output))
    }
    fn start_reserved(
        self: &Arc<Self>,
        sid: &str,
        slot: Arc<Slot>,
        guard: OwnedMutexGuard<()>,
        flight: Flight,
        action: Action,
    ) {
        let host = self.clone();
        let sid = sid.to_owned();
        self.runs.shared.workers.spawn(async move {
            if let Err(e) = host.drain(&sid, &slot, guard, Some((flight, action))).await {
                host.runs.worker_error(&sid, e);
            }
        });
    }

    /// A retry of the same answer is successful without a second notification
    /// or model invocation. A different answer to the same request conflicts.
    pub(super) async fn answer(
        self: &Arc<Self>,
        sid: &str,
        target: &str,
        input: Resolution,
    ) -> Result<()> {
        self.answer_channel(sid, target, input, None).await
    }
    pub(super) async fn answer_channel(
        self: &Arc<Self>,
        sid: &str,
        target: &str,
        input: Resolution,
        route: Option<&tuka_store::queue::channels::Route>,
    ) -> Result<()> {
        let slot = self.runs.slot(sid)?;
        let mut updates = slot.tape.subscribe();
        let duplicate = |session: &Session| -> Result<bool> {
            let Some((call, prior)) = session.answered(target) else {
                return Ok(false);
            };
            if resolve(call, input.clone())? != *prior {
                return Err(Error::Conflict);
            }
            Ok(true)
        };
        if route.is_none() && self.runs.accept_early(sid, &slot, target, &input)? {
            return Ok(());
        }
        // A concurrent answer may hold the worker lock through a long model
        // request. Acknowledge its receipt as soon as Resolved commits.
        let lock = slot.gate.clone().lock_owned();
        tokio::pin!(lock);
        let guard = loop {
            updates.borrow_and_update();
            if route.is_none() {
                let session = self.session(sid)?;
                if duplicate(&session)? {
                    return Ok(());
                }
                if !matches!(session.recovery()?, Recovery::Waiting(p) if p.cursor.target.0 == target)
                {
                    return Err(Error::Conflict);
                }
            }
            tokio::select! {
                biased;
                _ = self.runs.shared.shutdown.cancelled() => return Err(Error::Cancelled),
                guard = &mut lock => break guard,
                changed = updates.changed(), if route.is_none() => changed.map_err(|_| Error::Storage)?,
            }
        };
        let session = self.session(sid)?;
        if route.is_none() && duplicate(&session)? {
            return Ok(());
        }
        let mut updates = slot.tape.subscribe();
        let (flight, output) = self
            .runs
            .claim_parked_answer(&session, target, input, route)?;
        self.resume_answer(sid, slot, guard, flight, output);
        // Acknowledge only the durable resolution, not acceptance in memory.
        // The worker continues independently of the HTTP request lifetime.
        loop {
            tokio::select! {biased;_=self.runs.shared.shutdown.cancelled()=>return Err(Error::Cancelled),r=updates.changed()=>r.map_err(|_|Error::Storage)?};
            let rows = self.store.after(session.scope(), session.revision())?;
            if let Some(row) = rows.first() {
                return match &row.change {
                    Change::Resolved {
                        target: id,
                        kind_of_reply: tuka_runtime::ReplyKind::Answer,
                        ..
                    } if id.0 == target => Ok(()),
                    _ => Err(Error::Conflict),
                };
            }
            if !self.runs.queue.lane(sid)?.running() {
                return Err(Error::Conflict);
            }
        }
    }
    pub(super) async fn resume_turn(
        self: &Arc<Self>,
        sid: &str,
        cmd: tuka_store::queue::Command,
        cursor: tuka_runtime::Cursor,
    ) -> Result<tuka_store::queue::Receipt> {
        if self.runs.shared.shutdown.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if self.runs.queue.lookup(&cmd.operation_id)?.is_some() {
            return self
                .runs
                .queue
                .claim_resume(sid, cmd, &cursor, None)
                .map(|(r, _)| r);
        }
        let slot = self.runs.slot(sid)?;
        let guard = slot.control_gate().await?;
        let session = self.session(sid)?;
        let (receipt, flight) = self
            .runs
            .queue
            .claim_resume(sid, cmd, &cursor, Some(&session))?;
        if let Some(mut flight) = flight {
            flight.restore_lease(&session);
            slot.tape.begin(&flight.run, flight.event.clone())?;
            self.start_reserved(sid, slot, guard, flight, Action::Resume(cursor));
        }
        Ok(receipt)
    }
    pub(super) async fn compact(
        self: &Arc<Self>,
        sid: &str,
        cmd: tuka_store::queue::Command,
    ) -> Result<Option<CompactStart>> {
        if self.runs.shared.shutdown.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if self.runs.queue.lookup(&cmd.operation_id)?.is_some() {
            let (receipt, _) = self.runs.queue.claim_compaction(sid, cmd, None)?;
            return Ok(Some(CompactStart {
                run: RunId(receipt.run_id),
                count: 0,
                budget: None,
            }));
        }
        let slot = self.runs.slot(sid)?;
        let guard = slot.control_gate().await?;
        let lane = self.runs.queue.lane(sid)?;
        if lane.running() || lane.gate != "ready" || (lane.pending() > 0 && lane.pause.is_empty()) {
            return Err(Error::Conflict);
        }
        let session = self.session(sid)?;
        let main = self.runtime(&slot, &session)?;
        // Detached tasks own their execution and receipts independently of
        // the committed history. An explicit summary must not drain the FIFO.
        let Some(plan) = main
            .agent
            .prepare_summary(&session, tuka_agent::summary_policy(false, 0))?
        else {
            return Ok(None);
        };
        let run = plan.run_id();
        let response = CompactStart {
            run: run.clone(),
            count: plan.count(),
            budget: plan.budget_before(),
        };
        let (receipt, flight) = self.runs.queue.claim_compaction(sid, cmd, Some(&run))?;
        let Some(flight) = flight else {
            return Ok(Some(CompactStart {
                run: RunId(receipt.run_id),
                count: 0,
                budget: None,
            }));
        };
        slot.tape.begin(&run, None)?;
        self.start_reserved(sid, slot, guard, flight, Action::Compact(Box::new(plan)));
        Ok(Some(response))
    }
}
