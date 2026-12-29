use super::*;
use crate::{Cursor, Entry, message::MessageId, user_message};
use tuka_harness::context::compact::{Compaction, Domain, Fact, Window};

/// Supplied by the product. The runtime neither invents a directive nor
/// interpolates untrusted history into the system instruction.
#[derive(Clone, Copy)]
pub struct SummaryPolicy<'a> {
    pub directive: &'a str,
    pub header: &'a str,
    pub retain_turns: usize,
    pub timeout: Duration,
}

/// Owned projection. No lock on either the journal or the in-memory session
/// is needed during model I/O. The resulting draft has a single use.
pub struct SummaryPlan<'a> {
    model: Arc<BoundModel>,
    prefix: Prefix,
    hooks: Vec<Arc<dyn Hook>>,
    max_output_tokens: Option<u32>,
    policy: SummaryPolicy<'a>,
    fence: Fence,
    history: Vec<Message>,
    budget_before: Option<u64>,
}
struct Fence {
    gate: Compaction,
    domain: Domain,
    window: Window,
    cursor: Cursor,
    through: usize,
    live_head: Option<MessageId>,
}
struct Savings {
    model: Arc<BoundModel>,
    prefix: Prefix,
    max_output_tokens: Option<u32>,
    before: u64,
}
pub struct SummaryDraft {
    savings: Option<Savings>,
    budget_before: Option<u64>,
    idle: Option<crate::IdleSummary>,
    hooks: Vec<Arc<dyn Hook>>,
    fence: Fence,
    text: String,
    usage: Usage,
    cancel: CancellationToken,
}

