use crate::ui::ansi::{AnsiSgrState, parse_ansi_with_state};
use crate::ui::selectable_text::TimelineSelection;
use gpui::{FollowMode, HighlightStyle, Hsla, ListAlignment, ListState, SharedString, px};
use std::{collections::VecDeque, ops::Range, sync::Arc};

pub(super) const INITIAL_PAGE_BYTES: usize = 256 * 1024;
pub(super) const PREPEND_PAGE_BYTES: usize = 256 * 1024;
pub(super) const LOAD_ALL_RENDER_LIMIT: u64 = 4 * 1024 * 1024;
pub(super) const CLIPBOARD_FULL_COPY_LIMIT: u64 = 8 * 1024 * 1024;
const LIVE_WINDOW_MAX_BYTES: usize = 2 * 1024 * 1024;
const LINES_PER_BLOCK: usize = 32;
const MAX_LINE: usize = 4096;

pub(super) type ThemeKey = (bool, Hsla, Hsla);
pub(super) struct LogBlock {
    pub id: u64,
    offset: u64,
    raw_text: String,
    pub text: SharedString,
    pub highlights: Arc<[(Range<usize>, HighlightStyle)]>,
    entry_sgr: AnsiSgrState,
    exit_sgr: AnsiSgrState,
    byte_len: usize,
    lines: usize,
}

impl LogBlock {
    fn parse(id: u64, offset: u64, raw: &str, entry_sgr: AnsiSgrState, key: ThemeKey) -> Self {
        let (mut parsed, exit_sgr) = parse_ansi_with_state(raw, entry_sgr, key.0, key.1, key.2);
        // GPUI inserts a separator between selection participants. Keep the
        // real final LF in raw_text, not as an extra empty layout line.
        let lines = parsed.text.lines().count().max(1);
        if parsed.text.ends_with('\n') {
            parsed.text.pop();
        }
        Self {
            id,
            offset,
            raw_text: raw.into(),
            byte_len: raw.len(),
            lines,
            text: parsed.text.into(),
            highlights: parsed.highlights.into(),
            entry_sgr,
            exit_sgr,
        }
    }
}

pub(super) struct LogStreamModel {
    pub loaded_from: u64,
    pub loaded_end: u64,
    pub available_from: u64,
    pub total_bytes: u64,
    pub log_truncated: bool,
    pub logs_expired: bool,
    pub loading_earlier: bool,
    pub loading_all: bool,
    pub auto_follow: bool,
    pub has_unseen_output: bool,
    pub blocks: VecDeque<LogBlock>,
    pub list_state: ListState,
    pub selection: TimelineSelection,
    pub theme_key: ThemeKey,
    pub lines: usize,
    pub window_bytes: usize,
    pub copying: bool,
    pub exporting: bool,
    pub feedback: Option<(String, std::time::Instant)>,
    pub loaded: bool,
    pub gap: bool,
    pub browsing: bool,
    next_id: u64,
    pending_line_tail: String,
}

impl Default for LogStreamModel {
    fn default() -> Self {
        Self {
            loaded_from: 0,
            loaded_end: 0,
            available_from: 0,
            total_bytes: 0,
            log_truncated: false,
            logs_expired: false,
            loading_earlier: false,
            loading_all: false,
            auto_follow: false,
            has_unseen_output: false,
            blocks: VecDeque::new(),
            list_state: ListState::new(0, ListAlignment::Top, px(100.)),
            selection: Default::default(),
            theme_key: Default::default(),
            lines: 0,
            window_bytes: 0,
            copying: false,
            exporting: false,
            feedback: None,
            loaded: false,
            gap: false,
            browsing: false,
            next_id: 0,
            pending_line_tail: String::new(),
        }
    }
}

// Seal complete lines separately from the mutable final line. Keep CSI sequences
// together even on minified, newline-free output.
fn split_blocks(mut raw: &str, mut emit: impl FnMut(&str)) {
    while !raw.is_empty() {
        let mut n = 0;
        for _ in 0..LINES_PER_BLOCK {
            let rest = &raw[n..];
            if rest.is_empty() {
                break;
            }
            let len = rest.floor_char_boundary(rest.len().min(MAX_LINE));
            let prefix = &rest[..len];
            if let Some(newline) = prefix.find('\n') {
                n += newline + 1;
                continue;
            }
            if n == 0 {
                n = len;
                if rest.as_bytes().get(len) == Some(&b'\n') {
                    n += 1;
                } else if len < rest.len()
                    && let Some(esc) = prefix.rfind(['\x1b', '\u{009b}'])
                    && esc > 0
                    && !prefix[esc..].ends_with('m')
                {
                    n = esc;
                }
            }
            break;
        }
        emit(&raw[..n]);
        raw = &raw[n..];
    }
}

