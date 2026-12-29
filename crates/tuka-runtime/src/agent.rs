mod admission;
mod batch;
mod generation;
mod recovery;
mod summary;
use crate::contract::{extension, observe};
use crate::{
    CancellationToken, Change, Cursor, Error, Finish, Generation, Hook, Model, Outcome, Pending,
    Policy, Prefix, Preview, Purpose, Recovery, Registry, ReplyKind, Report, Request, Result,
    RunContext, Session, Signal, Stop, Tail, ToolContext, Usage,
    message::{Call, Content, Message, MessageId, Output, Role, RunId},
};
use futures_util::{FutureExt, StreamExt, stream};
use std::panic::AssertUnwindSafe;
use std::{sync::Arc, time::Duration};
pub use summary::*;
use tuka_harness::{
    Engine,
    state::{Action, Completion, Input, Write},
    tool::{Invocation, Receipt},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct Config {
    pub name: String,
    pub instruction: Vec<String>,
    pub hosted: Vec<serde_json::Value>,
    pub max_output_tokens: Option<u32>,
    pub max_calls: u64,
    pub retries: u32,
    pub rate_limit_retries: u32,
    pub parallelism: usize,
    pub foreground: Option<SummaryPolicy<'static>>,
    /// The host's existing user suffix for histories ending in model output.
    pub continuation_prompt: Option<&'static str>,
}

impl Config {
    pub fn new(name: impl Into<String>, instruction: Vec<String>) -> Self {
        Self {
            name: name.into(),
            instruction,
            hosted: vec![],
            max_output_tokens: None,
            max_calls: 0,
            retries: 2,
            rate_limit_retries: 5,
            parallelism: 8,
            foreground: None,
            continuation_prompt: None,
        }
    }
}

#[derive(Clone)]
pub struct Agent {
    config: Config,
    model: Arc<BoundModel>,
    registry: Arc<Registry>,
    prefix: Prefix,
    fingerprint: String,
    declarations: String,
    hooks: Vec<Arc<dyn Hook>>,
}

pub enum Submission {
    User(Message),
    Answer {
        cursor: Cursor,
        receipts: Vec<Output>,
    },
    Resume(Cursor),
}

/// Restrictions for the first request when changing the effective model.
#[derive(Clone, Copy)]
pub struct ModelSwitch {
    pub previous_limit: Option<u64>,
    pub text_only: bool,
}

pub struct Turn<'a> {
    pub model_switch: Option<ModelSwitch>,
    pub live_steer: bool,
    pub run: RunId,
    pub submission: Submission,
    pub origin: crate::Origin,
    pub policy: &'a dyn Policy,
    pub cancel: CancellationToken,
}
impl<'a> Turn<'a> {
    pub fn new(message: Message, policy: &'a dyn Policy) -> Self {
        Self {
            live_steer: false,
            model_switch: None,
            run: RunId(Uuid::new_v4().to_string()),
            origin: Default::default(),
            submission: Submission::User(message),
            policy,
            cancel: CancellationToken::new(),
        }
    }
    pub fn answer(waiting: &Pending, receipts: Vec<Output>, policy: &'a dyn Policy) -> Self {
        Self {
            live_steer: false,
            model_switch: None,
            run: waiting.cursor.run.clone(),
            origin: Default::default(),
            submission: Submission::Answer {
                cursor: waiting.cursor.clone(),
                receipts,
            },
            policy,
            cancel: CancellationToken::new(),
        }
    }
    pub fn resume(cursor: &Cursor, policy: &'a dyn Policy) -> Self {
        Self {
            live_steer: false,
            model_switch: None,
            run: cursor.run.clone(),
            origin: Default::default(),
            submission: Submission::Resume(cursor.clone()),
            policy,
            cancel: CancellationToken::new(),
        }
    }
}

/// A request, its estimate and its history projection must all refer to the
/// connection selected at construction, including during asynchronous summaries.
struct BoundModel {
    route: crate::Route,
    inner: Arc<dyn Model>,
    retries: u32,
    rate_limit_retries: u32,
}

impl BoundModel {
    /// Failed attempt numbers are one-based. The provider owns neither
    /// retry scheduling nor replay of a tool or a one-shot hook.
    fn retry_after(&self, attempt: u32, error: Error) -> Option<Duration> {
        let (limit, initial, cap, minimum) = match error {
            Error::RateLimit(after) => (
                self.rate_limit_retries,
                2000,
                30000,
                after.unwrap_or_default(),
            ),
            Error::Transport | Error::Timeout | Error::Truncated | Error::Repetition => {
                (self.retries, 1000, 4000, Duration::ZERO)
            }
            _ => return None,
        };
        if !(1..=limit).contains(&attempt) || minimum > Duration::from_secs(60) {
            return None;
        }
        let delay: u64 = (initial << (attempt - 1).min(5)).min(cap);
        let jitter = Uuid::new_v4().as_u128() as u64 % (delay / 4 + 1);
        Some(minimum.max(Duration::from_millis((delay + jitter).min(cap))))
    }
    fn route(&self) -> &crate::Route {
        &self.route
    }
    fn check(&self, request: &Request<'_>) -> Result<()> {
        if request.route != &self.route || extension(|| self.inner.route())? != &self.route {
            return Err(Error::Conflict);
        }
        Ok(())
    }
    fn budget(&self, request: &Request<'_>) -> Result<Option<crate::InputBudget>> {
        self.check(request)?;
        extension(|| self.inner.budget(request))?
    }
    async fn generate(
        &self,
        request: &Request<'_>,
        preview: &mut crate::Stream<'_>,
    ) -> Result<Generation> {
        self.check(request)?;
        AssertUnwindSafe(async { self.inner.generate(request, preview).await })
            .catch_unwind()
            .await
            .map_err(|_| Error::Extension)?
    }
}

