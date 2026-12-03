use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, PartialEq)]
pub enum InlineSpan {
    Text(String),
    Code(String),
    Strong(String),
    Emphasis(String),
    Strikethrough(String),
    Link { label: String, url: String },
    Image { alt: String, url: String },
    LineBreak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MdBlock {
    Heading {
        level: u8,
        spans: Vec<InlineSpan>,
    },
    Paragraph {
        spans: Vec<InlineSpan>,
    },
    CodeBlock {
        language: String,
        code: String,
    },
    BlockQuote {
        spans: Vec<InlineSpan>,
    },
    List {
        ordered: bool,
        items: Vec<Vec<InlineSpan>>,
    },
    Table {
        headers: Vec<String>,
        alignments: Vec<CellAlign>,
        rows: Vec<Vec<String>>,
    },
    ThematicBreak,
}

/// Incremental block-level Markdown document.
///
/// While streaming tokens arrive, already-closed top-level blocks are frozen
/// inside `committed` and never re-parsed; only the trailing open buffer is
/// parsed for live display.
#[derive(Debug, Clone, Default)]
pub struct IncrementalMarkdownDoc {
    raw_full: String,
    committed_offset: usize,
    committed: Vec<MdBlock>,
    tail: Vec<MdBlock>,
    parse_calls_on_committed: usize,
}

impl IncrementalMarkdownDoc {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_complete(markdown: &str) -> Self {
        let mut doc = Self::new();
        doc.replace_all(markdown);
        doc
    }

    /// Replaces the document cleanly (used when a canonical non-partial event arrives).
    pub fn replace_all(&mut self, markdown: &str) {
        if self.raw_full == markdown {
            self.finalize();
            return;
        }
        self.raw_full = markdown.to_string();
        self.committed_offset = self.raw_full.len();
        self.committed = parse_blocks(markdown);
        self.tail.clear();
    }

    /// Appends a streaming delta and only parses newly closed blocks + active tail.
    pub fn push_delta(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.raw_full.push_str(delta);
        self.advance_committed_boundary();
        let active_slice = &self.raw_full[self.committed_offset..];
        self.tail = if active_slice.trim().is_empty() {
            Vec::new()
        } else {
            parse_blocks(active_slice)
        };
    }

    /// Freezes any remaining tail into `committed` once streaming completes.
    pub fn finalize(&mut self) {
        if self.committed_offset < self.raw_full.len() {
            let slice = &self.raw_full[self.committed_offset..];
            if !slice.trim().is_empty() {
                self.committed.extend(parse_blocks(slice));
                self.parse_calls_on_committed += 1;
            }
            self.committed_offset = self.raw_full.len();
            self.tail.clear();
        }
    }

    pub fn committed_blocks(&self) -> &[MdBlock] {
        &self.committed
    }

    pub fn tail_blocks(&self) -> &[MdBlock] {
        &self.tail
    }

    pub fn all_blocks(&self) -> impl Iterator<Item = &MdBlock> {
        self.committed.iter().chain(self.tail.iter())
    }

    pub fn raw_text(&self) -> &str {
        &self.raw_full
    }

    /// Finds safe top-level block boundaries (`\n\n` outside fenced code blocks)
    /// so completed blocks can be committed once and never re-parsed.
    fn advance_committed_boundary(&mut self) {
        let remainder = &self.raw_full[self.committed_offset..];
        let Some(split_rel) = find_safe_commit_offset(remainder) else {
            return;
        };
        if split_rel == 0 {
            return;
        }
        let closed_chunk = &remainder[..split_rel];
        if !closed_chunk.trim().is_empty() {
            self.committed.extend(parse_blocks(closed_chunk));
            self.parse_calls_on_committed += 1;
        }
        self.committed_offset += split_rel;
    }
}

/// Scans `text` line-by-line tracking fenced code blocks (``` / ~~~) and returns
/// the byte offset right after the last blank-line block separator outside any
/// open fence.
fn find_safe_commit_offset(text: &str) -> Option<usize> {
    let mut in_fence: Option<(char, usize)> = None;
    let mut last_safe: Option<usize> = None;
    let mut offset = 0usize;
    let mut prev_non_empty = false;

    for raw_line in text.split_inclusive('\n') {
        let line_len = raw_line.len();
        let trimmed = raw_line.trim();

        if let Some((fence_char, fence_len)) = in_fence {
            if is_closing_fence(trimmed, fence_char, fence_len) {
                in_fence = None;
                prev_non_empty = true;
            }
        } else if let Some(opened) = parse_opening_fence(trimmed) {
            in_fence = Some(opened);
            prev_non_empty = true;
        } else if trimmed.is_empty() && raw_line.ends_with('\n') {
            if prev_non_empty {
                last_safe = Some(offset + line_len);
                prev_non_empty = false;
            }
        } else {
            prev_non_empty = true;
        }

        offset += line_len;
    }
    last_safe
}

fn parse_opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count >= 3 {
        Some((first, count))
    } else {
        None
    }
}

