//! The stored question and the client view share the same normalized IDs.
use crate::{Error, Result, message::Call};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Deserialize, Serialize)]
pub struct Choice {
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}
#[derive(Clone, Deserialize, Serialize)]
pub struct Question {
    #[serde(default)]
    pub id: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub header: String,
    #[serde(
        default,
        deserialize_with = "nullable_options",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub options: Vec<Choice>,
    #[serde(
        default,
        rename = "multiSelect",
        alias = "multi_select",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub multi_select: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub placeholder: String,
}
fn nullable_options<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<Choice>, D::Error> {
    Ok(Option::<Vec<Choice>>::deserialize(d)?.unwrap_or_default())
}
pub fn questions(call: &Call) -> Result<Vec<Question>> {
    #[derive(Deserialize)]
    struct Input {
        questions: Vec<Question>,
    }
    if call.name != "ask_user" {
        return Err(Error::Input);
    }
    let Input { mut questions } =
        serde_json::from_str(&call.arguments).map_err(|_| Error::Input)?;
    if !(1..=4).contains(&questions.len()) {
        return Err(Error::Input);
    }
    let clip = |value: &str, limit| value.trim().chars().take(limit).collect::<String>();
    let mut ids = HashSet::new();
    for (i, q) in questions.iter_mut().enumerate() {
        q.question = q.question.trim().to_owned();
        if q.question.is_empty() || q.question.chars().count() > 2000 || q.options.len() > 8 {
            return Err(Error::Input);
        }
        q.id = q.id.trim().to_owned();
        if q.id.is_empty() {
            q.id = format!("q{}", i + 1);
        }
        while !ids.insert(q.id.clone()) {
            q.id.push_str(&format!("_{}", i + 1));
        }
        q.header = clip(&q.header, 60);
        q.placeholder = clip(&q.placeholder, 200);
        let mut labels = HashSet::new();
        q.options.retain_mut(|choice| {
            choice.label = clip(&choice.label, 200);
            choice.description = clip(&choice.description, 500);
            !choice.label.is_empty() && labels.insert(choice.label.to_lowercase())
        });
        q.multi_select &= !q.options.is_empty();
    }
    Ok(questions)
}
