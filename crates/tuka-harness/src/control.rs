//! Called at the host's session arbitration point. The ordinary persisted FIFO
//! is intentionally absent: a steer, answer or child cannot pop a submission.
use crate::{
    Error, Result,
    message::{JoinId, MessageId, RequestId},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    #[default]
    Open,
    Reserved(RequestId),
    WaitingForUser(RequestId),
    WaitingForChildren(JoinId, u64),
    Closed,
    Stopped,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Control {
    state: State,
    seen: BTreeSet<MessageId>,
    pending: Vec<MessageId>,
    generation: u64,
}

impl Control {
    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn steer(&mut self, id: MessageId) -> Result<bool> {
        id.validate()?;
        if self.seen.contains(&id) {
            return Ok(false);
        }
        if !matches!(self.state, State::Open | State::WaitingForChildren(..)) {
            return Err(Error::InvalidState);
        }
        self.seen.insert(id.clone());
        self.pending.push(id);
        self.state = State::Open;
        Ok(true)
    }
    pub fn drain(&mut self) -> Vec<MessageId> {
        std::mem::take(&mut self.pending)
    }
    fn claim(&mut self, next: State) -> Result<()> {
        if self.state != State::Open {
            return Err(Error::InvalidState);
        }
        if !self.pending.is_empty() {
            return Err(Error::Conflict);
        }
        self.state = next;
        Ok(())
    }
    pub fn close(&mut self) -> Result<()> {
        self.claim(State::Closed)
    }
    pub fn reserve(&mut self, id: RequestId) -> Result<()> {
        id.validate()?;
        self.claim(State::Reserved(id))
    }
    pub fn publish(&mut self, id: RequestId, committed: bool) -> Result<()> {
        if self.state != State::Reserved(id.clone()) {
            return Err(Error::Stale);
        }
        self.state = if committed {
            State::WaitingForUser(id)
        } else {
            State::Open
        };
        Ok(())
    }
    pub fn resume(&mut self, id: RequestId) -> Result<()> {
        if self.state != State::WaitingForUser(id) {
            return Err(Error::Stale);
        }
        self.state = State::Open;
        Ok(())
    }
    pub fn wait(&mut self, id: JoinId) -> Result<u64> {
        id.validate()?;
        let new = self.generation.checked_add(1).ok_or(Error::Exhausted)?;
        self.claim(State::WaitingForChildren(id, new))?;
        self.generation = new;
        Ok(new)
    }
    pub fn wake(&mut self, id: JoinId, generation: u64) -> Result<()> {
        if self.state != State::WaitingForChildren(id, generation) {
            return Err(Error::Stale);
        }
        self.state = State::Open;
        Ok(())
    }
    pub fn stop(&mut self) {
        self.state = State::Stopped;
    }
}