impl Agent {
    pub fn new(mut config: Config, model: Arc<dyn Model>, registry: Registry) -> Result<Self> {
        let route = extension(|| model.route().clone())?;
        if config.name.trim().is_empty()
            || route.model.trim().is_empty()
            || route.provider.trim().is_empty()
            || config.parallelism == 0
            || config.max_output_tokens == Some(0)
            || config.foreground.is_some_and(|p| {
                p.retain_turns != 0 || p.directive.trim().is_empty() || p.timeout.is_zero()
            })
        {
            return Err(Error::Config);
        }
        let prefix = Prefix {
            tools: registry.definitions().to_vec(),
            instruction: std::mem::take(&mut config.instruction),
            hosted: std::mem::take(&mut config.hosted),
        };
        let fingerprint = prefix.fingerprint()?;
        let declarations = prefix.declarations_hash()?;
        Ok(Self {
            model: Arc::new(BoundModel {
                route,
                inner: model,
                retries: config.retries,
                rate_limit_retries: config.rate_limit_retries,
            }),
            config,
            registry: Arc::new(registry),
            prefix,
            fingerprint,
            declarations,
            hooks: vec![],
        })
    }
    pub fn with_hook(mut self, hook: Arc<dyn Hook>) -> Self {
        self.hooks.push(hook);
        self
    }
    pub fn route(&self) -> &crate::Route {
        &self.model.route
    }

    /// Keep the exact tool implementations, hooks and prompt of a live
    /// session while another model on the same connection handles a turn.
    pub fn with_model(
        &self,
        model: Arc<dyn Model>,
        max_output_tokens: Option<u32>,
    ) -> Result<Self> {
        let route = extension(|| model.route().clone())?;
        if route.provider != self.model.route.provider
            || route.model.trim().is_empty()
            || route.signed_parts != self.model.route.signed_parts
        {
            return Err(Error::Conflict);
        }
        let mut agent = self.clone();
        agent.config.max_output_tokens = max_output_tokens;
        agent.model = Arc::new(BoundModel {
            route,
            inner: model,
            retries: self.config.retries,
            rate_limit_retries: self.config.rate_limit_retries,
        });
        Ok(agent)
    }

