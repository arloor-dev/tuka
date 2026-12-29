//! Public gateway directories and private, explicitly configured catalogs
//! expose different fields. Neither can register a client-executed tool.
use super::*;
#[cfg(test)]
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Dialect {
    Generic,
    Kimi,
    OpenCode,
}
impl Dialect {
    pub(super) fn for_base(profile: Profile, base: &reqwest::Url) -> Option<Self> {
        if profile == Profile::OpenCode {
            return Some(Self::OpenCode);
        }
        if profile != Profile::Compatible {
            return None;
        }
        let path = base.path().trim_end_matches('/').to_ascii_lowercase();
        Some(match base.host_str() {
            Some("opencode.ai")
                if path == "/inference/go" || path.starts_with("/inference/go/") =>
            {
                Self::OpenCode
            }
            Some("api.kimi.com" | "api.kimi.ai")
                if path == "/coding" || path.starts_with("/coding/") =>
            {
                Self::Kimi
            }
            _ => Self::Generic,
        })
    }
}

pub(crate) fn valid_hosted(v: &Value) -> bool {
    let Some(fields) = v.as_object() else {
        return false;
    };
    let Some(name) = v["type"].as_str() else {
        return false;
    };
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        && !matches!(
            name,
            "function"
                | "custom"
                | "custom_tool"
                | "namespace"
                | "mcp"
                | "remote_mcp"
                | "computer"
                | "computer_use_preview"
                | "apply_patch"
                | "shell"
                | "local_shell"
                | "tool_search"
        )
        && !fields
            .keys()
            .any(|k| k != "type" && k.eq_ignore_ascii_case("type"))
        && serde_json::to_vec(v).is_ok_and(|raw| raw.len() <= 16384)
}
pub fn validate_hosted(tools: &[Value]) -> Result<()> {
    let mut types = HashSet::new();
    if tools.len() > 32
        || tools
            .iter()
            .any(|v| !valid_hosted(v) || !types.insert(v["type"].as_str()))
    {
        return Err(Error::Protocol);
    }
    Ok(())
}

fn has(list: &Value, key: &str) -> bool {
    list.as_array().is_some_and(|a| a.iter().any(|v| v == key))
}
fn limits(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n > 0)
}