impl LogStreamModel {
    pub fn plain(&self, range: Range<usize>) -> String {
        let mut text = String::new();
        for b in self.blocks.iter().skip(range.start).take(range.len()) {
            text.push_str(&b.text);
            if b.raw_text.ends_with('\n') {
                text.push('\n');
            }
        }
        text
    }

    pub fn selection_text(&self, range: Range<usize>) -> String {
        let mut text = self.plain(range);
        if text.ends_with('\n') {
            text.pop();
        }
        text
    }

    pub fn display_state(&self) -> impl PartialEq + use<> {
        (
            self.loaded,
            self.loaded_from,
            self.loaded_end,
            self.available_from,
            self.total_bytes,
            self.log_truncated,
            self.logs_expired,
            self.auto_follow,
        )
    }

    pub fn cursor(&self) -> Option<u64> {
        (self.loaded && !self.browsing).then_some(self.loaded_end)
    }

    pub fn partial(&self) -> bool {
        self.loaded_from > self.available_from || self.browsing || self.gap
    }

    pub fn follow(&mut self) {
        self.auto_follow = true;
        self.has_unseen_output = false;
        self.list_state.set_follow_mode(FollowMode::Tail);
    }

    pub fn recolor(&mut self, key: ThemeKey) {
        if key == self.theme_key {
            return;
        }
        self.theme_key = key;
        self.propagate(0, Default::default(), true);
    }

    fn propagate(&mut self, start: usize, mut state: AnsiSgrState, force: bool) {
        let mut prev_end = None;
        for b in self.blocks.iter_mut().skip(start) {
            if prev_end.is_some_and(|end| end != b.offset) {
                state = AnsiSgrState::default();
            }
            prev_end = Some(b.offset + b.byte_len as u64);
            if !force && state == b.entry_sgr {
                break;
            }
            let (parsed, exit) = parse_ansi_with_state(
                &b.raw_text,
                state,
                self.theme_key.0,
                self.theme_key.1,
                self.theme_key.2,
            );
            b.entry_sgr = state;
            b.exit_sgr = exit;
            b.highlights = parsed.highlights.into();
            state = exit;
        }
    }

    fn splice(&self, old: Range<usize>, added: usize) {
        self.list_state.splice(old.clone(), added);
        self.selection.splice(old, added);
    }

    fn metadata(&mut self, page: &serde_json::Value) {
        self.available_from = page["availableFrom"].as_u64().unwrap_or_default();
        self.total_bytes = self
            .total_bytes
            .max(page["totalBytes"].as_u64().unwrap_or_default());
        self.log_truncated = page["logTruncated"] == true;
        self.logs_expired = page["logsExpired"] == true;
    }

    pub fn replace(&mut self, text: &str, key: ThemeKey) {
        *self = Self::default();
        self.total_bytes = text.len() as u64;
        self.append_text(0, self.total_bytes, text, false, key);
    }

    pub fn append_inline(&mut self, page: &serde_json::Value, key: ThemeKey) -> bool {
        let from = page["from"].as_u64().unwrap_or_default();
        let end = page["next"].as_u64().unwrap_or_default();
        if self.loaded
            && from == self.loaded_from
            && from <= self.loaded_end
            && self.loaded_end <= end
            && let Some(raw) = page["text"].as_str()
            && raw.len() as u64 == end - from
            && let Some(delta) = raw.get((self.loaded_end - from) as usize..)
        {
            self.metadata(page);
            return self.append_text(self.loaded_end, end, delta, true, key);
        }
        self.append(page, true, key)
    }

    pub fn append(&mut self, page: &serde_json::Value, active: bool, key: ThemeKey) -> bool {
        let from = page["from"].as_u64().unwrap_or_default();
        let text = page["text"].as_str().unwrap_or_default();
        let end = page["next"]
            .as_u64()
            .unwrap_or(from.saturating_add(text.len() as u64));
        self.metadata(page);
        self.append_text(from, end, text, active, key)
    }

