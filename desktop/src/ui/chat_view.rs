use gpui::prelude::FluentBuilder as _;
use crate::api::client::ApiClient;
use crate::api::types::{CacheAnomalyView, CompatibilityNoticeView, UsageView};
use crate::markdown::diff::InlineDiff;
use crate::markdown::incremental::IncrementalMarkdownDoc;
use crate::state::patch::{FileOp, PatchFile};
use crate::state::session_vm::{
    BackgroundTaskBrief, DisplayTurn, HostedToolStatusItem, SessionViewModel, TodoSnapshot,
    ToolCallItem, TurnSegment, WorkCommand, WorkDocument, todo_progress,
};
use crate::ui::a11y::{a11y_heading, a11y_label, a11y_label_with, is_activation_key, named_id};
use crate::ui::ansi::{has_ansi, selectable_ansi_text, strip_ansi};
use crate::ui::app_shell::{copy_button, work_panel::OnWorkAction};
use crate::ui::image_cache::{fit_inline_box, lookup_image_dimensions};
use crate::ui::image_viewer::{ImagePreviewItem, OnPreviewImage};
use crate::ui::markdown_view::{patch_diff_lines, render_compact_markdown_doc, render_diff_lines};
use crate::ui::preferences::ConversationStepsMode;
use crate::ui::selectable_text::selectable_text;
use crate::ui::spinner::Spinner;
use crate::ui::theme::typography;
use gpui::{
    Anchor, AnyElement, App, ElementId, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, StyleRefinement, Styled, StyledImage as _, Window, div, img,
    px, relative, rems,
};
use gpui_base::GlobalState;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::popover::Popover;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme, Icon, Selectable, Sizable as _, StyledExt, h_flex, v_flex};
use gpui_kit_assets::IconName;
use reqwest::Url;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityExpansion {
    Collapsed,
    Recent,
    Expanded,
}

pub type ActivityOverrides = HashMap<String, ActivityExpansion>;
pub const RECENT_ACTIVITY_LIMIT: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityToggleAction {
    Toggle { last_activity: bool },
    ExpandAll,
}

type OnToggleActivity =
    Rc<dyn Fn(String, ActivityExpansion, bool, ActivityToggleAction, &mut App)>;

/// Shared horizontal bounds for timeline content and the controls below it.
pub(super) fn chat_content_column() -> gpui::Div {
    div().w_full().max_w(px(780.)).mx_auto().px_6()
}

pub struct ChatEmptyStateContext {
    pub primary_root: String,
    pub show_model_setup_hint: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubagentLiveStats {
    pub steps_count: u64,
    pub screenshot_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentCompactionStatus {
    count: u32,
    status: String,
    budget_before: u64,
    budget_after: u64,
    threshold: u64,
    event_count: u32,
    error: Option<String>,
}

impl SubagentCompactionStatus {
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        let status = value.get("status")?.as_str()?;
        if !matches!(status, "compacting" | "completed" | "failed") {
            return None;
        }
        let number = |key: &str| {
            value
                .get(key)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
        };
        let count = |key| u32::try_from(number(key)).unwrap_or(u32::MAX);
        Some(Self {
            count: count("count"),
            status: status.into(),
            budget_before: number("budgetBefore"),
            budget_after: number("budgetAfter"),
            threshold: number("threshold"),
            event_count: count("eventCount"),
            error: value
                .get("error")
                .and_then(serde_json::Value::as_str)
                .filter(|error| !error.is_empty())
                .map(str::to_owned),
        })
    }

    fn label(&self, running: bool) -> String {
        match self.status.as_str() {
            "compacting" if running => "压缩上下文中…".into(),
            "compacting" => "上下文压缩已中断".into(),
            "failed" => "压缩失败".into(),
            _ if self.budget_before > 0 && self.budget_after > 0 => {
                let tokens =
                    |count| format_compact_tokens(i32::try_from(count).unwrap_or(i32::MAX));
                format!(
                    "已压缩 {} 次 · {}→{}",
                    self.count,
                    tokens(self.budget_before),
                    tokens(self.budget_after)
                )
            }
            _ => format!("已压缩 {} 次", self.count),
        }
    }
}

pub struct ChatTimelineCallbacks {
    pub on_stage_terminal: Option<super::terminal::StageCallback>,
    pub(crate) on_work_action: OnWorkAction,
    pub latest_steps: std::collections::HashMap<(String, String), String>,
    pub subagent_live_stats: std::collections::HashMap<(String, String), SubagentLiveStats>,
    pub subagent_usage: std::collections::HashMap<(String, String), ReplyUsage>,
    pub subagent_compaction: HashMap<(String, String), SubagentCompactionStatus>,
    pub background_tasks: HashMap<String, BackgroundTaskBrief>,
    pub selected_agent: Option<(String, String)>,
    pub selected_shell: Option<(String, String)>,
    pub running: bool,
    pub steps_mode: ConversationStepsMode,
    pub copied_key: Option<String>,
    pub on_copy_text: crate::ui::AppCallback2<String, String>,
    pub on_open_agent: crate::ui::AppCallback2<String, String>,
    pub on_cancel_subagent: crate::ui::AppCallback<String>,
    pub on_open_shell: Option<crate::ui::AppCallback2<String, String>>,
    pub on_open_background_task: crate::ui::AppCallback<String>,
    pub on_toggle_thinking: crate::ui::AppCallback<String>,
    pub on_toggle_tool: crate::ui::AppCallback<String>,
    pub on_toggle_activity: OnToggleActivity,
    pub on_rollback: crate::ui::WindowCallback<String>,
    pub expanded_tools: HashSet<String>,
    pub pending_call_id: Option<String>,
    pub on_focus_question: crate::ui::WindowAction,
    pub on_open_settings: crate::ui::AppAction,
    pub on_inspect_file: crate::ui::AppCallback<String>,
    pub on_preview_image: OnPreviewImage,
    pub id_prefix: Option<String>,
    pub a11y_prefix: Option<String>,
    pub allow_rollback: bool,
}

impl ChatTimelineCallbacks {
    fn scope_str(&self, raw: impl std::fmt::Display) -> String {
        match &self.id_prefix {
            Some(prefix) => format!("{prefix}{raw}"),
            None => raw.to_string(),
        }
    }

    fn scope_id(&self, raw: impl std::fmt::Display) -> gpui::ElementId {
        named_id(self.scope_str(raw))
    }

    fn scope_a11y(&self, raw: &str) -> String {
        match &self.a11y_prefix {
            Some(prefix) => {
                if let Some(rest) = raw.strip_prefix("tuka.chat.") {
                    format!("{prefix}.{rest}")
                } else if let Some(rest) = raw.strip_prefix("tuka.tool.") {
                    format!("{prefix}.tool.{rest}")
                } else {
                    format!("{prefix}.{raw}")
                }
            }
            None => raw.to_string(),
        }
    }
}

/// Formats token counts compactly for UI display (e.g. `3.95M`, `144.7k`, `820`).
pub fn format_compact_tokens(tokens: i32) -> String {
    let n = i64::from(tokens);
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Formats exact token counts with thousands separators (e.g. `910,699`, `2,518`, `388`).
pub(super) fn format_exact_tokens(tokens: i64) -> String {
    let negative = tokens < 0;
    let digits = tokens.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + usize::from(negative));
    if negative {
        out.push('-');
    }
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Formats a URL cleanly for compact UI badges by stripping noisy query params.
pub fn format_short_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(parsed) = Url::parse(trimmed)
        && let Some(host) = parsed.host_str()
    {
        let host = host.strip_prefix("www.").unwrap_or(host);
        let path = parsed.path().trim_end_matches('/');
        if path.is_empty() || path == "/" {
            return host.to_string();
        }
        let combined = format!("{host}{path}");
        if combined.chars().count() > 48 {
            let prefix: String = combined.chars().take(46).collect();
            return format!("{prefix}…");
        }
        return combined;
    }
    if trimmed.chars().count() > 48 {
        let prefix: String = trimmed.chars().take(46).collect();
        format!("{prefix}…")
    } else {
        trimmed.to_string()
    }
}

/// Strips noisy PowerShell UTF-8 encoding boilerplate from collapsed shell command previews
/// so users immediately see the actual command being executed.
pub(crate) fn clean_shell_preview(cmd: &str) -> &str {
    let mut s = cmd.trim();
    loop {
        let before = s;
        for prefix in [
            "$ErrorActionPreference='Stop';",
            "$ErrorActionPreference = 'Stop';",
            "$env:PYTHONUTF8=1;",
            "$env:PYTHONUTF8 = 1;",
            "[Console]::OutputEncoding=[Text.UTF8Encoding]::new();",
            "[Console]::OutputEncoding = [Text.UTF8Encoding]::new();",
            "[Console]::InputEncoding=[Text.UTF8Encoding]::new();",
            "$OutputEncoding=[Text.UTF8Encoding]::new();",
            "$OutputEncoding = [Text.UTF8Encoding]::new();",
            "chcp 65001 > $null;",
        ] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim_start();
            }
        }
        // Also strip generic "[Console]::OutputEncoding=...;" prefix variants
        if (s.starts_with("[Console]::OutputEncoding=") || s.starts_with("$OutputEncoding="))
            && let Some(idx) = s.find(';')
        {
            s = s[idx + 1..].trim_start();
        }
        if s == before {
            break;
        }
    }
    let first_line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && *l != "@'" && *l != "@\"")
        .unwrap_or(cmd.trim());
    let cleaned = first_line.trim();
    if cleaned.is_empty() {
        cmd.lines().next().unwrap_or("").trim()
    } else {
        cleaned
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ActivitySegmentRef {
    turn_idx: usize,
    seg_idx: usize,
}

/// Activity can span model turns, but never crosses visible prose or a user message.
#[derive(Debug, PartialEq, Eq)]
enum TimelineItem {
    Activity(Vec<ActivitySegmentRef>),
    Thinking(Vec<ActivitySegmentRef>),
    Compaction(usize),
    UserTurn(usize),
    Artifact {
        turn_idx: usize,
        key: String,
        attach_usage: bool,
    },
    AssistantBody {
        turn_idx: usize,
        seg_idx: usize,
        is_last_text_in_turn: bool,
        attach_error: bool,
        attach_usage: bool,
    },
    AssistantError {
        turn_idx: usize,
        attach_usage: bool,
    },
    RequestUsage(usize),
    ReplyUsageFooter(std::ops::Range<usize>),
}

fn visible_segment(seg: &TurnSegment) -> bool {
    match seg {
        TurnSegment::Thinking(doc) | TurnSegment::Text(doc) => !doc.raw_text().trim().is_empty(),
        TurnSegment::HostedTools(range) | TurnSegment::ToolCalls(range) => !range.is_empty(),
    }
}

fn completed_usage(turn: &DisplayTurn) -> Option<&UsageView> {
    turn.usage
        .as_ref()
        .filter(|u| !turn.partial && u.has_tokens())
}

fn activity_request_slices(
    segments: &[ActivitySegmentRef],
) -> impl DoubleEndedIterator<Item = &[ActivitySegmentRef]> {
    // Deltas and their canonical response share a DisplayTurn. Tool results
    // update the originating calls instead of creating another DisplayTurn.
    segments.chunk_by(|a, b| a.turn_idx == b.turn_idx)
}

fn segment_has_visible_activity(turn: &DisplayTurn, seg_ref: ActivitySegmentRef) -> bool {
    match turn.segments.get(seg_ref.seg_idx) {
        Some(TurnSegment::ToolCalls(range)) => turn.tool_calls[range.clone()]
            .iter()
            .any(|call| TodoSnapshot::from_call(call).is_none()),
        Some(TurnSegment::Thinking(_) | TurnSegment::HostedTools(_)) => true,
        _ => false,
    }
}

fn slice_has_visible_activity(turns: &[DisplayTurn], slice: &[ActivitySegmentRef]) -> bool {
    slice
        .iter()
        .any(|&seg_ref| segment_has_visible_activity(&turns[seg_ref.turn_idx], seg_ref))
}

fn visible_activity_request_ranges<'a>(
    turns: &'a [DisplayTurn],
    segments: &'a [ActivitySegmentRef],
) -> impl Iterator<Item = (usize, usize)> + 'a {
    let mut end = 0;
    activity_request_slices(segments).filter_map(move |slice| {
        let start = end;
        end += slice.len();
        slice_has_visible_activity(turns, slice).then_some((start, end))
    })
}

struct RecentActivity {
    hidden_count: usize,
    ranges: smallvec::SmallVec<[(usize, usize); RECENT_ACTIVITY_LIMIT]>,
}

fn activity_recent_window(
    turns: &[DisplayTurn],
    segments: &[ActivitySegmentRef],
) -> RecentActivity {
    // Walk backwards so even a long tool loop only stores the visible suffix.
    let mut start = segments.len();
    let mut visible = activity_request_slices(segments).rev().filter_map(|slice| {
        let end = start;
        start -= slice.len();
        slice_has_visible_activity(turns, slice).then_some((start, end))
    });
    let mut ranges = smallvec::SmallVec::new();
    ranges.extend(visible.by_ref().take(RECENT_ACTIVITY_LIMIT));
    ranges.reverse();
    RecentActivity {
        hidden_count: visible.count(),
        ranges,
    }
}

fn activity_continuation_starts(items: &[TimelineItem]) -> HashSet<ActivitySegmentRef> {
    let mut seen_turns = HashSet::new();
    let mut continuations = HashSet::new();
    for item in items {
        if let TimelineItem::Activity(segments) = item {
            for slice in activity_request_slices(segments) {
                let first = slice[0];
                if !seen_turns.insert(first.turn_idx) {
                    continuations.insert(first);
                }
            }
        }
    }
    continuations
}

fn activity_request_label(number: usize, continuation: bool) -> (String, String) {
    if continuation {
        (
            format!("第 {number} 次模型调用（续）"),
            format!("第 {number} 次调用（续）"),
        )
    } else {
        (
            format!("第 {number} 次模型调用"),
            format!("第 {number} 次调用"),
        )
    }
}

fn activity_slice_usage<'a>(
    turns: &'a [DisplayTurn],
    slice: &[ActivitySegmentRef],
) -> Option<&'a DisplayTurn> {
    let last = slice.last()?;
    let turn = &turns[last.turn_idx];
    (turn.error.is_none()
        && completed_usage(turn).is_some()
        && turn.segments.iter().rposition(visible_segment) == Some(last.seg_idx))
    .then_some(turn)
}

fn is_model_request(turn: &DisplayTurn) -> bool {
    !turn.is_user()
        && !turn.is_compaction()
        && (!turn.segments.is_empty() || !turn.response_id.is_empty() || turn.usage.is_some())
}

fn model_request_numbers(turns: &[DisplayTurn]) -> Vec<usize> {
    let mut number = 0;
    turns
        .iter()
        .map(|turn| {
            if turn.is_user() {
                number = 0;
                0
            } else if is_model_request(turn) {
                number += 1;
                number
            } else {
                0
            }
        })
        .collect()
}

fn flush_activity_segments(
    items: &mut Vec<TimelineItem>,
    pending: &mut Vec<ActivitySegmentRef>,
    turns: &[DisplayTurn],
) {
    if pending.is_empty() {
        return;
    }
    let segments = std::mem::take(pending);
    let has_tools = segments.iter().any(|seg_ref| {
        matches!(
            turns[seg_ref.turn_idx].segments.get(seg_ref.seg_idx),
            Some(TurnSegment::ToolCalls(range)) if !range.is_empty()
        ) || matches!(
            turns[seg_ref.turn_idx].segments.get(seg_ref.seg_idx),
            Some(TurnSegment::HostedTools(range)) if !range.is_empty()
        )
    });
    if has_tools {
        items.push(TimelineItem::Activity(segments));
    } else {
        items.push(TimelineItem::Thinking(segments));
    }
}

fn timeline_items(turns: &[DisplayTurn], running: bool) -> Vec<TimelineItem> {
    let mut items = Vec::new();
    let mut pending = Vec::new();
    let mut has_usage = false;
    let mut reply_start = 0;
    for (idx, turn) in turns.iter().enumerate() {
        if turn.is_user() {
            flush_activity_segments(&mut items, &mut pending, turns);
            if has_usage {
                items.push(TimelineItem::ReplyUsageFooter(reply_start..idx));
            }
            items.push(TimelineItem::UserTurn(idx));
            has_usage = false;
            reply_start = idx + 1;
            continue;
        }
        if turn.is_compaction() {
            flush_activity_segments(&mut items, &mut pending, turns);
            if has_usage {
                items.push(TimelineItem::ReplyUsageFooter(reply_start..idx));
                has_usage = false;
                reply_start = idx + 1;
            }
            items.push(TimelineItem::Compaction(idx));
            continue;
        }
        let has_request_usage = completed_usage(turn).is_some();
        has_usage |= has_request_usage;
        let last_seg_idx = turn.segments.iter().rposition(visible_segment);
        let last_text_seg_idx = turn.segments.iter().rposition(
            |seg| matches!(seg, TurnSegment::Text(doc) if !doc.raw_text().trim().is_empty()),
        );
        for (seg_idx, seg) in turn.segments.iter().enumerate() {
            if !visible_segment(seg) {
                continue;
            }
            match seg {
                TurnSegment::Text(_) => {
                    flush_activity_segments(&mut items, &mut pending, turns);
                    let is_last_seg = Some(seg_idx) == last_seg_idx;
                    let is_last_text_in_turn = Some(seg_idx) == last_text_seg_idx;
                    let attach_error = is_last_seg && turn.error.is_some();
                    let attach_usage = is_last_seg && has_request_usage;
                    items.push(TimelineItem::AssistantBody {
                        turn_idx: idx,
                        seg_idx,
                        is_last_text_in_turn,
                        attach_error,
                        attach_usage,
                    });
                }
                TurnSegment::ToolCalls(range)
                    if range.len() == 1
                        && let Some(doc) =
                            WorkDocument::from_call(&turn.tool_calls[range.start]) =>
                {
                    flush_activity_segments(&mut items, &mut pending, turns);
                    items.push(TimelineItem::Artifact {
                        turn_idx: idx,
                        key: doc.key,
                        attach_usage: Some(seg_idx) == last_seg_idx
                            && has_request_usage
                            && turn.error.is_none(),
                    });
                }
                _ => pending.push(ActivitySegmentRef {
                    turn_idx: idx,
                    seg_idx,
                }),
            }
        }

        if turn.error.is_some() && (last_seg_idx.is_none() || last_seg_idx != last_text_seg_idx) {
            flush_activity_segments(&mut items, &mut pending, turns);
            items.push(TimelineItem::AssistantError {
                turn_idx: idx,
                attach_usage: has_request_usage,
            });
        }

        if has_request_usage && last_seg_idx.is_none() && turn.error.is_none() {
            flush_activity_segments(&mut items, &mut pending, turns);
            items.push(TimelineItem::RequestUsage(idx));
        }
    }
    flush_activity_segments(&mut items, &mut pending, turns);
    if has_usage && !running {
        items.push(TimelineItem::ReplyUsageFooter(reply_start..turns.len()));
    }
    items
}

fn resolve_activity_todo_sources(
    turns: &[DisplayTurn],
    items: &[TimelineItem],
) -> Vec<Vec<(usize, usize)>> {
    let mut result = vec![Vec::new(); items.len()];
    let mut current: Vec<(Option<&str>, (usize, usize))> = Vec::new();
    for (item_idx, item) in items.iter().enumerate() {
        match item {
            TimelineItem::UserTurn(_) => current.clear(),
            TimelineItem::Activity(segments) => {
                for (turn_idx, tool_idx, tc) in activity_tools(turns, segments) {
                    let Some(snapshot) = TodoSnapshot::from_call(tc) else {
                        continue;
                    };
                    let key = snapshot.work_id;
                    if let Some((_, source)) = current.iter_mut().find(|(seen, _)| *seen == key) {
                        *source = (turn_idx, tool_idx);
                    } else {
                        current.push((key, (turn_idx, tool_idx)));
                    }
                }
                result[item_idx] = current.iter().map(|(_, source)| *source).collect();
            }
            _ => {}
        }
    }
    result
}

fn activity_todos<'a>(
    turns: &'a [DisplayTurn],
    sources: &'a [(usize, usize)],
) -> impl Iterator<Item = TodoSnapshot<'a>> {
    sources.iter().filter_map(|&(turn, tool)| {
        TodoSnapshot::from_call(turns.get(turn)?.tool_calls.get(tool)?)
    })
}

fn timeline_assistant_headers(items: &[TimelineItem]) -> Vec<bool> {
    let mut flags = Vec::with_capacity(items.len());
    let mut show_header = true;
    for item in items {
        match item {
            TimelineItem::UserTurn(_) => {
                flags.push(false);
                show_header = true;
            }
            TimelineItem::Compaction(_)
            | TimelineItem::RequestUsage(_)
            | TimelineItem::ReplyUsageFooter(_) => {
                flags.push(false);
            }
            _ => {
                flags.push(show_header);
                show_header = false;
            }
        }
    }
    flags
}

fn activity_segments_running(
    segments: &[ActivitySegmentRef],
    is_tail_timeline_item: bool,
    last_user_idx: Option<usize>,
    session_running: bool,
) -> (bool, bool) {
    let first_turn_idx = segments.first().map_or(0, |s| s.turn_idx);
    let in_tail_assistant_turn =
        session_running && last_user_idx.is_none_or(|user_idx| first_turn_idx > user_idx);
    let is_tail_range = session_running && is_tail_timeline_item && in_tail_assistant_turn;
    (in_tail_assistant_turn, is_tail_range)
}

pub fn default_activity_expansion(
    is_tail_range: bool,
    steps_mode: ConversationStepsMode,
) -> ActivityExpansion {
    if is_tail_range && steps_mode == ConversationStepsMode::Verbose {
        ActivityExpansion::Expanded
    } else {
        ActivityExpansion::Collapsed
    }
}

pub fn resolve_activity_expansion(
    activity_overrides: &ActivityOverrides,
    key: &str,
    is_tail_range: bool,
    steps_mode: ConversationStepsMode,
) -> ActivityExpansion {
    activity_overrides
        .get(key)
        .copied()
        .unwrap_or_else(|| default_activity_expansion(is_tail_range, steps_mode))
}

pub fn toggle_activity_override(
    activity_overrides: &mut ActivityOverrides,
    key: String,
    current_expansion: ActivityExpansion,
    is_tail_range: bool,
    steps_mode: ConversationStepsMode,
    action: ActivityToggleAction,
) {
    // The latest group can still be opened after prose arrives or the run ends.
    let next = match (action, current_expansion) {
        (ActivityToggleAction::ExpandAll, _) => ActivityExpansion::Expanded,
        (ActivityToggleAction::Toggle { last_activity }, ActivityExpansion::Collapsed) => {
            if last_activity && steps_mode == ConversationStepsMode::Default {
                ActivityExpansion::Recent
            } else {
                ActivityExpansion::Expanded
            }
        }
        _ => ActivityExpansion::Collapsed,
    };
    if next == default_activity_expansion(is_tail_range, steps_mode) {
        activity_overrides.remove(&key);
    } else {
        activity_overrides.insert(key, next);
    }
}

fn activity_group_key(session_id: &str, first: ActivitySegmentRef, turn: &DisplayTurn) -> String {
    // Unlike DisplayTurn.key, the index, segment position, and invocation survive
    // partial -> canonical replacement.
    if first.seg_idx == 0 {
        format!(
            "activity:{session_id}:{}:{}",
            turn.invocation_id, first.turn_idx
        )
    } else {
        format!(
            "activity:{session_id}:{}:{}:seg{}",
            turn.invocation_id, first.turn_idx, first.seg_idx
        )
    }
}

fn is_mcp_outcome_unknown(tc: &ToolCallItem) -> bool {
    matches!(tc.name.as_str(), "mcp_call" | "mcp_search")
        && res_str(tc, "error_code") == "outcome_unknown"
}

fn mcp_has_warnings(tc: &ToolCallItem) -> bool {
    tc.name == "mcp_search"
        && tc
            .result
            .as_ref()
            .and_then(|r| r.get("warnings"))
            .and_then(|w| w.as_array())
            .is_some_and(|arr| !arr.is_empty())
}

fn mcp_preview(tc: &ToolCallItem) -> Option<String> {
    let keys: &[&str] = match tc.name.as_str() {
        "mcp_search" => &["server", "query", "name"],
        "mcp_call" => &["server", "name"],
        _ => return None,
    };
    let mut fields: Vec<_> = keys
        .iter()
        .map(|k| {
            let arg = arg_str(tc, k);
            if arg.is_empty() { res_str(tc, k) } else { arg }
        })
        .filter(|s| !s.is_empty())
        .collect();
    if res_str(tc, "error_code") == "outcome_unknown" {
        fields.insert(0, "结果未知");
    }
    Some(
        fields
            .join(" · ")
            .replace(['\r', '\n'], " ")
            .chars()
            .take(96)
            .collect(),
    )
}

fn tool_label(tc: &ToolCallItem) -> &str {
    if tc.name == "mcp_search" && mcp_preview(tc).is_some_and(|p| p.is_empty()) {
        "查看 MCP 服务"
    } else {
        activity_tool_label(&tc.name)
    }
}