pub(super) fn parse(
    profile: Profile,
    dialect: Dialect,
    v: &Value,
    custom: bool,
) -> Result<Option<Descriptor>> {
    let opencode = dialect == Dialect::OpenCode;
    let text = |k: &str| v[k].as_str().filter(|x| !x.is_empty());
    let Some(id) = text("id").or_else(|| text("slug")) else {
        return Ok(None);
    };
    if id.len() > 256 || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Ok(None);
    }
    let capabilities = &v["capabilities"];
    let params = &v["supported_parameters"];
    let modality = |k: &str| {
        if v[k].is_null() {
            &v["architecture"][k]
        } else {
            &v[k]
        }
    };
    if opencode {
        if v["type"] != "chat"
            || capabilities["tools"]["supported"] != true
            || v["go"]["monthly_usage"]
                .as_object()
                .is_none_or(|o| o.is_empty())
        {
            return Ok(None);
        }
    } else {
        let lower = id.to_ascii_lowercase();
        let outputs = modality("output_modalities");
        if !matches!(text("visibility"), None | Some("public" | "list"))
            || lower.ends_with(":batch")
            || dialect == Dialect::Generic && lower.starts_with("doubao-seedream-")
            || !outputs.is_null() && !has(outputs, "text")
            || v["supports_tools"] == false
            || params
                .as_array()
                .is_some_and(|p| !p.is_empty() && !has(params, "tools"))
        {
            return Ok(None);
        }
    }
    let policy = &v["asi_request_policy"];
    let reasoning = &v["reasoning"];
    let ocr = &capabilities["reasoning"];
    let (list, def) = if opencode {
        (
            &ocr["effort"],
            (ocr["default"]["type"] == "effort")
                .then(|| ocr["default"]["value"].as_str())
                .flatten(),
        )
    } else if policy["reasoning_efforts"].is_array() {
        (
            &policy["reasoning_efforts"],
            policy["default_reasoning_effort"].as_str(),
        )
    } else if reasoning["supported_efforts"].is_array() {
        (
            &reasoning["supported_efforts"],
            if reasoning["default_enabled"] == false {
                Some("none")
            } else {
                reasoning["default_effort"].as_str()
            },
        )
    } else {
        (
            [
                "supported_reasoning_levels",
                "reasoning_efforts",
                "thinkingLevels",
            ]
            .iter()
            .map(|k| &v[*k])
            .find(|l| l.is_array())
            .unwrap_or(&Value::Null),
            text("default_reasoning_level").or_else(|| text("defaultThinking")),
        )
    };
    let mut inferred = false;
    let mut levels = Vec::new();
    for name in list.as_array().into_iter().flatten().filter_map(level_name) {
        if name != "auto"
            && !(reasoning["mandatory"] == true && name == "off")
            && !levels.contains(&name)
        {
            levels.push(name)
        }
    }
    if !opencode {
        levels.sort_by_key(|s| {
            ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
                .iter()
                .position(|t| s == t)
        });
        if list.is_null() && (has(params, "reasoning") || has(params, "reasoning_effort")) {
            levels = vec!["low".into(), "medium".into(), "high".into()];
            inferred = true;
        }
        if levels.is_empty() && dialect == Dialect::Kimi && v["supports_reasoning"] == true {
            levels = vec!["low".into(), "high".into(), "max".into()];
            inferred = true;
        }
    }
    let hint = def.and_then(effort).filter(|d| levels.contains(d));
    let mut model = Descriptor {
        id: id.to_owned(),
        display_name: text("display_name")
            .or_else(|| text("name"))
            .or_else(|| text("displayName"))
            .filter(|s| s.len() <= 512 && !s.chars().any(char::is_control))
            .unwrap_or_default()
            .to_owned(),
        inferred,
        thinking_levels: levels,
        default_thinking: Some(
            if profile == Profile::OpenCode {
                hint.clone()
            } else {
                None
            }
            .unwrap_or_else(|| "auto".into()),
        ),
        advertised_default_thinking: if profile == Profile::Compatible {
            hint
        } else {
            None
        },
        ..Default::default()
    };
    if opencode {
        let l = &v["limit"];
        model.input_token_limit = limits(&l["input"]);
        model.context_window = limits(&l["context"]);
        model.output_token_limit = limits(&l["output"]);
        let input = v["modalities"]["input"].as_array();
        if input.is_some_and(|v| !v.is_empty()) || profile == Profile::Compatible {
            model.supports_images = Some(input.into_iter().flatten().any(|v| {
                v.as_str()
                    .is_some_and(|s| s == "image" || s.starts_with("image/"))
            }))
        }
    } else {
        let top = &v["top_provider"];
        model.context_window = limits(&v["context_window"])
            .or_else(|| limits(&v["context_length"]))
            .or_else(|| limits(&top["context_length"]));
        model.input_token_limit =
            limits(&v["max_input_tokens"]).or_else(|| limits(&v["input_token_limit"]));
        model.output_token_limit =
            limits(&v["max_output_tokens"]).or_else(|| limits(&top["max_completion_tokens"]));
        let images = if dialect == Dialect::Kimi {
            v["supports_image_in"].as_bool()
        } else {
            None
        };
        model.supports_images =
            Some(images.unwrap_or_else(|| has(modality("input_modalities"), "image")));
    }
    if custom && !v["hosted_tools"].is_null() {
        let tools = v["hosted_tools"].as_array().ok_or(Error::Protocol)?;
        validate_hosted(tools)?;
        model.hosted_tools = tools.clone();
    }
    Ok(Some(model))
}

#[cfg(test)]
#[test]
fn catalogs_require_a_chat_plan_and_explicit_custom_hosted_tools() {
    let mut entry = json!({"id":"example","type":"chat","limit":{"context":1234,"output":100},"capabilities":{"tools":{"supported":true},"reasoning":{"effort":["low","high"],"default":{"type":"effort","value":"low"}}},"modalities":{"input":["image/png"]}});
    let parse_go = |v: &Value| parse(Profile::OpenCode, Dialect::OpenCode, v, false).unwrap();
    assert!(parse_go(&entry).is_none());
    entry["go"] = json!({"monthly_usage":{"tokens":4}});
    let item = parse_go(&entry).unwrap();
    assert_eq!(item.context_window, Some(1234));
    assert_eq!(item.supports_images, Some(true));
    assert_eq!(item.default_thinking.as_deref(), Some("low"));
    let mut v = json!({"id":"mix","architecture":{"input_modalities":["text","image"]},"supported_parameters":["tools","reasoning"],"top_provider":{"max_completion_tokens":32},"hosted_tools":[{"type":"web_search","settings":{"depth":2}}]});
    let parse_mix = |v: &Value, custom: bool| {
        parse(Profile::Compatible, Dialect::Generic, v, custom).map(Option::unwrap)
    };
    assert!(parse_mix(&v, false).unwrap().hosted_tools.is_empty());
    let item = parse_mix(&v, true).unwrap();
    assert!(item.inferred);
    assert_eq!(item.output_token_limit, Some(32));
    assert_eq!(item.hosted_tools[0]["settings"]["depth"], 2);
    v["reasoning"] = json!({"supported_efforts":[]});
    assert!(parse_mix(&v, true).unwrap().thinking_levels.is_empty());
    v["hosted_tools"] = json!([{"type":"mcp"}]);
    assert!(parse_mix(&v, true).is_err());
}