    /// Rebind a versioned prefix only if it matches both journal hashes.
    /// After compaction the workspace may refresh, but the catalog stays fixed.
    fn for_session<'a>(&'a self, session: &Session) -> Result<std::borrow::Cow<'a, Self>> {
        if session.scope().agent != self.config.name {
            return Err(Error::Conflict);
        }
        if session
            .declarations()
            .is_none_or(|d| d == self.declarations)
            && session.prefix().is_none_or(|p| p == self.fingerprint)
        {
            return Ok(std::borrow::Cow::Borrowed(self));
        }
        let frozen = session.frozen_prefix().ok_or(Error::Conflict)?;
        let mut agent = self.clone();
        agent.prefix.tools.clone_from(&frozen.tools);
        agent.prefix.hosted.clone_from(&frozen.hosted);
        if session.prefix().is_some() {
            agent.prefix.instruction.clone_from(&frozen.instruction);
        }
        agent.declarations = agent.prefix.declarations_hash()?;
        agent.fingerprint = agent.prefix.fingerprint()?;
        if session.declarations() != Some(&agent.declarations)
            || session.prefix().is_some_and(|p| p != agent.fingerprint)
        {
            return Err(Error::Conflict);
        }
        Ok(std::borrow::Cow::Owned(agent))
    }

    pub fn prefix(&self) -> &Prefix {
        &self.prefix
    }

    fn notify(&self, ctx: &RunContext<'_>, signal: Signal<'_>) {
        for hook in &self.hooks {
            observe(hook.as_ref(), ctx, &signal);
        }
    }

    /// All paths, including preflight failure and cancellation, deliver one
    /// terminal observation. The report includes only committed usage.
    pub async fn run(&self, session: &mut Session, turn: Turn<'_>) -> Report {
        let scope = session.scope().clone();
        let step = turn.live_steer.then(|| turn.cancel.child_token());
        let ctx = RunContext {
            origin: if matches!(&turn.submission, Submission::User(_)) {
                turn.origin
            } else {
                session.origin(&turn.run).unwrap_or_default()
            },
            scope: &scope,
            run: &turn.run,
            cancel: step.as_ref().unwrap_or(&turn.cancel),
            turn_cancel: turn.live_steer.then_some(&turn.cancel),
        };
        let mut report = Report {
            stop: Stop::Complete,
            answer: String::new(),
            usage: Usage::default(),
            model_calls: 0,
            tool_calls: 0,
        };
        self.notify(&ctx, Signal::Started);
        let result = async {
            self.for_session(session)?
                .drive(
                    session,
                    &ctx,
                    turn.submission,
                    turn.policy,
                    turn.model_switch,
                    &mut report,
                )
                .await
        }
        .await;
        report.stop = result.unwrap_or_else(Stop::Failed);
        self.notify(&ctx, Signal::Stopped(&report));
        report
    }

    fn persist(&self, session: &mut Session, ctx: &RunContext<'_>, change: Change) -> Result<()> {
        let anchor = if matches!(change, Change::Results { .. }) {
            session.last().map(|e| e.id.clone())
        } else {
            None
        };
        let entry = session.append(ctx.run, change)?;
        let confirmed =
            if let (Some(anchor), Change::Results { message, .. }) = (anchor, &entry.change) {
                self.registry.confirm(ctx, &anchor, message)
            } else {
                Ok(())
            };
        self.notify(ctx, Signal::Committed(entry));
        confirmed
    }

    async fn drive(
        &self,
        session: &mut Session,
        ctx: &RunContext<'_>,
        submission: Submission,
        policy: &dyn Policy,
        model_switch: Option<ModelSwitch>,
        report: &mut Report,
    ) -> Result<Stop> {
        let key = self.validate_submission(session, ctx, &submission)?;
        let staged = self.admit(session, ctx, submission, model_switch, &key)?;
        let Some(recovery::ResumeState {
            mut engine,
            mut input,
            user_id,
            spent,
            previous_usage,
        }) = recovery::restore_driver(session, ctx, self.config.max_calls, report)?
        else {
            return Ok(Stop::Waiting);
        };
        use tuka_harness::context::compact::Progress;
        let foreground = summary::Foreground {
            head: &user_id,
            progress: if session.compaction().is_some_and(|e| &e.run == ctx.run) {
                Progress::Recorded
            } else {
                Progress::Ready
            },
        };
        let mut generation = generation::GenerationState {
            agent: self,
            key: &key,
            staged,
            foreground,
            continuation: Tail::default(),
        };
        let mut pending = None;
        let mut batch = batch::ToolBatch::default();
        loop {
            let transition = engine.advance(&engine.ticket().clone(), input)?;
            report.usage = previous_usage;
            report.usage.add(engine.usage());
            report.model_calls = spent + engine.calls();
            input = match transition.action {
                Action::Generate => {
                    let generated = generation.next(session, ctx, &mut engine).await;
                    // Foreground compaction may already have committed usage
                    // even if the subsequent model generation failed.
                    report.usage = previous_usage;
                    report.usage.add(engine.usage());
                    let (model, completion) = generated?;
                    pending = Some(model);
                    Input::Model { completion }
                }
                Action::Persist { write } => {
                    if session.revision() != transition.revision {
                        return Err(Error::Conflict);
                    }
                    match write {
                        Write::Model => {
                            let model = pending.take().ok_or(Error::Conflict)?;
                            let entry = session.append_with_id(ctx.run, model.id, model.change)?;
                            self.notify(ctx, Signal::Committed(entry));
                            batch = model.batch;
                        }
                        Write::Results => self.persist(session, ctx, batch.take_results())?,
                        Write::Question => {
                            let entry = session.record_question(batch.take_question()?)?;
                            self.notify(ctx, Signal::Committed(entry));
                        }
                    }
                    Input::Committed {
                        revision: session.revision(),
                    }
                }
                Action::Dispatch { indices } => {
                    let anchor = &session.last().ok_or(Error::Conflict)?.id;
                    let receipts = batch
                        .dispatch_wave(self, ctx, policy, &user_id, anchor, indices)
                        .await;
                    report.tool_calls += receipts.len() as u64;
                    Input::ReturnedBatch { receipts }
                }
                Action::Finished => {
                    if ctx.cancel.is_cancelled() {
                        return Err(Error::Cancelled);
                    }
                    if let Some(Change::Model { message, .. }) = session.last().map(|e| &e.change) {
                        for block in &message.blocks {
                            if let Content::Text(t) = &block.content {
                                report.answer.push_str(t);
                            }
                        }
                    }
                    return Ok(Stop::Complete);
                }
                Action::Waiting => return Ok(Stop::Waiting),
                Action::Failed { error } => return Err(error.into()),
                _ => return Err(Error::Conflict),
            };
        }
    }
}