fn async_tool_preview(tc: &ToolCallItem) -> Option<String> {
    let args = tc.args.as_ref()?;
    match tc.name.as_str() {
        "await_task" => {
            let ids = args.get("task_ids").and_then(|v| v.as_array())?;
            let first = ids.first().and_then(|v| v.as_str()).filter(|s| !s.is_empty())?;
            let short = first.get(..6).unwrap_or(first);
            let mut label = if ids.len() > 1 {
                format!("#{short} 等 {} 项", ids.len())
            } else {
                format!("#{short}")
            };
            match args.get("wait_for").and_then(|v| v.as_str()) {
                Some("all") => label.push_str(" · 全部完成"),
                Some("any") => label.push_str(" · 任意完成"),
                _ => {}
            }
            if let Some(secs) = args.get("timeout_seconds").and_then(|v| v.as_u64()) {
                label.push_str(&format!(" · 超时 {secs}s"));
            } else {
                label.push_str(" · 超时 60s");
            }
            if tc
                .result
                .as_ref()
                .and_then(|r| r.get("timed_out"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                label.push_str(" · 等待超时");
            }
            Some(label)
        }
        "task_output" => {
            let id = args.get("task_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty())?;
            let short = id.get(..6).unwrap_or(id);
            let stream = args
                .get("stream")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            Some(match stream {
                Some(s) => format!("#{short} · {s}"),
                None => format!("#{short}"),
            })
        }
        "cancel_task" => {
            let id = args.get("task_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty())?;
            Some(format!("#{}", id.get(..6).unwrap_or(id)))
        }
        _ => None,
    }
}

fn activity_tool_label(name: &str) -> &str {
    match name {
        "mcp_search" => "搜索 MCP 工具",
        "mcp_call" => "调用 MCP",
        "Read" => "读取文件",
        "Write" => "写入文件",
        "Edit" => "编辑文件",
        "apply_patch" => "应用补丁",
        "Grep" | "Glob" => "搜索文件",
        "shell" | "bash" | "bash_session" => "执行命令",
        "await_task" => "等待后台任务",
        "task_output" => "读取任务输出",
        "cancel_task" => "停止后台任务",
        "inspect_image" => "查看图片",
        "load_skill" => "加载技能",
        "browser_agent" => "浏览器任务",
        "computer_agent" => "桌面任务",
        "coding_agent" => "编码任务",
        "ask_user" => "询问用户",
        "update_todos" => "更新任务清单",
        "write_artifact" => "保存工作产物",
        "read_artifact" => "读取产物",
        "web_search" | "x_search" => "搜索网页",
        "code_interpreter" => "执行代码",
        other => other,
    }
}

// Keep the original turn/tool indices even when a single request contains parallel calls.
fn activity_tools<'a>(
    turns: &'a [DisplayTurn],
    segments: &'a [ActivitySegmentRef],
) -> impl Iterator<Item = (usize, usize, &'a ToolCallItem)> {
    segments.iter().flat_map(|seg| {
        let turn = &turns[seg.turn_idx];
        let indices = match &turn.segments[seg.seg_idx] {
            TurnSegment::ToolCalls(range) => range.clone(),
            _ => 0..0,
        };
        indices.map(move |idx| (seg.turn_idx, idx, &turn.tool_calls[idx]))
    })
}

/// Keep interactive tools accessible while the activity log is collapsed.
fn activity_tool_visible_when_collapsed(tc: &ToolCallItem) -> bool {
    tc.name == "coding_agent" || ((tc.name == "ask_user" || tc.is_subagent()) && !tool_result_has_error(tc))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActivityLiveLine {
    icon: IconName,
    verb: String,
    detail: String,
    is_mono: bool,
    is_active: bool,
    is_error: bool,
}

fn format_patch_files_summary(patch_files: &[PatchFile]) -> String {
    let Some(first) = patch_files.first() else {
        return String::new();
    };
    let (filename, _) = split_filename_dir(&first.path);
    let added: usize = patch_files.iter().map(|f| f.added).sum();
    let removed: usize = patch_files.iter().map(|f| f.removed).sum();
    let mut summary = if patch_files.len() == 1 {
        filename.to_string()
    } else {
        format!("{filename} 等 {} 个文件", patch_files.len())
    };
    if added > 0 {
        summary.push_str(&format!(" +{added}"));
    }
    if removed > 0 {
        summary.push_str(&format!(" -{removed}"));
    }
    summary
}

fn activity_live_tool_line(tc: &ToolCallItem, active: bool) -> ActivityLiveLine {
    let is_err = !active && tool_result_has_error(tc);
    let (verb, default_icon, is_mono) = match tc.name.as_str() {
        "mcp_search" | "mcp_call" => (tool_label(tc), IconName::Wrench, false),
        "Read" => ("读取", IconName::FileText, true),
        "Write" => ("写入", IconName::FilePlus, true),
        "Edit" => ("编辑", IconName::FilePen, true),
        "apply_patch" => ("应用补丁", IconName::FileDiff, true),
        "Grep" => ("搜索", IconName::Search, true),
        "Glob" => ("查找", IconName::FolderOpen, true),
        "shell" | "bash" | "bash_session" => ("执行", IconName::Terminal, true),
        "await_task" => ("等待后台任务", IconName::Clock, true),
        "task_output" => ("读取任务输出", IconName::Terminal, true),
        "cancel_task" => ("停止后台任务", IconName::Square, true),
        "inspect_image" => ("查看图片", IconName::Image, true),
        "load_skill" => ("加载技能", IconName::Sparkles, false),
        "browser_agent" => ("浏览器任务", IconName::Bot, false),
        "computer_agent" => ("桌面任务", IconName::Bot, false),
        "coding_agent" => ("编码任务", IconName::Terminal, false),
        "ask_user" => ("等待确认", IconName::MessageSquare, false),
        "write_artifact" => ("保存工作产物", IconName::FileText, false),
        "read_artifact" => ("读取产物", IconName::FileText, false),
        other => (other, IconName::Wrench, true),
    };
    let detail = if let Some(preview) = mcp_preview(tc) {
        preview
    } else if let Some(preview) = async_tool_preview(tc) {
        preview
    } else if !tc.patch_files.is_empty() {
        format_patch_files_summary(&tc.patch_files)
    } else if tc.name == "read_artifact" {
        if arg_str(tc, "type").trim() == "walkthrough" {
            "完工说明".into()
        } else {
            "实施方案".into()
        }
    } else if tc.name == "ask_user" {
        let prompt = ["question", "prompt", "title"]
            .into_iter()
            .map(|k| arg_str(tc, k))
            .find(|v| !v.is_empty())
            .unwrap_or("请在下方确认后继续");
        prompt
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(80)
            .collect()
    } else if matches!(tc.name.as_str(), "shell" | "bash" | "bash_session") {
        clean_shell_preview(arg_str(tc, "command"))
            .chars()
            .take(96)
            .collect()
    } else {
        let path = arg_str(tc, "path");
        if !path.is_empty() && matches!(tc.name.as_str(), "Read" | "Write" | "Edit") {
            let (filename, parent) = split_filename_dir(path);
            if parent.is_empty() {
                filename.to_string()
            } else {
                format!("{filename} · {}", abbreviate_home(parent))
            }
        } else {
            [
                "command", "path", "pattern", "name", "query", "url", "task", "goal",
            ]
            .into_iter()
            .map(|k| arg_str(tc, k))
            .find(|v| !v.is_empty())
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(96)
            .collect()
        }
    };
    let icon = if is_err {
        IconName::CircleAlert
    } else if !active {
        IconName::CircleCheck
    } else {
        default_icon
    };
    let verb = if is_err {
        format!("{verb}失败")
    } else {
        verb.to_string()
    };
    ActivityLiveLine {
        icon,
        verb,
        detail,
        is_mono,
        is_active: active,
        is_error: is_err,
    }
}

// Resolve priority using borrowed candidates. Only the winning step needs a preview.
#[derive(Clone, Copy, Debug)]
enum ActivityStep<'a> {
    Thinking(&'a IncrementalMarkdownDoc),
    Tool(&'a ToolCallItem),
    Hosted(&'a HostedToolStatusItem),
}

impl ActivityStep<'_> {
    fn waiting_for_user(self) -> bool {
        matches!(self, Self::Tool(tc) if tc.name == "ask_user")
    }

    fn title(self) -> String {
        match self {
            Self::Thinking(_) => "正在思考".into(),
            Self::Hosted(ht) => format!("正在{}", activity_tool_label(&ht.name)),
            Self::Tool(_) if self.waiting_for_user() => "等待你的回复".into(),
            Self::Tool(tc) => {
                let label = tool_label(tc);
                let preview = if let Some(preview) = mcp_preview(tc) {
                    preview
                } else if let Some(preview) = async_tool_preview(tc) {
                    preview
                } else if tc.name == "update_todos" {
                    todo_tool_progress(tc)
                } else {
                    let target = ["command", "path", "pattern", "name", "query"]
                        .into_iter()
                        .map(|key| arg_str(tc, key))
                        .find(|target| !target.is_empty())
                        .unwrap_or("");
                    clean_shell_preview(target).chars().take(72).collect()
                };
                if preview.is_empty() {
                    format!("正在{label}")
                } else {
                    format!("正在{label} · {preview}")
                }
            }
        }
    }

    fn live_line(self, active: bool) -> ActivityLiveLine {
        match self {
            Self::Tool(tc) => activity_live_tool_line(tc, active),
            Self::Thinking(doc) => {
                let preview = doc.preview_line(active);
                let chars = doc.char_count();
                let detail = if preview.is_empty() {
                    format!("{chars} 字")
                } else {
                    format!("{preview} · {chars} 字")
                };
                ActivityLiveLine {
                    icon: IconName::Sparkles,
                    verb: if active {
                        "正在思考"
                    } else {
                        "思考完成"
                    }
                    .into(),
                    detail,
                    is_mono: false,
                    is_active: active,
                    is_error: false,
                }
            }
            Self::Hosted(ht) => {
                let label = activity_tool_label(&ht.name);
                let is_error = matches!(ht.status.as_str(), "failed" | "error");
                let (icon, verb) = if active {
                    (IconName::Search, format!("正在{label}"))
                } else if is_error {
                    (IconName::CircleAlert, format!("{label}失败"))
                } else {
                    (IconName::CircleCheck, label.to_string())
                };
                ActivityLiveLine {
                    icon,
                    verb,
                    detail: ht.name.clone(),
                    is_mono: false,
                    is_active: active,
                    is_error,
                }
            }
        }
    }
}

fn latest_activity_usage(
    turns: &[DisplayTurn],
    segments: &[ActivitySegmentRef],
) -> Option<ReplyUsage> {
    activity_request_slices(segments)
        .rev()
        .find_map(|slice| activity_slice_usage(turns, slice).and_then(ReplyUsage::for_request))
}

#[derive(Debug, Default)]
struct ActivitySummary<'a> {
    counts: Vec<(&'a str, usize)>,
    request_count: usize,
    stopped: usize,
    active: Option<ActivityStep<'a>>,
    last_done: Option<ActivityStep<'a>>,
}

impl<'a> ActivitySummary<'a> {
    fn count(&mut self, label: &'a str) {
        if let Some((_, count)) = self.counts.iter_mut().find(|(name, _)| *name == label) {
            *count += 1;
        } else {
            self.counts.push((label, 1));
        }
    }

    fn record_step(&mut self, step: ActivityStep<'a>, active: bool) {
        if !active {
            self.last_done = Some(step);
        } else if step.waiting_for_user()
            || !self.active.is_some_and(ActivityStep::waiting_for_user)
        {
            self.active = Some(step);
        }
    }

    fn live_line(&self) -> Option<ActivityLiveLine> {
        self.active
            .or(self.last_done)
            .map(|step| step.live_line(self.active.is_some()))
    }

    fn from_segments(
        turns: &'a [DisplayTurn],
        segments: &[ActivitySegmentRef],
        running: bool,
    ) -> Self {
        let mut summary = Self::default();
        let mut last_visible_turn = None;
        for &seg_ref in segments {
            let turn = &turns[seg_ref.turn_idx];
            let Some(seg) = turn.segments.get(seg_ref.seg_idx) else {
                continue;
            };
            match seg {
                TurnSegment::Thinking(doc) => {
                    // timeline_items already filtered empty thinking segments.
                    if running {
                        summary.record_step(
                            ActivityStep::Thinking(doc),
                            turn.partial && seg_ref.seg_idx + 1 == turn.segments.len(),
                        );
                    }
                }
                TurnSegment::ToolCalls(range) => {
                    let mut visible = false;
                    for tc in &turn.tool_calls[range.clone()] {
                        if TodoSnapshot::from_call(tc).is_some() {
                            continue;
                        }
                        visible = true;
                        summary.count(tool_label(tc));
                        summary.stopped +=
                            usize::from(tc.is_interrupted_result() || (!tc.completed && !running));
                        if running {
                            summary.record_step(ActivityStep::Tool(tc), !tc.completed);
                        }
                    }
                    if !visible {
                        continue;
                    }
                }
                TurnSegment::HostedTools(range) => {
                    for ht in &turn.hosted_tools[range.clone()] {
                        summary.count(activity_tool_label(&ht.name));
                        let pending = matches!(ht.status.as_str(), "searching" | "in_progress");
                        if running {
                            summary.record_step(ActivityStep::Hosted(ht), pending);
                        }
                        summary.stopped += usize::from(
                            matches!(ht.status.as_str(), "cancelled" | "interrupted")
                                || (pending && !running),
                        );
                    }
                }
                TurnSegment::Text(_) => continue,
            }
            if last_visible_turn.replace(seg_ref.turn_idx) != Some(seg_ref.turn_idx) {
                summary.request_count += 1;
            }
        }
        summary
    }

    fn description(&self) -> String {
        use std::fmt::Write as _;
        let mut text = format!("{} 次模型调用", self.request_count);
        for &(name, count) in &self.counts {
            if name == "执行命令" {
                write!(text, " · {count} 条命令").unwrap();
            } else {
                write!(text, " · {name} {count} 次").unwrap();
            }
        }
        text
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReplyUsage {
    reported: UsageView,
    cache_hit_input: i64,
    cache_hit_cached: i64,
    cache_hit_estimated: bool,
}

fn merge_cache_anomalies(target: &mut Vec<CacheAnomalyView>, incoming: &[CacheAnomalyView]) {
    for item in incoming {
        if item.code.trim().is_empty() && item.summary.trim().is_empty() {
            continue;
        }
        if !target
            .iter()
            .any(|existing| existing.code == item.code && existing.summary == item.summary)
        {
            target.push(item.clone());
        }
    }
}

fn cache_anomaly_badge_text(anomalies: &[CacheAnomalyView]) -> Option<String> {
    match anomalies.len() {
        0 => None,
        1 => Some("⚠ 缓存异常".to_string()),
        n => Some(format!("⚠ 缓存异常 · {n}")),
    }
}

fn cache_anomaly_tooltip_text(anomalies: &[CacheAnomalyView]) -> Option<String> {
    if anomalies.is_empty() {
        return None;
    }
    let lines: Vec<String> = anomalies
        .iter()
        .map(|item| {
            let text = if item.summary.trim().is_empty() {
                item.code.as_str()
            } else {
                item.summary.as_str()
            };
            format!("• {text}")
        })
        .collect();
    Some(format!("上下文缓存异常：\n{}", lines.join("\n")))
}

fn merge_compatibility_notices(
    target: &mut Vec<CompatibilityNoticeView>,
    incoming: &[CompatibilityNoticeView],
) {
    for item in incoming {
        if item.code.trim().is_empty() && item.summary.trim().is_empty() {
            continue;
        }
        if !target
            .iter()
            .any(|existing| existing.code == item.code && existing.summary == item.summary)
        {
            target.push(item.clone());
        }
    }
}

fn compatibility_notice_badge_text(notices: &[CompatibilityNoticeView]) -> Option<String> {
    match notices.len() {
        0 => None,
        1 => Some("⚠ 参数已降级".to_string()),
        n => Some(format!("⚠ 参数已降级 · {n}")),
    }
}

fn compatibility_notice_tooltip_text(notices: &[CompatibilityNoticeView]) -> Option<String> {
    if notices.is_empty() {
        return None;
    }
    let lines: Vec<String> = notices
        .iter()
        .map(|item| {
            let text = if item.summary.trim().is_empty() {
                item.code.as_str()
            } else {
                item.summary.as_str()
            };
            format!("• {text}")
        })
        .collect();
    Some(format!("兼容降级提示：\n{}", lines.join("\n")))
}

impl ReplyUsage {
    fn from_usage(usage: &UsageView, has_hosted_tool: bool) -> Self {
        let estimated = has_hosted_tool && usage.estimated_input_tokens > 0;
        let (input, cached) = if estimated {
            (
                usage.estimated_input_tokens,
                usage.cached_tokens.min(usage.estimated_input_tokens),
            )
        } else {
            (usage.input_tokens, usage.cached_tokens)
        };
        Self {
            reported: usage.clone(),
            cache_hit_input: i64::from(input),
            cache_hit_cached: i64::from(cached),
            cache_hit_estimated: estimated,
        }
    }

    fn for_request(turn: &DisplayTurn) -> Option<Self> {
        Some(Self::from_usage(
            completed_usage(turn)?,
            !turn.hosted_tools.is_empty(),
        ))
    }

    fn for_reply(turns: &[DisplayTurn]) -> Option<Self> {
        let mut last = turns
            .iter()
            .rev()
            .filter(|turn| is_model_request(turn))
            .find_map(Self::for_request)?;
        let mut anomalies = Vec::new();
        let mut notices = Vec::new();
        for turn in turns.iter().filter(|turn| is_model_request(turn)) {
            if let Some(usage) = completed_usage(turn) {
                merge_cache_anomalies(&mut anomalies, &usage.cache_anomalies);
                merge_compatibility_notices(&mut notices, &usage.compatibility_notices);
            }
        }
        last.reported.cache_anomalies = anomalies;
        last.reported.compatibility_notices = notices;
        Some(last)
    }

    pub fn from_subagent_usage_json(val: &serde_json::Value) -> Option<Self> {
        let obj = val.as_object()?;
        let read_i64 = |key: &str| obj.get(key).and_then(|v| v.as_i64()).filter(|&n| n >= 0);
        let input = read_i64("inputTokens").unwrap_or(0);
        let output = read_i64("outputTokens").unwrap_or(0);
        let thinking = read_i64("thinkingTokens").unwrap_or(0);
        let cached = read_i64("cachedTokens").unwrap_or(0);
        let total = read_i64("totalTokens")
            .filter(|&n| n > 0)
            .unwrap_or_else(|| input.saturating_add(output));
        if total <= 0 && input <= 0 && output <= 0 && thinking <= 0 && cached <= 0 {
            return None;
        }
        let cache_hit_input = read_i64("cacheHitInputTokens").unwrap_or(input);
        let cache_hit_cached = read_i64("cacheHitCachedTokens").unwrap_or(cached);
        let cache_hit_estimated = obj
            .get("cacheHitEstimated")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let clamp_i32 = |n: i64| n.clamp(0, i64::from(i32::MAX)) as i32;
        Some(Self {
            reported: UsageView {
                input_tokens: clamp_i32(input),
                output_tokens: clamp_i32(output),
                thinking_tokens: clamp_i32(thinking),
                cached_tokens: clamp_i32(cached),
                total_tokens: clamp_i32(total),
                ..UsageView::default()
            },
            cache_hit_input,
            cache_hit_cached,
            cache_hit_estimated,
        })
    }

    fn add_reply_usage(&mut self, other: &Self) {
        self.reported.input_tokens = self
            .reported
            .input_tokens
            .saturating_add(other.reported.input_tokens);
        self.reported.output_tokens = self
            .reported
            .output_tokens
            .saturating_add(other.reported.output_tokens);
        self.reported.thinking_tokens = self
            .reported
            .thinking_tokens
            .saturating_add(other.reported.thinking_tokens);
        self.reported.cached_tokens = self
            .reported
            .cached_tokens
            .saturating_add(other.reported.cached_tokens);
        self.reported.cache_write_tokens = self
            .reported
            .cache_write_tokens
            .saturating_add(other.reported.cache_write_tokens);
        self.reported.total_tokens = self
            .reported
            .total_tokens
            .saturating_add(other.effective_total_tokens());
        self.cache_hit_input = self.cache_hit_input.saturating_add(other.cache_hit_input);
        self.cache_hit_cached = self.cache_hit_cached.saturating_add(other.cache_hit_cached);
        self.cache_hit_estimated |= other.cache_hit_estimated;
        merge_cache_anomalies(
            &mut self.reported.cache_anomalies,
            &other.reported.cache_anomalies,
        );
        merge_compatibility_notices(
            &mut self.reported.compatibility_notices,
            &other.reported.compatibility_notices,
        );
    }

    pub fn for_session(
        turns: &[DisplayTurn],
        live_subagent_usage: &HashMap<(String, String), Self>,
    ) -> Option<Self> {
        let mut total = Self::default();
        let mut count = 0usize;
        let mut seen_subagents: HashSet<(String, String)> = HashSet::new();
        for turn in turns {
            if let Some(usage) = completed_usage(turn) {
                let step = Self::from_usage(usage, !turn.hosted_tools.is_empty());
                total.add_reply_usage(&step);
                count += 1;
            }
            for tc in &turn.tool_calls {
                if !tc.is_subagent() {
                    continue;
                }
                let key = (tc.invocation_id.clone(), tc.call_id.clone());
                if !seen_subagents.insert(key) {
                    continue;
                }
                if let Some(sub_usage) = resolve_subagent_usage(tc, live_subagent_usage) {
                    total.add_reply_usage(&sub_usage);
                    count += 1;
                }
            }
        }
        (count > 0
            && (total.effective_total_tokens() > 0
                || !total.reported.cache_anomalies.is_empty()
                || !total.reported.compatibility_notices.is_empty()))
            .then_some(total)
    }

    pub(crate) fn effective_total_tokens(&self) -> i32 {
        if self.reported.total_tokens > 0 {
            self.reported.total_tokens
        } else {
            self.reported
                .input_tokens
                .saturating_add(self.reported.output_tokens)
        }
    }

    fn cache_hit_pct(&self) -> Option<(i64, bool)> {
        if self.cache_hit_input <= 0 {
            return None;
        }
        let pct = ((self.cache_hit_cached as f64 / self.cache_hit_input as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as i64;
        Some((pct, self.cache_hit_estimated))
    }

    fn cache_hit_badge(&self) -> Option<(String, bool)> {
        let (pct, estimated) = self.cache_hit_pct()?;
        let badge_text = if estimated {
            format!("{pct}% 预估")
        } else {
            format!("{pct}%")
        };
        Some((badge_text, pct >= 50))
    }
}

fn resolve_subagent_usage(
    tc: &ToolCallItem,
    live: &HashMap<(String, String), ReplyUsage>,
) -> Option<ReplyUsage> {
    let snapshot = tc
        .result
        .as_ref()
        .and_then(|r| r.get("usage"))
        .and_then(ReplyUsage::from_subagent_usage_json);
    let latest = live.get(&(tc.invocation_id.clone(), tc.call_id.clone()));
    if tc.active_background_subagent_task_id().is_some()
        && let Some(live) = latest
        && snapshot
            .as_ref()
            .is_none_or(|u| live.effective_total_tokens() >= u.effective_total_tokens())
    {
        return Some(live.clone());
    }
    snapshot.or_else(|| latest.cloned())
}

struct ReplyFooterData {
    key: String,
    usage: ReplyUsage,
}

fn build_reply_footer_data(
    session_id: &str,
    turns: &[DisplayTurn],
    range: &std::ops::Range<usize>,
) -> Option<ReplyFooterData> {
    let usage = ReplyUsage::for_reply(&turns[range.clone()])?;
    let key = format!("reply-usage:{session_id}:{}", range.start);
    Some(ReplyFooterData { key, usage })
}

#[cfg(feature = "timeline-bench")]
pub mod bench;
mod timeline;
pub use timeline::{ChatTimelineView, virtual_enabled};

#[derive(Default)]
pub struct TimelinePlanCache {
    pub rows: timeline::TimelineRowPlan,
    key: Option<(String, u64, usize, bool)>,
    last_user_idx: Option<usize>,
    items: Vec<TimelineItem>,
    show_headers: Vec<bool>,
    request_numbers: Vec<usize>,
    activity_continuations: HashSet<ActivitySegmentRef>,
    activity_todo_sources: Vec<Vec<(usize, usize)>>,
    last_activity_idx: Option<usize>,
    tail_item_idx: Option<usize>,
}

impl TimelinePlanCache {
    fn sync(&mut self, vm: &SessionViewModel, running: bool) {
        let revision = vm.revision();
        let turn_count = vm.turns.len();
        let hit = self.key.as_ref().is_some_and(|(sid, rev, len, run)| {
            sid == &vm.session_id && *rev == revision && *len == turn_count && *run == running
        });
        if hit {
            return;
        }
        if let Some((sid, rev, len, run)) = &mut self.key
            && sid == &vm.session_id
            && *len == turn_count
            && *run == running
            && vm.only_tail_text_since(*rev)
        {
            *rev = revision;
            return;
        }
        #[cfg(feature = "timeline-bench")]
        bench::PLAN_BUILDS.set(bench::PLAN_BUILDS.get() + 1);
        let items = timeline_items(&vm.turns, running);
        self.last_user_idx = vm.turns.iter().rposition(DisplayTurn::is_user);
        self.show_headers = timeline_assistant_headers(&items);
        self.request_numbers = model_request_numbers(&vm.turns);
        let activity_continuations = activity_continuation_starts(&items);
        let activity_todo_sources = resolve_activity_todo_sources(&vm.turns, &items);
        self.last_activity_idx = items
            .iter()
            .rposition(|item| matches!(item, TimelineItem::Activity(_)));
        self.tail_item_idx = items.iter().rposition(|item| {
            !matches!(
                item,
                TimelineItem::RequestUsage(_) | TimelineItem::ReplyUsageFooter(_)
            )
        });
        self.activity_continuations = activity_continuations;
        self.activity_todo_sources = activity_todo_sources;
        self.items = items;
        self.key = Some((vm.session_id.clone(), revision, turn_count, running));
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_chat_timeline(
    vm: &SessionViewModel,
    plan_cache: &mut TimelinePlanCache,
    api: &ApiClient,
    empty_ctx: &ChatEmptyStateContext,
    expanded_thinking: &HashSet<String>,
    expanded_tools: &HashSet<String>,
    activity_overrides: &ActivityOverrides,
    callbacks: &ChatTimelineCallbacks,
    inline_artifacts: &mut HashMap<String, AnyElement>,
    cx: &App,
) -> AnyElement {
    let list = chat_content_column()
        .v_flex()
        .id(callbacks.scope_id("chat-turns-list"))
        .accessibility_id(callbacks.scope_a11y("tuka.chat.turns"))
        .role(Role::List)
        .aria_label("任务消息记录")
        .gap_3()
        .pt_5()
        .pb_8();

    plan_cache.sync(vm, callbacks.running);
    render_items(
        vm,
        plan_cache,
        api,
        empty_ctx,
        expanded_thinking,
        expanded_tools,
        activity_overrides,
        callbacks,
        inline_artifacts,
        list,
        0..plan_cache.items.len(),
        false,
        ActivityPart::Whole,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_side_chat_timeline(
    vm: &SessionViewModel,
    plan_cache: &mut TimelinePlanCache,
    api: &ApiClient,
    empty_ctx: &ChatEmptyStateContext,
    expanded_thinking: &HashSet<String>,
    expanded_tools: &HashSet<String>,
    activity_overrides: &ActivityOverrides,
    callbacks: &ChatTimelineCallbacks,
    inline_artifacts: &mut HashMap<String, AnyElement>,
    cx: &App,
) -> AnyElement {
    let list = v_flex()
        .w_full()
        .min_w_0()
        .id(callbacks.scope_id("chat-turns-list"))
        .accessibility_id(callbacks.scope_a11y("tuka.chat.turns"))
        .role(Role::List)
        .aria_label("侧边会话消息记录")
        .gap_3()
        .px_4()
        .pt_4()
        .pb_4();

    plan_cache.sync(vm, callbacks.running);
    render_items(
        vm,
        plan_cache,
        api,
        empty_ctx,
        expanded_thinking,
        expanded_tools,
        activity_overrides,
        callbacks,
        inline_artifacts,
        list,
        0..plan_cache.items.len(),
        false,
        ActivityPart::Whole,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_items(
    vm: &SessionViewModel,
    plan_cache: &TimelinePlanCache,
    api: &ApiClient,
    empty_ctx: &ChatEmptyStateContext,
    expanded_thinking: &HashSet<String>,
    expanded_tools: &HashSet<String>,
    activity_overrides: &ActivityOverrides,
    callbacks: &ChatTimelineCallbacks,
    inline_artifacts: &mut HashMap<String, AnyElement>,
    mut list: gpui::Stateful<gpui::Div>,
    range: std::ops::Range<usize>,
    footer_only: bool,
    activity_part: ActivityPart,
    cx: &App,
) -> AnyElement {
    let total_turns = vm.turns.len();
    let workspace_root = vm
        .workspace_roots
        .first()
        .map(String::as_str)
        .unwrap_or(&empty_ctx.primary_root);

    let last_user_idx = plan_cache.last_user_idx;
    let items = &plan_cache.items;
    let show_headers = &plan_cache.show_headers;
    let request_numbers = &plan_cache.request_numbers;
    let activity_continuations = &plan_cache.activity_continuations;
    let tail_item_idx = plan_cache.tail_item_idx;
    let mut item_idx = range.start;
    while item_idx < range.end {
        let item = &items[item_idx];
        #[cfg(feature = "timeline-bench")]
        bench::ROWS.set(bench::ROWS.get() + 1);
        let show_header = show_headers[item_idx] && !footer_only;
        let is_tail_timeline_item = Some(item_idx) == tail_item_idx;
        let mut advance = 1;
        match item {
            TimelineItem::Activity(segments) => {
                // Session-scoped and anchored to the first segment, so streaming new calls
                // does not change the disclosure state or collide with another chat.
                let (in_tail_assistant_turn, is_tail_range) = activity_segments_running(
                    segments,
                    is_tail_timeline_item,
                    last_user_idx,
                    callbacks.running,
                );
                let activity = render_activity_group(
                    activity_part,
                    Some(item_idx) == plan_cache.last_activity_idx,
                    &vm.session_id,
                    segments,
                    &vm.turns,
                    plan_cache
                        .activity_todo_sources
                        .get(item_idx)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]),
                    request_numbers,
                    activity_continuations,
                    in_tail_assistant_turn,
                    is_tail_range,
                    workspace_root,
                    api,
                    expanded_thinking,
                    expanded_tools,
                    activity_overrides,
                    callbacks,
                    cx,
                );
                if show_header
                    && matches!(
                        activity_part,
                        ActivityPart::Whole | ActivityPart::Header | ActivityPart::Collapsed
                    )
                {
                    let first_idx = segments[0].turn_idx;
                    let header_id =
                        callbacks.scope_str(format!("turn:{first_idx}:{}:heading", vm.turns[first_idx].key));
                    list = list.child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .child(render_assistant_header(header_id, cx))
                            .child(activity),
                    );
                } else {
                    list = list.child(activity);
                }
            }
            TimelineItem::Thinking(segments) => {
                let (in_tail_assistant_turn, _) = activity_segments_running(
                    segments,
                    is_tail_timeline_item,
                    last_user_idx,
                    callbacks.running,
                );
                let mut group = v_flex().w_full().min_w_0().gap_1p5();
                if show_header {
                    let first_idx = segments[0].turn_idx;
                    let header_id =
                        callbacks.scope_str(format!("turn:{first_idx}:{}:heading", vm.turns[first_idx].key));
                    group = group.child(render_assistant_header(header_id, cx));
                }
                for slice in activity_request_slices(segments) {
                    let turn = &vm.turns[slice[0].turn_idx];
                    for &seg_ref in slice {
                        group = group.child(render_turn_activity(
                            seg_ref,
                            turn,
                            in_tail_assistant_turn,
                            workspace_root,
                            api,
                            expanded_thinking,
                            expanded_tools,
                            callbacks,
                            cx,
                        ));
                    }
                    if let Some(usage) =
                        activity_slice_usage(&vm.turns, slice).and_then(ReplyUsage::for_request)
                    {
                        let last = slice.last().unwrap();
                        let id = callbacks.scope_str(turn.segment_element_id(last.turn_idx, last.seg_idx));
                        let number = request_numbers[last.turn_idx];
                        group = group.child(h_flex().w_full().justify_end().px_2().child(
                            render_request_usage(&id, &usage, (number > 0).then_some(number), cx),
                        ));
                    }
                }
                list = list.child(group);
            }
            TimelineItem::Artifact {
                turn_idx,
                key,
                attach_usage,
            } => {
                let turn = &vm.turns[*turn_idx];
                if let Some(card) = inline_artifacts.remove(key) {
                    let mut group = v_flex().w_full().min_w_0().gap_2();
                    if show_header {
                        group = group.child(render_assistant_header(
                            callbacks.scope_str(format!("turn:{turn_idx}:{}:heading", turn.key)),
                            cx,
                        ));
                    }
                    group = group.child(card);
                    if let Some(usage) = attach_usage
                        .then(|| ReplyUsage::for_request(turn))
                        .flatten()
                    {
                        group = group.child(render_request_usage(
                            &callbacks.scope_str(format!("artifact:{key}:usage")),
                            &usage,
                            Some(request_numbers[*turn_idx]),
                            cx,
                        ));
                    }
                    list = list.child(group);
                }
            }
            TimelineItem::Compaction(idx) => {
                let idx = *idx;
                let turn = &vm.turns[idx];
                list = list.child(render_compaction_notice(
                    &vm.session_id,
                    idx,
                    turn,
                    callbacks.running,
                    expanded_tools,
                    callbacks,
                    cx,
                ));
            }
            TimelineItem::UserTurn(idx) => {
                let idx = *idx;
                let turn = &vm.turns[idx];
                list = list.child(render_turn(
                    footer_only,
                    idx,
                    total_turns,
                    turn,
                    None,
                    false,
                    false,
                    false,
                    None,
                    None,
                    workspace_root,
                    api,
                    callbacks,
                    cx,
                ));
            }
            TimelineItem::AssistantBody {
                turn_idx,
                seg_idx,
                is_last_text_in_turn,
                attach_error,
                attach_usage,
            } => {
                let turn_idx = *turn_idx;
                let turn = &vm.turns[turn_idx];
                let turn_usage = attach_usage
                    .then(|| ReplyUsage::for_request(turn))
                    .flatten();
                let merged_reply_footer = match items.get(item_idx + 1) {
                    Some(TimelineItem::ReplyUsageFooter(range)) => {
                        advance = 2;
                        build_reply_footer_data(&vm.session_id, &vm.turns, range).map(|mut f| {
                            f.key = callbacks.scope_str(&f.key);
                            f
                        })
                    }
                    _ => None,
                };
                list = list.child(render_turn(
                    footer_only,
                    turn_idx,
                    total_turns,
                    turn,
                    Some(*seg_idx),
                    *is_last_text_in_turn,
                    *attach_error,
                    show_header,
                    turn_usage.as_ref(),
                    merged_reply_footer.as_ref(),
                    workspace_root,
                    api,
                    callbacks,
                    cx,
                ));
            }
            TimelineItem::AssistantError {
                turn_idx,
                attach_usage,
            } => {
                let turn_idx = *turn_idx;
                let turn = &vm.turns[turn_idx];
                let turn_usage = attach_usage
                    .then(|| ReplyUsage::for_request(turn))
                    .flatten();
                let merged_reply_footer = match items.get(item_idx + 1) {
                    Some(TimelineItem::ReplyUsageFooter(range)) => {
                        advance = 2;
                        build_reply_footer_data(&vm.session_id, &vm.turns, range).map(|mut f| {
                            f.key = callbacks.scope_str(&f.key);
                            f
                        })
                    }
                    _ => None,
                };
                list = list.child(render_turn(
                    footer_only,
                    turn_idx,
                    total_turns,
                    turn,
                    None,
                    false,
                    true,
                    show_header,
                    turn_usage.as_ref(),
                    merged_reply_footer.as_ref(),
                    workspace_root,
                    api,
                    callbacks,
                    cx,
                ));
            }
            TimelineItem::RequestUsage(idx) => {
                let idx = *idx;
                let turn = &vm.turns[idx];
                if let Some(usage) = ReplyUsage::for_request(turn) {
                    let turn_id = callbacks.scope_str(format!("turn:{idx}:{}", turn.key));
                    let number = request_numbers[idx];
                    list = list.child(h_flex().w_full().justify_end().child(render_request_usage(
                        &turn_id,
                        &usage,
                        (number > 0).then_some(number),
                        cx,
                    )));
                }
            }
            TimelineItem::ReplyUsageFooter(range) => {
                if let Some(mut footer) = build_reply_footer_data(&vm.session_id, &vm.turns, range) {
                    footer.key = callbacks.scope_str(&footer.key);
                    list = list.child(render_reply_usage_footer(&footer, cx));
                }
            }
        }
        item_idx += advance;
    }
    list.into_any_element()
}

fn compaction_detail_label(
    comp: &crate::state::session_vm::CompactionStatusItem,
) -> Option<String> {
    if let (Some(before), Some(after)) = (comp.budget_before, comp.budget_after) {
        return Some(format!(
            "{} → {}",
            format_compact_tokens(before),
            format_compact_tokens(after)
        ));
    }
    if let Some(before) = comp.budget_before {
        return Some(format!("预计 {}", format_compact_tokens(before)));
    }
    comp.event_count.map(|n| format!("{n} 条历史"))
}

fn render_compaction_notice(
    session_id: &str,
    turn_idx: usize,
    turn: &DisplayTurn,
    running: bool,
    expanded_tools: &HashSet<String>,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let Some(comp) = &turn.compaction else {
        return div().into_any_element();
    };
    let theme = cx.theme();
    let is_compacting = comp.status == "compacting" && running;
    let is_stopped = comp.status == "compacting" && !running;
    let is_failed = comp.status == "failed";
    let has_summary = !comp.summary.trim().is_empty();
    let toggle_key = format!("compaction:{session_id}:{turn_idx}");
    let is_open = has_summary && expanded_tools.contains(&toggle_key);

    let trigger = comp.trigger.as_deref();
    let is_idle = trigger == Some("idle");
    let is_manual = trigger == Some("manual");
    let title = if is_compacting {
        "正在压缩上下文…"
    } else if is_stopped {
        "上下文压缩已停止"
    } else if is_failed {
        if is_manual {
            "手动压缩上下文失败"
        } else {
            "上下文压缩失败，继续使用完整上下文"
        }
    } else if is_idle {
        "空闲时已压缩上下文"
    } else if is_manual {
        "已手动压缩上下文"
    } else {
        "已压缩上下文"
    };
    let detail = compaction_detail_label(comp);
    let full_label = match &detail {
        Some(extra) => format!("{title} · {extra}"),
        None => title.to_string(),
    };

    let (pill_bg, pill_border, text_color) = if is_compacting {
        (
            theme.primary.opacity(0.08),
            theme.primary.opacity(0.28),
            theme.primary,
        )
    } else if is_failed {
        (
            theme.warning.opacity(0.10),
            theme.warning.opacity(0.32),
            theme.warning,
        )
    } else {
        (
            theme.secondary.opacity(0.75),
            theme.border.opacity(0.85),
            theme.muted_foreground,
        )
    };

    let icon_el: AnyElement = if is_compacting {
        Spinner::new().xsmall().into_any_element()
    } else if is_stopped {
        Icon::new(IconName::Square)
            .xsmall()
            .text_color(theme.muted_foreground)
            .into_any_element()
    } else if is_failed {
        Icon::new(IconName::CircleAlert)
            .xsmall()
            .text_color(theme.warning)
            .into_any_element()
    } else {
        Icon::new(IconName::Layers)
            .xsmall()
            .text_color(theme.muted_foreground)
            .into_any_element()
    };

    let mut pill = h_flex()
        .id(callbacks.scope_id(format!("turn:{turn_idx}:{}:compaction", turn.key)))
        .role(Role::Status)
        .aria_label(full_label.clone())
        .items_center()
        .gap_1p5()
        .px_3()
        .py_1()
        .rounded_full()
        .bg(pill_bg)
        .border_1()
        .border_color(pill_border)
        .text_xs()
        .text_color(text_color)
        .child(icon_el)
        .child(full_label);

    if has_summary {
        let cb = callbacks.on_toggle_tool.clone();
        let key_for_click = toggle_key.clone();
        pill = pill
            .cursor_pointer()
            .hover(|s| s.opacity(0.88))
            .child(
                Icon::new(if is_open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .xsmall()
                .text_color(theme.muted_foreground),
            )
            .on_click(move |_, _, cx| cb(key_for_click.clone(), cx));
    }

    let mut container = v_flex().w_full().min_w_0().gap_2().py_1().child(
        h_flex()
            .w_full()
            .items_center()
            .gap_3()
            .child(div().h(px(1.)).flex_1().bg(theme.border.opacity(0.6)))
            .child(pill)
            .child(div().h(px(1.)).flex_1().bg(theme.border.opacity(0.6))),
    );

    if is_open {
        container = container.child(
            div()
                .id(callbacks.scope_id(format!(
                    "turn:{turn_idx}:{}:compaction:summary",
                    turn.key
                )))
                .w_full()
                .max_h(px(260.))
                .restrict_scroll_to_axis()
                .px_3()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(theme.border.opacity(0.7))
                .bg(theme.secondary.opacity(0.45))
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(comp.summary.clone())
                .overflow_y_scrollbar(),
        );
    }

    container.into_any_element()
}

pub fn render_empty_workbench(
    ctx: &ChatEmptyStateContext,
    callbacks: &ChatTimelineCallbacks,
    composer: AnyElement,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();

    let empty_subtitle = ctx.primary_root.trim().is_empty().then(|| {
        div()
            .max_w(px(560.))
            .truncate()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child("输入任务指令、贴入报错，或直接让 Tuka 检查本地项目")
    });

    let mut inner = v_flex()
        .id("chat-empty-workbench")
        .accessibility_id("tuka.chat.empty")
        .role(Role::Region)
        .aria_label("任务工作台")
        .w_full()
        .max_w(px(740.))
        .mx_auto()
        .items_center()
        .gap_6()
        // Centered Tuka emblem + calm studio greeting
        .child(
            v_flex()
                .items_center()
                .gap_3()
                .pb_1()
                .child(img("tuka/logo.svg").size(px(54.)).flex_shrink_0())
                .child(
                    a11y_heading("empty-workbench-title", 1, "你好，今天想构建什么？")
                        .text_size(typography::WELCOME_TITLE)
                        .font_semibold()
                        .text_color(theme.foreground),
                )
                .children(empty_subtitle),
        )
        .child(div().w_full().child(composer));

    if ctx.show_model_setup_hint {
        let on_settings = callbacks.on_open_settings.clone();
        inner = inner.child(
            h_flex()
                .id("empty-no-models-alert")
                .accessibility_id("tuka.chat.empty.no-models")
                .role(Role::Alert)
                .aria_label("尚未配置可用模型")
                .w_full()
                .justify_between()
                .items_center()
                .gap_3()
                .px_4()
                .py_3()
                .rounded_xl()
                .bg(theme.warning.opacity(0.08))
                .border_1()
                .border_color(theme.warning.opacity(0.35))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2p5()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(IconName::CircleAlert)
                                .small()
                                .text_color(theme.warning),
                        )
                        .child(
                            v_flex()
                                .gap_0p5()
                                .min_w_0()
                                .child(
                                    a11y_label("empty-no-models-title", "尚未配置可用模型")
                                        .text_xs()
                                        .font_semibold(),
                                )
                                .child(
                                    a11y_label(
                                        "empty-no-models-desc",
                                        "配置 DeepSeek / OpenAI / Grok / GCP Gemini 凭据后即可开始开发。",
                                    )
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                                ),
                        ),
                )
                .child(
                    Button::new("empty-goto-settings")
                        .accessibility_id("tuka.chat.empty.goto-settings")
                        .accessibility_label("打开设置配置模型")
                        .primary()
                        .xsmall()
                        .icon(Icon::new(IconName::Settings).xsmall())
                        .label("配置模型")
                        .on_click(move |_, _, cx| on_settings(cx)),
                ),
        );
    }

    v_flex()
        .w_full()
        .min_h_full()
        .justify_center()
        .items_center()
        .px_6()
        .py_10()
        .child(inner)
        .into_any_element()
}

fn render_assistant_header(header_id: String, cx: &App) -> AnyElement {
    let theme = cx.theme();
    h_flex()
        .items_center()
        .gap_2()
        .pt_1()
        .child(img("tuka/logo.svg").size(px(22.)).flex_shrink_0())
        .child(
            a11y_heading(named_id(header_id), 3, "Tuka")
                .text_size(typography::ASSISTANT_NAME)
                .font_semibold()
                .text_color(theme.foreground.opacity(0.8)),
        )
        .into_any_element()
}

fn usage_details(reply_usage: &ReplyUsage) -> String {
    let usage = &reply_usage.reported;
    let mut details = format!(
        "↑ {} · ↓ {}",
        format_exact_tokens(i64::from(usage.input_tokens)),
        format_exact_tokens(i64::from(usage.output_tokens)),
    );
    if usage.thinking_tokens > 0 {
        details.push_str(&format!(
            " · 思考 {}",
            format_exact_tokens(i64::from(usage.thinking_tokens))
        ));
    }
    details.push_str(&format!(
        " · 缓存 {}",
        format_exact_tokens(i64::from(usage.cached_tokens))
    ));
    if let Some((pct, estimated)) = reply_usage.cache_hit_pct() {
        let suffix = if estimated { " 预估" } else { "" };
        details.push_str(&format!(" ({pct}%{suffix})"));
    }
    if !usage.cache_anomalies.is_empty() {
        let summaries: Vec<&str> = usage
            .cache_anomalies
            .iter()
            .map(|a| {
                if a.summary.trim().is_empty() {
                    a.code.as_str()
                } else {
                    a.summary.as_str()
                }
            })
            .collect();
        details.push_str(&format!(" · ⚠ 缓存异常：{}", summaries.join("；")));
    }
    if !usage.compatibility_notices.is_empty() {
        let summaries: Vec<&str> = usage
            .compatibility_notices
            .iter()
            .map(|n| {
                if n.summary.trim().is_empty() {
                    n.code.as_str()
                } else {
                    n.summary.as_str()
                }
            })
            .collect();
        details.push_str(&format!(" · ⚠ 参数已降级：{}", summaries.join("；")));
    }
    details
}

#[derive(Debug, PartialEq, Eq)]
struct UsageInlineDisplay {
    total: Option<String>,
    input: String,
    output: String,
    thinking: Option<String>,
    cached: String,
    cache_hit_badge: Option<(String, bool)>,
    cache_anomaly_badge: Option<(String, String)>,
    compatibility_notice_badge: Option<(String, String)>,
    aria_label: String,
}

impl UsageInlineDisplay {
    fn from_usage(
        reply_usage: &ReplyUsage,
        show_total: bool,
        request_number: Option<usize>,
    ) -> Self {
        let usage = &reply_usage.reported;
        let total_tokens = reply_usage.effective_total_tokens();
        let details = usage_details(reply_usage);
        let aria_label = if show_total {
            format!(
                "总计 {} tok · {details}",
                format_exact_tokens(i64::from(total_tokens))
            )
        } else if let Some(n) = request_number {
            format!("第 {n} 次模型调用 · {details}")
        } else {
            details
        };
        let cache_anomaly_badge = cache_anomaly_badge_text(&usage.cache_anomalies)
            .zip(cache_anomaly_tooltip_text(&usage.cache_anomalies));
        let compatibility_notice_badge =
            compatibility_notice_badge_text(&usage.compatibility_notices)
                .zip(compatibility_notice_tooltip_text(&usage.compatibility_notices));
        Self {
            total: show_total.then(|| format!("{} tok", format_compact_tokens(total_tokens))),
            input: format!("↑ {}", format_compact_tokens(usage.input_tokens)),
            output: format!("↓ {}", format_compact_tokens(usage.output_tokens)),
            thinking: (usage.thinking_tokens > 0)
                .then(|| format!("思考 {}", format_compact_tokens(usage.thinking_tokens))),
            cached: format!("缓存 {}", format_compact_tokens(usage.cached_tokens)),
            cache_hit_badge: reply_usage.cache_hit_badge(),
            cache_anomaly_badge,
            compatibility_notice_badge,
            aria_label,
        }
    }
}

fn render_usage_inline_inner(
    id: impl Into<SharedString>,
    reply_usage: &ReplyUsage,
    wrap: bool,
    show_total: bool,
    request_number: Option<usize>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let separator_color = quiet.opacity(0.45);
    let id_shared: SharedString = id.into();
    let display = UsageInlineDisplay::from_usage(reply_usage, show_total, request_number);
    let sep = || {
        div()
            .flex_shrink_0()
            .text_size(typography::META)
            .text_color(separator_color)
            .child("·")
    };

    let mut row = h_flex()
        .id(named_id(id_shared.clone()))
        .role(Role::Status)
        .aria_label(display.aria_label)
        .items_center()
        .justify_end()
        .gap_x_1p5()
        .gap_y_0p5()
        .text_size(typography::META)
        .text_color(quiet);
    row = if wrap {
        row.min_w_0().flex_wrap()
    } else {
        row.flex_shrink_0()
    };
    if let Some(total) = display.total {
        row = row.child(total).child(sep());
    }
    row = row.child(display.input).child(display.output);

    if let Some(thinking) = display.thinking {
        row = row.child(sep()).child(thinking);
    }

    let mut cache_group = h_flex()
        .flex_shrink_0()
        .items_center()
        .gap_1()
        .child(display.cached);
    if let Some((badge_text, highlight_success)) = display.cache_hit_badge {
        cache_group = cache_group.child(
            div()
                .px_1p5()
                .py_px()
                .rounded_full()
                .bg(if highlight_success {
                    theme.success.opacity(0.11)
                } else {
                    crate::ui::theme::subtle_pill_bg(is_dark)
                })
                .text_size(rems(11. / typography::REM_BASE_PX))
                .font_medium()
                .text_color(if highlight_success {
                    theme.success
                } else {
                    quiet
                })
                .child(badge_text),
        );
    }
    if let Some((badge_text, tooltip_text)) = display.cache_anomaly_badge {
        cache_group = cache_group.child(
            div()
                .id(named_id(format!("{id_shared}:cache-anomaly")))
                .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                .px_1p5()
                .py_px()
                .rounded_full()
                .border_1()
                .border_color(theme.warning.opacity(0.32))
                .bg(theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }))
                .text_size(rems(11. / typography::REM_BASE_PX))
                .font_medium()
                .text_color(theme.warning)
                .child(badge_text),
        );
    }
    if let Some((badge_text, tooltip_text)) = display.compatibility_notice_badge {
        cache_group = cache_group.child(
            div()
                .id(named_id(format!("{id_shared}:compat-notice")))
                .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                .px_1p5()
                .py_px()
                .rounded_full()
                .border_1()
                .border_color(theme.warning.opacity(0.32))
                .bg(theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }))
                .text_size(rems(11. / typography::REM_BASE_PX))
                .font_medium()
                .text_color(theme.warning)
                .child(badge_text),
        );
    }
    row = row.child(sep()).child(cache_group);
    row.into_any_element()
}

fn render_request_usage(
    turn_id: &str,
    reply_usage: &ReplyUsage,
    request_number: Option<usize>,
    cx: &App,
) -> AnyElement {
    render_usage_inline_inner(
        format!("{turn_id}:usage"),
        reply_usage,
        true,
        false,
        request_number,
        cx,
    )
}

pub fn render_usage_inline(
    id: impl Into<SharedString>,
    reply_usage: &ReplyUsage,
    wrap: bool,
    show_total: bool,
    cx: &App,
) -> AnyElement {
    render_usage_inline_inner(id, reply_usage, wrap, show_total, None, cx)
}

pub fn render_usage_compact_pill(
    id: impl Into<SharedString>,
    reply_usage: &ReplyUsage,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let display = UsageInlineDisplay::from_usage(reply_usage, true, None);
    let total_label = display
        .total
        .clone()
        .unwrap_or_else(|| format!("{} {}", display.input, display.output));
    let mut detail_parts = Vec::new();
    if let Some(total) = &display.total {
        detail_parts.push(format!("总计 {total}"));
    }
    detail_parts.push(format!("{} {}", display.input, display.output));
    if let Some(thinking) = &display.thinking {
        detail_parts.push(thinking.clone());
    }
    detail_parts.push(match &display.cache_hit_badge {
        Some((pct, _)) => format!("{} ({pct})", display.cached),
        None => display.cached.clone(),
    });
    let mut tooltip_text = detail_parts.join(" · ");
    if let Some((_, anomaly_tip)) = &display.cache_anomaly_badge {
        tooltip_text.push_str("\n\n");
        tooltip_text.push_str(anomaly_tip);
    }
    if let Some((_, notice_tip)) = &display.compatibility_notice_badge {
        tooltip_text.push_str("\n\n");
        tooltip_text.push_str(notice_tip);
    }

    let has_anomaly =
        display.cache_anomaly_badge.is_some() || display.compatibility_notice_badge.is_some();
    let mut pill = h_flex()
        .id(named_id(id.into()))
        .role(Role::Status)
        .aria_label(display.aria_label)
        .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
        .h(px(26.))
        .px_2()
        .gap_1p5()
        .flex_shrink_0()
        .items_center()
        .rounded_full()
        .bg(theme.popover.opacity(0.65))
        .border_1()
        .border_color(if has_anomaly {
            theme.warning.opacity(0.45)
        } else {
            card_border.opacity(0.8)
        })
        .text_size(typography::META)
        .text_color(quiet)
        .child(total_label);

    if let Some((badge_text, highlight_success)) = display.cache_hit_badge {
        pill = pill.child(
            div()
                .px_1p5()
                .py_px()
                .rounded_full()
                .bg(if highlight_success {
                    theme.success.opacity(0.12)
                } else {
                    crate::ui::theme::subtle_pill_bg(is_dark)
                })
                .text_size(rems(11. / typography::REM_BASE_PX))
                .font_medium()
                .text_color(if highlight_success {
                    theme.success
                } else {
                    quiet
                })
                .child(badge_text),
        );
    }
    if let Some((badge_text, _)) = display.cache_anomaly_badge {
        pill = pill.child(
            div()
                .px_1p5()
                .py_px()
                .rounded_full()
                .border_1()
                .border_color(theme.warning.opacity(0.32))
                .bg(theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }))
                .text_size(rems(11. / typography::REM_BASE_PX))
                .font_medium()
                .text_color(theme.warning)
                .child(badge_text),
        );
    }
    if let Some((badge_text, _)) = display.compatibility_notice_badge {
        pill = pill.child(
            div()
                .px_1p5()
                .py_px()
                .rounded_full()
                .border_1()
                .border_color(theme.warning.opacity(0.32))
                .bg(theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }))
                .text_size(rems(11. / typography::REM_BASE_PX))
                .font_medium()
                .text_color(theme.warning)
                .child(badge_text),
        );
    }

    pill.into_any_element()
}

fn render_reply_usage_inline(footer: &ReplyFooterData, cx: &App) -> AnyElement {
    render_usage_inline(footer.key.clone(), &footer.usage, true, false, cx)
}

fn render_reply_usage_footer(footer: &ReplyFooterData, cx: &App) -> AnyElement {
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_end()
        .child(render_reply_usage_inline(footer, cx))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_turn(
    footer_only: bool,
    turn_idx: usize,
    total_turns: usize,
    turn: &DisplayTurn,
    body_seg_idx: Option<usize>,
    show_response_actions: bool,
    show_error: bool,
    show_assistant_header: bool,
    request_usage: Option<&ReplyUsage>,
    reply_footer: Option<&ReplyFooterData>,
    workspace_root: &str,
    api: &ApiClient,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let turn_id = callbacks.scope_str(match body_seg_idx {
        Some(seg_idx) => turn.segment_element_id(turn_idx, seg_idx),
        None => format!("turn:{turn_idx}:{}", turn.key),
    });
    if turn.is_user() {
        let is_dark = theme.mode.is_dark();
        let mut bubble = v_flex()
            .w_full()
            .rounded(px(14.))
            .border_1()
            .border_color(crate::ui::theme::subtle_card_border(is_dark))
            .bg(crate::ui::theme::user_bubble_bg(is_dark))
            .px_4()
            .py_3()
            .gap_2();

        if !turn.images.is_empty() {
            let img_count = turn.images.len();
            let mut img_row = h_flex()
                .id(named_id(format!("{turn_id}:images")))
                .role(Role::List)
                .aria_label("图片附件")
                .flex_wrap()
                .gap_2();
            for (img_idx, img_att) in turn.images.iter().enumerate() {
                let img_label = if img_att.name.is_empty() {
                    format!("图片附件 {}", img_idx + 1)
                } else {
                    format!("图片附件：{}", img_att.name)
                };
                if !img_att.url.is_empty() {
                    let full_url = api.authenticated_media_url(&img_att.url);
                    let fallback = format!("{img_label}（加载失败）");
                    let img_key = format!("{turn_id}:img:{img_idx}");
                    let preview_title = if img_att.name.trim().is_empty() {
                        format!("图片附件 {}", img_idx + 1)
                    } else {
                        img_att.name.clone()
                    };
                    let preview_item = ImagePreviewItem {
                        key: img_key.clone(),
                        source: full_url.clone().into(),
                        title: preview_title,
                        open_target: None,
                    };
                    let preview_cb_down = callbacks.on_preview_image.clone();
                    let preview_source_down = preview_item.source.clone();
                    let preview_cb_click = callbacks.on_preview_image.clone();
                    let preview_key_click = img_key.clone();
                    let preview_item_click = preview_item.clone();
                    let preview_cb_key = callbacks.on_preview_image.clone();
                    let preview_key_key = img_key.clone();
                    let preview_item_key = preview_item;
                    let ring = theme.ring;
                    let hover_border = theme.primary.opacity(0.65);
                    let skeleton_bg = theme.muted.opacity(0.35);
                    let known_dims = lookup_image_dimensions(&preview_source_down);
                    let img_el_id = named_id(format!("{img_key}:img"));

                    let mut att_frame = div()
                        .id(named_id(img_key))
                        .role(Role::Image)
                        .aria_label(format!("{img_label}，点击查看大图"))
                        .aria_position_in_set(img_idx)
                        .aria_size_of_set(img_count)
                        .focusable()
                        .tab_stop(true)
                        .rounded_md()
                        .overflow_hidden()
                        .border_1()
                        .border_color(theme.border)
                        .cursor_pointer()
                        .focus_visible(move |s| s.border_color(ring))
                        .hover(move |s| s.border_color(hover_border))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            GlobalState::suppress_text_selection(cx);
                            preview_cb_down.prewarm(preview_source_down.clone(), cx);
                        })
                        .on_click(move |_, _, cx| {
                            preview_cb_click.open(
                                preview_key_click.clone(),
                                preview_item_click.clone(),
                                cx,
                            );
                        })
                        .on_key_down(move |event, _, cx| {
                            if is_activation_key(event) {
                                cx.stop_propagation();
                                preview_cb_key.open(
                                    preview_key_key.clone(),
                                    preview_item_key.clone(),
                                    cx,
                                );
                            }
                        });

                    if let Some(dims) = known_dims {
                        let target = fit_inline_box(dims, px(220.), px(180.));
                        att_frame = att_frame.w(target.width).h(target.height).child(
                            img(full_url)
                                .id(img_el_id)
                                .size_full()
                                .object_fit(gpui::ObjectFit::Contain)
                                .with_loading(move || {
                                    div().size_full().bg(skeleton_bg).into_any_element()
                                })
                                .with_fallback(move || {
                                    div().child(fallback.clone()).into_any_element()
                                }),
                        );
                    } else {
                        // Reserve a gentle default skeleton box for unseen user photo attachments
                        // so they never pop in from 0x0 height; exact dimensions take over as soon
                        // as the first decode populates ImageDimensionCache.
                        att_frame = att_frame.w(px(160.)).h(px(120.)).bg(skeleton_bg).child(
                            img(full_url)
                                .id(img_el_id)
                                .size_full()
                                .object_fit(gpui::ObjectFit::Contain)
                                .with_fallback(move || {
                                    div().child(fallback.clone()).into_any_element()
                                }),
                        );
                    }

                    img_row = img_row.child(att_frame);
                } else {
                    img_row = img_row.child(
                        h_flex()
                            .id(named_id(format!("{turn_id}:img:{img_idx}")))
                            .role(Role::Image)
                            .aria_label(img_label)
                            .aria_position_in_set(img_idx)
                            .aria_size_of_set(img_count)
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(theme.muted)
                            .text_xs()
                            .child(Icon::new(IconName::File).xsmall())
                            .child(format!("图片: {}", img_att.name)),
                    );
                }
            }
            bubble = bubble.child(img_row);
        }

        if !turn.files.is_empty() {
            let file_count = turn.files.len();
            let mut file_row = h_flex()
                .id(named_id(format!("{turn_id}:files")))
                .role(Role::List)
                .aria_label("文件附件")
                .flex_wrap()
                .gap_1p5();
            for (file_idx, file) in turn.files.iter().enumerate() {
                file_row = file_row.child(
                    h_flex()
                        .id(named_id(format!("{turn_id}:file:{file_idx}")))
                        .role(Role::ListItem)
                        .aria_label(format!("文件附件：{}", file.name))
                        .aria_position_in_set(file_idx)
                        .aria_size_of_set(file_count)
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .bg(theme.muted)
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(Icon::new(IconName::Paperclip).xsmall())
                        .child(file.name.clone()),
                );
            }
            bubble = bubble.child(file_row);
        }

        let (work_badge, user_body) = match friendly_work_message(&turn.user_text) {
            (Some(badge), body) => (Some(badge), body),
            (None, body) if turn.mode.as_deref() == Some("plan") => (Some("Plan"), body),
            other => other,
        };
        if work_badge.is_some() || !user_body.is_empty() {
            let mut body = v_flex()
                .id(named_id(format!("{turn_id}:body")))
                .role(Role::Paragraph)
                .gap_1();
            if let Some(badge) = work_badge {
                body = body.child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(theme.primary)
                        .child(badge),
                );
            }
            if !user_body.is_empty() {
                body = body.child(
                    div()
                        .id(named_id(format!("{turn_id}:body:text")))
                        .role(Role::Label)
                        .aria_label(user_body.to_owned())
                        .w_full()
                        .min_w_0()
                        .text_size(typography::USER_BUBBLE)
                        .when_some(typography::prose_weight(cx), |el, weight| {
                            el.font_weight(weight)
                        })
                        .line_height(typography::USER_BUBBLE_LINE_HEIGHT)
                        .text_color(theme.foreground)
                        .child(selectable_text(
                            named_id(format!("{turn_id}:body:sel")),
                            user_body.to_owned(),
                        )),
                );
            }
            bubble = bubble.child(body);
        }

        let mut wrap = v_flex()
            .id(named_id(turn_id.clone()))
            .accessibility_id(callbacks.scope_a11y(&format!("tuka.chat.turn.{turn_idx}")))
            .role(Role::Article)
            .aria_label(format!("第 {} 条，任务指令", turn_idx + 1))
            .aria_position_in_set(turn_idx)
            .aria_size_of_set(total_turns)
            .w_full()
            .pt_2()
            .gap_1()
            .child(bubble);

        let has_copy = !turn.user_text.is_empty();
        let has_rollback = callbacks.allow_rollback && !turn.event_id.is_empty();
        if has_copy || has_rollback {
            let mut actions = h_flex()
                .id(named_id(format!("{turn_id}:user-actions")))
                .w_full()
                .items_center()
                .justify_end()
                .gap_1();
            if has_copy {
                let copy_key = format!("{turn_id}:copy-user");
                let is_copied = callbacks.copied_key.as_deref() == Some(copy_key.as_str());
                let copy_text = match work_badge {
                    Some(label) if user_body.is_empty() => label.to_owned(),
                    Some(label) => format!("{label}\n{user_body}"),
                    None => user_body.to_owned(),
                };
                actions = actions.child(
                    div()
                        .opacity(if is_copied { 1.0 } else { 0.72 })
                        .hover(|s| s.opacity(1.0))
                        .child(
                            copy_button(copy_key, copy_text, "复制消息", Some("复制"), cx)
                                .accessibility_id(
                                    callbacks.scope_a11y(&format!("tuka.chat.turn.{turn_idx}.copy")),
                                ),
                        ),
                );
            }
            if has_rollback {
                let eid = turn.event_id.clone();
                let cb = callbacks.on_rollback.clone();
                actions = actions.child(
                    div()
                        .opacity(0.72)
                        .hover(|s| s.opacity(1.0))
                        .child(
                            Button::new(named_id(SharedString::from(format!("rb:{turn_id}"))))
                                .accessibility_id(
                                    callbacks
                                        .scope_a11y(&format!("tuka.chat.turn.{turn_idx}.rollback")),
                                )
                                .accessibility_label("回滚到此轮")
                                .tooltip("回滚到此轮")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::RotateCcw).xsmall())
                                .label("回滚")
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    cb(eid.clone(), window, cx);
                                }),
                        ),
                );
            }
            wrap = wrap.child(actions);
        }

        return wrap.into_any_element();
    }

    // Assistant turn: grouped cleanly without repeating headers on multi-step tool chains.
    let body_doc = body_seg_idx.and_then(|seg_idx| match turn.segments.get(seg_idx) {
        Some(TurnSegment::Text(doc)) if !doc.raw_text().trim().is_empty() => Some(doc),
        _ => None,
    });
    let a11y_turn_id = callbacks.scope_a11y(&match body_seg_idx {
        Some(seg_idx) if seg_idx > 0 => format!("tuka.chat.turn.{turn_idx}.seg{seg_idx}"),
        _ => format!("tuka.chat.turn.{turn_idx}"),
    });
    let a11y_copy_id = callbacks.scope_a11y(&match body_seg_idx {
        Some(seg_idx) if seg_idx > 0 => format!("tuka.chat.turn.{turn_idx}.seg{seg_idx}.copy"),
        _ => format!("tuka.chat.turn.{turn_idx}.copy"),
    });
    let mut card = v_flex()
        .id(named_id(turn_id.clone()))
        .accessibility_id(if footer_only {
            format!("{a11y_turn_id}.footer")
        } else {
            a11y_turn_id
        })
        .role(Role::Article)
        .aria_label(format!("第 {} 条，Tuka 执行记录", turn_idx + 1))
        .aria_position_in_set(turn_idx)
        .aria_size_of_set(total_turns)
        .w_full()
        .min_w_0()
        .gap_2();
    if show_assistant_header {
        card = card.child(render_assistant_header(format!("{turn_id}:heading"), cx));
    }

    // 4. Incremental Markdown formal output
    if !footer_only && let Some(doc) = body_doc {
        card = card.child(div().w_full().min_w_0().py_0p5().child(
            super::markdown_view::render_reply_doc(
                super::terminal::Reply::new(turn, body_seg_idx.unwrap(), callbacks),
                &turn_id,
                doc,
                workspace_root,
                api,
                Some(&callbacks.on_preview_image),
                cx,
            ),
        ));
    }

    // 5. Error banner
    if show_error && let Some(err) = &turn.error {
        let err_msg = format!("错误 [{}]: {}", err.code, err.message);
        card = card.child(
            h_flex()
                .id(named_id(format!("{turn_id}:error")))
                .role(Role::Alert)
                .aria_label(err_msg.clone())
                .w_full()
                .items_start()
                .gap_2()
                .rounded_lg()
                .border_1()
                .border_color(theme.danger.opacity(0.6))
                .bg(theme.danger.opacity(0.1))
                .px_3()
                .py_2()
                .child(
                    Icon::new(IconName::CircleAlert)
                        .small()
                        .text_color(theme.danger),
                )
                .child(div().flex_1().text_xs().text_color(theme.danger).child(
                    selectable_text(named_id(format!("{turn_id}:error:sel")), err_msg),
                )),
        );
    }

    // 6. Footer: response-level actions on the left, unified usage summary on the right
    let full_response_text = if show_response_actions && !turn.partial {
        let text = turn.full_response_text();
        (!text.trim().is_empty()).then_some(text)
    } else {
        None
    };
    let has_text = full_response_text.is_some();
    let show_usage = request_usage;
    if has_text || show_usage.is_some() || reply_footer.is_some() {
        let mut footer = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .pt_1();
        if let Some(copy_text) = full_response_text {
            let copy_key = format!("copy-turn:{turn_id}");
            let is_copied = callbacks.copied_key.as_deref() == Some(copy_key.as_str());
            let on_copy = callbacks.on_copy_text.clone();
            let is_final_reply = reply_footer.is_some();
            let mut copy_btn = Button::new(named_id(SharedString::from(copy_key.clone())))
                .accessibility_id(a11y_copy_id)
                .accessibility_label(if is_copied {
                    "已复制本轮回答"
                } else if is_final_reply {
                    "复制本轮回答"
                } else {
                    "复制此段文本"
                })
                .tooltip(if is_copied {
                    "已复制"
                } else if is_final_reply {
                    "复制本轮回答"
                } else {
                    "复制此段文本"
                })
                .ghost()
                .xsmall()
                .icon(
                    Icon::new(if is_copied {
                        IconName::CircleCheck
                    } else {
                        IconName::Copy
                    })
                    .xsmall()
                    .text_color(if is_copied {
                        theme.success
                    } else {
                        theme.muted_foreground
                    }),
                )
                .on_click(move |_, _, cx| {
                    on_copy(copy_key.clone(), copy_text.clone(), cx);
                });
            if is_final_reply || is_copied {
                copy_btn = copy_btn.label(if is_copied {
                    "已复制"
                } else {
                    "复制回答"
                });
            }
            let actions = h_flex().items_center().gap_1().child(
                div()
                    .opacity(if is_copied {
                        1.0
                    } else if is_final_reply {
                        0.76
                    } else {
                        0.45
                    })
                    .hover(|s| s.opacity(1.0))
                    .child(copy_btn),
            );
            footer = footer.child(actions);
        }
        let mut trailing = h_flex()
            .min_w_0()
            .ml_auto()
            .items_center()
            .flex_wrap()
            .justify_end()
            .gap_x_1p5()
            .gap_y_1();
        let has_trailing = show_usage.is_some() || reply_footer.is_some();
        if let Some(reply) = reply_footer {
            trailing = trailing.child(render_reply_usage_inline(reply, cx));
        } else if let Some(usage) = show_usage {
            trailing = trailing.child(render_request_usage(&turn_id, usage, None, cx));
        }
        footer = footer.children(has_trailing.then_some(trailing));
        card = card.child(footer);
    }

    card.into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityPart {
    Whole,
    Header,
    Collapsed,
    FoldedPrefix(usize),
    Interactive { turn_idx: usize, tool_idx: usize },
    Request(usize, usize),
    Todos,
}

