//! MCP 2026-07-28 HTTP metadata. Only the fixed MCP parameter namespace
//! is available to a server's schema. Never copy arbitrary headers from it.
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;
use std::collections::HashSet;
use tuka_runtime::{Error, Result};

fn encode(value: &str) -> Result<HeaderValue> {
    let printable = value.bytes().all(|b| (0x20..=0x7e).contains(&b));
    let mut v = if !printable
        || value.trim() != value
        || (value.starts_with("=?base64?") && value.ends_with("?="))
    {
        HeaderValue::from_str(&format!("=?base64?{}?=", STANDARD.encode(value.as_bytes())))
    } else {
        HeaderValue::from_str(value)
    }
    .map_err(|_| Error::Protocol)?;
    v.set_sensitive(true);
    Ok(v)
}

fn collect(
    schema: &Value,
    args: &Value,
    names: &mut HashSet<HeaderName>,
    out: &mut HeaderMap,
) -> Result<()> {
    let Some(properties) = schema["properties"].as_object() else {
        return Ok(());
    };
    for (k, p) in properties {
        let v = &args[k];
        if let Some(h) = p.get("x-mcp-header") {
            let label = h
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or(Error::Protocol)?;
            let key = HeaderName::from_bytes(format!("Mcp-Param-{label}").as_bytes())
                .map_err(|_| Error::Protocol)?;
            if !matches!(p["type"].as_str(), Some("string" | "integer" | "boolean"))
                || !names.insert(key.clone())
            {
                return Err(Error::Protocol);
            }
            let text = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n
                    .as_f64()
                    .filter(|f| f.fract() == 0. && f.abs() < 9_007_199_254_740_992.)
                    .map(|f| (f as i64).to_string())
                    .ok_or(Error::Input)?,
                Value::Bool(b) => b.to_string(),
                Value::Null => continue,
                _ => return Err(Error::Input),
            };
            out.insert(key, encode(&text)?);
        } else {
            collect(p, v, names, out)?;
        }
    }
    Ok(())
}
pub(super) fn parameters(schema: &Value, args: &Value) -> Result<HeaderMap> {
    let mut result = HeaderMap::new();
    collect(schema, args, &mut HashSet::new(), &mut result)?;
    Ok(result)
}
pub(super) fn build(method: &str, params: &Value, schema: &Value) -> Result<HeaderMap> {
    let mut result = parameters(schema, &params["arguments"])?;
    result.insert(
        "mcp-method",
        HeaderValue::from_str(method).map_err(|_| Error::Protocol)?,
    );
    if let Some(name) = params["name"].as_str() {
        result.insert("mcp-name", encode(name)?);
    }
    Ok(result)
}
