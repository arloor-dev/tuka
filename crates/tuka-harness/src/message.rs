//! Lossless durable blocks. UI and model projections are independent.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub mod history;

macro_rules! ids {
    ($($id:ident),*) => {$(
        #[derive(Clone,PartialEq,Eq,Hash,Ord,PartialOrd,Serialize,Deserialize)]
        #[serde(transparent)]
        pub struct $id(pub String);
        impl From<&str> for $id { fn from(v:&str)->Self{Self(v.into())} }
        impl std::fmt::Debug for $id {
            fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str(stringify!($id))}
        }
        impl $id {
            pub fn validate(&self)->Result<()> {
                if self.0.trim().is_empty() || self.0.contains('\0') {Err(Error::InvalidId)} else {Ok(())}
            }
        }
    )*}
}
ids!(
    RunId,
    CallId,
    MessageId,
    TaskId,
    TaskGroupId,
    JoinId,
    ChildSessionId,
    RequestId
);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replay {
    pub provider: String,
    pub version: u16,
    pub bytes: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Media {
    pub name: String,
    pub mime: String,
    pub uri: String,
    pub bytes: Vec<u8>,
    pub processing: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub id: CallId,
    pub name: String,
    /// The UTF-8 JSON text, not a number-coercing generic JSON tree.
    pub arguments: String,
}

impl Call {
    pub fn validate(&self) -> Result<()> {
        self.id.validate()?;
        if self.name.trim().is_empty() {
            return Err(Error::InvalidId);
        }
        serde_json::from_str::<HashMap<String, &serde_json::value::RawValue>>(&self.arguments)
            .map_err(|_| Error::InvalidArguments)?;
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    pub id: CallId,
    pub name: String,
    pub body: String,
    pub media: Vec<Media>,
    pub aborted: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    Text(String),
    /// Display-only. Provider-owned replay is carried separately.
    Reasoning(String),
    Media(Media),
    Call(Call),
    Result(Output),
    Hosted {
        id: String,
        name: String,
        status: String,
    },
    Private,
    SourceNote(String),
    HistoricalResult(Output),
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Citation {
    /// Unicode scalar offsets in a visible text block, end exclusive.
    #[serde(default)]
    pub start_index: usize,
    pub end_index: usize,
    pub uri: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<Citation>,
    pub content: Content,
    pub replay: Option<Replay>,
}

impl From<Content> for Block {
    fn from(content: Content) -> Self {
        Self {
            citations: vec![],
            content,
            replay: None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub blocks: Vec<Block>,
}

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Message")
            .field("role", &self.role)
            .field("blocks", &self.blocks.len())
            .finish()
    }
}

impl Message {
    pub fn validate(&self) -> Result<()> {
        for b in &self.blocks {
            if let Some(r) = &b.replay {
                if r.version != 1 {
                    return Err(Error::Version);
                }
                if r.provider.trim().is_empty() {
                    return Err(Error::InvalidId);
                }
            }
            match &b.content {
                Content::Call(c) if self.role == Role::Assistant => c.validate()?,
                Content::Call(_) => return Err(Error::Malformed),
                Content::Result(o) | Content::HistoricalResult(o) => o.id.validate()?,
                Content::Private if b.replay.is_none() => return Err(Error::Malformed),
                _ => (),
            }
        }
        Ok(())
    }

    pub fn for_ui(&self) -> Self {
        let mut copy = self.clone();
        copy.blocks.retain_mut(|b| {
            b.replay = None;
            !matches!(b.content, Content::Private)
        });
        copy
    }

    pub fn for_model(&self, provider: &str) -> Result<Self> {
        self.validate()?;
        let mut copy = self.clone();
        copy.filter_for_model(provider);
        Ok(copy)
    }

    fn filter_for_model(&mut self, provider: &str) {
        self.blocks.retain_mut(|b| {
            b.citations.clear();
            if b.replay.as_ref().is_some_and(|r| r.provider != provider) {
                b.replay = None
            }
            if matches!(b.content, Content::Reasoning(_)) {
                // Never use display text to reconstruct provider reasoning.
                b.content = Content::Private;
            }
            b.replay.is_some() || !matches!(b.content, Content::Private)
        });
    }
}

/// Missing and null arguments denote an empty input. Preserve malformed
/// non-null values so each adapter can enforce its own signature checks.
pub fn args_or_empty(args: Option<&serde_json::Value>) -> serde_json::Value {
    args.filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayPolicy {
    Standard,
    RequireSignedCalls,
}

impl ReplayPolicy {
    pub fn for_signed_calls(required: bool) -> Self {
        if required {
            Self::RequireSignedCalls
        } else {
            Self::Standard
        }
    }
}

/// Retain the original public entry point for existing users of the library.
pub fn replay(history: &[Message], provider: &str, signed: bool) -> Result<Vec<Message>> {
    replay_with_policy(history, provider, ReplayPolicy::for_signed_calls(signed))
}

/// Align synchronous tool batches without changing valid multi-message
/// boundaries. A later call may reuse a closed ID. If calls need signatures,
/// an orphaned response becomes labelled data instead of an invented call.
pub fn replay_with_policy(
    history: &[Message],
    provider: &str,
    policy: ReplayPolicy,
) -> Result<Vec<Message>> {
    replay_owned(history.to_vec(), provider, policy)
}

/// Filter a temporary projection in place. The journal still owns pristine
/// messages, including citations and replay blocks for other connections.
pub fn replay_owned(
    mut view: Vec<Message>,
    provider: &str,
    policy: ReplayPolicy,
) -> Result<Vec<Message>> {
    let signed = policy == ReplayPolicy::RequireSignedCalls;
    for message in &mut view {
        message.validate()?;
        message.filter_for_model(provider);
    }
    use history::{Kind, Receipt, Token};
    let mut tokens = Vec::new();
    for (message, m) in view.iter().enumerate() {
        for (part, b) in m.blocks.iter().enumerate() {
            let (id, name, kind) = match &b.content {
                Content::Call(c) => (&c.id.0, &c.name, Kind::Call),
                Content::Result(o) => (&o.id.0, &o.name, Kind::Result { aborted: o.aborted }),
                _ => continue,
            };
            tokens.push(Token {
                message,
                part,
                width: m.blocks.len(),
                id,
                name,
                kind,
            });
        }
    }
    let edits = history::align(&tokens, signed);
    if edits.iter().all(|edit| *edit == history::Edit::default()) {
        // Redacting the last private block may leave an empty message.
        view.retain(|m| !m.blocks.is_empty());
        return Ok(view);
    }
    let mut removed = std::collections::HashSet::new();
    let mut before = vec![Vec::new(); view.len()];
    let mut after = vec![Vec::new(); view.len()];
    for (token, edit) in tokens.iter().zip(edits) {
        let i = token.message;
        let pos = token.part;
        if edit.remove {
            removed.insert((i, pos));
        }
        if edit.recover {
            let Content::Result(o) = &view[i].blocks[pos].content else {
                return Err(Error::Malformed);
            };
            let block = if signed {
                Content::HistoricalResult(o.clone())
            } else {
                Content::Call(Call {
                    id: o.id.clone(),
                    name: o.name.clone(),
                    arguments: "{}".into(),
                })
            };
            before[i].push(block.into());
        }
        if let Some(receipt) = edit.append {
            let Content::Call(c) = &view[i].blocks[pos].content else {
                return Err(Error::Malformed);
            };
            let block = match receipt {
                Receipt::From(source) => {
                    let origin = &tokens[source];
                    let mut copy = view[origin.message].blocks[origin.part].clone();
                    if let Content::Result(o) = &mut copy.content {
                        o.name.clone_from(&c.name)
                    }
                    copy
                }
                Receipt::Missing => Content::Result(Output {
                    id: c.id.clone(), name: c.name.clone(),
                    body: r#"{"error":"aborted: tool call has no recorded result (interrupted turn or expired confirmation)"}"#.into(),
                    media: vec![], aborted: true
                }).into(),
            };
            after[i].push(block);
        }
    }
    let mut out = Vec::new();
    for (i, mut m) in view.into_iter().enumerate() {
        if !before[i].is_empty() {
            out.push(Message {
                role: if signed { Role::User } else { Role::Assistant },
                blocks: std::mem::take(&mut before[i]),
            })
        }
        m.blocks = m
            .blocks
            .into_iter()
            .enumerate()
            .filter_map(|(j, b)| (!removed.contains(&(i, j))).then_some(b))
            .collect();
        if !m.blocks.is_empty() {
            out.push(m)
        }
        if !after[i].is_empty() {
            out.push(Message {
                role: Role::Tool,
                blocks: std::mem::take(&mut after[i]),
            })
        }
    }
    Ok(out)
}
