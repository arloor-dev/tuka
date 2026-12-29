//! The caller owns the interaction channel. Nothing waits while holding a
//! model stream, a tool permit, or the session's storage transaction.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use tuka_runtime::{
    Access, DispatchClass, Error, Outcome, Registry, Result, Tool, ToolContext, ToolResult,
    async_trait,
    message::{Call, Output},
};

pub use tuka_runtime::question::{Choice, Question, questions};
#[derive(Default, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Answer {
    pub question_id: String,
    pub selected: Vec<String>,
    pub custom_text: String,
}
#[derive(Default, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Resolution {
    pub status: String,
    pub answers: Vec<Answer>,
    pub reason: String,
}

/// Build the model receipt from the original call, never from a question
/// supplied by the client. Only the normalized answer crosses the boundary.
pub fn resolve(call: &Call, reply: Resolution) -> Result<Output> {
    let questions = questions(call)?;
    let mut result;
    let mut reason = reply.reason.trim();
    match reply.status.trim().to_lowercase().as_str() {
        "dismissed" => {
            if reason.is_empty() {
                reason = "user skipped answering and asked the agent to decide or proceed";
            }
            result = json!({"status":"dismissed"});
        }
        "answered" | "" => {
            let mut answers = HashMap::new();
            for item in reply.answers {
                let id = item.question_id.trim();
                let q = if id.is_empty() && questions.len() == 1 {
                    &questions[0]
                } else {
                    questions.iter().find(|q| q.id == id).ok_or(Error::Input)?
                };
                let mut selected = vec![];
                for choice in item.selected {
                    let choice = choice.trim().to_owned();
                    if !choice.is_empty() && !selected.contains(&choice) {
                        selected.push(choice);
                        if !q.multi_select {
                            break;
                        }
                    }
                }
                let text = item.custom_text.trim();
                if text.is_empty() && selected.is_empty() {
                    continue;
                }
                let mut answer = json!({"question_id":q.id,"question":q.question});
                if !text.is_empty() {
                    answer["custom_text"] = Value::String(text.to_owned());
                }
                if !selected.is_empty() {
                    answer["selected"] = json!(selected);
                }
                answers.insert(&q.id, answer);
            }
            if answers.is_empty() {
                return Err(Error::Input);
            }
            let ordered: Vec<_> = questions
                .iter()
                .filter_map(|q| answers.remove(&q.id))
                .collect();
            result = json!({"status":"answered","answers":ordered});
        }
        _ => return Err(Error::Input),
    }
    if !reason.is_empty() {
        result["note"] = json!(reason);
    }
    Ok(Output {
        id: call.id.clone(),
        name: call.name.clone(),
        body: result.to_string(),
        media: vec![],
        aborted: false,
    })
}

pub struct AskUser {
    pub interactive: bool,
}
impl AskUser {
    pub fn register(self, registry: &mut Registry) -> Result<()> {
        registry.register_with_dispatch(
            crate::declaration("ask_user")?,
            Access::Interactive,
            DispatchClass::InteractiveFirst,
            Arc::new(self),
        )
    }
}
#[async_trait]
impl Tool for AskUser {
    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        if questions(ctx.call).is_err() {
            return ToolResult::error("invalid questions");
        }
        if !self.interactive || ctx.run.origin.non_interactive {
            return ToolResult::json(json!({"status":"unavailable"}));
        }
        ToolResult {
            outcome: Outcome::Question,
            ..ToolResult::json(json!({"status":"waiting_for_user"}))
        }
    }
}