fn todo_is_expanded(
    mode: ConversationStepsMode,
    toggle_overrides: &HashSet<String>,
    todo_key: &str,
) -> bool {
    let toggled = toggle_overrides.contains(todo_key);
    match mode {
        ConversationStepsMode::Default => toggled,
        ConversationStepsMode::Verbose => !toggled,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_activity_group(
    part: ActivityPart,
    last_activity: bool,
    session_id: &str,
    segments: &[ActivitySegmentRef],
    turns: &[DisplayTurn],
    todo_sources: &[(usize, usize)],
    request_numbers: &[usize],
    continuation_starts: &HashSet<ActivitySegmentRef>,
    running: bool,
    is_tail_range: bool,
    workspace_root: &str,
    api: &ApiClient,
    expanded_thinking: &HashSet<String>,
    expanded_tools: &HashSet<String>,
    activity_overrides: &ActivityOverrides,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let first_ref = segments[0];
    let first_idx = first_ref.turn_idx;
    let key = activity_group_key(session_id, first_ref, &turns[first_idx]);
    let el_key = callbacks.scope_str(&key);
    let is_dark = theme.mode.is_dark();
    let ring = theme.ring;
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let hover_border = crate::ui::theme::focused_card_border(is_dark);
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let a11y_prefix = callbacks.scope_a11y(&if first_ref.seg_idx == 0 {
        format!("tuka.chat.activity.{first_idx}")
    } else {
        format!("tuka.chat.activity.{first_idx}.seg{}", first_ref.seg_idx)
    });
    let details = || {
        v_flex()
            .id(named_id(format!("{el_key}:details")))
            .min_w_0()
            .gap_1p5()
            .ml_3()
            .pl_3()
            .pt_1()
            .pb_0p5()
            .border_l_1()
            .border_color(theme.border.opacity(0.55))
    };
    let interactive_card = |turn_idx: usize, tool_idx: usize| {
        render_activity_tool(
            &turns[turn_idx],
            turn_idx,
            tool_idx,
            running,
            expanded_tools,
            callbacks,
            cx,
        )
    };
    if let ActivityPart::Interactive { turn_idx, tool_idx } = part {
        if parse_answered_ask_user(&turns[turn_idx].tool_calls[tool_idx]).is_some() {
            return v_flex()
                .id(named_id(format!("{el_key}:ask-user:{turn_idx}:{tool_idx}")))
                .w_full()
                .min_w_0()
                .pt_1()
                .pb_0p5()
                .child(interactive_card(turn_idx, tool_idx))
                .into_any_element();
        }
        return details()
            .child(interactive_card(turn_idx, tool_idx))
            .into_any_element();
    }
    let render_folded_prefix = |hidden_count: usize| {
        let toggle = callbacks.on_toggle_activity.clone();
        let click_key = key.clone();
        let key_toggle = toggle.clone();
        let keyboard_key = key.clone();
        let label = format!("已折叠更早的 {hidden_count} 次模型调用");
        let aria = format!("{label}，点击展开全部");
        h_flex()
            .id(named_id(format!("{el_key}:folded-prefix")))
            .accessibility_id(format!("{a11y_prefix}.expand-earlier"))
            .role(Role::Button)
            .aria_label(aria)
            .focusable()
            .tab_stop(true)
            .w_full()
            .min_w_0()
            .items_center()
            .gap_2()
            .px_2p5()
            .py_1()
            .rounded_md()
            .bg(theme.muted.opacity(0.45))
            .border_1()
            .border_color(card_border.opacity(0.6))
            .text_xs()
            .text_color(theme.muted_foreground)
            .hover(move |s| s.bg(theme.secondary).border_color(hover_border))
            .focus_visible(move |s| s.border_color(ring))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                toggle(
                    click_key.clone(),
                    ActivityExpansion::Recent,
                    is_tail_range,
                    ActivityToggleAction::ExpandAll,
                    cx,
                )
            })
            .on_key_down(move |event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    key_toggle(
                        keyboard_key.clone(),
                        ActivityExpansion::Recent,
                        is_tail_range,
                        ActivityToggleAction::ExpandAll,
                        cx,
                    );
                }
            })
            .child(Icon::new(IconName::ChevronRight).xsmall().text_color(quiet))
            .child(Icon::new(IconName::Layers).xsmall().text_color(quiet))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(
                div()
                    .flex_shrink_0()
                    .font_medium()
                    .text_color(theme.primary.opacity(0.9))
                    .child("展开全部"),
            )
            .into_any_element()
    };
    if let ActivityPart::FoldedPrefix(hidden_count) = part {
        return details()
            .child(render_folded_prefix(hidden_count))
            .into_any_element();
    }
    let render_request_slice = |slice: &[ActivitySegmentRef], show_top_border: bool| {
        let first = slice[0];
        let turn = &turns[first.turn_idx];
        let mut request = v_flex().w_full().min_w_0().gap_0p5();
        if show_top_border {
            request = request
                .pt_2()
                .border_t_1()
                .border_color(theme.border.opacity(0.45));
        }
        let id = callbacks.scope_str(turn.segment_element_id(first.turn_idx, first.seg_idx));
        let number = request_numbers[first.turn_idx];
        let (aria_label, label) =
            activity_request_label(number, continuation_starts.contains(&first));
        let mut step_header = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x_2()
            .gap_y_1()
            .px_1()
            .pb_0p5()
            .child(
                a11y_label_with(named_id(format!("{id}:request")), aria_label, label)
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded(px(5.))
                    .bg(crate::ui::theme::subtle_pill_bg(is_dark))
                    .text_size(rems(12. / typography::REM_BASE_PX))
                    .font_medium()
                    .text_color(theme.muted_foreground),
            );
        if let Some(usage) =
            activity_slice_usage(turns, slice).and_then(ReplyUsage::for_request)
        {
            let last = slice.last().unwrap();
            let usage_id =
                callbacks.scope_str(turn.segment_element_id(last.turn_idx, last.seg_idx));
            step_header = step_header.child(div().min_w_0().ml_auto().child(
                render_request_usage(&usage_id, &usage, (number > 0).then_some(number), cx),
            ));
        }
        request = request.child(step_header);
        for &seg_ref in slice {
            if segment_has_visible_activity(turn, seg_ref) {
                request = request.child(render_turn_activity(
                    seg_ref,
                    turn,
                    running,
                    workspace_root,
                    api,
                    expanded_thinking,
                    expanded_tools,
                    callbacks,
                    cx,
                ));
            }
        }
        request
    };
    let render_requests = |segments: &[ActivitySegmentRef], show_first_top_border: bool| {
        let mut details = details();
        for (slice_idx, slice) in activity_request_slices(segments)
            .filter(|slice| slice_has_visible_activity(turns, slice))
            .enumerate()
        {
            details = details.child(render_request_slice(
                slice,
                slice_idx > 0 || show_first_top_border,
            ));
        }
        details.into_any_element()
    };
    if let ActivityPart::Request(start, end) = part {
        return render_requests(&segments[start..end], start > 0);
    }
    let summary = if part == ActivityPart::Todos {
        ActivitySummary::default()
    } else {
        ActivitySummary::from_segments(turns, segments, running)
    };
    let mut group = v_flex()
        .id(named_id(el_key.clone()))
        .w_full()
        .min_w_0()
        .gap_1();
    let todo_cards = activity_todos(turns, todo_sources).map(|todos| {
        let todo_key = match todos.work_id {
            Some(work_id) => format!("todos:{key}:{work_id}"),
            None => format!("todos:{key}"),
        };
        super::app_shell::work_panel::progress_event(
            &todo_key,
            todos,
            todo_is_expanded(callbacks.steps_mode, expanded_tools, &todo_key),
            callbacks.on_toggle_tool.clone(),
            cx,
        )
    });
    if part == ActivityPart::Todos || (summary.request_count == 0 && last_activity) {
        return group.children(todo_cards).into_any_element();
    }
    let resolved_expansion = resolve_activity_expansion(
        activity_overrides,
        &key,
        is_tail_range,
        callbacks.steps_mode,
    );
    let expansion = match part {
        ActivityPart::Whole => resolved_expansion,
        ActivityPart::Header => match resolved_expansion {
            ActivityExpansion::Collapsed => ActivityExpansion::Expanded,
            other => other,
        },
        _ => ActivityExpansion::Collapsed,
    };
    let expanded = expansion != ActivityExpansion::Collapsed;
    let description = if summary.request_count == 0 {
        "任务清单".to_owned()
    } else {
        summary.description()
    };
    let active_title = summary.active.map(ActivityStep::title);
    let title = active_title.as_deref().unwrap_or(if is_tail_range {
        "正在处理"
    } else {
        "执行过程"
    });
    let toggle = callbacks.on_toggle_activity.clone();
    let click_key = key.clone();
    let key_toggle = toggle.clone();
    let keyboard_key = key.clone();
    let a11y_toggle_id = format!("{a11y_prefix}.toggle");
    let toggle_action = ActivityToggleAction::Toggle { last_activity };
    let compact_live_bar = is_tail_range && !expanded;
    let aria_label = if summary.stopped > 0 {
        format!("{title}，{description}，{} 项已停止", summary.stopped)
    } else {
        format!("{title}，{description}")
    };

    let render_latest_usage_chip = |usage: &ReplyUsage| -> AnyElement {
        let mut chip = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .text_size(typography::META)
            .text_color(quiet)
            .child(format!(
                "↑ {}",
                format_compact_tokens(usage.reported.input_tokens)
            ));
        if let Some((badge_text, highlight_success)) = usage.cache_hit_badge() {
            chip = chip.child(
                div()
                    .px_1p5()
                    .py_px()
                    .rounded_full()
                    .bg(if highlight_success {
                        theme.success.opacity(0.12)
                    } else {
                        theme.muted
                    })
                    .text_size(rems(11. / typography::REM_BASE_PX))
                    .font_medium()
                    .text_color(if highlight_success {
                        theme.success
                    } else {
                        quiet
                    })
                    .child(badge_text),
            );
        }
        if let Some(badge_text) = cache_anomaly_badge_text(&usage.reported.cache_anomalies) {
            chip = chip.child(
                div()
                    .px_1p5()
                    .py_px()
                    .rounded_full()
                    .bg(theme.warning.opacity(0.14))
                    .text_size(rems(11. / typography::REM_BASE_PX))
                    .font_medium()
                    .text_color(theme.warning)
                    .child(badge_text),
            );
        }
        if let Some(badge_text) =
            compatibility_notice_badge_text(&usage.reported.compatibility_notices)
        {
            chip = chip.child(
                div()
                    .px_1p5()
                    .py_px()
                    .rounded_full()
                    .bg(theme.warning.opacity(0.14))
                    .text_size(rems(11. / typography::REM_BASE_PX))
                    .font_medium()
                    .text_color(theme.warning)
                    .child(badge_text),
            );
        }
        chip.into_any_element()
    };

    let header: AnyElement = if compact_live_bar {
        let top_title = if summary.active.is_some_and(ActivityStep::waiting_for_user) {
            "等待你的回复"
        } else {
            "执行中"
        };
        let mut top_row = h_flex()
            .w_full()
            .min_w_0()
            .h(px(20.))
            .items_center()
            .gap_2()
            .child(
                Icon::new(IconName::ChevronRight)
                    .xsmall()
                    .text_color(quiet),
            )
            .child(Spinner::new().xsmall())
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(typography::ACTIVITY_LABEL)
                    .font_medium()
                    .text_color(theme.foreground.opacity(0.88))
                    .child(top_title),
            );
        if !description.is_empty() {
            top_row = top_row
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(typography::META)
                        .text_color(quiet.opacity(0.5))
                        .child("·"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(typography::META)
                        .text_color(quiet)
                        .child(description),
                );
        } else {
            top_row = top_row.child(div().flex_1().min_w_0());
        }
        if let Some(usage) = latest_activity_usage(turns, segments) {
            top_row = top_row.child(render_latest_usage_chip(&usage));
        }
        if summary.stopped > 0 {
            top_row = top_row.child(
                div()
                    .flex_shrink_0()
                    .px_2()
                    .py_px()
                    .rounded_full()
                    .bg(theme.warning.opacity(0.12))
                    .text_size(rems(12. / typography::REM_BASE_PX))
                    .font_medium()
                    .text_color(theme.warning)
                    .child(format!("{} 项已停止", summary.stopped)),
            );
        }

        // Always keep the second line present at a fixed height during a live run so
        // switching between thinking, shell commands, and code edits never causes vertical jitter.
        let mut bottom_row = h_flex()
            .w_full()
            .min_w_0()
            .h(px(18.))
            .pl(px(20.))
            .items_center()
            .gap_1p5();
        if let Some(line) = summary.live_line() {
            let icon_color = if line.is_error {
                theme.danger
            } else if line.is_active {
                theme.primary.opacity(0.85)
            } else {
                quiet.opacity(0.85)
            };
            let verb_color = if line.is_error {
                theme.danger
            } else if line.is_active {
                theme.foreground.opacity(0.78)
            } else {
                quiet
            };
            bottom_row = bottom_row
                .child(
                    Icon::new(line.icon)
                        .xsmall()
                        .text_color(icon_color),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_medium()
                        .text_color(verb_color)
                        .child(line.verb),
                );
            if !line.detail.is_empty() {
                let mut detail_el = div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(if line.is_error {
                        theme.danger.opacity(0.88)
                    } else {
                        theme.muted_foreground
                    });
                if line.is_mono {
                    detail_el = detail_el.font_family(theme.mono_font_family.clone());
                }
                bottom_row = bottom_row.child(detail_el.child(line.detail));
            }
        } else {
            bottom_row = bottom_row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(quiet)
                    .child("等待模型响应…"),
            );
        }

        v_flex()
            .id(named_id(format!("{el_key}:toggle")))
            .accessibility_id(a11y_toggle_id)
            .role(Role::Button)
            .aria_label(aria_label)
            .aria_expanded(expanded)
            .focusable()
            .tab_stop(true)
            .w_full()
            .min_w_0()
            .gap_1()
            .px_3()
            .py_2()
            .rounded(px(10.))
            .bg(theme.muted.opacity(0.72))
            .border_1()
            .border_color(card_border.opacity(0.85))
            .text_color(theme.muted_foreground)
            .hover(move |s| s.bg(theme.secondary).border_color(hover_border))
            .focus_visible(move |s| s.border_color(ring))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                toggle(
                    click_key.clone(),
                    expansion,
                    is_tail_range,
                    toggle_action,
                    cx,
                )
            })
            .on_key_down(move |event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    key_toggle(
                        keyboard_key.clone(),
                        expansion,
                        is_tail_range,
                        toggle_action,
                        cx,
                    );
                }
            })
            .child(top_row)
            .child(bottom_row)
            .into_any_element()
    } else {
        let mut header = h_flex()
            .id(named_id(format!("{el_key}:toggle")))
            .accessibility_id(a11y_toggle_id)
            .role(Role::Button)
            .aria_label(aria_label)
            .aria_expanded(expanded)
            .focusable()
            .tab_stop(true)
            .w_full()
            .min_w_0()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .rounded(px(10.))
            .bg(theme.muted.opacity(if expanded { 0.85 } else { 0.6 }))
            .border_1()
            .border_color(if expanded {
                card_border
            } else {
                card_border.opacity(0.7)
            })
            .text_color(theme.muted_foreground)
            .hover(move |s| s.bg(theme.secondary).border_color(hover_border))
            .focus_visible(move |s| s.border_color(ring))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                toggle(
                    click_key.clone(),
                    expansion,
                    is_tail_range,
                    toggle_action,
                    cx,
                )
            })
            .on_key_down(move |event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    key_toggle(
                        keyboard_key.clone(),
                        expansion,
                        is_tail_range,
                        toggle_action,
                        cx,
                    );
                }
            })
            .child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .xsmall()
                .text_color(quiet),
            )
            .child(if summary.active.is_some() || is_tail_range {
                Spinner::new().xsmall().into_any_element()
            } else {
                Icon::new(IconName::ListChecks)
                    .xsmall()
                    .text_color(theme.muted_foreground)
                    .into_any_element()
            })
            .child({
                let label = div()
                    .text_size(typography::ACTIVITY_LABEL)
                    .font_medium()
                    .text_color(theme.foreground.opacity(0.86))
                    .child(title.to_string());
                if summary.active.is_some() {
                    label.min_w_0().max_w(px(360.)).truncate()
                } else {
                    label.flex_shrink_0()
                }
            });
        if !description.is_empty() {
            header = header
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(typography::META)
                        .text_color(quiet.opacity(0.5))
                        .child("·"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(typography::META)
                        .text_color(quiet)
                        .child(description),
                );
        } else {
            header = header.child(div().flex_1().min_w_0());
        }
        if summary.stopped > 0 {
            header = header.child(
                div()
                    .flex_shrink_0()
                    .px_2()
                    .py_px()
                    .rounded_full()
                    .bg(theme.warning.opacity(0.12))
                    .text_size(rems(12. / typography::REM_BASE_PX))
                    .font_medium()
                    .text_color(theme.warning)
                    .child(format!("{} 项已停止", summary.stopped)),
            );
        }
        header.into_any_element()
    };
    group = group.child(header);
    if part != ActivityPart::Whole {
        return group.into_any_element();
    }
    // Only the legacy renderer mounts the entire group. Do not build empty request
    // elements for ordinary tools when the group is collapsed.
    match expansion {
        ActivityExpansion::Expanded => {
            group = group.child(render_requests(segments, false));
        }
        ActivityExpansion::Recent => {
            let RecentActivity {
                hidden_count,
                ranges,
            } = activity_recent_window(turns, segments);
            let mut recent_details = details();
            if hidden_count > 0 {
                let hidden_segment_end = ranges.first().map_or(segments.len(), |r| r.0);
                recent_details = recent_details.child(render_folded_prefix(hidden_count));
                for (turn_idx, tool_idx, tc) in
                    activity_tools(turns, &segments[..hidden_segment_end])
                {
                    if activity_tool_visible_when_collapsed(tc) {
                        recent_details = recent_details.child(interactive_card(turn_idx, tool_idx));
                    }
                }
            }
            for (idx, &(start, end)) in ranges.iter().enumerate() {
                recent_details = recent_details.child(render_request_slice(
                    &segments[start..end],
                    idx > 0 || hidden_count > 0,
                ));
            }
            group = group.child(recent_details);
        }
        ActivityExpansion::Collapsed => {
            let mut rail_cards = Vec::new();
            for (turn_idx, tool_idx, tc) in activity_tools(turns, segments)
                .filter(|(_, _, tc)| activity_tool_visible_when_collapsed(tc))
            {
                if parse_answered_ask_user(tc).is_some() {
                    if !rail_cards.is_empty() {
                        group = group.child(details().children(std::mem::take(&mut rail_cards)));
                    }
                    group = group.child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .pt_1()
                            .pb_0p5()
                            .child(interactive_card(turn_idx, tool_idx)),
                    );
                } else {
                    rail_cards.push(interactive_card(turn_idx, tool_idx));
                }
            }
            if !rail_cards.is_empty() {
                group = group.child(details().children(rail_cards));
            }
        }
    }
    if expanded || last_activity {
        group = group.children(todo_cards);
    }
    group.into_any_element()
}

