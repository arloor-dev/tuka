use super::{BUDGET, failure};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("(?i)authorization|password|secret|token|api[-_]?key|cookie|private[-_]?key")
        .unwrap()
});
static AUTH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(bearer\s+|(?:token|password|secret|api[_-]?key)\s*[:=]\s*)[^\s,;]+").unwrap()
});

/// Known credential values never enter a model response, catalog or log.
#[derive(Default)]
pub(super) struct Redactor(pub Vec<String>);
impl Redactor {
    pub fn clean(&self, raw: &str) -> String {
        let mut text = raw.to_owned();
        for s in &self.0 {
            if !s.is_empty() {
                text = text.replace(s, "[redacted]")
            }
        }
        AUTH.replace_all(&text, "[redacted]").into_owned()
    }
    pub(super) fn safe_schema(&self, v: &Value) -> bool {
        match v {
            Value::String(s) => self.clean(s) == *s,
            Value::Object(m) => m
                .iter()
                .all(|(k, v)| self.clean(k) == *k && self.safe_schema(v)),
            Value::Array(a) => a.iter().all(|v| self.safe_schema(v)),
            _ => true,
        }
    }
    fn scrub(&self, v: &Value) -> Value {
        match v {
            Value::Array(xs) => Value::Array(xs.iter().map(|x| self.scrub(x)).collect()),
            Value::Object(obj) => Value::Object(
                obj.iter()
                    .map(|(k, v)| {
                        (
                            self.clean(k),
                            if SECRET.is_match(k) {
                                json!("[redacted]")
                            } else {
                                self.scrub(v)
                            },
                        )
                    })
                    .collect(),
            ),
            Value::String(s) => Value::String(self.clean(s)),
            _ => v.clone(),
        }
    }
    pub fn result(&self, reply: &Value) -> Value {
        let mut out = if reply["isError"] == true {
            failure("tool_error", "MCP 工具返回错误")
        } else {
            json!({"isError":false})
        };
        if !reply["structuredContent"].is_null() {
            out["structuredContent"] = self.scrub(&reply["structuredContent"]);
        }
        let mut content = vec![];
        for item in reply["content"].as_array().into_iter().flatten() {
            let value = match item["type"].as_str() {
                Some("text") => {
                    let s = item["text"].as_str().unwrap_or("");
                    match serde_json::from_str::<Value>(s) {
                        Ok(v)
                            if !reply["structuredContent"].is_null()
                                && reply["structuredContent"] == v =>
                        {
                            continue;
                        }
                        Ok(v) => self.scrub(&v),
                        Err(_) => Value::String(self.clean(s)),
                    }
                }
                Some("audio" | "image" | "resource" | "resource_link") => {
                    let r = item.get("resource").unwrap_or(item);
                    let size = r["size"].as_u64().unwrap_or_else(|| {
                        let raw = r["blob"]
                            .as_str()
                            .or_else(|| r["data"].as_str())
                            .unwrap_or("");
                        let bytes = STANDARD.decode(raw).map_or(0, |v| v.len());
                        (bytes + r["text"].as_str().unwrap_or("").len()) as u64
                    });
                    json!({"bytes":size,"mime":self.clean(r["mimeType"].as_str().unwrap_or(""))})
                }
                _ => continue,
            };
            content.push(value)
        }
        if !content.is_empty() {
            out["content"] = Value::Array(content)
        }
        let bytes = out.to_string();
        if bytes.len() > BUDGET - 2048 {
            out["truncated"] = json!(true);
            out["originalBytes"] = json!(bytes.len());
            out.as_object_mut().unwrap().remove("content");
            if out.to_string().len() > BUDGET - 2048 {
                out.as_object_mut().unwrap().remove("structuredContent");
                out["preview"] = Value::String(bytes[..bytes.floor_char_boundary(6000)].into())
            }
        }
        out
    }
}

/// Public previews must not expose the serialized argument string.
pub fn display_args(name: &str, raw: &str) -> Option<Value> {
    let args = serde_json::from_str::<Value>(raw).ok()?;
    if !matches!(name, "mcp_search" | "mcp_call") {
        return Some(args);
    }
    let clean = Redactor::default();
    let mut out = json!({});
    for key in ["server", "name", "query", "limit", "cursor"] {
        if let Some(v) = args.get(key) {
            out[key] = clean.scrub(v)
        }
    }
    if let Some(input) = args["arguments_json"].as_str()
        && let Ok(v) = serde_json::from_str::<Value>(input)
        && v.is_object()
    {
        out["arguments"] = clean.scrub(&v)
    }
    Some(out)
}

/// Validate duplicates before the typed deserializer or JSON Schema sees an
/// object. In particular, a repeated name must not change the tool executed.
pub(super) fn unique(raw: &[u8]) -> bool {
    use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
    use std::collections::HashSet;
    struct Check;
    impl<'de> Deserialize<'de> for Check {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_any(Check)
        }
    }
    impl<'de> Visitor<'de> for Check {
        type Value = Check;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("JSON with unique keys")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Check, M::Error> {
            let mut keys = HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if !keys.insert(key) {
                    return Err(serde::de::Error::custom("duplicate key"));
                }
                map.next_value::<Check>()?;
            }
            Ok(Check)
        }
        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Check, S::Error> {
            while seq.next_element::<Check>()?.is_some() {}
            Ok(Check)
        }
        fn visit_str<E>(self, _: &str) -> Result<Check, E> {
            Ok(Check)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Check, E> {
            Ok(Check)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Check, E> {
            Ok(Check)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Check, E> {
            Ok(Check)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Check, E> {
            Ok(Check)
        }
        fn visit_unit<E>(self) -> Result<Check, E> {
            Ok(Check)
        }
    }
    serde_json::from_slice::<Check>(raw).is_ok()
}

pub(super) fn safe_numbers(value: &Value) -> bool {
    match value {
        Value::Number(n) => n
            .as_f64()
            .is_some_and(|n| n.abs() < 9_007_199_254_740_992.0),
        Value::Array(xs) => xs.iter().all(safe_numbers),
        Value::Object(m) => m.values().all(safe_numbers),
        _ => true,
    }
}
