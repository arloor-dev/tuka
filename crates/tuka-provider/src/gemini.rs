use crate::responses::sources::Sources;
use crate::{Config, Profile, Thinking, wire};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tuka_runtime::{
    Error, Generation, Preview, Purpose, Request, Result, Stream, Usage,
    message::{Content, Media, Output, Role},
};

fn attachment(m: &Media) -> Result<Value> {
    if m.mime.is_empty() {
        return Err(Error::Input);
    }
    if !m.bytes.is_empty() {
        Ok(json!({"inlineData":{"mimeType":m.mime,"data":STANDARD.encode(&m.bytes)}}))
    } else {
        let uri = reqwest::Url::parse(&m.uri).map_err(|_| Error::Input)?;
        if !matches!(uri.scheme(), "https" | "gs")
            || !uri.username().is_empty()
            || uri.password().is_some()
        {
            return Err(Error::Unsupported);
        }
        Ok(json!({"fileData":{"mimeType":m.mime,"fileUri":m.uri}}))
    }
}
fn receipt(o: &Output) -> Result<Value> {
    let value: Value = serde_json::from_str(&o.body).map_err(|_| Error::Protocol)?;
    let payload = if value.is_object() {
        value
    } else {
        json!({"result":value})
    };
    Ok(json!({"id":o.id.0,"name":o.name,"response":payload}))
}

pub fn encode(cfg: &Config, req: &Request<'_>, estimate: bool) -> Result<Value> {
    let mut contents = vec![];
    let mut system = req.prefix.instruction.concat();
    for msg in req.messages() {
        let mut parts = vec![];
        for block in &msg.blocks {
            if msg.role == Role::System {
                if let Content::Text(t) = &block.content {
                    system.push_str(t);
                    continue;
                }
                return Err(Error::Unsupported);
            }
            if msg.role == Role::Assistant
                && let Some(r) = &block.replay
            {
                let part = wire::raw(r)?;
                if cfg.profile == Profile::Vertex
                    && (part["toolCall"].is_object() || part["toolResponse"].is_object())
                {
                    continue;
                }
                if let Content::Call(call) = &block.content {
                    let native = &part["functionCall"];
                    if native["id"] != call.id.0
                        || native["name"] != call.name
                        || serde_json::from_str::<Value>(&call.arguments)
                            .map_err(|_| Error::Protocol)?
                            != tuka_runtime::message::args_or_empty(native.get("args"))
                    {
                        return Err(Error::Conflict);
                    }
                } else if part["functionCall"].is_object() {
                    return Err(Error::Conflict);
                }
                parts.push(part);
                continue;
            }
            match &block.content {
                Content::Text(t) | Content::SourceNote(t) => parts.push(json!({"text":t})),
                Content::Media(m) => parts.push(attachment(m)?),
                Content::Call(c) => {
                    let args: Value =
                        serde_json::from_str(&c.arguments).map_err(|_| Error::Protocol)?;
                    parts.push(json!({"functionCall":{"id":c.id.0,"name":c.name,"args":args}}));
                }
                Content::HistoricalResult(o) => {
                    parts.push(json!({"text":format!("[tool_result] {}",receipt(o)?)}));
                    for m in &o.media {
                        parts.push(attachment(m)?);
                    }
                }
                Content::Result(o) => {
                    let mut result = receipt(o)?;
                    if !o.media.is_empty() {
                        result["parts"] =
                            Value::Array(o.media.iter().map(attachment).collect::<Result<_>>()?);
                    }
                    parts.push(json!({"functionResponse":result}));
                }
                Content::Private | Content::Reasoning(_) | Content::Hosted { .. } => (),
            }
        }
        if !parts.is_empty() {
            contents.push(
                json!({"role":if msg.role==Role::Assistant{"model"}else{"user"},"parts":parts}),
            );
        }
    }
    if contents.is_empty() && !estimate {
        return Err(Error::Input);
    }
    let mut body = json!({"contents":contents});
    if !system.is_empty() {
        body["systemInstruction"] = json!({"parts":[{"text":system}]});
    }
    let mut tools = vec![];
    if !req.prefix.tools.is_empty() {
        let functions=req.prefix.tools.iter().map(|f|json!({"name":f.name,"description":f.description,"parametersJsonSchema":f.parameters})).collect::<Vec<_>>();
        tools.push(json!({"functionDeclarations":functions}));
        if req.purpose == Purpose::Summarize {
            body["toolConfig"] = json!({"functionCallingConfig":{"mode":"NONE"}});
        }
    }
    let model = cfg.model.to_lowercase();
    let old = model.contains("gemini-2.5");
    for host in &req.prefix.hosted {
        if old && !req.prefix.tools.is_empty() {
            continue;
        }
        tools.push(match host["type"].as_str() {
            Some("web_search") => json!({"googleSearch":{}}),
            Some("code_interpreter") => json!({"codeExecution":{}}),
            _ => return Err(Error::Unsupported),
        });
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
    }
    if let Some(n) = req.max_output_tokens {
        body["generationConfig"]["maxOutputTokens"] = json!(n);
    }
    if req.purpose == Purpose::Auxiliary && !model.contains("gemini-4") {
        body["generationConfig"]["temperature"] = json!(0.3);
    }
    if cfg.thinking != Thinking::Auto && !model.contains("gemini-2.0") {
        let active = cfg.thinking != Thinking::Off;
        let mut thinking = json!({"includeThoughts":active});
        if old {
            if active || (model.contains("flash") && req.purpose != Purpose::Auxiliary) {
                thinking["thinkingBudget"] = json!(match cfg.thinking {
                    Thinking::Off => 0,
                    Thinking::Low => 1024,
                    Thinking::Medium => 4096,
                    _ => 16384,
                });
            }
        } else {
            if cfg.thinking == Thinking::Max
                || model.contains("gemini-4") && cfg.thinking == Thinking::Minimal
            {
                return Err(Error::Unsupported);
            }
            thinking["thinkingLevel"] = json!(if active {
                cfg.thinking.name().to_uppercase()
            } else {
                "LOW".into()
            });
        }
        body["generationConfig"]["thinkingConfig"] = thinking;
    }
    Ok(body)
}