fn timeline_tool_key(tc: &ToolCallItem, turn_idx: usize, idx: usize) -> String {
    if tc.call_id.is_empty() {
        format!("tool:{}:{turn_idx}:{idx}", tc.invocation_id)
    } else {
        format!("tool:{}:{}", tc.invocation_id, tc.call_id)
    }
}

fn render_activity_tool(
    turn: &DisplayTurn,
    turn_idx: usize,
    idx: usize,
    running: bool,
    expanded_tools: &HashSet<String>,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let tc = &turn.tool_calls[idx];
    let key = timeline_tool_key(tc, turn_idx, idx);
    let a11y_key = callbacks.scope_str(format!("turn:{turn_idx}:{}:tool:{idx}", turn.key));
    render_semantic_tool_card(
        &key,
        &a11y_key,
        tc,
        expanded_tools.contains(&key),
        running,
        callbacks,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_turn_activity(
    seg_ref: ActivitySegmentRef,
    turn: &DisplayTurn,
    running: bool,
    workspace_root: &str,
    api: &ApiClient,
    expanded_thinking: &HashSet<String>,
    expanded_tools: &HashSet<String>,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let turn_idx = seg_ref.turn_idx;
    let seg_idx = seg_ref.seg_idx;
    let turn_id = callbacks.scope_str(format!("turn:{turn_idx}:{}", turn.key));
    let seg_id = callbacks.scope_str(turn.segment_element_id(turn_idx, seg_idx));
    let mut card = v_flex().w_full().min_w_0().gap_0p5();
    let Some(seg) = turn.segments.get(seg_idx) else {
        return card.into_any_element();
    };

    match seg {
        // 1. Hosted tool status pills (web_search / x_search / code_interpreter)
        TurnSegment::HostedTools(range) => {
            if !range.is_empty() {
                let mut pills = h_flex()
                    .id(named_id(format!("{seg_id}:hosted-tools")))
                    .role(Role::Group)
                    .aria_label("托管工具状态")
                    .flex_wrap()
                    .gap_1p5();
                for (offset, ht) in turn.hosted_tools[range.clone()].iter().enumerate() {
                    let ht_idx = range.start + offset;
                    let in_progress =
                        running && matches!(ht.status.as_str(), "searching" | "in_progress");
                    let status_label = match ht.status.as_str() {
                        "searching" | "in_progress" if running => "执行中…",
                        "searching" | "in_progress" | "cancelled" | "interrupted" => "已停止",
                        "failed" | "error" => "失败",
                        "completed" => "已完成",
                        other => other,
                    };
                    pills = pills.child(
                        h_flex()
                            .id(named_id(format!("{turn_id}:ht:{ht_idx}")))
                            .role(Role::Status)
                            .aria_label(format!("{}，{status_label}", ht.name))
                            .items_center()
                            .gap_1p5()
                            .px_2p5()
                            .py_0p5()
                            .rounded_full()
                            .bg(theme.secondary)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(if in_progress {
                                Spinner::new().xsmall().into_any_element()
                            } else {
                                Icon::new(IconName::Search).xsmall().into_any_element()
                            })
                            .child(format!("{} · {status_label}", ht.name)),
                    );
                }
                card = card.child(pills);
            }
        }

        // 2. Collapsible Thinking panel
        TurnSegment::Thinking(doc) => {
            if !doc.raw_text().trim().is_empty() {
                let think_key = turn.segment_thinking_key(turn_idx, seg_idx);
                let is_open = expanded_thinking.contains(&think_key);
                let toggle_key = think_key.clone();
                let cb = callbacks.on_toggle_thinking.clone();
                let char_count = doc.char_count();
                let is_streaming_thinking =
                    turn.partial && running && seg_idx + 1 == turn.segments.len();
                let preview = (!is_open)
                    .then(|| doc.preview_line(is_streaming_thinking))
                    .filter(|s| !s.is_empty());
                let label = if is_streaming_thinking {
                    format!("思考分析中… · {char_count} 字")
                } else {
                    format!("思考过程 · {char_count} 字")
                };
                let aria_label = match &preview {
                    Some(snippet) => format!("{label}，{snippet}"),
                    None => label.clone(),
                };
                let a11y_think_id = callbacks.scope_a11y(&if seg_idx == 0 {
                    format!("tuka.chat.turn.{turn_idx}.thinking.toggle")
                } else {
                    format!("tuka.chat.turn.{turn_idx}.seg{seg_idx}.thinking.toggle")
                });

                let toggle_key_kbd = toggle_key.clone();
                let cb_kbd = cb.clone();
                let ring = theme.ring;
                let hover_bg = theme.secondary.opacity(0.7);
                let hover_fg = theme.foreground.opacity(0.9);
                let quiet = crate::ui::theme::quiet_text(theme.mode.is_dark());
                let mut toggle_btn = h_flex()
                    .id(named_id(SharedString::from(format!("btn:{seg_id}:think"))))
                    .accessibility_id(a11y_think_id)
                    .role(Role::Button)
                    .aria_label(aria_label)
                    .aria_expanded(is_open)
                    .focusable()
                    .tab_stop(true)
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.transparent)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                    .focus_visible(move |s| s.border_color(ring))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| cb(toggle_key.clone(), cx))
                    .on_key_down(move |event, _, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            cb_kbd(toggle_key_kbd.clone(), cx);
                        }
                    })
                    .child(if is_streaming_thinking {
                        Spinner::new().xsmall().into_any_element()
                    } else if is_open {
                        Icon::new(IconName::ChevronDown)
                            .xsmall()
                            .text_color(theme.muted_foreground)
                            .into_any_element()
                    } else {
                        Icon::new(IconName::ChevronRight)
                            .xsmall()
                            .text_color(theme.muted_foreground)
                            .into_any_element()
                    });
                if let Some(snippet) = preview {
                    toggle_btn = toggle_btn
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_medium()
                                .text_color(if is_streaming_thinking {
                                    theme.foreground.opacity(0.86)
                                } else {
                                    theme.muted_foreground
                                })
                                .child(if is_streaming_thinking {
                                    "思考中"
                                } else {
                                    "思考"
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(theme.muted_foreground.opacity(0.88))
                                .child(snippet.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(quiet)
                                .child(format!("{char_count} 字")),
                        );
                } else {
                    toggle_btn = toggle_btn.child(label);
                }
                let mut panel = v_flex()
                    .id(named_id(format!("{seg_id}:thinking")))
                    .role(Role::Region)
                    .aria_label("思考过程")
                    .w_full()
                    .rounded_md()
                    .overflow_hidden()
                    .child(toggle_btn);
                if is_open {
                    panel = panel.child(
                        div()
                            .id(named_id(format!("{seg_id}:thinking:body")))
                            .w_full()
                            .max_h(px(280.))
                            .restrict_scroll_to_axis()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(theme.border.opacity(0.6))
                            .bg(theme.background.opacity(0.45))
                            .child(
                                div()
                                    .pl_2p5()
                                    .border_l_2()
                                    .border_color(theme.primary.opacity(0.35))
                                    .child(render_compact_markdown_doc(
                                        &format!("{seg_id}:thinkmd"),
                                        doc,
                                        workspace_root,
                                        api,
                                        Some(&callbacks.on_preview_image),
                                        cx,
                                    )),
                            )
                            .overflow_y_scrollbar(),
                    );
                }
                card = card.child(panel);
            }
        }

        // 3. Semantic Coding Agent Tool Cards
        TurnSegment::ToolCalls(range) => {
            if !range.is_empty() {
                let mut tools_stack = v_flex().w_full().min_w_0().gap_0p5();
                for idx in range.clone() {
                    if TodoSnapshot::from_call(&turn.tool_calls[idx]).is_none() {
                        tools_stack = tools_stack.child(render_activity_tool(
                            turn,
                            turn_idx,
                            idx,
                            running,
                            expanded_tools,
                            callbacks,
                            cx,
                        ));
                    }
                }
                card = card.child(tools_stack);
            }
        }

        TurnSegment::Text(_) => {}
    }

    card.into_any_element()
}

fn tool_status_spoken(tc: &ToolCallItem, is_error: bool) -> &'static str {
    if tc.active_background_subagent_task_id().is_some() {
        match tc.active_background_subagent_status() {
            Some("queued") => "排队中",
            Some("cancelling") => "正在停止",
            _ => "运行中",
        }
    } else if tc.is_expired_subagent() {
        "记录已过期"
    } else if tc.background_task_id().is_some() {
        tc.background_status.unwrap_or("已提交后台")
    } else if !tc.completed {
        "运行中"
    } else if tc.is_interrupted_result() {
        "已停止"
    } else if is_mcp_outcome_unknown(tc) {
        "结果未知"
    } else if is_error {
        "执行失败"
    } else if mcp_has_warnings(tc) {
        "部分告警"
    } else {
        "已完成"
    }
}

pub(crate) fn normalize_screenshot_path_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
        let rest = &trimmed[7..];
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            &rest[1..]
        } else {
            rest
        }
    } else {
        trimmed
    };
    without_scheme.replace('\\', "/").to_lowercase()
}

pub(super) fn is_screenshot_step(action: &str) -> bool {
    let trimmed = action.trim();
    trimmed.eq_ignore_ascii_case("screenshot")
        || trimmed.eq_ignore_ascii_case("capture")
        || trimmed.eq_ignore_ascii_case("crop_screenshot")
}

fn resolve_subagent_card_counts(
    tc: &ToolCallItem,
    live: Option<&SubagentLiveStats>,
) -> (Option<u64>, usize) {
    let mut merged_step_numbers: HashSet<u64> = HashSet::new();
    let mut screenshot_keys: HashSet<String> = HashSet::new();

    if let Some(live) = live {
        for path in &live.screenshot_paths {
            let key = normalize_screenshot_path_key(path);
            if !key.is_empty() {
                screenshot_keys.insert(key);
            }
        }
    }

    if let Some(res) = tc.result.as_ref() {
        if let Some(records) = res.get("step_records").and_then(|v| v.as_array()) {
            for rec in records {
                let Some(step) = rec.get("step").and_then(|v| v.as_u64()).filter(|n| *n > 0) else {
                    continue;
                };
                let action = rec
                    .get("action")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if action.is_empty() {
                    continue;
                }
                merged_step_numbers.insert(step);
                if is_screenshot_step(action)
                    && let Some(path) = rec
                        .get("screenshot_path")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    screenshot_keys.insert(normalize_screenshot_path_key(path));
                }
            }
        }

        if let Some(details) = res.get("screenshot_details").and_then(|v| v.as_array()) {
            for item in details {
                let kind = item
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if kind.eq_ignore_ascii_case("crop") {
                    continue;
                }
                let Some(step) = item.get("step").and_then(|v| v.as_u64()).filter(|n| *n > 0)
                else {
                    continue;
                };
                let Some(path) = item
                    .get("path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                merged_step_numbers.insert(step);
                screenshot_keys.insert(normalize_screenshot_path_key(path));
            }
        }

        if let Some(shots) = res.get("screenshots").and_then(|v| v.as_array()) {
            for shot in shots.iter().filter_map(|v| v.as_str()) {
                let key = normalize_screenshot_path_key(shot);
                if !key.is_empty() {
                    screenshot_keys.insert(key);
                }
            }
        }
    }

    let steps_from_res = tc
        .result
        .as_ref()
        .and_then(|r| r.get("steps").or_else(|| r.get("step")))
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0);
    let live_steps_count = live.map(|s| s.steps_count).unwrap_or(0);
    let fallback_steps = (merged_step_numbers.len() as u64).max(live_steps_count);
    let max_steps = steps_from_res.unwrap_or(0).max(fallback_steps);
    let steps_count = (max_steps > 0).then_some(max_steps);

    (steps_count, screenshot_keys.len())
}

fn render_subagent_card(
    a11y_key: &str,
    tc: &ToolCallItem,
    running: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let is_computer = tc.name == "computer_agent";
    let coding = tc.name == "coding_agent";
    let agent_title = if coding {
        "编码子代理"
    } else if is_computer {
        "桌面操控子代理"
    } else {
        "浏览器子代理"
    };
    let is_selected = callbacks
        .selected_agent
        .as_ref()
        .is_some_and(|(inv, call)| inv == &tc.invocation_id && call == &tc.call_id);
    let bg_active = tc.active_background_subagent_task_id().is_some();
    let bg_status = tc.active_background_subagent_status();
    let done = !bg_active && (tc.completed || !running);
    let interrupted = !bg_active && ((done && !tc.completed) || tc.is_interrupted_result());
    let is_err = !bg_active && !interrupted && (tool_result_has_error(tc) || tc.is_failed_subagent_status());
    let status_text = if interrupted {
        "已停止"
    } else {
        tool_status_spoken(tc, is_err)
    };

    let task_raw = arg_str(tc, "task");
    let task_preview: String = task_raw
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(120)
        .collect();
    let key = (tc.invocation_id.clone(), tc.call_id.clone());
    let latest_step = callbacks.latest_steps.get(&key);
    let bg_action = res_str(tc, "action");
    let snapshot_step = tc
        .result
        .as_ref()
        .and_then(|r| r.get("steps").or_else(|| r.get("step")))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let live_stats = callbacks.subagent_live_stats.get(&key);
    let snapshot_label = (bg_active
        && !bg_action.is_empty()
        && snapshot_step > live_stats.map_or(0, |s| s.steps_count))
    .then(|| format!("第 {snapshot_step} 步 · {bg_action}"));
    let body_preview = if coding {
        if task_preview.is_empty() { "编码任务" } else { &task_preview }
    } else if !done {
        snapshot_label
            .as_deref()
            .or_else(|| latest_step.map(String::as_str))
            .or_else(|| (!bg_action.is_empty()).then_some(bg_action))
            .unwrap_or(if task_preview.is_empty() {
                if is_computer {
                    "正在执行桌面操控…"
                } else {
                    "正在执行浏览器操作…"
                }
            } else {
                task_preview.as_str()
            })
    } else if !task_preview.is_empty() {
        task_preview.as_str()
    } else if is_computer {
        "桌面应用操控任务"
    } else {
        "浏览器自动化任务"
    };

    let (steps_count, screenshot_count) = resolve_subagent_card_counts(tc, live_stats);
    let browser_name = res_str(tc, "browser");
    let page_title = res_str(tc, "page_title");
    let current_url = res_str(tc, "current_url");
    let short_url = format_short_url(current_url);
    let platform_name = res_str(tc, "platform");
    let target_app = {
        let from_res = res_str(tc, "target_app");
        if !from_res.is_empty() {
            from_res
        } else {
            arg_str(tc, "app")
        }
    };
    let target_title = arg_str(tc, "title");

    let inspect = callbacks.on_open_agent.clone();
    let inv = tc.invocation_id.clone();
    let call = tc.call_id.clone();
    let activate = move |cx: &mut App| inspect(inv.clone(), call.clone(), cx);
    let key_activate = activate.clone();

    let is_partial = !bg_active && tc.is_partial_subagent_status();
    let status_pill = if !done {
        let running_label = match bg_status {
            Some("cancelling") => "正在停止",
            _ if coding && (steps_count.is_some() || latest_step.is_some_and(|s| s == "running")) => "运行中",
            _ if coding && latest_step.is_some_and(|s| s == "queued") => "排队中",
            Some("queued") => "排队中",
            _ => "运行中",
        };
        let running_color = if bg_status == Some("cancelling") {
            theme.warning
        } else {
            theme.primary
        };
        h_flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_0p5()
            .rounded_full()
            .bg(running_color.opacity(0.14))
            .text_xs()
            .text_color(running_color)
            .child(Spinner::new().xsmall().color(running_color))
            .child(running_label)
            .into_any_element()
    } else if interrupted {
        h_flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_0p5()
            .rounded_full()
            .bg(theme.warning.opacity(0.14))
            .text_xs()
            .text_color(theme.warning)
            .child(Icon::new(IconName::Square).xsmall())
            .child("已停止")
            .into_any_element()
    } else if is_err {
        h_flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_0p5()
            .rounded_full()
            .bg(theme.danger.opacity(0.14))
            .text_xs()
            .text_color(theme.danger)
            .child(Icon::new(IconName::CircleAlert).xsmall())
            .child("执行失败")
            .into_any_element()
    } else if tc.is_expired_subagent() || is_partial {
        h_flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_0p5()
            .rounded_full()
            .bg(theme.warning.opacity(0.16))
            .text_xs()
            .text_color(theme.warning)
            .child(Icon::new(IconName::CircleAlert).xsmall())
            .child(if tc.is_expired_subagent() { "记录已过期" } else { "部分完成" })
            .into_any_element()
    } else {
        h_flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_0p5()
            .rounded_full()
            .bg(theme.success.opacity(0.14))
            .text_xs()
            .text_color(theme.success)
            .child(Icon::new(IconName::CircleCheck).xsmall())
            .child("已完成")
            .into_any_element()
    };

    let is_dark = theme.mode.is_dark();
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let hover_border = crate::ui::theme::focused_card_border(is_dark);
    let header_left = h_flex()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded_md()
                .flex_shrink_0()
                .bg(if is_err {
                    theme.danger.opacity(0.12)
                } else if interrupted {
                    theme.warning.opacity(0.12)
                } else {
                    theme.primary.opacity(0.08)
                })
                .child(Icon::new(if coding { IconName::Terminal } else { IconName::Bot }).xsmall().text_color(if is_err {
                    theme.danger
                } else if interrupted {
                    theme.warning
                } else {
                    theme.foreground.opacity(0.85)
                })),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(typography::CARD_TITLE)
                .font_semibold()
                .text_color(theme.foreground)
                .child(agent_title),
        )
        .when_some(
            {
                let m = res_str(tc, "model");
                (!m.is_empty() && m != "selected").then_some(m)
            },
            |row, model| {
                let short = if model.chars().count() > 24 {
                    format!("{}…", model.chars().take(23).collect::<String>())
                } else {
                    model.to_owned()
                };
                row.child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded(px(5.))
                        .bg(theme.muted)
                        .text_size(px(11.))
                        .text_color(theme.muted_foreground)
                        .child(short),
                )
            },
        );

    let subagent_usage = resolve_subagent_usage(tc, &callbacks.subagent_usage);
    let mut header_right = h_flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap_x_1p5()
        .gap_y_1()
        .flex_shrink_0();
    if let Some(usage) = subagent_usage.as_ref() {
        header_right = header_right.child(div().mr_1().flex_shrink_0().child(render_usage_inline(
            format!("{a11y_key}:usage"),
            usage,
            false,
            false,
            cx,
        )));
    }
    let live_compaction = callbacks
        .subagent_compaction
        .get(&(tc.invocation_id.clone(), tc.call_id.clone()));
    let persisted_compaction = tc
        .result
        .as_ref()
        .and_then(|result| result.get("compaction"))
        .and_then(SubagentCompactionStatus::from_json);
    let compaction = if done {
        persisted_compaction.as_ref().or(live_compaction)
    } else {
        live_compaction.or(persisted_compaction.as_ref())
    };
    if let Some(compaction) = compaction {
        let label = compaction.label(!done);
        let color = match compaction.status.as_str() {
            "compacting" if !done => theme.primary,
            "failed" => theme.warning,
            _ => theme.muted_foreground,
        };
        header_right = header_right.child(
            a11y_label(format!("{a11y_key}:compaction"), label)
                .flex_shrink_0()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(color.opacity(0.10))
                .text_xs()
                .text_color(color),
        );
    }
    if coding && bg_status != Some("cancelling")
        && let Some(task) = tc.active_background_subagent_task_id().map(str::to_owned)
    {
        let cancel = callbacks.on_cancel_subagent.clone();
        header_right = header_right.child(
            Button::new(named_id(format!("{a11y_key}:stop"))).ghost().xsmall()
                .label("停止")
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cancel(task.clone(), cx);
                }),
        );
    }
    header_right = header_right.child(status_pill).child(
        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_0p5()
            .text_xs()
            .font_medium()
            .text_color(if is_selected {
                theme.primary
            } else {
                theme.muted_foreground
            })
            .child(if is_selected { "已打开" } else { "详情" })
            .child(Icon::new(IconName::ChevronRight).xsmall()),
    );

    let hover_bg = if is_selected {
        theme.popover
    } else {
        theme.muted.opacity(0.6)
    };

    let mut card = v_flex()
        .id(named_id(format!("{a11y_key}:summary")))
        .role(Role::Button)
        .focusable()
        .tab_stop(true)
        .aria_label(format!(
            "{agent_title} {body_preview}，{status_text}，查看详情"
        ))
        .w_full()
        .min_w_0()
        .rounded(px(12.))
        .border_1()
        .border_color(if is_selected {
            theme.primary.opacity(0.55)
        } else {
            card_border
        })
        .bg(theme.popover)
        .shadow_xs()
        .px_3p5()
        .py_3()
        .gap_2()
        .cursor_pointer()
        .focus_visible(move |s| s.border_color(ring))
        .hover(move |s| s.bg(hover_bg).border_color(hover_border))
        .on_click(move |_, _, cx| activate(cx))
        .on_key_down(move |event, _, cx| {
            if is_activation_key(event) {
                cx.stop_propagation();
                key_activate(cx);
            }
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x_2()
                .gap_y_1()
                .child(header_left)
                .child(header_right),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(typography::CARD_BODY)
                .line_height(typography::CARD_BODY_LINE_HEIGHT)
                .text_color(theme.foreground.opacity(0.88))
                .line_clamp(2)
                .child(body_preview.to_owned()),
        );

    let append_count_pills = |mut meta: gpui::Div| {
        if let Some(count) = steps_count {
            meta = meta.child(
                div()
                    .px_1p5()
                    .py_px()
                    .rounded(px(5.))
                    .bg(crate::ui::theme::subtle_pill_bg(is_dark))
                    .border_1()
                    .border_color(card_border)
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("{count} 步")),
            );
        }
        if screenshot_count > 0 {
            meta = meta.child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_px()
                    .rounded(px(5.))
                    .bg(theme.primary.opacity(if is_dark { 0.16 } else { 0.10 }))
                    .border_1()
                    .border_color(theme.primary.opacity(if is_dark { 0.30 } else { 0.22 }))
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(theme.primary)
                    .child(
                        Icon::new(IconName::Image)
                            .xsmall()
                            .text_color(theme.primary),
                    )
                    .child(format!("{screenshot_count} 张截图")),
            );
        }
        meta
    };

    if coding {
        let result = tc.result.as_ref();
        let files = result.and_then(|r| r["changed_files"].as_array());
        let last = result.and_then(|r| r["step_records"].as_array()?.last()?["action"].as_str());
        let step = if done {
            last.or_else(|| latest_step.map(String::as_str))
        } else {
            snapshot_label.as_deref().or_else(|| latest_step.map(String::as_str))
                .or_else(|| (!bg_action.is_empty()).then_some(bg_action)).or(last)
        };
        let label = match step {
            Some("queued" | "running") if done => "",
            Some("queued") => "排队中",
            Some("running") | None if !done => "正在后台运行编码子代理",
            _ => step.unwrap_or(""),
        };
        card = card.child(append_count_pills(h_flex().w_full().gap_2().text_xs()
            .text_color(theme.muted_foreground))
            .when_some(files, |el, files| el.child(format!("改动 {} 个文件", files.len())))
            .child(div().flex_1().min_w_0().truncate().child(label.to_owned())));
    } else if is_computer {
        let has_computer_meta =
            !platform_name.is_empty() || !target_app.is_empty() || !target_title.is_empty();
        if has_computer_meta || steps_count.is_some() || screenshot_count > 0 {
            let mut meta = h_flex()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .items_center()
                .gap_1p5()
                .pt_0p5()
                .text_xs()
                .text_color(theme.muted_foreground);
            if !platform_name.is_empty() {
                let label = match platform_name.to_ascii_lowercase().as_str() {
                    "windows" => "Windows",
                    "darwin" | "macos" => "macOS",
                    _ => platform_name,
                };
                meta = meta.child(
                    div()
                        .px_1p5()
                        .py_px()
                        .rounded(px(5.))
                        .bg(crate::ui::theme::subtle_pill_bg(is_dark))
                        .border_1()
                        .border_color(card_border)
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(theme.foreground.opacity(0.8))
                        .child(label.to_owned()),
                );
            }
            meta = append_count_pills(meta);
            if !target_app.is_empty() {
                meta = meta.child(
                    div()
                        .px_1p5()
                        .py_px()
                        .rounded(px(5.))
                        .bg(crate::ui::theme::subtle_pill_bg(is_dark))
                        .border_1()
                        .border_color(card_border)
                        .flex_shrink_0()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.foreground.opacity(0.85))
                        .child(target_app.to_owned()),
                );
            }
            if !target_title.is_empty() {
                meta = meta.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(target_title.to_owned()),
                );
            }
            card = card.child(meta);
        }
    } else {
        let has_page_meta =
            !browser_name.is_empty() || !page_title.is_empty() || !short_url.is_empty();
        if has_page_meta || steps_count.is_some() || screenshot_count > 0 {
            let mut meta = h_flex()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .items_center()
                .gap_1p5()
                .pt_0p5()
                .text_xs()
                .text_color(theme.muted_foreground);
            if has_page_meta {
                meta = meta.child(
                    Icon::new(IconName::ExternalLink)
                        .xsmall()
                        .flex_shrink_0()
                        .text_color(theme.muted_foreground),
                );
            }
            if !browser_name.is_empty() {
                let lower = browser_name.to_ascii_lowercase();
                let label = match lower.as_str() {
                    "edge" => "Edge",
                    "chrome" => "Chrome",
                    _ => browser_name,
                };
                meta = meta.child(
                    div()
                        .px_1p5()
                        .py_px()
                        .rounded(px(5.))
                        .bg(crate::ui::theme::subtle_pill_bg(is_dark))
                        .border_1()
                        .border_color(card_border)
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(theme.foreground.opacity(0.8))
                        .child(label.to_owned()),
                );
            }
            meta = append_count_pills(meta);
            if !page_title.is_empty() {
                meta = meta.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(page_title.to_owned()),
                );
            } else if !short_url.is_empty() {
                meta = meta.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(theme.mono_font_family.clone())
                        .child(short_url.clone()),
                );
            }
            if !page_title.is_empty() && !short_url.is_empty() {
                meta = meta.child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(200.))
                        .truncate()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground.opacity(0.8))
                        .child(short_url),
                );
            }
            card = card.child(meta);
        }
    }

    card.into_any_element()
}

fn render_semantic_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    running: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    if tc.is_subagent() {
        return render_subagent_card(a11y_key, tc, running, callbacks, cx);
    }
    if tc.name == "ask_user" {
        return render_ask_user_tool_card(tool_key, a11y_key, tc, is_open, running, callbacks, cx);
    }
    if tc.name == "await_task" {
        return render_await_task_popover(a11y_key, tc, running, callbacks, cx);
    }

    let is_err = tool_result_has_error(tc);
    if !tc.patch_files.is_empty() && !is_err && !tc.is_interrupted_result() {
        let mut stack = v_flex().w_full().min_w_0().gap_1();
        for (idx, file) in tc.patch_files.iter().enumerate() {
            stack = stack.child(render_file_diff_card(
                &format!("{tool_key}:file:{idx}"),
                &format!("{a11y_key}:file:{idx}"),
                tc,
                Some(file),
                running,
                callbacks,
                cx,
            ));
        }
        return stack.into_any_element();
    }
    if !is_open && (tc.name != "Edit" || is_err) {
        let theme = cx.theme();
        let (action, icon_name, icon_color, is_mono) = match tc.name.as_str() {
            "mcp_search" | "mcp_call" => (tool_label(tc), IconName::Wrench, theme.info, false),
            "Read" => ("读取", IconName::FileText, theme.info, true),
            "Write" => ("写入", IconName::FilePlus, theme.success, true),
            "Edit" => ("编辑", IconName::FilePen, theme.warning, true),
            "apply_patch" => ("应用补丁", IconName::FileDiff, theme.warning, true),
            "Grep" => ("搜索", IconName::Search, theme.info, true),
            "Glob" => ("查找", IconName::FolderOpen, theme.info, true),
            "shell" | "bash" | "bash_session" => ("执行", IconName::Terminal, theme.primary, true),
            "task_output" => ("读取任务输出", IconName::Terminal, theme.primary, true),
            "cancel_task" => ("停止后台任务", IconName::Square, theme.warning, true),
            "inspect_image" => ("查看图片", IconName::Image, theme.info, true),
            "load_skill" => ("加载技能", IconName::Sparkles, theme.primary, true),
            "update_todos" | "write_artifact" | "read_artifact" => (
                activity_tool_label(&tc.name),
                IconName::FileText,
                theme.info,
                false,
            ),
            other => (other, IconName::Wrench, theme.muted_foreground, true),
        };
        let raw_target = ["command", "path", "pattern", "name", "query", "url", "task"]
            .iter()
            .map(|k| arg_str(tc, k))
            .find(|v| !v.is_empty())
            .unwrap_or("");
        let target: std::borrow::Cow<'_, str> = if let Some(preview) = mcp_preview(tc) {
            preview.into()
        } else if let Some(preview) = async_tool_preview(tc) {
            preview.into()
        } else if tc.name == "update_todos" {
            todo_tool_progress(tc).into()
        } else if tc.name == "read_artifact" {
            if arg_str(tc, "type").trim() == "walkthrough" {
                "完工说明".into()
            } else {
                "实施方案".into()
            }
        } else if matches!(tc.name.as_str(), "shell" | "bash" | "bash_session") {
            clean_shell_preview(raw_target).into()
        } else if !arg_str(tc, "path").is_empty() && raw_target == arg_str(tc, "path") {
            let (filename, parent) = split_filename_dir(raw_target);
            if parent.is_empty() {
                filename.into()
            } else {
                format!("{filename} · {}", abbreviate_home(parent)).into()
            }
        } else {
            raw_target.lines().next().unwrap_or("").trim().into()
        };
        let preview: String = target.chars().take(96).collect();
        let done = tc.completed || !running;
        let status = if !tc.completed && done {
            "已停止"
        } else {
            tool_status_spoken(tc, is_err)
        };
        let is_shell = callbacks.on_open_shell.is_some() && matches!(tc.name.as_str(), "shell" | "bash" | "bash_session");
        let is_selected_shell = is_shell
            && callbacks
                .selected_shell
                .as_ref()
                .is_some_and(|(inv, call)| inv == &tc.invocation_id && call == &tc.call_id);
        let key = tool_key.to_string();
        let toggle = callbacks.on_toggle_tool.clone();
        let open_shell = callbacks.on_open_shell.clone();
        let inv_id = tc.invocation_id.clone();
        let call_id = tc.call_id.clone();
        let activate = move |cx: &mut App| {
            if is_shell && let Some(open_shell) = &open_shell {
                open_shell(inv_id.clone(), call_id.clone(), cx);
            } else {
                toggle(key.clone(), cx);
            }
        };
        let key_activate = activate.clone();
        let ring = theme.ring;
        let outcome_unknown = is_mcp_outcome_unknown(tc);
        let has_warnings = !is_err && mcp_has_warnings(tc);
        let hover = if outcome_unknown {
            theme.warning.opacity(0.14)
        } else if is_err {
            theme.danger.opacity(0.12)
        } else if is_selected_shell {
            theme.primary.opacity(0.10)
        } else {
            theme.secondary.opacity(0.75)
        };
        let mut preview_el = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_xs()
            .text_color(if outcome_unknown {
                theme.warning
            } else if is_err {
                theme.danger.opacity(0.9)
            } else {
                theme.muted_foreground
            });
        if is_mono {
            preview_el = preview_el.font_family(theme.mono_font_family.clone());
        }
        return h_flex()
            .id(named_id(format!("{a11y_key}:summary")))
            .role(Role::Button)
            .focusable()
            .tab_stop(true)
            .aria_label(format!("{action} {preview}，{status}，查看详情"))
            .aria_expanded(is_selected_shell)
            .w_full()
            .min_w_0()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(if is_selected_shell {
                theme.primary.opacity(0.45)
            } else {
                theme.transparent
            })
            .bg(if outcome_unknown {
                theme.warning.opacity(0.08)
            } else if is_err {
                theme.danger.opacity(0.06)
            } else if is_selected_shell {
                theme.primary.opacity(0.06)
            } else {
                theme.transparent
            })
            .focus_visible(move |s| s.border_color(ring))
            .hover(move |s| s.bg(hover))
            .cursor_pointer()
            .on_click(move |_, _, cx| activate(cx))
            .on_key_down(move |event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    key_activate(cx);
                }
            })
            .when(!is_shell, |el| {
                el.child(
                    Icon::new(IconName::ChevronRight)
                        .xsmall()
                        .text_color(theme.muted_foreground),
                )
            })
            .child(Icon::new(icon_name).xsmall().text_color(if outcome_unknown {
                theme.warning
            } else if is_err {
                theme.danger
            } else {
                icon_color
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .font_medium()
                    .text_color(theme.foreground)
                    .child(action.to_owned()),
            )
            .child(preview_el.child(preview))
            .child(if done && !tc.completed {
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(theme.muted)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(status)
                    .into_any_element()
            } else if outcome_unknown {
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(theme.warning.opacity(0.16))
                    .text_xs()
                    .text_color(theme.warning)
                    .child(Icon::new(IconName::TriangleAlert).xsmall())
                    .child("结果未知")
                    .into_any_element()
            } else if is_err {
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(theme.danger.opacity(0.14))
                    .text_xs()
                    .text_color(theme.danger)
                    .child(Icon::new(IconName::CircleAlert).xsmall())
                    .child("失败")
                    .into_any_element()
            } else if has_warnings {
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(theme.warning.opacity(0.14))
                    .text_xs()
                    .text_color(theme.warning)
                    .child(Icon::new(IconName::TriangleAlert).xsmall())
                    .child("部分告警")
                    .into_any_element()
            } else {
                render_tool_status_badge(tc, false, running, cx)
            })
            .when(is_shell, |el| {
                el.child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_0p5()
                        .text_xs()
                        .font_medium()
                        .text_color(if is_selected_shell {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        })
                        .child(if is_selected_shell { "已打开" } else { "详情" })
                        .child(Icon::new(IconName::ChevronRight).xsmall()),
                )
            })
            .into_any_element();
    }
    match tc.name.as_str() {
        "Edit" => render_file_diff_card(tool_key, a11y_key, tc, None, running, callbacks, cx),
        "Write" => render_write_tool_card(tool_key, a11y_key, tc, is_open, running, callbacks, cx),
        "Read" => render_read_tool_card(tool_key, a11y_key, tc, is_open, running, callbacks, cx),
        "Grep" | "Glob" => {
            render_search_tool_card(tool_key, a11y_key, tc, is_open, running, callbacks, cx)
        }
        "shell" | "bash" | "bash_session" => {
            render_shell_tool_card(tool_key, a11y_key, tc, running, callbacks, cx)
        }
        "task_output" => {
            render_task_output_tool_card(tool_key, a11y_key, tc, running, callbacks, cx)
        }
        _ => render_generic_tool_card(tool_key, a11y_key, tc, is_open, running, callbacks, cx),
    }
}

fn render_tool_status_badge(
    tc: &ToolCallItem,
    is_error: bool,
    running: bool,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    if let Some(id) = tc.background_task_id() {
        let label = tool_status_spoken(tc, false);
        let short_id = id.get(..6).unwrap_or(id);
        let is_running = matches!(label, "后台运行" | "排队中" | "已提交后台");
        let (bg, fg) = match label {
            "已完成" => (theme.success.opacity(0.14), theme.success),
            "失败" => (theme.danger.opacity(0.14), theme.danger),
            "正在停止" | "已超时" | "部分完成" | "已中断，结果未知" => {
                (theme.warning.opacity(0.15), theme.warning)
            }
            "已取消" => (theme.muted, theme.muted_foreground),
            _ => (theme.primary.opacity(0.12), theme.primary),
        };
        let mut pill = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_px()
            .rounded_full()
            .bg(bg)
            .text_xs()
            .font_medium()
            .text_color(fg);
        if is_running {
            pill = pill.child(Spinner::new().xsmall().color(fg));
        } else if label == "已完成" {
            pill = pill.child(Icon::new(IconName::CircleCheck).xsmall());
        } else if label == "失败" {
            pill = pill.child(Icon::new(IconName::CircleAlert).xsmall());
        }
        return pill
            .child(label)
            .child(
                div()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(fg.opacity(0.85))
                    .child(format!("#{short_id}")),
            )
            .into_any_element();
    }
    if !tc.completed && running {
        return h_flex()
            .items_center()
            .gap_1()
            .text_xs()
            .text_color(theme.primary)
            .child(Spinner::new().xsmall().color(theme.primary))
            .child("运行中")
            .into_any_element();
    }
    if tc.is_interrupted_result() || !tc.completed {
        return h_flex()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_px()
            .rounded_full()
            .bg(theme.warning.opacity(0.14))
            .text_xs()
            .text_color(theme.warning)
            .child("已停止")
            .into_any_element();
    }
    if is_mcp_outcome_unknown(tc) {
        return h_flex()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_px()
            .rounded_full()
            .bg(theme.warning.opacity(0.16))
            .text_xs()
            .text_color(theme.warning)
            .child(Icon::new(IconName::TriangleAlert).xsmall())
            .child("结果未知")
            .into_any_element();
    }
    if is_error {
        return Icon::new(IconName::CircleAlert)
            .xsmall()
            .text_color(theme.danger)
            .into_any_element();
    }
    if mcp_has_warnings(tc) {
        return h_flex()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_px()
            .rounded_full()
            .bg(theme.warning.opacity(0.14))
            .text_xs()
            .text_color(theme.warning)
            .child(Icon::new(IconName::TriangleAlert).xsmall())
            .child("部分告警")
            .into_any_element();
    }
    Icon::new(IconName::CircleCheck)
        .xsmall()
        .text_color(theme.success)
        .into_any_element()
}

