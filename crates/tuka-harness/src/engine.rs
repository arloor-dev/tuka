use crate::{
    Error, Result,
    message::RunId,
    state::*,
    tool::{Invocation, Outcome, Slot},
    usage::Usage,
};
use std::collections::HashSet;

/// One instance per execution segment. No handles, clock, background work,
/// credentials or provider payloads are stored here.
#[derive(Debug)]
pub struct Engine {
    ticket: Ticket,
    phase: Phase,
    revision: u64,
    batch: Completion,
    slots: Vec<Slot>,
    usage: Usage,
    calls: u64,
    max_calls: u64,
    continuations: u8,
    thoughts: u8,
}

impl Engine {
    /// A zero call budget is unlimited (the default in Tuka).
    pub fn new(run: RunId, epoch: u64, revision: u64, max_calls: u64) -> Result<Self> {
        run.validate()?;
        Ok(Self {
            ticket: Ticket {
                run,
                epoch,
                effect: 0,
                attempt: 1,
            },
            phase: Phase::Ready,
            revision,
            batch: Completion::default(),
            slots: vec![],
            usage: Usage::default(),
            calls: 0,
            max_calls,
            continuations: 0,
            thoughts: 0,
        })
    }

    pub fn ticket(&self) -> &Ticket {
        &self.ticket
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn usage(&self) -> Usage {
        self.usage
    }
    pub fn calls(&self) -> u64 {
        self.calls
    }

    /// A foreground checkpoint was durably appended while preparing the
    /// current generation. It consumes a journal revision, not a tool grant
    /// or a generation slot. The request is still owned by the same ticket.
    pub fn recorded_summary(&mut self, ticket: &Ticket, revision: u64, usage: Usage) -> Result<()> {
        if ticket != &self.ticket {
            return Err(Error::Stale);
        }
        if self.phase != Phase::Generating || self.revision.checked_add(1) != Some(revision) {
            return Err(Error::Conflict);
        }
        self.revision = revision;
        self.usage.add(usage);
        Ok(())
    }

    /// A preview carries no durable data. A host holding this segment's
    /// exclusive handle can check a chunk without allocating a transition.
    pub fn accepts_preview(&self, effect: u64, attempt: u32) -> bool {
        self.phase == Phase::Generating
            && effect == self.ticket.effect
            && attempt == self.ticket.attempt
    }

    /// The same ticket is valid for concurrent tool receipts. The call ID
    /// and slot state prevent duplicate and not-yet-dispatched completions.
    pub fn advance(&mut self, ticket: &Ticket, input: Input) -> Result<Transition> {
        if ticket != &self.ticket {
            return Err(Error::Stale);
        }
        if matches!(self.phase, Phase::Finished | Phase::Failed | Phase::Waiting) {
            return Err(Error::InvalidState);
        }
        let action = match (self.phase, input) {
            (_, Input::Cancel) => self.fail(Error::Cancelled),
            (_, Input::Failed { error }) => self.fail(error),
            (Phase::Ready, Input::Start) => self.generate(),
            (Phase::Ready, Input::Resume { calls }) => {
                if calls.is_empty() {
                    return Err(Error::Malformed);
                }
                Self::validate_calls(&calls)?;
                self.batch.calls = calls;
                self.begin_tools()
            }
            (_, Input::Preview) if self.accepts_preview(ticket.effect, ticket.attempt) => {
                Action::Preview
            }
            (Phase::Generating, Input::Retry) => {
                self.ticket.attempt = self.ticket.attempt.checked_add(1).ok_or(Error::Exhausted)?;
                Action::Reset
            }
            (Phase::Generating, Input::Model { completion }) => {
                Self::validate_calls(&completion.calls)?;
                if !completion.calls.is_empty() && completion.finish != Finish::Answer {
                    return Err(Error::Malformed);
                }
                self.batch = completion;
                self.persist(Write::Model)
            }
            (Phase::Persisting(write), Input::Uncertain) => {
                self.phase = Phase::Uncertain(write);
                Action::Reconcile
            }
            (Phase::Persisting(write) | Phase::Uncertain(write), Input::Committed { revision }) => {
                if self.revision.checked_add(1) != Some(revision) {
                    return Err(Error::Conflict);
                }
                self.revision = revision;
                self.committed(write)
            }
            (Phase::Tools, Input::Returned { id, outcome }) => {
                let slot = self
                    .batch
                    .calls
                    .iter()
                    .position(|c| c.id == id)
                    .ok_or(Error::InvalidId)?;
                if self.slots[slot] != Slot::Running {
                    return Err(Error::Stale);
                }
                self.slots[slot] = Slot::Returned(outcome);
                self.dispatch()
            }
            (Phase::Tools, Input::ReturnedBatch { receipts }) => {
                // Validate all IDs, including the last, before mutating any slot.
                let running = self
                    .batch
                    .calls
                    .iter()
                    .zip(&self.slots)
                    .filter(|(_, slot)| **slot == Slot::Running)
                    .map(|(call, _)| &call.id);
                if receipts.is_empty() || running.ne(receipts.iter().map(|r| &r.id)) {
                    return Err(Error::Stale);
                }
                for (slot, receipt) in self
                    .slots
                    .iter_mut()
                    .filter(|s| **s == Slot::Running)
                    .zip(receipts)
                {
                    *slot = Slot::Returned(receipt.outcome);
                }
                self.dispatch()
            }
            _ => return Err(Error::InvalidState),
        };
        Ok(Transition {
            ticket: self.ticket.clone(),
            revision: self.revision,
            action,
        })
    }

    fn generate(&mut self) -> Action {
        if self.max_calls > 0 && self.calls >= self.max_calls {
            return self.fail(Error::Budget);
        }
        self.calls += 1;
        self.ticket.effect += 1;
        self.ticket.attempt = 1;
        self.phase = Phase::Generating;
        self.batch = Completion::default();
        self.slots.clear();
        Action::Generate
    }

    fn persist(&mut self, write: Write) -> Action {
        self.ticket.effect += 1;
        self.phase = Phase::Persisting(write);
        Action::Persist { write }
    }

    fn fail(&mut self, error: Error) -> Action {
        self.phase = Phase::Failed;
        Action::Failed { error }
    }

    fn finish(&mut self) -> Action {
        self.phase = Phase::Finished;
        Action::Finished
    }

    fn committed(&mut self, write: Write) -> Action {
        match write {
            Write::Model => {
                self.usage.add(self.batch.usage);
                if !matches!(self.batch.finish, Finish::Empty | Finish::Search) {
                    self.continuations = 0
                }
                if self.batch.finish != Finish::Thought {
                    self.thoughts = 0
                }
                if !self.batch.calls.is_empty() {
                    return self.begin_tools();
                }
                match self.batch.finish {
                    Finish::Empty | Finish::Search => {
                        self.continuations += 1;
                        if self.continuations > 2 {
                            self.fail(Error::Exhausted)
                        } else {
                            self.generate()
                        }
                    }
                    Finish::Thought => {
                        self.thoughts += 1;
                        if self.thoughts >= 10 {
                            self.finish()
                        } else {
                            self.generate()
                        }
                    }
                    Finish::Interrupted => self.fail(Error::Cancelled),
                    Finish::Answer => self.finish(),
                }
            }
            Write::Results => {
                if self.slots.contains(&Slot::Returned(Outcome::Interrupted)) {
                    return self.fail(Error::NeedReview);
                }
                if self.slots.contains(&Slot::Returned(Outcome::Question)) {
                    return self.persist(Write::Question);
                }
                if self.slots.contains(&Slot::Returned(Outcome::Final)) {
                    return self.finish();
                }
                self.generate()
            }
            Write::Question => {
                self.phase = Phase::Waiting;
                Action::Waiting
            }
        }
    }

    fn validate_calls(calls: &[Invocation]) -> Result<()> {
        let mut ids = HashSet::new();
        for call in calls {
            call.id.validate()?;
            if !ids.insert(&call.id) {
                return Err(Error::Duplicate);
            }
        }
        Ok(())
    }

    fn begin_tools(&mut self) -> Action {
        self.ticket.effect += 1;
        self.phase = Phase::Tools;
        self.slots = vec![Slot::Queued; self.batch.calls.len()];
        self.dispatch()
    }

    fn dispatch(&mut self) -> Action {
        if self.slots.contains(&Slot::Running) {
            return Action::Collect;
        }
        if self.slots.contains(&Slot::Returned(Outcome::Interrupted)) {
            // The host must retain completed receipts but must not start
            // any remaining waves after an unknown external outcome.
            return self.persist(Write::Results);
        }
        let Some(start) = self.slots.iter().position(|s| *s == Slot::Queued) else {
            return self.persist(Write::Results);
        };
        let mut end = start + 1;
        if self.batch.calls[start].parallel {
            while end < self.slots.len() && self.batch.calls[end].parallel {
                end += 1
            }
        }
        self.slots[start..end].fill(Slot::Running);
        Action::Dispatch {
            indices: (start..end).collect(),
        }
    }
}
