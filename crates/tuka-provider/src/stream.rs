use crate::{Profile, chat, gemini, responses, transport_error, wire};
use reqwest::Response;
use serde_json::Value;
use tuka_runtime::{Error, Generation, Result, Stream};

const MAX_BODY: usize = 64 << 20;
const MAX_FRAME: usize = 16 << 20;

/// No SDK and no unbounded channel. Decode at socket speed; the caller can
/// apply backpressure or abort before we ask the transport for another chunk.
pub(crate) async fn decode(
    mut response: Response,
    profile: Profile,
    provider: &str,
    doubao: bool,
    preview: &mut Stream<'_>,
) -> Result<Generation> {
    let json = response
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|t| t.starts_with("application/json"));
    let mut stream = Decoder::new(profile);
    if let Decoder::Responses(d) = &mut stream {
        d.doubao = doubao;
    }
    let mut buffer = Vec::new();
    let mut event = Event::default();
    let mut total = 0;
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        total += chunk.len();
        if total > MAX_BODY {
            return Err(Error::Protocol);
        }
        if json {
            buffer.extend_from_slice(&chunk);
            continue;
        }
        for part in chunk.split_inclusive(|c| *c == b'\n') {
            if buffer.len() + part.len() > MAX_FRAME {
                return Err(Error::Protocol);
            }
            buffer.extend_from_slice(part);
            if buffer.last() != Some(&b'\n') {
                continue;
            }
            if let Some(data) = event.line(&buffer)?
                && stream.event(data, preview)?
            {
                return stream.finish(provider);
            }
            buffer.clear();
        }
    }
    if json {
        let value = serde_json::from_slice(&buffer).map_err(|_| Error::Truncated)?;
        stream.event(value, preview)?;
    } else {
        if !buffer.is_empty()
            && let Some(data) = event.line(&buffer)?
        {
            stream.event(data, preview)?;
        }
        if let Some(data) = event.line(b"")? {
            stream.event(data, preview)?;
        }
    }
    stream.finish(provider)
}

enum Decoder {
    Chat(chat::Decoder),
    Responses(responses::Decoder),
    Gemini(gemini::Decoder),
}
impl Decoder {
    fn new(profile: Profile) -> Self {
        match profile {
            Profile::Chat => Self::Chat(chat::Decoder::default()),
            Profile::Developer | Profile::Vertex => Self::Gemini(gemini::Decoder::default()),
            _ => Self::Responses(responses::Decoder::new(profile)),
        }
    }
    fn event(&mut self, data: Value, preview: &mut Stream<'_>) -> Result<bool> {
        if data.as_str() == Some("[DONE]") {
            return Ok(true);
        }
        if data["type"] == "error" && data["error"].is_null() {
            return Err(wire::classify(&data));
        }
        if !data["error"].is_null() {
            return Err(wire::classify(&data["error"]));
        }
        match self {
            Self::Chat(d) => d.event(data, preview),
            Self::Responses(d) => d.event(data, preview),
            Self::Gemini(d) => d.event(data, preview),
        }
    }
    fn finish(self, provider: &str) -> Result<Generation> {
        match self {
            Self::Chat(d) => d.finish(provider),
            Self::Responses(d) => d.finish(provider),
            Self::Gemini(d) => d.finish(provider),
        }
    }
}

#[derive(Default)]
struct Event {
    name: String,
    data: Vec<u8>,
}