fn tool_result_has_error(tc: &ToolCallItem) -> bool {
    if tc.is_interrupted_result() {
        return false;
    }
    let Some(res) = &tc.result else {
        return false;
    };
    if res.get("error").is_some() {
        return true;
    }
    if let Some(code) = res.get("exit_code").and_then(|v| v.as_i64())
        && code != 0
    {
        return true;
    }
    res.get("timed_out").and_then(|v| v.as_bool()) == Some(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellStderrTone {
    Neutral,
    Warning,
    Danger,
}

fn shell_stderr_tone(tc: &ToolCallItem) -> ShellStderrTone {
    if tc.is_interrupted_result() {
        return ShellStderrTone::Neutral;
    }
    let Some(res) = &tc.result else {
        return ShellStderrTone::Neutral;
    };
    if res.get("timed_out").and_then(|v| v.as_bool()) == Some(true) {
        return ShellStderrTone::Warning;
    }
    if res.get("error").is_some() {
        return ShellStderrTone::Danger;
    }
    if let Some(code) = res.get("exit_code").and_then(|v| v.as_i64())
        && code != 0
    {
        return ShellStderrTone::Danger;
    }
    ShellStderrTone::Neutral
}

fn arg_str<'a>(tc: &'a ToolCallItem, key: &str) -> &'a str {
    tc.args
        .as_ref()
        .and_then(|a| a.get(key))
        .and_then(|v| v.as_str())
        .unwrap_or("")
}

fn res_str<'a>(tc: &'a ToolCallItem, key: &str) -> &'a str {
    tc.result
        .as_ref()
        .and_then(|r| r.get(key))
        .and_then(|v| v.as_str())
        .unwrap_or("")
}

pub(super) fn file_op_style(op: FileOp, cx: &App) -> (&'static str, IconName, gpui::Hsla) {
    let theme = cx.theme();
    match op {
        FileOp::Edit => ("编辑", IconName::FilePen, theme.warning),
        FileOp::Write => ("新建", IconName::FilePlus, theme.success),
        FileOp::Delete => ("删除", IconName::Trash, theme.danger),
        FileOp::Move => ("移动", IconName::ArrowRight, theme.info),
    }
}

fn render_file_diff_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    patch: Option<&PatchFile>,
    running: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let is_open = callbacks.expanded_tools.contains(tool_key);
    let limit = if is_open { usize::MAX } else { 12 };
    let (op, path, display_path) = match patch {
        Some(file) => match file.move_to.as_deref() {
            Some(to) => (file.op, to, format!("{} → {to}", file.path)),
            None => (file.op, file.path.as_str(), file.path.clone()),
        },
        None => {
            let path = arg_str(tc, "path");
            let display = if path.is_empty() { "file" } else { path };
            (FileOp::Edit, path, display.to_string())
        }
    };
    let (action, icon, color) = file_op_style(op, cx);
    let patch_lines;
    let full_diff;
    let (diff_lines, total, added, removed) = if let Some(file) = patch {
        let body = &arg_str(tc, "patch")[file.body.clone()];
        patch_lines = patch_diff_lines(body, limit);
        (&patch_lines, file.rows, file.added, file.removed)
    } else {
        let build =
            || InlineDiff::build(arg_str(tc, "old_string"), arg_str(tc, "new_string"), limit);
        let diff = if is_open {
            full_diff = build();
            &full_diff
        } else {
            tc.edit_preview.get_or_init(|| Box::new(build())).as_ref()
        };
        (&diff.lines, diff.total, diff.added, diff.removed)
    };
    let is_err = tool_result_has_error(tc);
    let status_word = tool_status_spoken(tc, is_err);
    let card_summary = if op == FileOp::Delete {
        format!("删除 {display_path}，{status_word}")
    } else {
        format!("{action} {display_path}，新增 {added} 行，删除 {removed} 行，{status_word}")
    };
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

    let mut header_left = h_flex()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w_0()
        .child(
            Icon::new(if is_open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .xsmall()
            .text_color(theme.muted_foreground),
        )
        .child(Icon::new(icon).xsmall().text_color(color))
        .child(div().text_xs().font_semibold().child(action))
        .child(
            div()
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .text_color(theme.foreground)
                .truncate()
                .child(display_path.clone()),
        );

    if added > 0 {
        header_left = header_left.child(
            div()
                .px_1p5()
                .py_px()
                .rounded_sm()
                .bg(theme.success.opacity(0.15))
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(theme.success)
                .child(format!("+{added}")),
        );
    }
    if removed > 0 {
        header_left = header_left.child(
            div()
                .px_1p5()
                .py_px()
                .rounded_sm()
                .bg(theme.danger.opacity(0.15))
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(theme.danger)
                .child(format!("-{removed}")),
        );
    }

    let mut header_right = h_flex()
        .items_center()
        .gap_1p5()
        .child(render_tool_status_badge(tc, is_err, running, cx));

    if !path.is_empty() {
        let inspect_path = path.to_string();
        let on_inspect = callbacks.on_inspect_file.clone();
        header_right = header_right.child(
            Button::new(named_id(SharedString::from(format!("inspect:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.diff"))
                .accessibility_label(format!("在检视器中查看 {display_path} 的 Diff"))
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::FileDiff).xsmall())
                .label("Diff")
                .on_click(move |_, _, cx| on_inspect(inspect_path.clone(), cx)),
        );
    }

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .overflow_hidden()
        .child(
            h_flex()
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.secondary.opacity(0.45))
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.75)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
                .child(header_left)
                .child(header_right),
        );

    if !diff_lines.is_empty() {
        card = card.child(
            div()
                .border_t_1()
                .border_color(theme.border.opacity(0.7))
                .py_1()
                .child(render_diff_lines(
                    SharedString::from(format!("diff:{a11y_key}")),
                    diff_lines,
                    total,
                    added,
                    removed,
                    cx,
                )),
        );
    } else if is_open && patch.is_some() {
        card = card.child(
            div()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(if op == FileOp::Delete {
                    "整文件删除，补丁不包含原文。"
                } else {
                    "空文件"
                }),
        );
    }

    if is_err && let Some(res) = &tc.result {
        let err_msg = extract_error_message(res);
        card = card.child(
            div()
                .id(named_id(format!("err:{a11y_key}")))
                .role(Role::Alert)
                .aria_label(err_msg.clone())
                .px_3()
                .py_1p5()
                .border_t_1()
                .border_color(theme.border.opacity(0.7))
                .bg(theme.danger.opacity(0.08))
                .text_xs()
                .text_color(theme.danger)
                .child(selectable_text(
                    named_id(format!("err:{a11y_key}:sel")),
                    err_msg,
                )),
        );
    }

    card.into_any_element()
}

fn render_write_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    running: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let path = arg_str(tc, "path");
    let display_path = if path.is_empty() { "file" } else { path };
    let content = arg_str(tc, "content");
    let line_count = content.lines().count();
    let bytes = tc
        .result
        .as_ref()
        .and_then(|r| r.get("bytes_written"))
        .and_then(|v| v.as_u64())
        .unwrap_or(content.len() as u64);
    let is_err = tool_result_has_error(tc);
    let status_word = tool_status_spoken(tc, is_err);
    let card_summary =
        format!("写入 {display_path}，共 {line_count} 行，{bytes} 字节，{status_word}");
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

    let mut header_right = h_flex()
        .items_center()
        .gap_1p5()
        .child(
            div()
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .text_color(theme.success)
                .child(format!("+{line_count} 行 · {bytes} B")),
        )
        .child(render_tool_status_badge(tc, is_err, running, cx));

    if !path.is_empty() {
        let inspect_path = path.to_string();
        let on_inspect = callbacks.on_inspect_file.clone();
        header_right = header_right.child(
            Button::new(named_id(SharedString::from(format!("inspect:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.diff"))
                .accessibility_label(format!("在检视器中查看 {display_path} 的 Diff"))
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::FileDiff).xsmall())
                .label("Diff")
                .on_click(move |_, _, cx| on_inspect(inspect_path.clone(), cx)),
        );
    }

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .overflow_hidden()
        .child(
            h_flex()
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.secondary.opacity(0.45))
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.75)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            Icon::new(IconName::FilePlus)
                                .xsmall()
                                .text_color(theme.success),
                        )
                        .child(div().text_xs().font_semibold().child("写入"))
                        .child(
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .truncate()
                                .child(display_path.to_string()),
                        ),
                )
                .child(header_right),
        );

    if is_open && !content.is_empty() {
        let preview = truncate_text(content, 4000);
        card = card.child(
            div()
                .id(named_id(SharedString::from(format!("wbody:{a11y_key}"))))
                .role(Role::Code)
                .aria_label(format!("写入 {display_path} 的文件内容"))
                .aria_value(preview.clone())
                .w_full()
                .overflow_x_scroll()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(theme.border.opacity(0.7))
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .line_height(px(18.))
                .text_color(theme.foreground)
                .child(selectable_text(
                    named_id(format!("wbody:{a11y_key}:sel")),
                    preview,
                )),
        );
    }

    card.into_any_element()
}

fn read_tool_text(tc: &ToolCallItem) -> String {
    let content = res_str(tc, "content");
    if !content.is_empty() {
        truncate_text(content, 4000)
    } else if let Some(res) = &tc.result {
        truncate_text(&serde_json::to_string_pretty(res).unwrap_or_default(), 2000)
    } else {
        "等待读取结果…".into()
    }
}

fn render_read_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    running: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let path = arg_str(tc, "path");
    let line_offset = tc
        .args
        .as_ref()
        .and_then(|a| a.get("line_offset"))
        .and_then(|v| v.as_i64());
    let line_count = tc
        .result
        .as_ref()
        .and_then(|r| r.get("line_count"))
        .and_then(|v| v.as_i64());
    let total_lines = tc
        .result
        .as_ref()
        .and_then(|r| r.get("total_lines"))
        .and_then(|v| v.as_i64());

    let range_meta = match (line_offset, line_count, total_lines) {
        (Some(start), Some(cnt), Some(tot)) if start > 0 => {
            format!("L{}–L{} / {} 行", start, start + cnt - 1, tot)
        }
        (_, Some(cnt), Some(tot)) => format!("{cnt} / {tot} 行"),
        _ => String::new(),
    };

    let is_err = tool_result_has_error(tc);
    let status_word = tool_status_spoken(tc, is_err);
    let card_summary = if range_meta.is_empty() {
        format!("读取 {path}，{status_word}")
    } else {
        format!("读取 {path}，{range_meta}，{status_word}")
    };
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(theme.border.opacity(0.8))
        .bg(theme.secondary.opacity(0.28))
        .overflow_hidden()
        .child(
            h_flex()
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1()
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.6)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            Icon::new(IconName::FileText)
                                .xsmall()
                                .text_color(theme.info),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("读取"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.foreground)
                                .truncate()
                                .child(path.to_string()),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(range_meta),
                        )
                        .child(render_tool_status_badge(tc, is_err, running, cx)),
                ),
        );

    if is_open {
        let shown = read_tool_text(tc);
        card = card.child(
            div()
                .id(named_id(SharedString::from(format!("rbody:{a11y_key}"))))
                .role(Role::Code)
                .aria_label(format!("读取 {path} 的文件内容"))
                .aria_value(shown.clone())
                .w_full()
                .overflow_x_scroll()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(theme.border.opacity(0.7))
                .bg(theme.sidebar)
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .line_height(px(18.))
                .text_color(theme.foreground)
                .child(selectable_text(
                    named_id(format!("rbody:{a11y_key}:sel")),
                    shown,
                )),
        );
    }

    card.into_any_element()
}

fn render_search_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    running: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let is_glob = tc.name == "Glob";
    let pattern = arg_str(tc, "pattern");
    let path = arg_str(tc, "path");
    let is_err = tool_result_has_error(tc);
    let status_word = tool_status_spoken(tc, is_err);
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

    let count_meta = if is_glob {
        tc.result
            .as_ref()
            .and_then(|r| r.get("total_found"))
            .and_then(|v| v.as_i64())
            .map(|n| format!("{n} 个文件"))
            .unwrap_or_default()
    } else {
        let nf = tc
            .result
            .as_ref()
            .and_then(|r| r.get("num_files"))
            .and_then(|v| v.as_i64());
        let nm = tc
            .result
            .as_ref()
            .and_then(|r| r.get("num_matches"))
            .and_then(|v| v.as_i64());
        match (nf, nm) {
            (Some(f), Some(m)) if m > 0 => format!("{f} 文件 · {m} 匹配"),
            (Some(f), _) => format!("{f} 文件"),
            _ => String::new(),
        }
    };

    let verb = if is_glob { "查找" } else { "搜索" };
    let card_summary = {
        let mut s = format!("{verb} {pattern}");
        if !path.is_empty() {
            s.push_str(&format!("，路径 {path}"));
        }
        if !count_meta.is_empty() {
            s.push_str(&format!("，{count_meta}"));
        }
        s.push_str(&format!("，{status_word}"));
        s
    };

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(theme.border.opacity(0.8))
        .bg(theme.secondary.opacity(0.28))
        .overflow_hidden()
        .child(
            h_flex()
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1()
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.6)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            Icon::new(if is_glob {
                                IconName::FolderOpen
                            } else {
                                IconName::Search
                            })
                            .xsmall()
                            .text_color(theme.info),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(verb),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py_px()
                                .rounded_sm()
                                .bg(theme.secondary)
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .truncate()
                                .child(pattern.to_string()),
                        )
                        .child(if path.is_empty() {
                            div()
                        } else {
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(format!("in {path}"))
                        }),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(count_meta),
                        )
                        .child(render_tool_status_badge(tc, is_err, running, cx)),
                ),
        );

    if is_open {
        let body_text = if is_glob {
            tc.result
                .as_ref()
                .and_then(|r| r.get("files"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        } else {
            res_str(tc, "content").to_string()
        };
        let shown = if body_text.trim().is_empty() {
            "（无匹配结果）".to_string()
        } else {
            truncate_text(&body_text, 3500)
        };
        card = card.child(
            div()
                .id(named_id(SharedString::from(format!("sbody:{a11y_key}"))))
                .role(Role::Code)
                .aria_label(format!("{verb}结果"))
                .aria_value(shown.clone())
                .w_full()
                .overflow_x_scroll()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(theme.border.opacity(0.7))
                .bg(theme.sidebar)
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .line_height(px(18.))
                .text_color(theme.foreground)
                .child(selectable_text(
                    named_id(format!("sbody:{a11y_key}:sel")),
                    shown,
                )),
        );
    }

    card.into_any_element()
}

fn render_shell_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    running: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let cmd = arg_str(tc, "command");
    let cwd = arg_str(tc, "working_directory");
    let background = tc.background_task_id().is_some();
    let stdout = res_str(tc, if background { "stdout_tail" } else { "stdout" });
    let stderr = res_str(tc, if background { "stderr_tail" } else { "stderr" });
    let exit_code = tc
        .result
        .as_ref()
        .and_then(|r| r.get("exit_code"))
        .and_then(|v| v.as_i64());
    let timed_out = tc
        .result
        .as_ref()
        .and_then(|r| r.get("timed_out"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let is_err = tool_result_has_error(tc);

    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();
    let cmd_for_copy = SharedString::new(cmd);

    let exit_spoken = if !tc.completed && running {
        "运行中".to_string()
    } else if !tc.completed || tc.is_interrupted_result() {
        "已停止".to_string()
    } else if timed_out {
        "执行超时".to_string()
    } else if let Some(code) = exit_code {
        format!("退出码 {code}")
    } else {
        tool_status_spoken(tc, is_err).to_string()
    };

    let exit_pill = if !tc.completed && running {
        h_flex()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.primary.opacity(0.15))
            .text_xs()
            .text_color(theme.primary)
            .child(Spinner::new().xsmall().color(theme.primary))
            .child("运行中")
            .into_any_element()
    } else if tc.is_interrupted_result() {
        render_tool_status_badge(tc, is_err, running, cx)
    } else if timed_out {
        div()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.warning.opacity(0.18))
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .text_color(theme.warning)
            .child("timeout")
            .into_any_element()
    } else if let Some(code) = exit_code {
        let ok = code == 0;
        div()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(if ok {
                theme.success.opacity(0.15)
            } else {
                theme.danger.opacity(0.16)
            })
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .text_color(if ok { theme.success } else { theme.danger })
            .child(format!("exit {code}"))
            .into_any_element()
    } else {
        render_tool_status_badge(tc, is_err, running, cx)
    };

    let card_summary = format!("终端命令 {cmd}，{exit_spoken}");

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .overflow_hidden()
        .child(
            h_flex()
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(true)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.secondary.opacity(0.55))
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.8)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(IconName::ChevronDown)
                                .xsmall()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            Icon::new(IconName::Terminal)
                                .xsmall()
                                .text_color(theme.primary),
                        )
                        .child(div().text_xs().font_medium().child("终端命令")),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(exit_pill)
                        .when_some(callbacks.on_open_shell.clone(), |row, open_shell| {
                            let inv = tc.invocation_id.clone();
                            let call = tc.call_id.clone();
                            row.child(Button::new(named_id(format!("open-shell-wb:{a11y_key}")))
                                .ghost()
                                .xsmall()
                                .tooltip("在右侧边栏打开终端命令详情")
                                .label("侧栏查看")
                                .icon(Icon::new(IconName::ChevronRight).xsmall())
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    open_shell(inv.clone(), call.clone(), cx);
                                }))
                        })
                        .when_some(
                            callbacks.on_stage_terminal.clone().filter(|_| {
                                tc.completed && !tc.is_interrupted_result() && !cmd.is_empty()
                            }),
                            |row, cb| {
                                row.child(super::terminal::stage_button(
                                    a11y_key,
                                    cb,
                                    super::terminal::Stage::Tool(
                                        tc.invocation_id.clone(),
                                        tc.call_id.clone(),
                                        cmd_for_copy.clone(),
                                    ),
                                ))
                            },
                        )
                        .child(
                            copy_button(
                                format!("cp-cmd:{a11y_key}"),
                                cmd_for_copy,
                                "复制终端命令",
                                None,
                                cx,
                            )
                            .accessibility_id(format!("tuka.tool.{a11y_key}.copy-cmd")),
                        ),
                ),
        );

    if !cmd.is_empty() {
        let command = div()
            .id(named_id(format!("cmd:{a11y_key}")))
            .role(Role::Code)
            .aria_label("终端命令")
            .aria_value(cmd.to_string())
            .w_full()
            .max_h(px(260.))
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .line_height(px(19.))
            .child(selectable_text(
                named_id(format!("cmd:{a11y_key}:sel")),
                cmd.to_string(),
            ));
        card = card.child(command);
    }
    if !cwd.is_empty() {
        card = card.child(
            div()
                .px_3()
                .pb_2()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(selectable_text(
                    named_id(format!("cwd:{a11y_key}:sel")),
                    format!("工作目录　{}", abbreviate_home(cwd)),
                )),
        );
    }

    if tc.completed && (!background || !stdout.is_empty() || !stderr.is_empty()) {
        let output_key = format!("{tool_key}:full-output");
        let full = callbacks.expanded_tools.contains(&output_key);
        let toggle_output = callbacks.on_toggle_tool.clone();
        let limit = 4500;
        let outputs = [("标准输出", stdout), ("标准错误", stderr)];
        let truncated = outputs.iter().any(|(_, text)| text.chars().count() > limit);
        let all_output = [stdout, stderr]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if !all_output.is_empty() {
            let clean_output = strip_ansi(&all_output);
            let mut actions = h_flex().px_3().gap_2().justify_end().child(copy_button(
                format!("copy-output:{a11y_key}"),
                clean_output,
                "复制输出",
                Some("复制输出"),
                cx,
            ));
            if truncated {
                actions = actions.child(
                    Button::new(named_id(format!("show-output:{a11y_key}")))
                        .ghost()
                        .xsmall()
                        .label(if full { "收起输出" } else { "展开全部" })
                        .on_click(move |_, _, cx| toggle_output(output_key.clone(), cx)),
                );
            }
            card = card.child(actions);
        }
        let mut output = v_flex()
            .id(named_id(format!("shell-output:{a11y_key}")))
            .w_full()
            .max_h(px(300.))
            .px_3()
            .py_2()
            .gap_2()
            .restrict_scroll_to_axis()
            .border_t_1()
            .border_color(theme.border.opacity(0.6));
        let is_dark = theme.mode.is_dark();
        let stderr_color = match shell_stderr_tone(tc) {
            ShellStderrTone::Danger => theme.danger,
            ShellStderrTone::Warning => theme.warning,
            ShellStderrTone::Neutral => theme.muted_foreground,
        };
        for (index, (label, text)) in outputs
            .into_iter()
            .enumerate()
            .filter(|(_, (_, text))| !text.trim().is_empty())
        {
            let visible = if full {
                text.to_owned()
            } else {
                truncate_text(text, limit)
            };
            let label_color = if index == 1 {
                stderr_color
            } else {
                theme.foreground
            };
            // When stderr contains ANSI SGR colors (e.g. rustc/cargo/git), keep the
            // section label semantic while rendering the body on default foreground so
            // ANSI colors stay faithful rather than tinting plain code lines red.
            let body_color = if index == 1 && !has_ansi(&visible) {
                stderr_color
            } else {
                theme.foreground
            };
            output = output.child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(label_color)
                            .child(label),
                    )
                    .child(
                        div()
                            .text_xs()
                            .line_height(px(18.))
                            .font_family(theme.mono_font_family.clone())
                            .text_color(body_color)
                            .child(selectable_ansi_text(
                                named_id(format!("shell-output:{a11y_key}:{index}")),
                                &visible,
                                is_dark,
                                body_color,
                                theme.sidebar,
                            )),
                    ),
            );
        }
        if stdout.trim().is_empty() && stderr.trim().is_empty() {
            card = card.child(
                a11y_label_with(
                    named_id(format!("empty-out:{a11y_key}")),
                    "命令已执行，无标准输出",
                    "（命令已执行，无标准输出）",
                )
                .px_3()
                .py_1p5()
                .border_t_1()
                .border_color(theme.border.opacity(0.6))
                .text_xs()
                .text_color(theme.muted_foreground),
            );
        } else {
            card = card.child(output.overflow_y_scrollbar());
        }
    }

    card.into_any_element()
}

fn is_subagent_tool(tool: &str) -> bool {
    matches!(tool, "browser_agent" | "computer_agent" | "coding_agent")
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AwaitTaskPopoverRow {
    task_id: String,
    tool: String,
    title: String,
    summary: String,
    status: String,
    exit_code: Option<i64>,
    meta_line: String,
    can_open_tab: bool,
}

fn collect_await_task_targets(
    tc: &ToolCallItem,
    known_tasks: &HashMap<String, BackgroundTaskBrief>,
) -> Vec<(String, String)> {
    let mut tool_by_id: HashMap<&str, &str> = HashMap::new();
    if let Some(tasks) = tc
        .result
        .as_ref()
        .and_then(|r| r.get("tasks"))
        .and_then(|v| v.as_array())
    {
        for item in tasks {
            if let Some(id) = item.get("task_id").and_then(|v| v.as_str())
                && !id.is_empty()
            {
                let tool = item.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                if !tool.is_empty() {
                    tool_by_id.insert(id, tool);
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(ids) = tc
        .args
        .as_ref()
        .and_then(|a| a.get("task_ids"))
        .and_then(|v| v.as_array())
    {
        for raw in ids {
            if let Some(id) = raw.as_str().filter(|s| !s.is_empty())
                && seen.insert(id.to_string())
            {
                let tool = tool_by_id
                    .get(id)
                    .copied()
                    .or_else(|| known_tasks.get(id).map(|b| b.tool.as_str()))
                    .unwrap_or("")
                    .to_string();
                out.push((id.to_string(), tool));
            }
        }
    }
    if let Some(tasks) = tc
        .result
        .as_ref()
        .and_then(|r| r.get("tasks"))
        .and_then(|v| v.as_array())
    {
        for item in tasks {
            if let Some(id) = item
                .get("task_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                && seen.insert(id.to_string())
            {
                let tool = item
                    .get("tool")
                    .and_then(|v| v.as_str())
                    .or_else(|| known_tasks.get(id).map(|b| b.tool.as_str()))
                    .unwrap_or("")
                    .to_string();
                out.push((id.to_string(), tool));
            }
        }
    }
    out
}

fn await_task_target_display(tool: &str) -> (&'static str, IconName) {
    match tool {
        "browser_agent" => ("浏览器子代理", IconName::Globe),
        "computer_agent" => ("桌面控制子代理", IconName::Laptop),
        "coding_agent" => ("编码子代理", IconName::Terminal),
        "shell" | "bash" | "bash_session" => ("后台终端", IconName::Terminal),
        _ => ("后台任务", IconName::Clock),
    }
}

fn await_task_status_display(status: &str) -> &'static str {
    match status {
        "reserved" | "queued" => "排队中",
        "running" => "后台运行",
        "cancelling" => "正在停止",
        "succeeded" => "已完成",
        "failed" => "失败",
        "timed_out" => "已超时",
        "cancelled" => "已取消",
        "partial" => "部分完成",
        "interrupted" => "已中断",
        _ => "状态未知",
    }
}

pub(crate) fn format_elapsed_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        let total_secs = ms / 1000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{mins}m {secs}s")
    }
}

fn format_compact_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn collect_await_task_popover_rows(
    tc: &ToolCallItem,
    running: bool,
    known_tasks: &HashMap<String, BackgroundTaskBrief>,
) -> Vec<AwaitTaskPopoverRow> {
    let targets = collect_await_task_targets(tc, known_tasks);
    let result_tasks: HashMap<&str, &serde_json::Value> = tc
        .result
        .as_ref()
        .and_then(|r| r.get("tasks"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item.get("task_id").and_then(|v| v.as_str())?;
                    Some((id, item))
                })
                .collect()
        })
        .unwrap_or_default();

    targets
        .into_iter()
        .map(|(task_id, tool)| {
            let short_id = task_id.get(..6).unwrap_or(&task_id);
            let (tool_label, _) = await_task_target_display(&tool);
            let row_info = result_tasks.get(task_id.as_str()).copied();
            let status = row_info
                .and_then(|v| v.get("status"))
                .and_then(|v| v.as_str())
                .unwrap_or(if !tc.completed && running {
                    "running"
                } else {
                    ""
                })
                .to_string();
            let elapsed_ms = row_info
                .and_then(|v| v.get("elapsed_ms"))
                .and_then(|v| v.as_u64());
            let exit_code = row_info
                .and_then(|v| v.get("exit_code"))
                .and_then(|v| v.as_i64());
            let stdout_bytes = row_info
                .and_then(|v| v.get("stdout_bytes"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let stderr_bytes = row_info
                .and_then(|v| v.get("stderr_bytes"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let step = row_info
                .and_then(|v| v.get("step"))
                .and_then(|v| v.as_u64())
                .or_else(|| {
                    row_info
                        .and_then(|v| v.get("result"))
                        .and_then(|r| r.get("steps"))
                        .and_then(|v| v.as_u64())
                });
            let shots = row_info
                .and_then(|v| v.get("screenshot_count"))
                .and_then(|v| v.as_u64())
                .or_else(|| {
                    row_info
                        .and_then(|v| v.get("result"))
                        .and_then(|r| r.get("screenshots"))
                        .and_then(|v| v.as_array())
                        .map(|a| a.len() as u64)
                })
                .unwrap_or(0);
            let result_summary = row_info
                .and_then(|v| {
                    v.get("action")
                        .and_then(|s| s.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| {
                            v.get("result")
                                .and_then(|r| r.get("summary"))
                                .and_then(|s| s.as_str())
                                .filter(|s| !s.trim().is_empty())
                        })
                        .or_else(|| {
                            v.get("summary")
                                .and_then(|s| s.as_str())
                                .filter(|s| !s.trim().is_empty())
                        })
                })
                .map(|s| {
                    s.lines()
                        .next()
                        .unwrap_or("")
                        .trim()
                        .chars()
                        .take(100)
                        .collect::<String>()
                })
                .unwrap_or_default();

            let brief_title = known_tasks
                .get(&task_id)
                .map(|b| b.title.trim())
                .filter(|s| !s.is_empty());
            let (title, summary) = if let Some(bt) = brief_title {
                let extra = if result_summary.is_empty() || result_summary == bt {
                    String::new()
                } else {
                    result_summary
                };
                (bt.to_string(), extra)
            } else if !result_summary.is_empty() {
                (result_summary, String::new())
            } else {
                (format!("{tool_label} #{short_id}"), String::new())
            };

            let mut meta_parts: Vec<String> = Vec::new();
            if is_subagent_tool(&tool) {
                meta_parts.push(tool_label.to_string());
            }
            meta_parts.push(format!("#{short_id}"));
            if let Some(ms) = elapsed_ms {
                meta_parts.push(format!("耗时 {}", format_elapsed_ms(ms)));
            }
            if let Some(s) = step
                && s > 0
            {
                meta_parts.push(format!("{s} 步"));
            }
            if shots > 0 {
                meta_parts.push(format!("{shots} 张截图"));
            }
            if stdout_bytes > 0 {
                meta_parts.push(format!("out {}", format_compact_bytes(stdout_bytes)));
            }
            if stderr_bytes > 0 {
                meta_parts.push(format!("err {}", format_compact_bytes(stderr_bytes)));
            }
            let meta_line = meta_parts.join(" · ");
            let can_open_tab = !is_subagent_tool(&tool);

            AwaitTaskPopoverRow {
                task_id,
                tool,
                title,
                summary,
                status,
                exit_code,
                meta_line,
                can_open_tab,
            }
        })
        .collect()
}

#[derive(IntoElement)]
struct AwaitTaskPopoverTrigger {
    id: ElementId,
    aria_label: SharedString,
    preview: String,
    status_badge: AnyElement,
    is_err: bool,
    selected: bool,
}

impl Selectable for AwaitTaskPopoverTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl RenderOnce for AwaitTaskPopoverTrigger {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let ring = theme.ring;
        let is_open = self.selected;
        let hover = if self.is_err {
            theme.danger.opacity(0.12)
        } else if is_open {
            theme.primary.opacity(0.10)
        } else {
            theme.secondary.opacity(0.75)
        };

        h_flex()
            .id(self.id)
            .role(Role::Button)
            .focusable()
            .tab_stop(true)
            .aria_label(self.aria_label)
            .aria_expanded(is_open)
            .w_full()
            .min_w_0()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(if is_open {
                theme.primary.opacity(0.45)
            } else {
                theme.transparent
            })
            .bg(if self.is_err {
                theme.danger.opacity(0.06)
            } else if is_open {
                theme.primary.opacity(0.06)
            } else {
                theme.transparent
            })
            .focus_visible(move |s| s.border_color(ring))
            .hover(move |s| s.bg(hover))
            .cursor_pointer()
            .child(Icon::new(IconName::Clock).xsmall().text_color(if self.is_err {
                theme.danger
            } else {
                theme.info
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .font_medium()
                    .text_color(theme.foreground)
                    .child("等待后台任务"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(if self.is_err {
                        theme.danger.opacity(0.9)
                    } else {
                        theme.muted_foreground
                    })
                    .child(self.preview),
            )
            .child(self.status_badge)
    }
}

fn render_await_task_popover(
    a11y_key: &str,
    tc: &ToolCallItem,
    running: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let is_err = tool_result_has_error(tc);
    let done = tc.completed || !running;
    let status = if !tc.completed && done {
        "已停止"
    } else {
        tool_status_spoken(tc, is_err)
    };
    let preview: String = async_tool_preview(tc)
        .unwrap_or_default()
        .chars()
        .take(96)
        .collect();

    let status_badge = if done && !tc.completed {
        div()
            .flex_shrink_0()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.muted)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(status)
            .into_any_element()
    } else if is_err {
        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.danger.opacity(0.14))
            .text_xs()
            .text_color(theme.danger)
            .child(Icon::new(IconName::CircleAlert).xsmall())
            .child("失败")
            .into_any_element()
    } else {
        render_tool_status_badge(tc, false, running, cx)
    };

    let trigger = AwaitTaskPopoverTrigger {
        id: named_id(format!("{a11y_key}:summary")),
        aria_label: SharedString::from(format!("等待后台任务 {preview}，{status}，查看任务浮窗")),
        preview,
        status_badge,
        is_err,
        selected: false,
    };

    let args = tc.args.as_ref();
    let wait_for_label = if args
        .and_then(|a| a.get("wait_for"))
        .and_then(|v| v.as_str())
        == Some("all")
    {
        "全部完成"
    } else {
        "任意完成"
    };
    let timeout_label = match args
        .and_then(|a| a.get("timeout_seconds"))
        .and_then(|v| v.as_u64())
    {
        Some(secs) => format!("{secs}s"),
        None => "60s".to_string(),
    };
    let timed_out = tc
        .result
        .as_ref()
        .and_then(|r| r.get("timed_out"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let error_text = tc
        .result
        .as_ref()
        .and_then(|r| r.get("error"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let rows = collect_await_task_popover_rows(tc, running, &callbacks.background_tasks);
    let open_bg = callbacks.on_open_background_task.clone();
    let pop_a11y_key = a11y_key.to_string();

    let mut trigger_style = StyleRefinement::default();
    trigger_style.size.width = Some(relative(1.).into());
    trigger_style.min_size.width = Some(px(0.).into());

    Popover::new(named_id(format!("await-popover:{a11y_key}")))
        .anchor(Anchor::BottomLeft)
        .offset(px(6.))
        .trigger_style(trigger_style)
        .appearance(true)
        .rounded(px(14.))
        .p_0()
        .w(px(360.))
        .max_w(px(420.))
        .on_open_change(|_, window, _| {
            window.refresh();
        })
        .trigger(trigger)
        .content(move |_, _, cx| {
            let theme = cx.theme();
            let ring = theme.ring;
            let hover_bg = theme.accent.opacity(0.65);

            let mut container = v_flex()
                .id(named_id(format!("await-pop-body:{pop_a11y_key}")))
                .w_full()
                .p_3()
                .gap_2()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_1()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(theme.muted_foreground)
                                .child("后台任务"),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{wait_for_label} · 超时 {timeout_label}")),
                                )
                                .when(timed_out, |el| {
                                    el.child(
                                        div()
                                            .px_1p5()
                                            .py_px()
                                            .rounded_sm()
                                            .bg(theme.warning.opacity(0.16))
                                            .text_xs()
                                            .font_medium()
                                            .text_color(theme.warning)
                                            .child("等待超时"),
                                    )
                                }),
                        ),
                );

            if let Some(err) = error_text.as_ref() {
                container = container.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .py_1p5()
                        .rounded_md()
                        .bg(theme.danger.opacity(0.08))
                        .text_xs()
                        .text_color(theme.danger)
                        .child(Icon::new(IconName::CircleAlert).xsmall())
                        .child(err.clone()),
                );
            }

            if rows.is_empty() {
                container = container.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("暂无关联后台任务"),
                );
                return container.into_any_element();
            }

            let mut list = v_flex().w_full().gap_1();
            for (idx, row) in rows.iter().enumerate() {
                let (_, tool_icon) = await_task_target_display(&row.tool);
                let short_id = row.task_id.get(..6).unwrap_or(&row.task_id);
                let (badge_bg, badge_fg) = match row.status.as_str() {
                    "succeeded" => (theme.success.opacity(0.14), theme.success),
                    "failed" => (theme.danger.opacity(0.14), theme.danger),
                    "cancelling" | "timed_out" | "partial" | "interrupted" => {
                        (theme.warning.opacity(0.15), theme.warning)
                    }
                    "cancelled" => (theme.muted, theme.muted_foreground),
                    _ => (theme.primary.opacity(0.12), theme.primary),
                };

                let header_line = h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(tool_icon).xsmall().text_color(if row.can_open_tab {
                            theme.foreground.opacity(0.75)
                        } else {
                            theme.muted_foreground
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_medium()
                            .text_color(theme.foreground)
                            .child(row.title.clone()),
                    )
                    .when(!row.status.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_px()
                                .rounded_full()
                                .bg(badge_bg)
                                .text_xs()
                                .font_medium()
                                .text_color(badge_fg)
                                .child(await_task_status_display(&row.status)),
                        )
                    })
                    .when(row.can_open_tab, |el| {
                        el.child(
                            Icon::new(IconName::ChevronRight)
                                .xsmall()
                                .text_color(theme.muted_foreground),
                        )
                    });

                let mut body = v_flex().w_full().gap_0p5().child(header_line);

                if !row.summary.is_empty() {
                    body = body.child(
                        div()
                            .w_full()
                            .pl_5()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(row.summary.clone()),
                    );
                }

                if !row.meta_line.is_empty() || row.exit_code.is_some() {
                    body = body.child(
                        h_flex()
                            .w_full()
                            .pl_5()
                            .items_center()
                            .gap_1p5()
                            .when_some(row.exit_code, |el, code| {
                                let ok = code == 0;
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(if ok {
                                            theme.success.opacity(0.14)
                                        } else {
                                            theme.danger.opacity(0.14)
                                        })
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(if ok {
                                            theme.success
                                        } else {
                                            theme.danger
                                        })
                                        .child(format!("exit {code}")),
                                )
                            })
                            .when(!row.meta_line.is_empty(), |el| {
                                el.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(row.meta_line.clone()),
                                )
                            }),
                    );
                }

                if row.can_open_tab {
                    let tid_click = row.task_id.clone();
                    let tid_key = row.task_id.clone();
                    let open_click = open_bg.clone();
                    let open_key = open_bg.clone();
                    list = list.child(
                        body.id(named_id(format!("await-pop-row:{pop_a11y_key}:{idx}")))
                            .role(Role::Button)
                            .focusable()
                            .tab_stop(true)
                            .aria_label(format!("打开后台任务 #{short_id}"))
                            .px_2()
                            .py_1p5()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(theme.transparent)
                            .focus_visible(move |s| s.border_color(ring))
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .on_click(cx.listener(move |state, _, window, cx| {
                                state.dismiss(window, cx);
                                open_click(tid_click.clone(), cx);
                            }))
                            .on_key_down(cx.listener(
                                move |state, event: &KeyDownEvent, window, cx| {
                                    if is_activation_key(event) {
                                        cx.stop_propagation();
                                        state.dismiss(window, cx);
                                        open_key(tid_key.clone(), cx);
                                    }
                                },
                            )),
                    );
                } else {
                    list = list.child(body.px_2().py_1p5().rounded(px(8.)));
                }
            }

            if rows.len() > 4 {
                container = container.child(
                    div()
                        .id(named_id(format!("await-pop-scroll:{pop_a11y_key}")))
                        .w_full()
                        .max_h(px(280.))
                        .overflow_y_scrollbar()
                        .child(list),
                );
            } else {
                container = container.child(list);
            }

            container.into_any_element()
        })
        .into_any_element()
}

fn render_task_output_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    running: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let ring = theme.ring;
    let is_err = tool_result_has_error(tc);
    let status_word = tool_status_spoken(tc, is_err);
    let task_id = arg_str(tc, "task_id");
    let short_id = task_id.get(..6).unwrap_or(task_id);
    let stream = {
        let s = arg_str(tc, "stream");
        if s.is_empty() { "stdout" } else { s }
    };
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

    let raw_text = tc
        .result
        .as_ref()
        .and_then(|r| {
            r.get("text")
                .and_then(|v| v.as_str())
                .or_else(|| r.get("result").and_then(|v| v.get("summary")).and_then(|v| v.as_str()))
        })
        .unwrap_or("");
    let byte_range = tc.result.as_ref().and_then(|r| {
        let from = r.get("from").and_then(|v| v.as_u64())?;
        let next = r.get("next").and_then(|v| v.as_u64())?;
        let total = r.get("totalBytes").and_then(|v| v.as_u64())?;
        Some(format!("{from}–{next} / {total} B"))
    });
    let card_summary = format!("读取任务输出 #{short_id} {stream}，{status_word}");

    let mut header_left = h_flex()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w_0()
        .child(
            Icon::new(IconName::ChevronDown)
                .xsmall()
                .text_color(theme.muted_foreground),
        )
        .child(
            Icon::new(IconName::Terminal)
                .xsmall()
                .text_color(theme.primary),
        )
        .child(div().text_xs().font_medium().child("读取任务输出"));
    if !short_id.is_empty() {
        header_left = header_left.child(
            div()
                .px_1p5()
                .py_px()
                .rounded_sm()
                .bg(crate::ui::theme::subtle_pill_bg(is_dark))
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(crate::ui::theme::quiet_text(is_dark))
                .child(format!("#{short_id}")),
        );
    }
    header_left = header_left.child(
        div()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.secondary)
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(stream.to_string()),
    );
    if let Some(range) = byte_range {
        header_left = header_left.child(
            div()
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(theme.muted_foreground)
                .truncate()
                .child(range),
        );
    }

    let mut header_right = h_flex()
        .items_center()
        .gap_1p5()
        .child(render_tool_status_badge(tc, is_err, running, cx));
    if !raw_text.is_empty() {
        header_right = header_right.child(copy_button(
            format!("copy-task-out:{a11y_key}"),
            strip_ansi(raw_text),
            "复制输出",
            Some("复制输出"),
            cx,
        ));
    }

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .overflow_hidden()
        .child(
            h_flex()
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(true)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.secondary.opacity(0.55))
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.8)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
                .child(header_left)
                .child(header_right),
        );

    if tc.completed {
        if is_err && let Some(res) = &tc.result {
            let err_msg = extract_error_message(res);
            card = card.child(
                div()
                    .id(named_id(format!("err:{a11y_key}")))
                    .role(Role::Alert)
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .bg(theme.danger.opacity(0.08))
                    .text_xs()
                    .text_color(theme.danger)
                    .child(selectable_text(
                        named_id(format!("err:{a11y_key}:sel")),
                        err_msg,
                    )),
            );
        } else if !raw_text.is_empty() {
            let output_key = format!("{tool_key}:full-output");
            let full = callbacks.expanded_tools.contains(&output_key);
            let limit = 4500;
            let truncated = raw_text.chars().count() > limit;
            let visible = if full {
                raw_text.to_owned()
            } else {
                truncate_text(raw_text, limit)
            };
            if truncated {
                let toggle_output = callbacks.on_toggle_tool.clone();
                card = card.child(
                    h_flex().px_3().py_1().justify_end().child(
                        Button::new(named_id(format!("show-task-out:{a11y_key}")))
                            .ghost()
                            .xsmall()
                            .label(if full { "收起输出" } else { "展开全部" })
                            .on_click(move |_, _, cx| toggle_output(output_key.clone(), cx)),
                    ),
                );
            }
            card = card.child(
                div()
                    .id(named_id(format!("task-output-body:{a11y_key}")))
                    .w_full()
                    .max_h(px(300.))
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .line_height(px(19.))
                    .text_color(theme.foreground)
                    .restrict_scroll_to_axis()
                    .overflow_y_scrollbar()
                    .child(selectable_ansi_text(
                        named_id(format!("task-output-body:{a11y_key}:sel")),
                        &visible,
                        is_dark,
                        theme.foreground,
                        theme.sidebar,
                    )),
            );
        } else if let Some(res) = &tc.result {
            let pretty = serde_json::to_string_pretty(res).unwrap_or_default();
            card = card.child(
                div()
                    .id(named_id(format!("task-output-json:{a11y_key}")))
                    .w_full()
                    .max_h(px(260.))
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(theme.muted_foreground)
                    .restrict_scroll_to_axis()
                    .overflow_y_scrollbar()
                    .child(selectable_text(
                        named_id(format!("task-output-json:{a11y_key}:sel")),
                        truncate_text(&pretty, 2500),
                    )),
            );
        }
    }

    card.into_any_element()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AnsweredAskUserItem {
    question: String,
    selected: Vec<String>,
    custom_text: String,
}