fn facts(session: &Session, through: usize, head: Option<&MessageId>) -> Vec<Fact> {
    let entries = Session::effective(&session.entries()[session.native_start()..through])
        .filter(|e| Some(&e.id) != head);
    session
        .compaction()
        .filter(|e| matches!(e.change, Change::Summary { .. }))
        .into_iter()
        .chain(entries)
        .map(|e| Fact {
            id: e.id.clone(),
            revision: e.revision,
            branch: String::new(),
            isolation: session.scope().user.clone(),
            live: false,
        })
        .collect()
}
impl Agent {
    pub fn prepare_summary<'a>(
        &self,
        session: &Session,
        policy: SummaryPolicy<'a>,
    ) -> Result<Option<SummaryPlan<'a>>> {
        self.for_session(session)?
            .plan_summary(session, policy, None)
    }

    fn plan_summary<'a>(
        &self,
        session: &Session,
        policy: SummaryPolicy<'a>,
        live_head: Option<&MessageId>,
    ) -> Result<Option<SummaryPlan<'a>>> {
        if policy.directive.trim().is_empty() || policy.timeout.is_zero() {
            return Err(Error::Config);
        }
        match session.recovery()? {
            Recovery::Ready => return Ok(None),
            Recovery::Complete if live_head.is_none() => (),
            Recovery::Generate(_) => (),
            _ => return Err(Error::Unresolved),
        }
        let Some(tip) = session.last() else {
            return Ok(None);
        };
        let mut from_end = session
            .entries()
            .iter()
            .enumerate()
            .skip(session.through())
            .rev()
            .filter_map(|(i, e)| (e.original() && e.is_input()).then_some(i));
        let mut through = session.entries().len();
        for _ in 0..policy.retain_turns {
            let Some(start) = from_end.next() else {
                return Ok(None);
            };
            through = start;
        }
        if !session.compactable_range(through, live_head)
            || !session.compact_boundary(through, live_head.is_some())
        {
            return Ok(None);
        }
        // Keep the entire cache-safe fork whenever it fits. If the
        // directive itself would overflow the context, choose the longest
        // safe prefix locally. A suffix that did not go to the summarizer
        // stays in the projection in full. No additional model call.
        let key = session.scope().cache_key(&self.model.route().model)?;
        let fits = |cut: usize| -> Result<Option<Vec<Message>>> {
            let mut history = session.project(self.model.route(), cut)?;
            match session.hydrate(&mut history) {
                Ok(()) => (),
                Err(Error::ContextLimit) => return Ok(None),
                Err(e) => return Err(e),
            }
            let mut tail = Tail::default();
            tail.text(policy.directive)?;
            let request = Request {
                prefix: &self.prefix,
                cache_key: &key,
                history,
                tail,
                route: self.model.route(),
                purpose: Purpose::Summarize,
                max_output_tokens: self.config.max_output_tokens,
            };
            match self.model.budget(&request) {
                Ok(Some(b)) if b.measured > b.limit => Ok(None),
                Ok(_) => Ok(Some(request.history)),
                Err(Error::ContextLimit) => Ok(None),
                Err(e) => Err(e),
            }
        };
        let mut history = fits(through)?;
        if history.is_none() {
            let boundaries: Vec<_> = (session.through() + 1..through)
                .filter(|&i| session.compact_boundary(i, live_head.is_some()))
                .collect();
            let (mut left, mut right) = (0, boundaries.len());
            while left < right {
                let mid = left + (right - left) / 2;
                let cut = boundaries[mid];
                if let Some(prefix) = fits(cut)? {
                    if session.compactable_range(cut, live_head) {
                        history = Some(prefix);
                        through = cut;
                    }
                    left = mid + 1;
                } else {
                    right = mid;
                }
            }
        }
        let Some(history) = history else {
            return Ok(None);
        };
        let domain = Domain {
            session: session.scope().session.clone(),
            epoch: session.revision(),
            invocation: if live_head.is_some() {
                tip.run.0.clone()
            } else {
                Uuid::new_v4().to_string()
            },
            agent: self.config.name.clone(),
            branch: String::new(),
            isolation: session.scope().user.clone(),
        };
        let mut gate = Compaction::default();
        let window = gate
            .prepare(&domain, &facts(session, through, live_head))
            .ok_or(Error::Conflict)?;
        let budget_before = if live_head.is_none() {
            // A full projection over the byte cap has no token estimate.
            match session.history(self.model.route()).and_then(|history| {
                self.model.budget(&Request {
                    route: self.model.route(),
                    prefix: &self.prefix,
                    cache_key: &key,
                    history,
                    tail: Tail::default(),
                    purpose: Purpose::Generate,
                    max_output_tokens: self.config.max_output_tokens,
                })
            }) {
                Ok(budget) => budget.map(|b| b.measured),
                Err(Error::ContextLimit) => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        Ok(Some(SummaryPlan {
            budget_before,
            model: self.model.clone(),
            prefix: self.prefix.clone(),
            hooks: self.hooks.clone(),
            max_output_tokens: self.config.max_output_tokens,
            policy,
            fence: Fence {
                gate,
                domain,
                window,
                through,
                cursor: tip.cursor(),
                live_head: live_head.cloned(),
            },
            history,
        }))
    }

    pub async fn compact(
        &self,
        session: &mut Session,
        policy: SummaryPolicy<'_>,
        cancel: CancellationToken,
    ) -> Result<Option<Cursor>> {
        let Some(plan) = self.prepare_summary(session, policy)? else {
            return Ok(None);
        };
        let draft = plan.generate(cancel).await?;
        Ok(Some(draft.commit(session)?))
    }
}
impl SummaryPlan<'_> {
    pub fn run_id(&self) -> RunId {
        RunId(self.fence.domain.invocation.clone())
    }
    pub fn budget_before(&self) -> Option<u64> {
        self.budget_before
    }
    pub fn count(&self) -> usize {
        self.fence.window.ids().count()
    }
    pub fn revision(&self) -> u64 {
        self.fence.cursor.revision
    }
    pub async fn generate(self, cancel: CancellationToken) -> Result<SummaryDraft> {
        let route = self.model.route();
        let cache_key = self.fence.cursor.scope.cache_key(&route.model)?;
        let mut tail = Tail::default();
        tail.text(self.policy.directive)?;
        let request = Request {
            prefix: &self.prefix,
            cache_key: &cache_key,
            history: self.history,
            tail,
            route,
            purpose: Purpose::Summarize,
            max_output_tokens: self.max_output_tokens,
        };
        let summarize = async {
            let mut attempt = 1u32;
            loop {
                match self.model.generate(&request, &mut |_| Ok(())).await {
                    Ok(result) => return Ok::<_, Error>(result),
                    Err(e) => {
                        let delay = self.model.retry_after(attempt, e).ok_or(e)?;
                        attempt = attempt.checked_add(1).ok_or(e)?;
                        tokio::time::sleep(delay).await;
                    }
                }
            }
        };
        let result = tokio::select! {
            biased;
            _=cancel.cancelled()=>return Err(Error::Cancelled),
            answer=tokio::time::timeout(self.policy.timeout,summarize)=>answer.map_err(|_|Error::Timeout)??,
        };
        if result.finish != Finish::Answer {
            return Err(Error::Truncated);
        }
        let mut parts = Vec::new();
        for block in result.blocks {
            match block.content {
                Content::Text(s) => parts.push(s),
                Content::Reasoning(_) | Content::Private | Content::SourceNote(_) => (),
                _ => return Err(Error::Protocol),
            }
        }
        let summary = parts.join("\n");
        if summary.trim().is_empty() {
            return Err(Error::Protocol);
        }
        Ok(SummaryDraft {
            budget_before: self.budget_before,
            savings: self.budget_before.filter(|&v| v > 0).map(|before| Savings {
                model: self.model,
                prefix: self.prefix,
                max_output_tokens: self.max_output_tokens,
                before,
            }),
            idle: None,
            hooks: self.hooks,
            fence: self.fence,
            text: format!("{}{}", self.policy.header, summary.trim()),
            usage: result.usage,
            cancel,
        })
    }
}
impl SummaryDraft {
    pub fn commit(self, session: &mut Session) -> Result<Cursor> {
        let Fence {
            mut gate,
            domain,
            window,
            cursor,
            through,
            live_head,
        } = self.fence;
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if session.last().map(Entry::cursor).as_ref() != Some(&cursor)
            || session.through() >= through
            || session.unresolved()
        {
            gate.discard(&window)?;
            return Err(Error::Conflict);
        }
        gate.validate(
            &window,
            &domain,
            &facts(session, through, live_head.as_ref()),
        )?;
        let message = user_message(self.text);
        let mut budget_after = None;
        if let Some(check) = self.savings {
            // Include retained turns and any suffix that did not fit in
            // the summarizer request. Use exactly the generation encoder.
            let mut history = session.project_range(
                check.model.route(),
                through,
                session.entries().len(),
                vec![message.clone()],
            )?;
            session.hydrate(&mut history)?;
            budget_after = measured(
                &check.model,
                &check.prefix,
                session.scope(),
                check.max_output_tokens,
                history,
            )?
            .map(|after| after.measured);
            if budget_after.is_some_and(|after| after >= check.before) {
                gate.discard(&window)?;
                return Err(Error::NoCompactionSavings);
            }
        }
        let run = RunId(domain.invocation);
        let session_origin = session.origin(&run).unwrap_or_default();
        let entry = session.append(
            &run,
            Change::Summary {
                through: through as u64,
                idle: self.idle,
                event_count: window.ids().count() as u64,
                budget_before: self.budget_before.filter(|_| self.idle.is_none()),
                budget_after,
                live_head,
                message,
                usage: self.usage,
            },
        )?;
        gate.commit(&window, entry.id.clone())?;
        let ctx = RunContext {
            origin: session_origin,
            scope: &cursor.scope,
            run: &run,
            cancel: &self.cancel,
            turn_cancel: None,
        };
        for hook in self.hooks {
            observe(hook.as_ref(), &ctx, &Signal::Committed(entry))
        }
        Ok(entry.cursor())
    }
}
/// The one-attempt gate is shared by preflight and a provider-side context
/// rejection. Transient retries happen inside generate and do not pass this
/// gate again. A failed summary must not make a smaller request disappear.
pub(super) struct Foreground<'a> {
    pub head: &'a MessageId,
    pub progress: tuka_harness::context::compact::Progress,
}

