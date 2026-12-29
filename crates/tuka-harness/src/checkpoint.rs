//! Pure recovery policy. The host derives evidence from one branch, author,
//! isolation scope and invocation and verifies arguments before constructing it.
use crate::{
    Error, Result,
    message::{CallId, MessageId, RequestId, RunId},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    pub run: RunId,
    pub epoch: u64,
    pub original: MessageId,
    pub call: CallId,
    pub request: RequestId,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    /// Durable answer reference, not free-form user content.
    Answered(MessageId),
    Dismissed,
    Cancelled,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    version: u16,
    pub anchor: Anchor,
    answer: Option<Answer>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub confirmation: Option<CallId>,
    pub input: Option<MessageId>,
    pub result: Option<MessageId>,
    pub unfinished: bool,
    pub advanced: bool,
    pub final_answer: bool,
    pub unknown_effect: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Wait,
    AppendInput,
    ResumeInput,
    Completed,
    Stopped,
    NeedsReview,
}

impl Checkpoint {
    pub fn new(anchor: Anchor) -> Result<Self> {
        anchor.run.validate()?;
        anchor.original.validate()?;
        anchor.call.validate()?;
        anchor.request.validate()?;
        Ok(Self {
            version: 1,
            anchor,
            answer: None,
        })
    }

    pub fn answer(&mut self, anchor: &Anchor, answer: Answer) -> Result<bool> {
        if self.version != 1 {
            return Err(Error::Version);
        }
        if &self.anchor != anchor {
            return Err(Error::Stale);
        }
        if let Answer::Answered(id) = &answer {
            id.validate()?
        }
        if let Some(saved) = &self.answer {
            if *saved == answer {
                return Ok(false);
            }
            return Err(Error::Conflict);
        }
        self.answer = Some(answer);
        Ok(true)
    }

    pub fn recover(&self, anchor: &Anchor, ev: &Evidence, restarted: bool) -> Result<Recovery> {
        if self.version != 1 {
            return Err(Error::Version);
        }
        if &self.anchor != anchor {
            return Err(Error::Stale);
        }
        if matches!(self.answer, Some(Answer::Cancelled)) {
            return Ok(Recovery::Stopped);
        }
        Ok(ev.recovery(&anchor.call, self.answer.is_some(), restarted))
    }
}

impl Evidence {
    /// The persistent host has already verified ownership, the call arguments,
    /// the confirmation event and any previously committed user answer.
    /// A model may use more tools after a completed answer, before its final.
    pub fn recovery(&self, call: &CallId, answered: bool, restarted: bool) -> Recovery {
        if call.validate().is_err()
            || self.unknown_effect
            || (self.advanced && self.result.is_none())
            || self
                .confirmation
                .as_ref()
                .is_some_and(|id| id.validate().is_err() || id == call)
            || self.input.as_ref().is_some_and(|id| id.validate().is_err())
            || self
                .result
                .as_ref()
                .is_some_and(|id| id.validate().is_err())
            || (self.input.is_some() && self.input == self.result)
        {
            return Recovery::NeedsReview;
        }
        if self.unfinished || self.confirmation.is_none() {
            return if restarted {
                Recovery::NeedsReview
            } else {
                Recovery::Wait
            };
        }
        if self.result.is_some() || self.final_answer {
            return if self.result.is_some() && self.input.is_some() && answered && self.final_answer
            {
                Recovery::Completed
            } else {
                Recovery::NeedsReview
            };
        }
        match (answered, self.input.is_some()) {
            (false, false) => Recovery::Wait,
            (false, true) => Recovery::NeedsReview,
            (true, false) => Recovery::AppendInput,
            (true, true) => Recovery::ResumeInput,
        }
    }
}
