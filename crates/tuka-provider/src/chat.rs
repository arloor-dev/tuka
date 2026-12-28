use super::{Config, Thinking, wire};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tuka_runtime::{
    Error, Generation, Preview, Purpose, Request, Result, Stream, Usage,
    message::{Content, Role},
};

pub fn encode(cfg: &Config, req: &Request<'_>) -> Result<Value> {
    if !req.prefix.hosted.is_empty() {
        return Err(Error::Unsupported);
    }
    let mut messages = vec![];
    let system = req.prefix.instruction.concat();
    if !system.is_empty() {
        messages.push(json!({"role":"system","content":system}));
    }
    for msg in req.messages() {
        let mut content = String::new();
        let mut thinking = String::new();
        let mut calls = vec![];
        let mut parts = vec![];
        for block in &msg.blocks {
            match &block.content {
                Content::Text(t)|Content::SourceNote(t)=>content.push_str(t),
                Content::Media(m) if m.mime.starts_with("image/") && msg.role==Role::User=>{
                    if !content.is_empty() {parts.push(json!({"type":"text","text":std::mem::take(&mut content)}));}
                    parts.push(json!({"type":"image_url","image_url":{"url":wire::data_url(m)?}}));
                }
                Content::Media(_)=>return Err(Error::Unsupported),
                Content::Call(c)=>calls.push(json!({"id":c.id.0,"type":"function","function":{"name":c.name,"arguments":c.arguments}})),
                Content::Result(r)=>{
                    if !r.media.is_empty() {return Err(Error::Unsupported)}
                    messages.push(json!({"role":"tool","tool_call_id":r.id.0,"name":r.name,"content":r.body}));
                }
                Content::Private=>{
                    if let Some(r)=&block.replay {
                        let v=wire::raw(r)?;
                        thinking.push_str(wire::as_str(&v,"reasoning_content")?);
                    }
                }
                Content::Reasoning(_)|Content::Hosted{..}=>(),
                Content::HistoricalResult(_)=>return Err(Error::Protocol),
            }
        }
        if content.is_empty() && calls.is_empty() && thinking.is_empty() && parts.is_empty() {
            continue;
        }
        let mut value = json!({"role":msg.role});
        if !parts.is_empty() {
            if !content.is_empty() {
                parts.push(json!({"type":"text","text":content}));
            }
            value["content"] = Value::Array(parts);
        } else if !content.is_empty() {
            value["content"] = Value::String(content);
        }
        if !thinking.is_empty() {
            value["reasoning_content"] = Value::String(thinking);
        }
        if !calls.is_empty() {
            value["tool_calls"] = Value::Array(calls);
        }
        messages.push(value);
    }
    let mut body = json!({"model":cfg.model,"messages":messages,"stream":true,"stream_options":{"include_usage":true}});
    if !req.prefix.tools.is_empty() {
        body["tools"] = Value::Array(
            req.prefix
                .tools
                .iter()
                .map(|d| json!({"type":"function","function":d}))
                .collect(),
        );
        body["parallel_tool_calls"] = json!(true);
        if req.purpose == Purpose::Summarize {
            body["tool_choice"] = json!("none");
        }
    }
    if let Some(n) = req.max_output_tokens {
        body["max_tokens"] = json!(n);
    }
    if cfg.thinking != Thinking::Auto {
        body["thinking"] = json!({"type":cfg.thinking.name()});
    }
    Ok(body)
}

#[derive(Default)]
struct Fragment {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
pub struct Decoder {
    text: String,
    reasoning: String,
    calls: BTreeMap<usize, Fragment>,
    usage: Usage,
    end: Option<String>,
}

impl Decoder {
    pub fn event(&mut self, data: Value, preview: &mut Stream<'_>) -> Result<bool> {
        if let Some(usage) = data.get("usage").filter(|v| v.is_object()) {
            self.usage = wire::usage(usage)
        }
        let Some(choices) = data.get("choices").and_then(Value::as_array) else {
            return if data["usage"].is_object() {
                Ok(false)
            } else {
                Err(Error::Protocol)
            };
        };
        for choice in choices {
            if choice["index"].as_u64().unwrap_or(0) != 0 {
                continue;
            }
            if self.end.is_some() {
                return Err(Error::Protocol);
            }
            let delta = choice
                .get("delta")
                .or_else(|| choice.get("message"))
                .unwrap_or(&Value::Null);
            if let Some(text) = delta["content"].as_str().filter(|s| !s.is_empty()) {
                self.text.push_str(text);
                preview(Preview::Text(text.into()))?;
            }
            if let Some(text) = delta["reasoning_content"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                self.reasoning.push_str(text);
                preview(Preview::Reasoning(text.into()))?;
            }
            if let Some(calls) = delta["tool_calls"].as_array() {
                for (i, entry) in calls.iter().enumerate() {
                    let index = entry["index"].as_u64().unwrap_or(i as u64);
                    if index > 4095 {
                        return Err(Error::Protocol);
                    }
                    let index = index as usize;
                    let slot = self.calls.entry(index).or_default();
                    if let Some(id) = entry["id"].as_str().filter(|s| !s.is_empty()) {
                        if !slot.id.is_empty() && slot.id != id {
                            return Err(Error::Protocol);
                        }
                        slot.id = id.to_owned();
                    }
                    if entry["type"].as_str().is_some_and(|s| s != "function") {
                        return Err(Error::Unsupported);
                    }
                    let function = &entry["function"];
                    let name = function["name"].as_str().unwrap_or_default();
                    let args = function["arguments"].as_str().unwrap_or_default();
                    slot.name.push_str(name);
                    slot.arguments.push_str(args);
                    preview(Preview::Tool {
                        index,
                        name: name.to_owned(),
                        arguments: args.to_owned(),
                    })?;
                }
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                match reason {
                    "stop" | "tool_calls" => self.end = Some(reason.into()),
                    "length" => return Err(Error::OutputLimit),
                    "content_filter" => return Err(Error::Rejected),
                    _ => return Err(Error::Unsupported),
                }
            }
        }
        Ok(false)
    }
    pub fn finish(self, provider: &str) -> Result<Generation> {
        let end = self.end.ok_or(Error::Truncated)?;
        if end == "tool_calls" && self.calls.is_empty() {
            return Err(Error::Protocol);
        }
        let mut blocks = vec![];
        if !self.reasoning.is_empty() {
            let raw = json!({"reasoning_content":self.reasoning});
            blocks.push(wire::replay(
                provider,
                &raw,
                Content::Reasoning(self.reasoning),
            )?);
        }
        if !self.text.is_empty() {
            blocks.push(Content::Text(self.text).into());
        }
        for (index, (pos, c)) in self.calls.into_iter().enumerate() {
            if index != pos {
                return Err(Error::Protocol);
            }
            let call = wire::call(&c.id, &c.name, c.arguments)?;
            blocks.push(Content::Call(call).into());
        }
        wire::finish(blocks, self.usage)
    }
}
