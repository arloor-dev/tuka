use serde::{Deserialize, Serialize};

/// Errors cross trust boundaries. Never include raw payloads in their display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Error {
    Version,
    Malformed,
    InvalidId,
    InvalidArguments,
    Duplicate,
    Stale,
    InvalidState,
    Conflict,
    Denied,
    Cancelled,
    Budget,
    NeedReview,
    Exhausted,
    Overloaded,
}

pub type Result<T> = std::result::Result<T, Error>;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "harness: {self:?}")
    }
}
impl std::error::Error for Error {}