#[derive(Default)]
pub struct Decoder {
    parts: Vec<Value>,
    usage: Usage,
    complete: bool,
    response_id: String,
    calls: usize,
    search: bool,
    sources: Sources,
}

fn signed(part: &Value) -> bool {
    part["thoughtSignature"]
        .as_str()
        .is_some_and(|s| !s.is_empty())
}

impl Decoder {
    pub fn event(&mut self, data: Value, preview: &mut Stream<'_>) -> Result<bool> {
        if let Some(id) = data["responseId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if id.len() > 1024
                || id.chars().any(char::is_control)
                || !self.response_id.is_empty() && self.response_id != id
            {
                return Err(Error::Protocol);
            }
            self.response_id = id.to_owned();
        }
        if let Some(v) = data.get("usageMetadata") {
            self.usage = wire::usage(v);
        }
        if data["promptFeedback"]["blockReason"].is_string() {
            return Err(Error::Rejected);
        }
        let Some(candidates) = data["candidates"].as_array() else {
            return if data["usageMetadata"].is_object() {
                Ok(false)
            } else {
                Err(Error::Protocol)
            };
        };
        for candidate in candidates {
            if candidate["index"].as_u64().unwrap_or(0) != 0 {
                continue;
            }
            let grounding = &candidate["groundingMetadata"];
            if grounding["webSearchQueries"]
                .as_array()
                .is_some_and(|q| !q.is_empty())
            {
                self.search = true;
            }
            for part in grounding["groundingChunks"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if let Some(web) = part.get("web") {
                    self.sources
                        .add(&json!({"url":web["uri"],"title":web["title"]}));
                }
            }
            if self.complete {
                // Some transports place final grounding metadata in a
                // separate candidate. No more executable parts are valid.
                if candidate["content"]["parts"]
                    .as_array()
                    .is_some_and(|v| !v.is_empty())
                    || !grounding.is_object()
                    || candidate.get("finishReason").is_some()
                {
                    return Err(Error::Protocol);
                }
                continue;
            }
            for part in candidate["content"]["parts"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let mut part = part.clone();
                let fields = part.as_object_mut().ok_or(Error::Protocol)?;
                fields.remove("partMetadata");
                if let Some(signature) = fields.get("thoughtSignature") {
                    STANDARD
                        .decode(signature.as_str().ok_or(Error::Protocol)?)
                        .map_err(|_| Error::Protocol)?;
                }
                if let Some(call) = part.get_mut("functionCall") {
                    if !call.is_object() {
                        return Err(Error::Protocol);
                    }
                    let call_id = match call.get("id") {
                        None | Some(Value::Null) => "",
                        Some(Value::String(id)) => id.trim(),
                        _ => return Err(Error::Protocol),
                    };
                    // Match the existing deterministic fallback, including
                    // the position of explicit IDs in a parallel batch.
                    let prefix = if self.response_id.is_empty() {
                        "gemini"
                    } else {
                        &self.response_id
                    };
                    call["id"] = if call_id.is_empty() {
                        json!(format!("call_{prefix}_{}", self.calls))
                    } else {
                        json!(call_id)
                    };
                    self.calls += 1;
                    if call["args"].is_null() {
                        call["args"] = json!({});
                    }
                    preview(Preview::Tool {
                        index: self.parts.len(),
                        name: wire::as_str(call, "name")?.into(),
                        arguments: call["args"].to_string(),
                    })?;
                } else if let Some(text) = part["text"].as_str() {
                    let thought = part["thought"] == true;
                    if !text.is_empty() {
                        preview(if thought {
                            Preview::Reasoning(text.into())
                        } else {
                            Preview::Text(text.into())
                        })?;
                    }
                    if !signed(&part) {
                        if text.is_empty() {
                            continue;
                        }
                        if let Some(last) = self.parts.last_mut()
                            && !signed(last)
                            && (last["thought"] == true) == thought
                            && let Some(Value::String(s)) = last.get_mut("text")
                        {
                            s.push_str(text);
                            continue;
                        }
                    }
                }
                self.parts.push(part);
            }
            if let Some(reason) = candidate["finishReason"].as_str() {
                match reason {
                    "STOP" => self.complete = true,
                    "MAX_TOKENS" => return Err(Error::OutputLimit),
                    "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" => {
                        return Err(Error::Protocol);
                    }
                    _ => return Err(Error::Rejected),
                }
            }
        }
        Ok(false)
    }
    pub fn finish(self, provider: &str) -> Result<Generation> {
        if !self.complete {
            return Err(Error::Truncated);
        }
        let mut blocks = vec![];
        if self.search {
            let id = if self.response_id.is_empty() {
                "0"
            } else {
                &self.response_id
            };
            blocks.push(
                Content::Hosted {
                    id: format!("google_search_{id}"),
                    name: "web_search".into(),
                    status: "completed".into(),
                }
                .into(),
            );
        }
        for part in self.parts {
            let content = if let Some(c) = part.get("functionCall") {
                let call = wire::call(
                    wire::as_str(c, "id")?,
                    wire::as_str(c, "name")?,
                    c["args"].to_string(),
                )?;
                Content::Call(call)
            } else if let Some(text) = part["text"].as_str() {
                if text.is_empty() {
                    Content::Private
                } else if part["thought"] == true {
                    Content::Reasoning(text.into())
                } else {
                    Content::Text(text.into())
                }
            } else if let Some(name) = [
                "toolCall",
                "toolResponse",
                "executableCode",
                "codeExecutionResult",
            ]
            .into_iter()
            .find(|k| part[*k].is_object())
            {
                Content::Hosted {
                    id: part[name]["id"].as_str().unwrap_or("").into(),
                    name: name.into(),
                    status: "completed".into(),
                }
            } else if signed(&part) {
                Content::Private
            } else {
                return Err(Error::Unsupported);
            };
            if matches!(content, Content::Reasoning(_)) && !signed(&part) {
                blocks.push(content.into());
            } else {
                blocks.push(wire::replay(provider, &part, content)?);
            }
        }
        if let Some(note) = self.sources.bounded() {
            blocks.push(Content::SourceNote(note).into())
        }
        wire::finish(blocks, self.usage)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Provider, Token};
    use std::sync::Arc;
    use tuka_runtime::{
        Model, Prefix,
        message::{Message, Role},
    };

