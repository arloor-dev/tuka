use super::*;
use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;
use tokio::sync::OwnedMutexGuard;
use tuka_runtime::{
    Change, Hook, Origin, Outcome, Recovery, RunContext, Signal, Stop, Turn,
    message::{Content, Output},
    user_message,
};
use tuka_store::queue::Flight;
use tuka_tools::questions::{Resolution, resolve};

pub(super) fn publish_lane(
    queue: &Queue,
    events: &broadcast::Sender<Arc<Notice>>,
    boot: &str,
    lane: &Lane,
) {
    let mut value = json!({"sessionId":lane.session,"revision":lane.revision,"historyEpoch":lane.epoch,
       "queueDepth":lane.pending(),"bootId":boot});
    if let Ok(Some(fork)) = queue.inherited(&lane.session) {
        value["parentSessionId"] = json!(fork.parent_session_id)
    }
    if let Some(flight) = &lane.active {
        value["runId"] = json!(flight.run);
        value["kind"] = json!(flight.kind);
    }
    let _ = events.send(Arc::new(Notice {
        kind: "session_run_changed",
        value,
    }));
}
pub(super) struct Observer {
    pub tape: Arc<tape::Tape>,
    pub events: broadcast::Sender<Arc<Notice>>,
    pub boot: String,
    pub queue: Queue,
}
pub(super) fn publish_question(
    queue: &Queue,
    events: &broadcast::Sender<Arc<Notice>>,
    tape: &tape::Tape,
    question: Value,
) {
    let (Some(sid), Some(id)) = (
        question["sessionId"].as_str(),
        question["requestId"].as_str(),
    ) else {
        return;
    };
    if !tape.first_question_notice(id) {
        return;
    }
    // Keep the flat fields for existing consumers. Both native clients and
    // the tray watcher deserialize the full pending card from payload.question.
    let mut value = question.clone();
    if let Ok(title) = queue.title(sid)
        && !title.trim().is_empty()
    {
        value["sessionTitle"] = json!(title);
    }
    if let Ok(Some(fork)) = queue.inherited(sid) {
        value["parentSessionId"] = json!(fork.parent_session_id);
    }
    value["question"] = question;
    let _ = events.send(Arc::new(Notice {
        kind: "user_question_requested",
        value,
    }));
}
// An early answer is durable before its tool batch closes. A parked answer
// is durable at Resolved, even if it came from IM or the HTTP caller left.
fn publish_answer(
    events: &broadcast::Sender<Arc<Notice>>,
    tape: &tape::Tape,
    sid: &str,
    request: &str,
    output: &Output,
) {
    if !tape.first_answer_notice(request) {
        return;
    }
    let status =
        if serde_json::from_str::<Value>(&output.body).is_ok_and(|v| v["status"] == "dismissed") {
            "dismissed"
        } else {
            "answered"
        };
    let _ = events.send(Arc::new(Notice {
        kind: "user_question_resolved",
        value: json!({"sessionId":sid,"requestId":request,"status":status}),
    }));
}
impl Hook for Observer {
    fn observe(&self, ctx: &RunContext<'_>, signal: &Signal<'_>) {
        if let Signal::QuestionReady(id, call) = signal {
            let q = tuka_store::queue::EarlyQuestion {
                run: ctx.run.clone(),
                request: id.0.clone(),
                call: (*call).clone(),
                created: tuka_store::queue::now_ms(),
                answer: None,
                closed: false,
            };
            if let Some(value) = view::early_question(ctx.scope, &q)
                && self.queue.open_question(&ctx.scope.session, q).is_ok()
            {
                publish_question(&self.queue, &self.events, &self.tape, value);
                if self.queue.shared_runs()
                    && let Ok(lane) = self.queue.lane(&ctx.scope.session)
                {
                    publish_lane(&self.queue, &self.events, &self.boot, &lane);
                }
                self.tape.changed();
            }
        }
        if let Signal::ToolFinished(output, Outcome::Continue | Outcome::Final) = signal {
            // Starting a background task does not complete its tool card.
            if (output.name == "shell" || tuka_agent::tasks::child_name(&output.name).is_some())
                && let Ok(result) = serde_json::from_str::<Value>(&output.body)
                && result["background"] == true
                && result["completed"] == false
            {
                return;
            }
            // Only expose completion metadata before the batch commits.
            let value = json!({"sessionId":ctx.scope.session,"invocationId":ctx.run,
                "callId":output.id,"name":output.name});
            self.tape.tool_completed(ctx.run, &value);
            let _ = self.events.send(Arc::new(Notice {
                kind: "tool_completed",
                value,
            }));
        }
        if let Signal::Committed(entry) = signal
            && let Change::Resolved {
                target,
                kind_of_reply: tuka_runtime::ReplyKind::Answer,
                message,
            } = &entry.change
            && let Some(Content::Result(output)) = message.blocks.first().map(|b| &b.content)
        {
            publish_answer(
                &self.events,
                &self.tape,
                &ctx.scope.session,
                &target.0,
                output,
            );
        }
        if self.queue.shared_runs()
            && let Signal::Committed(entry) = signal
            && matches!(entry.change, Change::User { .. } | Change::Resolved { .. })
            && let Ok(lane) = self.queue.lane(&ctx.scope.session)
        {
            publish_lane(&self.queue, &self.events, &self.boot, &lane)
        }
    }
}
pub(super) struct CompactStart {
    pub run: RunId,
    pub count: usize,
    pub budget: Option<u64>,
}
enum Action {
    Input,
    Answer(Output),
    Resume(tuka_runtime::Cursor),
    Compact(Box<tuka_runtime::SummaryPlan<'static>>),
}

impl Host {
    pub(super) fn start_legacy(
        self: &Arc<Self>,
        sid: &str,
        slot: Arc<Slot>,
        run: &str,
    ) -> Result<()> {
        let lane = self.queue.lane(sid)?;
        self.changed(&lane);
        let flight = lane
            .active
            .filter(|a| a.kind == "legacy" && a.run.0 == run)
            .ok_or(Error::Conflict)?;
        let sid = sid.to_owned();
        let host = self.clone();
        self.workers.spawn(async move {
            let guard = slot.gate.clone().lock_owned().await;
            if let Err(e) = host
                .drain(&sid, &slot, guard, Some((flight, Action::Input)))
                .await
            {
                host.worker_error(&sid, e)
            }
        });
        Ok(())
    }
    /// One scheduled waiter per session is sufficient. An active worker checks
    /// the queue after finish commits, so submissions during a run are covered.
    pub(super) fn kick(self: &Arc<Self>, sid: &str) -> Result<()> {
        let slot = self.slot(sid)?;
        let lane = self.queue.lane(sid)?;
        self.changed(&lane);
        if self.shutdown.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if !lane.dispatchable() || slot.scheduled.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let sid = sid.to_owned();
        let host = self.clone();
        self.workers.spawn(async move{
            let guard=tokio::select!{biased;_=host.shutdown.cancelled()=>return,g=slot.gate.clone().lock_owned()=>g};
            slot.scheduled.store(false, Ordering::Release);
            if let Err(e)=host.drain(&sid,&slot,guard,None).await{
                host.worker_error(&sid,e);
            }
        });
        Ok(())
    }
    fn worker_error(&self, sid: &str, e: Error) {
        self.publish("run_error", json!({"sessionId":sid,"code":code(e)}));
        if let Ok(lane) = self.queue.lane(sid) {
            self.changed(&lane)
        }
    }
    /// An unclaimed message still belongs to the editable FIFO. If it is
    /// paused or removed while all workers are busy, release its session
    /// without waiting for an unrelated turn to finish.
    async fn queue_permit(
        &self,
        sid: &str,
        slot: &Slot,
    ) -> Result<Option<tokio::sync::SemaphorePermit<'_>>> {
        if self.shutdown.is_cancelled() {
            return Ok(None);
        }
        if let Ok(permit) = self.capacity.try_acquire() {
            return Ok(Some(permit));
        }
        let mut changes = slot.tape.subscribe();
        let permit = self.capacity.acquire();
        tokio::pin!(permit);
        while self.queue.lane(sid)?.dispatchable() {
            tokio::select! {
                biased;
                _ = self.shutdown.cancelled() => break,
                p = &mut permit => return p.map(Some).map_err(|_| Error::Cancelled),
                change = changes.changed() => change.map_err(|_| Error::Storage)?,
            }
        }
        Ok(None)
    }
    async fn drain(
        self: &Arc<Self>,
        sid: &str,
        slot: &Slot,
        guard: OwnedMutexGuard<()>,
        mut initial: Option<(Flight, Action)>,
    ) -> Result<()> {
        loop {
            let (flight, action, permit) = if let Some((flight, action)) = initial.take() {
                (flight, action, None)
            } else {
                let Some(permit) = self.queue_permit(sid, slot).await? else {
                    return Ok(());
                };
                let Some(flight) = self.queue.claim(sid)? else {
                    return Ok(());
                };
                (flight, Action::Input, Some(permit))
            };
            let lease = flight.remote_lease();
            let cancel = match lease {
                Some(id) => self.remote.active(id).unwrap_or_else(|| {
                    let token = CancellationToken::new();
                    token.cancel();
                    token
                }),
                None => self.shutdown.child_token(),
            };
            *slot.cancel.lock().map_err(|_| Error::Storage)? =
                Some((flight.run.clone(), cancel.clone()));
            slot.tape.begin(&flight.run, flight.event.clone())?;
            let lane = self.queue.lane(sid)?;
            if lane.active.as_ref().is_some_and(|a| a.phase == "stopping") {
                cancel.cancel()
            }
            self.changed(&lane);
            let connection = self.selected(sid).map(|s| s.name).unwrap_or_default();
            let manual = flight.kind == "manual_compaction";
            let source = if manual {
                "manual_compaction"
            } else {
                flight.source()
            };
            let mut notice = json!({"sessionId":sid,"runId":flight.run,"model":connection,
                "bootId":self.boot,"source":source,"kind":flight.kind,
                "historyEpoch":lane.epoch,"revision":lane.revision});
            self.publish("run_started", notice.clone());
            let result = AssertUnwindSafe(async {
                // Manual compaction, legacy input and resumes are already
                // reserved. Register cancellation and open their stream before
                // waiting for capacity, then settle through finish_run as usual.
                let _permit = match permit {
                    Some(p) => p,
                    None => tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(
                            if lease.is_some_and(|id| self.remote.active(id).is_none()) {
                                Error::Denied
                            } else {
                                Error::Cancelled
                            }
                        ),
                        p = self.capacity.acquire() => p.map_err(|_| Error::Cancelled)?,
                    },
                };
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
                    {
                        if matches!(result, Stop::Complete) {
                            result = Stop::Failed(if e == Error::Cancelled {
                                e
                            } else {
                                Error::Unresolved
                            })
                        }
                    }
                }
                Ok::<_, Error>((result, switch_error))
            })
            .catch_unwind()
            .await;
            let (mut stop, switch_error) = match result {
                Ok(Ok(result)) => result,
                Ok(Err(e)) => (Stop::Failed(e), None),
                Err(_) => (Stop::Failed(Error::Unresolved), None),
            };
            *slot.cancel.lock().map_err(|_| Error::Storage)? = None;
            if let Stop::Failed(error) = &stop {
                log::warn!("tukad: turn stopped with {error}");
            }
            let mut committed = self.session(sid)?;
            let lease_expired = matches!(stop, Stop::Failed(Error::Denied))
                && lease.is_some_and(|id| self.remote.active(id).is_none());
            let error = switch_error.or_else(|| match stop {
                Stop::Failed(e) if e != Error::Cancelled => {
                    Some(view::run_error(e.run_code(), Some(e)))
                }
                _ => None,
            });
            // Keep the final notices ordered before the next turn. Control
            // requests can observe the committed idle lane from this point.
            let _finishing = slot.finishing.lock().await;
            let schedule = self.queue.finish_run(
                &committed,
                &flight.run,
                &stop,
                lease_expired,
                error.as_ref(),
            )?;
            if let Some(event) = schedule {
                self.publish("schedule_finished", event);
            }
            let mut lane = self.queue.lane(sid)?;
            if let Some(request) = lane.stopping_question() {
                self.cancel_waiting(slot, &mut committed, request)?;
                lane = self.queue.lane(sid)?;
                stop = Stop::Failed(Error::Cancelled);
            } else if lane.last_cancelled() {
                stop = Stop::Failed(Error::Cancelled);
            }
            let outcome = slot.tape.finish(&lane, &stop, error);
            self.changed(&lane);
            if let Some(q) = view::pending_question(&committed, &lane) {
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
            if manual && outcome == "completed" {
                self.publish("session_updated", json!({"sessionId":sid,"source":source}));
            }
            self.publish("run_finished", notice);
            if !matches!(stop, Stop::Complete) || !lane.dispatchable() {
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
        let profile = slot
            .runtime(self, &session)
            .inspect_err(|e| log::warn!("tukad: opening agent failed with {e}"))?;
        let selected = self.selected(sid)?;
        let permissions = &selected.local.permissions;
        let opening = if session.revision() == 0 && matches!(action, Action::Input) {
            title::Opening::prepare(self, slot, flight, &selected.name)
        } else {
            None
        };
        let is_input = matches!(action, Action::Input);
        let mut turn = match action {
            Action::Input => {
                let input = flight.input();
                let text = input["message"].as_str().ok_or(Error::Input)?.trim();
                let command = text.split_whitespace().next();
                let plan = input["mode"] == "plan" || command == Some("/plan");
                let channel_text = flight.channel().and_then(|r| {
                    tuka_channels::feishu::member_text(&r.chat_type, &r.thread, &r.peer, text)
                });
                let mut message = user_message(channel_text.as_deref().unwrap_or(text));
                if plan && command != Some("/plan") {
                    message
                        .blocks
                        .insert(0, Content::Text("/plan\n".into()).into())
                }
                for media in self.resolve_attachments(input, &selected.local, false)? {
                    message.blocks.push(Content::Media(media).into());
                }
                let mut turn = Turn::new(message, permissions);
                turn.run = flight.run.clone();
                turn.origin = Origin {
                    steered: false,
                    plan,
                    coding_requested: command == Some("/coding") && !plan,
                    async_tasks: input["asyncTasksV1"] == true
                        && !self.queue.channel_session(sid)?,
                    non_interactive: flight.source() == "schedule",
                    mcp_authority: if self.queue.channel_session(sid)? {
                        None
                    } else {
                        flight.mcp_authority()
                    },
                    remote_lease: flight.remote_lease(),
                };
                turn
            }
            Action::Compact(_) => unreachable!(),
            Action::Resume(cursor) => {
                if cursor.run != flight.run
                    || !matches!(session.recovery()?, Recovery::Generate(tip) if &cursor==tip)
                {
                    return Err(Error::Conflict);
                }
                Turn::resume(&cursor, permissions)
            }
            Action::Answer(output) => {
                let Recovery::Waiting(p) = session.recovery()? else {
                    return Err(Error::Conflict);
                };
                if p.cursor.run != flight.run {
                    return Err(Error::Conflict);
                }
                Turn::answer(p, vec![output], permissions)
            }
        };
        turn.cancel = cancel.clone();
        let target = selected.model.route().model.clone();
        let mut previous = None;
        if is_input
            && session.revision() > 0
            && (!selected.local.images || selected.model.input_limit().is_some())
        {
            let mut prior = self.queue.previous_model(&session)?;
            let profiles = self.profiles();
            let default = profiles.select(&selected.name)?;
            if prior.model.is_empty() {
                prior.model = default.model.route().model.clone();
            }
            if prior.thinking.is_empty() {
                prior.thinking = default.local.thinking;
            }
            if prior.model != target {
                let limit = profiles
                    .choose(&selected.name, &prior.model, &prior.thinking)
                    .ok()
                    .and_then(|old| old.model.input_limit());
                turn.model_switch = Some(tuka_runtime::ModelSwitch {
                    previous_limit: limit,
                    text_only: !selected.local.images,
                });
                previous = Some(prior);
            }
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
        let agent = if let Some(opening) = &opening {
            titled = agent.clone().with_hook(opening.clone());
            &titled
        } else {
            agent
        };
        let report = loop {
            turn.live_steer = flight.source() == "client";
            let report = agent.run(&mut session, turn).await;
            if report.stop == Stop::Waiting
                && !cancel.is_cancelled()
                && let Recovery::Waiting(p) = session.recovery()?
                && self.queue.lane(sid)?.early.is_some()
                && let Some(output) = self.queue.close_question(sid, p)?
            {
                turn = Turn::answer(p, vec![output], permissions);
                turn.cancel = cancel.clone();
                continue;
            }
            if cancel.is_cancelled()
                || !matches!(report.stop, Stop::Complete | Stop::Failed(Error::Cancelled))
                || session.unresolved()
            {
                break report;
            }
            let Some(messages) = profile.steering.take_interrupt(&flight.run)? else {
                break report;
            };
            let mut origin = session.origin(&flight.run).ok_or(Error::Conflict)?;
            origin.steered = true;
            let ids = messages.iter().map(|m| &m.id).collect::<Vec<_>>();
            self.publish(
                "run_steer_delivered",
                json!({"sessionId":sid,"target":"main","ids":ids,"messages":messages}),
            );
            slot.tape.changed();
            // Keep each attachment next to its own guidance in a drained batch.
            let mut message = user_message("");
            for steer in messages {
                if !steer.text.is_empty() {
                    if let Some(Content::Text(text)) =
                        message.blocks.last_mut().map(|b| &mut b.content)
                    {
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(&steer.text);
                    } else {
                        message.blocks.push(Content::Text(steer.text).into());
                    }
                }
                for media in steer.media {
                    message.blocks.push(Content::Media(media).into());
                }
            }
            if origin.plan {
                message
                    .blocks
                    .insert(0, Content::Text("/plan\n".into()).into())
            }
            turn = Turn::new(message, permissions);
            turn.run = flight.run.clone();
            turn.origin = origin;
            turn.cancel = cancel.clone();
        };
        if let Some(opening) = opening {
            opening.finish().await;
        }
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
        let lane = self.queue.lane(&cursor.scope.session).ok();
        let entry = session.cancel_question(&cursor)?;
        if let Some(route) = lane.as_ref().and_then(Lane::waiting_channel) {
            self.finish_feishu_question(route, &cursor.run, target, "**已停止**");
        }
        slot.tape.question_cancelled(entry);
        self.publish(
            "user_question_resolved",
            json!({"sessionId":entry.scope.session,"requestId":target,"status":"cancelled"}),
        );
        Ok(())
    }
    /// Answers acknowledged by the previous process have already passed the
    /// owner's authorization. They may cross only the checked input barrier.
    pub async fn recover_questions(self: &Arc<Self>) -> Result<()> {
        for scope in self.queue.sessions()? {
            let sid = &scope.session;
            let lane = self.queue.lane(sid)?;
            if let Some(target) = lane.stopping_question() {
                let slot = self.slot(sid)?;
                let _guard = slot.gate.lock().await;
                self.cancel_waiting(&slot, &mut self.session(sid)?, target)?;
                continue;
            }
            if let Some(q) = &lane.early
                && let Some(output) = &q.answer
                && lane.question() == Some(&q.request)
            {
                let slot = self.slot(sid)?;
                let guard = slot.gate.clone().lock_owned().await;
                let session = self.session(sid)?;
                if !matches!(session.recovery()?, Recovery::Waiting(p)
                    if p.cursor.run == q.run && p.cursor.target.0 == q.request && p.calls.first() == Some(&q.call))
                {
                    continue;
                }
                let mut flight = self.queue.claim_answer(sid, &q.request)?;
                flight.restore_lease(&session);
                self.resume_answer(sid, slot, guard, flight, output.clone());
            }
        }
        for (sid, request, answer) in self.queue.saved_answers()? {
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
        let host = self.clone();
        let owner = sid.to_string();
        self.workers.spawn(async move {
            if let Err(e) = host
                .drain(&owner, &slot, guard, Some((flight, Action::Answer(output))))
                .await
            {
                host.worker_error(&owner, e);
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
        let slot = self.slot(sid)?;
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
        if route.is_none() {
            let early =
                || Ok::<_, Error>(self.queue.lane(sid)?.early.filter(|q| q.request == target));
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
                    return compare(prior);
                }
                match self.queue.accept_early(sid, target, &output) {
                    Ok(first) => {
                        if first {
                            publish_answer(&self.updates, &slot.tape, sid, target, &output);
                            self.changed(&self.queue.lane(sid)?);
                        }
                        return Ok(());
                    }
                    Err(Error::Conflict) => {
                        if let Some(prior) = early()?.and_then(|q| q.answer) {
                            return compare(prior);
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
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
                _ = self.shutdown.cancelled() => return Err(Error::Cancelled),
                guard = &mut lock => break guard,
                changed = updates.changed(), if route.is_none() => changed.map_err(|_| Error::Storage)?,
            }
        };
        let session = self.session(sid)?;
        if route.is_none() && duplicate(&session)? {
            return Ok(());
        }
        let mut updates = slot.tape.subscribe();
        let (flight, output) = self.claim_parked_answer(&session, target, input, route)?;
        self.resume_answer(sid, slot, guard, flight, output);
        // Acknowledge only the durable resolution, not acceptance in memory.
        // The worker continues independently of the HTTP request lifetime.
        loop {
            tokio::select! {biased;_=self.shutdown.cancelled()=>return Err(Error::Cancelled),r=updates.changed()=>r.map_err(|_|Error::Storage)?};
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
            if !self.queue.lane(sid)?.running() {
                return Err(Error::Conflict);
            }
        }
    }
    /// The channel event and the parked question are claimed atomically.
    /// A Feishu callback must ACK before any network I/O of the resumed turn.
    pub(super) fn claim_parked_answer(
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
    pub(super) async fn resume_turn(
        self: &Arc<Self>,
        sid: &str,
        cmd: tuka_store::queue::Command,
        cursor: tuka_runtime::Cursor,
    ) -> Result<tuka_store::queue::Receipt> {
        if self.shutdown.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if self.queue.lookup(&cmd.operation_id)?.is_some() {
            return self
                .queue
                .claim_resume(sid, cmd, &cursor, None)
                .map(|(r, _)| r);
        }
        let slot = self.slot(sid)?;
        let guard = slot.control_gate().await?;
        let session = self.session(sid)?;
        let (receipt, flight) = self.queue.claim_resume(sid, cmd, &cursor, Some(&session))?;
        if let Some(mut flight) = flight {
            flight.restore_lease(&session);
            slot.tape.begin(&flight.run, flight.event.clone())?;
            let host = self.clone();
            let sid = sid.to_owned();
            self.workers.spawn(async move {
                if let Err(e) = host
                    .drain(&sid, &slot, guard, Some((flight, Action::Resume(cursor))))
                    .await
                {
                    host.worker_error(&sid, e)
                }
            });
        }
        Ok(receipt)
    }
    pub(super) async fn compact(
        self: &Arc<Self>,
        sid: &str,
        cmd: tuka_store::queue::Command,
    ) -> Result<Option<CompactStart>> {
        if self.shutdown.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if self.queue.lookup(&cmd.operation_id)?.is_some() {
            let (receipt, _) = self.queue.claim_compaction(sid, cmd, None)?;
            return Ok(Some(CompactStart {
                run: RunId(receipt.run_id),
                count: 0,
                budget: None,
            }));
        }
        let slot = self.slot(sid)?;
        let guard = slot.control_gate().await?;
        let lane = self.queue.lane(sid)?;
        if lane.running() || lane.gate != "ready" || (lane.pending() > 0 && lane.pause.is_empty()) {
            return Err(Error::Conflict);
        }
        let session = self.session(sid)?;
        let main = slot.runtime(self, &session)?;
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
        let (receipt, flight) = self.queue.claim_compaction(sid, cmd, Some(&run))?;
        let Some(flight) = flight else {
            return Ok(Some(CompactStart {
                run: RunId(receipt.run_id),
                count: 0,
                budget: None,
            }));
        };
        slot.tape.begin(&run, None)?;
        let host = self.clone();
        let sid = sid.to_owned();
        self.workers.spawn(async move {
            if let Err(e) = host
                .drain(
                    &sid,
                    &slot,
                    guard,
                    Some((flight, Action::Compact(Box::new(plan)))),
                )
                .await
            {
                host.worker_error(&sid, e)
            }
        });
        Ok(Some(response))
    }
}
// The task list coalesces updates and contains only background jobs.
// Foreground children and ordered coding events use the original signal.
fn publish_child(
    events: &broadcast::Sender<Arc<Notice>>,
    activity: tuka_agent::tasks::ChildActivity<'_>,
) {
    if events.receiver_count() == 0 {
        return;
    }
    let task = activity.task;
    let (progress, usage, compact) = match task.tool.as_str() {
        "coding_agent" => (
            "coding_agent_progress",
            "coding_agent_usage",
            "coding_agent_compaction",
        ),
        "browser_agent" => (
            "browser_agent_progress",
            "browser_agent_usage",
            "browser_agent_compaction",
        ),
        "computer_agent" => (
            "computer_agent_progress",
            "computer_agent_usage",
            "computer_agent_compaction",
        ),
        _ => return,
    };
    let send = |kind, mut value: Value| {
        value["sessionId"] = json!(task.session_id);
        value["invocationId"] = json!(task.invocation_id);
        value["callId"] = json!(task.call_id);
        value["subagentSessionId"] = json!(task.task_id);
        let _ = events.send(Arc::new(Notice { kind, value }));
    };
    match activity.signal {
        Signal::ToolStarted(_) => send(progress, json!({"step":task.step,"action":task.action})),
        Signal::Compacting { .. } | Signal::CompactionFailed(_) => {
            send(compact, json!({"compaction":activity.compaction}));
        }
        Signal::Committed(entry) => {
            if task.tool == "coding_agent"
                && let Some(event) = view::event(entry)
            {
                send("coding_agent_event", json!({"event":event}));
            }
            if matches!(entry.change, Change::Summary { .. }) {
                send(compact, json!({"compaction":activity.compaction}));
            }
            if matches!(entry.change, Change::Model { .. } | Change::Summary { .. }) {
                send(usage, json!({"usage":task.usage}));
            }
        }
        Signal::Preview(ticket, id, delta) => {
            if let Some(mut event) =
                view::preview(&ticket.run.0, activity.child_revision + 1, id, delta)
            {
                event["author"] = json!(tuka_agent::NAME);
                send("coding_agent_event", json!({"event":event}));
            }
        }
        _ => {}
    }
}

impl Host {
    /// A watch receiver coalesces progress while the UI uses per-task
    /// revisions to reconcile a reconnect. It never owns the session.
    pub(super) fn task_events(&self, tasks: &Arc<tuka_agent::tasks::TaskBook>) -> Result<()> {
        let events = self.updates.clone();
        tasks.on_activity(move |activity| publish_child(&events, activity))?;
        let mut updates = tasks.subscribe();
        let mut seen = HashMap::new();
        let mut foreground = HashMap::new();
        for v in tasks.list()? {
            seen.insert(v.task_id, (v.revision, v.stdout_bytes, v.stderr_bytes));
        }
        let book = Arc::downgrade(tasks);
        let shutdown = self.shutdown.clone();
        let out = self.updates.clone();
        self.workers.spawn(async move {
            loop {
                tokio::select!{biased;_=shutdown.cancelled()=>break, r=updates.changed()=>if r.is_err(){break}}
                let Some(tasks)=book.upgrade() else {break};
                let Ok(inline)=tasks.inline_views() else{break};
                foreground.retain(|id,_| inline.iter().any(|task|&task.task_id==id));
                for task in inline{
                    let counts=(task.stdout_bytes,task.stderr_bytes);
                    if foreground.insert(task.task_id.clone(),counts)!=Some(counts){
                        let _=out.send(Arc::new(Notice{kind:"shell_task_output_available",value:json!({"sessionId":task.session_id,"invocationId":task.invocation_id,"callId":task.call_id,"status":task.status,"startedAt":task.started_at,"stdoutBytes":task.stdout_bytes,"stderrBytes":task.stderr_bytes})}));
                    }
                }
                let Ok(views)=tasks.list() else {break};
                for mut task in views {
                    let key=(task.revision,task.stdout_bytes,task.stderr_bytes);
                    let previous=seen.insert(task.task_id.clone(), key);
                    if previous==Some(key){ continue; }
                    let revised=previous.is_none_or(|(rev,_,_)| rev!=key.0);
                    let changed=previous.is_none_or(|(_,stdout,stderr)| stdout!=key.1 || stderr!=key.2);
                    // Owners may query the command explicitly. Global
                    // invalidations must not include it or the working path.
                    task.command.clear();
                    task.working_directory.clear();
                    if changed && task.tool=="shell" && (key.1>0 || key.2>0) {
                        let _=out.send(Arc::new(Notice{kind:"async_task_output_available",value:json!({"sessionId":task.session_id,"task":task})}));
                    }
                    if !revised { continue; }
                    let _=out.send(Arc::new(Notice{kind:"async_task_updated",value:json!({"sessionId":task.session_id,"task":task})}));
                    if tuka_agent::tasks::child_name(&task.tool).is_some() &&
                        let Ok(mut result)=tasks.subagent_updates(std::slice::from_ref(&task.task_id))
                        && let Some(value)=result.pop(){
                        let _=out.send(Arc::new(Notice{kind:"subagent_task_updated",value}));
                    }
                }
            }
        });
        Ok(())
    }
}
