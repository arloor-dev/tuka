use std::borrow::Cow;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use gpui::SharedString;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use reqwest::Url;
use sha2::{Digest as _, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineStyle {
    Plain,
    Strong,
    Emphasis,
    Strikethrough,
}

impl InlineStyle {
    fn current(strong: usize, emphasis: usize, strike: usize) -> Self {
        if strike > 0 {
            Self::Strikethrough
        } else if strong > 0 {
            Self::Strong
        } else if emphasis > 0 {
            Self::Emphasis
        } else {
            Self::Plain
        }
    }

    fn text(self, text: String) -> InlineSpan {
        match self {
            Self::Plain => InlineSpan::Text(text),
            Self::Strong => InlineSpan::Strong(text),
            Self::Emphasis => InlineSpan::Emphasis(text),
            Self::Strikethrough => InlineSpan::Strikethrough(text),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum InlineSpan {
    Text(String),
    Code(String),
    Strong(String),
    Emphasis(String),
    Strikethrough(String),
    Link {
        label: String,
        url: String,
        style: InlineStyle,
    },
    Image {
        alt: String,
        url: String,
    },
    LineBreak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeTokenKind {
    Comment,
    String,
    Keyword,
    Number,
}

/// Frozen blocks share their GPUI text directly. Only a live literal fence
/// needs an appendable buffer; previous frames can retain their copy snapshot.
#[derive(Debug, Clone)]
pub enum CodeText {
    Frozen(
        SharedString,
        #[cfg(feature = "code-highlighting")] Arc<std::sync::OnceLock<[u8; 32]>>,
    ),
    Streaming(Arc<String>),
}

impl CodeText {
    /// Shared by all layout slices. Never digest a streaming delta or an offscreen fence.
    #[cfg(feature = "code-highlighting")]
    pub(crate) fn stable_digest(&self) -> Option<[u8; 32]> {
        match self {
            Self::Frozen(text, digest) => {
                Some(*digest.get_or_init(|| Sha256::digest(text.as_bytes()).into()))
            }
            Self::Streaming(_) => None,
        }
    }

    pub fn shared(&self) -> SharedString {
        match self {
            Self::Frozen(text, ..) => text.clone(),
            Self::Streaming(text) => SharedString::new(text.as_str()),
        }
    }
}

impl std::ops::Deref for CodeText {
    type Target = str;

    fn deref(&self) -> &str {
        match self {
            Self::Frozen(text, ..) => text.as_str(),
            Self::Streaming(text) => text.as_str(),
        }
    }
}

impl PartialEq for CodeText {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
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
        closed: bool,
        language: String,
        code: CodeText,
        line_count: usize,
        tokens: Arc<Vec<(Range<usize>, CodeTokenKind)>>,
        source_hash: Option<SharedString>,
    },
    BlockQuote {
        blocks: Vec<MdBlock>,
    },
    List {
        start: Option<u64>,
        items: Vec<Vec<MdBlock>>,
    },
    Table {
        headers: Arc<[Vec<InlineSpan>]>,
        alignments: Arc<[CellAlign]>,
        rows: Arc<[Vec<Vec<InlineSpan>>]>,
        col_weights: Arc<[f32]>,
    },
    ThematicBreak,
}

fn tokenize_code_block(code: &str, language: &str) -> Arc<Vec<(Range<usize>, CodeTokenKind)>> {
    let mut tokens = Vec::new();
    lex_code(code, language, 0, &mut tokens);
    Arc::new(tokens)
}

fn lex_code(
    code: &str,
    language: &str,
    offset: usize,
    tokens: &mut Vec<(Range<usize>, CodeTokenKind)>,
) {
    let lang_lower = language.trim().to_ascii_lowercase();
    if matches!(lang_lower.as_str(), "diff" | "patch") {
        return;
    }
    let mut chars = code.char_indices().peekable();
    let hash_comment = matches!(
        lang_lower.as_str(),
        "sh" | "bash"
            | "zsh"
            | "shell"
            | "python"
            | "py"
            | "yaml"
            | "yml"
            | "toml"
            | "powershell"
            | "ps1"
    );
    while let Some((start, ch)) = chars.next() {
        let kind = if (ch == '#' && hash_comment)
            || (ch == '/' && !hash_comment && chars.peek().is_some_and(|(_, next)| *next == '/'))
        {
            while chars.peek().is_some_and(|(_, next)| *next != '\n') {
                chars.next();
            }
            CodeTokenKind::Comment
        } else if matches!(ch, '"' | '\'' | '`') {
            let mut escape = false;
            for (_, next) in chars.by_ref() {
                if !escape && next == ch {
                    break;
                }
                escape = !escape && next == '\\';
            }
            CodeTokenKind::String
        } else if ch.is_alphabetic() || ch == '_' {
            while chars
                .peek()
                .is_some_and(|(_, ch)| ch.is_alphanumeric() || *ch == '_')
            {
                chars.next();
            }
            let end = chars.peek().map_or(code.len(), |(i, _)| *i);
            if !matches!(
                &code[start..end],
                "as" | "async"
                    | "await"
                    | "break"
                    | "case"
                    | "class"
                    | "const"
                    | "continue"
                    | "def"
                    | "else"
                    | "enum"
                    | "export"
                    | "false"
                    | "fn"
                    | "for"
                    | "from"
                    | "func"
                    | "if"
                    | "impl"
                    | "import"
                    | "in"
                    | "interface"
                    | "let"
                    | "match"
                    | "mod"
                    | "mut"
                    | "new"
                    | "nil"
                    | "None"
                    | "null"
                    | "package"
                    | "pub"
                    | "return"
                    | "struct"
                    | "switch"
                    | "throw"
                    | "trait"
                    | "true"
                    | "type"
                    | "use"
                    | "var"
                    | "while"
            ) {
                continue;
            }
            CodeTokenKind::Keyword
        } else if ch.is_ascii_digit() {
            while chars
                .peek()
                .is_some_and(|(_, ch)| ch.is_ascii_digit() || *ch == '_' || *ch == '.')
            {
                chars.next();
            }
            CodeTokenKind::Number
        } else {
            continue;
        };
        let end = chars.peek().map_or(code.len(), |(i, _)| *i);
        tokens.push((offset + start..offset + end, kind));
    }
}

/// Estimates relative column display weights so long columns receive more horizontal
/// breathing room instead of forcing rigid equal-width splits.
pub fn estimate_table_column_weights(
    headers: &[Vec<InlineSpan>],
    rows: &[Vec<Vec<InlineSpan>>],
) -> Arc<[f32]> {
    let col_count = headers
        .len()
        .max(rows.iter().map(|r| r.len()).max().unwrap_or(0))
        .max(1);
    let mut weights = vec![1.0_f32; col_count];
    let display_len = |spans: &[InlineSpan]| -> usize {
        spans
            .iter()
            .map(|span| match span {
                InlineSpan::Text(text)
                | InlineSpan::Strong(text)
                | InlineSpan::Emphasis(text)
                | InlineSpan::Strikethrough(text)
                | InlineSpan::Code(text)
                | InlineSpan::Link { label: text, .. }
                | InlineSpan::Image { alt: text, .. } => text
                    .chars()
                    .map(|ch| if ch.is_ascii() { 1 } else { 2 })
                    .sum(),
                InlineSpan::LineBreak => 1,
            })
            .sum()
    };
    for (col, weight) in weights.iter_mut().enumerate() {
        let mut score = headers.get(col).map(|h| display_len(h)).unwrap_or(4);
        for row in rows.iter().take(12) {
            if let Some(cell) = row.get(col) {
                score = score.max(display_len(cell).min(48));
            }
        }
        // Softly compress the ratio into [0.85, 2.8] so short labels stay readable
        // while wide columns get ~2.5x–3x space and wrap cleanly.
        let normalized = ((score as f32).sqrt() / 2.6).clamp(0.85, 2.8);
        *weight = normalized;
    }
    Arc::from(weights)
}

fn clean_preview_line(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        return String::new();
    }
    let mut s = trimmed;
    loop {
        let prev = s;
        s = s
            .trim_start_matches(['#', '>', ' ', '\t'])
            .trim_start_matches("- ")
            .trim_start_matches("* ")
            .trim_start_matches("+ ");
        if let Some(rest) = s
            .strip_prefix(|c: char| c.is_ascii_digit())
            .map(|r| r.trim_start_matches(|c: char| c.is_ascii_digit()))
            .and_then(|r| r.strip_prefix(". ").or_else(|| r.strip_prefix(") ")))
        {
            s = rest;
        }
        if s == prev {
            break;
        }
    }
    // Strip paired emphasis and inline-code markers as we go. Avoid allocating
    // a copy of a potentially very long input line for each replacement.
    let mut out = String::with_capacity(s.len().min(140));
    let mut chars = s.chars().peekable();
    let mut count = 0;
    let mut has_word_char = false;
    while let Some(ch) = chars.next() {
        if ch == '`' || (matches!(ch, '*' | '_') && chars.next_if_eq(&ch).is_some()) {
            continue;
        }
        if ch.is_whitespace() {
            if out.is_empty() || out.ends_with(' ') {
                continue;
            }
            out.push(' ');
        } else {
            has_word_char |= ch.is_alphanumeric();
            out.push(ch);
        }
        count += 1;
        if count == 120 {
            break;
        }
    }
    if !has_word_char {
        return String::new();
    }
    out.truncate(out.trim_end().len());
    out
}

#[derive(Debug, Clone, Copy)]
struct LiteralFence {
    marker: char,
    width: usize,
    body_start: usize,
}

/// Incremental block-level Markdown document.
///
/// While streaming tokens arrive, already-closed top-level blocks are frozen
/// inside `committed` and never re-parsed; only the trailing open buffer is
/// parsed for live display.
#[derive(Debug, Clone, Default)]
pub struct IncrementalMarkdownDoc {
    raw_full: String,
    char_count: OnceLock<usize>,
    first_preview: OnceLock<SharedString>,
    last_preview: OnceLock<SharedString>,
    committed_offset: usize,
    committed: Vec<MdBlock>,
    tail: Vec<MdBlock>,
    parse_calls_on_committed: usize,
    // Only unindented, top-level fences with literal, LF-only bodies qualify.
    open_code: Option<LiteralFence>,
    #[cfg(test)]
    pub(crate) stream_flushes: usize,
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
        self.open_code = None;
        self.char_count.take();
        self.first_preview.take();
        self.last_preview.take();
        self.raw_full = markdown.to_string();
        self.committed_offset = self.raw_full.len();
        self.committed = parse_blocks(markdown);
        self.tail.clear();
    }

    /// Appends a streaming delta and only parses newly closed blocks + active tail.
    #[cfg(test)]
    pub fn push_delta(&mut self, delta: &str) {
        let start = self.raw_full.len();
        self.append_unparsed(delta);
        self.parse_from(start);
    }

    pub(crate) fn append_unparsed(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if let Some(count) = self.char_count.get_mut() {
            *count += delta.chars().count();
        }
        self.first_preview.take();
        self.last_preview.take();
        self.raw_full.push_str(delta);
    }

    pub(crate) fn parse_from(&mut self, start: usize) {
        let delta = &self.raw_full[start..];
        if delta.is_empty() {
            return;
        }
        #[cfg(test)]
        {
            self.stream_flushes += 1;
        }
        if let Some(fence) = self.open_code.take()
            && let [
                MdBlock::CodeBlock {
                    language,
                    code: CodeText::Streaming(code),
                    tokens,
                    line_count,
                    ..
                },
            ] = self.tail.as_mut_slice()
            && !delta.contains(['\r', '\0'])
        {
            // The previous unfinished line could now be a closing fence, even
            // when the new delta contains only the final backtick or a newline.
            let line = code.rfind('\n').map_or(0, |n| n + 1);
            let changed_lines = &self.raw_full[fence.body_start + line..];
            if !changed_lines
                .lines()
                .any(|s| is_closing_fence(s.trim(), fence.marker, fence.width))
            {
                let code = Arc::make_mut(code);
                let tokens = Arc::make_mut(tokens);
                // A quoted token may span the line boundary. Replay that token
                // from its opener, including escapes, rather than guessing state.
                let keep = tokens.partition_point(|(r, _)| r.end < line);
                let resume = tokens.get(keep).map_or(line, |(r, _)| line.min(r.start));
                tokens.truncate(keep);
                *line_count -= usize::from(line < code.len());
                // At EOF pulldown-cmark consumes 1..3 spaces as potential
                // fence indentation. Recover them from raw_full on the next push.
                let last = changed_lines.rsplit('\n').next().unwrap();
                let pending = if last.len() < 4 && last.bytes().all(|c| c == b' ') {
                    last.len()
                } else {
                    0
                };
                code.push_str(
                    &self.raw_full[fence.body_start + code.len()..self.raw_full.len() - pending],
                );
                *line_count += code[line..].lines().count();
                lex_code(&code[resume..], language, resume, tokens);
                self.open_code = Some(fence);
                return;
            }
        }
        if delta.contains('\n') {
            self.advance_committed_boundary();
        }
        let active_slice = &self.raw_full[self.committed_offset..];
        self.tail = if active_slice.trim().is_empty() {
            Vec::new()
        } else {
            parse_blocks(active_slice)
        };
        if let [MdBlock::CodeBlock { language, code, .. }] = self.tail.as_mut_slice()
            && !language.eq_ignore_ascii_case("mermaid")
            && let Some((opener, body)) = active_slice.split_once('\n')
            && let Some(fence) = parse_opening_fence(opener)
            && !body.contains(['\r', '\0'])
            && &**code == body
            && !body
                .lines()
                .any(|s| is_closing_fence(s.trim(), fence.0, fence.1))
        {
            *code = CodeText::Streaming(Arc::new(body.to_owned()));
            self.open_code = Some(LiteralFence {
                marker: fence.0,
                width: fence.1,
                body_start: self.raw_full.len() - body.len(),
            });
        }
    }

    /// Freezes any remaining tail into `committed` once streaming completes.
    pub fn finalize(&mut self) {
        self.open_code = None;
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

    pub(crate) fn literal_fence_start(&self) -> Option<usize> {
        self.open_code.map(|fence| fence.body_start)
    }

    pub fn tail_blocks(&self) -> &[MdBlock] {
        &self.tail
    }

    /// Whether the uncommitted streaming tail still has an open code fence.
    pub fn has_open_fence(&self) -> bool {
        if self.open_code.is_some() {
            return true;
        }
        let mut fence = None;
        for line in self.raw_full[self.committed_offset..].lines() {
            let trimmed = line.trim_start();
            match fence {
                Some((ch, len)) if is_closing_fence(trimmed, ch, len) => fence = None,
                None => fence = parse_opening_fence(trimmed),
                _ => {}
            }
        }
        fence.is_some()
    }

    #[cfg(test)]
    pub fn all_blocks(&self) -> impl Iterator<Item = &MdBlock> {
        self.committed.iter().chain(self.tail.iter())
    }

    pub fn char_count(&self) -> usize {
        *self
            .char_count
            .get_or_init(|| self.raw_full.chars().count())
    }

    /// Streaming thinking follows the latest meaningful line. Finished panels
    /// show the first one, including when the same document changes mode.
    pub fn preview_line(&self, latest: bool) -> &SharedString {
        let cache = if latest {
            &self.last_preview
        } else {
            &self.first_preview
        };
        cache.get_or_init(|| {
            let mut lines = self.raw_full.lines().map(clean_preview_line);
            let preview = if latest {
                lines.rfind(|s| !s.is_empty())
            } else {
                lines.find(|s| !s.is_empty())
            };
            preview.unwrap_or_default().into()
        })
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
    let mut last_safe = last_safe?;
    // Blank lines can belong to loose lists and indented code. Keep the
    // containing block open until a later separator proves it has ended.
    for (event, range) in parser(text).into_offset_iter() {
        if range.start >= last_safe {
            continue;
        }
        if matches!(
            event,
            Event::Start(
                Tag::List(_) | Tag::BlockQuote(_) | Tag::CodeBlock(CodeBlockKind::Indented)
            )
        ) && (range.end >= last_safe || text[range.end..last_safe].trim().is_empty())
        {
            last_safe = range.start;
        }
    }
    (last_safe > 0).then_some(last_safe)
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

fn parser(markdown: &str) -> Parser<'_> {
    Parser::new_ext(
        markdown,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    )
}

fn take_autolinked_spans(spans: &mut Vec<InlineSpan>) -> Vec<InlineSpan> {
    autolink_bare_urls(std::mem::take(spans))
}

fn flush_paragraph(spans: &mut Vec<InlineSpan>, blocks: &mut Vec<MdBlock>) {
    if !spans.is_empty() {
        blocks.push(MdBlock::Paragraph {
            spans: take_autolinked_spans(spans),
        });
    }
}

fn autolink_bare_urls(spans: Vec<InlineSpan>) -> Vec<InlineSpan> {
    let may_have_url = spans.iter().any(|span| match span {
        InlineSpan::Text(t)
        | InlineSpan::Strong(t)
        | InlineSpan::Emphasis(t)
        | InlineSpan::Strikethrough(t) => t.contains(':'),
        _ => false,
    });
    if !may_have_url {
        return spans;
    }

    // `pulldown_cmark` may split a single logical text run across multiple
    // `Event::Text` events (e.g. around `_`, `&`, `(`, `)`). Merge adjacent
    // spans of the same text style first so bare URLs remain intact.
    let mut merged: Vec<InlineSpan> = Vec::with_capacity(spans.len());
    for span in spans {
        match (merged.last_mut(), span) {
            (Some(InlineSpan::Text(prev)), InlineSpan::Text(next))
            | (Some(InlineSpan::Strong(prev)), InlineSpan::Strong(next))
            | (Some(InlineSpan::Emphasis(prev)), InlineSpan::Emphasis(next))
            | (Some(InlineSpan::Strikethrough(prev)), InlineSpan::Strikethrough(next)) => {
                prev.push_str(&next);
            }
            (_, other) => merged.push(other),
        }
    }

    let mut out = Vec::with_capacity(merged.len());
    for span in merged {
        let (text, style) = match span {
            InlineSpan::Text(text) => (text, InlineStyle::Plain),
            InlineSpan::Strong(text) => (text, InlineStyle::Strong),
            InlineSpan::Emphasis(text) => (text, InlineStyle::Emphasis),
            InlineSpan::Strikethrough(text) => (text, InlineStyle::Strikethrough),
            other => {
                out.push(other);
                continue;
            }
        };
        push_autolinked_text(text, style, &mut out);
    }
    out
}

fn push_autolinked_text(text: String, style: InlineStyle, out: &mut Vec<InlineSpan>) {
    let mut last_emitted = 0usize;
    let mut search_from = 0usize;

    while let Some((scheme_start, after_scheme)) = find_next_bare_url_scheme(&text, search_from) {
        let candidate_end = scan_bare_url_end(&text, after_scheme);
        let candidate = &text[scheme_start..candidate_end];

        if candidate_end > after_scheme && is_valid_autolink_url(candidate) {
            if scheme_start > last_emitted {
                out.push(style.text(text[last_emitted..scheme_start].to_string()));
            }
            out.push(InlineSpan::Link {
                label: candidate.to_string(),
                url: candidate.to_string(),
                style,
            });
            last_emitted = candidate_end;
            search_from = candidate_end;
        } else {
            search_from = after_scheme;
        }
    }

    if last_emitted == 0 {
        out.push(style.text(text));
    } else if last_emitted < text.len() {
        out.push(style.text(text[last_emitted..].to_string()));
    }
}

fn find_next_bare_url_scheme(text: &str, mut from: usize) -> Option<(usize, usize)> {
    while let Some(sep_rel) = text[from..].find("://") {
        let sep = from + sep_rel;
        let prefix = &text[..sep];
        let scheme_len = if prefix
            .as_bytes()
            .last_chunk::<5>()
            .is_some_and(|chunk| chunk.eq_ignore_ascii_case(b"https"))
        {
            Some(5)
        } else if prefix
            .as_bytes()
            .last_chunk::<4>()
            .is_some_and(|chunk| chunk.eq_ignore_ascii_case(b"http"))
        {
            Some(4)
        } else {
            None
        };

        if let Some(len) = scheme_len {
            let scheme_start = sep - len;
            let preceded_by_word = text[..scheme_start]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_');
            if !preceded_by_word {
                return Some((scheme_start, sep + 3));
            }
        }
        from = sep + 3;
    }
    None
}

fn scan_bare_url_end(text: &str, after_scheme: usize) -> usize {
    let mut end = text.len();
    let mut balance = [0isize; 3];
    let mut query_or_fragment = false;
    let mut prose_start = None;
    for (rel, ch) in text[after_scheme..].char_indices() {
        let pos = after_scheme + rel;
        if ch.is_control()
            || ch.is_whitespace()
            || "<>\"'`，。！？：；、（）【】《》「」『』“”‘’…\u{200b}".contains(ch)
        {
            end = pos;
            break;
        }
        if matches!(ch, ',' | ';') {
            let rest = &text.as_bytes()[pos + 1..];
            if rest
                .get(..7)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"http://"))
                || rest
                    .get(..8)
                    .is_some_and(|s| s.eq_ignore_ascii_case(b"https://"))
            {
                end = pos;
                break;
            }
        }
        // Treat a trailing Han run after an ASCII word as prose (".../path查看详情"),
        // but keep Unicode components, queries, fragments and internal path segments.
        if matches!(ch, '\u{3400}'..='\u{9fff}') {
            if !query_or_fragment && rel > 0 && text.as_bytes()[pos - 1].is_ascii_alphanumeric() {
                prose_start = Some(pos);
            }
        } else {
            prose_start = None;
        }
        match ch {
            '?' | '#' => query_or_fragment = true,
            '(' => balance[0] += 1,
            ')' => balance[0] -= 1,
            '[' => balance[1] += 1,
            ']' => balance[1] -= 1,
            '{' => balance[2] += 1,
            '}' => balance[2] -= 1,
            _ => {}
        }
    }
    // Strip only excess closers, without recounting the prefix for every byte.
    end = prose_start.unwrap_or(end);
    while end > after_scheme {
        match text.as_bytes()[end - 1] {
            b'?' | b'!' | b'.' | b',' | b':' | b';' => {}
            b')' if balance[0] < 0 => balance[0] += 1,
            b']' if balance[1] < 0 => balance[1] += 1,
            b'}' if balance[2] < 0 => balance[2] += 1,
            _ => break,
        }
        end -= 1;
    }
    end
}

fn is_valid_autolink_url(candidate: &str) -> bool {
    let Ok(url) = Url::parse(candidate) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    url.host_str()
        .is_some_and(|host| !host.is_empty() && host.chars().any(|ch| ch.is_ascii_alphanumeric()))
}

fn normalize_markdown_image_destinations(markdown: &str) -> Cow<'_, str> {
    if !markdown.contains("![") {
        return Cow::Borrowed(markdown);
    }

    let mut out = String::with_capacity(markdown.len() + 16);
    let mut changed = false;
    let mut in_fence: Option<(char, usize)> = None;

    for raw_line in markdown.split_inclusive('\n') {
        let trimmed = raw_line.trim();
        if let Some((fence_char, fence_len)) = in_fence {
            if is_closing_fence(trimmed, fence_char, fence_len) {
                in_fence = None;
            }
            out.push_str(raw_line);
            continue;
        }
        if let Some(opened) = parse_opening_fence(trimmed) {
            in_fence = Some(opened);
            out.push_str(raw_line);
            continue;
        }

        if !raw_line.contains("![") {
            out.push_str(raw_line);
            continue;
        }

        let normalized = normalize_line_image_destinations(raw_line, &mut changed);
        out.push_str(&normalized);
    }

    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(markdown)
    }
}

