//! Engine indices refer to dispatch order. The journal and model always
//! see declaration order, including when a wave leaves an unknown suffix.
use super::*;
use crate::{DispatchClass, tools::CompletedTool};
use std::sync::atomic::AtomicBool;

#[derive(Default)]
pub(super) struct ToolBatch {
    calls: Vec<Call>,
    order: Vec<usize>,
    results: Vec<Option<CompletedTool>>,
    question: Option<MessageId>,
}

impl ToolBatch {
    pub(super) fn prepare(
        registry: &Registry,
        message: &Message,
    ) -> Result<(Self, Vec<Invocation>)> {
        let calls: Vec<_> = message
            .blocks
            .iter()
            .filter_map(|b| match &b.content {
                Content::Call(call) => Some(call.clone()),
                _ => None,
            })
            .collect();
        let mut order: Vec<_> = (0..calls.len()).collect();
        if let Some(i) = calls
            .iter()
            .position(|c| registry.dispatch(&c.name) == DispatchClass::InteractiveFirst)
        {
            order[..=i].rotate_right(1);
        }
        let invocations = order
            .iter()
            .map(|&i| {
                let call = &calls[i];
                Invocation::checked(
                    call,
                    registry.dispatch(&call.name) == DispatchClass::Parallel,
                )
            })
            .collect::<std::result::Result<_, _>>()?;
        let results = (0..calls.len()).map(|_| None).collect();
        Ok((
            Self {
                calls,
                order,
                results,
                question: None,
            },
            invocations,
        ))
    }

    pub(super) async fn dispatch_wave(
        &mut self,
        agent: &Agent,
        ctx: &RunContext<'_>,
        policy: &dyn Policy,
        input: &MessageId,
        anchor: &MessageId,
        indices: Vec<usize>,
    ) -> Vec<Receipt> {
        let interrupted = AtomicBool::new(false);
        let jobs = indices.into_iter().map(|slot| {
            let call = &self.calls[self.order[slot]];
            agent
                .registry
                .execute(
                    ToolContext {
                        run: ctx,
                        anchor,
                        input,
                        call,
                    },
                    policy,
                    &agent.hooks,
                    &interrupted,
                )
                .map(move |result| (slot, result))
        });
        // ToolFinished is emitted by execute, before the next slot is filled.
        let mut wave = stream::iter(jobs)
            .buffer_unordered(agent.config.parallelism)
            .collect::<Vec<_>>()
            .await;
        wave.sort_unstable_by_key(|(slot, _)| *slot);
        let mut receipts = Vec::with_capacity(wave.len());
        for (slot, result) in wave {
            let index = self.order[slot];
            if result.outcome == Outcome::Question && self.question.is_none() {
                let id = MessageId(Uuid::new_v4().to_string());
                if self.calls.len() > 1 {
                    agent.notify(ctx, Signal::QuestionReady(&id, &self.calls[index]));
                }
                self.question = Some(id);
            }
            receipts.push(Receipt {
                id: result.output.id.clone(),
                outcome: result.outcome,
            });
            self.results[index] = Some(result);
        }
        receipts
    }

    pub(super) fn take_results(&mut self) -> Change {
        let mut blocks = Vec::with_capacity(self.results.len());
        let mut outcomes = Vec::with_capacity(self.results.len());
        let mut edits = Vec::new();
        // A prioritized question beyond a gap cannot stand in for a missing
        // receipt. Leave the entire suffix to owner review.
        for slot in std::mem::take(&mut self.results) {
            let Some(CompletedTool {
                output,
                outcome,
                files,
            }) = slot
            else {
                break;
            };
            if !files.is_empty() {
                edits.push(crate::FileReceipt {
                    call_id: output.id.clone(),
                    files,
                });
            }
            blocks.push(Content::Result(output).into());
            outcomes.push(outcome);
        }
        Change::Results {
            message: Message {
                role: Role::Tool,
                blocks,
            },
            outcomes,
            edits,
        }
    }
    pub(super) fn take_question(&mut self) -> Result<MessageId> {
        self.question.take().ok_or(Error::Conflict)
    }
}
