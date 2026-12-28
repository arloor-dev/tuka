//! Stateless Responses request projection. Model-facing items retain their
//! original positions. Hosted calls never enter the local tool registry.
mod decoder;
pub(crate) mod sources;
pub use decoder::Decoder;

use crate::{Config, Profile, Thinking, wire};
use serde_json::{Value, json};
use std::collections::HashSet;
use tuka_runtime::{
    Error, Purpose, Request, Result,
    message::{Block, Call, Content, Media, Output, Role},
};

const PATCH_DESCRIPTION: &str = "The `apply_patch` tool can be used to edit files. This is a FREEFORM tool, so do not wrap the patch in JSON.";
const GRAMMAR: &str = include_str!("../../assets/apply_patch.lark");

fn media(m: &Media) -> Result<Value> {
    let url = wire::data_url(m)?;
    if m.mime.starts_with("image/") {
        Ok(json!({"type":"input_image","image_url":url,"detail":"high"}))
    } else if !m.bytes.is_empty() {
        Ok(json!({"type":"input_file","filename":m.name,"file_data":url}))
    } else {
        Ok(json!({"type":"input_file","file_url":url}))
    }
}

fn result_item(output: &Output, patch: bool) -> Result<Value> {
    if patch {
        if !output.media.is_empty() {
            return Err(Error::Unsupported);
        }
        let receipt: Value = serde_json::from_str(&output.body).unwrap_or(Value::Null);
        let text = ["error", "message"]
            .into_iter()
            .find_map(|k| receipt[k].as_str().filter(|s| !s.is_empty()))
            .unwrap_or(&output.body);
        return Ok(json!({"type":"custom_tool_call_output","call_id":output.id.0,"output":text}));
    }
    let value = if output.media.is_empty() {
        Value::String(output.body.clone())
    } else {
        let mut parts = vec![json!({"type":"input_text","text":output.body})];
        for file in &output.media {
            let mut item = media(file)?;
            if let Some(v) = item.as_object_mut() {
                v.remove("detail");
            }
            parts.push(item);
        }
        Value::Array(parts)
    };
    Ok(json!({"type":"function_call_output","call_id":output.id.0,"output":value}))
}

fn call_item(
    profile: Profile,
    block: &Block,
    call: &Call,
    patches: &mut HashSet<String>,
) -> Result<Value> {
    if profile.codex() && call.name == "apply_patch" {
        let args: Value = serde_json::from_str(&call.arguments).map_err(|_| Error::Protocol)?;
        if let Some(text) = args["patch"].as_str() {
            patches.insert(call.id.0.clone());
            return Ok(
                json!({"type":"custom_tool_call","call_id":call.id.0,"name":call.name,"input":text}),
            );
        }
    }
    patches.remove(&call.id.0);
    let mut item = json!({"type":"function_call","call_id":call.id.0,"name":call.name,"arguments":call.arguments});
    if matches!(profile, Profile::Compatible | Profile::OpenCode)
        && let Some(r) = &block.replay
    {
        let v = wire::raw(r)?;
        if v["call_id"] != call.id.0 || v["name"] != call.name {
            return Err(Error::Conflict);
        }
        for field in ["thought_signature", "thoughtSignature"] {
            if v[field].is_string() {
                item[field] = v[field].clone();
            }
        }
        if let Some(signature) = v
            .pointer("/extra_content/google/thought_signature")
            .and_then(Value::as_str)
        {
            item["extra_content"] = json!({"google":{"thought_signature":signature}});
        }
    }
    Ok(item)
}