    fn append_text(
        &mut self,
        from: u64,
        end: u64,
        text: &str,
        active: bool,
        key: ThemeKey,
    ) -> bool {
        let first = !self.loaded || from != self.loaded_end;
        if first {
            self.blocks.clear();
            self.list_state.reset(0);
            self.selection = Default::default();
            self.lines = 0;
            self.window_bytes = 0;
            self.pending_line_tail.clear();
            self.loaded_from = from;
            self.gap = false;
            self.browsing = false;
            if active && (!self.loaded || self.auto_follow) {
                self.follow();
            }
        }
        self.loaded = true;
        self.loaded_end = end;
        self.recolor(key);
        if !text.is_empty() {
            self.window_bytes += text.len();
            let old = self.blocks.len();
            let mut raw = std::mem::take(&mut self.pending_line_tail);
            let mut offset = from;
            if !raw.is_empty() {
                let tail = self.blocks.pop_back().unwrap();
                self.lines -= tail.lines;
                offset = tail.offset;
            }
            let start = self.blocks.len();
            raw.push_str(text);
            let mut state = self.blocks.back().map(|b| b.exit_sgr).unwrap_or_default();
            split_blocks(&raw, |s| {
                self.next_id += 1;
                let b = LogBlock::parse(self.next_id, offset, s, state, key);
                offset += s.len() as u64;
                state = b.exit_sgr;
                self.lines += b.lines;
                self.blocks.push_back(b);
            });
            if !raw.ends_with('\n') {
                self.pending_line_tail
                    .clone_from(&self.blocks.back().unwrap().raw_text);
            }
            let anchor = self.list_state.logical_scroll_top();
            self.splice(start..old, self.blocks.len() - start);
            if !self.auto_follow && (start..old).contains(&anchor.item_ix) {
                self.list_state.scroll_to(anchor);
            }
            if active && !self.auto_follow {
                self.has_unseen_output = true;
            }
            let limit = if active {
                LIVE_WINDOW_MAX_BYTES as u64
            } else {
                LOAD_ALL_RENDER_LIMIT
            };
            let mut removed = 0;
            while self.window_bytes as u64 > limit && self.blocks.len() > 1 {
                let b = self.blocks.pop_front().unwrap();
                self.window_bytes -= b.byte_len;
                self.loaded_from = self.blocks.front().unwrap().offset;
                self.lines -= b.lines;
                removed += 1;
            }
            if removed != 0 {
                self.splice(0..removed, 0);
            }
        }
        if !active && self.auto_follow {
            self.auto_follow = false;
            self.list_state.set_follow_mode(FollowMode::Normal);
        }
        // A live UTF-8 suffix can be incomplete. Wait for the next SSE
        // notification instead of spinning on the same cursor.
        end > from && end < self.total_bytes
    }