impl Event {
    fn line(&mut self, line: &[u8]) -> Result<Option<Value>> {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            let bytes = std::mem::take(&mut self.data);
            let name = std::mem::take(&mut self.name);
            if bytes.is_empty() {
                return Ok(None);
            }
            if bytes == b"[DONE]" {
                return Ok(Some(Value::String("[DONE]".into())));
            }
            let mut value: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Protocol)?;
            if !value.is_object() {
                return Err(Error::Protocol);
            }
            if (name == "error" || name.starts_with("response."))
                && value["type"].as_str().is_some_and(|t| t != name)
            {
                return Err(Error::Protocol);
            }
            if !name.is_empty() && value.get("type").is_none() {
                value["type"] = Value::String(name);
            }
            return Ok(Some(value));
        }
        if let Some(data) = line.strip_prefix(b"data:") {
            let data = data.strip_prefix(b" ").unwrap_or(data);
            if self.data.len() + data.len() + 1 > MAX_FRAME {
                return Err(Error::Protocol);
            }
            if !self.data.is_empty() {
                self.data.push(b'\n');
            }
            self.data.extend_from_slice(data);
        } else if let Some(event) = line.strip_prefix(b"event:") {
            self.name = std::str::from_utf8(event)
                .map_err(|_| Error::Protocol)?
                .trim()
                .into();
        }
        Ok(None)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Provider, Token};
    use serde_json::json;
    use std::sync::Arc;
    use tuka_runtime::{
        Model, Prefix, Purpose, Request,
        message::{Content, Message, Role},
    };

    #[test]
    fn parallel_calls_follow_the_wire_profile() {
        use Profile::*;
        for profile in [
            Chat, Responses, Oauth, Compatible, OpenCode, Deepseek, Grok, Developer, Vertex,
        ] {
            let provider = Provider::new(
                Config::new(profile, "http://127.0.0.1:1", "fixture", "model"),
                Arc::new(Token(String::new())),
            )
            .unwrap();
            let mut prefix = Prefix::default();
            for enabled in [false, true] {
                if enabled {
                    prefix.tools.push(tuka_runtime::Definition {
                        name: "lookup".into(),
                        description: "fixture".into(),
                        parameters: json!({"type":"object","properties":{}}),
                        strict: false,
                    });
                }
                let wire = provider
                    .encode(&Request {
                        route: provider.route(),
                        prefix: &prefix,
                        cache_key: "cache",
                        history: vec![tuka_runtime::user_message("test")],
                        tail: Default::default(),
                        purpose: Purpose::Generate,
                        max_output_tokens: None,
                    })
                    .unwrap();
                let explicit = enabled && !matches!(profile, Compatible | Developer | Vertex);
                assert_eq!(
                    wire.get("parallel_tool_calls"),
                    explicit.then_some(&Value::Bool(true)),
                    "{profile:?}"
                );
                if enabled {
                    assert!(wire["tools"].as_array().is_some_and(|v| !v.is_empty()));
                }
            }
        }
    }

    #[test]
    fn signed_and_stateless_replay_stays_with_the_connection() {
        for profile in [
            Profile::Developer,
            Profile::Vertex,
            Profile::Deepseek,
            Profile::Grok,
            Profile::Compatible,
            Profile::Oauth,
        ] {
            let p = Provider::new(
                Config::new(profile, "http://127.0.0.1:1", "fixture", "model"),
                Arc::new(Token(String::new())),
            )
            .unwrap();
            let mut d = Decoder::new(profile);
            let event = if profile.gemini() {
                json!({"candidates":[{"content":{"parts":[
                    {"text":"","thoughtSignature":"ZW1wdHk="},
                    {"functionCall":{"id":"id_a","name":"fixture_lookup","args":{"value":"A"}},"thoughtSignature":"Zmlyc3Q="},
                    {"functionCall":{"id":"id_b","name":"fixture_lookup","args":{"value":"B"}}}
                ]},"finishReason":"STOP"}]})
            } else {
                let reason = if profile == Profile::Deepseek {
                    json!({"type":"reasoning","id":"rs_1","summary":[],"content":[{"type":"reasoning_text","text":"plain-test"}]})
                } else {
                    json!({"type":"reasoning","status":"completed","summary":[],"encrypted_content":"opaque-test"})
                };
                json!({"type":"response.completed","response":{"status":"completed","output":[reason,
                    {"type":"function_call","call_id":"id_a","name":"fixture_lookup","arguments":"{}","thought_signature":"s"}
                ]}})
            };
            d.event(event, &mut |_| Ok(())).unwrap();
            let result = d.finish(&p.route().provider).unwrap();
            let message = Message {
                role: Role::Assistant,
                blocks: result.blocks,
            };
            assert!(message.for_ui().blocks.iter().all(|b| b.replay.is_none()));
            assert!(
                message
                    .for_model("unrelated")
                    .unwrap()
                    .blocks
                    .iter()
                    .all(|b| b.replay.is_none())
            );
            let history = vec![message.for_model(&p.route().provider).unwrap()];
            let prefix = Prefix {
                instruction: vec!["fixture_system".into()],
                ..Default::default()
            };
            let req = Request {
                route: p.route(),
                prefix: &prefix,
                cache_key: "cache",
                history,
                tail: Default::default(),
                purpose: Purpose::Generate,
                max_output_tokens: Some(123),
            };
            let v = p.encode(&req).unwrap();
            assert!(!v.to_string().contains("instructions"));
            let headers = p.headers("fixture", Some("cache")).unwrap();
            assert_eq!(
                headers.contains_key("session_id"),
                profile == Profile::Oauth
            );
            if profile.gemini() {
                let parts = v["contents"][0]["parts"].as_array().unwrap();
                assert_eq!(parts.len(), 3);
                assert_eq!(parts[0]["thoughtSignature"], "ZW1wdHk=");
                assert_eq!(parts[1]["thoughtSignature"], "Zmlyc3Q=");
                assert!(parts[2]["thoughtSignature"].is_null());
            } else if profile == Profile::Deepseek {
                assert!(v.to_string().contains("plain-test"));
                assert!(v.get("store").is_none() && v.get("prompt_cache_key").is_none());
            } else {
                assert_eq!(v["input"][1]["encrypted_content"], "opaque-test");
                if profile == Profile::Oauth {
                    assert_eq!(v["input"][0]["role"], "developer");
                    assert!(v.get("max_output_tokens").is_none());
                    assert_eq!(
                        v["prompt_cache_key"],
                        headers["session_id"].to_str().unwrap()
                    );
                } else {
                    assert!(v["input"][1].get("status").is_none());
                }
                if profile == Profile::Compatible {
                    assert_eq!(v["input"][2]["thought_signature"], "s");
                }
            }
        }
    }

    #[test]
    fn second_request_repairs_receipts_without_transferring_private_parts() {
        use tuka_runtime::message::{Output, replay_with_policy};
        let make = |profile, connection: &str| {
            Provider::new(
                Config::new(profile, "http://127.0.0.1:1", connection, "model"),
                Arc::new(Token(String::new())),
            )
            .unwrap()
        };
        for profile in [
            Profile::Developer,
            Profile::Vertex,
            Profile::Oauth,
            Profile::Responses,
        ] {
            let p = make(profile, "first");
            let other = make(profile, "second");
            assert_ne!(p.route().provider, other.route().provider);
            let mut decoder = Decoder::new(profile);
            let raw_args = r#"{ "n": 9007199254740993 }"#;
            let generated = if profile.gemini() {
                json!({"candidates":[{"content":{"parts":[{"text":"before"},
                    {"functionCall":{"id":"a","name":"lookup","args":{"n":9007199254740993_u64}},"thoughtSignature":"Zmlyc3Q="},
                    {"text":"after"}]},"finishReason":"STOP"}]})
            } else {
                json!({"type":"response.completed","response":{"status":"completed","output":[
                    {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"encrypted-only-on-first"},
                    {"type":"function_call","id":"fc_1","call_id":"a","name":"lookup","arguments":raw_args}
                ]}})
            };
            decoder.event(generated, &mut |_| Ok(())).unwrap();
            let assistant = Message {
                role: Role::Assistant,
                blocks: decoder.finish(&p.route().provider).unwrap().blocks,
            };
            let output = |id: &str| {
                Content::Result(Output {
                    id: id.into(),
                    name: "lookup".into(),
                    body: r#"{"ok":true}"#.into(),
                    aborted: false,
                    media: vec![],
                })
                .into()
            };
            let durable = vec![
                tuka_runtime::user_message("go"),
                assistant,
                Message {
                    role: Role::Tool,
                    blocks: vec![output("a")],
                },
                Message {
                    role: Role::Tool,
                    blocks: vec![output("orphan")],
                },
            ];
            let bytes = serde_json::to_vec(&durable).unwrap();
            for (same, current) in [(true, &p), (false, &other)] {
                let route = current.route();
                let history =
                    replay_with_policy(&durable, &route.provider, route.replay_policy()).unwrap();
                let prefix = Prefix {
                    instruction: vec!["fixed".into()],
                    ..Default::default()
                };
                let req = Request {
                    route,
                    prefix: &prefix,
                    cache_key: "stable",
                    history,
                    tail: Default::default(),
                    purpose: Purpose::Generate,
                    max_output_tokens: None,
                };
                let body = current.encode(&req).unwrap();
                if profile.gemini() {
                    let parts = &body["contents"][1]["parts"];
                    assert_eq!(parts[0]["text"], "before");
                    assert_eq!(parts[1]["functionCall"]["args"]["n"], 9007199254740993_u64);
                    assert_eq!(
                        parts[1]["thoughtSignature"].as_str(),
                        same.then_some("Zmlyc3Q=")
                    );
                    assert_eq!(parts[2]["text"], "after");
                    assert_eq!(
                        body["contents"][2]["parts"][0]["functionResponse"]["id"],
                        "a"
                    );
                    assert!(
                        body["contents"][3]["parts"][0]["text"]
                            .as_str()
                            .unwrap()
                            .starts_with("[tool_result]")
                    );
                    assert_eq!(body.to_string().matches("\"functionCall\":").count(), 1);
                } else {
                    assert_eq!(body.to_string().contains("encrypted-only-on-first"), same);
                    let input = body["input"].as_array().unwrap();
                    let pairs = input
                        .iter()
                        .filter(|v| v["call_id"].is_string())
                        .collect::<Vec<_>>();
                    assert_eq!(pairs.len(), 4);
                    for (pair, id) in pairs.chunks(2).zip(["a", "orphan"]) {
                        assert_eq!(pair[0]["type"], "function_call");
                        assert_eq!(pair[1]["type"], "function_call_output");
                        assert_eq!(pair[0]["call_id"], id);
                        assert_eq!(pair[1]["call_id"], id);
                    }
                    assert_eq!(pairs[0]["arguments"], raw_args);
                    assert!(body.get("instructions").is_none());
                    if profile == Profile::Oauth {
                        assert_eq!(input[0]["role"], "developer");
                        assert_eq!(body["prompt_cache_key"], "stable");
                        assert_eq!(
                            current.headers("fixture", Some("stable")).unwrap()["session_id"],
                            "stable"
                        );
                    }
                }
                assert_eq!(bytes, serde_json::to_vec(&durable).unwrap());
            }
        }
    }
    #[test]
    fn only_finished_chat_calls_are_executable() {
        let mut d = Decoder::new(Profile::Chat);
        let start = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"id","function":{"name":"fixture","arguments":"{\"n\":"}}]}}]});
        d.event(start.clone(), &mut |_| Ok(())).unwrap();
        assert!(matches!(d.finish("local"), Err(Error::Truncated)));
        let mut d = Decoder::new(Profile::Chat);
        d.event(start, &mut |_| Ok(())).unwrap();
        d.event(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"9007199254740993}"}}]},"finish_reason":"tool_calls"}]}),&mut |_|Ok(())).unwrap();
        let generation = d.finish("local").unwrap();
        let Content::Call(c) = &generation.blocks[0].content else {
            panic!()
        };
        assert_eq!(c.arguments, r#"{"n":9007199254740993}"#);
    }
}
