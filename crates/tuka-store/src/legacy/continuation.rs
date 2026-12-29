//! The tool arguments and the visible answer belong to the public event.
//! A continuation can describe order and provider state, never add a call.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use tuka_runtime::message::{Block, Call, Content, Message, Replay};

pub(super) fn marker(item: &Value, call: &Call) -> Result<Value> {
    if !matches!(
        item["type"].as_str(),
        Some("function_call" | "custom_tool_call")
    ) || item["call_id"] != call.id.0
        || item.get("name").is_some_and(|v| v != &call.name)
    {
        return Err(Error::Conflict);
    }
    let mut out = json!({"type":"function_call","call_id":call.id.0});
    for field in ["thought_signature", "thoughtSignature"] {
        if let Some(v) = item[field].as_str().filter(|s| !s.is_empty()) {
            out[field] = json!(v)
        }
    }
    if let Some(v) = item
        .pointer("/extra_content/google/thought_signature")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out["extra_content"] = json!({"google":{"thought_signature":v}});
    }
    Ok(out)
}

pub(super) fn project_results(message: &mut Message) -> Result<()> {
    for block in &mut message.blocks {
        let Content::Result(out) = &mut block.content else {
            continue;
        };
        if !matches!(
            out.name.as_str(),
            "browser_agent" | "computer_agent" | "coding_agent"
        ) {
            continue;
        }
        let mut result: Value = serde_json::from_str(&out.body).map_err(|_| Error::Protocol)?;
        if !result["task_id"].is_null()
            && ((result["background"] == true && result["completed"] == false)
                || result["notification"] == "automatic")
        {
            continue;
        }
        let fields = result.as_object_mut().ok_or(Error::Protocol)?;
        for key in [
            "steps",
            "step",
            "action",
            "step_records",
            "verification",
            "usage",
            "compaction",
            "run_id",
            "subagent_app_name",
            "subagent_session_id",
            "model",
            "trace_path",
            "profile",
            "mode",
            "browser",
            "platform",
            "file_checks",
            "inspection",
        ] {
            fields.remove(key);
        }
        if fields.get("partial").is_some_and(|v| v == false) {
            fields.remove("partial");
        }
        if fields
            .get("stop_reason")
            .is_some_and(|v| v == "" || v == "completed")
        {
            fields.remove("stop_reason");
        }
        for key in ["blockers", "changed_files"] {
            if !fields
                .get(key)
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|s| s.as_str().is_some_and(|v| !v.is_empty())))
            {
                fields.remove(key);
            }
        }
        if let Some(paths) = fields.remove("screenshots") {
            let details = fields.remove("screenshot_details").unwrap_or_default();
            let paths = paths
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>();
            if !paths.is_empty() {
                let by_path: HashMap<_, _> = details
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| Some((v["path"].as_str()?, v)))
                    .collect();
                fields.insert(
                    "screenshot_details".into(),
                    Value::Array(
                        paths
                            .iter()
                            .map(|p| {
                                by_path
                                    .get(p)
                                    .map(|v| (*v).clone())
                                    .unwrap_or_else(|| json!({"path":p}))
                            })
                            .collect(),
                    ),
                );
            }
        }
        if let Some(Value::Array(mut selected)) = fields.remove("selected_screenshots") {
            let captured = fields
                .get("screenshot_details")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v["path"].as_str())
                .collect::<HashSet<_>>();
            selected.retain(|v| {
                v.as_str().is_some_and(|path| {
                    let p = Path::new(path);
                    captured.contains(path)
                        && p.is_absolute()
                        && p.components().collect::<std::path::PathBuf>().as_os_str()
                            == p.as_os_str()
                        && !p
                            .components()
                            .any(|part| part == std::path::Component::ParentDir)
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("shot-") || n.starts_with("crop-"))
                        && p.extension().and_then(|n| n.to_str()).is_some_and(|ext| {
                            matches!(
                                ext.to_ascii_lowercase().as_str(),
                                "jpg" | "jpeg" | "png" | "webp" | "gif"
                            )
                        })
                })
            });
            if !selected.is_empty() {
                fields.insert("selected_screenshots".into(), Value::Array(selected));
            }
        }
        out.body = result.to_string();
    }
    Ok(())
}

#[derive(Deserialize, Serialize, PartialEq)]
struct Source {
    url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    summary: String,
}
#[derive(Deserialize, PartialEq)]
struct Envelope {
    version: u16,
    provider: String,
    #[serde(default)]
    items: Vec<Value>,
    #[serde(default)]
    sources: Vec<Source>,
}