    pub fn prepend(&mut self, page: &serde_json::Value, active: bool) -> bool {
        let Some(from) = page["from"].as_u64() else {
            return false;
        };
        let Some(end) = page["next"].as_u64() else {
            return false;
        };
        if from >= end || end > self.loaded_from {
            return false;
        }
        self.metadata(page);
        let mut raw = page["text"].as_str().unwrap_or_default().to_owned();
        if raw.is_empty() {
            return false;
        }
        self.window_bytes += raw.len();
        let anchor = self.list_state.logical_scroll_top();
        self.list_state.pause_following_tail();
        self.auto_follow = false;
        let gap = end != self.loaded_from;
        self.gap |= gap;
        // Reassemble an escape or CR overwrite split at a non-aligned page edge.
        let join = !gap && !raw.ends_with('\n') && !self.blocks.is_empty();
        if join {
            let head = self.blocks.pop_front().unwrap();
            self.lines -= head.lines;
            raw.push_str(&head.raw_text);
        }
        let mut state = AnsiSgrState::default();
        let mut added = Vec::new();
        let mut offset = from;
        split_blocks(&raw, |s| {
            self.next_id += 1;
            let b = LogBlock::parse(self.next_id, offset, s, state, self.theme_key);
            offset += s.len() as u64;
            state = b.exit_sgr;
            self.lines += b.lines;
            added.push(b);
        });
        let n = added.len();
        for b in added.into_iter().rev() {
            self.blocks.push_front(b);
        }
        if !gap {
            self.propagate(n, state, false);
        }
        self.loaded_from = from;
        let replaced = usize::from(join);
        self.splice(0..replaced, n);
        self.list_state.scroll_to(gpui::ListOffset {
            item_ix: anchor.item_ix + n - replaced,
            ..anchor
        });
        // Deep history is a bounded reading window. Rejoin the live tail explicitly.
        let limit = if active {
            LIVE_WINDOW_MAX_BYTES as u64
        } else {
            LOAD_ALL_RENDER_LIMIT
        };
        let old = self.blocks.len();
        while self.window_bytes as u64 > limit && self.blocks.len() > n {
            let b = self.blocks.pop_back().unwrap();
            self.window_bytes -= b.byte_len;
            let last = self.blocks.back().unwrap();
            self.loaded_end = last.offset + last.byte_len as u64;
            self.lines -= b.lines;
            self.browsing = true;
        }
        if old != self.blocks.len() {
            self.splice(self.blocks.len()..old, 0);
        }
        self.pending_line_tail.clear();
        if let Some(b) = self.blocks.back()
            && !b.raw_text.ends_with('\n')
        {
            self.pending_line_tail.clone_from(&b.raw_text);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn page(from: u64, text: &str) -> Value {
        let next = from + text.len() as u64;
        json!({"from":from, "next":next, "totalBytes":next, "availableFrom":0, "text":text})
    }

    #[test]
    fn ordinary_log_is_complete_and_chunked() {
        let raw = "0123456789\n".repeat(1024);
        let mut m = LogStreamModel::default();
        assert!(!m.append(&page(0, &raw), false, Default::default()));
        assert_eq!(m.loaded_from, 0);
        assert_eq!(m.loaded_end, 11 * 1024);
        assert!(!m.partial());
        assert_eq!(m.blocks.len(), 32);
        assert_eq!(m.list_state.item_count(), 32);
        assert_eq!(m.plain(0..usize::MAX), raw);
        assert_eq!(m.plain(1..2), "0123456789\n".repeat(32));
    }

    #[test]
    fn aligned_history_preserves_anchor_and_propagates_until_reset() {
        let prefix = "\x1b[31mstart\n";
        let tail = format!(
            "{}reset\x1b[0m\n{}end",
            "red\n".repeat(32),
            "plain\n".repeat(31)
        );
        let mut m = LogStreamModel::default();
        m.append(&page(prefix.len() as u64, &tail), false, Default::default());
        assert!(m.partial());
        assert_eq!(m.plain(0..1), "red\n".repeat(32));
        let id = m.blocks[0].id;
        let last = m.blocks[2].highlights.clone();
        m.list_state.scroll_to(gpui::ListOffset {
            item_ix: 1,
            offset_in_item: px(12.),
        });
        assert!(m.prepend(&page(0, prefix), false));
        let top = m.list_state.logical_scroll_top();
        assert_eq!((top.item_ix, top.offset_in_item), (2, px(12.)));
        assert_eq!(m.blocks[1].id, id);
        assert_eq!(m.blocks[1].entry_sgr, m.blocks[0].exit_sgr);
        assert!(!m.blocks[1].highlights.is_empty());
        assert_eq!(m.blocks[2].exit_sgr, AnsiSgrState::default());
        assert!(Arc::ptr_eq(&last, &m.blocks[3].highlights));
        assert!(!m.prepend(&page(0, prefix), false));
        assert_eq!(
            m.plain(0..usize::MAX),
            crate::ui::ansi::strip_ansi(&format!("{prefix}{tail}"))
        );
        assert!(!m.partial());
    }

    #[test]
    fn pending_progress_and_escape_sequences_are_reassembled() {
        let mut m = LogStreamModel::default();
        m.append(&page(0, "\x1b[34mok\n10%\r"), true, Default::default());
        let id = m.blocks[0].id;
        let cached = m.blocks[0].highlights.clone();
        m.auto_follow = false;
        for s in ["90%", "\r100%\x1b[", "0m\r", "\nnext"] {
            m.append(&page(m.loaded_end, s), true, Default::default());
        }
        assert!(m.has_unseen_output);
        assert_eq!(m.blocks[0].id, id);
        assert!(Arc::ptr_eq(&cached, &m.blocks[0].highlights));
        assert_eq!(m.plain(0..usize::MAX), "ok\n100%\nnext");
        assert_eq!(m.pending_line_tail, "next");
        assert!(m.blocks.back().unwrap().highlights.is_empty());
        m.follow();
        assert!(!m.has_unseen_output && m.auto_follow);
        m.recolor((true, Default::default(), Default::default()));
        assert!(!Arc::ptr_eq(&cached, &m.blocks[0].highlights));
        assert_eq!(m.plain(0..usize::MAX), "ok\n100%\nnext");
    }

    #[test]
    fn live_window_discards_only_sealed_prefix_and_history_is_bounded() {
        let mut m = LogStreamModel::default();
        let raw = "x".repeat(1023) + "\n";
        let batch = raw.repeat(256);
        for _ in 0..9 {
            m.append(&page(m.loaded_end, &batch), true, Default::default());
        }
        assert_eq!(m.loaded_from, INITIAL_PAGE_BYTES as u64);
        assert_eq!(m.plain(0..usize::MAX), batch.repeat(8));
        assert_eq!(m.list_state.item_count(), m.blocks.len());
        assert!(m.prepend(&page(0, &batch), true));
        assert!(m.browsing);
        assert_eq!(m.loaded_end, LIVE_WINDOW_MAX_BYTES as u64);
        assert_eq!(m.list_state.item_count(), m.blocks.len());
    }

    #[test]
    fn long_unicode_line_and_non_aligned_escape_are_lossless() {
        let mut m = LogStreamModel::default();
        let text = "中🙂".repeat(8000);
        let prefix = "\x1b[3";
        m.append(
            &page(prefix.len() as u64, &format!("2m{text}")),
            false,
            Default::default(),
        );
        assert!(m.prepend(&page(0, prefix), false));
        assert_eq!(m.plain(0..usize::MAX), text);
        assert!(
            m.blocks
                .iter()
                .all(|b| b.byte_len <= MAX_LINE && !b.highlights.is_empty())
        );
        assert_eq!(m.list_state.item_count(), m.blocks.len());
    }

    #[test]
    fn overlapping_inline_snapshots_keep_sealed_rows_and_skip_duplicates() {
        let mut m = LogStreamModel::default();
        let first = page(0, "start\nprogress\r");
        m.append_inline(&first, Default::default());
        let id = m.blocks[0].id;
        let second = page(0, "start\nprogress\rdone\n");
        for _ in 0..2 {
            assert!(!m.append_inline(&second, Default::default()));
            assert_eq!(m.blocks[0].id, id);
            assert_eq!(m.plain(0..usize::MAX), "start\ndone\n");
            assert_eq!(m.window_bytes, "start\nprogress\rdone\n".len());
        }
        m.append_inline(&page(704, "tail"), Default::default());
        assert_eq!(m.loaded_from, 704);
        assert_eq!(m.plain(0..usize::MAX), "tail");
    }

    #[test]
    fn missing_disk_span_is_neither_rendered_nor_charged_to_the_window() {
        let mut m = LogStreamModel::default();
        m.append(&page(12 << 20, "tail\n"), false, Default::default());
        let mut head = page(0, "\x1b[31mhead\n");
        head["gap"] = true.into();
        head["logTruncated"] = true.into();
        assert!(m.prepend(&head, false));
        assert!(m.gap && m.log_truncated && m.partial());
        assert!(!m.browsing);
        assert_eq!(m.plain(0..usize::MAX), "head\ntail\n");
        assert_eq!(m.selection_text(0..2), "head\ntail");
        assert_eq!(m.window_bytes, 15);
        assert!(m.blocks[1].highlights.is_empty());
        m.recolor((true, Default::default(), Default::default()));
        assert!(m.blocks[1].highlights.is_empty());
    }

    #[test]
    fn four_mib_load_all_preserves_every_line() {
        let mut m = LogStreamModel::default();
        let line = "a".repeat(255) + "\n";
        let batch = line.repeat(INITIAL_PAGE_BYTES / line.len());
        for i in (0..16).rev() {
            let p = page(i * INITIAL_PAGE_BYTES as u64, &batch);
            if i == 15 {
                m.append(&p, false, Default::default());
            } else {
                assert!(m.prepend(&p, false));
            }
        }
        assert!(!m.partial());
        assert_eq!(m.window_bytes as u64, LOAD_ALL_RENDER_LIMIT);
        assert_eq!(m.plain(0..usize::MAX), batch.repeat(16));
    }
}
