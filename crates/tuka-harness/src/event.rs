use crate::{
    Error, Result,
    message::{Message, MessageId, RunId},
    usage::Usage,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub version: u16,
    pub run: RunId,
    pub id: MessageId,
    pub epoch: u64,
    pub message: Message,
    pub usage: Option<Usage>,
}

impl Record {
    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            return Err(Error::Version);
        }
        self.run.validate()?;
        self.id.validate()?;
        self.message.validate()
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let r: Self = serde_json::from_slice(bytes).map_err(|_| Error::Malformed)?;
        r.validate()?;
        Ok(r)
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        serde_json::to_vec(self).map_err(|_| Error::Malformed)
    }
}

/// Previews are not serializable as records.
pub enum StreamEvent {
    Preview(Message),
    Reset,
    Committed(Record),
    Failed(Error),
}
