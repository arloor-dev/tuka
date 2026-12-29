use crate::{Error, Result, message::Message, model::Tail};
use sha2::{Digest, Sha256};

/// Byte-compatible with the existing Go route for desktop and worker calls.
pub fn cache_key(app: &str, user: &str, session: &str, model: &str, agent: &str) -> Result<String> {
    let fields = [app, user, session, model, agent];
    if fields.iter().any(|s| s.contains('\0')) || fields[2..].iter().any(|s| s.is_empty()) {
        return Err(Error::InvalidId);
    }
    let digest = Sha256::digest(fields.join("\0"));
    Ok(format!(
        "tuke-session-v2:{:032x}",
        u128::from_be_bytes(digest[..16].try_into().unwrap())
    ))
}

/// Immutable serialized declarations in the original order. A summary borrows
/// the same prefix but disables calls and never consumes transient media.
pub struct Prefix {
    pub tools: Vec<Vec<u8>>,
    pub hosted: Vec<Vec<u8>>,
    pub instruction: Vec<u8>,
    pub cache_key: String,
}

pub struct Assembled<'a> {
    pub prefix: &'a Prefix,
    pub history: &'a [Message],
    pub appendix: Vec<Message>,
    pub transient: Tail,
    pub allow_tools: bool,
}

impl Prefix {
    pub fn assemble<'a>(
        &'a self,
        history: &'a [Message],
        appendix: Vec<Message>,
        transient: Tail,
    ) -> Assembled<'a> {
        Assembled {
            prefix: self,
            history,
            appendix,
            transient,
            allow_tools: true,
        }
    }
    pub fn summary<'a>(&'a self, history: &'a [Message], instruction: Message) -> Assembled<'a> {
        Assembled {
            prefix: self,
            history,
            appendix: vec![instruction],
            transient: Tail::default(),
            allow_tools: false,
        }
    }
}
