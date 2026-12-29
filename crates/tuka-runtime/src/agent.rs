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
    /// Decorate only the owned request projection, after the one-shot hooks.
    fn collect_context(
        &self,
        ctx: &RunContext<'_>,
        session: &Session,
        limit: usize,
    ) -> Result<Vec<crate::ModelContext>> {
        let mut context = vec![];
        for hook in &self.hooks {
            if let Some(note) = extension(|| hook.model_context(ctx, session, limit))?? {
                note.validate()?;
                context.push(note);
            }
        }
        Ok(context)
    }
    /// Re-apply on projection replacement without consuming a second hook.
    fn finish_request(&self, request: &mut Request<'_>) -> Result<()> {
        if std::mem::take(&mut request.tail.continued) {
            request.tail.messages.pop();
        }
        if let Some(note) = &request.tail.search_note {
            let block = Content::SourceNote(note.clone()).into();
            if let Some(last) = request
                .history
                .last_mut()
                .filter(|m| m.role == Role::Assistant)
            {
                last.blocks
                    .retain(|b| !matches!(b.content, Content::SourceNote(_)));
                last.blocks.push(block);
            } else {
                let mut at = request.history.len();
                if request.tail.messages.is_empty()
                    && request.history.last().is_some_and(|m| m.role == Role::User)
                {
                    at -= 1;
                }
                request.history.insert(
                    at,
                    Message {
                        role: Role::Assistant,
                        blocks: vec![block],
                    },
                );
            }
        }
        if let Some(prompt) = self.config.continuation_prompt
            && request.tail.context.is_empty()
            && request.tail.messages.is_empty()
            && request
                .history
                .last()
                .is_some_and(|m| m.role == Role::Assistant)
        {
            request.tail.text(prompt)?;
            request.tail.continued = true;
        }
        Ok(())
    }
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

    fn generation_request<'a>(
        &'a self,
        ctx: &RunContext<'_>,
        session: &Session,
        key: &'a str,
        history: Vec<Message>,
        tail: Tail,
    ) -> Result<Request<'a>> {
        let mut request = Request {
            route: self.model.route(),
            prefix: &self.prefix,
            cache_key: key,
            history,
            tail,
            purpose: Purpose::Generate,
            max_output_tokens: self.config.max_output_tokens,
        };
        request.tail.context = self.collect_context(ctx, session, 8)?;
        for hook in &self.hooks {
            let mut suffix = Tail::default();
            extension(|| hook.before_model(ctx, &request, &mut suffix))??;
            request.tail.extend(suffix);
        }
        self.finish_request(&mut request)?;
        Ok(request)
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
        ctx.run.validate()?;
        match &submission {
            Submission::User(_) if session.has_run(ctx.run) != ctx.origin.steered => {
                return Err(Error::Conflict);
            }
            Submission::User(_) if session.unresolved() => return Err(Error::Unresolved),
            Submission::Answer { cursor, .. }
                if ctx.run != &cursor.run
                    || !matches!(session.recovery()?,Recovery::Waiting(p) if &p.cursor==cursor) =>
            {
                return Err(Error::Conflict);
            }
            Submission::Resume(cursor)
                if ctx.run != &cursor.run
                    || !matches!(session.recovery()?,Recovery::Generate(c) if c==cursor) =>
            {
                return Err(Error::Conflict);
            }
            _ => (),
        }
        let key = ctx.scope.cache_key(&self.model.route().model)?;
        if ctx.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        for hook in &self.hooks {
            extension(|| hook.before_run(ctx, session))??;
        }
        let mut snapshots = Vec::new();
        if !ctx.origin.steered && matches!(submission, Submission::User(_)) {
            for hook in &self.hooks {
                let mut own = Tail::default();
                let source = extension(|| -> Result<_> {
                    hook.before_input(ctx, session, &mut own)?;
                    Ok(hook.snapshot_source())
                })??;
                snapshots.extend(
                    own.messages
                        .into_iter()
                        .map(|message| crate::InputSnapshot { source, message }),
                );
            }
        }
        // Project only the current checkpoint and the proposed input. Neither
        // an incompatible switch nor a failed CAS may publish an orphan turn.
        // Reuse the actual request so one-shot hooks are consumed only once.
        let mut staged = None;
        if let (Submission::User(message), Some(switch)) = (&submission, model_switch) {
            let mut history = session.project(self.model.route(), session.entries().len())?;
            history.extend(snapshots.iter().map(|s| s.message.clone()));
            history.push(message.clone());
            let mut request =
                self.generation_request(ctx, session, &key, history, Tail::default())?;
            if switch.text_only
                && request
                    .messages()
                    .flat_map(|m| &m.blocks)
                    .any(|b| matches!(&b.content,Content::Media(m) if m.mime.starts_with("image/")))
            {
                return Err(Error::ModelSwitch(None));
            }
            session.hydrate(&mut request.history)?;
            let budget = self.model.budget(&request)?;
            if let Some(b) = budget
                && switch.previous_limit.is_none_or(|old| b.limit < old)
                && b.prompt > b.limit
            {
                return Err(Error::ModelSwitch(Some((b.prompt, b.limit))));
            }
            if ctx.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            staged = Some((request, budget));
        }
        match submission {
            Submission::User(message) => self.persist(
                session,
                ctx,
                Change::User {
                    model: self.model.route().model.clone(),
                    message,
                    prefix: self.fingerprint.clone(),
                    frozen: (session.prefix().is_none() || session.frozen_prefix().is_none())
                        .then(|| crate::PrefixSnapshot::V1(Box::new(self.prefix.clone()))),
                    declarations: self.declarations.clone(),
                    origin: ctx.origin,
                    snapshots,
                },
            )?,
            Submission::Answer { cursor, receipts } => {
                let entry = session.resolve(&cursor, ReplyKind::Answer, receipts)?;
                self.notify(ctx, Signal::Committed(entry));
            }
            Submission::Resume(_) => (),
        }
        // Re-enter at the last acknowledged barrier. Replaying the trailing
        // no-tool completions through Engine preserves its continuation limits.
        let records = session.entries();
        let user_id = records
            .iter()
            .rev()
            .find(|e| e.is_input())
            .ok_or(Error::Conflict)?
            .id
            .clone();
        let barrier = records
            .iter()
            .rposition(|e| !matches!(e.change, Change::Model { .. }))
            .ok_or(Error::Conflict)?;
        for e in records[..=barrier]
            .iter()
            .rev()
            .take_while(|e| &e.run == ctx.run)
        {
            match &e.change {
                Change::Model { usage, .. } => {
                    report.usage.add(*usage);
                    report.model_calls += 1;
                }
                Change::Summary { usage, .. } => report.usage.add(*usage),
                Change::Results { outcomes, .. } => report.tool_calls += outcomes.len() as u64,
                _ => (),
            }
        }
        if matches!(session.recovery()?, Recovery::Waiting(_)) {
            return Ok(Stop::Waiting);
        }
        let spent = report.model_calls;
        let previous_usage = report.usage;
        if self.config.max_calls != 0 && spent >= self.config.max_calls {
            return Err(tuka_harness::Error::Budget.into());
        }
        let mut engine = Engine::new(
            ctx.run.clone(),
            session.revision(),
            records[barrier].revision,
            self.config.max_calls.saturating_sub(spent),
        )?;
        let mut input = Input::Start;
        for e in &records[barrier + 1..] {
            let Change::Model { finish, usage, .. } = e.change else {
                return Err(Error::Conflict);
            };
            let decision = engine.advance(&engine.ticket().clone(), input)?;
            if let Action::Failed { error } = decision.action {
                return Err(error.into());
            }
            if decision.action != Action::Generate || e.calls().next().is_some() {
                return Err(Error::Conflict);
            }
            let write = engine.advance(
                &decision.ticket,
                Input::Model {
                    completion: Completion {
                        finish,
                        usage,
                        calls: vec![],
                    },
                },
            )?;
            if write.action
                != (Action::Persist {
                    write: Write::Model,
                })
            {
                return Err(Error::Conflict);
            }
            input = Input::Committed {
                revision: e.revision,
            };
        }
        use tuka_harness::context::compact::Progress;
        let mut foreground = summary::Foreground {
            head: &user_id,
            progress: if session.compaction().is_some_and(|e| &e.run == ctx.run) {
                Progress::Recorded
            } else {
                Progress::Ready
            },
        };
        let mut pending = None;
        let mut calls = Vec::<Call>::new();
        let mut question = None;
        let mut prioritized = None;
        let mut results = Vec::<(Output, Outcome, Vec<crate::FileChange>)>::new();
        let mut continuation = Tail::default();
        loop {
            let transition = engine.advance(&engine.ticket().clone(), input)?;
            report.usage = previous_usage;
            report.usage.add(engine.usage());
            report.model_calls = spent + engine.calls();
            input = match transition.action {
                Action::Generate => {
                    if ctx.cancel.is_cancelled() {
                        return Err(Error::Cancelled);
                    }
                    let (mut request, checked) = if let Some((request, budget)) = staged.take() {
                        (request, Some(budget))
                    } else {
                        let history =
                            session.project(self.model.route(), session.entries().len())?;
                        (
                            self.generation_request(
                                ctx,
                                session,
                                &key,
                                history,
                                std::mem::take(&mut continuation),
                            )?,
                            None,
                        )
                    };
                    // Reserve the journal ID once, before any deltas or retry resets.
                    let id = MessageId(Uuid::new_v4().to_string());
                    let generation = foreground
                        .generate(
                            self,
                            ctx,
                            session,
                            &mut engine,
                            &id,
                            (&mut request, checked),
                        )
                        .await;
                    report.usage = previous_usage;
                    report.usage.add(engine.usage());
                    if ctx.steered() {
                        self.notify(ctx, Signal::Preview(engine.ticket(), &id, &Preview::Reset));
                        return Err(Error::Cancelled);
                    }
                    let generation = generation?;
                    self.notify(ctx, Signal::Generated(&generation));
                    let Generation {
                        blocks,
                        usage,
                        finish,
                        continuation: next,
                    } = generation;
                    let message = Message {
                        role: Role::Assistant,
                        blocks,
                    };
                    message.validate()?;
                    calls.clear();
                    results.clear();
                    let mut dispatch = vec![];
                    for b in &message.blocks {
                        if let Content::Call(call) = &b.content {
                            dispatch.push(Invocation::checked(
                                call,
                                self.registry.parallel(&call.name),
                            )?);
                            calls.push(call.clone());
                        }
                    }
                    // The interaction is a non-blocking request. Admit it first,
                    // even when the model listed a slow command before it. All
                    // other tools retain their relative order and dispatch gates.
                    prioritized = calls
                        .iter()
                        .position(|c| c.name == "ask_user")
                        .filter(|i| *i > 0);
                    if let Some(i) = prioritized {
                        calls[..=i].rotate_right(1);
                        dispatch[..=i].rotate_right(1);
                    }
                    if calls.is_empty() && finish == Finish::Answer && message.blocks.is_empty() {
                        return Err(Error::Protocol);
                    }
                    continuation = next;
                    pending = Some((
                        id,
                        Change::Model {
                            context: if finish == Finish::Interrupted {
                                vec![]
                            } else {
                                request.tail.context
                            },
                            message,
                            usage,
                            finish,
                        },
                    ));
                    Input::Model {
                        completion: Completion {
                            calls: dispatch,
                            finish,
                            usage,
                        },
                    }
                }
                Action::Persist { write } => {
                    if session.revision() != transition.revision {
                        return Err(Error::Conflict);
                    }
                    match write {
                        Write::Model => {
                            let (id, change) = pending.take().ok_or(Error::Conflict)?;
                            let entry = session.append_with_id(ctx.run, id, change)?;
                            self.notify(ctx, Signal::Committed(entry));
                        }
                        Write::Results => {
                            if let Some(i) = prioritized.take() {
                                calls[..=i].rotate_left(1);
                                if i < results.len() {
                                    results[..=i].rotate_left(1);
                                } else {
                                    // An interrupted wave left a gap before the question.
                                    // Only the contiguous receipts can be committed. The
                                    // entire unknown suffix remains behind owner review.
                                    results.remove(0);
                                }
                            }
                            let mut blocks = vec![];
                            let mut outcomes = vec![];
                            let mut edits = vec![];
                            for (output, outcome, files) in results.drain(..) {
                                if !files.is_empty() {
                                    edits.push(crate::FileReceipt {
                                        call_id: output.id.clone(),
                                        files,
                                    });
                                }
                                blocks.push(Content::Result(output).into());
                                outcomes.push(outcome);
                            }
                            self.persist(
                                session,
                                ctx,
                                Change::Results {
                                    message: Message {
                                        role: Role::Tool,
                                        blocks,
                                    },
                                    outcomes,
                                    edits,
                                },
                            )?;
                        }
                        Write::Question => {
                            let id = question.take().ok_or(Error::Conflict)?;
                            let entry = session.record_question(id)?;
                            self.notify(ctx, Signal::Committed(entry));
                        }
                    }
                    Input::Committed {
                        revision: session.revision(),
                    }
                }
                Action::Dispatch { indices } => {
                    // Engine grants a wave only after the model record committed.
                    // Refill on *any* completion. Only the committed receipts need
                    // declaration order; ToolFinished stays observable immediately.
                    let anchor = &session.last().ok_or(Error::Conflict)?.id;
                    let interrupted = std::sync::atomic::AtomicBool::new(false);
                    let jobs = indices
                        .into_iter()
                        .map(|i| {
                            self.registry
                                .execute(
                                    ToolContext {
                                        run: ctx,
                                        anchor,
                                        input: &user_id,
                                        call: &calls[i],
                                    },
                                    policy,
                                    &self.hooks,
                                    &interrupted,
                                )
                                .map(move |result| (i, result))
                        })
                        .collect::<Vec<_>>();
                    let mut wave = stream::iter(jobs)
                        .buffer_unordered(self.config.parallelism)
                        .collect::<Vec<_>>()
                        .await;
                    wave.sort_unstable_by_key(|(index, _)| *index);
                    let mut receipts = Vec::with_capacity(wave.len());
                    for (_, (output, outcome, files)) in wave {
                        if outcome == Outcome::Question && question.is_none() {
                            let id = MessageId(Uuid::new_v4().to_string());
                            if calls.len() > 1 {
                                self.notify(ctx, Signal::QuestionReady(&id, &calls[results.len()]));
                            }
                            question = Some(id);
                        }
                        receipts.push(Receipt {
                            id: output.id.clone(),
                            outcome,
                        });
                        report.tool_calls += 1;
                        results.push((output, outcome, files));
                    }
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

    async fn generate(
        &self,
        ctx: &RunContext<'_>,
        engine: &mut Engine,
        id: &MessageId,
        request: &Request<'_>,
    ) -> Result<Generation> {
        loop {
            let ticket = engine.ticket().clone();
            self.notify(ctx, Signal::Generating(&ticket));
            let mut preview = |delta| {
                if ctx.cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if !engine.accepts_preview(ticket.effect, ticket.attempt) {
                    return Err(Error::Conflict);
                }
                self.notify(ctx, Signal::Preview(&ticket, id, &delta));
                Ok(())
            };
            let error = tokio::select! {
                biased;
                _ = ctx.cancel.cancelled() => return Err(Error::Cancelled),
                response=self.model.generate(request,&mut preview)=>match response {
                    Ok(generation) => return Ok(generation),
                    Err(error) => error,
                },
            };
            self.notify(ctx, Signal::ModelError(&ticket, error));
            let delay = self.model.retry_after(ticket.attempt, error).ok_or(error)?;
            let reset = engine.advance(&ticket, Input::Retry)?;
            self.notify(ctx, Signal::Preview(&reset.ticket, id, &Preview::Reset));
            tokio::select! {
                _ = ctx.cancel.cancelled() => return Err(Error::Cancelled),
                _ = tokio::time::sleep(delay) => (),
            }
        }
    }
}
