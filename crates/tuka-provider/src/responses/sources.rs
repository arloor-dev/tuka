//! Bounded search references for replay. Rich search summaries are used by
//! one generation only, under the host's explicit Doubao web search declaration.
use reqwest::Url;
use serde::Serialize;
use serde_json::Value;

use tuka_runtime::SEARCH_SOURCES_PREFIX as PREFIX;

#[derive(Default, Serialize)]
struct Source {
    url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    summary: String,
}

#[derive(Default)]
pub(crate) struct Sources(Vec<Source>);

pub(crate) fn valid(raw: &str) -> bool {
    raw.len() <= 4096
        && !raw.chars().any(|c| c.is_whitespace() || c.is_control())
        && Url::parse(raw).is_ok_and(|u| {
            matches!(u.scheme(), "https" | "http")
                && u.host().is_some()
                && u.username().is_empty()
                && u.password().is_none()
        })
}

/// Responses annotations are local to each output_text part. The
/// durable message combines adjacent parts in a single text block.
pub(super) fn annotations(item: &Value) -> Vec<tuka_runtime::message::Citation> {
    let mut out = Vec::new();
    let mut offset = 0;
    for part in item["content"].as_array().into_iter().flatten() {
        let count = part["text"]
            .as_str()
            .or_else(|| part["refusal"].as_str())
            .unwrap_or_default()
            .chars()
            .count();
        for a in part["annotations"].as_array().into_iter().flatten() {
            if out.len() >= 128 {
                return out;
            }
            if a["type"] != "url_citation" {
                continue;
            }
            let (Some(start), Some(end), Some(uri)) = (
                a["start_index"].as_u64(),
                a["end_index"].as_u64(),
                a["url"].as_str().map(str::trim),
            ) else {
                continue;
            };
            if start >= end || end > count as u64 || !valid(uri) {
                continue;
            }
            out.push(tuka_runtime::message::Citation {
                start_index: offset + start as usize,
                end_index: offset + end as usize,
                uri: uri.into(),
                title: a["title"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(160)
                    .collect(),
            });
        }
        offset += count;
    }
    out
}

// json.Marshal in the existing bridge uses HTML-safe encoding.
fn note(sources: &[Source]) -> Option<String> {
    if sources.is_empty() {
        return None;
    }
    let body = serde_json::to_string(sources)
        .ok()?
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    Some(format!("{PREFIX}{body}"))
}

impl Sources {
    pub(crate) fn add(&mut self, value: &Value) {
        let Some(url) = value
            .as_str()
            .or_else(|| value["url"].as_str())
            .map(str::trim)
            .filter(|s| valid(s))
        else {
            return;
        };
        let title = || {
            value["title"]
                .as_str()
                .unwrap_or("")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(160)
                .collect::<String>()
        };
        if let Some(prev) = self.0.iter_mut().find(|s| s.url == url) {
            if prev.title.is_empty() {
                prev.title = title()
            }
        } else if self.0.len() < 64 {
            self.0.push(Source {
                url: url.into(),
                title: title(),
                summary: String::new(),
            })
        }
    }

    pub fn item(&mut self, item: &Value) {
        match item["type"].as_str() {
            Some("web_search_call" | "x_search_call" | "custom_tool_call") => {
                self.add(&item["action"]["url"]);
                for s in [&item["action"]["sources"], &item["results"]]
                    .into_iter()
                    .filter_map(Value::as_array)
                    .flatten()
                {
                    self.add(s)
                }
            }
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    for a in part["annotations"].as_array().into_iter().flatten() {
                        if a["type"] == "url_citation" {
                            self.add(a)
                        }
                    }
                }
            }
            _ => (),
        }
    }
    pub fn citations(&mut self, response: &Value) {
        for v in response["citations"].as_array().into_iter().flatten() {
            self.add(v)
        }
    }
    pub fn bounded(self) -> Option<String> {
        let mut remaining = 16 << 10;
        let mut out = vec![];
        for source in self.0 {
            let cost = note(std::slice::from_ref(&source))?.len() - PREFIX.len() - 1;
            if cost < remaining {
                remaining -= cost;
                out.push(source)
            }
        }
        note(&out)
    }
}

/// Require the complete, unambiguous terminal search shape. In particular,
/// never repeat a local tool, a refusal or any post-search answer.
pub(super) fn transient(response: &Value, decoder: &super::decoder::Decoder) -> Option<String> {
    if response["status"] != "completed"
        || !response["incomplete_details"].is_null()
        || response["id"].as_str()?.is_empty()
    {
        return None;
    }
    let output = response["output"].as_array()?;
    let last = output.last()?;
    if last["type"] != "message" || last["id"].as_str()?.is_empty() {
        return None;
    }
    let mut after = false;
    let mut results = vec![];
    for (offset, raw) in output.iter().rev().enumerate() {
        match raw["type"].as_str()? {
            "web_search_call"
                if raw["status"] == "completed" && !raw["id"].as_str()?.is_empty() =>
            {
                if !after && !decoder.empty_after(raw["id"].as_str()?, last["id"].as_str()?) {
                    return None;
                }
                after = true;
            }
            "message" if raw["status"] == "completed" && raw["role"] == "assistant" => {
                let parts = raw["content"].as_array()?;
                if parts.is_empty() {
                    return None;
                }
                for part in parts {
                    if part["type"] != "output_text"
                        || (!after && !part["text"].as_str()?.trim().is_empty())
                    {
                        return None;
                    }
                    if offset != 0 {
                        continue;
                    }
                    for a in part["annotations"].as_array().into_iter().flatten() {
                        let url = a["url"].as_str().unwrap_or("").trim();
                        if a["type"] == "url_citation" && valid(url) {
                            results.push(Source {
                                url: url.into(),
                                title: a["title"].as_str().unwrap_or("").into(),
                                summary: a["summary"].as_str().unwrap_or("").into(),
                            })
                        }
                    }
                }
            }
            "reasoning" => (),
            _ => return None,
        }
    }
    if !after {
        return None;
    }
    note(&results)
}
