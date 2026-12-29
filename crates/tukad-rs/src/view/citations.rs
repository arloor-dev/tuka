//! Render only the public text projection. Model replay retains its original
//! text, offsets and provider-private bytes.
use regex::Regex;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::LazyLock,
};
use tuka_runtime::message::{Citation, Content, Message, Role};
use url::Url;

static MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new("cite[^]*").unwrap());
static DESTINATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\]\(\s*(?:<([^>]+)>|([^\s)]+))").unwrap());

pub(super) struct Renderer {
    assistant: bool,
    numbers: HashMap<String, usize>,
    linked: HashSet<String>,
}

fn safe(uri: &str) -> bool {
    uri.len() <= 4096
        && !uri
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '\\' | '"'))
        && Url::parse(uri).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.host().is_some()
                && u.username().is_empty()
                && u.password().is_none()
        })
}

impl Renderer {
    pub fn new(message: &Message) -> Self {
        let mut linked = HashSet::new();
        if message.blocks.iter().any(|b| !b.citations.is_empty()) {
            for block in &message.blocks {
                if let Content::Text(t) = &block.content {
                    for cap in DESTINATION.captures_iter(t) {
                        if let Some(link) = cap.get(1).or_else(|| cap.get(2)) {
                            linked.insert(link.as_str().to_owned());
                        }
                    }
                }
            }
        }
        Self {
            assistant: message.role == Role::Assistant,
            numbers: HashMap::new(),
            linked,
        }
    }

    pub fn render<'a>(&mut self, text: &'a str, citations: &[Citation]) -> Cow<'a, str> {
        if !self.assistant {
            return Cow::Borrowed(text);
        }
        if citations.is_empty() {
            return MARKER.replace_all(text, "");
        }
        let mut spans: Vec<_> = citations
            .iter()
            .filter(|c| c.start_index < c.end_index && safe(&c.uri))
            .collect();
        spans.sort_by_key(|c| (c.start_index, c.end_index));
        let offsets: Vec<_> = text
            .char_indices()
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect();
        let mut result = String::new();
        let mut cursor = 0;
        for group in
            spans.chunk_by(|a, b| a.start_index == b.start_index && a.end_index == b.end_index)
        {
            let c = group[0];
            if c.end_index >= offsets.len() || offsets[c.start_index] < cursor {
                continue;
            }
            let (start, end) = (offsets[c.start_index], offsets[c.end_index]);
            result.push_str(&text[cursor..start]);
            let span = &text[start..end];
            let marker = MARKER.is_match(span) && MARKER.replace_all(span, "").trim().is_empty();
            if !marker {
                result.push_str(span)
            }
            let mut seen = HashSet::new();
            for c in group {
                if !seen.insert(&c.uri) || (!marker && self.linked.contains(&c.uri)) {
                    continue;
                }
                let next = self.numbers.len() + 1;
                let number = self.numbers.entry(c.uri.clone()).or_insert(next);
                let title = c
                    .title
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(120)
                    .collect::<String>();
                let suffix = if title.is_empty() {
                    String::new()
                } else {
                    format!(" \"{}\"", title.replace('\\', "\\\\").replace('"', "\\\""))
                };
                if !marker || seen.len() > 1 {
                    result.push(' ')
                }
                result.push_str(&format!("[来源 {number}](<{}>{suffix})", c.uri));
            }
            cursor = end;
        }
        result.push_str(&text[cursor..]);
        Cow::Owned(MARKER.replace_all(&result, "").into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserve_existing_links_and_replace_only_valid_markers() {
        let text = "见[原文](https://example.org/x) citeref";
        let mut block = tuka_runtime::message::Block::from(Content::Text(text.into()));
        let end = text.chars().count();
        let start = text.find('').map(|i| text[..i].chars().count()).unwrap();
        for (a, b, url) in [
            (0, 1, "https://example.org/x"),
            (0, 1, "https://secret@example.org/"),
            (1, usize::MAX, "https://example.org/bad"),
            (start, end, "https://example.org/x"),
        ] {
            block.citations.push(Citation {
                start_index: a,
                end_index: b,
                uri: url.into(),
                title: String::new(),
            });
        }
        let message = Message {
            role: Role::Assistant,
            blocks: vec![block],
        };
        let rendered = Renderer::new(&message).render(text, &message.blocks[0].citations);
        assert_eq!(
            rendered,
            "见[原文](https://example.org/x) [来源 1](<https://example.org/x>)"
        );
    }
}