    #[test]
    fn empty_estimate_and_grounded_call_replay() {
        let p = Provider::new(
            Config::new(
                Profile::Developer,
                "http://127.0.0.1:1",
                "fixture",
                "gemini-3",
            ),
            Arc::new(Token(String::new())),
        )
        .unwrap();
        let prefix = Prefix {
            instruction: vec!["fixture".into()],
            hosted: vec![json!({"type":"web_search"})],
            ..Default::default()
        };
        let mut req = Request {
            route: p.route(),
            prefix: &prefix,
            cache_key: "s",
            history: vec![],
            tail: Default::default(),
            purpose: Purpose::Generate,
            max_output_tokens: None,
        };
        assert!(p.budget(&req).unwrap().unwrap().measured > 0);
        assert_eq!(p.encode(&req), Err(Error::Input));
        let mut d = Decoder::default();
        d.event(
            json!({"responseId":"fixture","candidates":[{"content":{"parts":[
            {"thoughtSignature":"c2ln","functionCall":{"name":"lookup","id":"first"}},
            {"functionCall":{"name":"lookup","args":{"x":1}}}
        ]},"finishReason":"STOP"}]}),
            &mut |_| Ok(()),
        )
        .unwrap();
        d.event(json!({"candidates":[{"groundingMetadata":{"webSearchQueries":["query"],"groundingChunks":[
            {"web":{"uri":"https://example.org/","title":"Source"}},
            {"web":{"uri":"file:///ignored"}}
        ]}}]}),&mut |_|Ok(())).unwrap();
        let result = d.finish(&p.route().provider).unwrap();
        assert!(
            matches!(&result.blocks[0].content,Content::Hosted{id,..} if id=="google_search_fixture")
        );
        req.history.push(
            Message {
                role: Role::Assistant,
                blocks: result.blocks,
            }
            .for_model(&p.route().provider)
            .unwrap(),
        );
        let first = req.history[0]
            .blocks
            .iter_mut()
            .find(|b| matches!(b.content, Content::Call(_)))
            .unwrap();
        let mut raw = wire::raw(first.replay.as_ref().unwrap()).unwrap();
        raw["functionCall"].as_object_mut().unwrap().remove("args");
        first.replay.as_mut().unwrap().bytes = serde_json::to_vec(&raw).unwrap();
        let v = p.encode(&req).unwrap();
        let parts = &v["contents"][0]["parts"];
        assert_eq!(parts[0]["thoughtSignature"], "c2ln");
        assert_eq!(parts[1]["functionCall"]["id"], "call_fixture_1");
        let note = parts[2]["text"].as_str().unwrap();
        assert!(note.contains("https://example.org/") && !note.contains("ignored"));
        assert!(parts[0]["functionCall"].get("args").is_none());
        let first = req.history[0]
            .blocks
            .iter_mut()
            .find(|b| matches!(b.content, Content::Call(_)))
            .unwrap();
        let Content::Call(call) = &mut first.content else {
            unreachable!()
        };
        call.arguments = json!({"mismatch":true}).to_string();
        assert_eq!(p.encode(&req), Err(Error::Conflict));
    }
}