pub(super) fn restore(content: &Value, binding: &Binding<'_>, message: &mut Message) -> Result<()> {
    const PREFIX: &[u8] = b"tuke-provider-continuation-v1:";
    let mut envelope = None;
    for part in content["parts"].as_array().ok_or(Error::Protocol)? {
        let Some(raw) = part["thoughtSignature"].as_str() else {
            continue;
        };
        if raw.len() > 32 << 20 {
            return Err(Error::Protocol);
        }
        let blob = STANDARD.decode(raw).map_err(|_| Error::Protocol)?;
        let Some(payload) = blob.strip_prefix(PREFIX) else {
            continue;
        };
        let value: Envelope = serde_json::from_slice(payload).map_err(|_| Error::Protocol)?;
        if value.version != 1 || value.items.is_empty() && value.sources.is_empty() {
            return Err(Error::Protocol);
        }
        if value.provider != binding.backend || envelope.as_ref().is_some_and(|v| v != &value) {
            return Err(Error::Conflict);
        }
        envelope = Some(value);
    }
    let Some(env) = envelope else { return Ok(()) };
    if !env.items.is_empty() {
        message.blocks = ordered(message, binding, env.items)?;
    }
    if !env.sources.is_empty() {
        let encoded = serde_json::to_string(&env.sources)
            .map_err(|_| Error::Protocol)?
            .replace('&', "\\u0026")
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        message.blocks.push(
            Content::SourceNote(format!("{}{encoded}", tuka_runtime::SEARCH_SOURCES_PREFIX)).into(),
        );
    }
    message.validate()?;
    Ok(())
}

fn ordered(message: &Message, binding: &Binding<'_>, items: Vec<Value>) -> Result<Vec<Block>> {
    let mut calls = HashMap::new();
    let mut text = String::new();
    for b in &message.blocks {
        match &b.content {
            Content::Call(c) => {
                if calls.insert(c.id.0.as_str(), c).is_some() {
                    return Err(Error::Conflict);
                }
            }
            Content::Text(t) => text.push_str(t),
            Content::Reasoning(_) => (),
            _ => return Err(Error::Unsupported),
        }
    }
    let mut visible = String::new();
    let mut blocks = vec![];
    for mut raw in items {
        let content = if binding.route.signed_parts {
            if raw["kind"] != "gemini_part_v1" || !raw["part"].is_object() {
                return Err(Error::Protocol);
            }
            raw = raw["part"].take();
            if let Some(f) = raw.get("functionCall") {
                let Some(call) = calls.remove(f["id"].as_str().ok_or(Error::Protocol)?) else {
                    return Err(Error::Conflict);
                };
                if f["name"] != call.name
                    || tuka_runtime::gemini_args(f)
                        != serde_json::from_str::<Value>(&call.arguments)
                            .map_err(|_| Error::Protocol)?
                {
                    return Err(Error::Conflict);
                }
                Content::Call(call.clone())
            } else if raw["thought"] != true
                && let Some(t) = raw["text"].as_str()
            {
                visible.push_str(t);
                Content::Text(t.into())
            } else if raw.get("functionResponse").is_some()
                || raw.get("fileData").is_some()
                || raw.get("inlineData").is_some()
            {
                return Err(Error::Unsupported);
            } else {
                Content::Private
            }
        } else {
            match raw["type"].as_str() {
                Some("function_call" | "custom_tool_call")
                    if raw["type"] == "function_call" || raw["name"] == "apply_patch" =>
                {
                    let id = raw["call_id"].as_str().ok_or(Error::Protocol)?;
                    let Some(call) = calls.remove(id) else {
                        return Err(Error::Conflict);
                    };
                    raw = marker(&raw, call)?;
                    raw["name"] = json!(call.name);
                    Content::Call(call.clone())
                }
                Some("message") if raw["role"] == "assistant" => {
                    let mut answer = String::new();
                    for part in raw["content"].as_array().ok_or(Error::Protocol)? {
                        if part["type"] != "output_text" {
                            return Err(Error::Unsupported);
                        }
                        answer.push_str(part["text"].as_str().ok_or(Error::Protocol)?);
                    }
                    visible.push_str(&answer);
                    Content::Text(answer)
                }
                Some("reasoning") => Content::Private,
                Some(
                    name @ ("web_search_call"
                    | "x_search_call"
                    | "code_interpreter_call"
                    | "custom_tool_call"),
                ) => Content::Hosted {
                    name: raw["name"].as_str().unwrap_or(name).to_owned(),
                    id: raw["id"].as_str().ok_or(Error::Protocol)?.into(),
                    status: raw["status"].as_str().unwrap_or("completed").into(),
                },
                None if raw["reasoning_content"].is_string() => Content::Private,
                _ => return Err(Error::Unsupported),
            }
        };
        blocks.push(Block {
            citations: vec![],
            content,
            replay: Some(Replay {
                provider: binding.route.provider.clone(),
                version: 1,
                bytes: serde_json::to_vec(&raw).map_err(|_| Error::Protocol)?,
            }),
        });
    }
    if !visible.is_empty() && visible != text {
        return Err(Error::Conflict);
    }
    for block in &message.blocks {
        if matches!(&block.content,Content::Text(_) if visible.is_empty())
            || matches!(&block.content,Content::Call(call) if calls.contains_key(call.id.0.as_str()))
        {
            blocks.push(block.clone())
        }
    }
    Ok(blocks)
}