fn is_closing_fence(trimmed: &str, fence_char: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

pub fn parse_blocks(markdown: &str) -> Vec<MdBlock> {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);

    let parser = Parser::new_ext(markdown, opts);
    let mut blocks = Vec::new();

    let mut in_heading: Option<u8> = None;
    let mut in_paragraph = false;
    let mut in_blockquote = false;
    let mut in_code_block: Option<(String, String)> = None;
    let mut in_list: Option<(bool, Vec<Vec<InlineSpan>>)> = None;
    let mut in_list_item = false;

    let mut in_table = false;
    let mut table_aligns: Vec<CellAlign> = Vec::new();
    let mut table_headers: Vec<String> = Vec::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut in_table_head = false;
    let mut current_row: Vec<String> = Vec::new();
    let mut current_cell = String::new();
    let mut in_table_cell = false;

    let mut current_spans: Vec<InlineSpan> = Vec::new();
    let mut strong_depth = 0usize;
    let mut em_depth = 0usize;
    let mut strike_depth = 0usize;
    let mut active_link: Option<(String, String)> = None;
    let mut active_image: Option<(String, String)> = None;

    for event in parser {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    in_heading = Some(heading_level_u8(level));
                    current_spans.clear();
                }
                Tag::Paragraph => {
                    if !in_list_item && !in_blockquote {
                        in_paragraph = true;
                        current_spans.clear();
                    }
                }
                Tag::BlockQuote(_) => {
                    in_blockquote = true;
                    current_spans.clear();
                }
                Tag::CodeBlock(kind) => {
                    let lang = match kind {
                        CodeBlockKind::Fenced(info) => {
                            info.split_whitespace().next().unwrap_or("").to_string()
                        }
                        CodeBlockKind::Indented => String::new(),
                    };
                    in_code_block = Some((lang, String::new()));
                }
                Tag::List(start) => {
                    in_list = Some((start.is_some(), Vec::new()));
                }
                Tag::Item => {
                    in_list_item = true;
                    current_spans.clear();
                }
                Tag::Table(aligns) => {
                    in_table = true;
                    table_aligns = aligns
                        .into_iter()
                        .map(|a| match a {
                            Alignment::Center => CellAlign::Center,
                            Alignment::Right => CellAlign::Right,
                            _ => CellAlign::Left,
                        })
                        .collect();
                    table_headers.clear();
                    table_rows.clear();
                }
                Tag::TableHead => {
                    in_table_head = true;
                    current_row.clear();
                }
                Tag::TableRow => {
                    current_row.clear();
                }
                Tag::TableCell => {
                    in_table_cell = true;
                    current_cell.clear();
                }
                Tag::Strong => strong_depth += 1,
                Tag::Emphasis => em_depth += 1,
                Tag::Strikethrough => strike_depth += 1,
                Tag::Link { dest_url, .. } => {
                    active_link = Some((String::new(), dest_url.to_string()));
                }
                Tag::Image { dest_url, .. } => {
                    active_image = Some((String::new(), dest_url.to_string()));
                }
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::Heading(_) => {
                    if let Some(level) = in_heading.take() {
                        blocks.push(MdBlock::Heading {
                            level,
                            spans: std::mem::take(&mut current_spans),
                        });
                    }
                }
                TagEnd::Paragraph => {
                    if in_paragraph {
                        in_paragraph = false;
                        if !current_spans.is_empty() {
                            blocks.push(MdBlock::Paragraph {
                                spans: std::mem::take(&mut current_spans),
                            });
                        }
                    } else if in_blockquote && !current_spans.is_empty() {
                        current_spans.push(InlineSpan::LineBreak);
                    }
                }
                TagEnd::BlockQuote(_) => {
                    in_blockquote = false;
                    if !current_spans.is_empty() {
                        blocks.push(MdBlock::BlockQuote {
                            spans: std::mem::take(&mut current_spans),
                        });
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some((language, code)) = in_code_block.take() {
                        blocks.push(MdBlock::CodeBlock { language, code });
                    }
                }
                TagEnd::Item => {
                    in_list_item = false;
                    if let Some((_, ref mut items)) = in_list {
                        items.push(std::mem::take(&mut current_spans));
                    }
                }
                TagEnd::List(_) => {
                    if let Some((ordered, items)) = in_list.take() {
                        if !items.is_empty() {
                            blocks.push(MdBlock::List { ordered, items });
                        }
                    }
                }
                TagEnd::TableCell => {
                    in_table_cell = false;
                    current_row.push(std::mem::take(&mut current_cell));
                }
                TagEnd::TableHead => {
                    in_table_head = false;
                    table_headers = std::mem::take(&mut current_row);
                }
                TagEnd::TableRow => {
                    if !in_table_head && !current_row.is_empty() {
                        table_rows.push(std::mem::take(&mut current_row));
                    }
                }
                TagEnd::Table => {
                    in_table = false;
                    blocks.push(MdBlock::Table {
                        headers: std::mem::take(&mut table_headers),
                        alignments: std::mem::take(&mut table_aligns),
                        rows: std::mem::take(&mut table_rows),
                    });
                }
                TagEnd::Strong => strong_depth = strong_depth.saturating_sub(1),
                TagEnd::Emphasis => em_depth = em_depth.saturating_sub(1),
                TagEnd::Strikethrough => strike_depth = strike_depth.saturating_sub(1),
                TagEnd::Link => {
                    if let Some((label, url)) = active_link.take() {
                        let shown = if label.is_empty() { url.clone() } else { label };
                        current_spans.push(InlineSpan::Link { label: shown, url });
                    }
                }
                TagEnd::Image => {
                    if let Some((alt, url)) = active_image.take() {
                        current_spans.push(InlineSpan::Image { alt, url });
                    }
                }
                _ => {}
            },
            Event::Text(text) => {
                if let Some((_, ref mut code)) = in_code_block {
                    code.push_str(&text);
                } else if in_table && in_table_cell {
                    current_cell.push_str(&text);
                } else if let Some((ref mut alt, _)) = active_image {
                    alt.push_str(&text);
                } else if let Some((ref mut label, _)) = active_link {
                    label.push_str(&text);
                } else if strike_depth > 0 {
                    current_spans.push(InlineSpan::Strikethrough(text.to_string()));
                } else if strong_depth > 0 {
                    current_spans.push(InlineSpan::Strong(text.to_string()));
                } else if em_depth > 0 {
                    current_spans.push(InlineSpan::Emphasis(text.to_string()));
                } else {
                    current_spans.push(InlineSpan::Text(text.to_string()));
                }
            }
            Event::Code(code) => {
                if in_table && in_table_cell {
                    current_cell.push('`');
                    current_cell.push_str(&code);
                    current_cell.push('`');
                } else if let Some((ref mut label, _)) = active_link {
                    label.push_str(&code);
                } else {
                    current_spans.push(InlineSpan::Code(code.to_string()));
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if in_table && in_table_cell {
                    current_cell.push(' ');
                } else if let Some((_, ref mut code)) = in_code_block {
                    code.push('\n');
                } else {
                    current_spans.push(InlineSpan::LineBreak);
                }
            }
            Event::Rule => {
                blocks.push(MdBlock::ThematicBreak);
            }
            Event::TaskListMarker(checked) => {
                current_spans.push(InlineSpan::Text(
                    if checked { "[x] " } else { "[ ] " }.into(),
                ));
            }
            _ => {}
        }
    }
    blocks
}

fn heading_level_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_streaming_matches_oneshot_parse_including_gfm_table_and_code() {
        let full = "# 标题\n\n第一段包含 **加粗** 和 `code`。\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n| 指标 | 数值 |\n| --- | ---: |\n| 延迟 | 12ms |\n| QPS | 1200 |\n\n最后一段总结。";

        let mut doc = IncrementalMarkdownDoc::new();
        for ch in full.chars() {
            let mut s = String::new();
            s.push(ch);
            doc.push_delta(&s);
        }
        // Before finalize, earlier blocks must already be committed incrementally.
        assert!(
            doc.committed_blocks().len() >= 4,
            "expected heading/paragraph/code/table committed before finalize, got {}",
            doc.committed_blocks().len()
        );

        doc.finalize();
        let streamed: Vec<MdBlock> = doc.all_blocks().cloned().collect();
        let oneshot = parse_blocks(full);
        assert_eq!(streamed, oneshot);

        // Ensure GFM table parsed into native Table block.
        assert!(streamed.iter().any(|b| matches!(
            b,
            MdBlock::Table { headers, rows, .. } if headers == &["指标", "数值"] && rows.len() == 2
        )));
    }
}