fn parse_answered_ask_user(tc: &ToolCallItem) -> Option<Vec<AnsweredAskUserItem>> {
    if tc.name != "ask_user"
        || !tc.completed
        || tool_result_has_error(tc)
        || tc.is_interrupted_result()
    {
        return None;
    }
    let result_obj = tc.result.as_ref()?.as_object()?;
    let status = result_obj
        .get("status")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let raw_answers: Vec<&serde_json::Value> = result_obj
        .get("answers")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().collect())
        .unwrap_or_default();
    if status != "answered" && !(status.is_empty() && !raw_answers.is_empty()) {
        return None;
    }

    struct NormalizedAnswer {
        question_id: String,
        question: String,
        selected: Vec<String>,
        custom_text: String,
    }

    let first_str = |obj: &serde_json::Map<String, serde_json::Value>, keys: &[&str]| -> String {
        keys.iter()
            .filter_map(|k| obj.get(*k).and_then(|v| v.as_str()))
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_string()
    };

    let normalized_answers: Vec<NormalizedAnswer> = raw_answers
        .iter()
        .filter_map(|raw| {
            let obj = raw.as_object()?;
            let selected = obj
                .get("selected")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| s.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            Some(NormalizedAnswer {
                question_id: first_str(obj, &["question_id", "questionId"]),
                question: first_str(obj, &["question"]),
                selected,
                custom_text: first_str(obj, &["custom_text", "customText"]),
            })
        })
        .collect();

    let raw_questions: Vec<&serde_json::Value> = tc
        .args
        .as_ref()
        .and_then(|a| a.get("questions"))
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().collect())
        .unwrap_or_default();

    let mut items = Vec::new();
    if !raw_questions.is_empty() {
        let mut claimed = vec![false; normalized_answers.len()];
        for (idx, q) in raw_questions.iter().enumerate() {
            let q_obj = q.as_object();
            let qid = q_obj
                .map(|o| first_str(o, &["id"]))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("q{}", idx + 1));
            let q_text = q_obj.map(|o| first_str(o, &["question"])).unwrap_or_default();

            let mut matched_idx = normalized_answers
                .iter()
                .enumerate()
                .find(|(i, a)| !claimed[*i] && a.question_id == qid)
                .map(|(i, _)| i);
            if matched_idx.is_none() && !q_text.is_empty() {
                matched_idx = normalized_answers
                    .iter()
                    .enumerate()
                    .find(|(i, a)| !claimed[*i] && a.question == q_text)
                    .map(|(i, _)| i);
            }
            if matched_idx.is_none()
                && idx < normalized_answers.len()
                && !claimed[idx]
                && normalized_answers[idx].question_id.is_empty()
            {
                matched_idx = Some(idx);
            }
            let matched = matched_idx.map(|i| {
                claimed[i] = true;
                &normalized_answers[i]
            });
            let question = if !q_text.is_empty() {
                q_text
            } else if let Some(m) = matched
                && !m.question.is_empty()
            {
                m.question.clone()
            } else {
                format!("问题 {}", idx + 1)
            };
            items.push(AnsweredAskUserItem {
                question,
                selected: matched.map(|m| m.selected.clone()).unwrap_or_default(),
                custom_text: matched.map(|m| m.custom_text.clone()).unwrap_or_default(),
            });
        }
    } else {
        for (idx, ans) in normalized_answers.into_iter().enumerate() {
            items.push(AnsweredAskUserItem {
                question: if ans.question.is_empty() {
                    format!("问题 {}", idx + 1)
                } else {
                    ans.question
                },
                selected: ans.selected,
                custom_text: ans.custom_text,
            });
        }
    }

    (!items.is_empty()).then_some(items)
}

fn render_answered_ask_user_card(
    a11y_key: &str,
    items: Vec<AnsweredAskUserItem>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let count = items.len();
    let header = h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .px_4()
        .py_2p5()
        .child(
            Icon::new(IconName::MessageCircleQuestionMark)
                .size(px(15.))
                .text_color(theme.muted_foreground),
        )
        .child(
            div()
                .text_size(typography::CHROME_LABEL)
                .font_medium()
                .text_color(theme.muted_foreground)
                .child(format!("{count} 个问题")),
        );

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(format!("问答记录，共 {count} 个问题"))
        .w_full()
        .min_w_0()
        .rounded_xl()
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .overflow_hidden()
        .child(header);

    for item in items {
        let mut row = v_flex()
            .w_full()
            .min_w_0()
            .px_4()
            .py_3()
            .gap_1p5()
            .border_t_1()
            .border_color(theme.border.opacity(0.8))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(typography::CARD_TITLE)
                    .line_height(typography::COMPACT_LINE_HEIGHT)
                    .font_semibold()
                    .text_color(theme.foreground)
                    .child(item.question),
            );

        let has_selected = !item.selected.is_empty();
        let has_custom = !item.custom_text.is_empty();
        if has_selected {
            row = row.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(typography::COMPACT_BODY)
                    .line_height(typography::COMPACT_LINE_HEIGHT)
                    .text_color(theme.foreground.opacity(0.78))
                    .child(item.selected.join(" · ")),
            );
        }
        if has_custom {
            row = row.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(typography::COMPACT_BODY)
                    .line_height(typography::COMPACT_LINE_HEIGHT)
                    .text_color(theme.foreground.opacity(0.78))
                    .child(format!("{}（手填）", item.custom_text)),
            );
        }
        if !has_selected && !has_custom {
            row = row.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(typography::CARD_BODY)
                    .text_color(theme.muted_foreground)
                    .child("未作答"),
            );
        }
        card = card.child(row);
    }

    card.into_any_element()
}

fn render_ask_user_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    running: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    if let Some(items) = parse_answered_ask_user(tc) {
        return render_answered_ask_user_card(a11y_key, items, cx);
    }
    let theme = cx.theme();
    let ring = theme.ring;
    let is_err = tool_result_has_error(tc);
    let done = tc.completed || !running;
    let result_status = res_str(tc, "status");
    let result_note = res_str(tc, "note");

    let questions: Vec<&serde_json::Value> = tc
        .args
        .as_ref()
        .and_then(|a| a.get("questions"))
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().collect())
        .unwrap_or_default();
    let answers: Vec<&serde_json::Value> = tc
        .result
        .as_ref()
        .and_then(|r| r.get("answers"))
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().collect())
        .unwrap_or_default();

    let first_question = questions
        .first()
        .and_then(|q| q.get("question"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let first_answer_summary = answers
        .first()
        .map(|a| {
            let mut parts = Vec::new();
            if let Some(sel) = a.get("selected").and_then(|v| v.as_array()) {
                for s in sel {
                    if let Some(t) = s.as_str()
                        && !t.trim().is_empty()
                    {
                        parts.push(t.trim().to_string());
                    }
                }
            }
            if let Some(custom) = a.get("custom_text").and_then(|v| v.as_str())
                && !custom.trim().is_empty()
            {
                parts.push(custom.trim().to_string());
            }
            parts.join(" · ")
        })
        .unwrap_or_default();

    let preview_raw = if questions.len() > 1 && !first_question.is_empty() {
        format!("（共 {} 题）{first_question}", questions.len())
    } else if !first_question.is_empty() {
        first_question.to_string()
    } else {
        "向用户发起确认".to_string()
    };
    let preview: String = preview_raw.chars().take(80).collect();

    let status_badge: AnyElement = if !tc.completed && !done {
        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.warning.opacity(0.16))
            .text_xs()
            .font_medium()
            .text_color(theme.warning)
            .child(Spinner::new().xsmall().color(theme.warning))
            .child("等待回复")
            .into_any_element()
    } else if !tc.completed {
        div()
            .flex_shrink_0()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.muted)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child("已停止")
            .into_any_element()
    } else if is_err {
        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.danger.opacity(0.14))
            .text_xs()
            .text_color(theme.danger)
            .child(Icon::new(IconName::CircleAlert).xsmall())
            .child("失败")
            .into_any_element()
    } else if result_status == "dismissed" {
        div()
            .flex_shrink_0()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.muted)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child("已跳过")
            .into_any_element()
    } else if result_status == "unavailable" {
        div()
            .flex_shrink_0()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.muted)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child("非交互跳过")
            .into_any_element()
    } else {
        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .text_xs()
            .text_color(theme.success)
            .child(Icon::new(IconName::CircleCheck).xsmall())
            .child("已回复")
            .into_any_element()
    };

    let pending = callbacks.pending_call_id.as_deref() == Some(tc.call_id.as_str());
    let focus_click = callbacks.on_focus_question.clone();
    let focus_key = callbacks.on_focus_question.clone();
    let key_click = tool_key.to_string();
    let key_press = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_press = callbacks.on_toggle_tool.clone();

    let mut header =
        h_flex()
            .id(named_id(format!("{a11y_key}:ask-user-toggle")))
            .role(Role::Button)
            .aria_label(format!("向你提问：{preview}"))
            .aria_expanded(is_open)
            .focusable()
            .tab_stop(true)
            .w_full()
            .min_w_0()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .cursor_pointer()
            .focus_visible(move |s| s.border_color(ring))
            .hover(|s| s.bg(theme.secondary.opacity(0.75)))
            .on_click(move |_, window, cx| {
                if pending {
                    focus_click(window, cx);
                } else {
                    cb_click(key_click.clone(), cx);
                }
            })
            .on_key_down(move |ev, window, cx| {
                if is_activation_key(ev) {
                    cx.stop_propagation();
                    if pending {
                        focus_key(window, cx);
                    } else {
                        cb_press(key_press.clone(), cx);
                    }
                }
            })
            .child(
                Icon::new(if is_open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .xsmall()
                .text_color(theme.muted_foreground),
            )
            .child(Icon::new(IconName::MessageSquare).xsmall().text_color(
                if !tc.completed && !done {
                    theme.warning
                } else {
                    theme.primary
                },
            ))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .font_medium()
                    .text_color(theme.foreground)
                    .child("向你提问"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(preview),
            );

    if !is_open && !first_answer_summary.is_empty() {
        let short_ans: String = first_answer_summary.chars().take(32).collect();
        header = header.child(
            div()
                .flex_shrink_0()
                .max_w(px(200.))
                .truncate()
                .px_1p5()
                .py_px()
                .rounded_sm()
                .bg(theme.primary.opacity(0.10))
                .text_xs()
                .text_color(theme.foreground)
                .child(short_ans),
        );
    }
    header = header.child(status_badge);

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label("向你提问记录")
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(if !tc.completed && !done {
            theme.warning.opacity(0.45)
        } else {
            theme.border.opacity(0.85)
        })
        .bg(if !tc.completed && !done {
            theme.warning.opacity(0.05)
        } else {
            theme.sidebar.opacity(0.75)
        })
        .overflow_hidden()
        .child(header);

    if is_open {
        let mut body = v_flex()
            .w_full()
            .px_3()
            .py_2p5()
            .gap_2p5()
            .border_t_1()
            .border_color(theme.border.opacity(0.7))
            .bg(theme.background.opacity(0.65));

        for (idx, q) in questions.iter().enumerate() {
            let qid = q
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| format!("q{}", idx + 1));
            let q_header = q
                .get("header")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let q_text = q
                .get("question")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();

            let matched_answer = answers
                .iter()
                .find(|a| {
                    a.get("question_id")
                        .and_then(|v| v.as_str())
                        .map(|id| id == qid)
                        .unwrap_or(false)
                })
                .or_else(|| answers.get(idx));

            let mut q_block = v_flex().w_full().gap_1();
            let mut q_title_row = h_flex().items_center().gap_1p5().flex_wrap();
            if !q_header.is_empty() {
                q_title_row = q_title_row.child(
                    div()
                        .px_1p5()
                        .py_px()
                        .rounded_sm()
                        .bg(theme.secondary)
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(q_header.to_string()),
                );
            }
            q_title_row = q_title_row.child(
                div()
                    .text_xs()
                    .font_medium()
                    .text_color(theme.foreground)
                    .child(q_text.to_string()),
            );
            q_block = q_block.child(q_title_row);

            if let Some(ans) = matched_answer {
                let mut ans_row = h_flex().items_center().gap_1p5().flex_wrap().pl_2();
                if let Some(sel) = ans.get("selected").and_then(|v| v.as_array()) {
                    for s in sel {
                        if let Some(label) = s.as_str()
                            && !label.trim().is_empty()
                        {
                            ans_row = ans_row.child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(theme.primary.opacity(0.10))
                                    .border_1()
                                    .border_color(theme.primary.opacity(0.28))
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .child(label.trim().to_string()),
                            );
                        }
                    }
                }
                if let Some(custom) = ans.get("custom_text").and_then(|v| v.as_str())
                    && !custom.trim().is_empty()
                {
                    ans_row = ans_row.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(custom.trim().to_string()),
                    );
                }
                q_block = q_block.child(ans_row);
            }
            body = body.child(q_block);
        }

        if !result_note.is_empty() && result_status != "answered" {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(result_note.to_string()),
            );
        }

        card = card.child(body);
    }

    card.into_any_element()
}

fn friendly_work_message(text: &str) -> (Option<&'static str>, &str) {
    match WorkCommand::parse(text) {
        Some(WorkCommand::Coding("")) => (Some("编码子代理"), "使用编码子代理执行"),
        Some(WorkCommand::Coding(body)) => (Some("编码子代理"), body),
        Some(WorkCommand::Plan("")) => (Some("进入 Plan 模式"), ""),
        Some(WorkCommand::Plan(body)) => (Some("Plan"), body),
        None => (None, text),
    }
}

fn todo_tool_progress(tc: &ToolCallItem) -> String {
    tc.args
        .as_ref()
        .and_then(|args| args["todos"].as_array())
        .map(|items| {
            let (done, total) = todo_progress(items);
            format!("{done}/{total}")
        })
        .unwrap_or_default()
}

fn render_generic_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    running: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let is_err = tool_result_has_error(tc);
    let status_word = tool_status_spoken(tc, is_err);
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

    let tool_name = match tc.name.as_str() {
        "update_todos" | "write_artifact" | "read_artifact" | "mcp_search" | "mcp_call"
        | "await_task" | "task_output" | "cancel_task" => tool_label(tc),
        other => other,
    }
    .to_owned();
    let todo_summary = todo_tool_progress(tc);
    let async_summary = async_tool_preview(tc);
    let summary = tc
        .args
        .as_ref()
        .and_then(|a| {
            a.get("query")
                .or_else(|| a.get("url"))
                .or_else(|| a.get("path"))
                .or_else(|| a.get("name"))
                .or_else(|| a.get("command"))
                .and_then(|v| v.as_str())
        })
        .unwrap_or("");
    let mcp = mcp_preview(tc);
    let summary = if let Some(ref preview) = mcp {
        preview.as_str()
    } else if let Some(ref preview) = async_summary {
        preview.as_str()
    } else if tc.name == "update_todos" {
        &todo_summary
    } else {
        summary
    };
    let card_summary = if summary.is_empty() {
        format!("工具 {}，{status_word}", tool_name)
    } else {
        format!(
            "工具 {}，{}，{status_word}",
            tool_name,
            summary.chars().take(80).collect::<String>()
        )
    };

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(theme.border.opacity(0.85))
        .bg(theme.secondary.opacity(0.35))
        .overflow_hidden()
        .child(
            h_flex()
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.65)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            Icon::new(IconName::Wrench)
                                .xsmall()
                                .text_color(theme.muted_foreground),
                        )
                        .child(div().text_xs().font_medium().child(tool_name))
                        .child(if summary.is_empty() {
                            div()
                        } else {
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(summary.chars().take(100).collect::<String>())
                        }),
                )
                .child(render_tool_status_badge(tc, is_err, running, cx)),
        );

    if is_open {
        if let Some(args) = &tc.args {
            let pretty = serde_json::to_string_pretty(args).unwrap_or_default();
            let args_text = format!("参数:\n{}", truncate_text(&pretty, 2000));
            card = card.child(
                div()
                    .id(named_id(format!("gargs:{a11y_key}")))
                    .role(Role::Code)
                    .aria_label("工具参数")
                    .aria_value(args_text.clone())
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .bg(theme.sidebar)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(selectable_text(
                        named_id(format!("gargs:{a11y_key}:sel")),
                        args_text,
                    )),
            );
        }
        if let Some(res) = &tc.result {
            let is_dark = theme.mode.is_dark();
            // Render text fields containing ANSI SGR sequences (or code_interpreter streams)
            // directly with ANSI colors instead of JSON-escaped `\u001b` strings.
            let ansi_fields: Vec<(&str, &str)> = res
                .as_object()
                .map(|obj| {
                    [
                        ("stdout", "标准输出"),
                        ("stderr", "标准错误"),
                        ("output", "输出"),
                        ("text", "输出"),
                    ]
                    .into_iter()
                    .filter_map(|(k, label)| {
                        let s = obj.get(k)?.as_str()?;
                        if !s.is_empty() && (has_ansi(s) || tc.name == "code_interpreter") {
                            Some((label, s))
                        } else {
                            None
                        }
                    })
                    .collect()
                })
                .unwrap_or_default();
            if !ansi_fields.is_empty() {
                let mut out_box = v_flex()
                    .id(named_id(format!("gres:{a11y_key}")))
                    .role(Role::Code)
                    .aria_label("工具结果")
                    .w_full()
                    .max_h(px(300.))
                    .px_3()
                    .py_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .bg(theme.sidebar)
                    .restrict_scroll_to_axis();
                for (idx, (label, text)) in ansi_fields.iter().enumerate() {
                    let visible = truncate_text(text, 4500);
                    out_box = out_box.child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.muted_foreground)
                                    .child(*label),
                            )
                            .child(
                                div()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .line_height(px(18.))
                                    .text_color(theme.foreground)
                                    .child(selectable_ansi_text(
                                        named_id(format!("gres:{a11y_key}:ansi:{idx}")),
                                        &visible,
                                        is_dark,
                                        theme.foreground,
                                        theme.sidebar,
                                    )),
                            ),
                    );
                }
                card = card.child(out_box.overflow_y_scrollbar());
            } else {
                let pretty = serde_json::to_string_pretty(res).unwrap_or_default();
                let res_text = format!("结果:\n{}", truncate_text(&pretty, 2500));
                card = card.child(
                    div()
                        .id(named_id(format!("gres:{a11y_key}")))
                        .role(Role::Code)
                        .aria_label("工具结果")
                        .aria_value(res_text.clone())
                        .px_3()
                        .py_2()
                        .border_t_1()
                        .border_color(theme.border.opacity(0.6))
                        .bg(theme.sidebar)
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(selectable_text(
                            named_id(format!("gres:{a11y_key}:sel")),
                            res_text,
                        )),
                );
            }
        }
    }

    card.into_any_element()
}

fn extract_error_message(res: &serde_json::Value) -> String {
    if let Some(msg) = res.get("error").and_then(|v| v.as_str()) {
        return msg.to_string();
    }
    if let Some(msg) = res
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(|v| v.as_str())
    {
        return msg.to_string();
    }
    if let Some(msg) = res.get("message").and_then(|v| v.as_str()) {
        return msg.to_string();
    }
    truncate_text(&serde_json::to_string_pretty(res).unwrap_or_default(), 600)
}