impl Foreground<'_> {
    pub(super) async fn generate(
        &mut self,
        agent: &Agent,
        ctx: &RunContext<'_>,
        session: &mut Session,
        engine: &mut Engine,
        id: &MessageId,
        // A staged switch already hydrated and measured this projection.
        (request, mut checked): (&mut Request<'_>, Option<Option<crate::InputBudget>>),
    ) -> Result<Generation> {
        use tuka_harness::context::compact::{Observation, Progress};
        let mut rejected = false;
        let mut exceeded = checked.is_none()
            && match session.hydrate(&mut request.history) {
                Ok(()) => false,
                Err(Error::ContextLimit) => {
                    // Release any partial blobs before planning the shorter fork.
                    request.history.clear();
                    true
                }
                Err(e) => return Err(e),
            };
        loop {
            let budget = if let Some(budget) = checked.take() {
                budget
            } else if exceeded {
                None
            } else {
                match agent.model.budget(request) {
                    Ok(budget) => budget,
                    Err(Error::ContextLimit) => {
                        exceeded = true;
                        None
                    }
                    Err(e) => return Err(e),
                }
            };
            let hard = exceeded || rejected || budget.is_some_and(|b| b.measured > b.limit);
            let over = hard || budget.is_some_and(|b| b.threshold > 0 && b.measured >= b.threshold);
            if !over && self.progress == Progress::Recorded {
                self.progress = self.progress.next(Observation::BelowThreshold)?;
            }
            if over
                && self.progress == Progress::Ready
                && let Some(policy) = agent.config.foreground
            {
                self.progress = self.progress.next(Observation::AboveThreshold)?;
                let plan = match agent.plan_summary(session, policy, Some(self.head)) {
                    Ok(v) => v,
                    Err(e)
                        if !hard
                            && !matches!(
                                e,
                                Error::Conflict | Error::Storage | Error::Cancelled
                            ) =>
                    {
                        self.progress = self.progress.next(Observation::Discarded)?;
                        agent.notify(ctx, Signal::CompactionFailed(e));
                        return agent.generate(ctx, engine, id, request).await;
                    }
                    Err(e) => return Err(e),
                };
                if let Some(plan) = plan {
                    let count = plan.count();
                    agent.notify(
                        ctx,
                        Signal::Compacting {
                            count,
                            measured: budget.map(|b| b.measured),
                        },
                    );
                    match plan.generate(ctx.cancel.clone()).await {
                        Ok(mut draft) => {
                            draft.budget_before = budget.map(|b| b.measured);
                            self.progress = self.progress.next(Observation::Validated)?;
                            let usage = draft.usage;
                            let cursor = draft.commit(session)?;
                            engine.recorded_summary(
                                &engine.ticket().clone(),
                                cursor.revision,
                                usage,
                            )?;
                            self.progress = self.progress.next(Observation::Committed)?;
                            // Re-project committed events only. The one-call suffix
                            // stays intact, including steering and temporary images.
                            request.history = session.history(request.route)?;
                            // Rebuild only durable owner data for the new checkpoint.
                            // Ephemeral hooks are never consumed twice.
                            request.tail.context = agent.collect_context(
                                ctx,
                                session,
                                if rejected { 4 } else { 8 },
                            )?;
                            agent.finish_request(request)?;
                            if rejected {
                                engine.advance(&engine.ticket().clone(), Input::Retry)?;
                            }
                            if let Some(fresh) = agent.model.budget(request)? {
                                if fresh.measured > fresh.limit {
                                    return Err(Error::ContextLimit);
                                }
                                if fresh.threshold > 0 && fresh.measured < fresh.threshold {
                                    self.progress =
                                        self.progress.next(Observation::BelowThreshold)?;
                                }
                            }
                            return agent.generate(ctx, engine, id, request).await;
                        }
                        Err(e) => {
                            self.progress = self.progress.next(Observation::Discarded)?;
                            agent.notify(ctx, Signal::CompactionFailed(e));
                            if e == Error::Cancelled {
                                return Err(e);
                            }
                        }
                    }
                } else {
                    self.progress = self.progress.next(Observation::NoWindow)?;
                }
            }
            if hard {
                return Err(Error::ContextLimit);
            }
            match agent.generate(ctx, engine, id, request).await {
                Err(Error::ContextLimit)
                    if self.progress == Progress::Ready && agent.config.foreground.is_some() =>
                {
                    // Reset the rejected preview before the summary advances
                    // the revision used by clients to pair responseId.
                    agent.notify(ctx, Signal::Preview(engine.ticket(), id, &Preview::Reset));
                    rejected = true;
                }
                other => return other,
            }
        }
    }
}
/// A background fork never holds the active turn, and never summarizes a
/// partial prefix. A model without an input estimator is ineligible.
pub struct IdlePlan<'a> {
    plan: SummaryPlan<'a>,
    guard: crate::IdleSummary,
}

