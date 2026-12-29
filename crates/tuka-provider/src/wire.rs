use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use tuka_runtime::{
    Error, Finish, Generation, Result, Usage,
    message::{Block, Call, CallId, Content, Media, Replay},
};

pub fn usage(value: &Value) -> Usage {
    let get = |names: &[&str]| names.iter().find_map(|s| value.pointer(s)?.as_u64());
    let input = get(&["/input_tokens", "/prompt_tokens", "/promptTokenCount"]);
    let output = get(&[
        "/output_tokens",
        "/completion_tokens",
        "/candidatesTokenCount",
    ]);
    let cache_read = get(&[
        "/input_tokens_details/cached_tokens",
        "/prompt_tokens_details/cached_tokens",
        "/prompt_cache_hit_tokens",
        "/cachedContentTokenCount",
    ]);
    let uncached = get(&["/prompt_cache_miss_tokens"]).or_else(|| input?.checked_sub(cache_read?));
    Usage {
        input,
        output,
        total: get(&["/total_tokens", "/totalTokenCount"]),
        reasoning: get(&[
            "/output_tokens_details/reasoning_tokens",
            "/completion_tokens_details/reasoning_tokens",
            "/thoughtsTokenCount",
        ]),
        cache_read,
        cache_write: get(&[
            "/input_tokens_details/cache_write_tokens",
            "/cache_creation_input_tokens",
        ]),
        uncached,
        billed_units: get(&["/billed_units"]),
    }
}

pub fn replay(provider: &str, value: &Value, content: Content) -> Result<Block> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::Protocol)?;
    Ok(Block {
        citations: vec![],
        content,
        replay: Some(Replay {
            provider: provider.into(),
            version: 1,
            bytes,
        }),
    })
}
pub fn raw(replay: &Replay) -> Result<Value> {
    serde_json::from_slice(&replay.bytes).map_err(|_| Error::Protocol)
}

pub fn call(id: &str, name: &str, arguments: String) -> Result<Call> {
    let call = Call {
        id: CallId(id.into()),
        name: name.into(),
        arguments,
    };
    call.validate().map_err(|_| Error::Protocol)?;
    Ok(call)
}

pub fn finish(blocks: Vec<Block>, usage: Usage) -> Result<Generation> {
    let mut calls = std::collections::HashSet::new();
    let mut text = false;
    let mut thought = false;
    let mut hosted = false;
    for b in &blocks {
        match &b.content {
            Content::Call(c) => {
                if !calls.insert(&c.id) {
                    return Err(Error::Protocol);
                }
            }
            Content::Text(t) => text |= !t.trim().is_empty(),
            Content::Reasoning(_) | Content::Private => thought = true,
            Content::Hosted { .. } => hosted = true,
            Content::Media(_) => text = true,
            _ => (),
        }
    }
    let finish = if text || !calls.is_empty() {
        Finish::Answer
    } else if hosted {
        Finish::Search
    } else if thought {
        Finish::Thought
    } else {
        Finish::Empty
    };
    Ok(Generation {
        blocks,
        usage,
        finish,
        continuation: Default::default(),
    })
}

pub fn data_url(m: &Media) -> Result<String> {
    if m.mime.is_empty() || m.mime.contains([',', ';', '\r', '\n']) {
        return Err(Error::Input);
    }
    if !m.bytes.is_empty() {
        return Ok(format!(
            "data:{};base64,{}",
            m.mime,
            STANDARD.encode(&m.bytes)
        ));
    }
    let uri = reqwest::Url::parse(&m.uri).map_err(|_| Error::Input)?;
    if uri.scheme() != "https" || !uri.username().is_empty() || uri.password().is_some() {
        return Err(Error::Unsupported);
    }
    Ok(m.uri.clone())
}

pub fn as_str<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Protocol)
}

pub fn classify(error: &Value) -> Error {
    let message = error["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let code = error["code"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match code.as_str() {
        "insufficient_quota"
        | "billing_hard_limit_reached"
        | "subscription_sharing_usage_limit_exceeded" => return Error::Quota,
        "subscription_sharing_user_not_eligible" | "subscription_sharing_v2_user_not_eligible" => {
            return Error::Denied;
        }
        "subscription_sharing_unsupported_capability"
        | "subscription_sharing_route_not_supported"
        | "subscription_sharing_v2_route_not_supported" => return Error::Unsupported,
        "chatpass_v2_scope_not_authorized"
        | "chatpass_v2_invalid_authorization_context"
        | "subscription_sharing_invalid_user"
        | "subscription_sharing_v2_invalid_user" => return Error::Auth,
        "subscription_sharing_usage_unavailable"
        | "subscription_sharing_user_unavailable"
        | "subscription_sharing_v2_user_unavailable" => return Error::Transport,
        _ => (),
    }
    match error["code"]
        .as_str()
        .or_else(|| error["type"].as_str())
        .or_else(|| error["status"].as_str())
        .unwrap_or("")
    {
        "context_length_exceeded" | "input_too_long" | "context_window_exceeded" => {
            Error::ContextLimit
        }
        "max_output_tokens" | "output_limit_exceeded" => Error::OutputLimit,
        "rate_limit_exceeded" | "overloaded_error" | "RESOURCE_EXHAUSTED" => Error::RateLimit(None),
        "server_error" | "service_unavailable" | "UNAVAILABLE" | "INTERNAL" => Error::Transport,
        "authentication_error" | "invalid_api_key" | "PERMISSION_DENIED" | "UNAUTHENTICATED" => {
            Error::Auth
        }
        "INVALID_ARGUMENT" | "invalid_request_error" | ""
            if (message.contains("input token count")
                && message.contains("exceeds the maximum"))
                || message.contains("exceeds the context window")
                || message.contains("maximum context length is") =>
        {
            Error::ContextLimit
        }
        _ => Error::Rejected,
    }
}