fn input(profile: Profile, req: &Request<'_>) -> Result<Vec<Value>> {
    let system = if matches!(profile, Profile::Oauth | Profile::Compatible) {
        "developer"
    } else {
        "system"
    };
    let mut items = vec![];
    let mut patches = HashSet::new();
    let instruction = req.prefix.instruction.concat();
    if !instruction.is_empty() {
        items.push(json!({"type":"message","role":system,"content":[{"type":"input_text","text":instruction}]}));
    }
    let mut notes = vec![];
    for message in req.messages() {
        if message.role != Role::Tool {
            items.append(&mut notes);
        }
        let mut parts = vec![];
        for block in &message.blocks {
            match &block.content {
                Content::Text(text) if matches!(message.role, Role::System | Role::User) => {
                    parts.push(json!({"type":"input_text","text":text}));
                }
                Content::Media(m) if message.role == Role::User => parts.push(media(m)?),
                Content::Text(text) | Content::SourceNote(text) => {
                    let mut item = json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":text,"annotations":[]}],"status":"completed"});
                    if let Some(r) = &block.replay {
                        let raw = wire::raw(r)?;
                        if raw["type"] != "message" || raw["role"] != "assistant" {
                            return Err(Error::Protocol);
                        }
                        item = raw;
                    }
                    if matches!(block.content, Content::SourceNote(_)) {
                        notes.push(item);
                    } else {
                        items.push(item);
                    }
                }
                Content::Call(c) => items.push(call_item(profile, block, c, &mut patches)?),
                Content::Result(o) => items.push(result_item(o, patches.remove(&o.id.0))?),
                Content::Private | Content::Hosted { .. } => {
                    if let Some(r) = &block.replay {
                        let mut raw = wire::raw(r)?;
                        match raw["type"].as_str() {
                            Some("reasoning") => {
                                if matches!(
                                    profile,
                                    Profile::Grok | Profile::Compatible | Profile::OpenCode
                                ) {
                                    raw.as_object_mut().ok_or(Error::Protocol)?.remove("status");
                                }
                            }
                            Some("web_search_call") => (),
                            Some(
                                "x_search_call" | "code_interpreter_call" | "custom_tool_call",
                            ) if profile == Profile::Grok => (),
                            _ => return Err(Error::Protocol),
                        }
                        items.push(raw);
                    }
                }
                Content::Reasoning(_) => (),
                _ => return Err(Error::Unsupported),
            }
        }
        if !parts.is_empty() {
            items.push(json!({"type":"message","role":if message.role==Role::System{system}else{"user"},"content":parts}));
        }
    }
    items.append(&mut notes);
    Ok(items)
}

pub fn encode(cfg: &Config, req: &Request<'_>) -> Result<Value> {
    use Profile::*;
    let profile = cfg.profile;
    let mut body = json!({"model":cfg.model,"stream":true,"input":input(profile,req)?});
    if !matches!(profile, Deepseek | Grok) {
        body["store"] = json!(false);
    }
    if !req.cache_key.is_empty() && !matches!(profile, Deepseek | OpenCode) {
        body["prompt_cache_key"] = json!(req.cache_key);
    }
    if let Some(n) = req.max_output_tokens
        && profile != Oauth
    {
        body["max_output_tokens"] = json!(n);
    }
    let mut tools = vec![];
    let mut include = vec![];
    if cfg.preserve_reasoning && profile != Deepseek {
        include.push("reasoning.encrypted_content");
    }
    if profile == Compatible {
        crate::validate_hosted(&req.prefix.hosted)?;
    }
    for t in &req.prefix.hosted {
        match t["type"].as_str() {
            Some("web_search") if profile != OpenCode => {
                if matches!(profile, Responses | Oauth) {
                    include.push("web_search_call.action.sources");
                }
            }
            Some("x_search" | "code_interpreter") if profile == Grok => (),
            Some(_) if profile == Compatible => (),
            _ => return Err(Error::Unsupported),
        }
        tools.push(t.clone());
    }
    for tool in &req.prefix.tools {
        if tool.name == "apply_patch" && profile == Oauth {
            tools.push(json!({"type":"custom","name":tool.name,"description":PATCH_DESCRIPTION,
                "format":{"type":"grammar","syntax":"lark","definition":GRAMMAR.replace("\r\n","\n")}}));
        } else {
            if tool.name == "apply_patch" && profile == Responses {
                return Err(Error::Config);
            }
            tools.push(
                json!({"type":"function","name":tool.name,"description":tool.description,
                "parameters":tool.parameters,"strict":tool.strict}),
            );
        }
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
        if profile != Compatible {
            body["parallel_tool_calls"] = json!(true);
        }
        if req.purpose == Purpose::Summarize {
            body["tool_choice"] = json!("none");
        }
    }
    if !include.is_empty() {
        body["include"] = json!(include);
    }
    let effort = match (profile, cfg.thinking) {
        (_, Thinking::Auto) => None,
        (Grok, Thinking::Off) if !cfg.model.starts_with("grok-4.3") => None,
        (Grok, Thinking::Minimal | Thinking::Max) | (Deepseek, Thinking::Minimal) => {
            return Err(Error::Unsupported);
        }
        (Deepseek, Thinking::Medium) => Some("high"),
        (Deepseek, Thinking::Xhigh) => Some("max"),
        (_, level) => Some(level.name()),
    };
    if let Some(effort) = effort {
        body["reasoning"] = json!({"effort":effort});
        if cfg.summary && profile != Deepseek && effort != "none" {
            body["reasoning"]["summary"] = json!(if profile == Grok { "concise" } else { "auto" });
        }
    }
    Ok(body)
}
