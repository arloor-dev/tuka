use super::sources::{self, Sources};
use crate::{Profile, wire};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use tuka_runtime::{
    Error, Generation, Preview, Result, Stream, Usage,
    message::{Block, Content},
};

#[derive(Default)]
struct Item {
    value: Value,
    text: BTreeMap<u64, String>,
    // Gateways can stream both representations of a single reasoning item.
    preview_from_summary: Option<bool>,
    arguments: String,
    closed: bool,
    args_done: bool,
}
impl Item {
    fn merge(&mut self, mut item: Value, completed: bool) -> Result<()> {
        let fields = item.as_object_mut().ok_or(Error::Protocol)?;
        if let Some(previous) = self.value.as_object() {
            for (k, v) in previous {
                if matches!(k.as_str(), "id" | "type" | "call_id" | "name")
                    && v.as_str().is_some_and(|s| !s.is_empty())
                    && fields.get(k).is_some_and(|x| x != v)
                {
                    return Err(Error::Protocol);
                }
                if !fields.contains_key(k) {
                    fields.insert(k.clone(), v.clone());
                }
            }
        }
        if completed {
            let key = if item["type"] == "custom_tool_call" {
                "input"
            } else {
                "arguments"
            };
            if self.closed
                && self.value[key].as_str().is_some_and(|v| !v.is_empty())
                && self.value[key] != item[key]
            {
                return Err(Error::Protocol);
            }
            if !self.arguments.is_empty() {
                if item[key]
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s != self.arguments)
                {
                    return Err(Error::Protocol);
                }
                item[key] = json!(self.arguments);
            }
            self.closed = true;
        }
        self.value = item;
        Ok(())
    }
    fn message(&self) -> Result<String> {
        let mut text = String::new();
        if let Some(parts) = self.value["content"].as_array() {
            for part in parts {
                if let Some(t) = part["text"].as_str().or_else(|| part["refusal"].as_str()) {
                    text.push_str(t);
                }
            }
        } else if let Some(t) = self.value["content"].as_str() {
            text += t;
        }
        if text.is_empty() {
            text.extend(self.text.values().map(String::as_str));
        }
        Ok(text)
    }
}

pub struct Decoder {
    profile: Profile,
    items: BTreeMap<u64, Item>,
    usage: Usage,
    complete: bool,
    // Stream indexes can be sparse. The final array may omit some of them.
    indexes: HashMap<String, u64>,
    last_reasoning: Option<(u64, u64)>,
    sources: Sources,
    pub(crate) doubao: bool,
    transient: Option<String>,
}
impl Decoder {
    pub fn new(profile: Profile) -> Self {
        Self {
            profile,
            items: BTreeMap::new(),
            usage: Usage::default(),
            complete: false,
            indexes: HashMap::new(),
            last_reasoning: None,
            sources: Sources::default(),
            doubao: false,
            transient: None,
        }
    }
    fn resolve(
        &mut self,
        index: Option<u64>,
        id: Option<&str>,
        terminal: Option<u64>,
    ) -> Result<u64> {
        let id = id.filter(|s| !s.is_empty());
        let known = id.and_then(|key| self.indexes.get(key)).copied();
        if index.is_some() && known.is_some() && index != known {
            return Err(Error::Protocol);
        }
        let i = index.or(known).or(terminal).unwrap_or(0);
        if i > 65535 {
            return Err(Error::Protocol);
        }
        if let Some(id) = id {
            let item = self.items.entry(i).or_default();
            if item.value["id"].as_str().is_some_and(|s| s != id) {
                return Err(Error::Protocol);
            }
            if known.is_none() {
                self.indexes.insert(id.to_owned(), i);
                item.value["id"] = json!(id);
            }
        }
        Ok(i)
    }
    pub(super) fn empty_after(&self, search: &str, last: &str) -> bool {
        let (Some(&a), Some(&b)) = (self.indexes.get(search), self.indexes.get(last)) else {
            return false;
        };
        a < b
            && self
                .items
                .range(a..)
                .all(|(_, item)| item.text.values().all(|t| t.trim().is_empty()))
    }

