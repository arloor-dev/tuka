use crate::message::{Call, CallId};
use serde::{Deserialize, Serialize};

/// The model supplies only the identity. The host sets dispatch policy after
/// checking the complete argument object, never from an argument delta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invocation {
    pub id: CallId,
    #[serde(default)]
    pub parallel: bool,
}

impl Invocation {
    pub fn checked(call: &Call, parallel: bool) -> crate::Result<Self> {
        call.validate()?;
        Ok(Self {
            id: call.id.clone(),
            parallel,
        })
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    #[default]
    Continue,
    Final,
    Question,
    Interrupted,
}

/// Result identity only. The host keeps the actual payload in the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub id: CallId,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Slot {
    Queued,
    Running,
    Returned(Outcome),
}