pub fn abbreviate_home(path: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let home_str = home.to_string_lossy();
        let home_trimmed = home_str.trim_end_matches(['/', '\\']);
        #[cfg(target_os = "windows")]
        let rest_opt = if path
            .to_ascii_lowercase()
            .starts_with(&home_trimmed.to_ascii_lowercase())
        {
            Some(&path[home_trimmed.len()..])
        } else {
            None
        };
        #[cfg(not(target_os = "windows"))]
        let rest_opt = path.strip_prefix(home_trimmed);

        if let Some(rest) = rest_opt {
            if rest.is_empty() {
                return "~".to_string();
            }
            if rest.starts_with('/') || rest.starts_with('\\') {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
}

/// Splits a relative or absolute file path into `(filename, parent_dir)`.
pub fn split_filename_dir(path: &str) -> (&str, &str) {
    match path.rsplit_once(['/', '\\']) {
        Some((dir, file)) if !file.is_empty() => (file, dir),
        _ => (path, ""),
    }
}

fn truncate_text(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}\n…（已截断）", &s[..end]),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_preview_recovers_early_result_without_showing_arguments() {
        let mut item = ToolCallItem {
            invocation_id: "i".into(),
            call_id: "c".into(),
            name: "mcp_call".into(),
            args: None,
            patch_files: vec![],
            background_status: None,
            edit_preview: Default::default(),
            result: Some(
                serde_json::json!({"server":"github","name":"list_issues","error_code":"outcome_unknown","error":"unknown"}),
            ),
            completed: true,
        };
        assert_eq!(
            mcp_preview(&item).unwrap(),
            "结果未知 · github · list_issues"
        );
        assert!(tool_result_has_error(&item));
        assert!(is_mcp_outcome_unknown(&item));
        assert_eq!(tool_status_spoken(&item, true), "结果未知");
        item.result = Some(serde_json::json!({"tools":[],"warnings":["docs 无法连接"]}));
        item.name = "mcp_search".into();
        assert!(mcp_has_warnings(&item));
        assert_eq!(tool_status_spoken(&item, false), "部分告警");
        item.result = None;
        assert_eq!(tool_label(&item), "查看 MCP 服务");
    }

    #[test]
    fn work_messages_format_plan_prefix_and_leave_other_text_untouched() {
        assert_eq!(
            friendly_work_message("/plan 检查接口"),
            (Some("Plan"), "检查接口")
        );
        assert_eq!(friendly_work_message("/coding"), (Some("编码子代理"), "使用编码子代理执行"));
        assert_eq!(friendly_work_message("/coding 任务"), (Some("编码子代理"), "任务"));
        assert_eq!(friendly_work_message("/codingX"), (None, "/codingX"));
        assert_eq!(activity_tool_label("coding_agent"), "编码任务");
        assert!(is_subagent_tool("coding_agent"));
        assert_eq!(friendly_work_message("/plan"), (Some("进入 Plan 模式"), ""));
        assert_eq!(
            friendly_work_message("按实施方案开始执行。"),
            (None, "按实施方案开始执行。")
        );
    }

    #[test]
    fn artifact_between_other_tools_breaks_out_of_activity_groups() {
        let vm = replay(serde_json::json!([
            {"id":"a","author":"assistant","invocationId":"i","parts":[
                {"type":"tool_call","callId":"before","name":"Read"},
                {"type":"tool_call","callId":"doc","name":"write_artifact",
                 "args":{"type":"implementation_plan","title":"Plan","content":"# Full plan"}},
                {"type":"tool_call","callId":"after","name":"update_todos"}
            ]},
            {"id":"b","author":"assistant","invocationId":"i","parts":[
                {"type":"tool_result","callId":"doc","name":"write_artifact",
                 "result":{"work_id":"w","revision":1}}
            ]}
        ]));
        let items = timeline_items(&vm.turns, false);
        assert!(
            matches!(items.as_slice(), [
            TimelineItem::Activity(before),
            TimelineItem::Artifact { key, .. },
            TimelineItem::Activity(after)
        ] if before.len() == 1 && key == "w:implementation_plan:1" && after.len() == 1),
            "{items:?}"
        );
    }

    #[test]
    fn todo_updates_stay_in_activity_and_only_latest_success_is_shown() {
        use serde_json::json;
        let mut parts = vec![json!({"type":"tool_call","name":"Read","callId":"read"})];
        for revision in 1..=4 {
            if revision == 3 {
                parts.push(json!({"type":"text","text":"checkpoint"}));
            }
            let id = format!("t{revision}");
            let status = if revision == 1 {
                "pending"
            } else {
                "completed"
            };
            parts.push(json!({"type":"tool_call","name":"update_todos","callId":id,
                "args":{"todos":[{"id":"x","status":status,"content":"Check"}]}}));
            let result = if revision == 4 {
                json!({"error":"rejected"})
            } else {
                json!({"work_id":"w","revision":revision})
            };
            parts.push(
                json!({"type":"tool_result","name":"update_todos","callId":id,"result":result}),
            );
        }
        let events = json!([{"id":"a","invocationId":"i","author":"assistant","parts":parts}]);
        let vm = replay(events.clone());
        let items = timeline_items(&vm.turns, false);
        let [
            TimelineItem::Activity(before),
            TimelineItem::AssistantBody { .. },
            TimelineItem::Activity(after),
        ] = items.as_slice()
        else {
            panic!("{items:?}");
        };
        let sources = resolve_activity_todo_sources(&vm.turns, &items);
        for index in [0, 2] {
            let mut cards = activity_todos(&vm.turns, &sources[index]);
            assert_eq!(todo_progress(cards.next().unwrap().items), (1, 1));
            assert!(cards.next().is_none());
        }
        let tail = ActivitySummary::from_segments(&vm.turns, after, false);
        assert_eq!(tail.counts, [("更新任务清单", 1)]); // failed call remains visible
        assert!(vm.work_artifacts().todos.is_some());
        assert!(
            !TodoSnapshot::from_call(&vm.turns[0].tool_calls[1])
                .unwrap()
                .finished()
        );
        let mut stream = SessionViewModel::new("stream");
        let mut event: crate::api::types::EventView =
            serde_json::from_value(events[0].clone()).unwrap();
        event.response_id = "stream-response".into();
        let (results, calls): (Vec<_>, Vec<_>) = event
            .parts
            .into_iter()
            .partition(|part| part.part_type == "tool_result");
        event.parts = calls;
        event.partial = true;
        stream.apply_event(&event);
        let partial = [TimelineItem::Activity(before.clone())];
        assert!(resolve_activity_todo_sources(&stream.turns, &partial)[0].is_empty());
        event.partial = false;
        event.id = "canonical".into();
        stream.apply_event(&event);
        for result in results {
            assert!(stream.apply_early_tool_result("i", &result.call_id, result.result));
        }
        assert_eq!(timeline_items(&stream.turns, true), items);
    }

    #[test]
    fn live_todos_follow_later_requests_without_changing_group_identity() {
        use serde_json::json;
        let mut vm = SessionViewModel::new("stream");
        let mut key = None;
        for (index, name) in ["Read", "update_todos", "shell", "update_todos", "Read"]
            .iter()
            .enumerate()
        {
            let id = format!("call{index}");
            let status = if index >= 3 { "completed" } else { "pending" };
            let event = json!({"id":id,"invocationId":"i","responseId":id,"author":"assistant",
            "usage":{"inputTokens":100,"outputTokens":10},"parts":[
                {"type":"tool_call","name":name,"callId":id,"args":{"todos":[{"id":"1","content":"检查","status":status}]}},
                {"type":"tool_result","name":name,"callId":id,"result":{"count":1,"completed":if index>=3 {1} else {0},"active":index<3}}
            ]});
            vm.apply_event(&serde_json::from_value(event).unwrap());
            let items = timeline_items(&vm.turns, true);
            let [TimelineItem::Activity(segments)] = items.as_slice() else {
                panic!("{items:?}")
            };
            assert_eq!(activity_request_slices(segments).count(), index + 1);
            let current = activity_group_key("stream", segments[0], &vm.turns[0]);
            assert_eq!(&current, key.get_or_insert(current.clone()));
            let sources = resolve_activity_todo_sources(&vm.turns, &items);
            assert_eq!(
                activity_todos(&vm.turns, &sources[0]).next().map(|t| todo_progress(t.items)),
                [None, Some((0, 1)), Some((0, 1)), Some((1, 1)), Some((1, 1))][index]
            );
        }
    }

    #[test]
    fn parallel_update_todos_applies_early_result_before_shell_finishes() {
        use serde_json::json;
        let mut vm = SessionViewModel::new("stream");
        let event = json!({"id":"call","invocationId":"inv","responseId":"call",
            "author":"assistant","usage":{"inputTokens":100,"outputTokens":10},
            "partial":false,"parts":[
                {"type":"tool_call","name":"update_todos","callId":"u1",
                 "args":{"todos":[
                    {"id":"a","content":"发布 Android APK","status":"completed"},
                    {"id":"b","content":"构建 macOS","status":"in_progress"}
                 ]}},
                {"type":"tool_call","name":"shell","callId":"s1",
                 "args":{"command":"./scripts/bundle-macos.sh"}}
            ]});
        vm.apply_event(&serde_json::from_value(event).unwrap());
        let items = timeline_items(&vm.turns, true);
        let sources = resolve_activity_todo_sources(&vm.turns, &items);
        assert!(
            activity_todos(&vm.turns, &sources[0])
                .next()
                .is_none(),
            "todo card must wait for the tool result"
        );
        assert!(vm.apply_early_tool_result(
            "inv",
            "u1",
            Some(json!({"count":2,"completed":1,"active":true}))
        ));
        let items = timeline_items(&vm.turns, true);
        let sources = resolve_activity_todo_sources(&vm.turns, &items);
        let latest = activity_todos(&vm.turns, &sources[0]).next().unwrap();
        assert_eq!(todo_progress(latest.items), (1, 2));
        assert_eq!(latest.items[1]["status"], "in_progress");
        let shell = vm.turns[0]
            .tool_calls
            .iter()
            .find(|call| call.name == "shell")
            .unwrap();
        assert!(!shell.completed, "shell sibling is still running");
    }

    #[test]
    fn todo_group_keeps_latest_snapshot_and_omits_todo_only_requests() {
        use serde_json::json;
        let todos = |id: &str, status: &str| {
            json!({"id":id,"invocationId":"i","responseId":id,"author":"assistant",
            "usage":{"inputTokens":100,"outputTokens":10,"totalTokens":110},"parts":[
                {"type":"tool_call","name":"update_todos","callId":id,
                 "args":{"todos":[{"id":"1","content":"Check","status":status}]}},
                {"type":"tool_result","name":"update_todos","callId":id,
                 "result":{"count":1,"completed":if status=="completed" {1} else {0},"active":status!="completed"}}
            ]})
        };
        let mut events = vec![
            todos("a1", "pending"),
            todos("b1", "in_progress"),
            todos("a2", "completed"),
        ];
        let vm = replay(json!(events));
        let items = timeline_items(&vm.turns, false);
        let [
            TimelineItem::Activity(segments),
            TimelineItem::ReplyUsageFooter(usage),
        ] = items.as_slice()
        else {
            panic!("{items:?}")
        };
        assert_eq!(usage.clone(), 0..3);
        let sources = resolve_activity_todo_sources(&vm.turns, &items);
        let latest = activity_todos(&vm.turns, &sources[0]).next().unwrap();
        assert_eq!(todo_progress(latest.items), (1, 1));
        assert!(
            activity_request_slices(segments)
                .all(|slice| !slice_has_visible_activity(&vm.turns, slice))
        );

        let read = |id: &str| {
            json!({"id":id,"invocationId":"i","responseId":id,"author":"assistant","parts":[
                {"type":"tool_call","name":"Read","callId":id},
                {"type":"tool_result","name":"Read","callId":id,"result":{"ok":true}}
            ]})
        };
        events.insert(0, read("r1"));
        events.push(read("r2"));
        let vm = replay(json!(events));
        let items = timeline_items(&vm.turns, false);
        let TimelineItem::Activity(segments) = &items[0] else {
            panic!("{items:?}")
        };
        let visible_slices = activity_request_slices(segments)
            .filter(|slice| slice_has_visible_activity(&vm.turns, slice))
            .map(|slice| slice[0].turn_idx)
            .collect::<Vec<_>>();
        assert_eq!(visible_slices, [0, 4]);
        let summary = ActivitySummary::from_segments(&vm.turns, segments, false);
        assert!(summary.description().starts_with("2 次模型调用"));

        let mut first = todos("old-a1", "pending");
        first["parts"][1]["result"] = json!({"work_id":"a","revision":1});
        let mut other = todos("old-b1", "in_progress");
        other["parts"][0]["args"]["new_work"] = json!(true);
        other["parts"][1]["result"] = json!({"work_id":"b","revision":1});
        let mut latest = todos("old-a2", "completed");
        latest["parts"][1]["result"] = json!({"work_id":"a","revision":2});
        let vm = replay(json!([first, other, latest]));
        let items = timeline_items(&vm.turns, false);
        let sources = resolve_activity_todo_sources(&vm.turns, &items);
        assert_eq!(
            activity_todos(&vm.turns, &sources[0])
                .map(|todo| (todo.work_id, todo_progress(todo.items)))
                .collect::<Vec<_>>(),
            [(Some("a"), (1, 1)), (Some("b"), (0, 1))]
        );
    }

    #[test]
    fn activity_todo_sources_inherit_within_reply_and_reset_on_user_message() {
        use serde_json::json;
        let update = |id: &str, status: &str, revision: u64, failed: bool| {
            json!({"id":id,"invocationId":"inv","responseId":id,"author":"assistant","parts":[
                {"type":"tool_call","name":"update_todos","callId":id,
                 "args":{"todos":[{"id":"1","content":"Check","status":status}]}},
                {"type":"tool_result","name":"update_todos","callId":id,
                 "result": if failed { json!({"error":"rejected"}) } else { json!({"work_id":"w","revision":revision}) }}
            ]})
        };
        let read = |id: &str| {
            json!({"id":id,"invocationId":"inv","author":"assistant","parts":[
                {"type":"tool_call","name":"Read","callId":id,"args":{"path":"a.rs"}},
                {"type":"tool_result","name":"Read","callId":id,"result":{"ok":true}}
            ]})
        };
        let mut failed_with_read = read("r1");
        failed_with_read["parts"] = json!([
            {"type":"tool_call","name":"update_todos","callId":"bad",
             "args":{"todos":[{"id":"1","content":"Check","status":"completed"}]}},
            {"type":"tool_result","name":"update_todos","callId":"bad","result":{"error":"rejected"}},
            {"type":"tool_call","name":"Read","callId":"r1","args":{"path":"a.rs"}},
            {"type":"tool_result","name":"Read","callId":"r1","result":{"ok":true}}
        ]);
        let vm = replay(json!([
            {"id":"u1","author":"user","parts":[{"type":"text","text":"开始"}]},
            update("t1", "pending", 1, false),
            {"id":"body1","invocationId":"inv","author":"assistant","parts":[{"type":"text","text":"继续"}]},
            failed_with_read,
            {"id":"body2","invocationId":"inv","author":"assistant","parts":[{"type":"text","text":"再继续"}]},
            update("t2", "completed", 2, false),
            {"id":"body3","invocationId":"inv","author":"assistant","parts":[{"type":"text","text":"检查"}]},
            read("r2"),
            {"id":"u2","author":"user","parts":[{"type":"text","text":"新任务"}]},
            read("r3"),
        ]));
        let items = timeline_items(&vm.turns, false);
        let sources = resolve_activity_todo_sources(&vm.turns, &items);
        let statuses = items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                matches!(item, TimelineItem::Activity(_)).then(|| {
                    sources[index]
                        .first()
                        .map(|&(turn_idx, tool_idx)| {
                            TodoSnapshot::from_call(&vm.turns[turn_idx].tool_calls[tool_idx])
                                .unwrap()
                                .items[0]["status"]
                                .as_str()
                                .unwrap()
                                .to_owned()
                        })
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(
            statuses,
            [Some("pending"), Some("pending"), Some("completed"), Some("completed"), None]
                .map(|status| status.map(str::to_owned))
        );
    }

    #[test]
    fn todo_disclosure_follows_steps_mode_until_manually_toggled() {
        let key = "todos:group:w";
        for (mode, expanded) in [
            (ConversationStepsMode::Default, false),
            (ConversationStepsMode::Verbose, true),
        ] {
            let mut overrides = HashSet::new();
            assert_eq!(todo_is_expanded(mode, &overrides, key), expanded);
            overrides.insert(key.to_owned());
            assert_eq!(todo_is_expanded(mode, &overrides, key), !expanded);
            assert_eq!(todo_is_expanded(mode, &overrides, "todos:other"), expanded);
            overrides.remove(key);
            assert_eq!(todo_is_expanded(mode, &overrides, key), expanded);
        }
    }

    #[test]
    fn hosted_tool_cache_rate_uses_estimate_per_call() {
        let hosted = UsageView {
            input_tokens: 50_000,
            cached_tokens: 8_000,
            estimated_input_tokens: 5_000,
            ..UsageView::default()
        };
        let plain = UsageView {
            input_tokens: 15_000,
            cached_tokens: 4_000,
            estimated_input_tokens: 10_000,
            ..UsageView::default()
        };
        let hosted_usage = ReplyUsage::from_usage(&hosted, true);
        assert_eq!(
            hosted_usage.cache_hit_badge(),
            Some(("100% 预估".to_string(), true))
        );
        assert_eq!(hosted_usage.reported.input_tokens, 50_000);
        assert_eq!(hosted_usage.reported.cached_tokens, 8_000);
        assert_eq!(hosted_usage.reported.estimated_input_tokens, 5_000);

        let plain_usage = ReplyUsage::from_usage(&plain, false);
        assert_eq!(
            plain_usage.cache_hit_badge(),
            Some(("27%".to_string(), false))
        );
        assert_eq!(plain_usage.reported.input_tokens, 15_000);
        assert_eq!(plain_usage.reported.cached_tokens, 4_000);
        assert_eq!(plain_usage.reported.estimated_input_tokens, 10_000);
    }

    #[test]
    fn cache_rate_skips_missing_estimates_and_labels_estimated_misses() {
        let usage = ReplyUsage::from_usage(
            &UsageView {
                input_tokens: 50_000,
                cached_tokens: 8_000,
                ..UsageView::default()
            },
            true,
        );
        assert_eq!(usage.cache_hit_badge(), Some(("16%".to_string(), false)));

        let usage = ReplyUsage::from_usage(
            &UsageView {
                input_tokens: 50_000,
                estimated_input_tokens: 5_000,
                ..UsageView::default()
            },
            true,
        );
        assert_eq!(
            usage.cache_hit_badge(),
            Some(("0% 预估".to_string(), false))
        );
    }

    #[test]
    fn usage_inline_display_shows_total_only_when_requested_and_formats_request_breakdown() {
        let hosted_call = ReplyUsage::from_usage(
            &UsageView {
                input_tokens: 50_000,
                output_tokens: 420,
                thinking_tokens: 180,
                cached_tokens: 8_000,
                total_tokens: 50_420,
                estimated_input_tokens: 5_000,
                ..UsageView::default()
            },
            true,
        );

        let top_bar = UsageInlineDisplay::from_usage(&hosted_call, true, None);
        assert_eq!(top_bar.total.as_deref(), Some("50.4k tok"));
        assert_eq!(top_bar.input, "↑ 50.0k");
        assert_eq!(top_bar.output, "↓ 420");
        assert_eq!(top_bar.thinking.as_deref(), Some("思考 180"));
        assert_eq!(top_bar.cached, "缓存 8.0k");
        assert_eq!(
            top_bar.cache_hit_badge,
            Some(("100% 预估".to_string(), true))
        );
        assert!(top_bar.aria_label.starts_with("总计 50,420 tok · "));

        let intermediate_call = UsageInlineDisplay::from_usage(&hosted_call, false, Some(2));
        assert_eq!(intermediate_call.total, None);
        assert_eq!(intermediate_call.input, "↑ 50.0k");
        assert_eq!(intermediate_call.output, "↓ 420");
        assert_eq!(intermediate_call.thinking.as_deref(), Some("思考 180"));
        assert_eq!(intermediate_call.cached, "缓存 8.0k");
        assert_eq!(
            intermediate_call.cache_hit_badge,
            Some(("100% 预估".to_string(), true))
        );
        assert!(
            intermediate_call
                .aria_label
                .starts_with("第 2 次模型调用 · ↑ 50,000")
        );
        assert!(!intermediate_call.aria_label.contains("总计"));

        let plain_reply = ReplyUsage::from_usage(
            &UsageView {
                input_tokens: 12_000,
                output_tokens: 300,
                thinking_tokens: 0,
                cached_tokens: 6_000,
                total_tokens: 12_300,
                ..UsageView::default()
            },
            false,
        );
        let footer = UsageInlineDisplay::from_usage(&plain_reply, false, None);
        assert_eq!(footer.total, None);
        assert_eq!(footer.input, "↑ 12.0k");
        assert_eq!(footer.output, "↓ 300");
        assert_eq!(footer.thinking, None);
        assert_eq!(footer.cached, "缓存 6.0k");
        assert_eq!(footer.cache_hit_badge, Some(("50%".to_string(), true)));
        assert!(!footer.aria_label.contains("总计"));
    }

    #[test]
    fn session_usage_accumulates_completed_turns_and_tracks_estimated_cache_rate() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"u1","author":"user","parts":[{"type":"text","text":"第一轮"}]},
            {"id":"a1","author":"assistant","parts":[
                {"type":"hosted_tool_status","name":"web_search","callId":"ws1","status":"completed"},
                {"type":"text","text":"搜索完成"}
            ],"usage":{"inputTokens":50000,"outputTokens":200,"thinkingTokens":100,"cachedTokens":8000,"totalTokens":50200,"estimatedInputTokens":5000}},
            {"id":"u2","author":"user","parts":[{"type":"text","text":"第二轮"}]},
            {"id":"a2","author":"assistant","parts":[
                {"type":"text","text":"最终回答"}
            ],"usage":{"inputTokens":15000,"outputTokens":300,"thinkingTokens":50,"cachedTokens":4000,"totalTokens":15300}},
            {"id":"a3","author":"assistant","partial":true,"parts":[
                {"type":"text","text":"流式中"}
            ],"usage":{"inputTokens":99999,"outputTokens":1,"totalTokens":100000}}
        ]));
        let session = ReplyUsage::for_session(&vm.turns, &HashMap::new()).unwrap();
        assert_eq!(session.effective_total_tokens(), 65_500);
        assert_eq!(session.reported.input_tokens, 65_000);
        assert_eq!(session.reported.output_tokens, 500);
        assert_eq!(session.reported.thinking_tokens, 150);
        assert_eq!(session.reported.cached_tokens, 12_000);
        // Hosted call contributes 5_000/5_000 (estimated), plain call contributes 4_000/15_000 => 9_000/20_000 = 45% (预估)
        assert_eq!(session.cache_hit_pct(), Some((45, true)));
    }

    #[test]
    fn cache_anomalies_aggregate_across_reply_and_session() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"u1","author":"user","parts":[{"type":"text","text":"查一下"}]},
            {"id":"a1","author":"assistant","parts":[
                {"type":"tool_call","callId":"c1","name":"Read","args":{"path":"a.go"}},
                {"type":"tool_result","callId":"c1","name":"Read","result":{"ok":true}}
            ],"usage":{"inputTokens":6000,"outputTokens":80,"cachedTokens":0,"totalTokens":6080,"cacheAnomalies":[
                {"code":"system_mutated","summary":"系统提示词发生变化（100B → 120B）"}
            ]}},
            {"id":"a2","author":"assistant","parts":[
                {"type":"text","text":"查完了"}
            ],"usage":{"inputTokens":6500,"outputTokens":100,"cachedTokens":5800,"totalTokens":6600}}
        ]));
        let reply_turns: Vec<DisplayTurn> = vm.turns.iter().skip(1).cloned().collect();
        let reply = ReplyUsage::for_reply(&reply_turns).unwrap();
        assert_eq!(reply.reported.cache_anomalies.len(), 1);
        assert_eq!(reply.reported.cache_anomalies[0].code, "system_mutated");
        let display = UsageInlineDisplay::from_usage(&reply, false, None);
        assert_eq!(
            display.cache_anomaly_badge.as_ref().map(|(b, _)| b.as_str()),
            Some("⚠ 缓存异常")
        );
        assert!(display.aria_label.contains("系统提示词发生变化"));

        let session = ReplyUsage::for_session(&vm.turns, &HashMap::new()).unwrap();
        assert_eq!(session.reported.cache_anomalies.len(), 1);
    }

    #[test]
    fn compatibility_notices_aggregate_across_reply_and_session() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"u1","author":"user","parts":[{"type":"text","text":"查一下"}]},
            {"id":"a1","author":"assistant","parts":[
                {"type":"tool_call","callId":"c1","name":"Read","args":{"path":"a.go"}},
                {"type":"tool_result","callId":"c1","name":"Read","result":{"ok":true}}
            ],"usage":{"compatibilityNotices":[
                {"code":"gateway_params_downgraded","summary":"上游网关拒绝部分可选参数，已自动降级并省略：缓存路由键 (prompt_cache_key)"}
            ]}},
            {"id":"a2","author":"assistant","parts":[
                {"type":"text","text":"查完了"}
            ],"usage":{"inputTokens":6500,"outputTokens":100,"cachedTokens":0,"totalTokens":6600}}
        ]));
        let reply_turns: Vec<DisplayTurn> = vm.turns.iter().skip(1).cloned().collect();
        let reply = ReplyUsage::for_reply(&reply_turns).unwrap();
        assert_eq!(reply.reported.compatibility_notices.len(), 1);
        assert_eq!(
            reply.reported.compatibility_notices[0].code,
            "gateway_params_downgraded"
        );
        let display = UsageInlineDisplay::from_usage(&reply, false, None);
        assert_eq!(
            display
                .compatibility_notice_badge
                .as_ref()
                .map(|(b, _)| b.as_str()),
            Some("⚠ 参数已降级")
        );
        assert!(display.aria_label.contains("已自动降级"));

        let session = ReplyUsage::for_session(&vm.turns, &HashMap::new()).unwrap();
        assert_eq!(session.reported.compatibility_notices.len(), 1);
    }

    #[test]
    fn subagent_compaction_parses_and_formats_status() {
        use serde_json::json;

        let completed = SubagentCompactionStatus::from_json(&json!({
            "count": 1,
            "status": "completed",
            "budgetBefore": 128_000,
            "budgetAfter": 24_000,
            "threshold": 120_000,
            "eventCount": 18
        }))
        .unwrap();
        assert_eq!(completed.threshold, 120_000);
        assert_eq!(completed.event_count, 18);
        assert_eq!(completed.label(false), "已压缩 1 次 · 128.0k→24.0k");

        let compacting =
            SubagentCompactionStatus::from_json(&json!({"status": "compacting"})).unwrap();
        assert_eq!(compacting.label(true), "压缩上下文中…");
        assert_eq!(compacting.label(false), "上下文压缩已中断");
        let failed = SubagentCompactionStatus::from_json(&json!({
            "status": "failed", "error": "summary unavailable"
        }))
        .unwrap();
        assert_eq!(failed.error.as_deref(), Some("summary unavailable"));
        assert_eq!(failed.label(false), "压缩失败");
        assert!(SubagentCompactionStatus::from_json(&json!({"status": ""})).is_none());
        assert!(SubagentCompactionStatus::from_json(&json!(null)).is_none());
    }

    #[test]
    fn background_subagent_usage_tracks_live_totals_until_terminal() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"a","invocationId":"i","author":"assistant","parts":[
                {"type":"tool_call","callId":"c","name":"browser_agent","args":{}}
            ]},
            {"id":"r","invocationId":"i","author":"assistant","parts":[
                {"type":"tool_result","callId":"c","name":"browser_agent","result":{
                    "task_id":"t","background":true,"completed":false,"usage":{"totalTokens":120}
                }}
            ]}
        ]));
        let mut tc = vm.tool_call("i", "c").unwrap().clone();
        for (tokens, expected) in [(100, 120), (250, 250)] {
            let usage =
                ReplyUsage::from_subagent_usage_json(&json!({"totalTokens":tokens})).unwrap();
            let live = HashMap::from([(("i".into(), "c".into()), usage)]);
            assert_eq!(
                resolve_subagent_usage(&tc, &live)
                    .unwrap()
                    .effective_total_tokens(),
                expected
            );
            assert_eq!(
                ReplyUsage::for_session(&vm.turns, &live)
                    .unwrap()
                    .effective_total_tokens(),
                expected
            );
        }
        tc.result = Some(json!({"status":"expired","completed":true,"task_id":"t"}));
        assert_eq!(tool_status_spoken(&tc, false), "记录已过期");
    }

    #[test]
    fn parallel_coding_subagent_usage_keeps_live_and_terminal_calls_separate() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"a","invocationId":"i","author":"assistant","parts":[
                {"type":"tool_call","callId":"c1","name":"coding_agent","args":{}},
                {"type":"tool_call","callId":"c2","name":"coding_agent","args":{}}
            ]},
            {"id":"r","invocationId":"i","author":"assistant","parts":[
                {"type":"tool_result","callId":"c1","name":"coding_agent","result":{
                    "task_id":"t1","background":true,"completed":false,"usage":{"totalTokens":10}
                }},
                {"type":"tool_result","callId":"c2","name":"coding_agent","result":{
                    "task_id":"t2","background":true,"completed":true,"status":"succeeded",
                    "usage":{"totalTokens":80}
                }}
            ]}
        ]));
        let mut live = HashMap::new();
        for (call, tokens) in [("c1", 40), ("c2", 60)] {
            let usage =
                ReplyUsage::from_subagent_usage_json(&json!({"totalTokens":tokens})).unwrap();
            live.insert(("i".into(), call.into()), usage);
        }
        for (call, expected) in [("c1", 40), ("c2", 80)] {
            let usage = resolve_subagent_usage(vm.tool_call("i", call).unwrap(), &live).unwrap();
            assert_eq!(usage.effective_total_tokens(), expected);
        }
        let total = ReplyUsage::for_session(&vm.turns, &live).unwrap();
        assert_eq!(total.effective_total_tokens(), 120);
    }

    #[test]
    fn session_usage_includes_persisted_and_live_subagent_usage_without_double_counting() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"u1","author":"user","parts":[{"type":"text","text":"操作桌面并查网页"}]},
            {"id":"a1","invocationId":"inv1","author":"assistant","parts":[
                {"type":"tool_call","callId":"c1","name":"computer_agent","args":{"task":"查窗口"}},
                {"type":"tool_call","callId":"c2","name":"browser_agent","args":{"task":"查网页"}}
            ],"usage":{"inputTokens":10000,"outputTokens":200,"cachedTokens":8000,"totalTokens":10200}},
            {"id":"r1","invocationId":"inv1","author":"assistant","parts":[
                {"type":"tool_result","callId":"c1","name":"computer_agent","result":{
                    "steps":3,
                    "usage":{
                        "inputTokens":40000,
                        "outputTokens":500,
                        "thinkingTokens":120,
                        "cachedTokens":30000,
                        "totalTokens":40500,
                        "cacheHitInputTokens":40000,
                        "cacheHitCachedTokens":30000,
                        "cacheHitEstimated":false
                    }
                }}
            ]}
        ]));

        let mut live = HashMap::new();
        // c1 already has persisted usage; stale live entry must NOT be double counted.
        live.insert(
            ("inv1".to_string(), "c1".to_string()),
            ReplyUsage::from_subagent_usage_json(&json!({
                "inputTokens": 99999,
                "outputTokens": 1,
                "totalTokens": 100000
            }))
            .unwrap(),
        );
        // c2 is still running, so live usage with hosted-tool estimate should be included.
        live.insert(
            ("inv1".to_string(), "c2".to_string()),
            ReplyUsage::from_subagent_usage_json(&json!({
                "inputTokens": 50000,
                "outputTokens": 300,
                "thinkingTokens": 80,
                "cachedTokens": 8000,
                "totalTokens": 50300,
                "cacheHitInputTokens": 5000,
                "cacheHitCachedTokens": 5000,
                "cacheHitEstimated": true
            }))
            .unwrap(),
        );

        let session = ReplyUsage::for_session(&vm.turns, &live).unwrap();
        assert_eq!(session.effective_total_tokens(), 101_000);
        assert_eq!(session.reported.input_tokens, 100_000);
        assert_eq!(session.reported.output_tokens, 1_000);
        assert_eq!(session.reported.thinking_tokens, 200);
        assert_eq!(session.reported.cached_tokens, 46_000);
        // (8_000 + 30_000 + 5_000) / (10_000 + 40_000 + 5_000) = 43_000 / 55_000 = 78% (预估)
        assert_eq!(session.cache_hit_pct(), Some((78, true)));
    }

    fn replay(events: serde_json::Value) -> SessionViewModel {
        let events = serde_json::from_value::<Vec<crate::api::types::EventView>>(events).unwrap();
        SessionViewModel::from_replay(
            "activity-test".into(),
            String::new(),
            String::new(),
            String::new(),
            false,
            &events,
        )
    }

    #[test]
    fn apply_patch_replay_indexes_each_file_and_keeps_hunk_order() {
        use crate::ui::markdown_view::DiffLineKind::{Added, Context, Hunk, Removed};
        use serde_json::json;
        let patch = "*** Begin Patch\n*** Update File: 旧.rs\n*** Move to: 新.rs\n\
                     @@ fn f()\n keep\n-\told\n+\tnew\n@@\n--- old\n+++ new\n*** End of File\n\
                     *** Add File: notes.txt\n+first\n+\n*** Delete File: gone.txt\n*** End Patch"
            .replace('\n', "\r\n");
        let vm = replay(json!([
            {"id":"a","author":"assistant","invocationId":"run","parts":[
                {"type":"tool_call","callId":"p","name":"apply_patch","args":{"patch":patch}}
            ]},
            {"id":"r","invocationId":"run","parts":[
                {"type":"tool_result","callId":"p","result":{"changes":[
                    {"action":"move","path":"旧.rs","move_to":"新.rs"},
                    {"action":"add","path":"notes.txt"},
                    {"action":"delete","path":"gone.txt"}
                ]}}
            ]}
        ]));
        let tc = &vm.turns[0].tool_calls[0];
        assert!(tc.completed && !tool_result_has_error(tc));
        let files = &tc.patch_files;
        assert_eq!(files.len(), 3);
        let moved = &files[0];
        assert_eq!(moved.op, FileOp::Move);
        assert_eq!(moved.path, "旧.rs");
        assert_eq!(moved.move_to.as_deref(), Some("新.rs"));
        assert_eq!((moved.rows, moved.added, moved.removed), (7, 2, 2));
        let body = &arg_str(tc, "patch")[moved.body.clone()];
        let lines = patch_diff_lines(body, usize::MAX);
        assert_eq!(
            lines.iter().map(|l| l.kind).collect::<Vec<_>>(),
            [Hunk, Context, Removed, Added, Hunk, Removed, Added]
        );
        assert_eq!(lines[3].text, "+     new");
        assert_eq!(patch_diff_lines(body, 3), lines[..3]);
        assert_eq!((files[1].op, files[1].added), (FileOp::Write, 2));
        assert_eq!((files[2].op, files[2].rows), (FileOp::Delete, 0));
        let touched = vm.touched_files();
        assert_eq!(touched.len(), 3);
        assert_eq!(touched[0].path, "新.rs");
        assert_eq!(touched[1].op, FileOp::Write);
        assert_eq!(touched[2].op, FileOp::Delete);
    }

    #[test]
    fn apply_patch_partial_failure_only_counts_confirmed_changes() {
        use serde_json::json;
        let patch =
            "*** Begin Patch\n*** Update File: a\n-old\n+new\n*** Delete File: b\n*** End Patch";
        let vm = replay(json!([
            {"id":"a","author":"assistant","invocationId":"run","parts":[
                {"type":"tool_call","callId":"w","name":"Write","args":{"path":"a"}},
                {"type":"tool_call","callId":"p","name":"apply_patch","args":{"patch":patch}}
            ]},
            {"id":"r","invocationId":"run","parts":[
                {"type":"tool_result","callId":"p","result":{
                    "changes":[{"action":"update","path":"a"}],"error":"Failed to delete b"
                }}
            ]}
        ]));
        let tc = &vm.turns[0].tool_calls[1];
        assert!(tool_result_has_error(tc));
        assert_eq!(tc.patch_files.len(), 2);
        let touched = vm.touched_files();
        assert_eq!(touched.len(), 1);
        assert_eq!(touched[0].path, "a");
        assert_eq!((touched[0].op, touched[0].count), (FileOp::Edit, 2));
        assert!(PatchFile::parse("*** Begin Patch\n*** Add File: a\n+partial").is_empty());
    }

    fn seg(turn_idx: usize, seg_idx: usize) -> ActivitySegmentRef {
        ActivitySegmentRef { turn_idx, seg_idx }
    }

    fn body(
        turn_idx: usize,
        seg_idx: usize,
        is_last_text_in_turn: bool,
        attach_error: bool,
        attach_usage: bool,
    ) -> TimelineItem {
        TimelineItem::AssistantBody {
            turn_idx,
            seg_idx,
            is_last_text_in_turn,
            attach_error,
            attach_usage,
        }
    }

    #[test]
    fn collapses_screenshot_sized_tool_chain_across_model_turns() {
        use serde_json::json;
        let mut events = vec![
            json!({"id":"user", "author":"user", "parts":[{"type":"text","text":"检查配置"}]} ),
        ];
        for idx in 0..10 {
            events.push(json!({"id":format!("call-{idx}"), "invocationId":"run", "author":"assistant", "parts":[
                {"type":"thinking","text":"检查下一项"},
                {"type":"tool_call","callId":format!("c{idx}"),"name":if idx < 6 {"inspect_image"} else {"shell"}}
            ]}));
            events.push(
                json!({"id":format!("result-{idx}"),"invocationId":"run","parts":[
                    {"type":"tool_result","callId":format!("c{idx}"),"result":{"ok":true}}
                ]}),
            );
        }
        events.push(
            json!({"id":"answer","author":"assistant","parts":[{"type":"text","text":"检查完成"}]}),
        );
        let vm = replay(json!(events));
        let expected_segments: Vec<ActivitySegmentRef> = (1..11)
            .flat_map(|turn_idx| [seg(turn_idx, 0), seg(turn_idx, 1)])
            .collect();
        let items = timeline_items(&vm.turns, false);
        assert_eq!(
            items,
            vec![
                TimelineItem::UserTurn(0),
                TimelineItem::Activity(expected_segments.clone()),
                body(11, 0, true, false, false),
            ]
        );
        assert_eq!(timeline_assistant_headers(&items), vec![false, true, false]);
        let summary = ActivitySummary::from_segments(&vm.turns, &expected_segments, false);
        assert_eq!(
            summary.description(),
            "10 次模型调用 · 查看图片 6 次 · 4 条命令"
        );
        assert_eq!(summary.stopped, 0);
        assert!(summary.active.is_none());
    }

    #[test]
    fn keeps_prose_errors_and_user_messages_in_order() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"a","author":"assistant","parts":[{"type":"thinking","text":"分析"}]},
            {"id":"b","author":"assistant","parts":[{"type":"thinking","text":"思考"},{"type":"text","text":"进展说明"}]},
            {"id":"c","author":"assistant","parts":[{"type":"hosted_tool_status","name":"web_search","callId":"c","status":"failed"}],"error":{"code":"offline","message":"连接失败"}},
            {"id":"u","author":"user","parts":[{"type":"text","text":"继续"}]},
            {"id":"d","author":"assistant","parts":[{"type":"thinking","text":"继续检查"}]}
        ]));
        let items = timeline_items(&vm.turns, false);
        assert_eq!(
            items,
            vec![
                TimelineItem::Thinking(vec![seg(0, 0), seg(1, 0)]),
                body(1, 1, true, false, false),
                TimelineItem::Activity(vec![seg(2, 0)]),
                TimelineItem::AssistantError {
                    turn_idx: 2,
                    attach_usage: false,
                },
                TimelineItem::UserTurn(3),
                TimelineItem::Thinking(vec![seg(4, 0)]),
            ]
        );
        assert_eq!(
            timeline_assistant_headers(&items),
            vec![true, false, false, false, false, true]
        );
    }

    #[test]
    fn keeps_prose_before_post_text_tool_calls_like_ask_user() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"u","author":"user","parts":[{"type":"text","text":"用 ask user 问我一个问题"}]},
            {"id":"a1","invocationId":"run","author":"assistant","parts":[
                {"type":"thinking","text":"先确认提问方向"},
                {"type":"text","text":"我来用提问确认你想看什么。"},
                {"type":"tool_call","callId":"ask1","name":"ask_user","args":{"questions":[{"question":"你希望我接下来问你哪一类问题？"}]}}
            ]},
            {"id":"r1","invocationId":"run","parts":[
                {"type":"tool_result","callId":"ask1","result":{"status":"answered"}}
            ]},
            {"id":"a2","invocationId":"run","author":"assistant","parts":[
                {"type":"thinking","text":"整理用户回答并回复"},
                {"type":"text","text":"ask_user 已正常返回。"}
            ],"usage":{"totalTokens":41200}}
        ]));
        let items = timeline_items(&vm.turns, false);
        assert_eq!(
            items,
            vec![
                TimelineItem::UserTurn(0),
                TimelineItem::Thinking(vec![seg(1, 0)]),
                body(1, 1, true, false, false),
                TimelineItem::Activity(vec![seg(1, 2), seg(2, 0)]),
                body(2, 1, true, false, true),
                TimelineItem::ReplyUsageFooter(1..3),
            ]
        );
        // Header appears once at the top of the assistant response (on Turn 1's thinking),
        // never below the activity block.
        assert_eq!(
            timeline_assistant_headers(&items),
            vec![false, true, false, false, false, false]
        );
        let segments = [seg(1, 2), seg(2, 0)];
        let summary = ActivitySummary::from_segments(&vm.turns, &segments, false);
        assert_eq!(summary.description(), "2 次模型调用 · 询问用户 1 次");
    }

    #[test]
    fn keeps_interleaved_tool_calls_ahead_of_following_prose_in_same_response() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"u","author":"user","parts":[{"type":"text","text":"分步执行"}]},
            {"id":"a1","invocationId":"run","author":"assistant","parts":[
                {"type":"thinking","text":"先核对官方来源。"},
                {"type":"text","text":"接下来读取原文。"},
                {"type":"tool_call","callId":"call-1","name":"ask_user","args":{"questions":[{"question":"确认继续？"}]}},
                {"type":"thinking","text":"继续分析。"},
                {"type":"text","text":"然后汇总。"}
            ],"usage":{"totalTokens":900}}
        ]));
        let items = timeline_items(&vm.turns, false);
        assert_eq!(
            items,
            vec![
                TimelineItem::UserTurn(0),
                TimelineItem::Thinking(vec![seg(1, 0)]),
                body(1, 1, false, false, false),
                TimelineItem::Activity(vec![seg(1, 2), seg(1, 3)]),
                body(1, 4, true, false, true),
                TimelineItem::ReplyUsageFooter(1..2),
            ]
        );
        assert_eq!(
            timeline_assistant_headers(&items),
            vec![false, true, false, false, false, false]
        );
        let segments = [seg(1, 2), seg(1, 3)];
        let summary = ActivitySummary::from_segments(&vm.turns, &segments, false);
        assert_eq!(summary.description(), "1 次模型调用 · 询问用户 1 次");
        assert!(activity_slice_usage(&vm.turns, &[seg(1, 0)]).is_none());
        assert!(activity_slice_usage(&vm.turns, &segments).is_none());
    }

    #[test]
    fn merges_post_text_tool_calls_with_following_tool_turns_and_places_trailing_usage_last() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"u","author":"user","parts":[{"type":"text","text":"检查文件"}]},
            {"id":"a1","invocationId":"run","author":"assistant","parts":[
                {"type":"text","text":"我先读取配置。"},
                {"type":"tool_call","callId":"c1","name":"Read"}
            ],"usage":{"totalTokens":20}},
            {"id":"a2","invocationId":"run","author":"assistant","parts":[
                {"type":"tool_call","callId":"c2","name":"Edit"}
            ],"usage":{"totalTokens":30}}
        ]));
        let items = timeline_items(&vm.turns, false);
        assert_eq!(
            items,
            vec![
                TimelineItem::UserTurn(0),
                body(1, 0, true, false, false),
                TimelineItem::Activity(vec![seg(1, 1), seg(2, 0)]),
                TimelineItem::ReplyUsageFooter(1..3),
            ]
        );
        assert_eq!(
            timeline_assistant_headers(&items),
            vec![false, true, false, false]
        );

        let single_turn_vm = replay(json!([
            {"id":"u","author":"user","parts":[{"type":"text","text":"提问"}]},
            {"id":"a1","invocationId":"run","author":"assistant","parts":[
                {"type":"text","text":"我来问你一个问题。"},
                {"type":"tool_call","callId":"ask1","name":"ask_user"}
            ],"usage":{"totalTokens":55}}
        ]));
        let single_items = timeline_items(&single_turn_vm.turns, false);
        assert_eq!(
            single_items,
            vec![
                TimelineItem::UserTurn(0),
                body(1, 0, true, false, false),
                TimelineItem::Activity(vec![seg(1, 1)]),
                TimelineItem::ReplyUsageFooter(1..2),
            ]
        );
        assert_ne!(
            activity_group_key(
                &single_turn_vm.session_id,
                seg(1, 0),
                &single_turn_vm.turns[1]
            ),
            activity_group_key(
                &single_turn_vm.session_id,
                seg(1, 1),
                &single_turn_vm.turns[1]
            )
        );
    }

    #[test]
    fn retains_usage_footer_for_activity_only_response() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"a","author":"assistant","parts":[{"type":"thinking","text":"检查"}],"usage":{"totalTokens":42}},
            {"id":"b","author":"assistant","parts":[{"type":"tool_call","name":"Read","callId":"c"}]}
        ]));
        let items = timeline_items(&vm.turns, false);
        assert_eq!(
            items,
            vec![
                TimelineItem::Activity(vec![seg(0, 0), seg(1, 0)]),
                TimelineItem::ReplyUsageFooter(0..2)
            ]
        );
        assert_eq!(timeline_assistant_headers(&items), vec![true, false]);
    }

    #[test]
    fn execution_card_has_five_requests_while_the_finished_reply_has_six() {
        use serde_json::json;
        let mut events =
            vec![json!({"id":"u","author":"user","parts":[{"type":"text","text":"检查配置"}]})];
        for n in 1..=5 {
            let mut parts = Vec::new();
            if [1, 4, 5].contains(&n) {
                parts.push(json!({"type":"thinking","text":"检查下一项"}));
            }
            if n == 1 {
                parts.push(json!({"type":"text","text":"我先检查配置。"}));
            }
            parts.push(json!({"type":"tool_call","callId":format!("c{n}"),"name":"shell"}));
            events.push(json!({
                "id":format!("a{n}"),"responseId":format!("request{n}"),
                "invocationId":"run","author":"assistant","parts":parts,
                "usage":{"inputTokens":n*100,"outputTokens":10,"totalTokens":n*100+10}
            }));
            events.push(json!({"id":format!("r{n}"),"invocationId":"run","parts":[{
                "type":"tool_result","callId":format!("c{n}"),"result":{"exit_code":if n == 4 {1} else {0}}
            }]}));
        }
        let mut vm = replay(json!(events));
        let segments = vec![
            seg(1, 2),
            seg(2, 0),
            seg(3, 0),
            seg(4, 0),
            seg(4, 1),
            seg(5, 0),
            seg(5, 1),
        ];
        let running_items = vec![
            TimelineItem::UserTurn(0),
            TimelineItem::Thinking(vec![seg(1, 0)]),
            body(1, 1, true, false, false),
            TimelineItem::Activity(segments.clone()),
        ];
        assert_eq!(timeline_items(&vm.turns, true), running_items);
        let summary = ActivitySummary::from_segments(&vm.turns, &segments, true);
        assert_eq!(summary.description(), "5 次模型调用 · 5 条命令");
        assert_eq!(summary.stopped, 0);
        assert!(activity_slice_usage(&vm.turns, &[seg(1, 0)]).is_none());
        let card_totals = |turns: &[DisplayTurn]| {
            activity_request_slices(&segments)
                .filter_map(|slice| {
                    activity_slice_usage(turns, slice).and_then(ReplyUsage::for_request)
                })
                .map(|usage| usage.reported.total_tokens)
                .collect::<Vec<_>>()
        };
        assert_eq!(card_totals(&vm.turns), [110, 210, 310, 410, 510]);

        let answer = |partial| {
            serde_json::from_value(json!({
                "id":"a6","responseId":"request6","invocationId":"run","author":"assistant",
                "partial":partial,"parts":[{"type":"text","text":"检查完成。"}],
                "usage":{"inputTokens":600,"outputTokens":20,"totalTokens":620,"estimatedInputTokens":590}
            }))
            .unwrap()
        };
        vm.apply_event(&answer(true));
        let mut expected = running_items;
        expected.push(body(6, 0, true, false, false));
        assert_eq!(timeline_items(&vm.turns, true), expected);
        assert_eq!(card_totals(&vm.turns), [110, 210, 310, 410, 510]);
        assert_eq!(
            ReplyUsage::for_reply(&vm.turns[1..])
                .unwrap()
                .reported
                .total_tokens,
            510
        );

        vm.apply_event(&answer(false));
        *expected.last_mut().unwrap() = body(6, 0, true, false, true);
        assert_eq!(timeline_items(&vm.turns, true), expected);
        expected.push(TimelineItem::ReplyUsageFooter(1..7));
        assert_eq!(timeline_items(&vm.turns, false), expected);
        assert_eq!(model_request_numbers(&vm.turns), [0, 1, 2, 3, 4, 5, 6]);
        let usage = ReplyUsage::for_reply(&vm.turns[1..]).unwrap();
        assert_eq!(usage.reported.total_tokens, 620);
        let details = usage_details(&usage);
        assert!(details.contains("↑ 600 · ↓ 20"));
        assert!(!details.contains("预计输入"));
    }

    #[test]
    fn keeps_completed_prose_usage_during_next_stream_and_keeps_prior_reply_totals() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"u1","author":"user","parts":[{"type":"text","text":"第一轮"}]},
            {"id":"a1","parts":[{"type":"text","text":"完成了。"}],"usage":{"totalTokens":100}},
            {"id":"u2","author":"user","parts":[{"type":"text","text":"第二轮"}]},
            {"id":"a2","parts":[{"type":"text","text":"新的进展。"}],"usage":{"totalTokens":200}},
            {"id":"a3","responseId":"r3","partial":true,"parts":[{"type":"thinking","text":"继续"}]}
        ]));
        assert_eq!(
            timeline_items(&vm.turns, true),
            vec![
                TimelineItem::UserTurn(0),
                body(1, 0, true, false, true),
                TimelineItem::ReplyUsageFooter(1..2),
                TimelineItem::UserTurn(2),
                body(3, 0, true, false, true),
                TimelineItem::Thinking(vec![seg(4, 0)]),
            ]
        );
        assert_eq!(model_request_numbers(&vm.turns), [0, 1, 0, 1, 2]);
    }

    #[test]
    fn retains_usage_only_events_and_does_not_count_unrelated_errors_as_requests() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"a","author":"assistant","usage":{"totalTokens":70,"estimatedInputTokens":62}},
            {"id":"b","author":"assistant","parts":[{"type":"text","text":"好了。"}]},
            {"id":"err","author":"system","error":{"code":"offline","message":"连接失败"}}
        ]));
        assert_eq!(
            timeline_items(&vm.turns, false),
            vec![
                TimelineItem::RequestUsage(0),
                body(1, 0, true, false, false),
                TimelineItem::AssistantError {
                    turn_idx: 2,
                    attach_usage: false
                },
                TimelineItem::ReplyUsageFooter(0..3),
            ]
        );
        assert_eq!(model_request_numbers(&vm.turns), [1, 2, 0]);
        let usage = ReplyUsage::for_reply(&vm.turns).unwrap();
        assert_eq!(usage.reported.total_tokens, 70);
        assert_eq!(usage.reported.estimated_input_tokens, 62);
    }

    #[test]
    fn distinguishes_failure_cancellation_and_pending_work() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"a","invocationId":"run","parts":[
                {"type":"tool_call","name":"shell","callId":"failed"},
                {"type":"tool_call","name":"shell","callId":"cancelled"},
                {"type":"tool_call","name":"inspect_image","callId":"pending"},
                {"type":"tool_call","name":"ask_user","callId":"question"},
                {"type":"tool_call","name":"browser_agent","callId":"browser"},
                {"type":"tool_call","name":"computer_agent","callId":"computer"},
                {"type":"tool_call","name":"shell","callId":"timeout"}
            ]},
            {"id":"r","invocationId":"run","parts":[
                {"type":"tool_result","callId":"failed","result":{"exit_code":1}},
                {"type":"tool_result","callId":"cancelled","result":{"error_code":"cancelled","error":"aborted: stopped"}},
                {"type":"tool_result","callId":"computer","result":{"error":"operation failed"}},
                {"type":"tool_result","callId":"timeout","result":{"timed_out":true}}
            ]}
        ]));
        let calls = &vm.turns[0].tool_calls;
        assert!(!activity_tool_visible_when_collapsed(&calls[0]));
        assert!(!activity_tool_visible_when_collapsed(&calls[1]));
        assert!(!activity_tool_visible_when_collapsed(&calls[2]));
        assert!(activity_tool_visible_when_collapsed(&calls[3]));
        assert!(activity_tool_visible_when_collapsed(&calls[4]));
        assert!(!activity_tool_visible_when_collapsed(&calls[5]));
        assert!(!activity_tool_visible_when_collapsed(&calls[6]));
        assert!(tool_result_has_error(&calls[0]));
        assert!(!tool_result_has_error(&calls[1]));
        assert!(!tool_result_has_error(&calls[2]));
        assert!(!tool_result_has_error(&calls[3]));
        assert!(!tool_result_has_error(&calls[4]));
        assert!(tool_result_has_error(&calls[5]));
        assert!(tool_result_has_error(&calls[6]));
        let active = ActivitySummary::from_segments(&vm.turns, &[seg(0, 0)], true);
        assert_eq!(active.stopped, 1);
        assert_eq!(active.live_line().unwrap().verb, "等待确认");
        assert_eq!(
            active.active.map(ActivityStep::title).as_deref(),
            Some("等待你的回复")
        );
        let stopped = ActivitySummary::from_segments(&vm.turns, &[seg(0, 0)], false);
        assert_eq!(stopped.stopped, 4);
        assert!(stopped.active.is_none());
    }

    #[test]
    fn parses_answered_ask_user_items_and_ignores_non_answered_states() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"a","invocationId":"run","parts":[
                {"type":"tool_call","name":"ask_user","callId":"answered","args":{"questions":[
                    {"id":"q1","question":"第一题"},
                    {"id":"q2","question":"第二题"},
                    {"id":"q3","question":"第三题"}
                ]}},
                {"type":"tool_call","name":"ask_user","callId":"dismissed","args":{"questions":[{"id":"q1","question":"跳过？"}]}},
                {"type":"tool_call","name":"ask_user","callId":"pending","args":{"questions":[{"id":"q1","question":"等待？"}]}}
            ]},
            {"id":"r","invocationId":"run","parts":[
                {"type":"tool_result","callId":"answered","result":{
                    "status":"answered",
                    "answers":[
                        {"question_id":"q1","custom_text":"自定义说明"},
                        {"questionId":"q3","selected":["方案 A","方案 B"]}
                    ]
                }},
                {"type":"tool_result","callId":"dismissed","result":{"status":"dismissed","note":"用户跳过"}}
            ]}
        ]));
        let calls = &vm.turns[0].tool_calls;
        let items = parse_answered_ask_user(&calls[0]).expect("answered ask_user should parse");
        assert_eq!(
            items,
            vec![
                AnsweredAskUserItem {
                    question: "第一题".into(),
                    selected: vec![],
                    custom_text: "自定义说明".into(),
                },
                AnsweredAskUserItem {
                    question: "第二题".into(),
                    selected: vec![],
                    custom_text: String::new(),
                },
                AnsweredAskUserItem {
                    question: "第三题".into(),
                    selected: vec!["方案 A".into(), "方案 B".into()],
                    custom_text: String::new(),
                },
            ]
        );
        assert!(parse_answered_ask_user(&calls[1]).is_none());
        assert!(parse_answered_ask_user(&calls[2]).is_none());
    }

    #[test]
    fn streaming_completion_preserves_group_identity_and_updates_counts() {
        use serde_json::json;
        let mut vm = replay(json!([
            {"id":"chunk","responseId":"response","invocationId":"run","partial":true,"parts":[{"type":"thinking","text":"分析"}]}
        ]));
        let key = activity_group_key(&vm.session_id, seg(0, 0), &vm.turns[0]);
        assert_eq!(
            timeline_items(&vm.turns, false),
            vec![TimelineItem::Thinking(vec![seg(0, 0)])]
        );
        assert_eq!(
            ActivitySummary::from_segments(&vm.turns, &[seg(0, 0)], true)
                .active
                .map(ActivityStep::title)
                .as_deref(),
            Some("正在思考")
        );
        let event = serde_json::from_value(json!({
            "id":"canonical","responseId":"response","invocationId":"run","parts":[
                {"type":"thinking","text":"完整分析"},
                {"type":"tool_call","name":"inspect_image","callId":"image"}
            ]
        }))
        .unwrap();
        vm.apply_event(&event);
        assert_eq!(
            key,
            activity_group_key(&vm.session_id, seg(0, 0), &vm.turns[0])
        );
        assert_eq!(
            timeline_items(&vm.turns, false),
            vec![TimelineItem::Activity(vec![seg(0, 0), seg(0, 1)])]
        );
        assert_eq!(
            ActivitySummary::from_segments(&vm.turns, &[seg(0, 0), seg(0, 1)], true)
                .active
                .map(ActivityStep::title)
                .as_deref(),
            Some("正在查看图片")
        );
        assert_ne!(
            key,
            activity_group_key("other-session", seg(0, 0), &vm.turns[0])
        );
    }

    #[test]
    fn formats_compact_tokens_readably() {
        assert_eq!(format_compact_tokens(615), "615");
        assert_eq!(format_compact_tokens(15293), "15.3k");
        assert_eq!(format_compact_tokens(144745), "144.7k");
        assert_eq!(format_compact_tokens(3950208), "3.95M");
    }

    #[test]
    fn formats_exact_tokens_with_separators() {
        assert_eq!(format_exact_tokens(0), "0");
        assert_eq!(format_exact_tokens(590), "590");
        assert_eq!(format_exact_tokens(2518), "2,518");
        assert_eq!(format_exact_tokens(910699), "910,699");
        assert_eq!(format_exact_tokens(1_000_000), "1,000,000");
        assert_eq!(format_exact_tokens(-12345), "-12,345");
    }

    #[test]
    fn cleans_windows_utf8_shell_boilerplate_in_preview() {
        let raw = "$ErrorActionPreference='Stop';$env:PYTHONUTF8=1;[Console]::OutputEncoding=[Text.UTF8Encoding]::new(); git status";
        assert_eq!(clean_shell_preview(raw), "git status");
    }

    #[test]
    fn activity_segments_running_distinguishes_tail_turn_and_historical_turns() {
        // Turns: [0: user1, 1: old assistant tool, 2: user2, 3: tail tool+prose, 4: tail partial]
        assert_eq!(
            activity_segments_running(&[seg(1, 0)], false, Some(2), true),
            (false, false)
        );
        assert_eq!(
            activity_segments_running(&[seg(3, 0)], false, Some(2), true),
            (true, false)
        );
        assert_eq!(
            activity_segments_running(&[seg(3, 2)], true, Some(2), true),
            (true, true)
        );
        assert_eq!(
            activity_segments_running(&[seg(3, 0)], false, Some(2), false),
            (false, false)
        );
        assert_eq!(
            activity_segments_running(&[seg(0, 0)], false, None, true),
            (true, false)
        );
    }

    #[test]
    fn compact_activity_opens_only_the_latest_group_in_recent_mode() {
        use ActivityExpansion::{Collapsed, Expanded, Recent};
        let mode = ConversationStepsMode::Default;
        let key = "activity:s1:run:1";
        let toggle = ActivityToggleAction::Toggle { last_activity: true };
        for running_tail in [true, false] {
            let mut overrides = ActivityOverrides::new();
            let resolve = |map: &ActivityOverrides| {
                resolve_activity_expansion(map, key, running_tail, mode)
            };
            assert_eq!(resolve(&overrides), Collapsed);
            for (action, expected) in [
                (toggle, Recent),
                (ActivityToggleAction::ExpandAll, Expanded),
                (toggle, Collapsed),
                (toggle, Recent),
                (toggle, Collapsed),
            ] {
                let current = resolve(&overrides);
                toggle_activity_override(
                    &mut overrides, key.into(), current, running_tail, mode, action,
                );
                assert_eq!(resolve(&overrides), expected);
            }
            assert!(overrides.is_empty());
        }
        let mut overrides = ActivityOverrides::new();
        toggle_activity_override(
            &mut overrides,
            key.into(),
            Collapsed,
            false,
            mode,
            ActivityToggleAction::Toggle { last_activity: false },
        );
        assert_eq!(resolve_activity_expansion(&overrides, key, false, mode), Expanded);
    }

    #[test]
    fn verbose_activity_respects_manual_override() {
        let mut overrides = ActivityOverrides::new();
        let key = "activity:s1:run:1".to_string();
        let toggle = ActivityToggleAction::Toggle { last_activity: true };

        // Verbose mode: running tail defaults to expanded, and collapses automatically
        // once prose arrives or the run finishes (is_tail_range -> false).
        assert_eq!(
            resolve_activity_expansion(&overrides, &key, true, ConversationStepsMode::Verbose),
            ActivityExpansion::Expanded
        );
        assert_eq!(
            resolve_activity_expansion(&overrides, &key, false, ConversationStepsMode::Verbose),
            ActivityExpansion::Collapsed
        );

        // Manually collapsing while running keeps it collapsed both during and after the run,
        // and clicking once after completion immediately expands it.
        toggle_activity_override(
            &mut overrides,
            key.clone(),
            ActivityExpansion::Expanded,
            true,
            ConversationStepsMode::Verbose,
            toggle,
        );
        assert_eq!(
            resolve_activity_expansion(&overrides, &key, true, ConversationStepsMode::Verbose),
            ActivityExpansion::Collapsed
        );
        assert_eq!(
            resolve_activity_expansion(&overrides, &key, false, ConversationStepsMode::Verbose),
            ActivityExpansion::Collapsed
        );
        toggle_activity_override(
            &mut overrides,
            key.clone(),
            ActivityExpansion::Collapsed,
            false,
            ConversationStepsMode::Verbose,
            toggle,
        );
        assert_eq!(
            resolve_activity_expansion(&overrides, &key, false, ConversationStepsMode::Verbose),
            ActivityExpansion::Expanded
        );
        toggle_activity_override(
            &mut overrides,
            key.clone(),
            ActivityExpansion::Expanded,
            false,
            ConversationStepsMode::Verbose,
            toggle,
        );
        assert_eq!(
            resolve_activity_expansion(&overrides, &key, false, ConversationStepsMode::Verbose),
            ActivityExpansion::Collapsed
        );
        assert!(overrides.is_empty());

        // Collapsing then re-expanding while still running returns to auto-follow so it
        // still auto-collapses once prose or completion arrives.
        toggle_activity_override(
            &mut overrides,
            key.clone(),
            ActivityExpansion::Expanded,
            true,
            ConversationStepsMode::Verbose,
            toggle,
        );
        assert_eq!(
            resolve_activity_expansion(&overrides, &key, true, ConversationStepsMode::Verbose),
            ActivityExpansion::Collapsed
        );
        toggle_activity_override(
            &mut overrides,
            key.clone(),
            ActivityExpansion::Collapsed,
            true,
            ConversationStepsMode::Verbose,
            toggle,
        );
        assert_eq!(
            resolve_activity_expansion(&overrides, &key, true, ConversationStepsMode::Verbose),
            ActivityExpansion::Expanded
        );
        assert!(overrides.is_empty());
        assert_eq!(
            resolve_activity_expansion(&overrides, &key, false, ConversationStepsMode::Verbose),
            ActivityExpansion::Collapsed
        );
    }

    #[test]
    fn live_summary_uses_latest_complete_usage_and_only_the_selected_thinking_text() {
        let vm = replay(serde_json::json!([
            {"id":"a","author":"assistant","parts":[
                {"type":"tool_call","callId":"x","name":"Read"},
                {"type":"tool_result","callId":"x","result":{"ok":true}}
            ],"usage":{"totalTokens":10}},
            {"id":"b","author":"assistant","parts":[
                {"type":"hosted_tool_status","name":"web_search","callId":"web","status":"completed"}
            ],"usage":{"totalTokens":42}},
            {"id":"c","author":"assistant","responseId":"c","partial":true,
             "parts":[{"type":"thinking","text":"推理中"}],"usage":{"totalTokens":99}}
        ]));
        let segments = [seg(0, 0), seg(1, 0), seg(2, 0)];
        let summary = ActivitySummary::from_segments(&vm.turns, &segments, true);
        assert_eq!(summary.request_count, 3);
        let live = summary.live_line().unwrap();
        assert_eq!(live.detail, "推理中 · 3 字");
        assert!(live.is_active);
        assert_eq!(
            latest_activity_usage(&vm.turns, &segments)
                .unwrap()
                .reported
                .total_tokens,
            42
        );
        let history = ActivitySummary::from_segments(&vm.turns, &segments, false);
        assert!(history.live_line().is_none());
    }

    #[test]
    fn activity_summary_tracks_live_line_fallback_and_latest_usage() {
        use serde_json::json;
        let vm = replay(json!([
            {
                "id": "a1",
                "invocationId": "run",
                "author": "assistant",
                "parts": [
                    {"type": "thinking", "text": "分析改动范围"},
                    {"type": "tool_call", "name": "shell", "callId": "c1", "args": {"command": "git status --short"}}
                ],
                "usage": {"inputTokens": 89100, "outputTokens": 660, "cachedTokens": 88100, "totalTokens": 89760}
            },
            {
                "id": "r1",
                "invocationId": "run",
                "parts": [
                    {"type": "tool_result", "callId": "c1", "result": {"exit_code": 0}}
                ]
            }
        ]));
        let segments = [seg(0, 0), seg(0, 1)];
        // Even between tool completion and the next model call, live_line falls back to
        // the latest completed action so the 2-line bar never collapses or jumps.
        let summary = ActivitySummary::from_segments(&vm.turns, &segments, true);
        let live = summary.live_line().expect("fallback live line");
        assert!(!live.is_active);
        assert!(!live.is_error);
        assert_eq!(live.verb, "执行");
        assert_eq!(live.detail, "git status --short");
        assert_eq!(
            latest_activity_usage(&vm.turns, &segments)
                .as_ref()
                .map(|u| u.reported.input_tokens),
            Some(89100)
        );
    }

    #[test]
    fn merges_consecutive_tool_activities_across_whitespace_only_text() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"u","author":"user","parts":[{"type":"text","text":"查一下"}]},
            {"id":"a1","invocationId":"run","author":"assistant","parts":[
                {"type":"tool_call","callId":"c1","name":"web_fetch"},
                {"type":"hosted_tool_status","name":"web_search","callId":"ws1","status":"completed"}
            ]},
            {"id":"r1","invocationId":"run","parts":[
                {"type":"tool_result","callId":"c1","result":{"ok":true}}
            ]},
            {"id":"a2","invocationId":"run","author":"assistant","parts":[
                {"type":"text","text":"\n"},
                {"type":"tool_call","callId":"c2","name":"web_fetch"},
                {"type":"tool_call","callId":"c3","name":"web_fetch"}
            ]},
            {"id":"r2","invocationId":"run","parts":[
                {"type":"tool_result","callId":"c2","result":{"ok":true}},
                {"type":"tool_result","callId":"c3","result":{"ok":true}}
            ]},
            {"id":"a3","invocationId":"run","author":"assistant","parts":[
                {"type":"text","text":"最终结果"}
            ],"usage":{"totalTokens":1000}}
        ]));
        let items = timeline_items(&vm.turns, false);
        assert_eq!(
            items,
            vec![
                TimelineItem::UserTurn(0),
                TimelineItem::Activity(vec![seg(1, 0), seg(1, 1), seg(2, 1)]),
                body(3, 0, true, false, true),
                TimelineItem::ReplyUsageFooter(1..4),
            ]
        );
        let segments = [seg(1, 0), seg(1, 1), seg(2, 1)];
        let summary = ActivitySummary::from_segments(&vm.turns, &segments, false);
        assert_eq!(
            summary.description(),
            "2 次模型调用 · web_fetch 3 次 · 搜索网页 1 次"
        );
    }

    #[test]
    fn shortens_long_query_urls() {
        let url = "https://www.xiaohongshu.com/explore/6b0e45720000000001f01f25a?xsec_token=ABaO8GBpE1bHUf&xsec_source=pc_feed";
        assert_eq!(
            format_short_url(url),
            "xiaohongshu.com/explore/6b0e45720000000001f01f…"
        );
    }

    #[test]
    fn compaction_turn_stays_standalone_and_preserves_assistant_header() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"u1","author":"user","parts":[{"type":"text","text":"继续"}]},
            {"id":"c1","invocationId":"inv1","author":"system","parts":[
                {"type":"compaction","callId":"c1","status":"completed","text":"handoff summary"}
            ]},
            {"id":"a1","invocationId":"inv1","author":"assistant","parts":[
                {"type":"text","text":"好的，接着做"}
            ],"usage":{"totalTokens":800}}
        ]));
        let items = timeline_items(&vm.turns, false);
        assert_eq!(
            items,
            vec![
                TimelineItem::UserTurn(0),
                TimelineItem::Compaction(1),
                body(2, 0, true, false, true),
                TimelineItem::ReplyUsageFooter(1..3),
            ]
        );
        assert_eq!(
            timeline_assistant_headers(&items),
            vec![false, false, true, false]
        );
        assert_eq!(model_request_numbers(&vm.turns), vec![0, 0, 1]);
    }

    #[test]
    fn idle_compaction_after_reply_flushes_usage_before_compaction() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"u1","author":"user","parts":[{"type":"text","text":"汇报状态"}]},
            {"id":"a1","invocationId":"inv1","author":"assistant","parts":[
                {"type":"text","text":"已完成核对。"}
            ],"usage":{"inputTokens":283200,"outputTokens":511,"cachedTokens":281900,"totalTokens":283711}},
            {"id":"c1","invocationId":"idle1","author":"system","parts":[
                {"type":"compaction","callId":"c1","trigger":"idle","status":"completed","text":"idle handoff"}
            ]}
        ]));
        let items = timeline_items(&vm.turns, false);
        assert_eq!(
            items,
            vec![
                TimelineItem::UserTurn(0),
                body(1, 0, true, false, true),
                TimelineItem::ReplyUsageFooter(1..2),
                TimelineItem::Compaction(2),
            ]
        );
    }

    #[test]
    fn marks_split_activity_slices_of_same_model_call_as_continuations() {
        use serde_json::json;
        // Turn 1 uses a tool; Turn 2 emits thinking -> prose -> tool calls in the same response.
        // Turn 2's thinking is grouped into Activity #1 ("第 2 次调用"), so its post-prose tool
        // call in Activity #2 must render as "第 2 次调用（续）".
        let vm = replay(json!([
            {"id":"u1","author":"user","parts":[{"type":"text","text":"修改配置并验证"}]},
            {"id":"a1","invocationId":"run","author":"assistant","parts":[
                {"type":"tool_call","callId":"c1","name":"apply_patch"}
            ],"usage":{"totalTokens":100}},
            {"id":"r1","invocationId":"run","parts":[{"type":"tool_result","callId":"c1","result":{}}]},
            {"id":"a2","invocationId":"run","author":"assistant","parts":[
                {"type":"thinking","text":"检查 diff 与构建"},
                {"type":"text","text":"关键说明已改好，接下来检查 diff。"},
                {"type":"tool_call","callId":"c2","name":"shell"}
            ],"usage":{"totalTokens":200}}
        ]));
        let items = timeline_items(&vm.turns, false);
        assert_eq!(
            items,
            vec![
                TimelineItem::UserTurn(0),
                TimelineItem::Activity(vec![seg(1, 0), seg(2, 0)]),
                body(2, 1, true, false, false),
                TimelineItem::Activity(vec![seg(2, 2)]),
                TimelineItem::ReplyUsageFooter(1..3),
            ]
        );
        let continuations = activity_continuation_starts(&items);
        assert!(!continuations.contains(&seg(1, 0)));
        assert!(!continuations.contains(&seg(2, 0)));
        assert!(continuations.contains(&seg(2, 2)));
        assert_eq!(
            activity_request_label(2, continuations.contains(&seg(2, 0))),
            ("第 2 次模型调用".into(), "第 2 次调用".into())
        );
        assert_eq!(
            activity_request_label(2, continuations.contains(&seg(2, 2))),
            ("第 2 次模型调用（续）".into(), "第 2 次调用（续）".into())
        );

        // When earlier thinking was rendered standalone (TimelineItem::Thinking, no call pill)
        // or when prose preceded a turn's first tool call, the first Activity slice for that
        // turn must NOT be labeled as a continuation.
        let standalone_vm = replay(json!([
            {"id":"u1","author":"user","parts":[{"type":"text","text":"先想再查"}]},
            {"id":"a1","invocationId":"run","author":"assistant","parts":[
                {"type":"thinking","text":"先规划"},
                {"type":"text","text":"我先查一下。"},
                {"type":"tool_call","callId":"c1","name":"Read"}
            ],"usage":{"totalTokens":120}},
            {"id":"r1","invocationId":"run","parts":[{"type":"tool_result","callId":"c1","result":{}}]},
            {"id":"a2","invocationId":"run","author":"assistant","parts":[
                {"type":"text","text":"接着改文件。"},
                {"type":"tool_call","callId":"c2","name":"Edit"}
            ],"usage":{"totalTokens":180}}
        ]));
        let standalone_items = timeline_items(&standalone_vm.turns, false);
        let standalone_continuations = activity_continuation_starts(&standalone_items);
        assert!(standalone_continuations.is_empty());
    }

    #[test]
    fn resolves_subagent_card_steps_and_deduped_screenshot_counts() {
        use serde_json::json;

        assert_eq!(
            normalize_screenshot_path_key(
                " file:///C:\\Users\\Arloor\\tuka\\browser-runs\\s1\\r1\\screenshots\\shot-1.PNG "
            ),
            "c:/users/arloor/tuka/browser-runs/s1/r1/screenshots/shot-1.png"
        );

        let running_tc = ToolCallItem {
            invocation_id: "inv1".into(),
            call_id: "call1".into(),
            name: "browser_agent".into(),
            args: Some(json!({ "task": "check kafka" })),
            patch_files: Vec::new(),
            background_status: None,
            edit_preview: Default::default(),
            result: None,
            completed: false,
        };
        let live = SubagentLiveStats {
            steps_count: 5,
            screenshot_paths: vec![
                r"C:\runs\browser-runs\s1\r1\screenshots\shot-1.png".into(),
                "C:/runs/browser-runs/s1/r1/screenshots/shot-1.png".into(),
                r"C:\runs\browser-runs\s1\r1\screenshots\shot-2.png".into(),
            ],
        };
        assert_eq!(
            resolve_subagent_card_counts(&running_tc, Some(&live)),
            (Some(5), 2)
        );

        let mut resumed = running_tc.clone();
        resumed.result = Some(json!({
            "step_records": [
                { "step": 1, "action": "screenshot", "screenshot_path": "/runs/shot-1.png" },
                { "step": 2, "action": "crop_screenshot", "screenshot_path": "/runs/crop-2.png" }
            ]
        }));
        assert_eq!(resolve_subagent_card_counts(&resumed, None), (Some(2), 2));
        resumed.result.as_mut().unwrap()["screenshots"] =
            json!(["/runs/shot-1.png", "/runs/crop-2.png"]);
        assert_eq!(resolve_subagent_card_counts(&resumed, None), (Some(2), 2));

        let completed_tc = ToolCallItem {
            invocation_id: "inv1".into(),
            call_id: "call1".into(),
            name: "browser_agent".into(),
            args: Some(json!({ "task": "check kafka" })),
            patch_files: Vec::new(),
            background_status: None,
            edit_preview: Default::default(),
            result: Some(json!({
                "steps": 32,
                "step_records": [
                    { "step": 1, "action": "screenshot", "screenshot_path": "C:/runs/browser-runs/s1/r1/screenshots/shot-1.png" },
                    { "step": 2, "action": "click" },
                    { "step": 3, "action": "capture", "screenshot_path": "C:\\runs\\browser-runs\\s1\\r1\\screenshots\\shot-2.png" }
                ],
                "screenshot_details": [
                    { "step": 1, "kind": "full", "path": "C:/runs/browser-runs/s1/r1/screenshots/shot-1.png" },
                    { "step": 3, "kind": "crop", "path": "C:/runs/browser-runs/s1/r1/screenshots/crop-3.png" }
                ],
                "screenshots": [
                    "C:\\runs\\browser-runs\\s1\\r1\\screenshots\\shot-1.png",
                    "C:/runs/browser-runs/s1/r1/screenshots/shot-2.png",
                    "C:/runs/browser-runs/s1/r1/screenshots/crop-3.png"
                ]
            })),
            completed: true,
        };
        assert_eq!(
            resolve_subagent_card_counts(&completed_tc, Some(&live)),
            (Some(32), 3)
        );
        assert_eq!(
            resolve_subagent_card_counts(&completed_tc, None),
            (Some(32), 3)
        );

        let legacy_tc = ToolCallItem {
            invocation_id: "inv2".into(),
            call_id: "call2".into(),
            name: "computer_agent".into(),
            args: None,
            patch_files: Vec::new(),
            background_status: None,
            edit_preview: Default::default(),
            result: Some(json!({
                "screenshots": [
                    "/tmp/computer-runs/s1/r2/screenshots/shot-1.png",
                    "/tmp/computer-runs/s1/r2/screenshots/shot-2.png"
                ]
            })),
            completed: true,
        };
        assert_eq!(resolve_subagent_card_counts(&legacy_tc, None), (None, 2));
    }

    #[test]
    fn timeline_plan_cache_reuses_plan_and_invalidates_on_revision_or_running() {
        use crate::api::types::{EventPart, EventView};

        let mut vm = SessionViewModel::new("s-cache");
        let ev1 = EventView {
            id: "e1".into(),
            invocation_id: "i1".into(),
            author: "user".into(),
            parts: vec![EventPart {
                part_type: "text".into(),
                text: "hello".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        vm.apply_event(&ev1);
        let rev1 = vm.revision();
        assert!(rev1 > 0);

        let mut cache = TimelinePlanCache::default();
        cache.sync(&vm, false);
        assert_eq!(cache.items.len(), 1);
        let key1 = cache.key.clone();

        // Calling sync again with same revision/running hits cache cleanly.
        cache.sync(&vm, false);
        assert_eq!(cache.key, key1);

        // Mutating vm bumps revision and invalidates cache.
        let ev2 = EventView {
            id: "e2".into(),
            invocation_id: "i1".into(),
            response_id: "r1".into(),
            author: "assistant".into(),
            parts: vec![EventPart {
                part_type: "text".into(),
                text: "world".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        vm.apply_event(&ev2);
        assert!(vm.revision() > rev1);
        cache.sync(&vm, true);
        assert_eq!(cache.items.len(), 2);
        assert_ne!(cache.key, key1);
    }

    #[test]
    fn replay_rebuilds_timeline_even_when_revision_and_length_match() {
        use serde_json::json;

        let user = replay(json!([{"id":"u","author":"user","invocationId":"i",
            "parts":[{"type":"text","text":"question"}]}]));
        let reply = replay(json!([{"id":"a","author":"assistant","invocationId":"i",
            "parts":[{"type":"text","text":"answer"}]}]));
        assert_eq!(user.revision(), reply.revision());
        assert_eq!(user.turns.len(), reply.turns.len());
        let mut cache = TimelinePlanCache::default();
        cache.sync(&user, false);
        assert!(matches!(cache.items[0], TimelineItem::UserTurn(0)));
        cache.invalidate_replay();
        cache.sync(&reply, false);
        assert!(matches!(cache.items[0], TimelineItem::AssistantBody { .. }));
    }

    #[test]
    fn shell_stderr_tone_follows_exit_status() {
        use serde_json::json;
        let vm = replay(json!([
            {"id":"a","invocationId":"run","parts":[
                {"type":"tool_call","name":"shell","callId":"ok"},
                {"type":"tool_call","name":"shell","callId":"fail"},
                {"type":"tool_call","name":"shell","callId":"timeout"},
                {"type":"tool_call","name":"shell","callId":"err"},
                {"type":"tool_call","name":"shell","callId":"cancelled"},
                {"type":"tool_call","name":"shell","callId":"plain"}
            ]},
            {"id":"r","invocationId":"run","parts":[
                {"type":"tool_result","callId":"ok","result":{"exit_code":0,"stderr":"Switched to branch 'main'"}},
                {"type":"tool_result","callId":"fail","result":{"exit_code":1,"stderr":"fatal: not a git repo"}},
                {"type":"tool_result","callId":"timeout","result":{"exit_code":-1,"timed_out":true,"stderr":"still running"}},
                {"type":"tool_result","callId":"err","result":{"error":"spawn failed","stderr":"exec error"}},
                {"type":"tool_result","callId":"cancelled","result":{"error_code":"cancelled","error":"aborted: stopped","exit_code":130,"stderr":"interrupted"}},
                {"type":"tool_result","callId":"plain","result":{"stderr":"diagnostic info"}}
            ]}
        ]));
        let calls = &vm.turns[0].tool_calls;
        assert_eq!(shell_stderr_tone(&calls[0]), ShellStderrTone::Neutral);
        assert_eq!(shell_stderr_tone(&calls[1]), ShellStderrTone::Danger);
        assert_eq!(shell_stderr_tone(&calls[2]), ShellStderrTone::Warning);
        assert_eq!(shell_stderr_tone(&calls[3]), ShellStderrTone::Danger);
        assert_eq!(shell_stderr_tone(&calls[4]), ShellStderrTone::Neutral);
        assert_eq!(shell_stderr_tone(&calls[5]), ShellStderrTone::Neutral);
    }

    #[test]
    fn timeline_callback_scoping_preserves_main_ids_and_isolates_side_chat() {
        let make_cb = |id_prefix: Option<&str>, a11y_prefix: Option<&str>| ChatTimelineCallbacks {
            on_stage_terminal: None,
            on_work_action: Rc::new(|_, _, _, _| {}),
            latest_steps: Default::default(),
            subagent_live_stats: Default::default(),
            subagent_usage: Default::default(),
            subagent_compaction: Default::default(),
            background_tasks: Default::default(),
            selected_agent: None,
            selected_shell: None,
            running: false,
            steps_mode: ConversationStepsMode::Default,
            copied_key: None,
            on_copy_text: Rc::new(|_, _, _| {}),
            on_open_agent: Rc::new(|_, _, _| {}),
            on_cancel_subagent: Rc::new(|_, _| {}),
            on_open_shell: None,
            on_open_background_task: Rc::new(|_, _| {}),
            on_toggle_thinking: Rc::new(|_, _| {}),
            on_toggle_tool: Rc::new(|_, _| {}),
            on_toggle_activity: Rc::new(|_, _, _, _, _| {}),
            on_rollback: Rc::new(|_, _, _| {}),
            expanded_tools: Default::default(),
            pending_call_id: None,
            on_focus_question: Rc::new(|_, _| {}),
            on_open_settings: Rc::new(|_| {}),
            on_inspect_file: Rc::new(|_, _| {}),
            on_preview_image: OnPreviewImage::new(|_, _, _| {}, |_, _| {}),
            id_prefix: id_prefix.map(str::to_owned),
            a11y_prefix: a11y_prefix.map(str::to_owned),
            allow_rollback: true,
        };

        let main = make_cb(None, None);
        assert_eq!(main.scope_str("turn:0:k"), "turn:0:k");
        assert_eq!(main.scope_a11y("tuka.chat.turns"), "tuka.chat.turns");
        assert_eq!(main.scope_a11y("tuka.chat.turn.0"), "tuka.chat.turn.0");
        assert_eq!(
            main.scope_a11y("tuka.tool.turn:0:k:tool:0.toggle"),
            "tuka.tool.turn:0:k:tool:0.toggle"
        );

        let side = make_cb(Some("sc:s1:"), Some("tuka.side-chat.s1"));
        assert_eq!(side.scope_str("turn:0:k"), "sc:s1:turn:0:k");
        assert_eq!(
            side.scope_a11y("tuka.chat.turns"),
            "tuka.side-chat.s1.turns"
        );
        assert_eq!(
            side.scope_a11y("tuka.chat.turn.0"),
            "tuka.side-chat.s1.turn.0"
        );
        assert_eq!(
            side.scope_a11y("tuka.tool.sc:s1:turn:0:k:tool:0.toggle"),
            "tuka.side-chat.s1.tool.sc:s1:turn:0:k:tool:0.toggle"
        );
    }

    #[test]
    fn await_task_preview_and_popover_rows_disable_subagent_tab_open() {
        let mut tc = ToolCallItem {
            invocation_id: "inv1".into(),
            call_id: "c1".into(),
            name: "await_task".into(),
            args: Some(serde_json::json!({
                "task_ids": [
                    "be7d0127-727c-4842-9cb7-fd95c3540557",
                    "aa11bb22-0000-4000-8000-000000000001",
                    "cc33dd44-0000-4000-8000-000000000002"
                ],
                "wait_for": "all",
                "timeout_seconds": 120
            })),
            patch_files: vec![],
            background_status: None,
            edit_preview: Default::default(),
            result: Some(serde_json::json!({
                "timed_out": true,
                "tasks": [
                    {
                        "task_id": "be7d0127-727c-4842-9cb7-fd95c3540557",
                        "tool": "browser_agent",
                        "status": "succeeded",
                        "elapsed_ms": 288000,
                        "result": {
                            "summary": "已完成 2 轮 Speedtest 测速",
                            "steps": 36,
                            "screenshots": ["a.png", "b.png"]
                        }
                    },
                    {
                        "task_id": "cc33dd44-0000-4000-8000-000000000002",
                        "tool": "computer_agent",
                        "status": "running"
                    }
                ]
            })),
            completed: true,
        };
        assert_eq!(
            async_tool_preview(&tc).as_deref(),
            Some("#be7d01 等 3 项 · 全部完成 · 超时 120s · 等待超时")
        );

        let mut known = HashMap::new();
        known.insert(
            "be7d0127-727c-4842-9cb7-fd95c3540557".to_string(),
            BackgroundTaskBrief {
                tool: "browser_agent".to_string(),
                title: "打开 https://www.speedtest.net/ 执行测速".to_string(),
            },
        );
        known.insert(
            "aa11bb22-0000-4000-8000-000000000001".to_string(),
            BackgroundTaskBrief {
                tool: "shell".to_string(),
                title: "Codex Phase 2 desktop implementation".to_string(),
            },
        );

        let rows = collect_await_task_popover_rows(&tc, false, &known);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].tool, "browser_agent");
        assert_eq!(rows[0].title, "打开 https://www.speedtest.net/ 执行测速");
        assert_eq!(rows[0].summary, "已完成 2 轮 Speedtest 测速");
        assert!(!rows[0].can_open_tab);

        assert_eq!(rows[1].tool, "shell");
        assert_eq!(rows[1].title, "Codex Phase 2 desktop implementation");
        assert!(rows[1].can_open_tab);

        assert_eq!(rows[2].tool, "computer_agent");
        assert!(!rows[2].can_open_tab);

        // Default 60s timeout when omitted.
        tc.args = Some(serde_json::json!({
            "task_ids": ["be7d0127-727c-4842-9cb7-fd95c3540557"]
        }));
        tc.result = None;
        assert_eq!(
            async_tool_preview(&tc).as_deref(),
            Some("#be7d01 · 超时 60s")
        );
    }
}