    pub fn event(&mut self, data: Value, preview: &mut Stream<'_>) -> Result<bool> {
        if self.complete {
            return Err(Error::Protocol);
        }
        let event = data["type"].as_str().unwrap_or_default();
        let explicit = data
            .get("output_index")
            .map(|v| v.as_u64().ok_or(Error::Protocol))
            .transpose()?;
        let id = data["item_id"]
            .as_str()
            .or_else(|| data["item"]["id"].as_str());
        let index = self.resolve(explicit, id, None)?;
        let delta = data["delta"].as_str().unwrap_or_default();
        match event {
            "error" | "response.failed" => {
                return Err(wire::classify(
                    data.pointer("/response/error").unwrap_or(&data),
                ));
            }
            "response.incomplete" | "response.cancelled" => {
                return Err(incomplete(&data["response"]));
            }
            _ if event.is_empty() && data["status"] == "incomplete" => {
                return Err(incomplete(&data));
            }
            _ if event.is_empty() && data["status"] == "failed" => {
                return Err(wire::classify(&data["error"]));
            }
            "response.output_item.added" | "response.output_item.done" => {
                let item = self.items.entry(index).or_default();
                if item.closed && event.ends_with(".added") {
                    return Err(Error::Protocol);
                }
                self.sources.item(&data["item"]);
                item.merge(data["item"].clone(), event.ends_with(".done"))?;
            }
            "response.function_call_arguments.delta" | "response.custom_tool_call_input.delta" => {
                let item = self.items.entry(index).or_default();
                if item.closed || item.args_done {
                    return Err(Error::Protocol);
                }
                item.arguments.push_str(delta);
                preview(Preview::Tool {
                    index: index as usize,
                    name: item.value["name"].as_str().unwrap_or_default().into(),
                    arguments: delta.into(),
                })?;
            }
            "response.function_call_arguments.done" | "response.custom_tool_call_input.done" => {
                let item = self.items.entry(index).or_default();
                let key = if event.contains("function_call") {
                    "arguments"
                } else {
                    "input"
                };
                let args = data[key].as_str().ok_or(Error::Protocol)?;
                if !item.arguments.is_empty() && args != item.arguments {
                    return Err(Error::Protocol);
                }
                item.arguments = args.into();
                item.args_done = true;
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                self.last_reasoning = None;
                let item = self.items.entry(index).or_default();
                let part = data["content_index"].as_u64().unwrap_or(0);
                item.text.entry(part).or_default().push_str(delta);
                preview(Preview::Text(delta.into()))?;
            }
            "response.output_text.done" | "response.refusal.done" => {
                let item = self.items.entry(index).or_default();
                let text = data["text"]
                    .as_str()
                    .or_else(|| data["refusal"].as_str())
                    .ok_or(Error::Protocol)?;
                let seen = item
                    .text
                    .entry(data["content_index"].as_u64().unwrap_or(0))
                    .or_default();
                if !seen.is_empty() && text != seen {
                    return Err(Error::Protocol);
                }
                if seen.is_empty() && !text.is_empty() {
                    self.last_reasoning = None;
                    seen.push_str(text);
                    preview(Preview::Text(text.into()))?
                }
            }
            "response.output_text.annotation.added" => {
                if data["annotation"]["type"] == "url_citation" {
                    self.sources.add(&data["annotation"])
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta"
                if !delta.is_empty() =>
            {
                let summary = event == "response.reasoning_summary_text.delta";
                if matches!(self.profile, Profile::Compatible | Profile::OpenCode) {
                    let item = self.items.entry(index).or_default();
                    if item.preview_from_summary.is_none() && delta.trim().is_empty() {
                        return Ok(false);
                    }
                    if *item.preview_from_summary.get_or_insert(summary) != summary {
                        return Ok(false);
                    }
                } else if !summary && !matches!(self.profile, Profile::Deepseek | Profile::Grok) {
                    return Ok(false);
                }
                let part = (index, data["summary_index"].as_u64().unwrap_or(0));
                let new_part = self
                    .last_reasoning
                    .replace(part)
                    .is_some_and(|last| last != part);
                preview(Preview::Reasoning(if new_part {
                    format!("\n\n{delta}")
                } else {
                    delta.into()
                }))?;
            }
            "response.completed" => {
                self.terminal(&data["response"])?;
                return Ok(true);
            }
            _ if data["output"].is_array() && data["status"] == "completed" => {
                self.terminal(&data)?;
                return Ok(true);
            }
            _ => (),
        }
        Ok(false)
    }

    fn terminal(&mut self, response: &Value) -> Result<()> {
        if !response.is_object()
            || response["status"]
                .as_str()
                .is_some_and(|s| s != "completed")
        {
            return Err(Error::Protocol);
        }
        if !response["error"].is_null() {
            return Err(wire::classify(&response["error"]));
        }
        self.usage = wire::usage(&response["usage"]);
        if let Some(output) = response["output"].as_array() {
            if output.len() > 65536 {
                return Err(Error::Protocol);
            }
            let mut aligned = std::collections::HashSet::new();
            for (i, item) in output.iter().enumerate() {
                let index = self.resolve(None, item["id"].as_str(), Some(i as u64))?;
                if !aligned.insert(index) {
                    return Err(Error::Protocol);
                }
                self.sources.item(item);
                self.items
                    .entry(index)
                    .or_default()
                    .merge(item.clone(), true)?;
            }
            if self.doubao {
                self.transient = sources::transient(response, self);
            }
        }
        self.sources.citations(response);
        self.complete = true;
        Ok(())
    }

    pub fn finish(self, provider: &str) -> Result<Generation> {
        if !self.complete {
            return Err(Error::Truncated);
        }
        let mut blocks = Vec::new();
        let mut reasoning = HashMap::new();
        for (_, item) in self.items {
            let raw = &item.value;
            let kind = raw["type"].as_str().unwrap_or("");
            if !item.closed
                && (!item.arguments.is_empty()
                    || matches!(kind, "function_call" | "custom_tool_call"))
            {
                return Err(Error::Truncated);
            }
            let block = match kind {
                "message" | "" if kind == "message" || !item.text.is_empty() => {
                    if raw["role"].as_str().is_some_and(|r| r != "assistant") {
                        return Err(Error::Protocol);
                    }
                    if raw["status"]
                        .as_str()
                        .is_some_and(|v| !matches!(v, "completed" | "in_progress" | ""))
                    {
                        return Err(incomplete(raw));
                    }
                    let text = item.message()?;
                    if text.is_empty() {
                        continue;
                    }
                    let content = Content::Text(text);
                    let mut block = if raw["role"] == "assistant"
                        && raw["content"].as_array().is_some_and(|a| !a.is_empty())
                    {
                        wire::replay(provider, raw, content)?
                    } else {
                        Block::from(content)
                    };
                    block.citations = sources::annotations(raw);
                    block
                }
                "function_call" | "custom_tool_call" => {
                    let name = wire::as_str(raw, "name")?;
                    let id = wire::as_str(raw, "call_id")?;
                    let custom = kind == "custom_tool_call";
                    if self.profile == Profile::Grok
                        && custom
                        && (matches!(name, "search_images" | "view_image" | "view_x_video")
                            || name.starts_with("x_")
                            || id.starts_with("xs_call-"))
                    {
                        hosted(provider, raw, name)?
                    } else {
                        if raw["status"].as_str().is_some_and(|s| s != "completed") {
                            return Err(Error::Protocol);
                        }
                        let args = if custom {
                            if !self.profile.codex() || name != "apply_patch" {
                                return Err(Error::Unsupported);
                            }
                            json!({"patch":wire::as_str(raw,"input")?}).to_string()
                        } else {
                            if self.profile.codex() && name == "apply_patch" {
                                return Err(Error::Protocol);
                            }
                            wire::as_str(raw, "arguments")?.into()
                        };
                        let call = wire::call(id, name, args)?;
                        wire::replay(provider, raw, Content::Call(call))?
                    }
                }
                "reasoning" => {
                    let encrypted = raw["encrypted_content"].as_str().filter(|s| !s.is_empty());
                    let text = |key: &str, separator: &str| {
                        raw[key]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|p| p["text"].as_str())
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(separator)
                    };
                    let mut display = text("summary", "\n\n");
                    let plain = matches!(
                        self.profile,
                        Profile::Deepseek | Profile::Compatible | Profile::OpenCode | Profile::Grok
                    );
                    if display.is_empty() && plain && encrypted.is_none() {
                        display = text("content", "");
                    }
                    let replayable = encrypted.is_some() && self.profile != Profile::Deepseek
                        || plain && !display.is_empty();
                    if !replayable && display.is_empty() {
                        continue;
                    }
                    let content = if display.is_empty() {
                        Content::Private
                    } else {
                        Content::Reasoning(display)
                    };
                    let block = if replayable {
                        wire::replay(provider, raw, content)?
                    } else {
                        Block::from(content)
                    };
                    // Last snapshot replaces an earlier version at its first position.
                    if let Some(key) = raw["id"].as_str().filter(|s| !s.is_empty()).or(encrypted) {
                        if let Some(&index) = reasoning.get(key) {
                            blocks[index] = block;
                            continue;
                        }
                        reasoning.insert(key.to_owned(), blocks.len());
                    }
                    block
                }
                "web_search_call" => hosted(provider, raw, "web_search")?,
                "x_search_call" | "code_interpreter_call" if self.profile == Profile::Grok => {
                    hosted(provider, raw, kind.trim_end_matches("_call"))?
                }
                // A sparse terminal array may omit a preview-only item.
                "" if !item.closed && (raw.is_null() || item.preview_from_summary.is_some()) => {
                    continue;
                }
                "compaction" => continue,
                _ => return Err(Error::Unsupported),
            };
            blocks.push(block);
        }
        // Adjacent reasoning items render in the same panel. Separate them
        // after snapshot deduplication, leaving the replay bytes untouched.
        let mut previous_reasoning = false;
        for block in &mut blocks {
            if let Content::Reasoning(text) = &mut block.content {
                if previous_reasoning {
                    text.insert_str(0, "\n\n");
                }
                previous_reasoning = true;
            } else {
                previous_reasoning = false;
            }
        }
        if let Some(note) = self.sources.bounded() {
            blocks.push(Content::SourceNote(note).into())
        }
        let mut generation = wire::finish(blocks, self.usage)?;
        if let Some(note) = self.transient {
            generation.continue_search(note)?
        }
        Ok(generation)
    }
}

fn hosted(provider: &str, item: &Value, name: &str) -> Result<Block> {
    wire::replay(
        provider,
        item,
        Content::Hosted {
            id: wire::as_str(item, "id")?.into(),
            name: name.into(),
            status: item["status"].as_str().unwrap_or("completed").to_owned(),
        },
    )
}
fn incomplete(response: &Value) -> Error {
    match response
        .pointer("/incomplete_details/reason")
        .and_then(Value::as_str)
    {
        Some("max_output_tokens" | "max_tokens") => Error::OutputLimit,
        _ => Error::Rejected,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn summary_boundaries_match_live_and_committed_display_without_changing_replay() {
        let mut decoder = Decoder::new(Profile::Oauth);
        let mut live = String::new();
        for (output, summary, delta) in [
            (0, 0, "First"),
            (0, 0, " step"),
            (0, 1, "Second"),
            (1, 0, "Third"),
        ] {
            decoder
                .event(
                    json!({"type":"response.reasoning_summary_text.delta","output_index":output,
                "summary_index":summary,"delta":delta}),
                    &mut |part| {
                        if let Preview::Reasoning(text) = part {
                            live.push_str(&text);
                        }
                        Ok(())
                    },
                )
                .unwrap();
        }
        let first = json!({"type":"reasoning","id":"r1","encrypted_content":"fixture-1",
            "summary":[{"text":"First step"},{"text":"Second"}]});
        let second = json!({"type":"reasoning","id":"r2","encrypted_content":"fixture-2",
            "summary":[{"text":"Third"}]});
        decoder
            .terminal(&json!({"status":"completed","output":[first,second]}))
            .unwrap();
        let generation = decoder.finish("test").unwrap();
        let displayed = generation
            .blocks
            .iter()
            .filter_map(|b| match &b.content {
                Content::Reasoning(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(live, "First step\n\nSecond\n\nThird");
        assert_eq!(displayed, live);
        for (block, original) in generation.blocks.iter().zip([first, second]) {
            assert_eq!(wire::raw(block.replay.as_ref().unwrap()).unwrap(), original);
        }
    }
    #[test]
    fn gateway_previews_use_one_source_per_reasoning_item() {
        for profile in [Profile::Compatible, Profile::OpenCode] {
            let mut decoder = Decoder::new(profile);
            let mut live = String::new();
            for (index, source, delta) in [
                (0, "text", "   "),
                (0, "summary_text", "First"),
                (0, "text", "First"),
                (0, "summary_text", " step"),
                (1, "text", "Second"),
                (1, "summary_text", "Second"),
            ] {
                decoder.event(
                    json!({"type":format!("response.reasoning_{source}.delta"), "output_index":index, "delta":delta}),
                    &mut |part| {
                        if let Preview::Reasoning(text) = part { live.push_str(&text); }
                        Ok(())
                    },
                ).unwrap();
            }
            assert_eq!(live, "First step\n\nSecond");
            let answer = json!({"type":"message","role":"assistant",
                "content":[{"type":"output_text","text":"done"}]});
            decoder
                .terminal(&json!({"status":"completed","output":[answer]}))
                .unwrap();
            let generation = decoder.finish("test").unwrap();
            assert_eq!(generation.blocks.len(), 1);
            assert!(matches!(&generation.blocks[0].content, Content::Text(t) if t == "done"));
        }
    }
    #[test]
    fn sparse_stream_never_rebinds_call_arguments() {
        let mut d = Decoder::new(Profile::Compatible);
        let call = json!({"type":"function_call","id":"item","call_id":"call","name":"Read"});
        let mut noop = |_| Ok(());
        d.event(
            json!({"type":"response.output_item.added","output_index":4,"item":call}),
            &mut noop,
        )
        .unwrap();
        d.event(
            json!({"type":"response.function_call_arguments.delta","item_id":"item","delta":"{}"}),
            &mut noop,
        )
        .unwrap();
        assert_eq!(d.event(json!({"type":"response.function_call_arguments.delta","item_id":"another","output_index":4,"delta":"{}"}),&mut noop),Err(Error::Protocol));
        d.event(
            json!({"type":"response.completed","response":{"status":"completed","output":[call]}}),
            &mut noop,
        )
        .unwrap();
        let answer = d.finish("test").unwrap();
        assert_eq!(answer.blocks.len(), 1);
        assert!(
            matches!(&answer.blocks[0].content,Content::Call(c) if c.id.0=="call"&&c.arguments=="{}")
        );
    }
    #[test]
    fn completed_search_keeps_only_bounded_sources() {
        let mut d = Decoder::new(Profile::Compatible);
        d.doubao = true;
        d.event(json!({"type":"response.completed","response":{"status":"completed","id":"resp","output":[
            {"id":"search","type":"web_search_call","status":"completed","action":{"sources":[{"url":"https://example.org/"}]}},
            {"id":"final","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"","annotations":[
                {"type":"url_citation","url":"https://example.org/","title":"  short   title ","summary":"temporary content"},
                {"type":"url_citation","url":"file:///etc/passwd","summary":"untrusted"}
            ]}]}
        ]}}),&mut |_|Ok(())).unwrap();
        let answer = d.finish("test").unwrap();
        assert_eq!(answer.finish, tuka_runtime::Finish::Search);
        assert!(
            matches!(&answer.blocks[1].content,Content::SourceNote(t) if t.contains("short title")&&!t.contains("temporary")&&!t.contains("file:"))
        );
        for block in answer.blocks {
            if let Some(r) = block.replay {
                assert!(!String::from_utf8_lossy(&r.bytes).contains("temporary"))
            }
        }
    }
}