fn normalize_line_image_destinations<'a>(line: &'a str, changed: &mut bool) -> Cow<'a, str> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut last_copied = 0usize;
    let mut out = String::new();

    while i < len {
        // Skip inline code spans (`...`).
        if bytes[i] == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            let mut j = i + ticks;
            let mut closed = None;
            while j < len {
                if bytes[j] == b'`' {
                    let run = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                    if run == ticks {
                        closed = Some(j + run);
                        break;
                    }
                    j += run;
                } else {
                    j += 1;
                }
            }
            i = closed.unwrap_or(i + ticks);
            continue;
        }

        if bytes[i] == b'\\' && i + 1 < len {
            i += 2;
            continue;
        }

        if bytes[i] == b'!' && i + 1 < len && bytes[i + 1] == b'[' {
            // Find closing `]` for alt text.
            let mut j = i + 2;
            let mut bracket_depth = 1usize;
            while j < len && bracket_depth > 0 {
                match bytes[j] {
                    b'\\' if j + 1 < len => j += 2,
                    b'[' => {
                        bracket_depth += 1;
                        j += 1;
                    }
                    b']' => {
                        bracket_depth -= 1;
                        j += 1;
                    }
                    b'\n' | b'\r' => break,
                    _ => j += 1,
                }
            }
            if bracket_depth == 0 && j < len && bytes[j] == b'(' {
                let open_paren = j;
                let mut k = open_paren + 1;
                let mut paren_depth = 1usize;
                while k < len && paren_depth > 0 {
                    match bytes[k] {
                        b'\\' if k + 1 < len => k += 2,
                        b'(' => {
                            paren_depth += 1;
                            k += 1;
                        }
                        b')' => {
                            paren_depth -= 1;
                            if paren_depth == 0 {
                                break;
                            }
                            k += 1;
                        }
                        b'\n' | b'\r' => break,
                        _ => k += 1,
                    }
                }
                if paren_depth == 0 {
                    let raw_inner = &line[open_paren + 1..k];
                    if let Some(wrapped) = wrap_spaced_image_destination(raw_inner) {
                        out.push_str(&line[last_copied..=open_paren]);
                        out.push_str(&wrapped);
                        last_copied = k;
                        *changed = true;
                    }
                    i = k + 1;
                    continue;
                }
            }
        }

        i += 1;
    }

    if last_copied == 0 {
        Cow::Borrowed(line)
    } else {
        out.push_str(&line[last_copied..]);
        Cow::Owned(out)
    }
}