fn measured(
    model: &BoundModel,
    prefix: &Prefix,
    scope: &crate::Scope,
    max_output_tokens: Option<u32>,
    history: Vec<Message>,
) -> Result<Option<crate::InputBudget>> {
    let key = scope.cache_key(&model.route().model)?;
    model.budget(&Request {
        prefix,
        route: model.route(),
        cache_key: &key,
        history,
        tail: Tail::default(),
        purpose: Purpose::Generate,
        max_output_tokens,
    })
}
impl Agent {
    pub fn prepare_idle<'a>(
        &self,
        session: &Session,
        policy: SummaryPolicy<'a>,
        minimum: u64,
        epoch: u64,
        queue_revision: u64,
    ) -> Result<Option<IdlePlan<'a>>> {
        if minimum == 0 || policy.retain_turns != 0 {
            return Err(Error::Config);
        }
        if !matches!(session.recovery()?, Recovery::Complete)
            || matches!(
                session.last().map(|e| &e.change),
                Some(Change::Summary { .. })
            )
            || session.entries()[session.through()..]
                .iter()
                .filter(|e| e.original())
                .take(2)
                .count()
                < 2
        {
            return Ok(None);
        }
        let Some(plan) = self.prepare_summary(session, policy)? else {
            return Ok(None);
        };
        let Some(budget_before) = plan.budget_before else {
            return Ok(None);
        };
        if plan.fence.through != session.entries().len() {
            return Ok(None);
        }
        // Subtract the stable prefix and any existing checkpoint before
        // applying the new-history threshold. Large tool catalogs alone do
        // not justify charging for another summary.
        let old = match session.compaction().map(|e| &e.change) {
            Some(Change::Summary { message, .. }) => vec![message.clone()],
            Some(Change::Saved(_)) => Session::effective(session.entries())
                .filter_map(|e| {
                    let Change::Saved(r) = &e.change else {
                        return None;
                    };
                    r.checkpoint.as_ref()?;
                    r.projected.as_ref().or(r.message.as_ref()).cloned()
                })
                .collect(),
            _ => vec![],
        };
        let Some(base) = measured(
            self.model.as_ref(),
            &plan.prefix,
            session.scope(),
            self.config.max_output_tokens,
            old,
        )?
        else {
            return Ok(None);
        };
        let minimum = minimum.min((base.threshold.saturating_mul(4) / 5).max(1));
        let mut delta = (minimum / 4).min(10_000);
        if delta < 2000 {
            delta = (minimum / 2).clamp(1, 2000)
        }
        if budget_before < minimum || budget_before.saturating_sub(base.measured) < delta {
            return Ok(None);
        }
        Ok(Some(IdlePlan {
            plan,
            guard: crate::IdleSummary {
                epoch,
                queue_revision,
                budget_before,
                budget_after: 0,
            },
        }))
    }
}

impl IdlePlan<'_> {
    /// The saving must survive encoding with the real provider, including
    /// the continuation header, unchanged tools and static instructions.
    pub async fn generate(mut self, cancel: CancellationToken) -> Result<Option<SummaryDraft>> {
        let model = self.plan.model.clone();
        let prefix = self.plan.prefix.clone();
        let max_output_tokens = self.plan.max_output_tokens;
        let mut draft = self.plan.generate(cancel).await?;
        let Some(after) = measured(
            model.as_ref(),
            &prefix,
            &draft.fence.cursor.scope,
            max_output_tokens,
            vec![user_message(draft.text.clone())],
        )?
        else {
            return Ok(None);
        };
        self.guard.budget_after = after.measured;
        if !self.guard.useful() {
            return Ok(None);
        }
        draft.savings = None;
        draft.idle = Some(self.guard);
        Ok(Some(draft))
    }
}
