use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tuka_runtime::{
    Error, Result,
    message::{Call, CallId, Content, Media, Message, Output, Role},
};

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::Protocol)
}
fn media(p: &Value) -> Result<Media> {
    let (data, bytes, uri) = if let Some(data) = p.get("inlineData") {
        (
            data,
            STANDARD
                .decode(data["data"].as_str().ok_or(Error::Protocol)?)
                .map_err(|_| Error::Protocol)?,
            String::new(),
        )
    } else {
        let data = &p["fileData"];
        (data, vec![], text(data, "fileUri")?.into())
    };
    Ok(Media {
        name: data["displayName"].as_str().unwrap_or_default().into(),
        mime: text(data, "mimeType")?.into(),
        bytes,
        uri,
        processing: None,
    })
}
/// Decodes visible GenAI parts. Provider thought signatures are not public
/// data and cannot be rebound to a model based on its name alone.
pub fn decode_content(content: &Value) -> Result<Message> {
    let mut role = match content["role"].as_str() {
        Some("model" | "assistant") => Role::Assistant,
        Some("user") => Role::User,
        Some("tool" | "function") => Role::Tool,
        _ => return Err(Error::Protocol),
    };
    let mut blocks = vec![];
    for part in content["parts"].as_array().ok_or(Error::Protocol)? {
        let block = if let Some(f) = part.get("functionCall") {
            if role != Role::Assistant {
                return Err(Error::Protocol);
            }
            let args = f
                .get("args")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}));
            Content::Call(Call {
                id: CallId(text(f, "id")?.into()),
                name: text(f, "name")?.into(),
                arguments: args.to_string(),
            })
        } else if let Some(f) = part.get("functionResponse") {
            if role == Role::Assistant || (role == Role::User && !blocks.is_empty()) {
                return Err(Error::Protocol);
            }
            role = Role::Tool;
            let parts = f["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .map(media)
                .collect::<Result<Vec<_>>>()?;
            Content::Result(Output {
                id: CallId(text(f, "id")?.into()),
                name: text(f, "name")?.into(),
                body: f["response"].to_string(),
                media: parts,
                aborted: false,
            })
        } else if let Some(s) = part["text"].as_str() {
            if part["thought"] == true {
                Content::Reasoning(s.into())
            } else {
                Content::Text(s.into())
            }
        } else if part["inlineData"].is_object() || part["fileData"].is_object() {
            Content::Media(media(part)?)
        } else if part.get("thoughtSignature").is_some()
            || part.as_object().is_some_and(|p| p.is_empty())
        {
            continue;
        } else {
            return Err(Error::Unsupported);
        };
        blocks.push(block.into());
    }
    let message = Message { role, blocks };
    message.validate()?;
    Ok(message)
}
fn encode_media(m: &Media) -> Value {
    let mut value = json!({"mimeType":m.mime});
    if !m.name.is_empty() {
        value["displayName"] = json!(m.name);
    }
    if m.uri.is_empty() {
        value["data"] = json!(STANDARD.encode(&m.bytes));
        json!({"inlineData":value})
    } else {
        value["fileUri"] = json!(m.uri);
        json!({"fileData":value})
    }
}
/// Visible-only content encoding. Use Archive::write_new for lossless copies.
pub fn encode_content(message: &Message) -> Result<Value> {
    message.validate()?;
    let role = match message.role {
        Role::Assistant => "model",
        Role::Tool | Role::User => "user",
        Role::System => return Err(Error::Input),
    };
    let mut parts = vec![];
    for b in &message.blocks {
        let part = match &b.content {
            Content::Text(t) | Content::SourceNote(t) => json!({"text":t}),
            Content::Reasoning(t) => json!({"text":t,"thought":true}),
            Content::Media(m) => encode_media(m),
            Content::Call(c) => {
                let args: Value =
                    serde_json::from_str(&c.arguments).map_err(|_| Error::Protocol)?;
                json!({"functionCall":{"id":c.id,"name":c.name,"args":args}})
            }
            Content::Result(o) | Content::HistoricalResult(o) => {
                let response: Value = serde_json::from_str(&o.body).map_err(|_| Error::Protocol)?;
                let response = if response.is_object() {
                    response
                } else {
                    json!({"result":response})
                };
                let mut f = json!({"id":o.id,"name":o.name,"response":response});
                if !o.media.is_empty() {
                    f["parts"] = Value::Array(o.media.iter().map(encode_media).collect());
                }
                json!({"functionResponse":f})
            }
            Content::Hosted { .. } | Content::Private => continue,
        };
        parts.push(part);
    }
    Ok(json!({"role":role,"parts":parts}))
}