fn wrap_spaced_image_destination(raw_inner: &str) -> Option<String> {
    let trimmed = raw_inner.trim();
    if trimmed.is_empty() || trimmed.starts_with('<') || !trimmed.contains(' ') {
        return None;
    }

    let (dest, title_suffix) = split_optional_title(trimmed);
    let dest = dest.trim();
    if !dest.contains(' ')
        || dest.contains('<')
        || dest.contains('>')
        || !looks_like_spaced_image_destination(dest)
    {
        return None;
    }

    Some(format!("<{dest}>{title_suffix}"))
}

fn split_optional_title(trimmed: &str) -> (&str, &str) {
    for quote in ['"', '\''] {
        if let Some(without_end) = trimmed.strip_suffix(quote)
            && let Some(open_idx) = without_end.rfind(quote)
        {
            let before = &trimmed[..open_idx];
            if before.ends_with(char::is_whitespace) && !before.trim().is_empty() {
                let dest = before.trim_end();
                let suffix = &trimmed[dest.len()..];
                return (dest, suffix);
            }
        }
    }
    (trimmed, "")
}

fn looks_like_spaced_image_destination(dest: &str) -> bool {
    let lower = dest.to_ascii_lowercase();
    let is_windows_drive = dest.len() >= 3
        && dest.as_bytes()[0].is_ascii_alphabetic()
        && dest.as_bytes()[1] == b':'
        && matches!(dest.as_bytes()[2], b'\\' | b'/');
    if dest.starts_with('/')
        || dest.starts_with("./")
        || dest.starts_with("../")
        || dest.starts_with("~/")
        || is_windows_drive
        || lower.starts_with("file://")
        || lower.starts_with("tuka-media://")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
    {
        return true;
    }
    [
        ".png", ".jpg", ".jpeg", ".webp", ".gif", ".svg", ".bmp", ".avif",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

pub fn parse_blocks(markdown: &str) -> Vec<MdBlock> {
    let normalized = normalize_markdown_image_destinations(markdown);
    let markdown = normalized.as_ref();
    // Each item and quote owns its blocks. A child container can therefore
    // finish without replacing its parent's text or changing its order.
    let mut parents = Vec::new();
    let mut lists = Vec::<(Option<u64>, Vec<Vec<MdBlock>>)>::new();
    let mut blocks = Vec::new();
    let mut spans = Vec::new();
    let mut heading = 0;
    let mut code_block: Option<(String, String)> = None;
    let mut table = (Vec::new(), Vec::new(), Vec::new());
    let mut row = Vec::new();
    let mut strong = 0usize;
    let mut emphasis = 0usize;
    let mut strike = 0usize;
    let mut link: Option<(String, String)> = None;
    let mut image: Option<(String, String)> = None;

    let mut closed = false;
    for (event, span) in parser(markdown).into_offset_iter() {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => heading = heading_level_u8(level),
                Tag::List(start) => {
                    flush_paragraph(&mut spans, &mut blocks);
                    lists.push((start, Vec::new()));
                }
                Tag::Item | Tag::BlockQuote(_) => {
                    flush_paragraph(&mut spans, &mut blocks);
                    parents.push(std::mem::take(&mut blocks));
                }
                Tag::CodeBlock(kind) => {
                    flush_paragraph(&mut spans, &mut blocks);
                    let language = match kind {
                        CodeBlockKind::Fenced(info) => {
                            info.split_whitespace().next().unwrap_or("").to_owned()
                        }
                        CodeBlockKind::Indented => String::new(),
                    };
                    // pulldown emits End even at EOF. Only a real closing line in this
                    // exact source span (not text in the body) authorizes a shell preview.
                    closed = parents.is_empty()
                        && !language.is_empty()
                        && markdown[span]
                            .split_once('\n')
                            .is_some_and(|(first, rest)| {
                                let Some((marker, width)) = parse_opening_fence(first.trim_start())
                                else {
                                    return false;
                                };
                                let last = rest.lines().next_back().unwrap_or("");
                                let tail = last.trim_start_matches(' ');
                                last.len() - tail.len() <= 3
                                    && is_closing_fence(
                                        tail.trim_end_matches([' ', '\t', '\r']),
                                        marker,
                                        width,
                                    )
                            });
                    code_block = Some((language, String::new()));
                }
                Tag::Table(alignments) => {
                    flush_paragraph(&mut spans, &mut blocks);
                    table.1 = alignments
                        .into_iter()
                        .map(|alignment| match alignment {
                            Alignment::Center => CellAlign::Center,
                            Alignment::Right => CellAlign::Right,
                            _ => CellAlign::Left,
                        })
                        .collect();
                }
                Tag::Strong => strong += 1,
                Tag::Emphasis => emphasis += 1,
                Tag::Strikethrough => strike += 1,
                Tag::Link { dest_url, .. } => link = Some((String::new(), dest_url.into_string())),
                Tag::Image { dest_url, .. } => {
                    image = Some((String::new(), dest_url.into_string()))
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => blocks.push(MdBlock::Heading {
                    level: heading,
                    spans: take_autolinked_spans(&mut spans),
                }),
                TagEnd::Paragraph => flush_paragraph(&mut spans, &mut blocks),
                TagEnd::Item => {
                    flush_paragraph(&mut spans, &mut blocks);
                    if let (Some(parent), Some((_, items))) = (parents.pop(), lists.last_mut()) {
                        items.push(std::mem::replace(&mut blocks, parent));
                    }
                }
                TagEnd::List(_) => {
                    if let Some((start, items)) = lists.pop() {
                        blocks.push(MdBlock::List { start, items });
                    }
                }
                TagEnd::BlockQuote(_) => {
                    flush_paragraph(&mut spans, &mut blocks);
                    if let Some(parent) = parents.pop() {
                        let children = std::mem::replace(&mut blocks, parent);
                        blocks.push(MdBlock::BlockQuote { blocks: children });
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some((language, code)) = code_block.take() {
                        let line_count = code.lines().count();
                        let tokens = tokenize_code_block(&code, &language);
                        let source_hash = language
                            .trim()
                            .eq_ignore_ascii_case("mermaid")
                            .then(|| SharedString::from(format!("{:x}", Sha256::digest(&code))));
                        blocks.push(MdBlock::CodeBlock {
                            closed,
                            language,
                            code: CodeText::Frozen(
                                SharedString::from(code),
                                #[cfg(feature = "code-highlighting")]
                                Default::default(),
                            ),
                            line_count,
                            tokens,
                            source_hash,
                        });
                    }
                }
                TagEnd::TableCell => row.push(take_autolinked_spans(&mut spans)),
                TagEnd::TableHead => table.0 = std::mem::take(&mut row),
                TagEnd::TableRow => table.2.push(std::mem::take(&mut row)),
                TagEnd::Table => {
                    let (headers, alignments, rows) = std::mem::take(&mut table);
                    let col_weights = estimate_table_column_weights(&headers, &rows);
                    blocks.push(MdBlock::Table {
                        headers: Arc::from(headers),
                        alignments: Arc::from(alignments),
                        rows: Arc::from(rows),
                        col_weights,
                    });
                }
                TagEnd::Strong => strong = strong.saturating_sub(1),
                TagEnd::Emphasis => emphasis = emphasis.saturating_sub(1),
                TagEnd::Strikethrough => strike = strike.saturating_sub(1),
                TagEnd::Link => {
                    if let Some((label, url)) = link.take() {
                        let label = if label.is_empty() { url.clone() } else { label };
                        spans.push(InlineSpan::Link {
                            label,
                            url,
                            style: InlineStyle::current(strong, emphasis, strike),
                        });
                    }
                }
                TagEnd::Image => {
                    if let Some((alt, url)) = image.take() {
                        spans.push(InlineSpan::Image { alt, url });
                    }
                }
                _ => {}
            },
            Event::Text(ref text) | Event::Code(ref text) => {
                if let Some((_, code)) = &mut code_block {
                    code.push_str(text);
                } else if let Some((alt, _)) = &mut image {
                    alt.push_str(text);
                } else if let Some((label, _)) = &mut link {
                    label.push_str(text);
                } else {
                    let span = if matches!(event, Event::Code(_)) {
                        InlineSpan::Code(text.to_string())
                    } else {
                        InlineStyle::current(strong, emphasis, strike).text(text.to_string())
                    };
                    spans.push(span);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some((label, _)) = image.as_mut().or(link.as_mut()) {
                    label.push(' ');
                } else {
                    spans.push(InlineSpan::LineBreak);
                }
            }
            Event::Rule => {
                flush_paragraph(&mut spans, &mut blocks);
                blocks.push(MdBlock::ThematicBreak);
            }
            Event::TaskListMarker(checked) => spans.push(InlineSpan::Text(
                if checked { "[x] " } else { "[ ] " }.into(),
            )),
            _ => {}
        }
    }
    flush_paragraph(&mut spans, &mut blocks);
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
    fn streaming_fences_match_parser_at_every_character() {
        for markdown in [
            "```rust\nlet 中文 = 1.25; // comment\nlet s = \"a\\\"b\nc\";\n\n```\n\ntail",
            "~~~~python\n# note\n```\n~~~\n  ~~~~\n\nmore",
            "```rust\nlet x = 2;\n```not closed\n```\n",
            "```rust\na\r\nb\r\n```\r\n",
            "  ```js\n  let foo = `bar`;\n  ```",
            "```mermaid\ngraph LR\nA --> B\n```",
            "```diff\n+你好\n-x\n```",
            "```rust\n    \n  x\n   \n\tlet s = \"text\nmore\nend\";\n```",
            "~~~rust\nlet s = 1;\n   ~~~\n\nmore",
            "```rust\n  \t\n    ```\nlet second = 2;\n```",
            "~~~sh\n#foo\n\t\n\n~~~",
        ] {
            let mut doc = IncrementalMarkdownDoc::new();
            for c in markdown.chars() {
                doc.push_delta(c.encode_utf8(&mut [0; 4]));
                assert_eq!(
                    doc.all_blocks().cloned().collect::<Vec<_>>(),
                    parse_blocks(doc.raw_text()),
                    "{:?}",
                    doc.raw_text()
                );
            }
            doc.finalize();
            assert_eq!(doc.committed_blocks(), parse_blocks(markdown));
        }
    }

    #[test]
    fn thinking_preview_extracts_meaningful_line_and_tracks_latest_while_streaming() {
        let text = IncrementalMarkdownDoc::from_complete(
            "\n**分析改动范围**\n\n- 检查 `chat_view.rs` 状态机\n```\ncargo test\n```\n",
        );
        assert_eq!(text.preview_line(false).as_str(), "分析改动范围");
        assert_eq!(text.preview_line(true).as_str(), "cargo test");

        let streaming = IncrementalMarkdownDoc::from_complete(
            "先看 preferences.rs\n再看 timeline.rs 的虚拟行\n```",
        );
        assert_eq!(
            streaming.preview_line(true).as_str(),
            "再看 timeline.rs 的虚拟行"
        );
        assert_eq!(
            IncrementalMarkdownDoc::from_complete("---\n```\n")
                .preview_line(true)
                .as_str(),
            ""
        );
    }

    #[test]
    fn previews_and_unicode_counts_follow_append_and_replacement() {
        let mut doc = IncrementalMarkdownDoc::new();
        doc.push_delta("**甲**");
        assert_eq!(doc.char_count(), 5);
        assert_eq!(doc.preview_line(false).as_str(), "甲");
        assert_eq!(doc.preview_line(true).as_str(), "甲");
        doc.push_delta("乙\n1. __新__   `行`");
        assert_eq!(doc.preview_line(false).as_str(), "甲乙");
        assert_eq!(doc.preview_line(true).as_str(), "新 行");
        assert_eq!(doc.char_count(), doc.raw_text().chars().count());
        doc.replace_all(&"🦀文".repeat(120));
        assert_eq!(doc.char_count(), 240);
        assert_eq!(doc.preview_line(false).chars().count(), 120);
        assert_eq!(doc.preview_line(true), doc.preview_line(false));
    }

    #[test]
    fn tracks_open_fence_until_matching_close_or_finalize() {
        let mut doc = IncrementalMarkdownDoc::new();
        doc.push_delta("Intro\n\n");
        assert!(!doc.has_open_fence());
        doc.push_delta("  ````MeRmAiD\nflowchart TB\nA --> B\n\n");
        assert!(doc.has_open_fence());
        doc.push_delta("~~~\n```\n```` trailing text\n");
        assert!(doc.has_open_fence());
        doc.push_delta("````");
        assert!(!doc.has_open_fence());

        let mut doc = IncrementalMarkdownDoc::new();
        doc.push_delta("~~~mermaid\nflowchart TB\nA --> B");
        assert!(doc.has_open_fence());
        doc.finalize();
        assert!(!doc.has_open_fence());
        assert!(matches!(doc.committed_blocks(), [MdBlock::CodeBlock { .. }]));
    }

    #[test]
    fn nested_lists_keep_numbering_and_item_content_across_streaming() {
        let text = "Intro\n\n3. Parent\n\n   7. Child\n\n   After child\n4. Sibling\n\nEnd.";
        let expected = parse_blocks(text);
        let MdBlock::List {
            start: Some(3),
            items,
        } = &expected[1]
        else {
            panic!("outer list: {expected:?}")
        };
        assert_eq!(items.len(), 2);
        assert!(
            matches!(
                items[0].as_slice(),
                [
                    MdBlock::Paragraph { .. },
                    MdBlock::List { start: Some(7), .. },
                    MdBlock::Paragraph { .. }
                ]
            ),
            "{:?}",
            items[0]
        );
        let mut doc = IncrementalMarkdownDoc::new();
        for ch in text.chars() {
            doc.push_delta(ch.encode_utf8(&mut [0; 4]));
        }
        doc.finalize();
        assert_eq!(doc.all_blocks().cloned().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn table_cells_keep_rich_runs_and_do_not_leak_links() {
        let blocks = parse_blocks(
            "| **Title** |\n| --- |\n| [link](https://example.org) *italic* `code` |\n\nNext.",
        );
        let MdBlock::Table { headers, rows, .. } = &blocks[0] else {
            panic!("expected table")
        };
        assert_eq!(headers[0], [InlineSpan::Strong("Title".into())]);
        assert!(
            matches!(&rows[0][0][0], InlineSpan::Link { url, .. } if url == "https://example.org")
        );
        assert!(rows[0][0].contains(&InlineSpan::Emphasis("italic".into())));
        assert!(rows[0][0].contains(&InlineSpan::Code("code".into())));
        assert_eq!(
            blocks[1],
            MdBlock::Paragraph {
                spans: vec![InlineSpan::Text("Next.".into())]
            }
        );
    }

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
            MdBlock::Table { headers, rows, .. } if headers.as_ref() == [vec![InlineSpan::Text("指标".into())], vec![InlineSpan::Text("数值".into())]] && rows.len() == 2
        )));
    }

    #[test]
    fn parses_local_image_paths_with_spaces_and_leaves_code_untouched() {
        let path = "/Users/bytedance/Library/Application Support/tuka/computer-runs/ef0f/db3b/screenshots/shot-3.png";
        let md = format!(
            "滚动前：\n\n![滚动前的会话列表]({path})\n\n![带标题]({path} \"预览\")\n\n`![行内代码]({path})`\n\n```md\n![代码块]({path})\n```"
        );
        let blocks = parse_blocks(&md);
        assert_eq!(
            blocks[1],
            MdBlock::Paragraph {
                spans: vec![InlineSpan::Image {
                    alt: "滚动前的会话列表".into(),
                    url: path.into(),
                }]
            }
        );
        assert_eq!(
            blocks[2],
            MdBlock::Paragraph {
                spans: vec![InlineSpan::Image {
                    alt: "带标题".into(),
                    url: path.into(),
                }]
            }
        );
        assert_eq!(
            blocks[3],
            MdBlock::Paragraph {
                spans: vec![InlineSpan::Code(format!("![行内代码]({path})"))]
            }
        );
        assert!(matches!(
            &blocks[4],
            MdBlock::CodeBlock {
                language,
                code,
                line_count: 1,
                ..
            } if language == "md" && &**code == format!("![代码块]({path})\n")
        ));

        // Streaming must match oneshot parsing identically.
        let mut doc = IncrementalMarkdownDoc::new();
        for ch in md.chars() {
            doc.push_delta(ch.encode_utf8(&mut [0; 4]));
        }
        doc.finalize();
        assert_eq!(doc.all_blocks().cloned().collect::<Vec<_>>(), blocks);
    }

    #[test]
    fn code_block_precomputes_tokens_and_skips_diff_lexing() {
        let blocks = parse_blocks("```rust\n// note\nlet x = 42;\nlet s = \"hi\";\n```\n\n```diff\n+let y = 1;\n```\n");
        let MdBlock::CodeBlock {
            line_count,
            tokens,
            source_hash,
            ..
        } = &blocks[0]
        else {
            panic!("expected rust code block");
        };
        assert_eq!(*line_count, 3);
        assert!(source_hash.is_none());
        assert!(tokens.iter().any(|(_, k)| *k == CodeTokenKind::Comment));
        assert!(tokens.iter().any(|(_, k)| *k == CodeTokenKind::Keyword));
        assert!(tokens.iter().any(|(_, k)| *k == CodeTokenKind::Number));
        assert!(tokens.iter().any(|(_, k)| *k == CodeTokenKind::String));

        let MdBlock::CodeBlock {
            tokens: diff_tokens,
            source_hash: diff_hash,
            ..
        } = &blocks[1]
        else {
            panic!("expected diff code block");
        };
        assert!(diff_tokens.is_empty());
        assert!(diff_hash.is_none());
    }

    #[test]
    fn code_block_precomputes_sha256_hash_only_for_mermaid() {
        let blocks = parse_blocks("```MeRmAiD\nflowchart LR\nA --> B\n```\n");
        let MdBlock::CodeBlock {
            code, source_hash, ..
        } = &blocks[0]
        else {
            panic!("expected mermaid code block");
        };
        let expected = format!("{:x}", Sha256::digest(code.as_bytes()));
        assert_eq!(source_hash.as_deref(), Some(expected.as_str()));
        assert_eq!(expected.len(), 64);
    }

    #[test]
    fn bare_urls_keep_path_query_fragment_and_style() {
        for (input, expected, style) in [
            (
                "https://e.org/page_",
                "https://e.org/page_",
                InlineStyle::Plain,
            ),
            (
                "**https://e.org/?id=Abc_**",
                "https://e.org/?id=Abc_",
                InlineStyle::Strong,
            ),
            (
                "*https://e.org/文档/guide*",
                "https://e.org/文档/guide",
                InlineStyle::Emphasis,
            ),
            (
                "~~https://e.org/old~~",
                "https://e.org/old",
                InlineStyle::Strikethrough,
            ),
            (
                "https://e.org/报告#章节一。",
                "https://e.org/报告#章节一",
                InlineStyle::Plain,
            ),
            (
                "https://e.org/?q=中文，",
                "https://e.org/?q=中文",
                InlineStyle::Plain,
            ),
            ("https://e.org/~", "https://e.org/~", InlineStyle::Plain),
            ("https://e.org/*", "https://e.org/*", InlineStyle::Plain),
        ] {
            let blocks = parse_blocks(input);
            assert!(
                matches!(
                    &blocks[0],
                    MdBlock::Paragraph { spans }
                        if matches!(&spans[0], InlineSpan::Link { label, url, style: actual }
                            if label == expected && url == expected && *actual == style)
                ),
                "{input}: {blocks:?}"
            );
        }
    }

    #[test]
    fn separates_adjacent_urls_but_keeps_commas_and_nested_query_urls() {
        let input = "https://a.org/p,q,HTTPS://b.org/?next=https://c.org/;http://d.org";
        let blocks = parse_blocks(input);
        let MdBlock::Paragraph { spans } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(matches!(spans.as_slice(), [
            InlineSpan::Link { url: a, .. }, InlineSpan::Text(comma),
            InlineSpan::Link { url: b, .. }, InlineSpan::Text(semicolon),
            InlineSpan::Link { url: d, .. },
        ] if a == "https://a.org/p,q" && comma == "," &&
            b == "HTTPS://b.org/?next=https://c.org/" && semicolon == ";" && d == "http://d.org"));
    }

    #[test]
    fn bare_urls_trim_long_unmatched_suffix_after_balanced_brackets() {
        let url = "http://[::1]/p_(x)[y]{z}";
        let text = format!("{url}{}", ")]}.".repeat(20_000));
        assert_eq!(scan_bare_url_end(&text, "http://".len()), url.len());
    }

    #[test]
    fn autolinks_bare_http_and_https_urls_with_punctuation_and_streaming() {
        let md = "\
### 参考 https://docs.example.com/guide

https://code.example.org/team/detect_cost/merge_requests/70

打开空间：https://devops.example.net/space/4084839170，或者参考 (https://en.wikipedia.org/wiki/Rust_(programming_language)). 点击https://example.com/path查看详情

- 本地 http://localhost:8080/health?ok=1&v=2#top 与 http://[::1]:18789/api
- 行内代码 `https://code.example.com/ignored` 与显式链接 [https://a.example.com](https://b.example.com)
- **加粗 https://bold.example.com/x 后文** 与无效前缀 foohttps://nope.example.com 和空协议 https://

> 详见 https://quote.example.com/item；

| 入口 | 地址 |
| --- | --- |
| 发布 | https://devops.example.net/space/4084839170 |

```text
https://codeblock.example.com/ignored
```";

        let blocks = parse_blocks(md);

        // Heading bare URL.
        assert_eq!(
            blocks[0],
            MdBlock::Heading {
                level: 3,
                spans: vec![
                    InlineSpan::Text("参考 ".into()),
                    InlineSpan::Link {
                        style: InlineStyle::Plain,
                        label: "https://docs.example.com/guide".into(),
                        url: "https://docs.example.com/guide".into(),
                    },
                ],
            }
        );

        // Standalone bare URL with underscores inside path.
        assert_eq!(
            blocks[1],
            MdBlock::Paragraph {
                spans: vec![InlineSpan::Link {
                    style: InlineStyle::Plain,
                    label: "https://code.example.org/team/detect_cost/merge_requests/70".into(),
                    url: "https://code.example.org/team/detect_cost/merge_requests/70".into(),
                }]
            }
        );

        // Mixed Chinese text, balanced parentheses, trailing sentence punctuation, and CJK boundary.
        assert_eq!(
            blocks[2],
            MdBlock::Paragraph {
                spans: vec![
                    InlineSpan::Text("打开空间：".into()),
                    InlineSpan::Link {
                        style: InlineStyle::Plain,
                        label: "https://devops.example.net/space/4084839170".into(),
                        url: "https://devops.example.net/space/4084839170".into(),
                    },
                    InlineSpan::Text("，或者参考 (".into()),
                    InlineSpan::Link {
                        style: InlineStyle::Plain,
                        label: "https://en.wikipedia.org/wiki/Rust_(programming_language)".into(),
                        url: "https://en.wikipedia.org/wiki/Rust_(programming_language)".into(),
                    },
                    InlineSpan::Text("). 点击".into()),
                    InlineSpan::Link {
                        style: InlineStyle::Plain,
                        label: "https://example.com/path".into(),
                        url: "https://example.com/path".into(),
                    },
                    InlineSpan::Text("查看详情".into()),
                ]
            }
        );

        // List items: localhost/IPv6, inline code untouched, explicit link untouched,
        // strong text preserves surrounding style, word-attached/empty schemes ignored.
        let MdBlock::List { items, .. } = &blocks[3] else {
            panic!("expected list, got {:?}", blocks[3]);
        };
        assert_eq!(
            items[0],
            vec![MdBlock::Paragraph {
                spans: vec![
                    InlineSpan::Text("本地 ".into()),
                    InlineSpan::Link {
                        style: InlineStyle::Plain,
                        label: "http://localhost:8080/health?ok=1&v=2#top".into(),
                        url: "http://localhost:8080/health?ok=1&v=2#top".into(),
                    },
                    InlineSpan::Text(" 与 ".into()),
                    InlineSpan::Link {
                        style: InlineStyle::Plain,
                        label: "http://[::1]:18789/api".into(),
                        url: "http://[::1]:18789/api".into(),
                    },
                ]
            }]
        );
        assert_eq!(
            items[1],
            vec![MdBlock::Paragraph {
                spans: vec![
                    InlineSpan::Text("行内代码 ".into()),
                    InlineSpan::Code("https://code.example.com/ignored".into()),
                    InlineSpan::Text(" 与显式链接 ".into()),
                    InlineSpan::Link {
                        style: InlineStyle::Plain,
                        label: "https://a.example.com".into(),
                        url: "https://b.example.com".into(),
                    },
                ]
            }]
        );
        assert_eq!(
            items[2],
            vec![MdBlock::Paragraph {
                spans: vec![
                    InlineSpan::Strong("加粗 ".into()),
                    InlineSpan::Link {
                        style: InlineStyle::Strong,
                        label: "https://bold.example.com/x".into(),
                        url: "https://bold.example.com/x".into(),
                    },
                    InlineSpan::Strong(" 后文".into()),
                    InlineSpan::Text(" 与无效前缀 foohttps://nope.example.com 和空协议 https://".into()),
                ]
            }]
        );

        // BlockQuote bare URL.
        assert_eq!(
            blocks[4],
            MdBlock::BlockQuote {
                blocks: vec![MdBlock::Paragraph {
                    spans: vec![
                        InlineSpan::Text("详见 ".into()),
                        InlineSpan::Link {
                            style: InlineStyle::Plain,
                            label: "https://quote.example.com/item".into(),
                            url: "https://quote.example.com/item".into(),
                        },
                        InlineSpan::Text("；".into()),
                    ],
                }],
            }
        );

        // Table cell bare URL.
        let MdBlock::Table { rows, .. } = &blocks[5] else {
            panic!("expected table, got {:?}", blocks[5]);
        };
        assert_eq!(
            rows[0][1],
            vec![InlineSpan::Link {
                style: InlineStyle::Plain,
                label: "https://devops.example.net/space/4084839170".into(),
                url: "https://devops.example.net/space/4084839170".into(),
            }]
        );

        // Fenced code block stays untouched.
        assert!(matches!(
            &blocks[6],
            MdBlock::CodeBlock { code, .. } if &**code == "https://codeblock.example.com/ignored\n"
        ));

        // Incremental streaming matches oneshot parsing identically.
        let mut doc = IncrementalMarkdownDoc::new();
        for ch in md.chars() {
            doc.push_delta(ch.encode_utf8(&mut [0; 4]));
        }
        doc.finalize();
        assert_eq!(doc.all_blocks().cloned().collect::<Vec<_>>(), blocks);
    }
}

#[test]
fn closed_shell_fence_evidence_survives_finalize() {
    for (text, want) in [
        ("```sh\nx\n```", true),
        ("~~~~bash\r\nx\r\n~~~~\r\n", true),
        ("```sh\nx\n", false),
        ("````sh\nx\n```", false),
        ("~~~sh\nx\n    ~~~", false),
        ("```sh\nx\n``` trailing", false),
    ] {
        let mut doc = IncrementalMarkdownDoc::from_complete(text);
        assert_eq!(
            matches!(
                doc.committed_blocks().first(),
                Some(MdBlock::CodeBlock { closed: true, .. })
            ),
            want,
            "{text}"
        );
        doc.replace_all("```zsh\ny");
        doc.finalize();
        assert!(matches!(
            doc.committed_blocks().first(),
            Some(MdBlock::CodeBlock { closed: false, .. })
        ));
    }
}

#[test]
fn partial_shell_fence_needs_last_marker() {
    let mut doc = IncrementalMarkdownDoc::new();
    doc.push_delta("```shell\nls\n``");
    assert!(matches!(
        doc.tail_blocks().first(),
        Some(MdBlock::CodeBlock { closed: false, .. })
    ));
    doc.push_delta("`\n");
    doc.finalize();
    assert!(
        matches!(doc.committed_blocks().first(),Some(MdBlock::CodeBlock{closed:true,code,..}) if &**code=="ls\n")
    );
}
