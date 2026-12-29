use super::*;

/// The outer Option indicates preflight. A checked provider can legitimately
/// return no token budget. Do not run the hooks or hydrate this request twice.
pub(super) struct StagedRequest<'a> {
    pub request: Request<'a>,
    pub budget: Option<crate::InputBudget>,
}

impl Agent {
    pub(super) fn validate_submission(
        &self,
        session: &Session,
        ctx: &RunContext<'_>,
        submission: &Submission,
    ) -> Result<String> {
        ctx.run.validate()?;
        match submission {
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
        ctx.scope.cache_key(&self.model.route().model)
    }
    pub(super) fn admit<'a>(
        &'a self,
        session: &mut Session,
        ctx: &RunContext<'_>,
        submission: Submission,
        model_switch: Option<ModelSwitch>,
        key: &'a str,
    ) -> Result<Option<StagedRequest<'a>>> {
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
                self.generation_request(ctx, session, key, history, Tail::default())?;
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
            staged = Some(StagedRequest { request, budget });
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
        Ok(staged)
    }
}
