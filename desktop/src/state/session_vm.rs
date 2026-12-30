use crate::api::types::{ErrorView, EventPart, EventView, SubagentTaskUpdate, UsageView};
use crate::markdown::incremental::IncrementalMarkdownDoc;
use crate::state::patch::{FileOp, PatchFile, applied_change};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Debug, PartialEq, Eq)]
pub enum WorkCommand<'a> {
    Plan(&'a str),
    Coding(&'a str),
}

impl<'a> WorkCommand<'a> {
    pub fn parse(text: &'a str) -> Option<Self> {
        let text = text.trim();
        let end = text.find(char::is_whitespace).unwrap_or(text.len());
        let (command, rest) = (&text[..end], text[end..].trim_start());
        match command {
            "/plan" => Some(Self::Plan(rest)),
            "/coding" => Some(Self::Coding(rest)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactStatus {
    Historical,
    Current,
}

pub struct WorkDocument<'a> {
    pub summary: Option<&'a str>,
    pub file_path: Option<&'a str>,
    pub file: Option<&'a str>,
    pub artifact_id: Option<&'a str>,
    pub unavailable: bool,
    pub source: Option<&'a str>,
    pub key: String,
    pub kind: &'a str,
    pub title: &'a str,
    pub markdown: &'a str,
    pub revision: u64,
    pub status: ArtifactStatus,
}

impl<'a> WorkDocument<'a> {
    pub fn from_call(call: &'a ToolCallItem) -> Option<Self> {
        if call.name != "write_artifact" {
            return None;
        }
        let args = call.args.as_ref()?;
        let result = call.result.as_ref()?;
        if result.get("error").is_some_and(|e| !e.is_null()) {
            return None;
        }
        let kind = result["type"]
            .as_str()
            .or_else(|| args["type"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("implementation_plan");
        if !matches!(kind, "implementation_plan" | "walkthrough") {
            return None;
        }
        let artifact_id = result["artifact_id"].as_str();
        let id = artifact_id
            .or_else(|| result["work_id"].as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&call.call_id);
        let revision = result["revision"].as_u64()?;
        Some(Self {
            summary: args["summary"].as_str(),
            file_path: result["file_path"].as_str(),
            file: result["file"].as_str(),
            artifact_id,
            source: result["source"].as_str(),
            unavailable: result["file_unavailable"].as_bool().unwrap_or(false),
            key: format!("{id}:{kind}:{revision}"),
            kind,
            revision,
            title: args["title"].as_str()?,
            markdown: args["content"].as_str()?,
            status: ArtifactStatus::Current,
        })
    }

    pub fn is_plan(&self) -> bool {
        self.kind == "implementation_plan"
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TodoSnapshot<'a> {
    pub work_id: Option<&'a str>,
    pub items: &'a [Value],
}

impl<'a> TodoSnapshot<'a> {
    pub fn from_call(call: &'a ToolCallItem) -> Option<Self> {
        if call.name != "update_todos" {
            return None;
        }
        let result = call.result.as_ref()?;
        let items = call.args.as_ref()?["todos"].as_array()?;
        if items.is_empty() || result.get("error").is_some_and(|e| !e.is_null()) {
            return None;
        }
        let work_id = if let Some(work_id) = result["work_id"].as_str().filter(|id| !id.is_empty())
            && result["revision"].as_u64().is_some()
        {
            Some(work_id)
        } else if result["count"].as_u64() == Some(items.len() as u64)
            && result["completed"].as_u64().is_some()
            && result["active"].is_boolean()
        {
            None
        } else {
            return None;
        };
        Some(Self { work_id, items })
    }

    pub fn finished(self) -> bool {
        self.items
            .iter()
            .all(|t| matches!(t["status"].as_str(), Some("completed" | "cancelled")))
    }
}

fn standalone_work_call(name: &str) -> bool {
    matches!(name, "write_artifact" | "update_todos")
}

#[derive(Default)]
pub struct WorkArtifacts<'a> {
    pub documents: Vec<WorkDocument<'a>>,
    pub todos: Option<TodoSnapshot<'a>>,
}

impl<'a> WorkArtifacts<'a> {
    pub fn latest_plan(&self) -> Option<&WorkDocument<'a>> {
        self.documents.iter().find(|doc| doc.is_plan())
    }
}

pub fn todo_progress(items: &[Value]) -> (usize, usize) {
    (
        items
            .iter()
            .filter(|item| item["status"] == "completed")
            .count(),
        items.len(),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageAttachmentView {
    pub name: String,
    pub mime_type: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileAttachmentView {
    pub name: String,
    pub mime_type: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct ToolCallItem {
    pub background_status: Option<&'static str>,
    pub invocation_id: String,
    pub call_id: String,
    pub name: String,
    pub args: Option<Value>,
    pub patch_files: Vec<PatchFile>,
    /// Arguments are immutable for the lifetime of this call. A canonical
    /// replacement constructs a fresh call, while result updates reuse the preview.
    pub edit_preview: std::sync::OnceLock<Box<crate::markdown::diff::InlineDiff>>,
    pub result: Option<Value>,
    pub completed: bool,
}

fn is_active_background_receipt(result: &Value) -> bool {
    (result["background"] == true && result["completed"] == false)
        || (result["notification"] == "automatic" && result["completed"] != true)
}

fn extract_receipt_task_id(result: &Value) -> Option<&str> {
    is_active_background_receipt(result)
        .then(|| result["task_id"].as_str())
        .flatten()
        .filter(|id| !id.is_empty())
}

impl ToolCallItem {
    pub fn is_subagent(&self) -> bool {
        matches!(self.name.as_str(), "browser_agent" | "computer_agent" | "coding_agent")
    }

    pub fn background_task_id(&self) -> Option<&str> {
        let result = self.result.as_ref()?;
        extract_receipt_task_id(result)
    }

    // A terminal subagent projection replaces the receipt but keeps its identity.
    // Only navigation should use this ID. Badges and polling require a live receipt.
    fn background_task_link_id(&self) -> Option<&str> {
        self.background_task_id().or_else(|| {
            let result = self.result.as_ref()?;
            if self.is_subagent() && result["background"] == true && result["completed"] == true {
                result["task_id"].as_str().filter(|id| !id.is_empty())
            } else {
                None
            }
        })
    }

    pub fn active_background_subagent_task_id(&self) -> Option<&str> {
        self.is_subagent()
            .then(|| self.background_task_id())
            .flatten()
    }

    pub fn active_background_subagent_status(&self) -> Option<&str> {
        self.active_background_subagent_task_id()?;
        self.result
            .as_ref()
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn is_expired_subagent(&self) -> bool {
        self.is_subagent() && self.result.as_ref().is_some_and(|r| r["status"] == "expired")
    }

    pub fn is_failed_subagent_status(&self) -> bool {
        if self.active_background_subagent_task_id().is_some() {
            return false;
        }
        self.result
            .as_ref()
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("failed"))
    }

    pub fn is_partial_subagent_status(&self) -> bool {
        if self.active_background_subagent_task_id().is_some() {
            return false;
        }
        let Some(res) = self.result.as_ref() else {
            return false;
        };
        res.get("partial").and_then(Value::as_bool).unwrap_or(false)
            || res
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("partial") || s.eq_ignore_ascii_case("timed_out"))
    }

    fn from_part(invocation_id: &str, part: &EventPart) -> Self {
        let patch_files = if part.name == "apply_patch" {
            part.args
                .as_ref()
                .and_then(|args| args.get("patch"))
                .and_then(Value::as_str)
                .map(PatchFile::parse)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Self {
            invocation_id: invocation_id.into(),
            call_id: part.call_id.clone(),
            name: part.name.clone(),
            args: part.args.clone(),
            patch_files,
            background_status: None,
            edit_preview: Default::default(),
            result: None,
            completed: false,
        }
    }

    /// Returns true when the recorded tool result indicates a user-initiated
    /// stop/interruption rather than an unexpected tool execution error.
    pub fn is_interrupted_result(&self) -> bool {
        if self.active_background_subagent_task_id().is_some() {
            return false;
        }
        let Some(res) = &self.result else {
            return false;
        };
        if res
            .get("status")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("cancelled") || s.eq_ignore_ascii_case("interrupted"))
        {
            return true;
        }
        if res
            .get("error_code")
            .and_then(|v| v.as_str())
            .is_some_and(|code| code.eq_ignore_ascii_case("cancelled"))
        {
            return true;
        }
        if res
            .get("stop_reason")
            .and_then(|v| v.as_str())
            .is_some_and(|reason| {
                reason.eq_ignore_ascii_case("cancelled")
                    || reason.eq_ignore_ascii_case("user_steer")
                    || reason.eq_ignore_ascii_case("human_takeover")
                    || reason.eq_ignore_ascii_case("run_stopped")
                    || reason.eq_ignore_ascii_case("permission_revoked")
                    || reason.eq_ignore_ascii_case("daemon_restarted")
                    || reason.eq_ignore_ascii_case("daemon_shutdown")
                    || reason.eq_ignore_ascii_case("unconfirmed_receipt")
            })
        {
            return true;
        }
        let Some(err) = res.get("error").and_then(|v| v.as_str()) else {
            return false;
        };
        let lower = err.trim().to_ascii_lowercase();
        lower.starts_with("interrupted:")
            || lower.starts_with("aborted:")
            || lower.contains(": cancelled:")
            || lower.contains("subagent cancelled")
            || lower.contains("request was cancelled")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TouchedFileItem {
    pub path: String,
    pub op: FileOp,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostedToolStatusItem {
    pub call_id: String,
    pub name: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompactionStatusItem {
    pub call_id: String,
    pub status: String,
    pub summary: String,
    pub trigger: Option<String>,
    pub budget_before: Option<i32>,
    pub budget_after: Option<i32>,
    pub event_count: Option<u64>,
}

impl CompactionStatusItem {
    pub fn from_part(part: &EventPart) -> Self {
        let obj = part.result.as_ref().and_then(Value::as_object);
        let read_i32 = |key: &str| {
            obj.and_then(|map| map.get(key))
                .and_then(Value::as_i64)
                .filter(|&v| v > 0)
                .and_then(|v| i32::try_from(v).ok())
        };
        let read_u64 = |key: &str| {
            obj.and_then(|map| map.get(key))
                .and_then(Value::as_u64)
                .filter(|&v| v > 0)
        };
        let trigger = obj
            .and_then(|map| map.get("trigger"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        Self {
            call_id: part.call_id.clone(),
            status: part.status.clone(),
            summary: part.text.clone(),
            trigger,
            budget_before: read_i32("budgetBefore"),
            budget_after: read_i32("budgetAfter"),
            event_count: read_u64("eventCount"),
        }
    }
}

/// Ordered content segment within a single model response (`DisplayTurn`),
/// preserving interleaved `thinking` / `hosted_tool_status` / `tool_call` / `text`
/// ordering emitted by the provider and daemon projector.
#[derive(Debug, Clone)]
pub enum TurnSegment {
    HostedTools(std::ops::Range<usize>),
    Thinking(IncrementalMarkdownDoc),
    ToolCalls(std::ops::Range<usize>),
    Text(IncrementalMarkdownDoc),
}

#[derive(Debug, Clone)]
pub struct DisplayTurn {
    /// Session revision of the last change to this response, including late tool results.
    pub activity_revision: u64,
    pub key: String,
    pub event_id: String,
    pub response_id: String,
    pub invocation_id: String,
    pub author: String,
    pub mode: Option<String>,
    pub partial: bool,
    /// Daemon event time for placing transient compactions on reconnect.
    pub timestamp: String,
    /// Plain text for user turns (user bubbles are rendered as selectable text, not Markdown).
    pub user_text: String,
    pub images: Vec<ImageAttachmentView>,
    pub files: Vec<FileAttachmentView>,
    pub tool_calls: Vec<ToolCallItem>,
    pub hosted_tools: Vec<HostedToolStatusItem>,
    pub compaction: Option<CompactionStatusItem>,
    /// Ordered segments within an assistant turn (single parsed representation for Markdown/thinking).
    pub segments: Vec<TurnSegment>,
    pub usage: Option<UsageView>,
    pub error: Option<ErrorView>,
}

impl DisplayTurn {
    fn new(event: &EventView, key: String, activity_revision: u64) -> Self {
        Self {
            activity_revision,
            key,
            event_id: event.id.clone(),
            response_id: event.response_id.clone(),
            invocation_id: event.invocation_id.clone(),
            author: event.author.clone(),
            mode: event.mode.clone(),
            partial: event.partial,
            timestamp: event.timestamp.clone(),
            user_text: String::new(),
            images: Vec::new(),
            files: Vec::new(),
            tool_calls: Vec::new(),
            hosted_tools: Vec::new(),
            compaction: None,
            segments: Vec::new(),
            usage: event.usage.clone(),
            error: event.error.clone(),
        }
    }

    pub fn thinking_key(&self, index: usize) -> String {
        format!("think:{}:{index}", self.invocation_id)
    }

    pub fn segment_thinking_key(&self, turn_idx: usize, seg_idx: usize) -> String {
        if seg_idx == 0 {
            self.thinking_key(turn_idx)
        } else {
            format!("think:{}:{turn_idx}:seg{seg_idx}", self.invocation_id)
        }
    }

    pub fn segment_element_id(&self, turn_idx: usize, seg_idx: usize) -> String {
        if seg_idx == 0 {
            format!("turn:{turn_idx}:{}", self.key)
        } else {
            format!("turn:{turn_idx}:{}:seg{seg_idx}", self.key)
        }
    }

    pub fn has_text(&self) -> bool {
        if self.is_user() {
            !self.user_text.is_empty()
        } else {
            self.segments.iter().any(
                |seg| matches!(seg, TurnSegment::Text(doc) if !doc.raw_text().trim().is_empty()),
            )
        }
    }

    pub fn has_thinking(&self) -> bool {
        self.segments.iter().any(
            |seg| matches!(seg, TurnSegment::Thinking(doc) if !doc.raw_text().trim().is_empty()),
        )
    }

    pub fn is_compaction(&self) -> bool {
        self.compaction.is_some()
    }

    #[cfg(test)]
    pub fn raw_text(&self) -> String {
        if self.is_user() {
            return self.user_text.clone();
        }
        let mut out = String::new();
        for seg in &self.segments {
            if let TurnSegment::Text(doc) = seg {
                out.push_str(doc.raw_text());
            }
        }
        out
    }

    #[cfg(test)]
    pub fn raw_thinking(&self) -> String {
        let mut out = String::new();
        for seg in &self.segments {
            if let TurnSegment::Thinking(doc) = seg {
                out.push_str(doc.raw_text());
            }
        }
        out
    }

    /// Returns all visible prose across this turn's text segments for response-level copy.
    pub fn full_response_text(&self) -> String {
        if self.is_user() {
            return self.user_text.clone();
        }
        let mut out = String::new();
        for seg in &self.segments {
            if let TurnSegment::Text(doc) = seg {
                let text = doc.raw_text();
                if text.trim().is_empty() {
                    continue;
                }
                if !out.is_empty() && !out.ends_with('\n') && !text.starts_with('\n') {
                    out.push_str("\n\n");
                }
                out.push_str(text);
            }
        }
        out
    }

    pub fn is_user(&self) -> bool {
        self.author == "user"
    }
}

/// Read-only ViewModel for a single conversation session, derived purely from
/// ADK/Tuka `EventView` records in arrival/replay order.
///
/// Follows `references/frontend-interaction-model.md`:
/// - Canonical event ID deduplication (partial chunks may share the same ID)
/// - Partial deltas accumulate per `responseId`; `reset=true` drops only the
///   in-flight partial preview for that `responseId`
/// - Non-partial canonical snapshots replace matching `responseId` previews in place
/// - Tool calls & responses pair by `(invocationId, callId)`
/// - Provider-hosted tool statuses update in place by `callId`
#[derive(Debug, Clone, Default)]
pub struct SessionViewModel {
    pub can_compact: Option<bool>,
    pub session_id: String,
    pub title: String,
    pub model: String,
    pub source: String,
    pub running: bool,
    pub workspace_roots: Vec<String>,
    pub turns: Vec<DisplayTurn>,
    seen_event_ids: HashSet<String>,
    /// Maps `(invocation_id, call_id)` -> `(turn_index, tool_index)` for pairing tool results.
    tool_index: HashMap<(String, String), (usize, usize)>,
    /// Cached background subagent lifecycle updates keyed by `(invocation_id, call_id)` and `task_id`
    /// so early terminal SSE frames survive out-of-order receipts and stale snapshots.
    subagent_updates_by_call: HashMap<(String, String), SubagentTaskUpdate>,
    subagent_updates_by_task: HashMap<String, SubagentTaskUpdate>,
    /// Maps `response_id` -> index in `turns` of the active partial preview.
    partial_by_response: HashMap<String, usize>,
    /// Monotonic revision bumped on every mutation to `turns` or tool results.
    revision: u64,
    // Revisions after this one only appended to the already visible last text segment.
    last_structural_revision: u64,
}

// (turn, segment) -> byte length before the first delta in this batch.
type PendingMarkdown = HashMap<(usize, usize), usize>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundTaskBrief {
    pub tool: String,
    pub title: String,
}

impl SessionViewModel {
    pub fn tool_call(&self, invocation_id: &str, call_id: &str) -> Option<&ToolCallItem> {
        if let Some(&(turn, tool)) = self.tool_index.get(&(invocation_id.into(), call_id.into())) {
            return self.turns.get(turn)?.tool_calls.get(tool);
        }
        self.turns
            .iter()
            .flat_map(|turn| &turn.tool_calls)
            .find(|call| call.invocation_id == invocation_id && call.call_id == call_id)
    }

    pub fn tool_call_by_background_task_id(&self, task_id: &str) -> Option<&ToolCallItem> {
        if task_id.is_empty() {
            return None;
        }
        self.turns
            .iter()
            .rev()
            .flat_map(|turn| turn.tool_calls.iter().rev())
            .find(|call| call.background_task_link_id() == Some(task_id))
    }

    pub fn background_task_briefs(&self) -> HashMap<String, BackgroundTaskBrief> {
        let mut map = HashMap::new();
        for turn in &self.turns {
            for call in &turn.tool_calls {
                let Some(tid) = call.background_task_link_id() else {
                    continue;
                };
                let title = call
                    .args
                    .as_ref()
                    .and_then(|args| match call.name.as_str() {
                        "shell" | "bash" | "bash_session" => args
                            .get("command")
                            .and_then(|v| v.as_str())
                            .map(crate::ui::chat_view::clean_shell_preview),
                        "browser_agent" | "computer_agent" | "coding_agent" => ["task", "prompt", "goal"]
                            .into_iter()
                            .find_map(|k| args.get(k).and_then(|v| v.as_str()))
                            .map(str::trim),
                        _ => ["command", "task", "prompt"]
                            .into_iter()
                            .find_map(|k| args.get(k).and_then(|v| v.as_str()))
                            .map(str::trim),
                    })
                    .and_then(|raw| raw.lines().map(str::trim).find(|l| !l.is_empty()))
                    .map(|line| line.chars().take(120).collect::<String>())
                    .unwrap_or_default();
                map.insert(
                    tid.to_string(),
                    BackgroundTaskBrief {
                        tool: call.name.clone(),
                        title,
                    },
                );
            }
        }
        map
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// A checkpoint can retain raw turns. Only infer from the timeline when
    /// the server has not supplied a hint for this revision.
    pub fn has_compactable_history(&self) -> bool {
        if let Some(available) = self.can_compact {
            return available;
        }
        for turn in self.turns.iter().rev() {
            if let Some(comp) = &turn.compaction {
                if comp.status == "completed" {
                    return false;
                }
                continue;
            }
            return true;
        }
        false
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.last_structural_revision = self.revision;
    }

    pub fn only_tail_text_since(&self, revision: u64) -> bool {
        self.last_structural_revision <= revision && revision < self.revision
    }

    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            ..Self::default()
        }
    }

    /// Rebuilds the ViewModel from an authoritative persisted session snapshot.
    pub fn from_replay(
        session_id: String,
        title: String,
        model: String,
        source: String,
        running: bool,
        events: &[EventView],
    ) -> Self {
        let mut vm = Self {
            session_id,
            title,
            model,
            source,
            running,
            ..Self::default()
        };
        vm.apply_events(events);
        vm
    }

    /// Drops any unfinished local partial previews before reconnecting via `run_events`.
    pub fn drop_partial_previews(&mut self) {
        let before = self.turns.len();
        self.turns.retain(|t| !t.partial);
        self.partial_by_response.clear();
        self.rebuild_tool_index();
        if self.turns.len() != before {
            self.bump_revision();
        }
    }

    /// Returns files modified or written by the agent during this session in order of first touch.
    pub fn touched_files(&self) -> Vec<TouchedFileItem> {
        let mut order: Vec<String> = Vec::new();
        let mut stats: HashMap<String, (FileOp, usize)> = HashMap::new();
        let mut record = |path: &str, op| {
            let path = path.trim();
            if path.is_empty() {
                return;
            }
            if let Some(entry) = stats.get_mut(path) {
                entry.0 = op;
                entry.1 += 1;
            } else {
                order.push(path.to_string());
                stats.insert(path.to_string(), (op, 1));
            }
        };
        for turn in &self.turns {
            for tc in &turn.tool_calls {
                match tc.name.as_str() {
                    "Edit" | "Write" => {
                        if let Some(path) = tc.args.as_ref().and_then(|a| a.get("path")?.as_str()) {
                            record(
                                path,
                                if tc.name == "Write" {
                                    FileOp::Write
                                } else {
                                    FileOp::Edit
                                },
                            );
                        }
                    }
                    "apply_patch" => {
                        if let Some(changes) = tc
                            .result
                            .as_ref()
                            .and_then(|r| r.get("changes")?.as_array())
                        {
                            for (path, op) in changes.iter().filter_map(applied_change) {
                                record(path, op);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        order
            .into_iter()
            .filter_map(|path| {
                stats
                    .remove(&path)
                    .map(|(op, count)| TouchedFileItem { path, op, count })
            })
            .collect()
    }

    /// Aggregates token usage across all turns in this session.
    #[cfg(test)]
    pub fn total_usage(&self) -> UsageView {
        let mut total = UsageView::default();
        for turn in &self.turns {
            if let Some(u) = &turn.usage {
                total.input_tokens += u.input_tokens;
                total.output_tokens += u.output_tokens;
                total.thinking_tokens += u.thinking_tokens;
                total.cached_tokens += u.cached_tokens;
                total.cache_write_tokens += u.cache_write_tokens;
                total.total_tokens += u.total_tokens;
            }
        }
        total
    }

    pub fn work_artifacts(&self) -> WorkArtifacts<'_> {
        use ArtifactStatus::*;
        let mut artifacts = WorkArtifacts::default();
        let mut by_id = HashMap::new();
        let mut latest_plan: Option<usize> = None;
        let mut latest_walkthrough: Option<usize> = None;
        for turn in &self.turns {
            for call in &turn.tool_calls {
                if let Some(snapshot) = TodoSnapshot::from_call(call) {
                    artifacts.todos = Some(snapshot);
                    continue;
                }
                let Some(doc) = WorkDocument::from_call(call) else {
                    continue;
                };
                let index = artifacts.documents.len();
                let latest = if doc.is_plan() {
                    &mut latest_plan
                } else {
                    &mut latest_walkthrough
                };
                if let Some(previous) = if let Some(id) = doc.artifact_id {
                    by_id.insert(id, index)
                } else {
                    latest.replace(index)
                } {
                    artifacts.documents[previous].status = Historical;
                }
                artifacts.documents.push(doc);
            }
        }
        artifacts.documents.reverse();
        artifacts
    }

    /// Counts total tool invocations across the session.
    pub fn tool_call_count(&self) -> usize {
        self.turns.iter().map(|t| t.tool_calls.len()).sum()
    }

    /// Returns a live human-readable activity description for the currently running task.
    pub fn active_status_label(&self) -> String {
        if !self.running {
            return String::new();
        }
        for turn in self.turns.iter().rev() {
            if turn.is_user() {
                break;
            }
            if let Some(comp) = &turn.compaction
                && comp.status == "compacting"
            {
                return "正在压缩上下文…".into();
            }
            if let Some(tc) = turn.tool_calls.iter().rev().find(|c| !c.completed) {
                if tc.name == "ask_user" {
                    return "正在等待你的回复…".into();
                }
                if tc.name == "update_todos" {
                    return tc
                        .args
                        .as_ref()
                        .and_then(|args| args["todos"].as_array())
                        .map(|items| {
                            let (done, total) = todo_progress(items);
                            format!("正在更新任务清单 · {done}/{total}")
                        })
                        .unwrap_or_else(|| "正在更新任务清单…".into());
                }
                let async_target = if matches!(
                    tc.name.as_str(),
                    "await_task" | "task_output" | "cancel_task"
                ) {
                    tc.args.as_ref().and_then(|a| {
                        if let Some(id) = a.get("task_id").and_then(|v| v.as_str())
                            && !id.is_empty()
                        {
                            let short = id.get(..6).unwrap_or(id);
                            let stream = a
                                .get("stream")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty());
                            return Some(match stream {
                                Some(s) => format!("#{short} · {s}"),
                                None => format!("#{short}"),
                            });
                        }
                        let ids = a.get("task_ids").and_then(|v| v.as_array())?;
                        let first = ids.first()?.as_str()?;
                        if first.is_empty() {
                            return None;
                        }
                        let short = first.get(..6).unwrap_or(first);
                        if ids.len() > 1 {
                            Some(format!("#{short} 等 {} 项", ids.len()))
                        } else {
                            Some(format!("#{short}"))
                        }
                    })
                } else {
                    None
                };
                let target = tc
                    .args
                    .as_ref()
                    .and_then(|a| {
                        a.get("command")
                            .or_else(|| a.get("task"))
                            .or_else(|| a.get("path"))
                            .or_else(|| a.get("pattern"))
                            .or_else(|| a.get("query"))
                            .or_else(|| a.get("url"))
                            .and_then(|v| v.as_str())
                    })
                    .unwrap_or("");
                let short: String = async_target
                    .unwrap_or_else(|| target.chars().take(48).collect());
                let verb = match tc.name.as_str() {
                    "shell" | "bash" | "bash_session" => "正在执行命令",
                    "browser_agent" => "正在使用浏览器子代理",
                    "computer_agent" => "正在使用桌面操控子代理",
                    "coding_agent" => "正在后台运行编码子代理",
                    "await_task" => "正在等待后台任务",
                    "task_output" => "正在读取任务输出",
                    "cancel_task" => "正在停止后台任务",
                    "Edit" => "正在编辑文件",
                    "apply_patch" => "正在应用补丁",
                    "Write" => "正在写入文件",
                    "Read" => "正在读取文件",
                    "Grep" => "正在检索代码",
                    "Glob" => "正在查找文件",
                    "write_artifact" => "正在保存工作产物",
                    "read_artifact" => "正在读取工作产物",
                    other => other,
                };
                return if short.is_empty() {
                    format!("{verb}…")
                } else {
                    format!("{verb}: {short}")
                };
            }
            if turn.partial {
                if turn.has_text() {
                    return "正在撰写结论与代码说明…".into();
                }
                if turn.has_thinking() {
                    return "正在推理与规划改动…".into();
                }
            }
        }
        "正在分析任务与仓库上下文…".into()
    }

    pub fn apply_event(&mut self, event: &EventView) {
        self.apply_events([event]);
    }

    /// Preserve event ordering, ID dedup, usage and tool updates. Only defer the
    /// derived Markdown blocks; a reset or canonical event can move/remove turns.
    pub fn apply_events<'a>(&mut self, events: impl IntoIterator<Item = &'a EventView>) {
        let mut dirty = PendingMarkdown::new();
        for event in events {
            if !event.partial || event.reset {
                self.flush_markdown(&mut dirty);
            }
            self.apply_one(event, &mut dirty);
        }
        self.flush_markdown(&mut dirty);
    }

    fn flush_markdown(&mut self, dirty: &mut PendingMarkdown) {
        for ((turn, segment), start) in dirty.drain() {
            match &mut self.turns[turn].segments[segment] {
                TurnSegment::Thinking(doc) | TurnSegment::Text(doc) => doc.parse_from(start),
                _ => unreachable!("only markdown segments are buffered"),
            }
        }
    }

    fn apply_one(&mut self, event: &EventView, dirty: &mut PendingMarkdown) {
        if event.reset && event.partial && event.response_id.is_empty() {
            return;
        }
        // Stamp every affected response with the same revision, even for
        // a batch of parallel results or a partial replaced in place.
        let structural = self.last_structural_revision;
        self.bump_revision();
        // ADK reuses the final event ID for every delta in a streamed response.
        // Only canonical snapshots enter the dedup set; otherwise the first
        // thinking token suppresses all remaining deltas and the final answer.
        if !event.id.is_empty() {
            if self.seen_event_ids.contains(&event.id) {
                self.reconcile_stored_compaction(event);
                return;
            }
            if !event.partial {
                self.seen_event_ids.insert(event.id.clone());
            }
        }

        if !event.partial {
            self.can_compact = None;
        }

        // Stream retry reset: remove ONLY the partial preview with the same responseId.
        if event.reset && event.partial {
            self.drop_partial_response(&event.response_id);
            return;
        }

        // Tool results attach to their originating tool_call by (invocationId, callId).
        let is_pure_tool_response = !event.partial
            && !event.parts.is_empty()
            && event.parts.iter().all(|p| p.part_type == "tool_result")
            && event.error.is_none();

        if is_pure_tool_response {
            self.apply_tool_results(&event.invocation_id, &event.parts);
            return;
        }

        if event.partial {
            if self.apply_partial(event, dirty) {
                self.last_structural_revision = structural;
            }
        } else {
            self.apply_canonical(event);
        }
    }

    fn reconcile_stored_compaction(&mut self, event: &EventView) {
        if event.partial || event.response_id.is_empty() {
            return;
        }
        let Some(part) = event
            .parts
            .iter()
            .find(|part| part.part_type == "compaction" && part.status == "completed")
        else {
            return;
        };
        let Some(turn) = self.turns.iter_mut().find(|turn| {
            turn.event_id == event.id
                && turn
                    .compaction
                    .as_ref()
                    .is_some_and(|c| c.status == "completed")
        }) else {
            return;
        };

        // Keep the persisted turn in place; replay links it to the live attempt.
        turn.response_id.clone_from(&event.response_id);
        if !event.invocation_id.is_empty() {
            turn.invocation_id.clone_from(&event.invocation_id);
        }
        if let Some(stored) = turn.compaction.as_mut() {
            let live = CompactionStatusItem::from_part(part);
            if stored.summary.is_empty() {
                stored.summary = live.summary;
            }
            stored.trigger = live.trigger.or(stored.trigger.take());
            stored.budget_before = live.budget_before.or(stored.budget_before);
            stored.budget_after = live.budget_after.or(stored.budget_after);
            stored.event_count = live.event_count.or(stored.event_count);
        }
        self.drop_partial_response(&event.response_id);
    }

    fn drop_partial_response(&mut self, response_id: &str) {
        if let Some(idx) = self.partial_by_response.remove(response_id)
            && self.turns.get(idx).is_some_and(|turn| turn.partial)
        {
            self.turns.remove(idx);
            self.rebuild_indices();
        }
    }

    /// History contains successful checkpoints but not in-flight or failed
    /// attempts. Reconnecting can replay those *after* their successor was
    /// already loaded. Only splice the transient notice, never sort history.
    fn push_turn(&mut self, turn: DisplayTurn) -> usize {
        let idx = self.turns.len();
        if turn.segments.is_empty()
            && turn
                .compaction
                .as_ref()
                .is_some_and(|c| matches!(c.status.as_str(), "compacting" | "failed"))
            && !turn.invocation_id.is_empty()
            && let Some(at) = self.turns.iter().position(|other| {
                if other.invocation_id != turn.invocation_id {
                    return false;
                }
                // Attempt IDs end in the journal revision. Prefer it to
                // wall time for retries, including same-millisecond events.
                if other.is_compaction()
                    && let Some((prefix, rev)) = turn.response_id.rsplit_once(':')
                    && let Some((other_prefix, other_rev)) = other.response_id.rsplit_once(':')
                    && prefix == other_prefix
                    && let (Ok(a), Ok(b)) = (rev.parse::<u64>(), other_rev.parse::<u64>())
                {
                    return b > a;
                }
                // User steers have no response ID. The daemon stamps both
                // the stream and the journal in UTC.
                matches!(
                    (turn.timestamp.strip_suffix('Z'), other.timestamp.strip_suffix('Z')),
                    (Some(a), Some(b)) if b > a
                )
            })
        {
            self.turns.insert(at, turn);
            self.rebuild_indices();
            return at;
        }
        self.turns.push(turn);
        idx
    }

    fn apply_partial(&mut self, event: &EventView, dirty: &mut PendingMarkdown) -> bool {
        if !event.response_id.is_empty()
            && event
                .parts
                .iter()
                .any(|part| part.part_type == "compaction")
            && self.turns.iter().any(|turn| {
                !turn.partial && turn.response_id == event.response_id && turn.is_compaction()
            })
        {
            return false;
        }
        let resp_key = response_identity(event);
        if let Some(&idx) = self.partial_by_response.get(&resp_key)
            && idx < self.turns.len()
            && self.turns[idx].partial
        {
            let last = idx + 1 == self.turns.len();
            let turn = &mut self.turns[idx];
            let append = last
                && !turn.is_user()
                && !turn.is_compaction()
                && event.error.is_none()
                && turn.error.is_none()
                && event.usage.is_none()
                && !event.parts.is_empty()
                && event.parts.iter().all(|p| p.part_type == "text")
                && matches!(turn.segments.last(), Some(TurnSegment::Text(doc)) if !doc.raw_text().trim_start().is_empty());
            turn.activity_revision = self.revision;
            apply_parts_incremental(turn, idx, &event.parts, dirty);
            if event.usage.is_some() {
                turn.usage = event.usage.clone();
            }
            if event.error.is_some() {
                turn.error = event.error.clone();
            }
            return append;
        }
        let mut turn = DisplayTurn::new(event, format!("partial:{resp_key}"), self.revision);
        let idx = self.turns.len();
        apply_parts_incremental(&mut turn, idx, &event.parts, dirty);
        if turn.is_compaction() && turn.segments.is_empty() {
            // A replayed notice can shift the indices of buffered text.
            self.flush_markdown(dirty);
        }
        let inserted = self.push_turn(turn);
        self.partial_by_response.insert(resp_key, inserted);
        false
    }

    fn apply_canonical(&mut self, event: &EventView) {
        let resp_key = response_identity(event);
        let mut canonical = DisplayTurn::new(
            event,
            if !event.id.is_empty() {
                format!("event:{}", event.id)
            } else {
                format!("canonical:{resp_key}:{}", self.turns.len())
            },
            self.revision,
        );
        canonical.partial = false;

        enum PendingSegment {
            HostedTools(std::ops::Range<usize>),
            Thinking(String),
            ToolCalls(std::ops::Range<usize>),
            Text(String),
        }

        let mut tool_results_inline = Vec::new();
        let mut raw_segments: Vec<PendingSegment> = Vec::new();
        let is_user = canonical.is_user();
        for part in &event.parts {
            match part.part_type.as_str() {
                "thinking" => {
                    if !is_user && !part.text.is_empty() {
                        if let Some(PendingSegment::Thinking(buf)) = raw_segments.last_mut() {
                            buf.push_str(&part.text);
                        } else {
                            raw_segments.push(PendingSegment::Thinking(part.text.clone()));
                        }
                    }
                }
                "text" => {
                    if !part.text.is_empty() {
                        if is_user {
                            canonical.user_text.push_str(&part.text);
                        } else if let Some(PendingSegment::Text(buf)) = raw_segments.last_mut() {
                            buf.push_str(&part.text);
                        } else {
                            raw_segments.push(PendingSegment::Text(part.text.clone()));
                        }
                    }
                }
                "image" => canonical.images.push(ImageAttachmentView {
                    name: part.name.clone(),
                    mime_type: part.mime_type.clone(),
                    url: part.url.clone(),
                }),
                "file" => canonical.files.push(FileAttachmentView {
                    name: part.name.clone(),
                    mime_type: part.mime_type.clone(),
                    url: part.url.clone(),
                }),
                "tool_call" => {
                    let tool_idx = canonical.tool_calls.len();
                    canonical
                        .tool_calls
                        .push(ToolCallItem::from_part(&event.invocation_id, part));
                    if let Some(PendingSegment::ToolCalls(range)) = raw_segments.last_mut()
                        && range.end == tool_idx
                        && !standalone_work_call(&part.name)
                        && !standalone_work_call(&canonical.tool_calls[range.start].name)
                    {
                        range.end += 1;
                    } else {
                        raw_segments.push(PendingSegment::ToolCalls(tool_idx..tool_idx + 1));
                    }
                }
                "tool_result" => tool_results_inline.push(part.clone()),
                "hosted_tool_status" => {
                    let prev_len = canonical.hosted_tools.len();
                    upsert_hosted_tool(&mut canonical.hosted_tools, part);
                    if canonical.hosted_tools.len() > prev_len {
                        if let Some(PendingSegment::HostedTools(range)) = raw_segments.last_mut() {
                            if range.end == prev_len {
                                range.end += 1;
                            } else {
                                raw_segments
                                    .push(PendingSegment::HostedTools(prev_len..prev_len + 1));
                            }
                        } else {
                            raw_segments.push(PendingSegment::HostedTools(prev_len..prev_len + 1));
                        }
                    }
                }
                "compaction" => {
                    canonical.compaction = Some(CompactionStatusItem::from_part(part));
                }
                _ => {}
            }
        }
        canonical.segments = raw_segments
            .into_iter()
            .map(|seg| match seg {
                PendingSegment::HostedTools(range) => TurnSegment::HostedTools(range),
                PendingSegment::Thinking(text) => {
                    TurnSegment::Thinking(IncrementalMarkdownDoc::from_complete(&text))
                }
                PendingSegment::ToolCalls(range) => TurnSegment::ToolCalls(range),
                PendingSegment::Text(text) => {
                    TurnSegment::Text(IncrementalMarkdownDoc::from_complete(&text))
                }
            })
            .collect();

        // Replace matching partial preview in place if present.
        if let Some(prev_idx) = self.partial_by_response.remove(&resp_key)
            && prev_idx < self.turns.len()
            && self.turns[prev_idx].partial
        {
            // Preserve hosted tool completion indicators and their streamed
            // position relative to prose when canonical omits them.
            reconcile_hosted_tool_segments(&mut canonical, &self.turns[prev_idx]);
            self.turns[prev_idx] = canonical;
            self.register_turn_tools(prev_idx);
            if !tool_results_inline.is_empty() {
                self.apply_tool_results(&event.invocation_id, &tool_results_inline);
            }
            return;
        }

        let has_visible = canonical.has_thinking()
            || canonical.has_text()
            || !canonical.images.is_empty()
            || !canonical.files.is_empty()
            || !canonical.tool_calls.is_empty()
            || !canonical.hosted_tools.is_empty()
            || canonical.compaction.is_some()
            || canonical.error.is_some();

        let has_assistant_usage =
            !canonical.is_user() && canonical.usage.as_ref().is_some_and(UsageView::has_tokens);
        if has_visible || has_assistant_usage {
            let idx = self.push_turn(canonical);
            self.register_turn_tools(idx);
        }
        if !tool_results_inline.is_empty() {
            self.apply_tool_results(&event.invocation_id, &tool_results_inline);
        }
    }

    /// Update the badge only. The actual FunctionResponse remains the original receipt.
    pub fn apply_background_status(&mut self, task: &crate::api::types::AsyncTaskView) -> bool {
        if self.session_id != task.session_id { return false; }
        let key = (task.invocation_id.clone(), task.call_id.clone());
        let Some(&(turn_idx, tool_idx)) = self.tool_index.get(&key) else { return false };
        let turn = &mut self.turns[turn_idx];
        let tool = &mut turn.tool_calls[tool_idx];
        if tool.is_subagent()
            || tool.background_status == Some(task.label())
            || tool.background_task_id() != Some(task.task_id.as_str())
        {
            return false;
        }
        tool.background_status = Some(task.label());
        turn.activity_revision = self.revision.wrapping_add(1);
        self.bump_revision();
        true
    }

    pub fn active_subagent_ids(&self) -> Vec<String> {
        self.turns
            .iter()
            .flat_map(|turn| &turn.tool_calls)
            .filter_map(ToolCallItem::active_background_subagent_task_id)
            .map(str::to_owned)
            .collect()
    }

    fn find_subagent_update(
        &self,
        invocation_id: &str,
        call_id: &str,
        task_id: Option<&str>,
    ) -> Option<&SubagentTaskUpdate> {
        if let Some(tid) = task_id.filter(|s| !s.is_empty())
            && let Some(u) = self.subagent_updates_by_task.get(tid)
        {
            return Some(u);
        }
        if !call_id.is_empty() {
            if !invocation_id.is_empty()
                && let Some(u) = self
                    .subagent_updates_by_call
                    .get(&(invocation_id.to_string(), call_id.to_string()))
            {
                return Some(u);
            }
            if let Some(u) = self.subagent_updates_by_call.values().find(|u| {
                u.call_id == call_id
                    && (invocation_id.is_empty()
                        || u.invocation_id.is_empty()
                        || u.invocation_id == invocation_id)
            }) {
                return Some(u);
            }
        }
        None
    }

    fn apply_cached_update_to_tool(tool: &mut ToolCallItem, update: &SubagentTaskUpdate) -> bool {
        if !tool.is_subagent() {
            return false;
        }
        let current = tool.result.as_ref();
        if current
            .and_then(|r| r["task_id"].as_str())
            .is_some_and(|id| id != update.task_id)
            || (!update.completed && tool.active_background_subagent_task_id().is_none()
                && (tool.name != "coding_agent" || tool.completed))
        {
            return false;
        }
        // A replay with a terminal result is authoritative, including expiration.
        if current.is_some_and(|r| r["completed"] == true) {
            return false;
        }
        let revision = current.and_then(|r| r["revision"].as_u64()).unwrap_or(0);
        if !update.completed {
            if revision > update.revision {
                return false;
            }
            // Progress may advance between two commits of the task status.
            if revision == update.revision
                && let (Some(prev), Some(incoming)) = (current, update.result.as_ref())
                && prev["steps"].as_u64().unwrap_or_default()
                    > incoming["steps"].as_u64().unwrap_or_default()
            {
                return false;
            }
        }
        let mut next = update
            .result
            .clone()
            .or_else(|| tool.result.clone())
            .unwrap_or_else(|| serde_json::json!({}));
        let Some(map) = next.as_object_mut() else {
            return false;
        };
        if let Some(id) = update.subagent_session_id.as_deref().filter(|id| !id.is_empty())
            .or_else(|| map.get("subagent_session_id")?.as_str())
            .or_else(|| current?["subagent_session_id"].as_str())
        {
            map.insert("subagent_session_id".into(), Value::String(id.to_owned()));
        }
        map.remove("notification");
        map.insert("task_id".into(), Value::String(update.task_id.clone()));
        map.insert("status".into(), Value::String(update.status.clone()));
        map.insert("background".into(), Value::Bool(true));
        map.insert("completed".into(), Value::Bool(update.completed));
        map.insert("revision".into(), Value::from(update.revision));
        if tool.completed && current == Some(&next) && tool.background_status.is_none() {
            return false;
        }
        tool.result = Some(next);
        tool.completed = true;
        tool.background_status = None;
        true
    }

    /// Preserves fresher live subagent updates (especially terminal completions)
    /// when a session replay snapshot arrives for the same session.
    pub fn merge_subagent_task_updates_from(&mut self, previous: &Self) {
        if self.session_id.is_empty() || self.session_id != previous.session_id {
            return;
        }
        for update in previous.subagent_updates_by_task.values() {
            self.apply_subagent_task_update(update.clone());
        }
    }

    pub fn apply_subagent_task_update(&mut self, update: SubagentTaskUpdate) -> bool {
        if update.session_id != self.session_id || update.task_id.is_empty() {
            return false;
        }
        let invocation_id = update.invocation_id.as_str();
        let call_id = update.call_id.as_str();
        let task_id = update.task_id.as_str();
        if self
            .subagent_updates_by_task
            .get(task_id)
            .is_some_and(|previous| {
                !update.completed && (previous.completed || previous.revision > update.revision)
            })
        {
            return false;
        }
        if !call_id.is_empty() {
            self.subagent_updates_by_call.insert(
                (invocation_id.to_string(), call_id.to_string()),
                update.clone(),
            );
        }
        self.subagent_updates_by_task
            .insert(task_id.to_string(), update.clone());
        let target = if !invocation_id.is_empty() && !call_id.is_empty() {
            self.tool_index
                .get(&(invocation_id.to_string(), call_id.to_string()))
                .copied()
        } else {
            None
        }
        .or_else(|| {
            self.turns.iter().enumerate().rev().find_map(|(ti, turn)| {
                turn.tool_calls
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(ci, tc)| {
                        let by_call = !call_id.is_empty()
                            && tc.call_id == call_id
                            && (invocation_id.is_empty() || tc.invocation_id == invocation_id);
                        let by_task = tc.active_background_subagent_task_id() == Some(task_id);
                        (by_call || by_task).then_some((ti, ci))
                    })
            })
        });
        let Some((turn_idx, tool_idx)) = target else {
            return false;
        };
        let turn = &mut self.turns[turn_idx];
        let tool = &mut turn.tool_calls[tool_idx];
        if Self::apply_cached_update_to_tool(tool, &update) {
            turn.activity_revision = self.revision.wrapping_add(1);
            self.bump_revision();
            return true;
        }
        false
    }

    /// Applies an early per-tool completion notification emitted while sibling
    /// parallel tool calls (such as browser_agent/computer_agent) are still running.
    /// The subsequent canonical merged tool_result event overwrites with full data.
    pub fn apply_early_tool_result(
        &mut self,
        invocation_id: &str,
        call_id: &str,
        result: Option<serde_json::Value>,
    ) -> bool {
        if call_id.is_empty() {
            return false;
        }
        if !invocation_id.is_empty() {
            let key = (invocation_id.to_string(), call_id.to_string());
            if let Some(&(turn_idx, tool_idx)) = self.tool_index.get(&key)
                && let Some(turn) = self.turns.get_mut(turn_idx)
                && let Some(tool) = turn.tool_calls.get_mut(tool_idx)
            {
                if !tool.completed {
                    if result.is_some() {
                        tool.result = result;
                    }
                    tool.completed = true;
                    turn.activity_revision = self.revision.wrapping_add(1);
                    self.bump_revision();
                    return true;
                }
                return false;
            }
        }
        for turn in self.turns.iter_mut().rev() {
            for tool in turn.tool_calls.iter_mut() {
                if tool.call_id == call_id {
                    if !tool.completed {
                        if result.is_some() {
                            tool.result = result;
                        }
                        tool.completed = true;
                        turn.activity_revision = self.revision.wrapping_add(1);
                        self.bump_revision();
                        return true;
                    }
                    return false;
                }
            }
        }
        false
    }

    fn apply_tool_results(&mut self, invocation_id: &str, parts: &[EventPart]) {
        for part in parts {
            if part.part_type != "tool_result" {
                continue;
            }
            let key = (invocation_id.to_string(), part.call_id.clone());
            let target = self.tool_index.get(&key).copied().or_else(|| {
                self.turns.iter().enumerate().rev().find_map(|(ti, turn)| {
                    turn.tool_calls
                        .iter()
                        .enumerate()
                        .find_map(|(ci, tool)| {
                            (!part.call_id.is_empty() && tool.call_id == part.call_id)
                                .then_some((ti, ci))
                        })
                })
            });
            let Some((turn_idx, tool_idx)) = target else {
                continue;
            };
            let incoming_receipt = part
                .result
                .as_ref()
                .is_some_and(is_active_background_receipt);
            let incoming_task_id = part
                .result
                .as_ref()
                .and_then(extract_receipt_task_id)
                .map(str::to_owned);
            let cached = {
                let tool = &self.turns[turn_idx].tool_calls[tool_idx];
                if tool.is_subagent() && incoming_receipt {
                    self.find_subagent_update(
                        &tool.invocation_id,
                        &tool.call_id,
                        incoming_task_id.as_deref(),
                    )
                    .cloned()
                } else {
                    None
                }
            };
            if let Some(turn) = self.turns.get_mut(turn_idx)
                && let Some(tool) = turn.tool_calls.get_mut(tool_idx)
            {
                // Never let a late receipt overwrite an already-applied terminal subagent result.
                if tool.is_subagent()
                    && incoming_receipt
                    && tool.completed
                    && tool.active_background_subagent_task_id().is_none()
                {
                    continue;
                }
                tool.result = part.result.clone();
                tool.completed = true;
                if let Some(update) = cached.as_ref() {
                    Self::apply_cached_update_to_tool(tool, update);
                }
                turn.activity_revision = self.revision;
            }
        }
    }

    fn register_turn_tools(&mut self, turn_idx: usize) {
        let mut pending_updates: Vec<(usize, SubagentTaskUpdate)> = Vec::new();
        if let Some(turn) = self.turns.get(turn_idx) {
            for (tool_idx, tool) in turn.tool_calls.iter().enumerate() {
                if !tool.call_id.is_empty() {
                    self.tool_index.insert(
                        (tool.invocation_id.clone(), tool.call_id.clone()),
                        (turn_idx, tool_idx),
                    );
                    if tool.is_subagent()
                        && let Some(update) =
                            self.find_subagent_update(&tool.invocation_id, &tool.call_id, None)
                        && (update.completed || tool.name == "coding_agent")
                    {
                        pending_updates.push((tool_idx, update.clone()));
                    }
                }
            }
        }
        if !pending_updates.is_empty()
            && let Some(turn) = self.turns.get_mut(turn_idx)
        {
            for (tool_idx, update) in pending_updates {
                if let Some(tool) = turn.tool_calls.get_mut(tool_idx) {
                    Self::apply_cached_update_to_tool(tool, &update);
                }
            }
            turn.activity_revision = self.revision;
        }
    }

    fn rebuild_indices(&mut self) {
        self.partial_by_response.clear();
        for (idx, turn) in self.turns.iter().enumerate() {
            if turn.partial {
                let key = if !turn.response_id.is_empty() {
                    turn.response_id.clone()
                } else {
                    format!("{}|{}", turn.invocation_id, turn.author)
                };
                self.partial_by_response.insert(key, idx);
            }
        }
        self.rebuild_tool_index();
    }

    fn rebuild_tool_index(&mut self) {
        self.tool_index.clear();
        for (turn_idx, turn) in self.turns.iter().enumerate() {
            for (tool_idx, tool) in turn.tool_calls.iter().enumerate() {
                if !tool.call_id.is_empty() {
                    self.tool_index.insert(
                        (tool.invocation_id.clone(), tool.call_id.clone()),
                        (turn_idx, tool_idx),
                    );
                }
            }
        }
    }
}

fn response_identity(event: &EventView) -> String {
    if !event.response_id.is_empty() {
        event.response_id.clone()
    } else {
        format!("{}|{}", event.invocation_id, event.author)
    }
}

fn apply_parts_incremental(
    turn: &mut DisplayTurn,
    idx: usize,
    parts: &[EventPart],
    dirty: &mut PendingMarkdown,
) {
    let is_user = turn.is_user();
    for part in parts {
        match part.part_type.as_str() {
            "thinking" | "text" if !part.text.is_empty() => {
                let thinking = part.part_type == "thinking";
                if is_user {
                    if !thinking {
                        turn.user_text.push_str(&part.text);
                    }
                    continue;
                }
                if !matches!(
                    (thinking, turn.segments.last()),
                    (true, Some(TurnSegment::Thinking(_))) | (false, Some(TurnSegment::Text(_)))
                ) {
                    let doc = IncrementalMarkdownDoc::new();
                    turn.segments.push(if thinking {
                        TurnSegment::Thinking(doc)
                    } else {
                        TurnSegment::Text(doc)
                    });
                }
                let segment = turn.segments.len() - 1;
                let (TurnSegment::Thinking(doc) | TurnSegment::Text(doc)) =
                    &mut turn.segments[segment]
                else {
                    unreachable!()
                };
                dirty.entry((idx, segment)).or_insert(doc.raw_text().len());
                doc.append_unparsed(&part.text);
            }
            "hosted_tool_status" => {
                let prev_len = turn.hosted_tools.len();
                upsert_hosted_tool(&mut turn.hosted_tools, part);
                if turn.hosted_tools.len() > prev_len {
                    if let Some(TurnSegment::HostedTools(range)) = turn.segments.last_mut() {
                        if range.end == prev_len {
                            range.end += 1;
                        } else {
                            turn.segments
                                .push(TurnSegment::HostedTools(prev_len..prev_len + 1));
                        }
                    } else {
                        turn.segments
                            .push(TurnSegment::HostedTools(prev_len..prev_len + 1));
                    }
                }
            }
            "compaction" => {
                turn.compaction = Some(CompactionStatusItem::from_part(part));
            }
            "tool_call" => {
                let tool_idx = turn.tool_calls.len();
                turn.tool_calls
                    .push(ToolCallItem::from_part(&turn.invocation_id, part));
                if let Some(TurnSegment::ToolCalls(range)) = turn.segments.last_mut()
                    && range.end == tool_idx
                    && !standalone_work_call(&part.name)
                    && !standalone_work_call(&turn.tool_calls[range.start].name)
                {
                    range.end += 1;
                } else {
                    turn.segments
                        .push(TurnSegment::ToolCalls(tool_idx..tool_idx + 1));
                }
            }
            _ => {}
        }
    }
}

fn reconcile_hosted_tool_segments(canonical: &mut DisplayTurn, prev: &DisplayTurn) {
    if !canonical.hosted_tools.is_empty() || prev.hosted_tools.is_empty() {
        return;
    }
    canonical.hosted_tools = prev.hosted_tools.clone();

    let mut prev_hosted_positions = Vec::new();
    let mut thinking_before = 0usize;
    let mut tools_before = 0usize;
    let mut text_bytes_before = 0usize;
    let mut saw_non_hosted = false;
    for seg in &prev.segments {
        match seg {
            TurnSegment::HostedTools(range) if !range.is_empty() => {
                prev_hosted_positions.push((
                    range.clone(),
                    saw_non_hosted,
                    thinking_before,
                    tools_before,
                    text_bytes_before,
                ));
            }
            TurnSegment::Thinking(doc) if !doc.raw_text().is_empty() => {
                thinking_before += 1;
                saw_non_hosted = true;
            }
            TurnSegment::ToolCalls(range) if !range.is_empty() => {
                tools_before += range.len();
                saw_non_hosted = true;
            }
            TurnSegment::Text(doc) if !doc.raw_text().is_empty() => {
                text_bytes_before += doc.raw_text().len();
                saw_non_hosted = true;
            }
            _ => {}
        }
    }

    if prev_hosted_positions.is_empty() {
        canonical
            .segments
            .insert(0, TurnSegment::HostedTools(0..canonical.hosted_tools.len()));
        return;
    }

    let mut leading_inserted = 0usize;
    for (range, saw_non_hosted, want_thinking, want_tools, want_text_bytes) in prev_hosted_positions
    {
        if !saw_non_hosted {
            canonical
                .segments
                .insert(leading_inserted, TurnSegment::HostedTools(range));
            leading_inserted += 1;
            continue;
        }
        // Insert only at whole segment boundaries so we never split inside a Markdown
        // link, fenced code block, or citation-rewritten paragraph.
        let mut cur_thinking = 0usize;
        let mut cur_tools = 0usize;
        let mut cur_text_bytes = 0usize;
        let mut insert_at = canonical.segments.len();

        for (idx, seg) in canonical.segments.iter().enumerate() {
            if cur_thinking >= want_thinking
                && cur_tools >= want_tools
                && cur_text_bytes >= want_text_bytes
            {
                insert_at = idx;
                break;
            }
            match seg {
                TurnSegment::Thinking(doc) if !doc.raw_text().is_empty() => {
                    cur_thinking += 1;
                }
                TurnSegment::ToolCalls(r) => {
                    cur_tools += r.len();
                }
                TurnSegment::Text(doc) if !doc.raw_text().is_empty() => {
                    cur_text_bytes += doc.raw_text().len();
                }
                _ => {}
            }
        }

        canonical
            .segments
            .insert(insert_at, TurnSegment::HostedTools(range));
    }
}

fn upsert_hosted_tool(list: &mut Vec<HostedToolStatusItem>, part: &EventPart) {
    if let Some(existing) = list.iter_mut().find(|item| item.call_id == part.call_id) {
        existing.status = part.status.clone();
        if !part.name.is_empty() {
            existing.name = part.name.clone();
        }
    } else {
        list.push(HostedToolStatusItem {
            call_id: part.call_id.clone(),
            name: part.name.clone(),
            status: part.status.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_event(
        id: &str,
        resp_id: &str,
        inv_id: &str,
        author: &str,
        partial: bool,
        reset: bool,
        parts: Vec<EventPart>,
    ) -> EventView {
        EventView {
            id: id.into(),
            response_id: resp_id.into(),
            invocation_id: inv_id.into(),
            author: author.into(),
            mode: None,
            partial,
            reset,
            timestamp: "2026-12-03T00:00:00Z".into(),
            parts,
            usage: None,
            error: None,
        }
    }

    fn text_part(t: &str) -> EventPart {
        EventPart {
            part_type: "text".into(),
            text: t.into(),
            name: String::new(),
            call_id: String::new(),
            status: String::new(),
            args: None,
            result: None,
            data: String::new(),
            url: String::new(),
            mime_type: String::new(),
            width: 0,
            height: 0,
        }
    }

    fn thinking_part(t: &str) -> EventPart {
        EventPart {
            part_type: "thinking".into(),
            text: t.into(),
            ..text_part("")
        }
    }

    #[test]
    fn batch_flushes_once_per_segment_and_preserves_event_boundaries() {
        let mut vm = SessionViewModel::new("batch");
        let partial = |id, part| make_event(id, id, "i", "assistant", true, false, vec![part]);
        let mut a = partial("a", text_part("你"));
        a.usage = Some(UsageView {
            total_tokens: 17,
            ..Default::default()
        });
        vm.apply_events(&[
            a,
            partial("b", text_part("另一条")),
            partial("a", text_part("好")),
            partial("a", thinking_part("考虑")),
            partial("a", thinking_part("中")),
            partial("a", text_part("后续")),
        ]);
        assert_eq!(vm.revision(), 6);
        assert_eq!(vm.turns[0].usage.as_ref().unwrap().total_tokens, 17);
        let [
            TurnSegment::Text(first),
            TurnSegment::Thinking(thinking),
            TurnSegment::Text(last),
        ] = vm.turns[0].segments.as_slice()
        else {
            panic!()
        };
        for (doc, text) in [(first, "你好"), (thinking, "考虑中"), (last, "后续")] {
            assert_eq!(doc.stream_flushes, 1);
            assert_eq!(
                doc.tail_blocks(),
                crate::markdown::incremental::parse_blocks(text)
            );
        }
        vm.apply_events(&[
            partial("b", text_part("回复")),
            make_event("a", "a", "i", "assistant", true, true, vec![]),
            partial("b", text_part("。")),
            partial("a", text_part("重试")),
            make_event(
                "a",
                "a",
                "i",
                "assistant",
                false,
                false,
                vec![text_part("最终")],
            ),
        ]);
        let TurnSegment::Text(doc) = &vm.turns[0].segments[0] else {
            panic!()
        };
        assert_eq!(doc.raw_text(), "另一条回复。");
        assert!(!vm.turns[1].partial);
    }

    #[test]
    fn tail_revision_stops_at_non_tail_and_structural_changes() {
        let mut vm = SessionViewModel::new("batch");
        let delta = |id, part| make_event(id, id, "i", "assistant", true, false, vec![part]);
        vm.apply_events(&[delta("a", text_part("A")), delta("b", text_part(" "))]);
        let blank = vm.revision();
        vm.apply_event(&delta("b", text_part("B")));
        assert!(!vm.only_tail_text_since(blank));
        let first = vm.revision();
        vm.apply_events(&[delta("b", text_part("1")), delta("b", text_part("2"))]);
        assert!(vm.only_tail_text_since(first));
        vm.apply_events(&[delta("a", text_part("older")), delta("b", text_part("3"))]);
        assert!(!vm.only_tail_text_since(first));
        assert!(vm.only_tail_text_since(vm.revision() - 1));
        let last = vm.revision();
        vm.apply_events(&[
            delta("b", thinking_part("思考")),
            delta("b", text_part("新段")),
        ]);
        assert!(!vm.only_tail_text_since(last));
    }

    #[test]
    fn streams_shared_event_id_through_reset_and_canonical_snapshot() {
        let mut vm = SessionViewModel::new("shared-id");
        for part in [
            thinking_part("The"),
            thinking_part(" user"),
            text_part("你"),
            text_part("好"),
        ] {
            vm.apply_event(&make_event(
                "e1",
                "R1",
                "inv1",
                "assistant",
                true,
                false,
                vec![part],
            ));
        }
        assert_eq!(vm.turns.len(), 1);
        assert_eq!(vm.turns[0].raw_thinking(), "The user");
        assert_eq!(vm.turns[0].raw_text(), "你好");

        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            true,
            vec![],
        ));
        assert!(vm.turns.is_empty());
        for text in ["哈", "哈"] {
            vm.apply_event(&make_event(
                "e1",
                "R1",
                "inv1",
                "assistant",
                true,
                false,
                vec![text_part(text)],
            ));
        }
        assert_eq!(vm.turns[0].raw_text(), "哈哈");

        let canonical = make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            false,
            false,
            vec![thinking_part("完整思考"), text_part("完整回答")],
        );
        vm.apply_event(&canonical);
        vm.apply_event(&canonical);
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("迟到片段")],
        ));
        assert_eq!(vm.turns.len(), 1);
        assert!(!vm.turns[0].partial);
        assert_eq!(vm.turns[0].raw_thinking(), "完整思考");
        assert_eq!(vm.turns[0].raw_text(), "完整回答");
    }

    #[test]
    fn handles_partial_reset_retry_canonical_replacement_and_dedup() {
        let mut live = SessionViewModel::new("s1");

        let user_ev = make_event(
            "e1",
            "",
            "inv1",
            "user",
            false,
            false,
            vec![text_part("你好")],
        );
        live.apply_event(&user_ev);
        // Duplicate event ID must be ignored.
        live.apply_event(&user_ev);

        // First attempt produces partial draft, then resets on retry.
        live.apply_event(&make_event(
            "p1",
            "R1",
            "inv1",
            "tuka_general_agent",
            true,
            false,
            vec![text_part("失败草稿")],
        ));
        assert_eq!(live.turns.len(), 2);
        assert_eq!(live.turns[1].raw_text(), "失败草稿");

        live.apply_event(&make_event(
            "r1",
            "R1",
            "inv1",
            "tuka_general_agent",
            true,
            true,
            vec![],
        ));
        assert_eq!(
            live.turns.len(),
            1,
            "reset must drop only the partial preview and keep user turn"
        );

        // Second attempt streams hosted search status + thinking + text, then canonical snapshot.
        live.apply_event(&make_event(
            "p2",
            "R1",
            "inv1",
            "tuka_general_agent",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws_1".into(),
                status: "searching".into(),
                ..text_part("")
            }],
        ));
        live.apply_event(&make_event(
            "p3",
            "R1",
            "inv1",
            "tuka_general_agent",
            true,
            false,
            vec![
                EventPart {
                    part_type: "hosted_tool_status".into(),
                    name: "web_search".into(),
                    call_id: "ws_1".into(),
                    status: "completed".into(),
                    ..text_part("")
                },
                thinking_part("分析中"),
                text_part("重新"),
            ],
        ));
        live.apply_event(&make_event(
            "p4",
            "R1",
            "inv1",
            "tuka_general_agent",
            true,
            false,
            vec![text_part("生成成功")],
        ));

        let canonical = make_event(
            "c1",
            "R1",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![thinking_part("分析中"), text_part("重新生成成功")],
        );
        live.apply_event(&canonical);

        assert_eq!(live.turns.len(), 2);
        assert!(!live.turns[1].partial);
        assert_eq!(live.turns[1].raw_thinking(), "分析中");
        assert_eq!(live.turns[1].raw_text(), "重新生成成功");
        assert_eq!(live.turns[1].hosted_tools.len(), 1);
        assert_eq!(live.turns[1].hosted_tools[0].status, "completed");

        // Replay equivalence against persisted non-partial events.
        let replay = SessionViewModel::from_replay(
            "s1".into(),
            "测试".into(),
            "deepseek".into(),
            "".into(),
            false,
            &[user_ev, canonical],
        );
        assert_eq!(replay.turns.len(), live.turns.len());
        assert_eq!(replay.turns[1].raw_text(), live.turns[1].raw_text());
        assert_eq!(replay.turns[1].raw_thinking(), live.turns[1].raw_thinking());
    }

    #[test]
    fn work_artifacts_track_document_versions_and_independent_latest_todos() {
        let mut vm = SessionViewModel::new("artifacts");
        let doc = |artifact_id: &str, rev: u64, kind: &str| {
            let id = format!("{artifact_id}-{kind}-{rev}");
            let args = json!({"type":kind,"title":"Title","content":"# Full Markdown"});
            let result = json!({"artifact_id":artifact_id,"revision":rev,"file_path":format!("/测试 files/v{rev}.md")});
            make_event(
                &id,
                &id,
                &id,
                "assistant",
                false,
                false,
                vec![
                    EventPart {
                        part_type: "tool_call".into(),
                        name: "write_artifact".into(),
                        call_id: id.clone(),
                        args: Some(args),
                        ..text_part("")
                    },
                    EventPart {
                        part_type: "tool_result".into(),
                        name: "write_artifact".into(),
                        call_id: id.clone(),
                        result: Some(result),
                        ..text_part("")
                    },
                ],
            )
        };
        // Replay only retained events. The next save skips withdrawn A:v2.
        let mut replay = SessionViewModel::new("rollback");
        for (id, revision) in [("A", 0), ("A", 1), ("A", 3), ("B", 0)] {
            replay.apply_event(&doc(id, revision, "implementation_plan"));
            assert_eq!(replay.work_artifacts().latest_plan().unwrap().revision, revision);
        }
        let mut missing = doc("incomplete", 0, "implementation_plan");
        missing.parts[1].result = Some(json!({"artifact_id":"incomplete"}));
        replay.apply_event(&missing);
        let history = replay.work_artifacts();
        assert_eq!(
            history.documents.iter().map(|d| (d.artifact_id, d.revision, d.status)).collect::<Vec<_>>(),
            [
                (Some("B"), 0, ArtifactStatus::Current),
                (Some("A"), 3, ArtifactStatus::Current),
                (Some("A"), 1, ArtifactStatus::Historical),
                (Some("A"), 0, ArtifactStatus::Historical),
            ]
        );

        vm.apply_event(&doc("doc-1", 1, "implementation_plan"));
        assert_eq!(
            vm.work_artifacts().latest_plan().unwrap().file_path,
            Some("/测试 files/v1.md")
        );
        vm.apply_event(&doc("doc-1", 2, "implementation_plan"));
        let artifacts = vm.work_artifacts();
        assert_eq!(artifacts.latest_plan().unwrap().revision, 2);
        assert_eq!(artifacts.documents[0].status, ArtifactStatus::Current);
        assert_eq!(artifacts.documents[1].status, ArtifactStatus::Historical);

        for (id, status) in [("t1", "pending"), ("t2", "completed")] {
            vm.apply_event(&make_event(
                id,
                id,
                id,
                "assistant",
                false,
                false,
                vec![
                    EventPart {
                        part_type: "tool_call".into(),
                        name: "update_todos".into(),
                        call_id: id.into(),
                        args: Some(json!({"todos":[{"id":"1","content":"Test","status":status}]})),
                        ..text_part("")
                    },
                    EventPart {
                        part_type: "tool_result".into(),
                        name: "update_todos".into(),
                        call_id: id.into(),
                        result: Some(json!({"count":1,"completed":if status=="completed" {1} else {0},"active":status!="completed"})),
                        ..text_part("")
                    },
                ],
            ));
        }
        // Writing another plan document does not clear independent todos.
        vm.apply_event(&doc("doc-2", 1, "implementation_plan"));
        let artifacts = vm.work_artifacts();
        assert_eq!(todo_progress(artifacts.todos.unwrap().items), (1, 1));
        assert!(artifacts.todos.unwrap().finished());
        assert_eq!(
            artifacts
                .documents
                .iter()
                .map(|doc| doc.status)
                .collect::<Vec<_>>(),
            [
                ArtifactStatus::Current,
                ArtifactStatus::Current,
                ArtifactStatus::Historical
            ]
        );
    }

    #[test]
    fn work_command_parses_standalone_plan_and_coding_prefixes() {
        assert_eq!(WorkCommand::parse("/coding 任务"), Some(WorkCommand::Coding("任务")));
        assert_eq!(WorkCommand::parse("/coding"), Some(WorkCommand::Coding("")));
        assert_eq!(WorkCommand::parse("/codingx"), None);
        assert_eq!(WorkCommand::parse("/plan task"), Some(WorkCommand::Plan("task")));
        assert_eq!(WorkCommand::parse("/plan"), Some(WorkCommand::Plan("")));
        assert_eq!(WorkCommand::parse("/planet"), None);
        assert_eq!(
            WorkCommand::parse("/approve 11111111-2222-4333-8444-555555555555"),
            None
        );
        assert_eq!(WorkCommand::parse("/keep"), None);
    }

    #[test]
    fn pairs_parallel_tool_calls_by_invocation_and_call_id() {
        let mut vm = SessionViewModel::new("s2");
        vm.apply_event(&make_event(
            "tc1",
            "R1",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![
                EventPart {
                    part_type: "tool_call".into(),
                    name: "Read".into(),
                    call_id: "call_a".into(),
                    args: Some(json!({"path": "a.txt"})),
                    ..text_part("")
                },
                EventPart {
                    part_type: "tool_call".into(),
                    name: "Read".into(),
                    call_id: "call_b".into(),
                    args: Some(json!({"path": "b.txt"})),
                    ..text_part("")
                },
            ],
        ));
        // Results arrive out of order.
        vm.apply_event(&make_event(
            "tr1",
            "R2",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_result".into(),
                name: "Read".into(),
                call_id: "call_b".into(),
                result: Some(json!({"content": "B"})),
                ..text_part("")
            }],
        ));
        vm.apply_event(&make_event(
            "tr2",
            "R3",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_result".into(),
                name: "Read".into(),
                call_id: "call_a".into(),
                result: Some(json!({"content": "A"})),
                ..text_part("")
            }],
        ));
        assert_eq!(vm.turns.len(), 1);
        assert_eq!(
            vm.turns[0].tool_calls[0].result,
            Some(json!({"content": "A"}))
        );
        assert_eq!(
            vm.turns[0].tool_calls[1].result,
            Some(json!({"content": "B"}))
        );
        assert!(vm.turns[0].tool_calls.iter().all(|c| c.completed));
    }

    #[test]
    fn summarizes_touched_files_usage_and_active_status() {
        let mut vm = SessionViewModel::new("s3");
        vm.running = true;
        let mut tc_ev = make_event(
            "e1",
            "R1",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![
                EventPart {
                    part_type: "tool_call".into(),
                    name: "Edit".into(),
                    call_id: "c1".into(),
                    args: Some(
                        json!({"path": "src/main.rs", "old_string": "a", "new_string": "b"}),
                    ),
                    ..text_part("")
                },
                EventPart {
                    part_type: "tool_call".into(),
                    name: "Write".into(),
                    call_id: "c2".into(),
                    args: Some(json!({"path": "src/new.rs", "content": "fn f() {}"})),
                    ..text_part("")
                },
                EventPart {
                    part_type: "tool_call".into(),
                    name: "shell".into(),
                    call_id: "c3".into(),
                    args: Some(json!({"command": "cargo test --offline"})),
                    ..text_part("")
                },
            ],
        );
        tc_ev.usage = Some(UsageView {
            input_tokens: 100,
            output_tokens: 50,
            cached_tokens: 20,
            total_tokens: 150,
            ..UsageView::default()
        });
        vm.apply_event(&tc_ev);

        assert_eq!(vm.tool_call_count(), 3);
        assert_eq!(vm.total_usage().total_tokens, 150);
        assert!(vm.active_status_label().contains("cargo test"));

        let touched = vm.touched_files();
        assert_eq!(touched.len(), 2);
        assert_eq!(touched[0].path, "src/main.rs");
        assert_eq!(touched[0].op, FileOp::Edit);
        assert_eq!(touched[1].path, "src/new.rs");
        assert_eq!(touched[1].op, FileOp::Write);
    }

    #[test]
    fn ask_user_tool_reports_waiting_status_until_completed() {
        let mut vm = SessionViewModel::new("s-ask");
        vm.running = true;
        let call_ev = make_event(
            "e1",
            "R1",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_call".into(),
                name: "ask_user".into(),
                call_id: "c-ask".into(),
                args: Some(json!({"questions": [{"id": "q1", "question": "Proceed?"}]})),
                ..text_part("")
            }],
        );
        vm.apply_event(&call_ev);
        assert_eq!(vm.active_status_label(), "正在等待你的回复…");

        let resp_ev = make_event(
            "e2",
            "R2",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_result".into(),
                name: "ask_user".into(),
                call_id: "c-ask".into(),
                result: Some(json!({"status": "answered"})),
                ..text_part("")
            }],
        );
        vm.apply_event(&resp_ev);
        assert_ne!(vm.active_status_label(), "正在等待你的回复…");
    }

    #[test]
    fn background_badges_accept_both_receipt_formats() {
        let mut call = ToolCallItem::from_part("inv", &text_part(""));
        for receipt in [
            json!({"task_id":"t", "notification":"automatic"}),
            json!({"task_id":"t", "background":true, "completed":false}),
        ] {
            call.result = Some(receipt);
            assert_eq!(call.background_task_id(), Some("t"));
        }
        call.result = Some(json!({"task_id":"t", "background":true, "completed":true}));
        assert_eq!(call.background_task_id(), None);
    }

    #[test]
    fn coding_agent_tracks_distinct_task_and_session_ids_across_receipts() {
        let mut vm = SessionViewModel::new("parent");
        vm.running = true;
        let call = serde_json::from_value(json!({
            "id":"call","invocationId":"I","author":"assistant","parts":[{
                "type":"tool_call","name":"coding_agent","callId":"C","args":{"task":"修复解析器"}
            }]
        })).unwrap();
        vm.apply_event(&call);
        assert!(vm.tool_call("I", "C").unwrap().is_subagent());
        assert!(vm.active_status_label().contains("编码子代理"));
        let update: SubagentTaskUpdate = serde_json::from_value(json!({
            "sessionId":"parent","invocationId":"I","callId":"C","taskId":"task",
            "subagentSessionId":"child","status":"running","completed":false,"revision":2
        })).unwrap();
        assert!(vm.apply_subagent_task_update(update.clone()));
        vm.apply_event(&serde_json::from_value(json!({
            "id":"receipt","invocationId":"I","author":"assistant","parts":[{
                "type":"tool_result","name":"coding_agent","callId":"C",
                "result":{"background":true,"completed":false,"task_id":"task","status":"queued","revision":1}
            }]
        })).unwrap());
        assert_eq!(vm.active_subagent_ids(), ["task"]);
        assert_eq!(vm.background_task_briefs()["task"].title, "修复解析器");
        assert_eq!(vm.tool_call("I", "C").unwrap().active_background_subagent_status(), Some("running"));
        assert!(vm.apply_subagent_task_update(SubagentTaskUpdate {
            completed: true, revision: 3, status: "succeeded".into(), subagent_session_id: None,
            result: Some(json!({"partial":true,"changed_files":["lib.rs"],"steps":2})),
            ..update.clone()
        }));
        assert!(!vm.apply_subagent_task_update(update));
        let tc = vm.tool_call_by_background_task_id("task").unwrap();
        assert!(tc.is_partial_subagent_status());
        assert_eq!(tc.result.as_ref().unwrap()["subagent_session_id"], "child");
        assert!(vm.active_subagent_ids().is_empty());
    }

    #[test]
    fn background_subagent_updates_in_place_and_ignores_async_badge_downgrade() {
        let mut vm = SessionViewModel::new("s-sub");
        let call_ev = make_event(
            "e1",
            "r1",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_call".into(),
                name: "browser_agent".into(),
                call_id: "c1".into(),
                args: Some(json!({"task": "speedtest"})),
                ..text_part("")
            }],
        );
        vm.apply_event(&call_ev);
        let receipt_ev = make_event(
            "e2",
            "r2",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_result".into(),
                name: "browser_agent".into(),
                call_id: "c1".into(),
                result: Some(json!({
                    "task_id": "t-sub",
                    "background": true,
                    "completed": false,
                    "status": "running",
                    "step": 5,
                    "action": "wait"
                })),
                ..text_part("")
            }],
        );
        vm.apply_event(&receipt_ev);
        assert_eq!(vm.active_subagent_ids(), ["t-sub"]);
        let tc = vm.tool_call("inv1", "c1").unwrap();
        assert_eq!(tc.active_background_subagent_task_id(), Some("t-sub"));
        assert_eq!(tc.active_background_subagent_status(), Some("running"));
        assert_eq!(
            vm.tool_call_by_background_task_id("t-sub")
                .map(|c| c.name.as_str()),
            Some("browser_agent")
        );
        assert_eq!(
            vm.background_task_briefs().get("t-sub"),
            Some(&BackgroundTaskBrief {
                tool: "browser_agent".into(),
                title: "speedtest".into(),
            })
        );

        // Shell background badge updater must never downgrade subagents.
        let async_view: crate::api::types::AsyncTaskView = serde_json::from_value(json!({
            "sessionId": "s-sub",
            "taskId": "t-sub",
            "invocationId": "inv1",
            "callId": "c1",
            "tool": "browser_agent",
            "status": "running",
            "revision": 2
        }))
        .unwrap();
        assert!(!vm.apply_background_status(&async_view));

        // Status transition while still running in background.
        let queued: SubagentTaskUpdate = serde_json::from_value(json!({
            "sessionId":"s-sub", "taskId":"t-sub", "invocationId":"inv1", "callId":"c1",
            "status":"queued", "completed":false, "revision":1
        }))
        .unwrap();
        let mut earlier = SessionViewModel::new("s-sub");
        earlier.apply_subagent_task_update(queued.clone());

        let mut snapshot = SessionViewModel::new("s-sub");
        snapshot.apply_event(&call_ev);
        let mut newer_receipt = receipt_ev.clone();
        let result = newer_receipt.parts[0].result.as_mut().unwrap();
        result["revision"] = json!(3);
        result["steps"] = json!(5);
        snapshot.apply_event(&newer_receipt);
        snapshot.merge_subagent_task_updates_from(&earlier);
        assert_eq!(
            snapshot
                .tool_call("inv1", "c1")
                .unwrap()
                .active_background_subagent_status(),
            Some("running")
        );
        assert!(!snapshot.apply_subagent_task_update(SubagentTaskUpdate {
            status: "running".into(),
            revision: 3,
            result: Some(json!({"steps": 2})),
            ..queued.clone()
        }));

        assert!(vm.apply_subagent_task_update(SubagentTaskUpdate {
            status: "cancelling".into(),
            revision: 3,
            ..queued.clone()
        }));
        vm.merge_subagent_task_updates_from(&earlier);
        assert!(!vm.apply_subagent_task_update(queued.clone()));
        assert_eq!(
            vm.tool_call("inv1", "c1")
                .unwrap()
                .active_background_subagent_status(),
            Some("cancelling")
        );

        // Final terminal result replaces receipt in place.
        assert!(vm.apply_subagent_task_update(SubagentTaskUpdate {
            session_id: "s-sub".into(),
            subagent_session_id: None,
            invocation_id: "inv1".into(),
            call_id: "c1".into(),
            task_id: "t-sub".into(),
            status: "succeeded".into(),
            revision: 4,
            completed: true,
            result: Some(json!({
                "task_id": "t-sub",
                "background": true,
                "completed": true,
                "status": "succeeded",
                "summary": "两轮测速完成",
                "steps": 12
            })),
        }));
        assert!(vm.active_subagent_ids().is_empty());
        let final_tc = vm.tool_call("inv1", "c1").unwrap();
        assert_eq!(
            vm.tool_call_by_background_task_id("t-sub")
                .map(|tc| (tc.invocation_id.as_str(), tc.call_id.as_str())),
            Some(("inv1", "c1"))
        );
        assert_eq!(
            vm.background_task_briefs().get("t-sub"),
            Some(&BackgroundTaskBrief {
                tool: "browser_agent".into(),
                title: "speedtest".into(),
            })
        );
        assert_eq!(final_tc.active_background_subagent_task_id(), None);
        assert_eq!(
            final_tc.result.as_ref().unwrap()["summary"],
            json!("两轮测速完成")
        );

        // A side chat may receive the completion before its initial replay has any turns.
        let mut loading = SessionViewModel::new("s-sub");
        loading.merge_subagent_task_updates_from(&vm);
        snapshot.merge_subagent_task_updates_from(&loading);
        assert!(snapshot.active_subagent_ids().is_empty());
        assert_eq!(
            snapshot.tool_call("inv1", "c1").unwrap().result,
            final_tc.result
        );

        let mut expired = SessionViewModel::new("s-sub");
        expired.apply_event(&call_ev);
        let mut expired_result = receipt_ev.clone();
        expired_result.parts[0].result = Some(json!({
            "task_id": "t-sub", "background": true, "completed": true, "status": "expired"
        }));
        expired.apply_event(&expired_result);
        assert!(expired.tool_call_by_background_task_id("t-sub").is_some());
        assert!(expired.active_subagent_ids().is_empty());
        expired.merge_subagent_task_updates_from(&loading);
        assert!(expired.tool_call("inv1", "c1").unwrap().is_expired_subagent());

        // Out-of-order: terminal subagent_task_updated arrives BEFORE tool_result receipt.
        let mut ooo = SessionViewModel::new("s-ooo");
        ooo.apply_event(&make_event(
            "e1",
            "r1",
            "inv2",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_call".into(),
                name: "browser_agent".into(),
                call_id: "c2".into(),
                args: Some(json!({"task": "parallel"})),
                ..text_part("")
            }],
        ));
        assert!(ooo.apply_subagent_task_update(SubagentTaskUpdate {
            session_id: "s-ooo".into(),
            subagent_session_id: None,
            invocation_id: "inv2".into(),
            call_id: "c2".into(),
            task_id: "t-ooo".into(),
            status: "succeeded".into(),
            revision: 4,
            completed: true,
            result: Some(json!({
                "task_id": "t-ooo",
                "background": true,
                "completed": true,
                "status": "succeeded",
                "summary": "提前到达的最终结果",
                "steps": 6
            })),
        }));
        // Late receipt arrives after terminal update: must NOT revert to running!
        ooo.apply_event(&make_event(
            "e2",
            "r2",
            "inv2",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_result".into(),
                name: "browser_agent".into(),
                call_id: "c2".into(),
                result: Some(json!({
                    "task_id": "t-ooo",
                    "background": true,
                    "completed": false,
                    "status": "running",
                    "step": 2
                })),
                ..text_part("")
            }],
        ));
        assert!(ooo.active_subagent_ids().is_empty());
        let ooo_tc = ooo.tool_call("inv2", "c2").unwrap();
        assert_eq!(
            ooo_tc.result.as_ref().unwrap()["summary"],
            json!("提前到达的最终结果")
        );

        // Stale replay snapshot with active receipt must preserve live terminal completion.
        let mut stale_replay = SessionViewModel::new("s-ooo");
        stale_replay.apply_event(&make_event(
            "e1",
            "r1",
            "inv2",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_call".into(),
                name: "browser_agent".into(),
                call_id: "c2".into(),
                ..text_part("")
            }],
        ));
        stale_replay.apply_event(&make_event(
            "e2",
            "r2",
            "inv2",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_result".into(),
                name: "browser_agent".into(),
                call_id: "c2".into(),
                result: Some(json!({
                    "task_id": "t-ooo",
                    "background": true,
                    "completed": false,
                    "status": "running"
                })),
                ..text_part("")
            }],
        ));
        stale_replay.merge_subagent_task_updates_from(&ooo);
        assert!(stale_replay.active_subagent_ids().is_empty());
        assert_eq!(
            stale_replay.tool_call("inv2", "c2").unwrap().result.as_ref().unwrap()["summary"],
            json!("提前到达的最终结果")
        );

        // Cancelled background tasks with run_stopped / permission_revoked must be interrupted.
        for reason in ["run_stopped", "permission_revoked", "daemon_restarted"] {
            let mut tc = ToolCallItem::from_part("inv3", &text_part(""));
            tc.name = "browser_agent".into();
            tc.completed = true;
            tc.result = Some(json!({
                "task_id": "t-cancel",
                "background": true,
                "completed": true,
                "status": "cancelled",
                "stop_reason": reason
            }));
            assert!(tc.is_interrupted_result(), "expected interrupted for {reason}");
        }
    }

    #[test]
    fn interrupted_tool_results_are_distinguished_from_failures() {
        let make_tc = |result: Value| ToolCallItem {
            invocation_id: "inv1".into(),
            call_id: "c1".into(),
            name: "browser_agent".into(),
            args: None,
            patch_files: Vec::new(),
            background_status: None,
            edit_preview: Default::default(),
            result: Some(result),
            completed: true,
        };
        assert!(make_tc(json!({
            "error": "interrupted: the turn was stopped before this tool returned; its outcome is unknown and it may have partially run"
        }))
        .is_interrupted_result());
        assert!(
            make_tc(json!({
                "error": "aborted: tool call has no recorded result"
            }))
            .is_interrupted_result()
        );
        assert!(
            make_tc(json!({
                "error": "browser_agent: cancelled: browser subagent cancelled",
                "error_code": "cancelled"
            }))
            .is_interrupted_result()
        );
        assert!(
            make_tc(json!({
                "partial": true,
                "stop_reason": "cancelled",
                "summary": "interrupted by user steering"
            }))
            .is_interrupted_result()
        );
        assert!(
            !make_tc(json!({
                "error": "navigation failed: net::ERR_CONNECTION_REFUSED"
            }))
            .is_interrupted_result()
        );
    }

    #[test]
    fn early_tool_result_marks_parallel_tool_completed_before_canonical_merge() {
        let mut vm = SessionViewModel::new("s-parallel");
        vm.running = true;

        let call_ev = make_event(
            "e1",
            "R1",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![
                EventPart {
                    part_type: "tool_call".into(),
                    name: "inspect_image".into(),
                    call_id: "c-img".into(),
                    args: Some(json!({"path": "/tmp/shot-112.png"})),
                    ..text_part("")
                },
                EventPart {
                    part_type: "tool_call".into(),
                    name: "browser_agent".into(),
                    call_id: "c-br".into(),
                    args: Some(json!({"task": "check version page"})),
                    ..text_part("")
                },
            ],
        );
        vm.apply_event(&call_ev);
        assert!(!vm.turns[0].tool_calls[0].completed);
        assert!(!vm.turns[0].tool_calls[1].completed);

        // inspect_image finishes early while browser_agent is still running.
        assert!(vm.apply_early_tool_result(
            "inv1",
            "c-img",
            Some(json!({"description": "menus in expected order"})),
        ));
        assert!(vm.turns[0].tool_calls[0].completed);
        assert_eq!(
            vm.turns[0].tool_calls[0].result,
            Some(json!({"description": "menus in expected order"}))
        );
        assert!(!vm.turns[0].tool_calls[1].completed);

        // Duplicate early notification is a no-op once completed.
        assert!(!vm.apply_early_tool_result(
            "inv1",
            "c-img",
            Some(json!({"description": "stale"}))
        ));

        // Later ADK canonical merged tool_result updates both calls cleanly.
        let merged_resp = make_event(
            "e2",
            "R2",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![
                EventPart {
                    part_type: "tool_result".into(),
                    name: "inspect_image".into(),
                    call_id: "c-img".into(),
                    result: Some(json!({"description": "canonical image description"})),
                    ..text_part("")
                },
                EventPart {
                    part_type: "tool_result".into(),
                    name: "browser_agent".into(),
                    call_id: "c-br".into(),
                    result: Some(json!({"summary": "checked"})),
                    ..text_part("")
                },
            ],
        );
        vm.apply_event(&merged_resp);
        assert!(vm.turns[0].tool_calls[0].completed);
        assert_eq!(
            vm.turns[0].tool_calls[0].result,
            Some(json!({"description": "canonical image description"}))
        );
        assert!(vm.turns[0].tool_calls[1].completed);
        assert_eq!(
            vm.turns[0].tool_calls[1].result,
            Some(json!({"summary": "checked"}))
        );
    }

    #[test]
    fn preserves_interleaved_text_thinking_and_tool_segments_for_streaming_and_canonical() {
        let mut live = SessionViewModel::new("order-live");
        live.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("第一段上半"), text_part("部分。")],
        ));
        live.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "tool_call".into(),
                name: "ask_user".into(),
                call_id: "c-mid".into(),
                ..text_part("")
            }],
        ));
        live.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("第二段正文。")],
        ));
        assert_eq!(live.turns[0].segments.len(), 3);
        assert!(
            matches!(&live.turns[0].segments[0], TurnSegment::Text(doc) if doc.raw_text() == "第一段上半部分。")
        );
        assert!(matches!(
            &live.turns[0].segments[1],
            TurnSegment::ToolCalls(range) if *range == (0..1)
        ));
        assert!(
            matches!(&live.turns[0].segments[2], TurnSegment::Text(doc) if doc.raw_text() == "第二段正文。")
        );

        let canonical = make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            false,
            false,
            vec![
                thinking_part("先核对来源。"),
                text_part("第一段上半部分。"),
                EventPart {
                    part_type: "tool_call".into(),
                    name: "ask_user".into(),
                    call_id: "c-mid".into(),
                    ..text_part("")
                },
                thinking_part("继续分析。"),
                text_part("第二段正文。"),
            ],
        );
        live.apply_event(&canonical);
        assert_eq!(live.turns[0].segments.len(), 5);
        assert!(
            matches!(&live.turns[0].segments[0], TurnSegment::Thinking(doc) if doc.raw_text() == "先核对来源。")
        );
        assert!(
            matches!(&live.turns[0].segments[1], TurnSegment::Text(doc) if doc.raw_text() == "第一段上半部分。")
        );
        assert!(matches!(
            &live.turns[0].segments[2],
            TurnSegment::ToolCalls(range) if *range == (0..1)
        ));
        assert!(
            matches!(&live.turns[0].segments[3], TurnSegment::Thinking(doc) if doc.raw_text() == "继续分析。")
        );
        assert!(
            matches!(&live.turns[0].segments[4], TurnSegment::Text(doc) if doc.raw_text() == "第二段正文。")
        );
        assert_eq!(
            live.turns[0].full_response_text(),
            "第一段上半部分。\n\n第二段正文。"
        );
    }

    #[test]
    fn preserves_streamed_hosted_tool_position_when_canonical_omits_it() {
        // Case 1: hosted tool arrived AFTER streamed prose, final event omits hosted_tool_status.
        let mut after_prose = SessionViewModel::new("hosted-after-prose");
        after_prose.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("我先联网核对一下。")],
        ));
        after_prose.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws1".into(),
                status: "completed".into(),
                ..text_part("")
            }],
        ));
        after_prose.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            false,
            false,
            vec![text_part("我先联网核对一下。")],
        ));
        assert_eq!(after_prose.turns[0].segments.len(), 2);
        assert!(
            matches!(&after_prose.turns[0].segments[0], TurnSegment::Text(doc) if doc.raw_text() == "我先联网核对一下。")
        );
        assert!(matches!(
            &after_prose.turns[0].segments[1],
            TurnSegment::HostedTools(range) if *range == (0..1)
        ));

        // Case 2: when canonical omits hosted_tool_status and merges text into one Markdown block
        // (e.g., an older daemon), reconciliation inserts at a whole segment boundary instead of
        // splitting inside a Markdown link or fenced code block.
        let mut mid_markdown = SessionViewModel::new("hosted-mid-markdown");
        mid_markdown.apply_event(&make_event(
            "e2",
            "R2",
            "inv2",
            "assistant",
            true,
            false,
            vec![text_part("请查看 [文档")],
        ));
        mid_markdown.apply_event(&make_event(
            "e2",
            "R2",
            "inv2",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws2".into(),
                status: "completed".into(),
                ..text_part("")
            }],
        ));
        mid_markdown.apply_event(&make_event(
            "e2",
            "R2",
            "inv2",
            "assistant",
            true,
            false,
            vec![text_part("](https://example.com) 说明。")],
        ));
        mid_markdown.apply_event(&make_event(
            "e2",
            "R2",
            "inv2",
            "assistant",
            false,
            false,
            vec![text_part("请查看 [文档](https://example.com) 说明。")],
        ));
        assert_eq!(mid_markdown.turns[0].segments.len(), 2);
        assert!(
            matches!(&mid_markdown.turns[0].segments[0], TurnSegment::Text(doc) if doc.raw_text() == "请查看 [文档](https://example.com) 说明。")
        );
        assert!(matches!(
            &mid_markdown.turns[0].segments[1],
            TurnSegment::HostedTools(range) if *range == (0..1)
        ));

        // Case 3: when canonical carries ordered hosted_tool_status parts (from updated daemon),
        // both live completion and session reload preserve the exact segment sequence.
        let canonical_ordered = make_event(
            "e3",
            "R3",
            "inv3",
            "assistant",
            false,
            false,
            vec![
                text_part("先搜索。"),
                EventPart {
                    part_type: "hosted_tool_status".into(),
                    name: "web_search".into(),
                    call_id: "ws3".into(),
                    status: "completed".into(),
                    ..text_part("")
                },
                text_part("搜索结果如下。"),
            ],
        );
        let replayed = SessionViewModel::from_replay(
            "hosted-ordered-replay".into(),
            String::new(),
            String::new(),
            String::new(),
            false,
            &[canonical_ordered],
        );
        assert_eq!(replayed.turns[0].segments.len(), 3);
        assert!(
            matches!(&replayed.turns[0].segments[0], TurnSegment::Text(doc) if doc.raw_text() == "先搜索。")
        );
        assert!(matches!(
            &replayed.turns[0].segments[1],
            TurnSegment::HostedTools(range) if *range == (0..1)
        ));
        assert!(
            matches!(&replayed.turns[0].segments[2], TurnSegment::Text(doc) if doc.raw_text() == "搜索结果如下。")
        );
    }

    #[test]
    fn streaming_hosted_tool_update_does_not_split_open_text_segment() {
        let mut vm = SessionViewModel::new("stream-hosted-update-mid-text");
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws-mid".into(),
                status: "searching".into(),
                ..text_part("")
            }],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("请查看 [文档")],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws-mid".into(),
                status: "completed".into(),
                ..text_part("")
            }],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part(
                "](https://example.com)\n\n```rust\nfn main() {}\n```",
            )],
        ));

        assert_eq!(vm.turns.len(), 1);
        assert_eq!(vm.turns[0].segments.len(), 2);
        assert!(matches!(
            &vm.turns[0].segments[0],
            TurnSegment::HostedTools(range) if *range == (0..1)
        ));
        assert!(matches!(
            &vm.turns[0].segments[1],
            TurnSegment::Text(doc)
                if doc.raw_text() == "请查看 [文档](https://example.com)\n\n```rust\nfn main() {}\n```"
        ));
        assert_eq!(vm.turns[0].hosted_tools[0].status, "completed");
    }

    #[test]
    fn streaming_text_after_new_hosted_tool_starts_new_segment() {
        let mut vm = SessionViewModel::new("stream-preamble-hosted-answer");
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("先补几条来源。")],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws-1".into(),
                status: "searching".into(),
                ..text_part("")
            }],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws-1".into(),
                status: "completed".into(),
                ..text_part("")
            }],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("最终对比结果如下。")],
        ));

        assert_eq!(vm.turns.len(), 1);
        assert_eq!(vm.turns[0].segments.len(), 3);
        assert!(matches!(
            &vm.turns[0].segments[0],
            TurnSegment::Text(doc) if doc.raw_text() == "先补几条来源。"
        ));
        assert!(matches!(
            &vm.turns[0].segments[1],
            TurnSegment::HostedTools(range) if *range == (0..1)
        ));
        assert!(matches!(
            &vm.turns[0].segments[2],
            TurnSegment::Text(doc) if doc.raw_text() == "最终对比结果如下。"
        ));
    }

    #[test]
    fn live_compaction_replaces_in_place_and_updates_active_status() {
        let mut vm = SessionViewModel {
            running: true,
            ..Default::default()
        };
        vm.apply_event(&make_event(
            "compaction:inv1:1",
            "compaction:inv1:1",
            "inv1",
            "system",
            true,
            false,
            vec![EventPart {
                part_type: "compaction".into(),
                call_id: "compaction:inv1:1".into(),
                status: "compacting".into(),
                result: Some(serde_json::json!({"budgetBefore": 162000, "eventCount": 14})),
                ..text_part("")
            }],
        ));
        assert_eq!(vm.turns.len(), 1);
        assert_eq!(vm.active_status_label(), "正在压缩上下文…");
        assert_eq!(
            vm.turns[0].compaction.as_ref().map(|c| c.status.as_str()),
            Some("compacting")
        );

        vm.apply_event(&make_event(
            "persisted-compact-id",
            "compaction:inv1:1",
            "inv1",
            "system",
            false,
            false,
            vec![EventPart {
                part_type: "compaction".into(),
                call_id: "compaction:inv1:1".into(),
                status: "completed".into(),
                text: "summary handoff".into(),
                result: Some(serde_json::json!({
                    "budgetBefore": 162000,
                    "budgetAfter": 24000,
                    "eventCount": 14
                })),
                ..text_part("")
            }],
        ));
        assert_eq!(vm.turns.len(), 1);
        assert!(!vm.turns[0].partial);
        assert_eq!(vm.turns[0].event_id, "persisted-compact-id");
        let comp = vm.turns[0].compaction.as_ref().expect("compaction status");
        assert_eq!(comp.status, "completed");
        assert_eq!(comp.summary, "summary handoff");
        assert_eq!(comp.budget_before, Some(162000));
        assert_eq!(comp.budget_after, Some(24000));
        assert_eq!(comp.event_count, Some(14));
    }

    #[test]
    fn replayed_compaction_completion_reconciles_with_history() {
        let persisted_id = "persisted-compaction";
        let attempt_id = "compaction:run:1";
        let mut stored = make_event(
            persisted_id,
            "",
            "stored-invocation",
            "system",
            false,
            false,
            vec![EventPart {
                part_type: "compaction".into(),
                call_id: persisted_id.into(),
                status: "completed".into(),
                text: "stored summary".into(),
                ..text_part("")
            }],
        );
        stored.timestamp = "2026-12-08T15:21:55.694212Z".into();
        let after = make_event(
            "after",
            "after-response",
            "run",
            "assistant",
            false,
            false,
            vec![text_part("after compaction")],
        );
        let mut vm = SessionViewModel::from_replay(
            "session".into(),
            String::new(),
            String::new(),
            String::new(),
            true,
            &[stored.clone(), after],
        );
        let mut started = make_event(
            attempt_id,
            attempt_id,
            "run",
            "system",
            true,
            false,
            vec![EventPart {
                part_type: "compaction".into(),
                call_id: attempt_id.into(),
                status: "compacting".into(),
                ..text_part("")
            }],
        );
        let mut completed = stored.clone();
        completed.invocation_id = started.invocation_id.clone();
        completed.response_id = attempt_id.into();
        completed.timestamp = "2026-12-08T15:21:55.7304969Z".into();
        completed.parts[0].call_id = attempt_id.into();
        completed.parts[0].text.clear();
        completed.parts[0].result =
            Some(serde_json::json!({"budgetBefore": 217100, "budgetAfter": 43000}));

        vm.apply_event(&started);
        vm.apply_event(&completed);

        assert_eq!(
            vm.turns
                .iter()
                .map(|turn| turn.event_id.as_str())
                .collect::<Vec<_>>(),
            [persisted_id, "after"]
        );
        assert_eq!(vm.turns[0].timestamp, stored.timestamp);
        let comp = vm.turns[0].compaction.as_ref().unwrap();
        assert_eq!(comp.status, "completed");
        assert_eq!(comp.summary, "stored summary");
        assert_eq!(comp.budget_before, Some(217100));
        assert_eq!(comp.budget_after, Some(43000));
        assert_ne!(vm.active_status_label(), "正在压缩上下文…");

        vm.apply_event(&started);
        assert_eq!(vm.turns.len(), 2);
        let next_attempt = "compaction:run:2".to_string();
        started.id = next_attempt.clone();
        started.response_id = next_attempt.clone();
        started.parts[0].call_id = next_attempt;
        vm.apply_event(&started);
        assert_eq!(vm.turns.len(), 3);
        assert_eq!(vm.active_status_label(), "正在压缩上下文…");
    }

    #[test]
    fn replayed_compaction_failure_stays_before_steer_and_retry() {
        let notice = |id: &str, response: &str, status: &str, time: &str| {
            let mut event = make_event(
                id,
                response,
                "run",
                "system",
                status == "compacting",
                false,
                vec![EventPart {
                    part_type: "compaction".into(),
                    call_id: response.into(),
                    status: status.into(),
                    ..text_part("")
                }],
            );
            event.timestamp = format!("2026-12-30T{time}Z");
            event
        };
        let first = "compaction:threshold:run:9";
        let retry = "compaction:threshold:run:10";
        let start = notice(first, first, "compacting", "05:56:44.676");
        let failed = notice(first, first, "failed", "05:57:09.350");
        let mut steer = make_event(
            "steer",
            "",
            "run",
            "user",
            false,
            false,
            vec![text_part("update")],
        );
        steer.timestamp = "2026-12-30T05:57:09.351Z".into();
        let success = notice("saved", retry, "completed", "05:58:39.006");
        let mut tool = make_event(
            "tool",
            "run:11",
            "run",
            "assistant",
            false,
            false,
            vec![EventPart {
                part_type: "tool_call".into(),
                call_id: "read".into(),
                name: "Read".into(),
                ..text_part("")
            }],
        );
        tool.timestamp = "2026-12-30T05:58:43.233Z".into();
        let mut vm = SessionViewModel::new("session");
        vm.apply_events([&steer, &success, &tool]);
        let retry_start = notice(retry, retry, "compacting", "05:57:09.394");
        for _ in 0..2 {
            vm.apply_events([&start, &failed, &steer, &retry_start, &success, &tool]);
            assert_eq!(
                vm.turns
                    .iter()
                    .map(|t| t.event_id.as_str())
                    .collect::<Vec<_>>(),
                [first, "steer", "saved", "tool"]
            );
            assert_eq!(vm.turns[0].compaction.as_ref().unwrap().status, "failed");
            assert_eq!(vm.turns[2].compaction.as_ref().unwrap().status, "completed");
            assert_eq!(vm.tool_call("run", "read").unwrap().name, "Read");
        }

        // A truncated replay can start at the failure. A genuinely later
        // failure must still appear below the successful checkpoint.
        let mut vm = SessionViewModel::new("session");
        let later = "compaction:threshold:run:12";
        vm.apply_event(&success);
        for id in [first, later] {
            vm.apply_event(&notice(id, id, "failed", "05:58:39.006"));
        }
        assert_eq!(
            vm.turns
                .iter()
                .map(|t| t.event_id.as_str())
                .collect::<Vec<_>>(),
            [first, "saved", later]
        );
    }

    #[test]
    fn idle_compaction_part_parses_trigger_and_token_budgets() {
        let part = EventPart {
            part_type: "compaction".into(),
            call_id: "ev-idle-1".into(),
            status: "completed".into(),
            text: "## Handoff\nIdle summary".into(),
            result: Some(serde_json::json!({
                "trigger": "idle",
                "budgetBefore": 248500,
                "budgetAfter": 14500,
                "eventCount": 18
            })),
            ..text_part("")
        };
        let item = CompactionStatusItem::from_part(&part);
        assert_eq!(item.trigger.as_deref(), Some("idle"));
        assert_eq!(item.budget_before, Some(248_500));
        assert_eq!(item.budget_after, Some(14_500));
        assert_eq!(item.event_count, Some(18));
    }

    #[test]
    fn has_compactable_history_tracks_turns_after_latest_completed_compaction() {
        let mut vm = SessionViewModel::new("s1");
        assert!(!vm.has_compactable_history());

        vm.apply_event(&make_event(
            "u1",
            "u1",
            "inv1",
            "user",
            false,
            false,
            vec![text_part("hello")],
        ));
        assert!(vm.has_compactable_history());

        vm.apply_event(&make_event(
            "c1",
            "c1",
            "c1",
            "system",
            false,
            false,
            vec![EventPart {
                part_type: "compaction".into(),
                call_id: "c1".into(),
                status: "completed".into(),
                text: "summary".into(),
                result: Some(serde_json::json!({ "trigger": "manual" })),
                ..text_part("")
            }],
        ));
        assert!(!vm.has_compactable_history());
        vm.can_compact = Some(true);
        assert!(vm.has_compactable_history());
        vm.can_compact = Some(false);

        vm.apply_event(&make_event(
            "u2",
            "u2",
            "inv2",
            "user",
            false,
            false,
            vec![text_part("next turn")],
        ));
        assert!(vm.has_compactable_history());

        vm.apply_event(&make_event(
            "c2",
            "c2",
            "c2",
            "system",
            false,
            false,
            vec![EventPart {
                part_type: "compaction".into(),
                call_id: "c2".into(),
                status: "failed".into(),
                result: Some(serde_json::json!({ "trigger": "manual" })),
                ..text_part("")
            }],
        ));
        assert!(vm.has_compactable_history());
    }
}
