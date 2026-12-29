use super::*;
use super::{admission::StagedRequest, batch::ToolBatch};

pub(super) struct GenerationState<'a> {
    pub agent: &'a Agent,
    pub key: &'a str,
    pub staged: Option<StagedRequest<'a>>,
    pub continuation: Tail,
    pub foreground: summary::Foreground<'a>,
}

pub(super) struct PendingModel {
    pub id: MessageId,
    pub change: Change,
    pub batch: ToolBatch,
}
impl GenerationState<'_> {
    pub(super) async fn next(
        &mut self,
        session: &mut Session,
        ctx: &RunContext<'_>,
        engine: &mut Engine,
    ) -> Result<(PendingModel, Completion)> {
        if ctx.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let (mut request, checked) =
            if let Some(StagedRequest { request, budget }) = self.staged.take() {
                (request, Some(budget))
            } else {
                let history = session.project(self.agent.model.route(), session.entries().len())?;
                (
                    self.agent.generation_request(
                        ctx,
                        session,
                        self.key,
                        history,
                        std::mem::take(&mut self.continuation),
                    )?,
                    None,
                )
            };
        // Reserve the journal ID once, before any deltas or retry resets.
        let id = MessageId(Uuid::new_v4().to_string());
        let generation = self
            .foreground
            .generate(
                self.agent,
                ctx,
                session,
                engine,
                &id,
                (&mut request, checked),
            )
            .await;
        if ctx.steered() {
            self.agent
                .notify(ctx, Signal::Preview(engine.ticket(), &id, &Preview::Reset));
            return Err(Error::Cancelled);
        }
        let generation = generation?;
        self.agent.notify(ctx, Signal::Generated(&generation));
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

        let (batch, calls) = ToolBatch::prepare(&self.agent.registry, &message)?;
        if calls.is_empty() && finish == Finish::Answer && message.blocks.is_empty() {
            return Err(Error::Protocol);
        }
        self.continuation = next;
        let change = Change::Model {
            context: if finish == Finish::Interrupted {
                vec![]
            } else {
                request.tail.context
            },
            message,
            usage,
            finish,
        };
        Ok((
            PendingModel { id, change, batch },
            Completion {
                calls,
                finish,
                usage,
            },
        ))
    }
}

impl Agent {
    /// Decorate only the owned request projection, after the one-shot hooks.
    pub(super) fn collect_context(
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
    pub(super) fn finish_request(&self, request: &mut Request<'_>) -> Result<()> {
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
    pub(super) fn generation_request<'a>(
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

    pub(super) async fn generate(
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
