use super::*;
use crate::markdown::incremental::IncrementalMarkdownDoc;
use crate::state::session_vm::SessionViewModel;
use crate::ui::markdown_view::{is_markdown_file_path, render_markdown_doc_with_base};
use crate::ui::selectable_text::{TimelineSelection, selectable_text, with_surface_selection};
use gpui::{Bounds, MouseMoveEvent, MouseUpEvent, Pixels, canvas};
use std::cell::{Cell, RefCell};

mod coding;
use coding::CodingSubagentTabState;
mod reopen;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SubagentKind {
    Browser,
    Computer,
    Coding,
}
pub(super) use reopen::WorkbenchSnapshot;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorkbenchTabKind {
    NewTab,
    Markdown {
        path: String,
    },
    PlanArtifact {
        key: String,
    },
    SideChat {
        key: String,
    },
    Terminal {
        session_id: u64,
    },
    Subagent {
        session_id: String,
        invocation_id: String,
        call_id: String,
        agent: SubagentKind,
    },
    ShellTask {
        session_id: String,
        invocation_id: String,
        call_id: String,
    },
    AsyncTasks,
    AsyncTask {
        session_id: String,
        task_id: String,
        preview: bool,
    },
    GitChanges,
    GitDiff {
        repo_root: String,
        path: String,
        preview: bool,
    },
    Context,
}

impl WorkbenchTabKind {
    fn shares_agent_tab(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Subagent { agent: a, .. }, Self::Subagent { agent: b, .. }) => {
                (*a != SubagentKind::Coding && *b != SubagentKind::Coding) || self == other
            }
            _ => false,
        }
    }

    fn coding_key(&self) -> Option<AgentProgressKey> {
        match self {
            Self::Subagent { session_id, invocation_id, call_id, agent: SubagentKind::Coding } =>
                Some((session_id.clone(), invocation_id.clone(), call_id.clone())),
            _ => None,
        }
    }

    fn shell_promotion(&self, vm: &SessionViewModel) -> Option<(String, String, String)> {
        let Self::ShellTask {
            session_id,
            invocation_id,
            call_id,
        } = self
        else {
            return None;
        };
        if session_id != &vm.session_id {
            return None;
        }
        let call = vm.tool_call(invocation_id, call_id)?;
        Some((
            invocation_id.clone(),
            call_id.clone(),
            call.background_task_id()?.to_owned(),
        ))
    }

    // A subagent can outlive its conversation tab. Both need the same replay.
    fn chat_source(&self) -> Option<&str> {
        match self {
            Self::SideChat { key } => Some(key),
            Self::Subagent { session_id, .. }
            | Self::ShellTask { session_id, .. }
            | Self::AsyncTask { session_id, .. } => Some(session_id),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct WorkbenchTab {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) kind: WorkbenchTabKind,
}

impl WorkbenchTab {
    fn terminal(session_id: u64, title: String) -> Self {
        Self {
            id: format!("wb-term-{session_id}"),
            title,
            kind: WorkbenchTabKind::Terminal { session_id },
        }
    }
}

struct TabDrag {
    owner: gpui::EntityId,
    id: String,
}

struct TabDragPreview {
    title: SharedString,
    strip: ScrollHandle,
}

// ScrollHandle stores unscrolled child bounds. Use the same midpoint rule for
// the insertion marker and the actual drop, including gaps and trailing space.
fn tab_drop_slot(strip: &ScrollHandle, x: Pixels) -> Option<(usize, Pixels)> {
    let offset = strip.offset().x;
    let count = strip.children_count();
    for i in 0..count {
        let bounds = strip.bounds_for_item(i)?;
        if x < bounds.center().x + offset {
            return Some((i, bounds.left() + offset));
        }
        if i + 1 == count {
            return Some((count, bounds.right() + offset));
        }
    }
    None
}

impl Render for TabDragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let strip = self.strip.clone();
        div()
            .relative()
            .child(
                div()
                    .bg(cx.theme().popover)
                    .border_1()
                    .border_color(cx.theme().primary)
                    .rounded(px(8.))
                    .shadow_sm()
                    .opacity(0.8)
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().foreground)
                    .max_w(px(164.))
                    .truncate()
                    .child(self.title.clone()),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, cx| {
                        let pos = window.mouse_position();
                        let area = strip.bounds();
                        if area.contains(&pos)
                            && let Some((_, x)) = tab_drop_slot(&strip, pos.x)
                        {
                            let x = x.max(area.left()).min(area.right() - px(2.));
                            window.paint_quad(gpui::fill(
                                Bounds::new(gpui::point(x, area.top()), gpui::size(px(2.), area.size.height)),
                                cx.theme().primary,
                            ));
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
    }
}

fn reorder_tab(tabs: &mut [WorkbenchTab], id: &str, slot: usize) -> bool {
    // A tab can disappear or change index while a background task finishes.
    let Some(from) = tabs.iter().position(|tab| tab.id == id) else {
        return false;
    };
    if slot > tabs.len() || slot == from || slot == from + 1 {
        return false;
    }
    if slot > from {
        tabs[from..slot].rotate_left(1);
    } else {
        tabs[slot..=from].rotate_right(1);
    }
    true
}

fn format_async_task_tab_title(tool: Option<&str>, task_id: &str) -> String {
    let short_id = task_id.get(..6).unwrap_or(task_id);
    let prefix = match tool {
        Some("shell" | "bash" | "bash_session") => "后台命令",
        Some("browser_agent") => "后台浏览器",
        Some("computer_agent") => "后台桌面",
        Some("coding_agent") => "后台编码",
        _ => "后台任务",
    };
    format!("{prefix} #{short_id}")
}

fn merge_terminal_tabs(
    tabs: &mut Vec<WorkbenchTab>,
    active_id: &mut Option<String>,
    manager: &crate::terminal::Manager,
    group: &crate::terminal::Group,
    remote: bool,
) {
    let belongs =
        |s: &crate::terminal::Session| !s.closed() && s.group == *group && s.is_remote() == remote;
    tabs.retain(|tab| match tab.kind {
        WorkbenchTabKind::Terminal { session_id } => {
            manager.get(session_id).is_some_and(|s| belongs(&s))
        }
        _ => true,
    });
    for session in manager.tabs.iter().filter(|s| belongs(s)) {
        let kind = WorkbenchTabKind::Terminal {
            session_id: session.id,
        };
        if !tabs.iter().any(|tab| tab.kind == kind) {
            tabs.push(WorkbenchTab::terminal(
                session.id,
                terminals::tab_display_label(session),
            ));
        }
    }
    // A launcher or document selected while the workspace loaded keeps its focus.
    if !tabs.iter().any(|tab| Some(&tab.id) == active_id.as_ref()) {
        let preferred = manager
            .active(group)
            .map(|s| WorkbenchTabKind::Terminal { session_id: s.id });
        *active_id = tabs
            .iter()
            .find(|tab| Some(&tab.kind) == preferred.as_ref())
            .or_else(|| tabs.first())
            .map(|tab| tab.id.clone());
    }
}

pub(super) struct MarkdownTabState {
    pub(super) path: String,
    pub(super) fallback_path: Option<String>,
    pub(super) raw_text: String,
    pub(super) markdown: IncrementalMarkdownDoc,
    pub(super) source_mode: bool,
    pub(super) loading: bool,
    pub(super) error: Option<String>,
    pub(super) request_gen: u64,
}

impl MarkdownTabState {
    fn new(path: String, fallback_path: Option<String>, source_mode: bool) -> Self {
        Self {
            path,
            fallback_path,
            source_mode,
            raw_text: String::new(),
            markdown: IncrementalMarkdownDoc::from_complete(""),
            loading: true,
            error: None,
            request_gen: 0,
        }
    }
}

pub(super) struct PlanTabState {
    pub(super) raw_text: String,
    pub(super) markdown: IncrementalMarkdownDoc,
    pub(super) note_open: bool,
}

#[derive(Clone, Default)]
struct SideChatDraft {
    session_id: Option<String>,
    fork_turn_count: i32,
    text: String,
    unconfirmed: Option<ComposerDraft>,
    plan_mode: bool,
    pending_attachments: Vec<PendingAttachment>,
    chat_model: Option<ChatModel>,
    chat_model_dirty: bool,
}

impl ComposerDraft {
    fn preview(&self) -> String {
        if self.text.is_empty() {
            format!("（已附加 {} 个附件）", self.attachments.len())
        } else {
            self.text.clone()
        }
    }
}

pub(super) struct SideChatTabState {
    pub(super) key: String,
    pub(super) session_id: Option<String>,
    pub(super) parent_session_id: String,
    pub(super) title: String,
    pub(super) fork_turn_count: i32,
    pub(super) vm: SessionViewModel,
    pub(super) timeline_plan_cache: TimelinePlanCache,
    pub(super) expanded_thinking: HashSet<String>,
    pub(super) expanded_tools: HashSet<String>,
    pub(super) activity_overrides: ActivityOverrides,
    pub(super) scroll_handle: ScrollHandle,
    scroll_moved: Rc<Cell<bool>>,
    pub(super) follow_output: bool,
    pub(super) composer: Entity<TextareaState>,
    pub(super) question_focus: FocusHandle,
    pub(super) _composer_sub: Subscription,
    pub(super) plan_mode: bool,
    pub(super) pending_attachments: Vec<PendingAttachment>,
    pub(super) uploading_attachments: usize,
    pub(super) chat_model: Option<ChatModel>,
    pub(super) chat_model_dirty: bool,
    pub(super) slash_menu: SlashCommandMenu,
    pub(super) pending_user_message: Option<String>,
    pending_submission: Option<ComposerDraft>,
    unconfirmed: Option<ComposerDraft>,
    requests: SideChatRequests,
    pub(super) run_read: PageRead<(page_read::Target, String, u64)>,
    pub(super) cancelling: bool,
    pub(super) error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SideChatRequest {
    #[default]
    Idle,
    Unloaded,
    Loading,
    Streaming,
    Compacting,
    Rollback,
}

// Only the current generation may finish a request. Rollback supersedes a
// local stream, including its cleanup and any concurrent run_finished event.
#[derive(Default)]
struct SideChatRequests {
    detail: page_read::DetailRead,
    advance_after_replay: bool,
    current: SideChatRequest,
    generation: u64,
}

impl SideChatRequests {
    // A newer detail request can supersede an earlier one. Keep the wakeup
    // until the winning replay has applied its running and question state.
    fn defer_queue_if_loading(&mut self) -> bool {
        if self.current != SideChatRequest::Loading {
            return false;
        }
        self.advance_after_replay = true;
        true
    }

    fn finish_replay(&mut self, generation: u64) -> Option<bool> {
        if self.current != SideChatRequest::Loading || !self.finish(generation) {
            return None;
        }
        Some(std::mem::take(&mut self.advance_after_replay))
    }

    fn allows(&self, next: SideChatRequest) -> bool {
        use SideChatRequest::*;
        match next {
            Streaming | Compacting => self.current == Idle,
            Loading => !matches!(self.current, Streaming | Compacting | Rollback),
            Rollback => matches!(self.current, Idle | Streaming),
            Idle | Unloaded => false,
        }
    }

    fn begin(&mut self, next: SideChatRequest) -> Option<u64> {
        if !self.allows(next) {
            return None;
        }
        self.generation += 1;
        self.current = next;
        Some(self.generation)
    }

    fn finish(&mut self, generation: u64) -> bool {
        if self.generation != generation || self.current == SideChatRequest::Idle {
            return false;
        }
        self.current = SideChatRequest::Idle;
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SideChatDelivery {
    Unconfirmed,
    Rejected,
    Accepted,
}

impl SideChatDelivery {
    fn on_server_error(self, code: &str) -> Self {
        // A structured refusal before the receipt did not start a run. A model
        // switch can also be rejected after the server sent the session ID.
        if (self == Self::Unconfirmed && !code.is_empty())
            || code == "model_switch_context_exceeded"
        {
            Self::Rejected
        } else {
            self
        }
    }
}

impl SideChatTabState {
    pub(super) fn rolling_back(&self) -> bool {
        self.requests.current == SideChatRequest::Rollback
    }

    pub(super) fn is_loading(&self) -> bool {
        self.requests.current == SideChatRequest::Loading
    }

    pub(super) fn is_compacting(&self) -> bool {
        self.requests.current == SideChatRequest::Compacting
    }

    pub(super) fn has_submission(&self) -> bool { self.pending_submission.is_some() }

    pub(super) fn stream_current(&self, generation: u64) -> bool {
        self.requests.generation == generation && self.requests.current == SideChatRequest::Streaming
    }

    pub(super) fn can_refresh(&self) -> bool {
        self.requests.allows(SideChatRequest::Loading)
    }

    pub(super) fn ready_to_send(&self) -> bool {
        self.requests.allows(SideChatRequest::Streaming)
            && !self.vm.running
            && self.unconfirmed.is_none()
            && self.uploading_attachments == 0
    }

    fn restore_draft(&self, previous: &str, restored: String, window: &mut Window, cx: &mut App) {
        self.composer.update(cx, |s, cx| {
            // Keep edits made while waiting for a fork, send or rollback.
            let current = s.value();
            let text = if current.as_ref() == previous || current.is_empty() {
                restored
            } else if restored.is_empty() || current.as_ref() == restored {
                return;
            } else {
                format!("{current}\n\n{restored}")
            };
            let end = text.len();
            s.set_value(text, window, cx);
            s.set_selected_range(end..end, cx);
        });
    }

    fn restore_pending_message(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(sub) = self.pending_submission.take() {
            self.pending_user_message = None;
            if !sub.text.is_empty() {
                self.restore_draft("", sub.text, window, cx);
            }
            if !sub.attachments.is_empty() {
                let mut combined = sub.attachments;
                combined.append(&mut self.pending_attachments);
                self.pending_attachments = combined;
            }
            if sub.plan_mode {
                self.plan_mode = true;
            }
        } else if let Some(text) = self.pending_user_message.take() {
            self.restore_draft("", text, window, cx);
        }
    }

    fn finish_submission(&mut self, delivery: SideChatDelivery, window: &mut Window, cx: &mut App) {
        self.vm.running = false;
        self.cancelling = false;
        match delivery {
            SideChatDelivery::Rejected => self.restore_pending_message(window, cx),
            SideChatDelivery::Unconfirmed => {
                self.pending_user_message = None;
                self.unconfirmed = self.pending_submission.take();
            }
            SideChatDelivery::Accepted => {
                self.pending_submission = None;
                self.pending_user_message = None;
            }
        }
    }

    fn apply_replay(&mut self, mut vm: SessionViewModel) {
        vm.merge_subagent_task_updates_from(&self.vm);
        self.timeline_plan_cache.invalidate_replay();
        self.vm = vm;
        self.pending_user_message = None;
        self.pending_submission = None;
        if !self.vm.running {
            self.cancelling = false;
        }
    }
}

fn replay_side_chat(detail: &SessionDetailResponse, api: &ApiClient) -> SessionViewModel {
    let mut vm = SessionViewModel::from_replay(
        detail.session.id.clone(),
        detail.session.title.clone(),
        detail.session.model.clone(),
        detail.session.source.clone(),
        detail.running,
        &detail.events,
    );
    vm.can_compact = detail.can_compact;
    vm.workspace_roots = detail.session.workspace_roots.clone();
    for item in &detail.early_tool_results {
        vm.apply_early_tool_result(&item.invocation_id, &item.call_id, item.result.clone());
    }
    let root = vm.workspace_roots.first().map(String::as_str).unwrap_or("");
    seed_session_image_dimensions(detail, &vm, root, api);
    vm
}

#[derive(Default)]
pub(super) struct DiffTabCache {
    pub(super) loading: bool,
    pub(super) diff: Option<WorkspaceGitDiff>,
    pub(super) error: Option<String>,
    pub(super) request_gen: u64,
}

#[derive(Default)]
pub(super) struct WorkspaceRootCache {
    is_local: bool,
    roots: Vec<String>,
    canonical_roots: Vec<(String, Option<PathBuf>)>,
    resolved: HashMap<String, String>,
}

impl WorkspaceRootCache {
    const MAX_ENTRIES: usize = 256;

    pub(super) fn resolve(&mut self, is_local: bool, roots: &[String], target: &str) -> Option<String> {
        if self.is_local != is_local || self.roots.as_slice() != roots {
            self.is_local = is_local;
            self.roots = roots.to_vec();
            self.canonical_roots = roots
                .iter()
                .filter(|r| !r.is_empty())
                .map(|r| {
                    let canonical = if is_local {
                        std::fs::canonicalize(r).ok()
                    } else {
                        None
                    };
                    (r.clone(), canonical)
                })
                .collect();
            self.resolved.clear();
        }
        if let Some(hit) = self.resolved.get(target) {
            return (!hit.is_empty()).then(|| hit.clone());
        }
        let canonical_target = if is_local {
            std::fs::canonicalize(target).ok()
        } else {
            None
        };
        let target_norm = target.replace('\\', "/");
        let mut best: Option<(usize, &str)> = None;
        for (root, canonical_root) in &self.canonical_roots {
            let matched = if let (Some(ct), Some(cr)) = (&canonical_target, canonical_root) {
                ct.starts_with(cr)
            } else {
                let root_norm = root.replace('\\', "/");
                let root_trimmed = root_norm.trim_end_matches('/');
                target_norm == root_trimmed
                    || target_norm
                        .strip_prefix(root_trimmed)
                        .is_some_and(|rest| rest.starts_with('/'))
            };
            if matched && best.is_none_or(|(len, _)| root.len() > len) {
                best = Some((root.len(), root.as_str()));
            }
        }
        let matched = best.map(|(_, root)| root.to_string());
        if self.resolved.len() >= Self::MAX_ENTRIES {
            self.resolved.clear();
        }
        self.resolved
            .insert(target.to_string(), matched.clone().unwrap_or_default());
        matched
    }
}

const MAX_PARKED_SESSIONS: usize = 32;

fn is_session_scoped_tab(kind: &WorkbenchTabKind) -> bool {
    matches!(
        kind,
        WorkbenchTabKind::SideChat { .. }
            | WorkbenchTabKind::PlanArtifact { .. }
            | WorkbenchTabKind::Subagent { .. }
            | WorkbenchTabKind::ShellTask { .. }
            | WorkbenchTabKind::AsyncTask { .. }
    )
}

#[derive(Clone, Default)]
pub(super) struct ParkedSessionTabs {
    pub(super) tabs: Vec<WorkbenchTab>,
    pub(super) active_tab_id: Option<String>,
    pub(super) reopen: bool,
    pub(super) expanded: bool,
    pub(super) open_notes: HashSet<String>,
    pub(super) seq: u64,
}

struct WorkbenchContextState<'a> {
    tabs: &'a mut Vec<WorkbenchTab>,
    active_tab_id: &'a mut Option<String>,
    workbench_open: &'a mut bool,
    workbench_expanded: &'a mut bool,
    overview_open: bool,
    displaced_terminals: &'a mut HashSet<u64>,
    parked_sessions: &'a mut HashMap<String, ParkedSessionTabs>,
    park_seq: &'a mut u64,
}

#[derive(Default)]
struct WorkbenchTransitionOutcome {
    selection_cleared: bool,
    visibility_changed: bool,
    scroll_active: bool,
    restored_plans: Vec<(String, bool)>,
    active_terminal_fallback: Option<u64>,
    active_subagent: Option<(String, String, String)>,
    detach_terminal: bool,
}

fn active_terminal_in(tabs: &[WorkbenchTab], active_tab_id: Option<&str>) -> Option<u64> {
    let id = active_tab_id?;
    match tabs.iter().find(|t| t.id == id)?.kind {
        WorkbenchTabKind::Terminal { session_id } => Some(session_id),
        _ => None,
    }
}

fn transition_workbench_context<FNote, FSideBelongs, FPlanValid>(
    state: &mut WorkbenchContextState<'_>,
    prev_sid: &str,
    active_sid: &str,
    project_changed: bool,
    session_changed: bool,
    plan_note_open: FNote,
    side_chat_belongs_to: FSideBelongs,
    plan_is_valid: FPlanValid,
) -> WorkbenchTransitionOutcome
where
    FNote: Fn(&str) -> bool,
    FSideBelongs: Fn(&str, &str) -> bool,
    FPlanValid: Fn(&str) -> bool,
{
    let mut outcome = WorkbenchTransitionOutcome::default();
    let prev_open = *state.workbench_open;
    let prev_expanded = *state.workbench_expanded;
    let prev_active_id = state.active_tab_id.clone();

    let mut restored_session_active: Option<(String, bool, bool)> = None;

    if project_changed {
        if prev_open
            && let Some(id) = active_terminal_in(state.tabs, prev_active_id.as_deref())
        {
            state.displaced_terminals.insert(id);
        }
        // Project changed: drop old project's terminal/markdown/diff/context tabs (background PTYs stay alive in Manager).
        state.tabs.retain(|t| {
            matches!(
                t.kind,
                WorkbenchTabKind::NewTab
                    | WorkbenchTabKind::SideChat { .. }
                    | WorkbenchTabKind::Subagent { .. }
                    | WorkbenchTabKind::ShellTask { .. }
                    | WorkbenchTabKind::AsyncTask { .. }
                    | WorkbenchTabKind::PlanArtifact { .. }
            )
        });
        outcome.detach_terminal = true;
    }

    if session_changed {
        if !prev_sid.is_empty() {
            let mut session_tabs = Vec::new();
            let mut open_notes = HashSet::new();
            for tab in state.tabs.iter() {
                let belongs_to_prev = match &tab.kind {
                    WorkbenchTabKind::Subagent { session_id, .. }
                    | WorkbenchTabKind::ShellTask { session_id, .. }
                    | WorkbenchTabKind::AsyncTask { session_id, .. } => {
                        session_id == prev_sid || side_chat_belongs_to(session_id, prev_sid)
                    }
                    WorkbenchTabKind::PlanArtifact { .. } => true,
                    WorkbenchTabKind::SideChat { key } => side_chat_belongs_to(key, prev_sid),
                    _ => false,
                };
                if belongs_to_prev {
                    if let WorkbenchTabKind::PlanArtifact { key } = &tab.kind
                        && plan_note_open(key)
                    {
                        open_notes.insert(key.clone());
                    }
                    session_tabs.push(tab.clone());
                }
            }
            if session_tabs.is_empty() {
                state.parked_sessions.remove(prev_sid);
            } else {
                let active_in_session = prev_active_id
                    .as_deref()
                    .is_some_and(|id| session_tabs.iter().any(|t| t.id == id));
                *state.park_seq += 1;
                let seq = *state.park_seq;
                state.parked_sessions.insert(
                    prev_sid.to_string(),
                    ParkedSessionTabs {
                        tabs: session_tabs,
                        active_tab_id: active_in_session
                            .then(|| prev_active_id.clone())
                            .flatten(),
                        reopen: prev_open && active_in_session,
                        expanded: prev_open && prev_expanded && active_in_session,
                        open_notes,
                        seq,
                    },
                );
            }
        }

        state.tabs.retain(|t| match &t.kind {
            WorkbenchTabKind::Subagent { session_id, .. }
            | WorkbenchTabKind::ShellTask { session_id, .. }
            | WorkbenchTabKind::AsyncTask { session_id, .. } => {
                session_id == active_sid || side_chat_belongs_to(session_id, active_sid)
            }
            WorkbenchTabKind::PlanArtifact { .. } => false,
            WorkbenchTabKind::SideChat { key } => side_chat_belongs_to(key, active_sid),
            _ => true,
        });

        if !active_sid.is_empty()
            && let Some(parked) = state.parked_sessions.remove(active_sid)
        {
            for tab in parked.tabs {
                if state
                    .tabs
                    .iter()
                    .any(|t| t.id == tab.id || t.kind == tab.kind)
                {
                    continue;
                }
                match &tab.kind {
                    WorkbenchTabKind::SideChat { key } => {
                        if !side_chat_belongs_to(key, active_sid) {
                            continue;
                        }
                    }
                    WorkbenchTabKind::PlanArtifact { key } => {
                        if !plan_is_valid(key) {
                            continue;
                        }
                        outcome
                            .restored_plans
                            .push((key.clone(), parked.open_notes.contains(key)));
                    }
                    WorkbenchTabKind::Subagent { session_id, .. }
                    | WorkbenchTabKind::ShellTask { session_id, .. }
                    | WorkbenchTabKind::AsyncTask { session_id, .. } => {
                        if session_id != active_sid
                            && !side_chat_belongs_to(session_id, active_sid)
                        {
                            continue;
                        }
                    }
                    _ => continue,
                }
                state.tabs.push(tab);
            }
            if let Some(id) = parked
                .active_tab_id
                .filter(|id| state.tabs.iter().any(|t| &t.id == id))
            {
                restored_session_active = Some((id, parked.reopen, parked.expanded));
            }
        }
    }

    let current_active_valid = state
        .active_tab_id
        .as_deref()
        .is_some_and(|id| state.tabs.iter().any(|t| t.id == id));

    if let Some((tab_id, reopen, expanded)) = restored_session_active
        && (reopen || !current_active_valid || !*state.workbench_open)
    {
        if state.active_tab_id.as_deref() != Some(tab_id.as_str()) {
            outcome.selection_cleared = true;
        }
        *state.active_tab_id = Some(tab_id);
        outcome.detach_terminal = true;
        if let Some(WorkbenchTabKind::Subagent {
            session_id,
            invocation_id,
            call_id,
            ..
        }) = state
            .active_tab_id
            .as_deref()
            .and_then(|id| state.tabs.iter().find(|t| t.id == id))
            .map(|t| t.kind.clone())
        {
            outcome.active_subagent = Some((session_id, invocation_id, call_id));
        }
        // Restore this session's layout even when the previous pane was already open.
        let open = reopen && !state.overview_open;
        outcome.visibility_changed = prev_open != open;
        *state.workbench_open = open;
        *state.workbench_expanded = open && expanded;
        outcome.scroll_active = true;
    } else if !current_active_valid {
        outcome.selection_cleared = true;
        if state.tabs.is_empty() || (project_changed && !state.displaced_terminals.is_empty()) {
            // Wait for the destination terminal route before choosing a background tab.
            // Keep the launcher hidden even if the previous project had an open pane.
            *state.active_tab_id = None;
            *state.workbench_open = false;
            *state.workbench_expanded = false;
            outcome.detach_terminal = true;
            outcome.visibility_changed = true;
        } else {
            let next_tab = state.tabs.first().cloned();
            *state.active_tab_id = next_tab.as_ref().map(|t| t.id.clone());
            if let Some(tab) = next_tab {
                match tab.kind {
                    WorkbenchTabKind::Terminal { session_id } => {
                        outcome.active_terminal_fallback = Some(session_id);
                    }
                    WorkbenchTabKind::Subagent {
                        session_id,
                        invocation_id,
                        call_id,
                        ..
                    } => {
                        outcome.active_subagent = Some((session_id, invocation_id, call_id));
                        outcome.detach_terminal = true;
                    }
                    _ => {
                        outcome.detach_terminal = true;
                    }
                }
            }
        }
    }

    outcome
}

fn rekey_side_chat_in_maps(
    tabs: &mut [WorkbenchTab],
    parked_sessions: &mut HashMap<String, ParkedSessionTabs>,
    old_key: &str,
    new_key: &str,
) {
    for tab in tabs {
        if matches!(&tab.kind, WorkbenchTabKind::SideChat { key } if key == old_key) {
            tab.kind = WorkbenchTabKind::SideChat {
                key: new_key.to_string(),
            };
        }
    }
    for parked in parked_sessions.values_mut() {
        for tab in &mut parked.tabs {
            if matches!(&tab.kind, WorkbenchTabKind::SideChat { key } if key == old_key) {
                tab.kind = WorkbenchTabKind::SideChat {
                    key: new_key.to_string(),
                };
            }
        }
    }
}

fn promote_shell_tab_in_tabs(
    tabs: &mut Vec<WorkbenchTab>,
    active_tab_id: &mut Option<String>,
    session_id: &str,
    invocation_id: &str,
    call_id: &str,
    task_id: &str,
    title: String,
) -> bool {
    let Some(shell_idx) = tabs.iter().position(|t| {
        matches!(
            &t.kind,
            WorkbenchTabKind::ShellTask {
                session_id: s,
                invocation_id: inv,
                call_id: c,
            } if s == session_id && inv == invocation_id && c == call_id
        )
    }) else {
        return false;
    };
    let shell_tab_id = tabs[shell_idx].id.clone();
    let was_active = active_tab_id.as_deref() == Some(shell_tab_id.as_str());

    if let Some(existing_id) = tabs.iter().find_map(|t| match &t.kind {
        WorkbenchTabKind::AsyncTask {
            session_id: s,
            task_id: tid,
            ..
        } if s == session_id && tid == task_id => Some(t.id.clone()),
        _ => None,
    }) {
        tabs.remove(shell_idx);
        if was_active {
            *active_tab_id = Some(existing_id);
        }
        return true;
    }

    // An automatic promotion must never change the task under the user's cursor.
    let preview = tabs.iter().position(|t| {
        matches!(&t.kind, WorkbenchTabKind::AsyncTask { preview: true, session_id: s, .. } if s == session_id)
    });
    if was_active && let Some(preview_idx) = preview {
        let preview_id = tabs[preview_idx].id.clone();
        tabs[preview_idx].title = title;
        tabs[preview_idx].kind = WorkbenchTabKind::AsyncTask {
            session_id: session_id.to_string(),
            task_id: task_id.to_string(),
            preview: true,
        };
        tabs.remove(shell_idx);
        *active_tab_id = Some(preview_id);
        return true;
    }

    tabs[shell_idx].title = title;
    tabs[shell_idx].kind = WorkbenchTabKind::AsyncTask {
        session_id: session_id.to_string(),
        task_id: task_id.to_string(),
        preview: preview.is_none(),
    };
    true
}

fn purge_side_chat_in_parked(
    parked_sessions: &mut HashMap<String, ParkedSessionTabs>,
    side_chat_id: &str,
) {
    let mut empty_parents = Vec::new();
    for (parent_id, parked) in parked_sessions.iter_mut() {
        let mut removed_ids = HashSet::new();
        parked.tabs.retain(|t| {
            let drop = matches!(
                &t.kind,
                WorkbenchTabKind::SideChat { key } if key == side_chat_id
            ) || matches!(
                &t.kind,
                WorkbenchTabKind::Subagent { session_id, .. }
                    | WorkbenchTabKind::ShellTask { session_id, .. }
                    | WorkbenchTabKind::AsyncTask { session_id, .. }
                    if session_id == side_chat_id
            );
            if drop {
                removed_ids.insert(t.id.clone());
            }
            !drop
        });
        if parked
            .active_tab_id
            .as_deref()
            .is_some_and(|id| removed_ids.contains(id))
        {
            parked.active_tab_id = None;
            parked.reopen = false;
            parked.expanded = false;
        }
        if parked.tabs.is_empty() {
            empty_parents.push(parent_id.clone());
        }
    }
    for parent_id in empty_parents {
        parked_sessions.remove(&parent_id);
    }
}

pub(super) struct RightWorkbench {
    pub(super) overview_open: bool,
    pub(super) workbench_open: bool,
    pub(super) workbench_expanded: bool,
    pub(super) width_ratio: Option<f32>,
    pub(super) dragging: bool,
    pub(super) shell_area: Rc<Cell<Bounds<Pixels>>>,
    pub(super) tabs: Vec<WorkbenchTab>,
    pub(super) active_tab_id: Option<String>,
    // Visible in this window when navigation evicted the tab, not manually hidden.
    displaced_terminals: HashSet<u64>,
    pub(super) parked_sessions: HashMap<String, ParkedSessionTabs>,
    pub(super) park_seq: u64,
    pub(super) restoring: bool,
    pub(super) tab_bar_scroll: ScrollHandle,
    pub(super) next_tab_seq: u64,
    pub(super) collapsed_git_repos: HashSet<String>,
    pub(super) project_scope: String,
    // The list can refresh between a VM change and the next workbench transition.
    pub(super) session_scope: String,
    side_chats_parent: String,
    pub(super) side_chats: Vec<SideChatListItem>,
    pub(super) side_chats_loading: bool,
    pub(super) side_chats_request: u64,
    coding_tabs: HashMap<AgentProgressKey, CodingSubagentTabState>,
    pub(super) coding_ids: HashMap<AgentProgressKey, String>,
    pub(super) side_chat_tabs: HashMap<String, SideChatTabState>,
    pub(super) markdown_tabs: HashMap<String, MarkdownTabState>,
    pub(super) plan_tabs: HashMap<String, PlanTabState>,
    pub(super) diff_cache: HashMap<(String, String), DiffTabCache>,
    pub(super) shell_inspector: async_cards::ShellTaskInspectorState,
    pub(super) new_tab_search: Entity<TextareaState>,
    pub(super) quick_files: Vec<WorkspaceFileEntry>,
    pub(super) quick_files_query: String,
    pub(super) quick_files_loading: bool,
    pub(super) quick_files_request: u64,
    pub(super) selection: TimelineSelection,
    pub(super) selection_surface: Option<String>,
    pub(super) context_menu_open: Rc<Cell<bool>>,
    pub(super) focus_handle: FocusHandle,
    pub(super) focus_pending: bool,
    pub(super) workspace_root_cache: RefCell<WorkspaceRootCache>,
}

impl RightWorkbench {
    // Fork completion changes the map key while uploads may still be in flight.
    pub(super) fn side_by_composer(&mut self, id: gpui::EntityId) -> Option<&mut SideChatTabState> {
        self.side_chat_tabs
            .values_mut()
            .find(|st| st.composer.entity_id() == id)
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<TukaApp>) -> Self {
        let new_tab_search = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("搜索工作区文件（支持 .md 预览）…")
                .auto_grow(1, 1)
                .submit_on_enter(true)
        });
        Self {
            overview_open: false,
            workbench_open: false,
            workbench_expanded: false,
            width_ratio: None,
            dragging: false,
            shell_area: Rc::new(Cell::new(Bounds::default())),
            tabs: Vec::new(),
            active_tab_id: None,
            displaced_terminals: HashSet::new(),
            parked_sessions: HashMap::new(),
            park_seq: 0,
            restoring: false,
            tab_bar_scroll: ScrollHandle::new(),
            next_tab_seq: 1,
            collapsed_git_repos: HashSet::new(),
            project_scope: String::new(),
            session_scope: String::new(),
            side_chats_parent: String::new(),
            side_chats: Vec::new(),
            side_chats_loading: false,
            side_chats_request: 0,
            coding_tabs: HashMap::new(),
            coding_ids: HashMap::new(),
            side_chat_tabs: HashMap::new(),
            markdown_tabs: HashMap::new(),
            plan_tabs: HashMap::new(),
            diff_cache: HashMap::new(),
            shell_inspector: async_cards::ShellTaskInspectorState::default(),
            new_tab_search,
            quick_files: Vec::new(),
            quick_files_query: String::new(),
            quick_files_loading: false,
            quick_files_request: 0,
            selection: TimelineSelection::default(),
            selection_surface: None,
            context_menu_open: Rc::new(Cell::new(false)),
            focus_handle: cx.focus_handle(),
            focus_pending: false,
            workspace_root_cache: RefCell::new(WorkspaceRootCache::default()),
        }
    }

    pub(super) fn clear_selection_tracker(&mut self) {
        self.selection_surface = None;
        self.selection = TimelineSelection::default();
        self.context_menu_open.set(false);
    }

    fn alloc_tab_id(&mut self, prefix: &str) -> String {
        let seq = self.next_tab_seq;
        self.next_tab_seq += 1;
        format!("wb-{prefix}-{seq}")
    }

    pub(super) fn active_tab(&self) -> Option<&WorkbenchTab> {
        let id = self.active_tab_id.as_deref()?;
        self.tabs.iter().find(|t| t.id == id)
    }

    pub(super) fn active_terminal_tab_id(&self) -> Option<u64> {
        match self.active_tab()?.kind {
            WorkbenchTabKind::Terminal { session_id } => Some(session_id),
            _ => None,
        }
    }

    pub(super) fn active_shell_task_target(&self) -> Option<(String, String, String)> {
        if !self.workbench_open {
            return None;
        }
        match &self.active_tab()?.kind {
            WorkbenchTabKind::ShellTask {
                session_id,
                invocation_id,
                call_id,
            } => Some((session_id.clone(), invocation_id.clone(), call_id.clone())),
            _ => None,
        }
    }

    pub(super) fn active_side_chat_key(&self) -> Option<String> {
        match &self.active_tab()?.kind {
            WorkbenchTabKind::SideChat { key } => Some(key.clone()),
            _ => None,
        }
    }

    pub(super) fn rekey_side_chat(&mut self, old_key: &str, new_key: &str) {
        rekey_side_chat_in_maps(&mut self.tabs, &mut self.parked_sessions, old_key, new_key);
    }

    pub(super) fn purge_side_chat(&mut self, side_chat_id: &str) -> bool {
        self.coding_tabs.retain(|(sid, _, _), _| sid != side_chat_id);
        self.coding_ids.retain(|(sid, _, _), _| sid != side_chat_id);
        self.side_chats.retain(|s| s.id != side_chat_id);
        self.side_chat_tabs.remove(side_chat_id);
        let matches_side_chat = |kind: &WorkbenchTabKind| {
            matches!(kind, WorkbenchTabKind::SideChat { key } if key == side_chat_id)
                || matches!(
                    kind,
                    WorkbenchTabKind::Subagent { session_id, .. }
                        | WorkbenchTabKind::ShellTask { session_id, .. }
                        | WorkbenchTabKind::AsyncTask { session_id, .. }
                        if session_id == side_chat_id
                )
        };
        let removed_active_tab = self
            .active_tab()
            .is_some_and(|t| matches_side_chat(&t.kind));
        let before = self.tabs.len();
        self.tabs.retain(|t| !matches_side_chat(&t.kind));
        let removed_from_tabs = self.tabs.len() != before;
        if removed_active_tab {
            self.clear_selection_tracker();
            self.active_tab_id = self.tabs.first().map(|t| t.id.clone());
            if self.tabs.is_empty() {
                self.workbench_open = false;
                self.workbench_expanded = false;
            }
        }
        purge_side_chat_in_parked(&mut self.parked_sessions, side_chat_id);
        removed_from_tabs
    }

    pub(super) fn purge_session(&mut self, session_id: &str) -> bool {
        self.parked_sessions.remove(session_id);
        let mut removed_side_chat_ids: HashSet<String> = self
            .side_chat_tabs
            .values()
            .filter(|s| s.parent_session_id == session_id)
            .filter_map(|s| s.session_id.clone())
            .collect();
        self.side_chat_tabs
            .retain(|_, s| s.parent_session_id != session_id);
        let is_current = self.session_scope == session_id;
        if self.side_chats_parent == session_id {
            self.side_chats_request += 1;
            for item in &self.side_chats {
                removed_side_chat_ids.insert(item.id.clone());
            }
            self.side_chats_parent.clear();
            self.side_chats.clear();
            self.side_chats_loading = false;
        }
        self.coding_tabs.retain(|(sid, _, _), _| sid != session_id && !removed_side_chat_ids.contains(sid));
        self.coding_ids.retain(|(sid, _, _), _| sid != session_id && !removed_side_chat_ids.contains(sid));
        if is_current {
            self.plan_tabs.clear();
        }
        let removed_active_tab = self.active_tab().is_some_and(|t| match &t.kind {
            WorkbenchTabKind::Subagent {
                session_id: sid, ..
            }
            | WorkbenchTabKind::ShellTask {
                session_id: sid, ..
            }
            | WorkbenchTabKind::AsyncTask {
                session_id: sid, ..
            } => sid == session_id || removed_side_chat_ids.contains(sid),
            WorkbenchTabKind::PlanArtifact { .. } => is_current,
            WorkbenchTabKind::SideChat { key } => !self.side_chat_tabs.contains_key(key),
            _ => false,
        });
        let before = self.tabs.len();
        self.tabs.retain(|t| match &t.kind {
            WorkbenchTabKind::Subagent {
                session_id: sid, ..
            }
            | WorkbenchTabKind::ShellTask {
                session_id: sid, ..
            }
            | WorkbenchTabKind::AsyncTask {
                session_id: sid, ..
            } => sid != session_id && !removed_side_chat_ids.contains(sid),
            WorkbenchTabKind::PlanArtifact { .. } => !is_current,
            WorkbenchTabKind::SideChat { key } => self.side_chat_tabs.contains_key(key),
            _ => true,
        });
        let changed = self.tabs.len() != before;
        if removed_active_tab {
            self.clear_selection_tracker();
            self.active_tab_id = self.tabs.first().map(|t| t.id.clone());
            if self.tabs.is_empty() {
                self.workbench_open = false;
                self.workbench_expanded = false;
            }
        }
        changed
    }

    fn prune_parked_sessions(&mut self, active_sid: &str, cx: &App) {
        // A parked entry may be the only way back to an unsent draft.
        let protected: HashSet<_> = self
            .side_chat_tabs
            .values()
            .filter(|s| {
                s.vm.running
                    || !s.can_refresh()
                    || s.pending_user_message.is_some()
                    || s.unconfirmed.is_some()
                    || s.plan_mode
                    || !s.pending_attachments.is_empty()
                    || s.uploading_attachments > 0
                    || s.composer.read(cx).text().len() > 0
            })
            .map(|s| s.parent_session_id.clone())
            .collect();
        let mut evicted = HashSet::new();
        while self.parked_sessions.len() > MAX_PARKED_SESSIONS {
            let victim = self
                .parked_sessions
                .iter()
                .filter(|(sid, _)| !protected.contains(*sid))
                .min_by_key(|(_, parked)| parked.seq)
                .map(|(sid, _)| sid.clone());
            let Some(victim) = victim else {
                break;
            };
            self.parked_sessions.remove(&victim);
            evicted.insert(victim);
        }
        let retained: HashSet<_> = self.tabs.iter()
            .chain(self.parked_sessions.values().flat_map(|p| &p.tabs))
            .filter_map(|tab| tab.kind.coding_key()).collect();
        self.coding_tabs.retain(|key, _| retained.contains(key));
        let referenced_side_chats: HashSet<_> = self
            .tabs
            .iter()
            .chain(self.parked_sessions.values().flat_map(|p| &p.tabs))
            .filter_map(|tab| tab.kind.chat_source())
            .collect();
        self.side_chat_tabs.retain(|k, s| {
            if protected.contains(&s.parent_session_id)
                || referenced_side_chats.contains(k.as_str())
            {
                return true;
            }
            if evicted.contains(&s.parent_session_id) {
                return false;
            }
            s.session_id.is_some() || s.parent_session_id == active_sid
        });
    }
}

pub(super) fn repo_change_count(repo: &GitRepoStatus) -> usize {
    if !repo.files.is_empty() {
        repo.files.len()
    } else if repo.pointer_change.is_some() {
        1
    } else {
        0
    }
}

pub(super) fn total_git_change_count(status: &WorkspaceGitStatus) -> usize {
    normalized_git_repos(status)
        .iter()
        .map(repo_change_count)
        .sum()
}

pub(super) fn git_change_labels(file: &crate::api::types::GitFileChange) -> (&str, String) {
    if file.status == "R" && !file.original_path.is_empty() {
        return (&file.path, format!("原路径 {}", file.original_path));
    }
    let (name, dir) = split_filename_dir(&file.path);
    (name, dir.to_owned())
}

pub(super) fn format_submodule_pointer_badge(
    pointer: &crate::api::types::GitSubmodulePointerChange,
) -> String {
    let mut badge = match (pointer.old_sha.as_str(), pointer.new_sha.as_str()) {
        ("", new_sha) if !new_sha.is_empty() => format!("+{new_sha}"),
        (old_sha, "") if !old_sha.is_empty() => format!("-{old_sha}"),
        (old_sha, new_sha) if !old_sha.is_empty() && !new_sha.is_empty() => {
            format!("{old_sha}→{new_sha}")
        }
        _ => "指针变更".to_string(),
    };
    if !pointer.worktree_sha.is_empty() {
        badge.push('→');
        badge.push_str(&pointer.worktree_sha);
    }
    badge
}

fn normalized_git_repos(status: &WorkspaceGitStatus) -> Vec<GitRepoStatus> {
    if !status.repos.is_empty() {
        return status.repos.clone();
    }
    if !status.is_repo {
        return Vec::new();
    }
    let name = Path::new(&status.root)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("当前仓库")
        .to_string();
    vec![GitRepoStatus {
        name,
        root: status.root.clone(),
        branch: status.branch.clone(),
        dirty: !status.files.is_empty(),
        ahead: status.ahead,
        behind: status.behind,
        files: status.files.clone(),
        total_added: status.total_added,
        total_removed: status.total_removed,
        error: status.error.clone(),
        is_submodule: false,
        parent_root: String::new(),
        submodule_rel_path: String::new(),
        pointer_change: None,
    }]
}

fn short_file_name(path: &str) -> String {
    let cleaned = path.replace('\\', "/");
    cleaned
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

pub(super) fn markdown_parent_dir(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let idx = trimmed.rfind(['/', '\\'])?;
    if idx == 0 {
        return Some("/".to_string());
    }
    let parent = &trimmed[..idx];
    if parent.len() == 2 && parent.as_bytes()[1] == b':' {
        Some(format!("{parent}/"))
    } else {
        Some(parent.to_string())
    }
}

fn paths_refer_to_same_file(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    false
}

fn format_blockquote(selected: &str) -> String {
    let mut out = String::new();
    for line in selected.trim_matches(['\r', '\n']).lines() {
        out.push('>');
        if !line.is_empty() {
            out.push(' ');
            out.push_str(line);
        }
        out.push('\n');
    }
    out.push('\n');
    out
}

// Layout and drag ratios must use the same width. The workspace row excludes
// window insets, so its bounds alone cannot invert the layout calculation.
fn workbench_width_basis(viewport: f32, sidebar_visible: bool) -> (f32, f32) {
    let vw = viewport.max(960.0);
    let sidebar = if vw >= 1600.0 {
        264.0
    } else if vw >= 1280.0 {
        248.0
    } else {
        236.0
    };
    (sidebar, if sidebar_visible { vw - sidebar } else { vw })
}

impl TukaApp {
    pub(super) fn active_workbench_supports_quote(&self) -> bool {
        matches!(
            self.right_wb.active_tab().map(|t| &t.kind),
            Some(
                WorkbenchTabKind::GitDiff { .. }
                    | WorkbenchTabKind::Markdown { .. }
                    | WorkbenchTabKind::PlanArtifact { .. }
            )
        )
    }

    pub(super) fn workspace_root_for_path(&self, path: Option<&str>) -> String {
        let roots: &[String] = if !self.current_vm.workspace_roots.is_empty() {
            &self.current_vm.workspace_roots
        } else {
            &self.workspace.context.roots
        };
        if let Some(target) = path.map(str::trim).filter(|p| !p.is_empty())
            && let Some(matched) = self.right_wb.workspace_root_cache.borrow_mut().resolve(
                self.api.remote.is_none(),
                roots,
                target,
            )
        {
            return matched;
        }
        roots
            .first()
            .cloned()
            .unwrap_or_else(|| self.settings.workspace_dir.clone())
    }

    pub(super) fn effective_workbench_ratio(&self) -> f32 {
        self.right_wb
            .width_ratio
            .unwrap_or(self.preferences.right_workbench_ratio)
            .clamp(0.30, 0.72)
    }

    /// Computes responsive `(sidebar_width, overview_drawer_width, workbench_width)`.
    pub(super) fn right_pane_widths(&self) -> (f32, f32, f32) {
        let (sidebar, avail) = workbench_width_basis(self.last_viewport_width, self.sidebar_visible);
        let ratio = self.effective_workbench_ratio();
        if self.last_viewport_width >= 1600.0 {
            let wb = (avail * ratio).clamp(540.0, (avail - 460.0).max(540.0));
            (sidebar, 340.0, wb)
        } else if self.last_viewport_width >= 1280.0 {
            let wb = (avail * ratio).clamp(480.0, (avail - 420.0).max(480.0));
            (sidebar, 332.0, wb)
        } else {
            let wb = (avail * ratio.max(0.48)).clamp(360.0, (avail - 360.0).max(360.0));
            (sidebar, 320.0, wb)
        }
    }

    pub(super) fn sync_inspector_visible_compat(&mut self) {
        self.inspector_visible = self.right_wb.workbench_open || self.right_wb.overview_open;
    }

    pub(super) fn ensure_workbench_responsive(&mut self) {
        self.right_wb.workbench_open = true;
        self.right_wb.overview_open = false;
        self.right_wb.focus_pending = true;
        let vw = self.last_viewport_width;
        if vw > 0.0 && vw < 1260.0 {
            self.sidebar_visible = false;
        }
        self.sync_inspector_visible_compat();
    }

    pub(super) fn toggle_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_page != ActivePage::Chat {
            return;
        }
        self.right_wb.overview_open = !self.right_wb.overview_open;
        if self.right_wb.overview_open {
            if !self.right_wb.workbench_open {
                self.right_wb.focus_pending = true;
                if self.is_compact_viewport() {
                    self.sidebar_visible = false;
                }
            }
            self.refresh_git_status(cx);
            self.refresh_side_chats(cx);
            if let Some(cards) = self.task_cards.clone() {
                cards.update(cx, |c, cx| c.refresh(cx));
            }
        } else if !self.right_wb.workbench_open {
            self.right_wb.focus_pending = false;
            self.restore_focus_after_inspector_hide(window, cx);
        }
        self.sync_inspector_visible_compat();
        cx.notify();
    }

    pub(super) fn toggle_workbench(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_page != ActivePage::Chat {
            return;
        }
        if self.right_wb.workbench_open {
            self.right_wb.workbench_open = false;
            self.right_wb.workbench_expanded = false;
            self.right_wb.overview_open = false;
            self.right_wb.clear_selection_tracker();
            self.terminal.detach(cx);
            self.sync_inspected_async_task(cx);
            self.sync_inspected_shell_task(cx);
            self.sync_inspector_visible_compat();
            self.restore_focus_after_inspector_hide(window, cx);
        } else {
            self.ensure_workbench_responsive();
            if self.right_wb.tabs.is_empty() {
                self.open_new_workbench_tab(window, cx);
                return;
            }
            if self.right_wb.active_tab().is_none() {
                self.right_wb.active_tab_id = self.right_wb.tabs.first().map(|t| t.id.clone());
            }
            if let Some(WorkbenchTabKind::Terminal { session_id }) =
                self.right_wb.active_tab().map(|t| t.kind.clone())
            {
                if let (Some(m), Ok(r)) = (Self::terminal_manager(cx), self.terminal_route()) {
                    let g = r.group.clone();
                    let mut m = m.borrow_mut();
                    if m.get(session_id)
                        .is_some_and(|s| !s.closed() && s.group == g)
                    {
                        let l = m.layouts.entry(g).or_default();
                        l.expanded = true;
                        l.active = Some(session_id);
                    }
                }
            }
            self.sync_inspected_async_task(cx);
            self.sync_inspected_shell_task(cx);
            self.refresh_git_status(cx);
        }
        cx.notify();
    }

    pub(super) fn close_right_panes(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.right_wb.workbench_open
            && !self.right_wb.overview_open
            && !self.right_wb.workbench_expanded
        {
            return false;
        }
        self.right_wb.workbench_open = false;
        self.right_wb.overview_open = false;
        self.right_wb.workbench_expanded = false;
        self.right_wb.clear_selection_tracker();
        self.selected_agent = None;
        self.diff_fullscreen = false;
        self.terminal.detach(cx);
        self.sync_inspected_async_task(cx);
        self.sync_inspected_shell_task(cx);
        self.sync_inspector_visible_compat();
        true
    }

    pub(super) fn scroll_active_workbench_tab_into_view(&self) {
        if let Some(active_id) = self.right_wb.active_tab_id.as_deref()
            && let Some(idx) = self.right_wb.tabs.iter().position(|t| t.id == active_id)
        {
            self.right_wb.tab_bar_scroll.scroll_to_item(idx);
        }
    }

    pub(super) fn insert_or_replace_new_tab(&mut self, tab: WorkbenchTab) {
        self.ensure_workbench_responsive();
        if let Some(active_id) = self.right_wb.active_tab_id.clone()
            && let Some(idx) = self.right_wb.tabs.iter().position(|t| t.id == active_id)
            && matches!(self.right_wb.tabs[idx].kind, WorkbenchTabKind::NewTab)
        {
            let id = tab.id.clone();
            self.right_wb.tabs[idx] = tab;
            self.right_wb.active_tab_id = Some(id);
            self.scroll_active_workbench_tab_into_view();
            return;
        }
        let id = tab.id.clone();
        self.right_wb.tabs.push(tab);
        self.right_wb.active_tab_id = Some(id);
        self.scroll_active_workbench_tab_into_view();
    }

    pub(super) fn open_new_workbench_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_page != ActivePage::Chat || window.has_active_dialog(cx) {
            return;
        }
        self.ensure_workbench_responsive();
        self.terminal.detach(cx);
        self.terminal.focus = None;
        if let Some(existing) = self
            .right_wb
            .tabs
            .iter()
            .find(|t| matches!(t.kind, WorkbenchTabKind::NewTab))
        {
            self.right_wb.active_tab_id = Some(existing.id.clone());
        } else {
            let id = self.right_wb.alloc_tab_id("new");
            self.right_wb.tabs.push(WorkbenchTab {
                id: id.clone(),
                title: "新标签页".to_string(),
                kind: WorkbenchTabKind::NewTab,
            });
            self.right_wb.active_tab_id = Some(id);
        }
        self.scroll_active_workbench_tab_into_view();
        self.refresh_quick_files("", cx);
        self.right_wb
            .new_tab_search
            .focus_handle(cx)
            .focus(window, cx);
        cx.notify();
    }

    pub(super) fn select_workbench_tab(
        &mut self,
        tab_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(kind) = self
            .right_wb
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.kind.clone())
        else {
            return;
        };
        self.right_wb.active_tab_id = Some(tab_id.to_string());
        self.scroll_active_workbench_tab_into_view();
        if let WorkbenchTabKind::Subagent { session_id, invocation_id, call_id, .. } = &kind {
            self.selected_agent = Some((session_id.clone(), invocation_id.clone(), call_id.clone()));
        }
        match kind {
            WorkbenchTabKind::Terminal { session_id } => {
                if let (Some(m), Ok(r)) = (Self::terminal_manager(cx), self.terminal_route()) {
                    let g = r.group.clone();
                    let mut m = m.borrow_mut();
                    if m.get(session_id).is_some_and(|s| !s.closed() && s.group == g) {
                        let l = m.layouts.entry(g).or_default();
                        l.expanded = true;
                        l.active = Some(session_id);
                    }
                }
                self.terminal.focus = Some(session_id);
                self.right_wb.focus_handle.focus(window, cx);
            }
            WorkbenchTabKind::SideChat { key } => {
                self.terminal.detach(cx);
                if let Some(st) = self.right_wb.side_chat_tabs.get(&key) {
                    st.composer.focus_handle(cx).focus(window, cx);
                } else {
                    self.right_wb.focus_handle.focus(window, cx);
                }
            }
            WorkbenchTabKind::NewTab => {
                self.terminal.detach(cx);
                self.refresh_quick_files(&self.right_wb.quick_files_query.clone(), cx);
                self.right_wb
                    .new_tab_search
                    .focus_handle(cx)
                    .focus(window, cx);
            }
            WorkbenchTabKind::GitChanges => {
                self.terminal.detach(cx);
                self.refresh_git_status(cx);
                self.right_wb.focus_handle.focus(window, cx);
            }
            WorkbenchTabKind::AsyncTasks => {
                self.terminal.detach(cx);
                if let Some(cards) = self.async_cards(cx) {
                    cards.update(cx, |c, cx| c.refresh(cx));
                }
                self.right_wb.focus_handle.focus(window, cx);
            }
            _ => {
                self.terminal.detach(cx);
                self.right_wb.focus_handle.focus(window, cx);
            }
        }
        self.sync_inspected_async_task(cx);
        self.sync_inspected_shell_task(cx);
        cx.notify();
    }

    pub(super) fn close_active_workbench_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) || self.active_page != ActivePage::Chat {
            return;
        }
        if self.right_wb.workbench_open {
            if let Some(active_id) = self
                .right_wb
                .active_tab_id
                .clone()
                .or_else(|| self.right_wb.tabs.last().map(|t| t.id.clone()))
            {
                self.close_workbench_tab(&active_id, window, cx);
            } else if self.close_right_panes(cx) {
                self.restore_focus_after_inspector_hide(window, cx);
                cx.notify();
            }
            return;
        }
        if self.right_wb.overview_open && self.close_right_panes(cx) {
            self.restore_focus_after_inspector_hide(window, cx);
            cx.notify();
        }
    }

    pub(super) fn close_workbench_tab(
        &mut self,
        tab_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = self.right_wb.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        let kind = self.right_wb.tabs[idx].kind.clone();
        if let WorkbenchTabKind::Terminal { session_id } = kind {
            // Delegate terminal close to existing foreground-job confirmation flow.
            self.close_terminal_tab_from_workbench(session_id, window, cx);
            return;
        }
        self.remove_workbench_tab_at(idx, window, cx);
    }

    pub(super) fn remove_workbench_tab_at(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if idx >= self.right_wb.tabs.len() {
            return;
        }
        if let WorkbenchTabKind::SideChat { key } = &self.right_wb.tabs[idx].kind
            && self
                .right_wb
                .side_chat_tabs
                .get(key)
                .is_some_and(SideChatTabState::rolling_back)
        {
            self.set_banner("请等待回滚完成后再关闭侧边会话", true, cx);
            return;
        }
        let removed = self.right_wb.tabs.remove(idx);
        match &removed.kind {
            WorkbenchTabKind::Markdown { path } => {
                self.right_wb.markdown_tabs.remove(path);
            }
            WorkbenchTabKind::PlanArtifact { key } => {
                self.right_wb.plan_tabs.remove(key);
            }
            WorkbenchTabKind::SideChat { key } => {
                // Unsaved draft side chats are discarded cleanly on close;
                // idle persisted side chats release their VM history so memory stays bounded.
                if let Some(st) = self.right_wb.side_chat_tabs.get_mut(key) {
                    if st.session_id.is_none() {
                        self.right_wb.side_chat_tabs.remove(key);
                    } else if st.ready_to_send() {
                        st.vm = SessionViewModel::default();
                        st.timeline_plan_cache = Default::default();
                        st.requests.current = SideChatRequest::Unloaded;
                    }
                }
            }
            WorkbenchTabKind::Subagent {
                session_id,
                invocation_id,
                call_id,
                ..
            } => {
                self.right_wb.coding_tabs.remove(&(session_id.clone(), invocation_id.clone(), call_id.clone()));
                if self.selected_agent.as_ref()
                    == Some(&(
                        session_id.clone(),
                        invocation_id.clone(),
                        call_id.clone(),
                    ))
                {
                    self.selected_agent = None;
                }
            }
            WorkbenchTabKind::ShellTask { .. } => {
                self.right_wb.shell_inspector.clear();
            }
            _ => {}
        }
        if self.right_wb.tabs.is_empty() {
            self.right_wb.active_tab_id = None;
            self.right_wb.workbench_open = false;
            self.right_wb.workbench_expanded = false;
            self.right_wb.overview_open = false;
            self.right_wb.clear_selection_tracker();
            self.terminal.detach(cx);
            self.sync_inspected_async_task(cx);
            self.sync_inspected_shell_task(cx);
            self.sync_inspector_visible_compat();
            self.restore_focus_after_inspector_hide(window, cx);
        } else if self.right_wb.active_tab_id.as_deref() == Some(&removed.id) {
            let next_idx = idx.saturating_sub(1).min(self.right_wb.tabs.len() - 1);
            let next_id = self.right_wb.tabs[next_idx].id.clone();
            self.select_workbench_tab(&next_id, window, cx);
            return;
        }
        self.sync_inspected_async_task(cx);
        self.sync_inspected_shell_task(cx);
        cx.notify();
    }

    pub(super) fn remove_terminal_workbench_tab(
        &mut self,
        session_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(idx) = self.right_wb.tabs.iter().position(|t| {
            matches!(
                t.kind,
                WorkbenchTabKind::Terminal { session_id: sid } if sid == session_id
            )
        }) {
            self.remove_workbench_tab_at(idx, window, cx);
        }
    }

    fn workbench_tab_shortcut(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let ctrl = mods.control && !mods.platform && !mods.alt;
        let cmd = mods.platform && !mods.control && !mods.alt;
        let brackets = (cfg!(windows) && ctrl) || (cfg!(target_os = "macos") && cmd);
        let tabs = &self.right_wb.tabs;
        let next = if cfg!(windows)
            && ctrl
            && !mods.shift
            && let &[digit @ b'1'..=b'9'] = key.as_bytes()
        {
            if digit == b'9' {
                tabs.last()
            } else {
                tabs.get(usize::from(digit - b'1'))
            }
        } else {
            // GPUI can report Shift+[ and Shift+] as braces with Shift cleared.
            let delta = match key {
                "tab" if ctrl && mods.shift => -1,
                "tab" if ctrl => 1,
                "{" if brackets => -1,
                "}" if brackets => 1,
                "[" if brackets && mods.shift => -1,
                "]" if brackets && mods.shift => 1,
                _ => return,
            };
            if tabs.len() <= 1 {
                cx.stop_propagation();
                return;
            }
            let cur = tabs
                .iter()
                .position(|t| Some(&t.id) == self.right_wb.active_tab_id.as_ref())
                .unwrap_or(0);
            tabs.get((cur as isize + delta).rem_euclid(tabs.len() as isize) as usize)
        };
        cx.stop_propagation();
        if !window.has_active_dialog(cx)
            && let Some(tab) = next
            && Some(&tab.id) != self.right_wb.active_tab_id.as_ref()
        {
            let id = tab.id.clone();
            self.select_workbench_tab(&id, window, cx);
        }
    }

    // ==================== Quick Files Search ====================

    pub(super) fn refresh_quick_files(&mut self, query: &str, cx: &mut Context<Self>) {
        self.right_wb.quick_files_query = query.to_string();
        self.right_wb.quick_files_request += 1;
        let req_id = self.right_wb.quick_files_request;
        self.right_wb.quick_files_loading = true;
        let api = self.api.clone();
        let rt = self.rt.clone();
        let project = self.selected_project.clone();
        let session = self.current_vm.session_id.clone();
        let q = query.to_string();
        let markdown_only = q.trim().is_empty();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    api.workspace_files(&project, &session, &q, markdown_only, 40)
                        .await
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.right_wb.quick_files_request != req_id {
                    return;
                }
                this.right_wb.quick_files_loading = false;
                if let Ok(Ok(files)) = result {
                    this.right_wb.quick_files = files;
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ==================== Markdown Preview Tab ====================

    pub(super) fn open_markdown_preview_tab(
        &mut self,
        raw_path: String,
        cx: &mut Context<Self>,
    ) {
        self.open_markdown_preview_tab_with_fallback(raw_path, None, cx);
    }

    pub(super) fn open_markdown_preview_tab_with_fallback(
        &mut self,
        raw_path: String,
        fallback_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let strip_query = |raw: &str| -> String {
            raw.split('#')
                .next()
                .unwrap_or(raw)
                .split('?')
                .next()
                .unwrap_or(raw)
                .trim()
                .to_string()
        };
        let mut path = strip_query(&raw_path);
        if path.is_empty() {
            return;
        }
        let fallback_path = fallback_path
            .map(|p| strip_query(&p))
            .filter(|p| !p.is_empty() && p != &path);
        if self.api.remote.is_none() && Path::new(&path).is_relative() {
            let roots: &[String] = if !self.current_vm.workspace_roots.is_empty() {
                &self.current_vm.workspace_roots
            } else {
                &self.workspace.context.roots
            };
            if let Some(resolved) = roots
                .iter()
                .filter(|r| !r.is_empty())
                .map(|r| Path::new(r).join(&path))
                .find(|candidate| candidate.is_file())
            {
                path = resolved.to_string_lossy().into_owned();
            }
        }
        let is_local = self.api.remote.is_none();
        let title = short_file_name(&path);
        if let Some((existing_id, existing_path)) = self.right_wb.tabs.iter().find_map(|t| {
            if let WorkbenchTabKind::Markdown { path: p } = &t.kind
                && (p == &path || (is_local && paths_refer_to_same_file(p, &path)))
            {
                Some((t.id.clone(), p.clone()))
            } else {
                None
            }
        }) {
            if let Some(entry) = self.right_wb.markdown_tabs.get_mut(&existing_path)
                && entry.fallback_path.is_none()
                && fallback_path.as_deref() != Some(existing_path.as_str())
            {
                entry.fallback_path = fallback_path;
            }
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(existing_id);
            self.scroll_active_workbench_tab_into_view();
            self.reload_markdown_tab(&existing_path, cx);
            cx.notify();
            return;
        }
        let tab_id = self.right_wb.alloc_tab_id("md");
        self.right_wb.markdown_tabs.insert(
            path.clone(),
            MarkdownTabState::new(path.clone(), fallback_path, false),
        );
        self.insert_or_replace_new_tab(WorkbenchTab {
            id: tab_id,
            title,
            kind: WorkbenchTabKind::Markdown { path: path.clone() },
        });
        self.reload_markdown_tab(&path, cx);
        cx.notify();
    }

    pub(super) fn reload_markdown_tab(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.right_wb.markdown_tabs.get_mut(path) else {
            return;
        };
        entry.loading = true;
        entry.error = None;
        entry.request_gen += 1;
        let req_gen = entry.request_gen;
        let path_owned = path.to_string();
        let fallback_for_fetch = entry.fallback_path.clone();
        let api = self.api.clone();
        let rt = self.rt.clone();
        let project = self.selected_project.clone();
        let session = self.current_vm.session_id.clone();

        // Always load via daemon `/api/chat/workspace/file` for both local and remote
        // instances so canonicalize, extension, sensitive/denied-dir, regular-file, and
        // size security checks are uniformly enforced.
        cx.spawn(async move |this, cx| {
            let path_for_fetch = path_owned.clone();
            let result = rt
                .spawn(async move {
                    match api
                        .read_workspace_file_text(&project, &session, &path_for_fetch)
                        .await
                    {
                        Ok(text) => Ok((text, None)),
                        Err(primary_err) => {
                            if let Some(fallback) = fallback_for_fetch
                                && fallback != path_for_fetch
                                && let Ok(text) = api
                                    .read_workspace_file_text(&project, &session, &fallback)
                                    .await
                            {
                                Ok((text, Some(fallback)))
                            } else {
                                Err(primary_err)
                            }
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(entry) = this.right_wb.markdown_tabs.get_mut(&path_owned) else {
                    return;
                };
                if entry.request_gen != req_gen {
                    return;
                }
                entry.loading = false;
                match result {
                    Ok(Ok((text, Some(resolved_fallback)))) => {
                        let source_mode = entry.source_mode;
                        let markdown = IncrementalMarkdownDoc::from_complete(&text);
                        if let Some(existing_tab_id) = this.right_wb.tabs.iter().find_map(|t| {
                            matches!(&t.kind, WorkbenchTabKind::Markdown { path: p } if p == &resolved_fallback)
                                .then(|| t.id.clone())
                        }) {
                            // Deduplicate into the existing tab for the resolved fallback path.
                            this.right_wb.markdown_tabs.remove(&path_owned);
                            if let Some(existing) =
                                this.right_wb.markdown_tabs.get_mut(&resolved_fallback)
                            {
                                existing.loading = false;
                                existing.error = None;
                                existing.markdown = markdown;
                                existing.raw_text = text;
                            }
                            let was_active = this.right_wb.active_tab_id.as_deref().is_some_and(|aid| {
                                this.right_wb.tabs.iter().any(|t| {
                                    t.id == aid
                                        && matches!(&t.kind, WorkbenchTabKind::Markdown { path: p } if p == &path_owned)
                                })
                            });
                            this.right_wb.tabs.retain(|t| {
                                !matches!(&t.kind, WorkbenchTabKind::Markdown { path: p } if p == &path_owned)
                            });
                            if was_active {
                                this.right_wb.active_tab_id = Some(existing_tab_id);
                                this.scroll_active_workbench_tab_into_view();
                            }
                        } else if let Some(mut moved) =
                            this.right_wb.markdown_tabs.remove(&path_owned)
                        {
                            moved.path = resolved_fallback.clone();
                            moved.fallback_path = None;
                            moved.source_mode = source_mode;
                            moved.loading = false;
                            moved.error = None;
                            moved.markdown = markdown;
                            moved.raw_text = text;
                            this.right_wb
                                .markdown_tabs
                                .insert(resolved_fallback.clone(), moved);
                            let new_title = short_file_name(&resolved_fallback);
                            for tab in &mut this.right_wb.tabs {
                                if matches!(&tab.kind, WorkbenchTabKind::Markdown { path: p } if p == &path_owned)
                                {
                                    tab.title = new_title.clone();
                                    tab.kind = WorkbenchTabKind::Markdown {
                                        path: resolved_fallback.clone(),
                                    };
                                }
                            }
                        }
                    }
                    Ok(Ok((text, None))) => {
                        entry.markdown = IncrementalMarkdownDoc::from_complete(&text);
                        entry.raw_text = text;
                        entry.error = None;
                    }
                    Ok(Err(err)) => {
                        entry.error = Some(err.to_string());
                    }
                    Err(err) => {
                        entry.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ==================== Plan / Walkthrough Artifact Tab ====================

    pub(super) fn open_plan_artifact_tab(&mut self, key: &str, cx: &mut Context<Self>) {
        let artifacts = self.current_vm.work_artifacts();
        let Some(doc) = artifacts.documents.iter().find(|d| d.key == key) else {
            return;
        };
        let title = doc.title.to_string();
        let raw_text = doc.markdown.to_string();
        let markdown = IncrementalMarkdownDoc::from_complete(&raw_text);
        self.right_wb.plan_tabs.insert(
            key.to_string(),
            PlanTabState {
                raw_text,
                markdown,
                note_open: false,
            },
        );
        if let Some(existing) = self.right_wb.tabs.iter().find(|t| {
            matches!(&t.kind, WorkbenchTabKind::PlanArtifact { key: k } if k == key)
        }) {
            let id = existing.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            cx.notify();
            return;
        }
        let tab_id = self.right_wb.alloc_tab_id("plan");
        self.insert_or_replace_new_tab(WorkbenchTab {
            id: tab_id,
            title,
            kind: WorkbenchTabKind::PlanArtifact {
                key: key.to_string(),
            },
        });
        cx.notify();
    }

    pub(super) fn close_plan_artifact_tab(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(idx) = self.right_wb.tabs.iter().position(|t| {
            matches!(&t.kind, WorkbenchTabKind::PlanArtifact { key: k } if k == key)
        }) {
            self.remove_workbench_tab_at(idx, window, cx);
        }
    }

    // ==================== Git Changes & Diff Tab ====================

    fn git_diff_tab_title(&self, repo: &str, rel: &str) -> String {
        let is_submodule_pointer = normalized_git_repos(&self.workspace.git).iter().any(|r| {
            r.is_submodule && r.parent_root == repo && r.submodule_rel_path == rel
        });
        if is_submodule_pointer {
            format!("子模块 · {}", short_file_name(rel))
        } else {
            format!("变更 · {}", short_file_name(rel))
        }
    }

    pub(super) fn open_git_changes_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(existing) = self
            .right_wb
            .tabs
            .iter()
            .find(|t| matches!(t.kind, WorkbenchTabKind::GitChanges))
        {
            let id = existing.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.scroll_active_workbench_tab_into_view();
            self.refresh_git_status(cx);
            cx.notify();
            return;
        }
        let tab_id = self.right_wb.alloc_tab_id("changes");
        self.insert_or_replace_new_tab(WorkbenchTab {
            id: tab_id,
            title: "变更".to_string(),
            kind: WorkbenchTabKind::GitChanges,
        });
        self.refresh_git_status(cx);
        cx.notify();
    }

    pub(super) fn open_git_diff_from_changes_tab(
        &mut self,
        tab_id: &str,
        repo_root: String,
        rel_path: String,
        cx: &mut Context<Self>,
    ) {
        let rel = rel_path.trim().replace('\\', "/");
        if rel.is_empty() {
            return;
        }
        let repo = repo_root.trim().to_string();
        let title = self.git_diff_tab_title(&repo, &rel);

        // Reuse an already-open tab for the exact same file.
        if let Some(existing) = self.right_wb.tabs.iter().find(|t| {
            matches!(
                &t.kind,
                WorkbenchTabKind::GitDiff { repo_root: r, path: p, .. }
                    if r == &repo && p == &rel
            )
        }) {
            let id = existing.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.scroll_active_workbench_tab_into_view();
            self.fetch_git_diff_for_tab(repo, rel, cx);
            cx.notify();
            return;
        }

        // Drill down in-place inside the Changes tab.
        if let Some(tab) = self.right_wb.tabs.iter_mut().find(|t| {
            t.id == tab_id && matches!(t.kind, WorkbenchTabKind::GitChanges)
        }) {
            tab.title = title;
            tab.kind = WorkbenchTabKind::GitDiff {
                repo_root: repo.clone(),
                path: rel.clone(),
                preview: true,
            };
            let id = tab.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.scroll_active_workbench_tab_into_view();
            self.fetch_git_diff_for_tab(repo, rel, cx);
            cx.notify();
            return;
        }

        self.open_git_diff_tab(repo, rel, false, cx);
    }

    pub(super) fn return_to_git_changes_list(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let is_preview = self.right_wb.tabs.iter().any(|t| {
            t.id == tab_id && matches!(t.kind, WorkbenchTabKind::GitDiff { preview: true, .. })
        });
        if is_preview {
            if let Some(existing) = self
                .right_wb
                .tabs
                .iter()
                .find(|t| t.id != tab_id && matches!(t.kind, WorkbenchTabKind::GitChanges))
            {
                let existing_id = existing.id.clone();
                self.ensure_workbench_responsive();
                self.right_wb.active_tab_id = Some(existing_id);
                self.scroll_active_workbench_tab_into_view();
                self.refresh_git_status(cx);
                cx.notify();
                return;
            }
            if let Some(tab) = self.right_wb.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.title = "变更".to_string();
                tab.kind = WorkbenchTabKind::GitChanges;
                let id = tab.id.clone();
                self.ensure_workbench_responsive();
                self.right_wb.active_tab_id = Some(id);
                self.scroll_active_workbench_tab_into_view();
                self.refresh_git_status(cx);
                cx.notify();
                return;
            }
        }
        self.open_git_changes_tab(cx);
    }

    pub(super) fn open_git_diff_tab(
        &mut self,
        repo_root: String,
        rel_path: String,
        pin: bool,
        cx: &mut Context<Self>,
    ) {
        let rel = rel_path.trim().replace('\\', "/");
        if rel.is_empty() {
            return;
        }
        let repo = repo_root.trim().to_string();
        let title = self.git_diff_tab_title(&repo, &rel);

        // Reuse already pinned exact match first
        if let Some(existing) = self.right_wb.tabs.iter().find(|t| {
            matches!(
                &t.kind,
                WorkbenchTabKind::GitDiff { repo_root: r, path: p, .. }
                    if r == &repo && p == &rel
            )
        }) {
            let id = existing.id.clone();
            if pin
                && let Some(tab) = self.right_wb.tabs.iter_mut().find(|t| t.id == id)
                && let WorkbenchTabKind::GitDiff { preview, .. } = &mut tab.kind
            {
                *preview = false;
            }
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.fetch_git_diff_for_tab(repo, rel, cx);
            cx.notify();
            return;
        }

        // Reuse single preview diff tab on single-click to prevent tab explosion
        if !pin
            && let Some(preview_tab) = self.right_wb.tabs.iter_mut().find(|t| {
                matches!(&t.kind, WorkbenchTabKind::GitDiff { preview: true, .. })
            })
        {
            preview_tab.title = title;
            preview_tab.kind = WorkbenchTabKind::GitDiff {
                repo_root: repo.clone(),
                path: rel.clone(),
                preview: true,
            };
            let id = preview_tab.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.fetch_git_diff_for_tab(repo, rel, cx);
            cx.notify();
            return;
        }

        let tab_id = self.right_wb.alloc_tab_id("diff");
        self.insert_or_replace_new_tab(WorkbenchTab {
            id: tab_id,
            title,
            kind: WorkbenchTabKind::GitDiff {
                repo_root: repo.clone(),
                path: rel.clone(),
                preview: !pin,
            },
        });
        self.fetch_git_diff_for_tab(repo, rel, cx);
        cx.notify();
    }

    pub(super) fn fetch_git_diff_for_tab(
        &mut self,
        repo_root: String,
        rel_path: String,
        cx: &mut Context<Self>,
    ) {
        let cache_key = (repo_root.clone(), rel_path.clone());
        // Bound diff cache size so preview clicks across many files never grow unbounded.
        if self.right_wb.diff_cache.len() >= 16 && !self.right_wb.diff_cache.contains_key(&cache_key) {
            let open_keys: HashSet<(String, String)> = self
                .right_wb
                .tabs
                .iter()
                .filter_map(|t| match &t.kind {
                    WorkbenchTabKind::GitDiff { repo_root, path, .. } => {
                        Some((repo_root.clone(), path.clone()))
                    }
                    _ => None,
                })
                .collect();
            self.right_wb.diff_cache.retain(|k, _| open_keys.contains(k));
        }
        let entry = self.right_wb.diff_cache.entry(cache_key.clone()).or_default();
        entry.loading = true;
        entry.error = None;
        entry.request_gen += 1;
        let req_gen = entry.request_gen;

        let api = self.api.clone();
        let rt = self.rt.clone();
        let project = self.selected_project.clone();
        let session = self.current_vm.session_id.clone();
        let repo_req = repo_root.clone();
        let rel_req = rel_path.clone();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    api.workspace_git_diff_for_repo(&project, &session, &repo_req, &rel_req)
                        .await
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(entry) = this.right_wb.diff_cache.get_mut(&cache_key) else {
                    return;
                };
                if entry.request_gen != req_gen {
                    return;
                }
                entry.loading = false;
                match result {
                    Ok(Ok(diff)) => {
                        entry.diff = Some(diff);
                        entry.error = None;
                    }
                    Ok(Err(err)) => {
                        entry.error = Some(err.to_string());
                    }
                    Err(err) => {
                        entry.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ==================== Workspace Context Tab ====================

    pub(super) fn open_context_workbench_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(existing) = self
            .right_wb
            .tabs
            .iter()
            .find(|t| matches!(t.kind, WorkbenchTabKind::Context))
        {
            let id = existing.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            cx.notify();
            return;
        }
        let tab_id = self.right_wb.alloc_tab_id("ctx");
        self.insert_or_replace_new_tab(WorkbenchTab {
            id: tab_id,
            title: "工作区上下文".to_string(),
            kind: WorkbenchTabKind::Context,
        });
        cx.notify();
    }

    // ==================== Subagent Tab ====================

    pub(super) fn chat_vm(&self, sid: &str) -> Option<&SessionViewModel> {
        if sid == self.current_vm.session_id {
            return Some(&self.current_vm);
        }
        self.right_wb
            .side_chat_tabs
            .get(sid)
            .filter(|st| {
                st.parent_session_id == self.current_vm.session_id
                    && st.session_id.as_deref() == Some(sid)
            })
            .map(|st| &st.vm)
    }

    pub(super) fn open_subagent_workbench_tab(
        &mut self,
        session_id: String,
        invocation_id: String,
        call_id: String,
        cx: &mut Context<Self>,
    ) {
        let tc = self
            .chat_vm(&session_id)
            .and_then(|vm| vm.tool_call(&invocation_id, &call_id));
        let agent = match tc.map(|tc| tc.name.as_str()) {
            Some("coding_agent") => SubagentKind::Coding,
            Some("computer_agent") => SubagentKind::Computer,
            _ => SubagentKind::Browser,
        };
        let label = match agent {
            SubagentKind::Browser => "浏览器子代理",
            SubagentKind::Computer => "桌面控制子代理",
            SubagentKind::Coding => "编码子代理",
        };
        let mut title = label.to_string();
        if agent == SubagentKind::Coding
            && let Some(task) = tc.and_then(|tc| tc.args.as_ref()?["task"].as_str())
                .and_then(|t| t.lines().next()).filter(|t| !t.trim().is_empty())
        {
            title.push_str(" · ");
            title.extend(task.trim().chars().take(28));
        }
        let key = (session_id.clone(), invocation_id.clone(), call_id.clone());
        self.selected_agent = Some(key.clone());
        let kind = WorkbenchTabKind::Subagent { session_id, invocation_id, call_id, agent };
        if agent == SubagentKind::Coding {
            self.right_wb.coding_tabs.entry(key.clone()).or_default();
            self.sync_coding_tab(&key, Some(Intent::Read), cx);
        }
        if let Some(tab) = self
            .right_wb
            .tabs
            .iter_mut()
            .find(|t| t.kind.shares_agent_tab(&kind))
        {
            tab.title = title;
            tab.kind = kind;
            self.right_wb.active_tab_id = Some(tab.id.clone());
            self.ensure_workbench_responsive();
            self.scroll_active_workbench_tab_into_view();
        } else {
            let id = self.right_wb.alloc_tab_id("agent");
            self.insert_or_replace_new_tab(WorkbenchTab {
                id,
                title,
                kind,
            });
        }
        cx.notify();
    }

    fn shell_task_is_background(
        &self,
        session_id: &str,
        invocation_id: &str,
        call_id: &str,
    ) -> bool {
        self.chat_vm(session_id)
            .and_then(|vm| vm.tool_call(invocation_id, call_id))
            .and_then(|tc| tc.args.as_ref()?.get("background")?.as_bool())
            == Some(true)
    }

    fn shell_task_tab_title(
        &self,
        session_id: &str,
        invocation_id: &str,
        call_id: &str,
    ) -> &'static str {
        if self.shell_task_is_background(session_id, invocation_id, call_id) {
            "后台命令"
        } else {
            "前台命令"
        }
    }

    pub(super) fn open_shell_workbench_tab(
        &mut self,
        session_id: String,
        invocation_id: String,
        call_id: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(task_id) = self
            .chat_vm(&session_id)
            .and_then(|vm| vm.tool_call(&invocation_id, &call_id))
            .and_then(|tc| tc.background_task_id().map(str::to_owned))
        {
            self.promote_shell_tab_to_async(&session_id, &invocation_id, &call_id, &task_id, cx);
            self.open_async_task_workbench_tab(session_id, task_id, cx);
            return;
        }
        let title = self
            .shell_task_tab_title(&session_id, &invocation_id, &call_id)
            .to_string();
        let kind = WorkbenchTabKind::ShellTask {
            session_id,
            invocation_id,
            call_id,
        };
        if let Some(tab) = self
            .right_wb
            .tabs
            .iter_mut()
            .find(|t| matches!(t.kind, WorkbenchTabKind::ShellTask { .. }))
        {
            tab.title = title;
            tab.kind = kind;
            self.right_wb.active_tab_id = Some(tab.id.clone());
            self.ensure_workbench_responsive();
            self.scroll_active_workbench_tab_into_view();
        } else {
            let id = self.right_wb.alloc_tab_id("shell");
            self.insert_or_replace_new_tab(WorkbenchTab {
                id,
                title,
                kind,
            });
        }
        self.sync_inspected_async_task(cx);
        self.sync_inspected_shell_task(cx);
        cx.notify();
    }

    pub(super) fn active_shell_call_for(&self, sid: &str, cx: &App) -> Option<(String, String)> {
        if !self.right_wb.workbench_open {
            return None;
        }
        match self.right_wb.active_tab().map(|t| &t.kind) {
            Some(WorkbenchTabKind::ShellTask {
                session_id,
                invocation_id,
                call_id,
            }) if session_id == sid => Some((invocation_id.clone(), call_id.clone())),
            Some(WorkbenchTabKind::AsyncTask {
                session_id,
                task_id,
                ..
            }) if session_id == sid => self
                .async_task_view(session_id, task_id, cx)
                .map(|r| (r.invocation_id, r.call_id)),
            _ => None,
        }
    }

    pub(super) fn promote_shell_tab_to_async(
        &mut self,
        session_id: &str,
        invocation_id: &str,
        call_id: &str,
        task_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if task_id.trim().is_empty() || self.chat_vm(session_id).is_none() {
            return false;
        }
        let title = self.async_task_tab_title(session_id, task_id, cx);
        let promoted_active = promote_shell_tab_in_tabs(
            &mut self.right_wb.tabs,
            &mut self.right_wb.active_tab_id,
            session_id,
            invocation_id,
            call_id,
            task_id,
            title.clone(),
        );
        let mut promoted_parked = false;
        if let Some(parked) = self.right_wb.parked_sessions.get_mut(&self.current_vm.session_id) {
            promoted_parked = promote_shell_tab_in_tabs(
                &mut parked.tabs,
                &mut parked.active_tab_id,
                session_id,
                invocation_id,
                call_id,
                task_id,
                title,
            );
        }
        if promoted_active {
            self.right_wb.shell_inspector.clear();
            self.scroll_active_workbench_tab_into_view();
            self.sync_inspected_async_task(cx);
            if self.active_async_task_id_for(session_id).as_deref() == Some(task_id)
                && let Some(cards) = self.async_cards_for(session_id, cx)
            {
                cards.update(cx, |c, cx| c.refresh(cx));
            }
            cx.notify();
        }
        promoted_active || promoted_parked
    }

    pub(super) fn sync_promoted_shell_tab_from_vm(&mut self, sid: &str, cx: &mut Context<Self>) {
        if let Some(vm) = self.chat_vm(sid)
            && let Some((inv, call, task)) = self
                .right_wb
                .tabs
                .iter()
                .find_map(|t| t.kind.shell_promotion(vm))
        {
            self.promote_shell_tab_to_async(sid, &inv, &call, &task, cx);
        }
    }

    // ==================== Async Background Task Tab ====================

    pub(super) fn background_task_brief_map(
        &self,
        sid: &str,
        cx: &App,
    ) -> HashMap<String, crate::state::session_vm::BackgroundTaskBrief> {
        let mut map = self
            .chat_vm(sid)
            .map(SessionViewModel::background_task_briefs)
            .unwrap_or_default();
        if let Some(cards) = self.cards_for_session(sid, cx).map(|e| e.read(cx)) {
            for row in &cards.rows {
                let fallback_title = if !row.command.trim().is_empty() {
                    crate::ui::chat_view::clean_shell_preview(&row.command)
                        .lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty())
                        .unwrap_or("")
                        .chars()
                        .take(120)
                        .collect::<String>()
                } else if !row.action.trim().is_empty() {
                    row.action.trim().chars().take(120).collect::<String>()
                } else if !row.summary.trim().is_empty() {
                    row.summary
                        .lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty())
                        .unwrap_or("")
                        .chars()
                        .take(120)
                        .collect::<String>()
                } else {
                    String::new()
                };
                map.entry(row.task_id.clone())
                    .and_modify(|brief| {
                        if brief.tool.is_empty() {
                            brief.tool = row.tool.clone();
                        }
                        if brief.title.is_empty() {
                            brief.title = fallback_title.clone();
                        }
                    })
                    .or_insert_with(|| crate::state::session_vm::BackgroundTaskBrief {
                        tool: row.tool.clone(),
                        title: fallback_title,
                    });
            }
        }
        map
    }

    pub(super) fn open_background_task_workbench_tab(
        &mut self,
        session_id: String,
        task_id: String,
        cx: &mut Context<Self>,
    ) {
        if task_id.trim().is_empty() {
            return;
        }
        if let Some((tool_name, inv, call)) = self
            .chat_vm(&session_id)
            .and_then(|vm| vm.tool_call_by_background_task_id(&task_id))
            .map(|tc| (tc.name.clone(), tc.invocation_id.clone(), tc.call_id.clone()))
        {
            if matches!(tool_name.as_str(), "browser_agent" | "computer_agent" | "coding_agent") {
                return;
            }
            if matches!(tool_name.as_str(), "shell" | "bash" | "bash_session") {
                self.open_shell_workbench_tab(session_id, inv, call, cx);
                return;
            }
        }
        if let Some(row) = self.async_task_view(&session_id, &task_id, cx)
            && matches!(row.tool.as_str(), "browser_agent" | "computer_agent" | "coding_agent")
        {
            return;
        }
        self.open_async_task_workbench_tab(session_id, task_id, cx);
    }

    pub(super) fn is_async_tasks_tab_active(&self) -> bool {
        self.right_wb.workbench_open
            && matches!(
                self.right_wb.active_tab().map(|t| &t.kind),
                Some(WorkbenchTabKind::AsyncTasks)
            )
    }

    pub(super) fn active_async_task_id_for(&self, sid: &str) -> Option<String> {
        if !self.right_wb.workbench_open {
            return None;
        }
        match self.right_wb.active_tab().map(|t| &t.kind) {
            Some(WorkbenchTabKind::AsyncTask {
                session_id,
                task_id,
                ..
            }) if session_id == sid => Some(task_id.clone()),
            _ => None,
        }
    }

    fn async_task_tab_title(&self, session_id: &str, task_id: &str, cx: &App) -> String {
        let tool = self
            .async_task_view(session_id, task_id, cx)
            .map(|r| r.tool);
        format_async_task_tab_title(tool.as_deref(), task_id)
    }

    pub(super) fn open_async_tasks_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(existing) = self
            .right_wb
            .tabs
            .iter()
            .find(|t| matches!(t.kind, WorkbenchTabKind::AsyncTasks))
        {
            let id = existing.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.scroll_active_workbench_tab_into_view();
            self.sync_inspected_async_task(cx);
            if let Some(cards) = self.async_cards(cx) {
                cards.update(cx, |c, cx| c.refresh(cx));
            }
            cx.notify();
            return;
        }
        let tab_id = self.right_wb.alloc_tab_id("tasks");
        self.insert_or_replace_new_tab(WorkbenchTab {
            id: tab_id,
            title: "后台任务".to_string(),
            kind: WorkbenchTabKind::AsyncTasks,
        });
        self.sync_inspected_async_task(cx);
        if let Some(cards) = self.async_cards(cx) {
            cards.update(cx, |c, cx| c.refresh(cx));
        }
        cx.notify();
    }

    pub(super) fn open_async_task_from_list_tab(
        &mut self,
        tab_id: &str,
        session_id: String,
        task_id: String,
        cx: &mut Context<Self>,
    ) {
        if task_id.trim().is_empty() {
            return;
        }
        let title = self.async_task_tab_title(&session_id, &task_id, cx);

        // Reuse an already-open tab for the exact same background task.
        if let Some(existing) = self.right_wb.tabs.iter().find(|t| {
            matches!(
                &t.kind,
                WorkbenchTabKind::AsyncTask {
                    session_id: s,
                    task_id: tid,
                    ..
                } if s == &session_id && tid == &task_id
            )
        }) {
            let id = existing.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.scroll_active_workbench_tab_into_view();
            self.sync_inspected_async_task(cx);
            cx.notify();
            return;
        }

        // Drill down in-place inside the AsyncTasks list tab.
        if let Some(tab) = self.right_wb.tabs.iter_mut().find(|t| {
            t.id == tab_id && matches!(t.kind, WorkbenchTabKind::AsyncTasks)
        }) {
            tab.title = title;
            tab.kind = WorkbenchTabKind::AsyncTask {
                session_id,
                task_id,
                preview: true,
            };
            let id = tab.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.scroll_active_workbench_tab_into_view();
            self.sync_inspected_async_task(cx);
            cx.notify();
            return;
        }

        self.open_async_task_workbench_tab(session_id, task_id, cx);
    }

    pub(super) fn return_to_async_tasks_list(
        &mut self,
        tab_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.right_wb.tabs.iter().any(|t| {
            t.id == tab_id && matches!(&t.kind, WorkbenchTabKind::AsyncTask { session_id, .. }
                if session_id != &self.current_vm.session_id)
        }) {
            self.close_workbench_tab(tab_id, window, cx);
            return;
        }
        let is_preview = self.right_wb.tabs.iter().any(|t| {
            t.id == tab_id && matches!(t.kind, WorkbenchTabKind::AsyncTask { preview: true, .. })
        });
        if is_preview {
            if let Some(existing) = self
                .right_wb
                .tabs
                .iter()
                .find(|t| t.id != tab_id && matches!(t.kind, WorkbenchTabKind::AsyncTasks))
            {
                let existing_id = existing.id.clone();
                self.ensure_workbench_responsive();
                self.right_wb.active_tab_id = Some(existing_id);
                self.scroll_active_workbench_tab_into_view();
                self.sync_inspected_async_task(cx);
                if let Some(cards) = self.async_cards(cx) {
                    cards.update(cx, |c, cx| c.refresh(cx));
                }
                cx.notify();
                return;
            }
            if let Some(tab) = self.right_wb.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.title = "后台任务".to_string();
                tab.kind = WorkbenchTabKind::AsyncTasks;
                let id = tab.id.clone();
                self.ensure_workbench_responsive();
                self.right_wb.active_tab_id = Some(id);
                self.scroll_active_workbench_tab_into_view();
                self.sync_inspected_async_task(cx);
                if let Some(cards) = self.async_cards(cx) {
                    cards.update(cx, |c, cx| c.refresh(cx));
                }
                cx.notify();
                return;
            }
        }
        self.open_async_tasks_tab(cx);
    }

    pub(super) fn navigate_async_task_in_tab(
        &mut self,
        tab_id: &str,
        session_id: String,
        task_id: String,
        cx: &mut Context<Self>,
    ) {
        if task_id.trim().is_empty() {
            return;
        }
        if let Some(existing) = self.right_wb.tabs.iter().find(|t| {
            t.id != tab_id
                && matches!(
                    &t.kind,
                    WorkbenchTabKind::AsyncTask {
                        session_id: s,
                        task_id: tid,
                        ..
                    } if s == &session_id && tid == &task_id
                )
        }) {
            let id = existing.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.scroll_active_workbench_tab_into_view();
            self.sync_inspected_async_task(cx);
            cx.notify();
            return;
        }
        let title = self.async_task_tab_title(&session_id, &task_id, cx);
        if let Some(tab) = self.right_wb.tabs.iter_mut().find(|t| t.id == tab_id) {
            let preview = matches!(
                tab.kind,
                WorkbenchTabKind::AsyncTask { preview: true, .. } | WorkbenchTabKind::AsyncTasks
            );
            tab.title = title;
            tab.kind = WorkbenchTabKind::AsyncTask {
                session_id,
                task_id,
                preview,
            };
            let id = tab.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.scroll_active_workbench_tab_into_view();
            self.sync_inspected_async_task(cx);
            cx.notify();
            return;
        }
        self.open_async_task_workbench_tab(session_id, task_id, cx);
    }

    pub(super) fn open_async_task_workbench_tab(
        &mut self,
        session_id: String,
        task_id: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing) = self.right_wb.tabs.iter().find(|t| {
            matches!(
                &t.kind,
                WorkbenchTabKind::AsyncTask {
                    session_id: s,
                    task_id: tid,
                    ..
                } if s == &session_id && tid == &task_id
            )
        }) {
            let id = existing.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.scroll_active_workbench_tab_into_view();
            self.sync_inspected_async_task(cx);
            cx.notify();
            return;
        }
        let title = self.async_task_tab_title(&session_id, &task_id, cx);
        // Reuse single preview task tab on click to prevent tab explosion.
        if let Some(preview_tab) = self.right_wb.tabs.iter_mut().find(|t| {
            matches!(&t.kind, WorkbenchTabKind::AsyncTask { preview: true, session_id: s, .. } if s == &session_id)
        }) {
            preview_tab.title = title;
            preview_tab.kind = WorkbenchTabKind::AsyncTask {
                session_id,
                task_id,
                preview: true,
            };
            let id = preview_tab.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.scroll_active_workbench_tab_into_view();
            self.sync_inspected_async_task(cx);
            cx.notify();
            return;
        }
        let tab_id = self.right_wb.alloc_tab_id("async");
        self.insert_or_replace_new_tab(WorkbenchTab {
            id: tab_id,
            title,
            kind: WorkbenchTabKind::AsyncTask {
                session_id,
                task_id,
                preview: true,
            },
        });
        self.sync_inspected_async_task(cx);
        cx.notify();
    }

    // ==================== Terminal Tab Integration ====================

    pub(super) fn restore_terminal_tabs(&mut self, cx: &mut Context<Self>) {
        // Apply project eviction before rebuilding tabs, including when the remote
        // route is resolved synchronously before the next render.
        self.sync_workbench_context(cx);
        let (Some(manager), Some(route)) = (Self::terminal_manager(cx), &self.terminal.route)
        else {
            return;
        };
        let manager = manager.borrow();
        let wb = &mut self.right_wb;
        merge_terminal_tabs(
            &mut wb.tabs,
            &mut wb.active_tab_id,
            &manager,
            &route.group,
            self.api.remote.is_some(),
        );
        // Only the selected tab can reopen the pane. Consume the intent even
        // if the user chose another tab while the workspace was loading.
        let reopen = wb
            .active_terminal_tab_id()
            .is_some_and(|id| wb.displaced_terminals.contains(&id));
        wb.displaced_terminals.retain(|id| {
            manager
                .get(*id)
                .is_some_and(|s| !s.closed() && s.group != route.group)
        });
        if wb.tabs.is_empty() && wb.workbench_open {
            wb.workbench_open = false;
            wb.workbench_expanded = false;
            self.sync_inspector_visible_compat();
        } else if reopen && !wb.workbench_open && !wb.overview_open {
            // Restore visibility without moving keyboard focus out of the composer.
            wb.workbench_open = true;
            self.sync_inspector_visible_compat();
        }
        self.scroll_active_workbench_tab_into_view();
    }

    pub(super) fn open_terminal_workbench_tab(
        &mut self,
        session_id: u64,
        title: String,
        cx: &mut Context<Self>,
    ) {
        if let (Some(m), Ok(r)) = (Self::terminal_manager(cx), self.terminal_route()) {
            let g = r.group.clone();
            let mut m = m.borrow_mut();
            let l = m.layouts.entry(g).or_default();
            l.expanded = true;
            l.active = Some(session_id);
        }
        if let Some(existing) = self.right_wb.tabs.iter().find(|t| {
            matches!(
                t.kind,
                WorkbenchTabKind::Terminal { session_id: sid } if sid == session_id
            )
        }) {
            let id = existing.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            self.terminal.focus = Some(session_id);
            cx.notify();
            return;
        }
        self.insert_or_replace_new_tab(WorkbenchTab::terminal(session_id, title));
        self.terminal.focus = Some(session_id);
        cx.notify();
    }

    // ==================== Side Chat Tabs (Full-History Fork, Lazy Persist) ====================

    pub(super) fn refresh_side_chats(&mut self, cx: &mut Context<Self>) {
        self.load_side_chats(Intent::Read, cx);
    }

    pub(super) fn load_side_chats(&mut self, intent: Intent, cx: &mut Context<Self>) {
        if self.right_wb.restoring {
            return;
        }
        let parent_id = self.current_vm.session_id.clone();
        if parent_id.is_empty() {
            self.right_wb.side_chats_request += 1;
            self.right_wb.side_chats_parent.clear();
            self.right_wb.side_chats.clear();
            self.right_wb.side_chats_loading = false;
            return;
        }
        let key = self.view_key();
        let target = key.target;
        let Some(ticket) = self.reads.sides.begin(key, intent) else { return };
        self.right_wb.side_chats_request += 1;
        if self.right_wb.side_chats_parent != parent_id {
            self.right_wb.side_chats.clear();
        }
        self.right_wb.side_chats_parent = parent_id.clone();
        self.right_wb.side_chats_loading = true;
        let req_id = self.right_wb.side_chats_request;
        let api = self.api.clone();
        let task = self.rt.spawn(async move { api.list_side_chats(&parent_id).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(dirty) = this.reads.sides.finish(ticket) else { return };
                if this.api.read_generation() != target
                    || this.right_wb.side_chats_request != req_id
                    || this.right_wb.side_chats_parent != this.current_vm.session_id
                {
                    return;
                }
                this.right_wb.side_chats_loading = false;
                if let Ok(Ok(items)) = result {
                    this.right_wb.side_chats = items;
                }
                if dirty {
                    this.refresh_side_chats(cx);
                }
                this.notify_if_visible(cx);
            });
        })
        .detach();
    }

    fn make_side_chat_tab(
        &self,
        key: &str,
        parent_session_id: &str,
        title: &str,
        draft: SideChatDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SideChatTabState {
        let placeholder = if draft.plan_mode {
            "Plan 模式：描述需求或修改意见，仅调研并编写方案…"
        } else if draft.session_id.is_some() {
            "继续在侧边会话提问…"
        } else {
            "基于当前主会话上下文提问…"
        };
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(placeholder)
                .auto_grow(1, 7)
                .submit_on_enter(true)
        });
        if !draft.text.is_empty() {
            composer.update(cx, |s, cx| {
                let end = draft.text.len();
                s.set_value(draft.text, window, cx);
                s.set_selected_range(end..end, cx);
            });
        }
        let composer_for_sub = composer.clone();
        let sub = cx.subscribe_in(
            &composer,
            window,
            move |this, _, event: &InputEvent, window, cx| {
                let eid = composer_for_sub.entity_id();
                let key = this
                    .right_wb
                    .side_chat_tabs
                    .iter()
                    .find(|(_, st)| st.composer.entity_id() == eid)
                    .map(|(k, _)| k.clone());
                match event {
                    InputEvent::Change => {
                        if let Some(key) = &key {
                            this.on_side_chat_composer_changed(key, cx);
                        }
                    }
                    InputEvent::Blur => {
                        if let Some(key) = &key
                            && let Some(st) = this.right_wb.side_chat_tabs.get_mut(key)
                        {
                            st.slash_menu.reset();
                        }
                    }
                    InputEvent::PressEnter { shift, secondary } if !shift => {
                        if !*secondary && this.execute_selected_slash_command(window, cx) {
                            return;
                        }
                        if let Some(key) = key {
                            this.submit_side_chat_message(key, *secondary, window, cx);
                        }
                    }
                    _ => {}
                }
                cx.notify();
            },
        );
        let mut vm = SessionViewModel::new(draft.session_id.as_deref().unwrap_or_default());
        if draft.session_id.is_none() {
            let inherited_model = if !self.current_vm.model.is_empty() {
                self.current_vm.model.clone()
            } else {
                self.selected_model.clone()
            };
            vm.model = inherited_model;
        }
        SideChatTabState {
            key: key.to_owned(),
            parent_session_id: parent_session_id.to_owned(),
            title: title.to_owned(),
            run_read: Default::default(),
            requests: SideChatRequests {
                current: if draft.session_id.is_some() {
                    SideChatRequest::Unloaded
                } else {
                    SideChatRequest::Idle
                },
                ..Default::default()
            },
            // Cache live updates even while the initial replay is in flight.
            vm,
            session_id: draft.session_id,
            fork_turn_count: draft.fork_turn_count,
            timeline_plan_cache: TimelinePlanCache::default(),
            expanded_thinking: HashSet::new(),
            expanded_tools: HashSet::new(),
            activity_overrides: HashMap::new(),
            scroll_handle: ScrollHandle::new(),
            scroll_moved: Rc::default(),
            follow_output: true,
            composer,
            question_focus: cx.focus_handle(),
            _composer_sub: sub,
            plan_mode: draft.plan_mode,
            pending_attachments: draft.pending_attachments,
            uploading_attachments: 0,
            chat_model: draft.chat_model,
            chat_model_dirty: draft.chat_model_dirty,
            slash_menu: SlashCommandMenu::default(),
            pending_user_message: None,
            pending_submission: None,
            unconfirmed: draft.unconfirmed,
            cancelling: false,
            error: None,
        }
    }

    pub(super) fn open_new_side_chat(
        &mut self,
        initial_quote: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_page != ActivePage::Chat {
            return;
        }
        let parent_id = self.current_vm.session_id.clone();
        if parent_id.is_empty() {
            self.set_banner("请先在主会话发送至少一条消息后再新建侧边会话", true, cx);
            return;
        }
        let selected = initial_quote.unwrap_or_default();
        let draft_key = format!("draft-{}", self.right_wb.next_tab_seq);
        let fork_turn_count = self
            .current_vm
            .turns
            .iter()
            .filter(|t| t.is_user())
            .count() as i32;
        let title = "新侧边会话".to_string();
        let state = self.make_side_chat_tab(
            &draft_key,
            &parent_id,
            &title,
            SideChatDraft {
                session_id: None,
                fork_turn_count,
                unconfirmed: None,
                text: if selected.trim().is_empty() {
                    String::new()
                } else {
                    format_blockquote(&selected)
                },
                plan_mode: false,
                pending_attachments: Vec::new(),
                chat_model: self.chat_models.selection.clone(),
                chat_model_dirty: false,
            },
            window,
            cx,
        );
        let composer = state.composer.clone();
        self.right_wb
            .side_chat_tabs
            .insert(draft_key.clone(), state);
        let tab_id = self.right_wb.alloc_tab_id("side");
        self.insert_or_replace_new_tab(WorkbenchTab {
            id: tab_id,
            title,
            kind: WorkbenchTabKind::SideChat { key: draft_key },
        });
        composer.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn start_side_chat_with_selection(
        &mut self,
        selected: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if selected.trim().is_empty() {
            return;
        }
        if self.current_vm.session_id.is_empty() {
            self.set_banner("请先在主会话发送至少一条消息后再新建侧边会话", true, cx);
            return;
        }
        TextSelection::clear(window, cx);
        self.open_new_side_chat(Some(selected), window, cx);
    }

    pub(super) fn quote_selection_to_side_chat(
        &mut self,
        selected: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if selected.trim().is_empty() {
            return;
        }
        // If a side chat tab is currently active (or open), append quote to its composer;
        // otherwise open a new forked side chat pre-filled with the quote.
        let target_key = self.right_wb.active_side_chat_key().or_else(|| {
            self.right_wb.tabs.iter().rev().find_map(|t| match &t.kind {
                WorkbenchTabKind::SideChat { key } => Some(key.clone()),
                _ => None,
            })
        });
        if let Some(key) = target_key
            && let Some(tab_id) = self
                .right_wb
                .tabs
                .iter()
                .find(|t| matches!(&t.kind, WorkbenchTabKind::SideChat { key: k } if k == &key))
                .map(|t| t.id.clone())
            && let Some(st) = self.right_wb.side_chat_tabs.get(&key)
            && st.parent_session_id == self.current_vm.session_id
        {
            let composer = st.composer.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(tab_id);
            Self::append_quote(composer, &selected, true, window, cx);
            cx.notify();
            return;
        }
        self.start_side_chat_with_selection(selected, window, cx);
    }

    pub(super) fn open_existing_side_chat(
        &mut self,
        item: SideChatListItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if item.parent_session_id != self.current_vm.session_id {
            return;
        }
        let key = item.id.clone();
        if let Some(existing) = self.right_wb.tabs.iter().find(|t| {
            matches!(&t.kind, WorkbenchTabKind::SideChat { key: k } if k == &key)
        }) {
            let id = existing.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            if let Some(st) = self.right_wb.side_chat_tabs.get(&key) {
                st.composer.focus_handle(cx).focus(window, cx);
            }
            self.load_side_chat_detail(&key, Intent::Read, cx);
            cx.notify();
            return;
        }
        if !self.right_wb.side_chat_tabs.contains_key(&key) {
            let state = self.make_side_chat_tab(
                &key,
                &item.parent_session_id,
                &item.title,
                SideChatDraft {
                    session_id: Some(item.id.clone()),
                    fork_turn_count: item.fork_turn_count,
                    unconfirmed: None,
                    text: String::new(),
                    ..Default::default()
                },
                window,
                cx,
            );
            self.right_wb.side_chat_tabs.insert(key.clone(), state);
        }
        let composer = self.right_wb.side_chat_tabs[&key].composer.clone();
        let tab_id = self.right_wb.alloc_tab_id("side");
        self.insert_or_replace_new_tab(WorkbenchTab {
            id: tab_id,
            title: item.title,
            kind: WorkbenchTabKind::SideChat { key: key.clone() },
        });
        self.load_side_chat_detail(&key, Intent::Read, cx);
        composer.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn clear_side_question(&mut self, sid: &str) {
        resolve_pending_question_state(
            &mut self.pending_questions,
            &mut self.question_drafts,
            &mut self.action_banners,
            sid,
            "",
        );
    }

    pub(super) fn load_side_chat_detail(&mut self, key: &str, intent: Intent, cx: &mut Context<Self>) {
        let Some(st) = self.right_wb.side_chat_tabs.get_mut(key) else {
            return;
        };
        let Some(sid) = st.session_id.clone() else {
            return;
        };
        if !st.can_refresh() { return; }
        let target = self.api.read_generation();
        let owner = st.composer.entity_id();
        let Some(ticket) = st.requests.detail.begin((target, sid.clone()), intent) else {
            return;
        };
        let Some(req_gen) = st.requests.begin(SideChatRequest::Loading) else {
            return;
        };
        let initial_question = self
            .pending_questions
            .get(&sid)
            .map(|p| p.request_id.clone());
        let key_owned = key.to_string();
        let api = self.api.clone();
        let sid_req = sid.clone();
        let task = self.rt.spawn(async move {
            let detail = api.get_session(&sid_req, None).await?;
            let vm = replay_side_chat(&detail, &api);
            Ok::<_, anyhow::Error>((detail, vm))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(st) = this.right_wb.side_chat_tabs.get_mut(&key_owned) else {
                    return;
                };
                if st.composer.entity_id() != owner || st.session_id.as_ref() != Some(&sid) {
                    return;
                }
                let Some(dirty) = st.requests.detail.finish(ticket) else { return };
                if dirty && this.api.read_generation() == target && matches!(&result, Ok(Ok(_))) {
                    // Keep the deferred queue wakeup until the newest detail is applied.
                    this.load_side_chat_detail(&key_owned, Intent::Read, cx);
                    return;
                }
                let Some(advance) = st.requests.finish_replay(req_gen) else {
                    return;
                };
                if this.api.read_generation() != target {
                    if advance { this.message_queue.pause(&sid); }
                    cx.notify();
                    return;
                }
                let loaded = matches!(&result, Ok(Ok(_)));
                match result {
                    Ok(Ok((detail, vm))) => {
                        st.title = detail.session.title.clone();
                        if let Some(info) = &detail.side_chat {
                            st.fork_turn_count = info.fork_turn_count;
                        }
                        if !st.chat_model_dirty {
                            st.chat_model = detail.chat_model.clone();
                        }
                        st.error = detail.last_run_error
                            .filter(|_| !detail.running)
                            .and_then(|e| RunNotice::failure(&e.code, &e.message));
                        st.apply_replay(vm);
                        if detail.pending_steers.is_empty() {
                            this.pending_steers.remove(&sid);
                        } else {
                            this.pending_steers.insert(sid.clone(), detail.pending_steers);
                        }
                        if detail.running && !this.api.shared_runs() {
                            this.attach_side_chat_running_stream(&sid, cx);
                        }
                        this.sync_promoted_shell_tab_from_vm(&sid, cx);
                        this.request_run_snapshot(&sid, true, Intent::Reload, cx);
                        if this.pending_questions.get(&sid).map(|p| &p.request_id)
                            == initial_question.as_ref()
                        {
                            if let Some(pending) = detail.pending_question {
                                this.pending_questions.insert(sid.clone(), pending);
                            } else {
                                this.clear_side_question(&sid);
                            }
                        }
                        if let Some(tab) = this.right_wb.tabs.iter_mut().find(|t| {
                            matches!(&t.kind, WorkbenchTabKind::SideChat { key: k } if k == &key_owned)
                        }) {
                            tab.title = detail.session.title;
                        }
                    }
                    Ok(Err(err)) => {
                        st.error = Some(err.to_string());
                    }
                    Err(err) => {
                        st.error = Some(err.to_string());
                    }
                }
                if advance {
                    if loaded {
                        this.send_next_queued_side_chat_message(sid, cx);
                    } else {
                        this.message_queue.pause(&sid);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn side_chat_provider<'a>(&'a self, st: &'a SideChatTabState) -> &'a str {
        if !st.vm.model.is_empty() {
            st.vm.model.as_str()
        } else if !self.current_vm.model.is_empty() {
            self.current_vm.model.as_str()
        } else {
            self.selected_model.as_str()
        }
    }

    pub(super) fn side_chat_ready(&self, st: &SideChatTabState) -> bool {
        !self.models.is_empty()
            && !self.models_loading
            && self.models_error.is_none()
            && st.parent_session_id == self.current_vm.session_id
            && !self.pending_questions.contains_key(&st.key)
            && st.ready_to_send()
    }

    pub(super) fn can_compact_side_chat(&self, key: &str) -> bool {
        let Some(st) = self.right_wb.side_chat_tabs.get(key) else {
            return false;
        };
        let Some(sid) = st.session_id.as_deref().filter(|s| !s.is_empty()) else {
            return false;
        };
        !st.vm.running
            && st.requests.allows(SideChatRequest::Compacting)
            && !self.compacting_sessions.contains(sid)
            && !self.pending_questions.contains_key(sid)
            && !self.shared.blocks_compaction(sid)
            && st.vm.has_compactable_history()
    }

    pub(super) fn trigger_side_chat_compaction(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.can_compact_side_chat(&key) {
            return;
        }
        let Some(st) = self.right_wb.side_chat_tabs.get_mut(&key) else {
            return;
        };
        let Some(sid) = st.session_id.clone() else {
            return;
        };
        let Some(req_gen) = st.requests.begin(SideChatRequest::Compacting) else {
            return;
        };
        st.vm.running = true;
        st.cancelling = false;
        st.error = None;
        st.follow_output = true;
        self.compacting_sessions.insert(sid.clone());
        let api = self.api.clone();
        let sid_req = sid.clone();
        let task = self
            .rt
            .spawn(async move { api.compact_session(&sid_req).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|res| res);
            let _ = this.update(cx, |this, cx| {
                if let Err(err) = result {
                    this.compacting_sessions.remove(&sid);
                    if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&key)
                        && st.requests.finish(req_gen)
                    {
                        st.vm.running = false;
                        st.cancelling = false;
                        st.error = Some(err.to_string());
                    }
                    this.send_next_queued_side_chat_message(sid, cx);
                } else {
                    if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&key)
                        && st.requests.finish(req_gen)
                    {
                        if this.api.shared_runs() { this.sync_run(&sid, cx); }
                        else { this.attach_side_chat_running_stream(&sid, cx); }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn attach_side_chat_running_stream(&mut self, sid: &str, cx: &mut Context<Self>) {
        let Some(st) = self.right_wb.side_chat_tabs.get_mut(sid) else { return };
        let Some(generation) = st.requests.begin(SideChatRequest::Streaming) else { return };
        st.vm.running = true;
        st.vm.drop_partial_previews();
        self.follow_session(sid.to_owned(), Some(generation), cx);
    }

    pub(super) fn finish_side_stream(&mut self, sid: &str) {
        if let Some(st) = self.right_wb.side_chat_tabs.get_mut(sid)
            && matches!(st.requests.current, SideChatRequest::Streaming | SideChatRequest::Compacting)
        {
            st.requests.generation += 1;
            st.requests.current = SideChatRequest::Idle;
            st.vm.running = false;
            st.cancelling = false;
        }
    }

    fn send_side_chat_message(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        self.submit_side_chat_message(key, false, window, cx);
    }

    pub(super) fn submit_side_chat_message(
        &mut self,
        key: String,
        steer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.api.online() || self.instances.restarting {
            return self.set_banner("目标未连通，已保留草稿", true, cx);
        }
        let Some(st) = self.right_wb.side_chat_tabs.get(&key) else {
            return;
        };
        if self.models.is_empty()
            || self.models_loading
            || self.models_error.is_some()
            || st.parent_session_id != self.current_vm.session_id
            || st.rolling_back()
            || st.is_loading()
            || st.uploading_attachments > 0
            || st.unconfirmed.is_some()
            || self.pending_questions.contains_key(&st.key)
        {
            return;
        }
        let message = st.composer.read(cx).value().trim().to_owned();
        let has_attachments = !st.pending_attachments.is_empty();
        if message.is_empty() && !has_attachments {
            return;
        }
        let sid_opt = st.session_id.clone();
        let is_compacting = st.is_compacting()
            || sid_opt
                .as_deref()
                .is_some_and(|s| self.compacting_sessions.contains(s));
        let has_queued = sid_opt
            .as_deref()
            .is_some_and(|s| !self.message_queue.messages(s).is_empty());
        let is_running = st.vm.running;
        let provider = self.side_chat_provider(st).to_owned();
        let chat_model = self
            .chat_models
            .queued_selection_for(&provider, st.chat_model.as_ref());

        if is_running
            || is_compacting
            || has_queued
            || (self.api.shared_runs() && sid_opt.is_some())
        {
            let Some(sid) = sid_opt else {
                self.set_banner("会话初始化中，请稍候再加入队列", false, cx);
                return;
            };
            if steer && !self.validate_steer(&sid, st.plan_mode, has_attachments, cx) {
                return;
            }
            let Some(st) = self.right_wb.side_chat_tabs.get_mut(&key) else {
                return;
            };
            let mut request = RunSSERequest {
                session_id: Some(sid.clone()),
                project_id: None,
                mode: st.plan_mode.then(|| "plan".to_owned()),
                model: None,
                chat_model,
                message,
                images: Vec::new(),
                files: Vec::new(),
            };
            for att in st.pending_attachments.drain(..) {
                let item = AttachmentRef {
                    name: att.media.name,
                    mime_type: att.media.mime_type,
                    url: att.media.uri,
                };
                if att.is_image {
                    request.images.push(item);
                } else {
                    request.files.push(item);
                }
            }
            if self.api.shared_runs() {
                st.follow_output = true;
                st.plan_mode = false;
                st.composer.update(cx, |s, cx| s.set_value("", window, cx));
                self.submit_shared_request(request, steer, cx);
                cx.notify();
                return;
            }
            let Some(id) = self.message_queue.push(request) else {
                return;
            };
            #[cfg(target_os = "macos")]
            notification_permission::on_message(cx);
            st.plan_mode = false;
            st.composer.update(cx, |s, cx| s.set_value("", window, cx));
            if steer && is_running && !is_compacting {
                self.steer_queued_message(sid, id, cx);
            } else if !is_running && !is_compacting {
                self.send_next_queued_side_chat_message(sid, cx);
            }
            cx.notify();
            return;
        }

        let Some(st) = self.right_wb.side_chat_tabs.get_mut(&key) else {
            return;
        };
        let attachments: Vec<PendingAttachment> = st.pending_attachments.drain(..).collect();
        let plan_mode = std::mem::take(&mut st.plan_mode);
        self.dispatch_side_chat_submission(key, message, attachments, plan_mode, window, cx);
    }

    pub(super) fn edit_side_chat_queued_message(
        &mut self,
        key: String,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(st) = self.right_wb.side_chat_tabs.get(&key) else {
            return;
        };
        let Some(sid) = st.session_id.clone() else {
            return;
        };
        if st.rolling_back() || st.is_loading() || self.pending_questions.contains_key(&sid) {
            return;
        }
        let Some(request) = self.message_queue.take_for_edit(&sid, id) else {
            return;
        };
        self.restore_side_chat_request(&key, request, window, cx);
    }

    pub(super) fn restore_side_chat_request(
        &mut self,
        key: &str,
        request: RunSSERequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(st) = self.right_wb.side_chat_tabs.get_mut(key) else {
            return;
        };
        if let Some(choice) = request.chat_model {
            st.chat_model = Some(choice);
            st.chat_model_dirty = true;
        }
        let draft = st.composer.read(cx).value().to_string();
        let request_is_plan = request.mode.as_deref() == Some("plan")
            || matches!(
                WorkCommand::parse(&request.message),
                Some(WorkCommand::Plan(_))
            );
        let draft_is_plan = !draft.trim().is_empty()
            && (st.plan_mode || matches!(WorkCommand::parse(&draft), Some(WorkCommand::Plan(_))));
        st.plan_mode = request_is_plan || draft_is_plan;
        if !request.message.is_empty() {
            let text = if draft.is_empty() {
                request.message
            } else {
                format!("{draft}\n{}", request.message)
            };
            let end = text.len();
            st.composer.update(cx, |s, cx| {
                s.set_value(text, window, cx);
                s.set_selected_range(end..end, cx);
            });
        }
        for file in request.images.into_iter().chain(request.files) {
            let is_image = file.mime_type.starts_with("image/");
            st.pending_attachments.push(PendingAttachment {
                media: MediaObject {
                    id: file.url.clone(),
                    uri: file.url.clone(),
                    url: file.url,
                    name: file.name,
                    mime_type: file.mime_type,
                    size: 0,
                    width: 0,
                    height: 0,
                },
                is_image,
            });
        }
        st.composer.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn send_next_queued_side_chat_message(
        &mut self,
        sid: String,
        cx: &mut Context<Self>,
    ) {
        if self.api.shared_runs() {
            return;
        }
        let Some(id) = self.message_queue.next(&sid) else {
            return;
        };
        if let Some(st) = self.right_wb.side_chat_tabs.get_mut(&sid)
            && st.requests.defer_queue_if_loading()
        {
            return;
        }
        self.send_queued_side_chat_message(sid, id, cx);
    }

    pub(super) fn send_queued_side_chat_message(
        &mut self,
        sid: String,
        id: usize,
        cx: &mut Context<Self>,
    ) {
        if self.compacting_sessions.contains(&sid) || self.pending_questions.contains_key(&sid) {
            return;
        }
        let Some(st) = self.right_wb.side_chat_tabs.get_mut(&sid) else {
            return;
        };
        // The queued request owns its attachments; a new draft upload is unrelated.
        if st.vm.running
            || st.unconfirmed.is_some()
            || !st.requests.allows(SideChatRequest::Streaming)
        {
            return;
        }
        let Some(request) = self.message_queue.begin_idle(&sid, id) else {
            return;
        };
        let req_gen = st
            .requests
            .begin(SideChatRequest::Streaming)
            .expect("checked above");
        st.vm.running = true;
        st.cancelling = false;
        st.error = None;
        st.follow_output = true;
        if st.chat_model == request.chat_model {
            st.chat_model_dirty = false;
        }
        let preview = if !request.message.is_empty() {
            Some(request.message.clone())
        } else {
            let count = request.images.len() + request.files.len();
            (count > 0).then(|| format!("（已附加 {count} 个附件）"))
        };
        st.pending_user_message = preview;
        cx.notify();

        let rt = self.rt.clone();
        let token = self.message_queue.dispatch(&sid);
        let api = self.api.clone();
        let rx = self.start_queued_stream(request, token.clone());
        cx.spawn(async move |this, cx| {
            let mut accepted = false;
            let mut done = false;
            let mut failed = false;
            let mut waiting = false;
            let mut err_msg: Option<String> = None;
            while let Ok(msg) = rx.recv().await {
                let keep_going = this
                    .update(cx, |this, cx| {
                        if !this.message_queue.owns(&sid, &token) {
                            return false;
                        }

                        let api_ref = this.api.clone();
                        let check_macos_perm = this.macos_permissions.supported;
                        let mut perm_texts: Vec<String> = Vec::new();
                        let keep = {
                            let Some(st) = this.right_wb.side_chat_tabs.get_mut(&sid) else {
                                return false;
                            };
                            if st.requests.generation != req_gen {
                                return false;
                            }
                            match msg {
                                RunStreamMessage::InputCommitted => { st.pending_user_message = None; true }
                                RunStreamMessage::Continuation(page) => {
                                    this.apply_continuation(&sid, *page);
                                    true
                                }
                                RunStreamMessage::Reset(id) => {
                                    this.shared.reset_runs.insert(sid.clone(), id);
                                    this.sync_run(&sid, cx);
                                    done = true;
                                    false
                                }
                                RunStreamMessage::Session(ev) => {
                                    if !accepted {
                                        accepted = true;
                                        if token.load(std::sync::atomic::Ordering::Acquire) {
                                            let (api, sid) = (api.clone(), sid.clone());
                                            this.rt.spawn(async move {
                                                let _ = api.cancel_run(&sid).await;
                                            });
                                        }
                                    }
                                    if !ev.session_id.is_empty() {
                                        st.vm.session_id = ev.session_id;
                                    }
                                    if !ev.title.is_empty() {
                                        st.title = ev.title.clone();
                                        st.vm.title = ev.title;
                                    }
                                    if !ev.model.is_empty() {
                                        st.vm.model = ev.model;
                                    }
                                    true
                                }
                                RunStreamMessage::Event(ev) => {
                                    if !accepted {
                                        accepted = true;
                                        if token.load(std::sync::atomic::Ordering::Acquire) {
                                            let (api, sid) = (api.clone(), sid.clone());
                                            this.rt.spawn(async move {
                                                let _ = api.cancel_run(&sid).await;
                                            });
                                        }
                                    }
                                    seed_event_image_dimensions(ev.as_ref(), &api_ref);
                                    if check_macos_perm {
                                        for part in &ev.parts {
                                            if part.part_type == "tool_result"
                                                && let Some(result) = &part.result
                                            {
                                                perm_texts.push(result.to_string());
                                            }
                                        }
                                    }
                                    if ev.author == "user" {
                                        st.pending_user_message = None;
                                    }
                                    st.vm.apply_events(std::slice::from_ref(ev.as_ref()));
                                    true
                                }
                                RunStreamMessage::Error(err) => {
                                    failed = true;
                                    if err.code == "model_switch_context_exceeded" {
                                        accepted = false;
                                        if !err.previous_model.is_empty() {
                                            st.chat_model = Some(ChatModel {
                                                id: err.previous_model.clone(),
                                                thinking_level: err.previous_thinking_level.clone(),
                                                ..Default::default()
                                            });
                                        }
                                    }
                                    waiting = err.code == "queue_wait"
                                        || err.code == "session_busy" && this.retry_legacy_busy(&sid, id, cx);
                                    if !waiting && err.code != "session_busy" {
                                        this.message_queue.pause(&sid);
                                        err_msg = Some(err.message);
                                    }
                                    false
                                }
                                RunStreamMessage::Done => {
                                    done = true;
                                    false
                                }
                            }
                        };
                        for text in perm_texts {
                            this.maybe_prompt_macos_permissions_for_text(&text, cx);
                        }
                        this.sync_promoted_shell_tab_from_vm(&sid, cx);
                        cx.notify();
                        keep
                    })
                    .unwrap_or(false);
                if !keep_going {
                    if !done && !failed {
                        return;
                    }
                    break;
                }
            }
            if waiting {
                let _ = rt
                    .spawn(async { tokio::time::sleep(Duration::from_millis(400)).await })
                    .await;
            }
            let _ = this.update(cx, |this, cx| {
                if !this.message_queue.owns(&sid, &token) {
                    return;
                }
                if !this
                    .right_wb
                    .side_chat_tabs
                    .get(&sid)
                    .is_some_and(|st| st.requests.generation == req_gen)
                {
                    return;
                }
                if !done && !failed {
                    this.message_queue.pause(&sid);
                    err_msg = Some("排队消息的连接提前结束，请检查会话后继续队列".into());
                }
                this.message_queue.finish_run(&sid);
                if accepted && (done || failed) {
                    this.message_queue.remove(&sid, id);
                } else {
                    this.message_queue.retry(&sid, id);
                }
                if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&sid)
                    && st.requests.finish(req_gen)
                {
                    st.vm.running = false;
                    st.cancelling = false;
                    st.pending_user_message = None;
                    st.error = err_msg;
                    if done || accepted {
                        this.load_side_chat_detail(&sid, Intent::Reload, cx);
                    }
                }
                this.load_side_chats(Intent::Reload, cx);
                if (done && !failed) || waiting {
                    this.send_next_queued_side_chat_message(sid.clone(), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn dispatch_side_chat_message(
        &mut self,
        key: String,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_side_chat_submission(key, message, Vec::new(), false, window, cx);
    }

    fn dispatch_side_chat_submission(
        &mut self,
        key: String,
        message: String,
        attachments: Vec<PendingAttachment>,
        plan_mode: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(st) = self.right_wb.side_chat_tabs.get(&key) else {
            return;
        };
        if (message.is_empty() && attachments.is_empty()) || !self.side_chat_ready(st) {
            return;
        }
        let existing_sid = st.session_id.clone();
        let parent_sid = st.parent_session_id.clone();
        let composer = st.composer.clone();
        let provider = self.side_chat_provider(st).to_owned();
        let chat_model = self
            .chat_models
            .queued_selection_for(&provider, st.chat_model.as_ref());
        let title_hint: String = if !message.is_empty() {
            message
                .lines()
                .map(|l| l.trim_start_matches('>').trim())
                .find(|l| !l.is_empty())
                .unwrap_or(&message)
                .chars()
                .take(24)
                .collect()
        } else {
            attachments
                .first()
                .map(|a| a.media.name.chars().take(24).collect())
                .unwrap_or_else(|| "侧边会话".to_string())
        };

        let mut images = Vec::new();
        let mut files = Vec::new();
        for att in &attachments {
            let item = AttachmentRef {
                name: att.media.name.clone(),
                mime_type: att.media.mime_type.clone(),
                url: att.media.uri.clone(),
            };
            if att.is_image {
                images.push(item);
            } else {
                files.push(item);
            }
        }
        let Some(st) = self.right_wb.side_chat_tabs.get_mut(&key) else {
            return;
        };
        let Some(req_gen) = st.requests.begin(SideChatRequest::Streaming) else {
            return;
        };
        #[cfg(target_os = "macos")]
        notification_permission::on_message(cx);
        composer.update(cx, |s, cx| s.set_value("", window, cx));
        st.vm.running = true;
        st.cancelling = false;
        st.error = None;
        st.follow_output = true;
        let submission = ComposerDraft {
            text: message.clone(),
            attachments,
            plan_mode,
        };
        st.pending_user_message = Some(submission.preview());
        st.pending_submission = Some(submission);
        if existing_sid.is_none() && !title_hint.is_empty() {
            st.title = title_hint.clone();
            if let Some(tab) = self.right_wb.tabs.iter_mut().find(|t| {
                matches!(&t.kind, WorkbenchTabKind::SideChat { key: k } if k == &key)
            }) {
                tab.title = title_hint.clone();
            }
        }
        cx.notify();

        let api = self.api.clone();
        let rt = self.rt.clone();
        let key_owned = key.clone();

        // Start the first fork before waiting for the foreground executor.
        let fork = existing_sid.is_none().then(|| {
            let api = api.clone();
            rt.spawn(async move {
                api.create_side_chat(&parent_sid, (!title_hint.is_empty()).then_some(title_hint.as_str())).await
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let resolved_sid = match existing_sid {
                Some(sid) => sid,
                None => {
                    let fork_res = fork.expect("new side chat").await;
                    match fork_res
                        .map_err(anyhow::Error::from)
                        .and_then(|result| result)
                    {
                        Ok(created) => {
                            let new_sid = created.id.clone();
                            let cancelled_during_create = this
                                .update_in(cx, |this, window, cx| {
                                    let Some(mut st) =
                                        this.right_wb.side_chat_tabs.remove(&key_owned)
                                    else {
                                        return true;
                                    };
                                    if st.requests.generation != req_gen {
                                        this.right_wb.side_chat_tabs.insert(key_owned.clone(), st);
                                        return true;
                                    }
                                    if st.cancelling {
                                        st.requests.finish(req_gen);
                                        st.vm.running = false;
                                        st.cancelling = false;
                                        st.restore_pending_message(window, cx);
                                        this.right_wb.side_chat_tabs.insert(key_owned.clone(), st);
                                        cx.notify();
                                        return true;
                                    }
                                    st.key = new_sid.clone();
                                    st.session_id = Some(new_sid.clone());
                                    st.vm.session_id = new_sid.clone();
                                    st.fork_turn_count = created.fork_turn_count;
                                    if !created.model.is_empty() {
                                        st.vm.model = created.model;
                                    }
                                    this.right_wb.side_chat_tabs.insert(new_sid.clone(), st);
                                    this.right_wb.rekey_side_chat(&key_owned, &new_sid);
                                    this.load_side_chats(Intent::Reload, cx);
                                    cx.notify();
                                    false
                                })
                                .unwrap_or(true);
                            if cancelled_during_create {
                                let api_cleanup = api.clone();
                                let sid_cleanup = new_sid.clone();
                                rt.spawn(async move {
                                    let _ = api_cleanup.delete_session(&sid_cleanup).await;
                                });
                                return;
                            }
                            new_sid
                        }
                        Err(err) => {
                            let _ = this.update_in(cx, |this, window, cx| {
                                if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&key_owned)
                                    && st.requests.finish(req_gen)
                                {
                                    st.vm.running = false;
                                    st.cancelling = false;
                                    st.error = Some(format!("创建侧边会话失败：{err}"));
                                    st.restore_pending_message(window, cx);
                                }
                                cx.notify();
                            });
                            return;
                        }
                    }
                }
            };

            let (tx, rx) = async_channel::bounded(256);
            let req = RunSSERequest {
                project_id: None,
                session_id: Some(resolved_sid.clone()),
                message,
                mode: plan_mode.then(|| "plan".to_owned()),
                model: None,
                chat_model,
                images,
                files,
            };
            let operation = if api.shared_runs() {
                let id = crate::api::client::session_runs::operation();
                let _ = this.update(cx, |this, _| {
                    this.shared.submitting.insert(id.clone());
                    this.shared.pending.insert(id.clone(), (resolved_sid.clone(), req.clone()));
                });
                Some(id)
            } else {
                None
            };
            let op = operation.clone();
            let stream = rt.spawn(async move {
                if let Some(id) = op {
                    api.read_shared(req, tx, id).await
                } else {
                    api.run_sse(req, tx).await
                }
            });
            let state_key = resolved_sid;
            let mut delivery = SideChatDelivery::Unconfirmed;
            let mut error = None;
            let mut done = false;
            let mut buffered = None;
            let mut last_flush = None::<Instant>;
            loop {
                let msg = match buffered.take() {
                    Some(msg) => msg,
                    None => match rx.recv().await {
                        Ok(msg) => msg,
                        Err(_) => break,
                    }
                };
                let mut deltas = Vec::new();
                if is_coalesceable_stream_msg(&msg) {
                    if let Some(t) = last_flush {
                        let delay = STREAM_UI_FLUSH_INTERVAL.saturating_sub(t.elapsed());
                        if !delay.is_zero() {
                            cx.background_executor().timer(delay).await;
                        }
                    }
                    while deltas.len() < 255 && let Ok(next) = rx.try_recv() {
                        match next {
                            RunStreamMessage::Event(e) if e.partial => deltas.push(*e),
                            other => {
                                buffered = Some(other);
                                break;
                            }
                        }
                    }
                    last_flush = Some(Instant::now());
                }
                if let Some(id) = &operation
                    && matches!(msg, RunStreamMessage::Session(_) | RunStreamMessage::Done | RunStreamMessage::Error(_) | RunStreamMessage::Reset(_))
                {
                    let _ = this.update(cx, |this, cx| {
                        this.shared.pending.remove(id);
                        this.shared.submitting.remove(id);
                        this.sync_run(&state_key, cx);
                    });
                }
                let keep_going = this
                    .update(cx, |this, cx| {
                        let api_ref = this.api.clone();
                        let check_macos_perm = this.macos_permissions.supported;
                        let mut perm_texts: Vec<String> = Vec::new();
                        let keep = {
                            let Some(st) = this.right_wb.side_chat_tabs.get_mut(&state_key) else {
                                return false;
                            };
                            if st.requests.generation != req_gen {
                                return false;
                            }
                            match msg {
                                RunStreamMessage::InputCommitted => {
                                    this.sync_run(&state_key, cx);
                                    true
                                }
                                RunStreamMessage::Continuation(page) => {
                                    this.apply_continuation(&state_key, *page);
                                    true
                                }
                                RunStreamMessage::Reset(id) => {
                                    this.shared.reset_runs.insert(state_key.clone(), id);
                                    this.sync_run(&state_key, cx);
                                    done = true;
                                    delivery = SideChatDelivery::Accepted;
                                    false
                                }
                                RunStreamMessage::Session(ev) => {
                                    delivery = SideChatDelivery::Accepted;
                                    st.chat_model_dirty = false;
                                    if !ev.session_id.is_empty() {
                                        st.vm.session_id = ev.session_id;
                                    }
                                    if !ev.title.is_empty() {
                                        st.title = ev.title.clone();
                                        st.vm.title = ev.title;
                                    }
                                    if !ev.model.is_empty() {
                                        st.vm.model = ev.model;
                                    }
                                    true
                                }
                                RunStreamMessage::Event(ev) => {
                                    delivery = SideChatDelivery::Accepted;
                                    let events = std::iter::once(ev.as_ref()).chain(deltas.iter());
                                    for event in events.clone() {
                                        seed_event_image_dimensions(event, &api_ref);
                                        if check_macos_perm {
                                            for part in &event.parts {
                                                if part.part_type == "tool_result"
                                                    && let Some(result) = &part.result
                                                {
                                                    perm_texts.push(result.to_string());
                                                }
                                            }
                                        }
                                        if event.author == "user" {
                                            st.pending_user_message = None;
                                        }
                                    }
                                    st.vm.apply_events(events);
                                    true
                                }
                                RunStreamMessage::Error(err) => {
                                    delivery = delivery.on_server_error(&err.code);
                                    if err.code == "model_switch_context_exceeded"
                                        && !err.previous_model.is_empty()
                                    {
                                        st.chat_model = Some(ChatModel {
                                            id: err.previous_model.clone(),
                                            thinking_level: err.previous_thinking_level.clone(),
                                            ..Default::default()
                                        });
                                        this.message_queue.pause(&state_key);
                                    }
                                    error = Some(err.message);
                                    false
                                }
                                RunStreamMessage::Done => {
                                    done = true;
                                    delivery = SideChatDelivery::Accepted;
                                    false
                                }
                            }
                        };
                        for text in perm_texts {
                            this.maybe_prompt_macos_permissions_for_text(&text, cx);
                        }
                        this.sync_promoted_shell_tab_from_vm(&state_key, cx);
                        this.notify_if_visible(cx);
                        keep
                    })
                    .unwrap_or(false);
                if !keep_going {
                    if !done && error.is_none() {
                        if let Some(id) = operation {
                            let _ = this.update(cx, |this, _| {
                                this.shared.pending.remove(&id);
                                this.shared.submitting.remove(&id);
                            });
                        }
                        return; // The tab disappeared or rollback superseded the stream.
                    }
                    break;
                }
            }
            let interrupted = !done && error.is_none();
            if interrupted {
                // The sender was dropped without a terminal event. Only a connection
                // failure proves the POST did not reach the server.
                match stream.await {
                    Ok(Err(err)) => {
                        if delivery == SideChatDelivery::Unconfirmed
                            && (crate::api::client::session_runs::rejected(&err)
                                || operation.is_none() && err.downcast_ref::<reqwest::Error>()
                                    .is_some_and(|e| e.is_connect()))
                        {
                            delivery = SideChatDelivery::Rejected;
                        }
                        error = Some(format!("侧边会话连接中断：{err}"));
                    }
                    Err(err) => error = Some(format!("侧边会话请求中断：{err}")),
                    Ok(Ok(())) => error = Some("侧边会话连接已关闭".into()),
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending_steers.remove(&state_key);
                // The side tab owns the complete composer draft on transport failure.
                if let Some(id) = operation {
                    this.shared.pending.remove(&id);
                    this.shared.submitting.remove(&id);
                }
                let Some(st) = this.right_wb.side_chat_tabs.get_mut(&state_key) else {
                    return;
                };
                if !st.requests.finish(req_gen) {
                    return;
                }
                let had_error = error.is_some();
                st.finish_submission(delivery, window, cx);
                st.error = error;
                if this.window_visible && (done || interrupted && delivery != SideChatDelivery::Rejected) {
                    this.load_side_chat_detail(&state_key, Intent::Reload, cx);
                }
                this.load_side_chats(Intent::Reload, cx);
                if done && !had_error {
                    this.send_next_queued_side_chat_message(state_key.clone(), cx);
                }
                this.notify_if_visible(cx);
            });
        })
        .detach();
    }

    pub(super) fn cancel_side_chat_run(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(st) = self.right_wb.side_chat_tabs.get_mut(key) else {
            return;
        };
        if st.rolling_back() || !st.vm.running {
            return;
        }
        st.cancelling = true;
        let Some(sid) = st.session_id.clone() else {
            cx.notify();
            return;
        };
        if self.stop_shared(&sid,cx){return}
        self.message_queue.stop(&sid);
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |_, _| {
            let _ = rt.spawn(async move { api.cancel_run(&sid).await }).await;
        })
        .detach();
        cx.notify();
    }

    pub(super) fn delete_side_chat_by_id(
        &mut self,
        side_chat_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .right_wb
            .side_chat_tabs
            .get(&side_chat_id)
            .is_some_and(SideChatTabState::rolling_back)
        {
            self.set_banner("请等待回滚完成后再删除侧边会话", true, cx);
            return;
        }
        if !self.api.shared_runs() && self.shared.snapshots.0.get(&side_chat_id).is_some_and(|s| !s.queue.is_empty()) {
            self.set_banner("请先移除或核对共享队列中的消息再删除", true, cx);
            return;
        }
        let api = self.api.clone();
        let id_req = side_chat_id.clone();
        let task = self.rt.spawn(async move { api.delete_session(&id_req).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(DeleteSessionOutcome::Deleted | DeleteSessionOutcome::NotFound)) => {
                    if let Some(idx) = this.right_wb.tabs.iter().position(|t| {
                        matches!(&t.kind, WorkbenchTabKind::SideChat { key } if key == &side_chat_id)
                    }) {
                        this.remove_workbench_tab_at(idx, window, cx);
                    }
                    this.shared.remove_session(&side_chat_id);
                    this.clear_side_question(&side_chat_id);
                    this.message_queue.clear_session(&side_chat_id);
                    this.pending_steers.remove(&side_chat_id);
                    this.compacting_sessions.remove(&side_chat_id);
                    this.right_wb.purge_side_chat(&side_chat_id);
                    this.load_side_chats(Intent::Reload, cx);
                    cx.notify();
                }
                Ok(Err(err)) => {
                    this.set_banner(format!("删除侧边会话失败：{err}"), true, cx);
                }
                Err(err) => {
                    this.set_banner(format!("删除侧边会话失败：{err}"), true, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn insert_side_chat_reply_to_main(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(st) = self.right_wb.side_chat_tabs.get(key) else {
            return;
        };
        if st.parent_session_id != self.current_vm.session_id {
            return;
        }
        let latest = st.vm.turns.iter().rev().find_map(|t| {
            if t.is_user() {
                return None;
            }
            let text = t.full_response_text();
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });
        let Some(reply) = latest else {
            self.set_banner("当前侧边会话还没有可插入的回复", true, cx);
            return;
        };
        let title = st.title.clone();
        let snippet = format!("[侧边会话 · {title}]\n{reply}\n\n");
        let current = self.composer_input.read(cx).value().to_string();
        let next = if current.trim().is_empty() {
            snippet
        } else {
            format!("{current}\n\n{snippet}")
        };
        let end = next.len();
        self.composer_input.update(cx, |s, cx| {
            s.set_value(next, window, cx);
            s.set_selected_range(end..end, cx);
        });
        self.composer_input.focus_handle(cx).focus(window, cx);
        self.set_banner("已将侧边会话结论插入主对话输入框", false, cx);
        cx.notify();
    }

    pub(super) fn current_workbench_project_scope(&self) -> String {
        let roots = if !self.current_vm.session_id.is_empty()
            && !self.current_vm.workspace_roots.is_empty()
        {
            &self.current_vm.workspace_roots
        } else if !self.workspace.context.roots.is_empty() {
            &self.workspace.context.roots
        } else if let Some(project) = self.projects.iter().find(|p| p.id == self.selected_project) {
            // A pending workspace GET must not discard project tabs on a same-project navigation.
            &project.roots
        } else {
            return format!("{}\0{}", self.selected_project, self.settings.workspace_dir);
        };
        format!("{}\0{}", self.selected_project, roots.join("\0"))
    }

    pub(super) fn sync_workbench_context(&mut self, cx: &mut Context<Self>) {
        // The initial blank VM and roots are not a navigation away from the parked tabs.
        if self.right_wb.restoring {
            if self.session_loading || self.workspace_loading {
                return;
            }
            self.right_wb.restoring = false;
            if self.right_wb.session_scope == self.current_vm.session_id {
                self.refresh_side_chats(cx);
                if matches!(
                    self.right_wb.active_tab().map(|t| &t.kind),
                    Some(WorkbenchTabKind::NewTab)
                ) {
                    self.refresh_quick_files(
                        &self.right_wb.new_tab_search.read(cx).value().to_string(),
                        cx,
                    );
                }
            }
        }
        let active_sid = self.current_vm.session_id.clone();
        let scope = self.current_workbench_project_scope();
        let prev_scope = self.right_wb.project_scope.clone();
        let prev_sid = self.right_wb.session_scope.clone();
        let project_changed = !prev_scope.is_empty() && prev_scope != scope;
        let session_changed = prev_sid != active_sid;
        if !project_changed && !session_changed {
            if self.right_wb.project_scope.is_empty() {
                self.right_wb.project_scope = scope;
            }
            return;
        }
        self.right_wb.project_scope = scope;
        self.right_wb.session_scope.clone_from(&active_sid);

        let work_docs: HashMap<String, String> = if session_changed {
            self.current_vm
                .work_artifacts()
                .documents
                .into_iter()
                .map(|d| (d.key.to_string(), d.markdown.to_string()))
                .collect()
        } else {
            HashMap::new()
        };
        let session_loading = self.session_loading;
        let wb = &mut self.right_wb;
        let outcome = {
            let plan_tabs = &wb.plan_tabs;
            let side_chat_tabs = &wb.side_chat_tabs;
            let mut state = WorkbenchContextState {
                tabs: &mut wb.tabs,
                active_tab_id: &mut wb.active_tab_id,
                workbench_open: &mut wb.workbench_open,
                workbench_expanded: &mut wb.workbench_expanded,
                overview_open: wb.overview_open,
                displaced_terminals: &mut wb.displaced_terminals,
                parked_sessions: &mut wb.parked_sessions,
                park_seq: &mut wb.park_seq,
            };
            transition_workbench_context(
                &mut state,
                &prev_sid,
                &active_sid,
                project_changed,
                session_changed,
                |key| plan_tabs.get(key).is_some_and(|p| p.note_open),
                |key, parent| {
                    side_chat_tabs
                        .get(key)
                        .is_some_and(|s| s.parent_session_id == parent)
                },
                |key| session_loading || work_docs.contains_key(key),
            )
        };

        if project_changed {
            self.right_wb.markdown_tabs.clear();
            self.right_wb.diff_cache.clear();
            self.right_wb.quick_files.clear();
            self.right_wb.quick_files_query.clear();
            self.right_wb.quick_files_loading = false;
            self.right_wb.quick_files_request += 1;
        }
        if session_changed {
            self.right_wb.plan_tabs.clear();
            if self
                .selected_agent
                .as_ref()
                .is_some_and(|(sid, _, _)| sid != &active_sid)
            {
                self.selected_agent = None;
            }
            for (key, note_open) in outcome.restored_plans {
                let raw_text = work_docs.get(&key).cloned().unwrap_or_default();
                let markdown = IncrementalMarkdownDoc::from_complete(&raw_text);
                self.right_wb.plan_tabs.insert(
                    key,
                    PlanTabState {
                        raw_text,
                        markdown,
                        note_open,
                    },
                );
            }
            self.right_wb.prune_parked_sessions(&active_sid, cx);
            self.refresh_side_chats(cx);
        }

        if outcome.selection_cleared {
            self.right_wb.clear_selection_tracker();
        }
        if let Some(agent) = outcome.active_subagent {
            self.selected_agent = Some(agent);
        }
        if let Some(session_id) = outcome.active_terminal_fallback {
            if let (Some(m), Ok(r)) = (Self::terminal_manager(cx), self.terminal_route()) {
                let g = r.group.clone();
                let mut m = m.borrow_mut();
                if m.get(session_id).is_some_and(|s| !s.closed() && s.group == g) {
                    let l = m.layouts.entry(g).or_default();
                    l.expanded = true;
                    l.active = Some(session_id);
                }
            }
            self.terminal.focus = Some(session_id);
        } else if outcome.detach_terminal {
            self.terminal.detach(cx);
        }
        if outcome.visibility_changed {
            self.sync_inspector_visible_compat();
        }
        if outcome.scroll_active {
            self.scroll_active_workbench_tab_into_view();
        }

        if project_changed
            && matches!(
                self.right_wb.active_tab().map(|t| &t.kind),
                Some(WorkbenchTabKind::NewTab)
            )
        {
            self.refresh_quick_files("", cx);
        }
        self.sync_inspected_shell_task(cx);
    }

    // ==================== Rendering: Top Chrome Dual Controls ====================

    pub(super) fn render_right_chrome_controls(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = self.is_dark;
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let hover_border = crate::ui::theme::focused_card_border(is_dark);
        let ring = theme.ring;

        let repos = normalized_git_repos(&self.workspace.git);
        let dirty_files: usize = repos.iter().map(repo_change_count).sum();
        let active_async = self.active_async_task_count(cx);
        let badge_count = dirty_files + self.right_wb.side_chats.len() + active_async;

        let overview_open = self.right_wb.overview_open;
        let overview_tip = if cfg!(target_os = "macos") {
            "概览：后台任务、Git 变更与侧边会话 (⌘⌥O)"
        } else {
            "概览：后台任务、Git 变更与侧边会话 (Ctrl+Alt+O)"
        };
        let mut overview_btn = h_flex()
            .id("top-toggle-overview")
            .accessibility_id("tuka.chat.toggle-overview")
            .role(Role::Button)
            .aria_label("概览")
            .aria_expanded(overview_open)
            .focusable()
            .tab_stop(true)
            .tooltip(move |window, cx| Tooltip::new(overview_tip).build(window, cx))
            .h(px(28.))
            .px_2()
            .gap_1p5()
            .items_center()
            .rounded(px(8.))
            .border_1()
            .border_color(if overview_open {
                card_border
            } else {
                theme.transparent
            })
            .bg(if overview_open {
                theme.popover
            } else {
                theme.transparent
            })
            .focus_visible(move |s| s.border_color(ring))
            .hover(move |s| {
                if overview_open {
                    s.bg(theme.popover).border_color(hover_border)
                } else {
                    s.bg(theme.popover.opacity(0.7)).border_color(card_border)
                }
            })
            .cursor_pointer()
            .text_size(typography::CHROME_LABEL)
            .font_medium()
            .text_color(if overview_open {
                theme.foreground
            } else {
                theme.muted_foreground
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_overview(window, cx);
            }))
            .child(
                Icon::new(IconName::ListFilter)
                    .xsmall()
                    .text_color(if overview_open {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    }),
            )
            .child("概览")
            .when(badge_count > 0, |el| {
                el.child(
                    div()
                        .px_1p5()
                        .rounded_full()
                        .bg(theme.secondary)
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(badge_count.to_string()),
                )
            });
        if overview_open {
            overview_btn = overview_btn.shadow_xs();
        }

        let wb_open = self.right_wb.workbench_open;
        let has_live_bg = Self::live_terminals(cx)
            || active_async > 0
            || self.right_wb.side_chat_tabs.values().any(|s| s.vm.running);
        let wb_tip = match (wb_open, cfg!(target_os = "macos")) {
            (true, true) => "收起右侧边栏 (⌘⌥B) · 终端 (⌘J) · 侧边会话 (⌘⌥S)",
            (false, true) => "展开右侧边栏 (⌘⌥B) · 终端 (⌘J) · 侧边会话 (⌘⌥S)",
            (true, false) => "收起右侧边栏 (Ctrl+Alt+B) · 终端 (Ctrl+J) · 侧边会话 (Ctrl+Alt+S)",
            (false, false) => "展开右侧边栏 (Ctrl+Alt+B) · 终端 (Ctrl+J) · 侧边会话 (Ctrl+Alt+S)",
        };
        let mut wb_btn = h_flex()
            .id("top-toggle-inspector")
            .accessibility_id("tuka.chat.toggle-inspector")
            .role(Role::Button)
            .aria_label(if wb_open {
                "收起右侧边栏"
            } else {
                "展开右侧边栏"
            })
            .aria_expanded(wb_open)
            .focusable()
            .tab_stop(true)
            .relative()
            .tooltip(move |window, cx| Tooltip::new(wb_tip).build(window, cx))
            .h(px(28.))
            .px_2()
            .gap_1()
            .items_center()
            .rounded(px(8.))
            .border_1()
            .border_color(if wb_open {
                card_border
            } else {
                theme.transparent
            })
            .bg(if wb_open {
                theme.popover
            } else {
                theme.transparent
            })
            .focus_visible(move |s| s.border_color(ring))
            .hover(move |s| {
                if wb_open {
                    s.bg(theme.popover).border_color(hover_border)
                } else {
                    s.bg(theme.popover.opacity(0.7)).border_color(card_border)
                }
            })
            .cursor_pointer()
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_workbench(window, cx);
            }))
            .child(
                Icon::new(if wb_open {
                    IconName::PanelRightClose
                } else {
                    IconName::PanelRight
                })
                .xsmall()
                .text_color(if wb_open {
                    theme.foreground
                } else {
                    theme.muted_foreground
                }),
            )
            .when(has_live_bg, |el| {
                el.child(div().size(px(6.)).rounded_full().bg(theme.success))
            });
        if wb_open {
            wb_btn = wb_btn.shadow_xs();
        }

        h_flex()
            .items_center()
            .gap_1()
            .child(overview_btn)
            .child(wb_btn)
    }

    // ==================== Rendering: Dual-Mode Overview ====================

    pub(super) fn render_overview_drawer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if std::mem::take(&mut self.right_wb.focus_pending)
            && !window.has_active_dialog(cx)
            && !self.right_wb.focus_handle.contains_focused(window, cx)
        {
            self.right_wb.focus_handle.focus(window, cx);
        }
        let theme = cx.theme();
        let (_, drawer_w, _) = self.right_pane_widths();
        v_flex()
            .id("overview-drawer")
            .key_context("RightWorkbench")
            .track_focus(&self.right_wb.focus_handle)
            .accessibility_id("tuka.overview.drawer")
            .role(Role::Complementary)
            .aria_label("工作区概览")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !this.right_wb.focus_handle.contains_focused(window, cx) {
                        this.right_wb.focus_handle.focus(window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &CloseWorkbenchTab, window, cx| {
                this.close_active_workbench_tab(window, cx);
                cx.stop_propagation();
            }))
            .w(px(drawer_w))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .child(
                h_flex()
                    .h(px(44.))
                    .px_3p5()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.75))
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .child("概览"),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("overview-refresh")
                                    .ghost()
                                    .xsmall()
                                    .tooltip("刷新后台任务、Git 状态与侧边会话")
                                    .icon(Icon::new(IconName::RefreshCw).xsmall())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_git_status(cx);
                                        this.load_side_chats(Intent::Reload, cx);
                                        if let Some(cards) = this.task_cards.clone() {
                                            cards.update(cx, |c, cx| c.refresh(cx));
                                        }
                                    })),
                            )
                            .child(
                                Button::new("overview-close")
                                    .ghost()
                                    .xsmall()
                                    .tooltip("关闭概览")
                                    .icon(Icon::new(IconName::X).xsmall())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_overview(window, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .id("overview-drawer-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_3()
                    .child(self.render_overview_sections(cx)),
            )
    }

    pub(super) fn render_overview_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
        let (_, _, wb_width) = self.right_pane_widths();
        let expanded = self.right_wb.workbench_expanded;

        let popover = v_flex()
            .id("overview-popover")
            .accessibility_id("tuka.overview.popover")
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .absolute()
            .top(if expanded { px(48.) } else { px(12.) })
            .right(px(12.))
            .w(px(330.))
            .max_w(gpui::relative(0.95))
            .max_h(px(560.))
            .rounded(px(14.))
            .border_1()
            .border_color(card_border)
            .bg(theme.popover)
            .shadow_lg()
            .overflow_hidden()
            .child(
                div()
                    .id("overview-popover-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_3()
                    .child(self.render_overview_sections(cx)),
            );

        let backdrop = h_flex()
            .id("overview-popover-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.right_wb.overview_open = false;
                    this.sync_inspector_visible_compat();
                    cx.notify();
                }),
            );

        if expanded {
            backdrop.child(popover)
        } else {
            backdrop
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(popover),
                )
                .child(div().flex_shrink_0().w(px(wb_width)).h_full())
        }
    }

    fn render_overview_sections(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let async_section = self.render_overview_async_tasks_section(cx);
        let theme = cx.theme();
        let repos = normalized_git_repos(&self.workspace.git);
        let total_added: i32 = repos.iter().map(|r| r.total_added).sum();
        let total_removed: i32 = repos.iter().map(|r| r.total_removed).sum();

        let mut root = v_flex().w_full().gap_3p5();

        // -------- Section 0: Background Async Tasks --------
        if let Some(async_section) = async_section {
            root = root.child(async_section);
        }

        // -------- Section 1: Git Changes (Multi-repo default expanded) --------
        let mut git_section = v_flex().w_full().gap_1p5().child(
            h_flex()
                .px_1()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child(if repos.len() > 1 {
                            format!("更改（{} 个仓库）", repos.len())
                        } else {
                            "更改".to_string()
                        }),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .when(total_added > 0 || total_removed > 0, |el| {
                            el.child(
                                h_flex()
                                    .gap_1()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(
                                        div()
                                            .text_color(theme.success)
                                            .child(format!("+{total_added}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(theme.danger)
                                            .child(format!("-{total_removed}")),
                                    ),
                            )
                        })
                        .when(self.git_loading, |el| el.child(Spinner::new().xsmall())),
                ),
        );

        if repos.is_empty() {
            let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
            git_section = git_section.child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.popover)
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("未检测到 Git 仓库"),
                    )
                    .child(
                        Button::new("overview-open-folder")
                            .secondary()
                            .xsmall()
                            .icon(Icon::new(IconName::FolderPlus).xsmall())
                            .label("打开本地项目文件夹…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.quick_add_project(window, cx);
                            })),
                    ),
            );
        } else {
            let multi_repo = repos.len() > 1;
            for (r_idx, repo) in repos.iter().enumerate() {
                let repo_root = repo.root.clone();
                let expanded = !self.right_wb.collapsed_git_repos.contains(&repo_root);
                let repo_toggle_key = repo_root.clone();
                let hover_bg = theme.accent.opacity(0.65);

                let mut repo_block = v_flex()
                    .w_full()
                    .gap_0p5()
                    .when(repo.is_submodule, |el| el.pl_2());
                // Repo header row (always shown for multi-repo, or compact branch strip for single-repo)
                let branch_label = if repo.branch.is_empty() {
                    "HEAD".to_string()
                } else {
                    repo.branch.clone()
                };
                let pointer_badge = repo.pointer_change.as_ref().map(|ptr| {
                    let badge_text = format_submodule_pointer_badge(ptr);
                    let tip = if !ptr.worktree_sha.is_empty() {
                        format!("HEAD → 暂存区 → 工作树：{badge_text}，点击查看两段差异")
                    } else if ptr.staged {
                        format!("子模块指针已变更（已暂存）：{badge_text}，点击查看提交摘要")
                    } else {
                        format!("子模块指针已变更：{badge_text}，点击查看提交摘要")
                    };
                    let parent_root = if !repo.parent_root.is_empty() {
                        repo.parent_root.clone()
                    } else {
                        self.workspace.git.root.clone()
                    };
                    let sub_rel = if !repo.submodule_rel_path.is_empty() {
                        repo.submodule_rel_path.clone()
                    } else {
                        repo.name.clone()
                    };
                    let staged = ptr.staged;
                    let badge_border = theme.border;
                    let badge_hover_border = theme.info.opacity(0.6);
                    let badge_bg = theme.secondary;
                    let badge_hover_bg = theme.accent;
                    h_flex()
                        .id(named_id(format!("ov-repo-ptr:{r_idx}")))
                        .cursor_pointer()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py_px()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(badge_border)
                        .bg(badge_bg)
                        .hover(move |s| s.bg(badge_hover_bg).border_color(badge_hover_border))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_git_diff_tab(
                                parent_root.clone(),
                                sub_rel.clone(),
                                false,
                                cx,
                            );
                        }))
                        .when(staged, |el| {
                            el.child(
                                div()
                                    .text_size(px(10.5))
                                    .font_semibold()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.info)
                                    .child("S"),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(badge_text),
                        )
                });
                repo_block = repo_block.child(
                    h_flex()
                        .id(named_id(format!("ov-repo:{r_idx}")))
                        .cursor_pointer()
                        .px_1p5()
                        .py_1()
                        .rounded(px(7.))
                        .hover(move |s| s.bg(hover_bg))
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.right_wb.collapsed_git_repos.remove(&repo_toggle_key) {
                                this.right_wb
                                    .collapsed_git_repos
                                    .insert(repo_toggle_key.clone());
                            }
                            cx.notify();
                        }))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_1()
                                .child(
                                    Icon::new(if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                                )
                                .child(
                                    Icon::new(if repo.is_submodule {
                                        IconName::FolderGit2
                                    } else {
                                        IconName::GitBranch
                                    })
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(if multi_repo || repo.is_submodule {
                                            format!("{} · {}", repo.name, branch_label)
                                        } else {
                                            branch_label
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .flex_shrink_0()
                                .when_some(pointer_badge, |el, badge| el.child(badge))
                                .when(repo.total_added > 0 || repo.total_removed > 0, |el| {
                                    el.child(
                                        h_flex()
                                            .gap_1()
                                            .text_xs()
                                            .font_family(theme.mono_font_family.clone())
                                            .when(repo.total_added > 0, |s| {
                                                s.child(
                                                    div()
                                                        .text_color(theme.success)
                                                        .child(format!("+{}", repo.total_added)),
                                                )
                                            })
                                            .when(repo.total_removed > 0, |s| {
                                                s.child(
                                                    div()
                                                        .text_color(theme.danger)
                                                        .child(format!("-{}", repo.total_removed)),
                                                )
                                            }),
                                    )
                                }),
                        ),
                );

                if expanded {
                    if !repo.error.is_empty() {
                        repo_block = repo_block.child(
                            div()
                                .pl_5()
                                .py_0p5()
                                .text_xs()
                                .text_color(theme.danger)
                                .child(format!("读取失败：{}", repo.error)),
                        );
                    } else if repo.files.is_empty() {
                        if repo.pointer_change.is_some()
                            && !repo.parent_root.is_empty()
                            && !repo.submodule_rel_path.is_empty()
                        {
                            let parent_root = repo.parent_root.clone();
                            let sub_rel = repo.submodule_rel_path.clone();
                            repo_block = repo_block.child(
                                h_flex()
                                    .id(named_id(format!("ov-repo-ptr-row:{r_idx}")))
                                    .cursor_pointer()
                                    .pl(px(20.))
                                    .pr_1p5()
                                    .py_1()
                                    .rounded(px(7.))
                                    .hover(move |s| s.bg(hover_bg))
                                    .items_center()
                                    .gap_1p5()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                                            this.open_git_diff_tab(
                                                parent_root.clone(),
                                                sub_rel.clone(),
                                                ev.click_count >= 2,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(
                                        Icon::new(IconName::FileDiff)
                                            .xsmall()
                                            .text_color(theme.muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .truncate()
                                            .child("仅指针变更 · 点击查看提交差异"),
                                    ),
                            );
                        } else {
                            repo_block = repo_block.child(
                                div()
                                    .pl_5()
                                    .py_0p5()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("工作区干净"),
                            );
                        }
                    } else {
                        for (f_idx, file) in repo.files.iter().take(40).enumerate() {
                            let (fname, fdir) = git_change_labels(file);
                            let repo_for_click = repo.root.clone();
                            let path_for_click = file.path.clone();
                            let status_color = match file.status.as_str() {
                                "A" | "?" => theme.success,
                                "D" => theme.danger,
                                _ => theme.warning,
                            };
                            repo_block = repo_block.child(
                                h_flex()
                                    .id(named_id(format!("ov-git-file:{r_idx}:{f_idx}")))
                                    .cursor_pointer()
                                    .pl(if multi_repo { px(20.) } else { px(10.) })
                                    .pr_1p5()
                                    .py_1()
                                    .rounded(px(7.))
                                    .hover(move |s| s.bg(hover_bg))
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                                            this.open_git_diff_tab(
                                                repo_for_click.clone(),
                                                path_for_click.clone(),
                                                ev.click_count >= 2,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .w(px(14.))
                                                    .text_center()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_color(status_color)
                                                    .child(file.status.clone()),
                                            )
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_medium()
                                                            .text_color(theme.foreground)
                                                            .truncate()
                                                            .child(fname.to_string()),
                                                    )
                                                    .when(!fdir.is_empty(), |col| {
                                                        col.child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(
                                                                    theme
                                                                        .muted_foreground
                                                                        .opacity(0.8),
                                                                )
                                                                .truncate()
                                                                .child(fdir),
                                                        )
                                                    }),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .font_family(theme.mono_font_family.clone())
                                            .when(file.staged, |el| {
                                                el.child(div().text_color(theme.info).child("S"))
                                            })
                                            .when(file.added > 0, |el| {
                                                el.child(
                                                    div()
                                                        .text_color(theme.success)
                                                        .child(format!("+{}", file.added)),
                                                )
                                            })
                                            .when(file.removed > 0, |el| {
                                                el.child(
                                                    div()
                                                        .text_color(theme.danger)
                                                        .child(format!("-{}", file.removed)),
                                                )
                                            }),
                                    ),
                            );
                        }
                    }
                }
                git_section = git_section.child(repo_block);
            }
        }
        root = root.child(git_section);

        // -------- Section 2: Side Chats --------
        let hover_bg = theme.accent.opacity(0.65);
        let new_side_tip = if cfg!(target_os = "macos") {
            "新建侧边会话 (⌘⌥S)"
        } else {
            "新建侧边会话 (Ctrl+Alt+S)"
        };
        let mut sc_section = v_flex()
            .w_full()
            .gap_1()
            .pt_2p5()
            .border_t_1()
            .border_color(theme.border.opacity(0.75))
            .child(
                h_flex()
                    .px_1()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child("侧边会话"),
                    )
                    .child(
                        Button::new("overview-new-side-chat")
                            .ghost()
                            .xsmall()
                            .tooltip(new_side_tip)
                            .icon(Icon::new(IconName::Plus).xsmall())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_new_side_chat(None, window, cx);
                            })),
                    ),
            );

        if self.right_wb.side_chats.is_empty() {
            let hint = if cfg!(target_os = "macos") {
                "按 ⌘⌥S 从当前主会话分叉临时提问"
            } else {
                "按 Ctrl+Alt+S 从当前主会话分叉临时提问"
            };
            sc_section = sc_section.child(
                div()
                    .px_1p5()
                    .py_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(hint),
            );
        } else {
            for (idx, item) in self.right_wb.side_chats.iter().enumerate() {
                let item_click = item.clone();
                let id_del = item.id.clone();
                let is_running = item.running
                    || self
                        .right_wb
                        .side_chat_tabs
                        .get(&item.id)
                        .is_some_and(|s| s.vm.running);
                sc_section = sc_section.child(
                    h_flex()
                        .id(named_id(format!("ov-side-chat:{idx}")))
                        .cursor_pointer()
                        .px_1p5()
                        .py_1()
                        .rounded(px(7.))
                        .hover(move |s| s.bg(hover_bg))
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_existing_side_chat(item_click.clone(), window, cx);
                        }))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_1p5()
                                .child(if is_running {
                                    Spinner::new().xsmall().into_any_element()
                                } else {
                                    Icon::new(IconName::MessageSquare)
                                        .xsmall()
                                        .text_color(theme.muted_foreground)
                                        .into_any_element()
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(if self.pending_questions.contains_key(&item.id) {
                                            format!("待回复 · {}", item.title)
                                        } else {
                                            item.title.clone()
                                        }),
                                ),
                        )
                        .child(
                            Button::new(named_id(format!("ov-side-del:{idx}")))
                                .ghost()
                                .xsmall()
                                .tooltip("删除侧边会话")
                                .icon(
                                    Icon::new(IconName::Trash)
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.delete_side_chat_by_id(id_del.clone(), window, cx);
                                })),
                        ),
                );
            }
        }
        root = root.child(sc_section);

        // -------- Section 3: Compact Workspace & Artifacts --------
        let roots_count = self.workspace.context.roots.len();
        let rules_count = self.workspace.context.instructions.len();
        let skills_count = self.workspace.context.skills.len();
        let artifacts = self.current_vm.work_artifacts();

        let mut footer_section = v_flex()
            .w_full()
            .gap_0p5()
            .pt_2p5()
            .border_t_1()
            .border_color(theme.border.opacity(0.75))
            .child(
                div()
                    .px_1()
                    .pb_0p5()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child("工作区与产物"),
            )
            .child(
                h_flex()
                    .id("ov-workspace-context")
                    .cursor_pointer()
                    .px_1p5()
                    .py_1()
                    .rounded(px(7.))
                    .hover(move |s| s.bg(hover_bg))
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_context_workbench_tab(cx);
                    }))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::Layers)
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(div().text_xs().text_color(theme.foreground).child("工作区上下文")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{roots_count} 目录 · {rules_count} 规则 · {skills_count} 技能"
                            )),
                    ),
            );

        for (idx, doc) in artifacts.documents.iter().rev().take(3).enumerate() {
            let doc_key = doc.key.clone();
            footer_section = footer_section.child(
                h_flex()
                    .id(named_id(format!("ov-artifact:{idx}")))
                    .cursor_pointer()
                    .px_1p5()
                    .py_1()
                    .rounded(px(7.))
                    .hover(move |s| s.bg(hover_bg))
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_plan_artifact_tab(&doc_key, cx);
                    }))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::FileText)
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(doc.title.to_string()),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.link)
                            .child(format!("v{}", doc.revision)),
                    ),
            );
        }

        root.child(footer_section)
    }

    // ==================== Rendering: Wide Multi-Tab Right Workbench ====================

    pub(super) fn render_right_workbench(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if std::mem::take(&mut self.right_wb.focus_pending)
            && self.terminal.focus.is_none()
            && !window.has_active_dialog(cx)
        {
            let child_focused = match self.right_wb.active_tab().map(|t| &t.kind) {
                Some(WorkbenchTabKind::NewTab) => self
                    .right_wb
                    .new_tab_search
                    .focus_handle(cx)
                    .is_focused(window),
                Some(WorkbenchTabKind::SideChat { key }) => self
                    .right_wb
                    .side_chat_tabs
                    .get(key)
                    .is_some_and(|st| st.composer.focus_handle(cx).is_focused(window)),
                Some(WorkbenchTabKind::Terminal { .. }) => self.terminal_focused(window, cx),
                _ => false,
            };
            if !child_focused {
                self.right_wb.focus_handle.focus(window, cx);
            }
        }
        let theme = cx.theme();
        let border_color = theme.border;
        let sidebar_bg = theme.sidebar;
        let popover_bg = theme.popover;
        let fg = theme.foreground;
        let muted_fg = theme.muted_foreground;
        let primary = theme.primary;
        let transparent = theme.transparent;
        let success = theme.success;
        let bg_color = theme.background;
        let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
        let (_, _, wb_width) = self.right_pane_widths();
        let expanded = self.right_wb.workbench_expanded;
        let dragging = self.right_wb.dragging;

        // Build tab strip pills
        let active_id = self.right_wb.active_tab_id.clone();
        let (active_close_tip, other_close_tip) = if cfg!(target_os = "macos") {
            ("关闭标签页 (⌘W)", "关闭此标签页\n⌘W 关闭当前标签页")
        } else if !cfg!(windows)
            && self
                .terminal
                .view
                .as_ref()
                .is_some_and(|v| v.read(cx).focus.is_focused(window))
        {
            (
                "关闭标签页 (Ctrl+Shift+W)",
                "关闭此标签页\nCtrl+Shift+W 关闭当前标签页",
            )
        } else {
            ("关闭标签页 (Ctrl+W)", "关闭此标签页\nCtrl+W 关闭当前标签页")
        };
        let tabs_snapshot = self.right_wb.tabs.clone();
        let owner = cx.entity_id();
        let strip = self.right_wb.tab_bar_scroll.clone();
        let mut tab_strip = h_flex()
            .id("wb-tab-strip")
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_1()
            .overflow_x_scroll()
            .track_scroll(&self.right_wb.tab_bar_scroll)
            .on_drag_move::<TabDrag>(move |event, window, cx| {
                let pos = event.event.position;
                if event.drag(cx).owner != owner || !event.bounds.contains(&pos) {
                    return;
                }
                let dx = if pos.x < event.bounds.left() + px(18.) {
                    px(12.)
                } else if pos.x > event.bounds.right() - px(18.) {
                    px(-12.)
                } else {
                    return;
                };
                let mut offset = strip.offset();
                let next = (offset.x + dx).clamp(-strip.max_offset().x, px(0.));
                if next != offset.x {
                    offset.x = next;
                    strip.set_offset(offset);
                    window.refresh();
                }
            })
            .on_drop(cx.listener(move |this, drag: &TabDrag, window, cx| {
                let wb = &mut this.right_wb;
                if drag.owner == owner
                    && let Some((slot, _)) = tab_drop_slot(&wb.tab_bar_scroll, window.mouse_position().x)
                    && reorder_tab(&mut wb.tabs, &drag.id, slot)
                {
                    this.scroll_active_workbench_tab_into_view();
                    cx.notify();
                }
            }));

        for tab in &tabs_snapshot {
            let is_active = active_id.as_deref() == Some(tab.id.as_str());
            let tab_id_click = tab.id.clone();
            let tab_id_close = tab.id.clone();
            let icon = match &tab.kind {
                WorkbenchTabKind::NewTab => IconName::Plus,
                WorkbenchTabKind::Markdown { .. } | WorkbenchTabKind::PlanArtifact { .. } => {
                    IconName::FileText
                }
                WorkbenchTabKind::SideChat { .. } => IconName::MessageSquare,
                WorkbenchTabKind::Terminal { .. } => IconName::Terminal,
                WorkbenchTabKind::Subagent { agent, .. } => match agent {
                    SubagentKind::Browser => IconName::Globe,
                    SubagentKind::Computer => IconName::Laptop,
                    SubagentKind::Coding => IconName::Terminal,
                },
                WorkbenchTabKind::ShellTask {
                    session_id,
                    invocation_id,
                    call_id,
                } => {
                    if self.shell_task_is_background(session_id, invocation_id, call_id) {
                        IconName::Clock
                    } else {
                        IconName::Terminal
                    }
                }
                WorkbenchTabKind::AsyncTasks => IconName::Clock,
                WorkbenchTabKind::AsyncTask {
                    session_id,
                    task_id,
                    ..
                } => match self
                    .async_task_view(session_id, task_id, cx)
                    .map(|r| r.tool)
                    .as_deref()
                {
                    Some("browser_agent") => IconName::Globe,
                    Some("computer_agent") => IconName::Laptop,
                    Some("coding_agent") => IconName::Terminal,
                    _ => IconName::Clock,
                },
                WorkbenchTabKind::GitChanges | WorkbenchTabKind::GitDiff { .. } => {
                    IconName::FileDiff
                }
                WorkbenchTabKind::Context => IconName::Layers,
            };
            let is_preview = matches!(
                tab.kind,
                WorkbenchTabKind::GitDiff { preview: true, .. }
                    | WorkbenchTabKind::AsyncTask { preview: true, .. }
            );
            let live_dot_color: Option<gpui::Hsla> = match &tab.kind {
                WorkbenchTabKind::Terminal { session_id } => {
                    self.terminal_session_status_color(*session_id, cx)
                }
                WorkbenchTabKind::SideChat { key } => self
                    .right_wb
                    .side_chat_tabs
                    .get(key)
                    .filter(|s| s.vm.running)
                    .map(|_| success),
                WorkbenchTabKind::Subagent {
                    session_id,
                    invocation_id,
                    call_id,
                    ..
                } => self
                    .chat_vm(session_id)
                    .and_then(|vm| {
                        let tc = vm.tool_call(invocation_id, call_id)?;
                        let active = tc.active_background_subagent_task_id().is_some()
                            || (!tc.completed && vm.running);
                        active.then_some(primary)
                    }),
                WorkbenchTabKind::ShellTask {
                    session_id,
                    invocation_id,
                    call_id,
                } => self.chat_vm(session_id).and_then(|vm| {
                    let tc = vm.tool_call(invocation_id, call_id)?;
                    (!tc.completed && vm.running).then_some(primary)
                }),
                WorkbenchTabKind::AsyncTasks => {
                    (self.active_async_task_count(cx) > 0).then_some(primary)
                }
                WorkbenchTabKind::AsyncTask {
                    session_id,
                    task_id,
                    ..
                } => self
                    .async_task_view(session_id, task_id, cx)
                    .filter(|r| r.finished_at.is_none())
                    .map(|_| primary),
                _ => None,
            };
            let display_title = match &tab.kind {
                WorkbenchTabKind::SideChat { key } if self.pending_questions.contains_key(key) => {
                    format!("待回复 · {}", tab.title)
                }
                WorkbenchTabKind::Terminal { session_id } => self
                    .terminal_session_display_title(*session_id, window, cx)
                    .unwrap_or_else(|| tab.title.clone()),
                WorkbenchTabKind::GitChanges => {
                    let count = total_git_change_count(&self.workspace.git);
                    if count > 0 {
                        format!("变更 ({count})")
                    } else {
                        "变更".to_string()
                    }
                }
                WorkbenchTabKind::AsyncTasks => {
                    let active = self.active_async_task_count(cx);
                    let total = self.total_async_task_count(cx);
                    if active > 0 {
                        format!("后台任务 ({active})")
                    } else if total > 0 {
                        format!("后台任务 ({total})")
                    } else {
                        "后台任务".to_string()
                    }
                }
                WorkbenchTabKind::ShellTask {
                    session_id,
                    invocation_id,
                    call_id,
                } => self
                    .shell_task_tab_title(session_id, invocation_id, call_id)
                    .to_string(),
                WorkbenchTabKind::AsyncTask {
                    session_id,
                    task_id,
                    ..
                } => self.async_task_tab_title(session_id, task_id, cx),
                _ => tab.title.clone(),
            };
            let mut tab_tooltip = match &tab.kind {
                WorkbenchTabKind::Terminal { session_id } => {
                    self.terminal_session_tooltip(*session_id, cx)
                }
                WorkbenchTabKind::ShellTask {
                    session_id,
                    invocation_id,
                    call_id,
                } => {
                    let title = self.shell_task_tab_title(session_id, invocation_id, call_id);
                    let preview = self
                        .chat_vm(session_id)
                        .and_then(|vm| vm.tool_call(invocation_id, call_id))
                        .and_then(|tc| tc.args.as_ref()?.get("command")?.as_str())
                        .map(|cmd| {
                            crate::ui::chat_view::clean_shell_preview(cmd)
                                .chars()
                                .take(120)
                                .collect::<String>()
                        })
                        .filter(|s| !s.is_empty());
                    Some(match preview {
                        Some(p) => format!("{title}\n{p}"),
                        None => title.to_string(),
                    })
                }
                WorkbenchTabKind::AsyncTask {
                    session_id,
                    task_id,
                    ..
                } => {
                    let title = self.async_task_tab_title(session_id, task_id, cx);
                    let preview = self.async_task_view(session_id, task_id, cx).and_then(|row| {
                        let (cmd, _) = self.resolve_async_task_command_and_cwd(&row);
                        let text = if !cmd.is_empty() {
                            crate::ui::chat_view::clean_shell_preview(&cmd)
                        } else if !row.action.trim().is_empty() {
                            row.action.trim()
                        } else if !row.summary.trim().is_empty() {
                            row.summary.trim()
                        } else {
                            ""
                        };
                        let clipped: String = text.chars().take(120).collect();
                        (!clipped.is_empty()).then_some(clipped)
                    });
                    Some(match preview {
                        Some(p) => format!("{title}\n{p}"),
                        None => title,
                    })
                }
                _ => None,
            };

            if is_active && tabs_snapshot.len() > 1 {
                let tip = tab_tooltip.get_or_insert_with(|| display_title.clone());
                tip.push_str("\n下一页 Ctrl+Tab · 上一页 Ctrl+Shift+Tab");
            }

            // Keep the tab details and the close shortcut on separate hover targets.
            let display_title = SharedString::from(display_title);
            let strip = self.right_wb.tab_bar_scroll.clone();
            let label = h_flex()
                .id("wb-tab-label")
                .items_center()
                .gap_1p5()
                .when_some(tab_tooltip, |el, tip| {
                    el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                })
                .child(
                    Icon::new(icon)
                        .xsmall()
                        .text_color(if is_active { fg } else { muted_fg }),
                )
                .when_some(live_dot_color, |el, dot| {
                    el.child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(dot))
                })
                .child(
                    div()
                        .max_w(px(136.))
                        .truncate()
                        .text_xs()
                        .font_weight(if is_active {
                            gpui::FontWeight::SEMIBOLD
                        } else {
                            gpui::FontWeight::MEDIUM
                        })
                        .when(is_preview, |d| d.italic())
                        .text_color(if is_active { fg } else { muted_fg })
                        .child(display_title.clone()),
                );

            let mut pill = h_flex()
                .id(named_id(format!("wb-tab:{}", tab.id)))
                .flex_shrink_0()
                .h(px(30.))
                .pl_2()
                .pr_1()
                .gap_1p5()
                .items_center()
                .rounded(px(8.))
                .border_1()
                .border_color(if is_active { card_border } else { transparent })
                .bg(if is_active { popover_bg } else { transparent })
                .hover(move |s| {
                    if is_active {
                        s.bg(popover_bg)
                    } else {
                        s.bg(popover_bg.opacity(0.6))
                    }
                })
                .cursor_pointer()
                .when(tabs_snapshot.len() > 1, |pill| {
                    pill.on_drag(
                        TabDrag { owner, id: tab.id.clone() },
                        move |_, _, _, cx| {
                            cx.new(|_| TabDragPreview {
                                title: display_title.clone(),
                                strip: strip.clone(),
                            })
                        },
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select_workbench_tab(&tab_id_click, window, cx);
                }))
                .child(label)
                .child(
                    Button::new(named_id(format!("wb-tab-close:{}", tab.id)))
                        .ghost()
                        .xsmall()
                        .tooltip(if is_active {
                            active_close_tip
                        } else {
                            other_close_tip
                        })
                        .icon(Icon::new(IconName::X).xsmall().text_color(muted_fg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_workbench_tab(&tab_id_close, window, cx);
                        })),
                );
            if is_active {
                pill = pill.shadow_xs();
            }
            tab_strip = tab_strip.child(pill);
        }

        let header = h_flex()
            .h(px(44.))
            .px_2()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .bg(sidebar_bg)
            .border_b_1()
            .border_color(border_color.opacity(0.85))
            .child(tab_strip)
            .child(
                Button::new("wb-new-tab")
                    .accessibility_id("tuka.workbench.new-tab")
                    .ghost()
                    .xsmall()
                    .tooltip(if cfg!(target_os = "macos") {
                        "新标签页 (⌘T)"
                    } else {
                        "新标签页 (Ctrl+T)"
                    })
                    .icon(Icon::new(IconName::Plus).xsmall())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_new_workbench_tab(window, cx);
                    })),
            )
            .child(div().h(px(16.)).w(px(1.)).bg(border_color).mx_0p5())
            .child(
                Button::new("wb-toggle-expand")
                    .accessibility_id("tuka.workbench.expand")
                    .ghost()
                    .xsmall()
                    .tooltip(if expanded {
                        "还原右侧边栏宽度 (Esc)"
                    } else {
                        "宽屏展开右侧边栏"
                    })
                    .icon(
                        Icon::new(if expanded {
                            IconName::Minimize
                        } else {
                            IconName::Maximize
                        })
                        .xsmall(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.right_wb.workbench_expanded = !this.right_wb.workbench_expanded;
                        cx.notify();
                    })),
            );

        let body = self.render_active_workbench_body(window, cx);

        let panel = v_flex()
            .id("right-workbench-panel")
            .key_context("RightWorkbench")
            .track_focus(&self.right_wb.focus_handle)
            .accessibility_id("tuka.inspector")
            .role(Role::Complementary)
            .aria_label("右侧工作区边栏")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !this.right_wb.focus_handle.contains_focused(window, cx) {
                        this.right_wb.focus_handle.focus(window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &CloseWorkbenchTab, window, cx| {
                this.close_active_workbench_tab(window, cx);
                cx.stop_propagation();
            }))
            // Switch tabs before the focused terminal can encode the shortcut as PTY input.
            .capture_key_down(cx.listener(Self::workbench_tab_shortcut))
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .border_l_1()
            .border_color(border_color)
            .bg(bg_color)
            .child(header)
            .child(body);

        let mut wrapper = h_flex()
            .id("right-workbench-wrapper")
            .h_full()
            .min_h_0()
            .when(expanded, |w| w.flex_1().min_w_0())
            .when(!expanded, |w| w.flex_shrink_0().w(px(wb_width)));

        if !expanded {
            let line_color = if dragging { primary } else { transparent };
            let hover_line = primary.opacity(0.65);
            wrapper = wrapper.child(
                div()
                    .id("wb-resize-handle")
                    .w(px(5.))
                    .h_full()
                    .flex_shrink_0()
                    .cursor(gpui::CursorStyle::ResizeLeftRight)
                    .hover(move |s| s.bg(hover_line.opacity(0.18)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &gpui::MouseDownEvent, window, cx| {
                            if ev.click_count >= 2 {
                                this.right_wb.width_ratio = None;
                                this.preferences.right_workbench_ratio = 0.48;
                                this.save_window_preferences(window, false, cx);
                                cx.notify();
                            } else {
                                this.right_wb.dragging = true;
                                cx.notify();
                            }
                        }),
                    )
                    .child(div().w(px(2.)).h_full().bg(line_color)),
            );
        }

        wrapper.child(panel)
    }

    pub(super) fn attach_workbench_resize_tracker(
        &self,
        el: gpui::Stateful<gpui::Div>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let area = self.right_wb.shell_area.clone();
        let owner = cx.weak_entity();
        el.child(
            canvas(
                move |bounds, _, _| {
                    area.set(bounds);
                },
                move |_, _, window, _| {
                    let mv = owner.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                        if phase.capture() {
                            let _ = mv.update(cx, |this, cx| {
                                if this.right_wb.dragging {
                                    let b = this.right_wb.shell_area.get();
                                    if b.size.width > px(0.) {
                                        let (_, avail) = workbench_width_basis(
                                            this.last_viewport_width,
                                            this.sidebar_visible,
                                        );
                                        let ratio = ((b.right() - e.position.x) / px(avail))
                                            .clamp(0.30, 0.72);
                                        this.right_wb.width_ratio = Some(ratio);
                                        cx.notify();
                                    }
                                }
                            });
                        }
                    });
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                        if phase.capture() && e.button == MouseButton::Left {
                            let _ = owner.update(cx, |this, cx| {
                                if std::mem::take(&mut this.right_wb.dragging) {
                                    if let Some(r) = this.right_wb.width_ratio.take() {
                                        this.preferences.right_workbench_ratio = r;
                                        this.save_window_preferences(window, false, cx);
                                    }
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                            });
                        }
                    });
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
    }

    fn render_active_workbench_body(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let active = self.right_wb.active_tab().cloned();
        let next_surface = active.as_ref().and_then(|tab| match &tab.kind {
            WorkbenchTabKind::Markdown { path } => {
                let source_mode = self
                    .right_wb
                    .markdown_tabs
                    .get(path)
                    .is_some_and(|m| m.source_mode);
                Some(format!("md:{}:{path}:{source_mode}", tab.id))
            }
            WorkbenchTabKind::PlanArtifact { key } => Some(format!("plan:{}:{key}", tab.id)),
            WorkbenchTabKind::GitDiff {
                repo_root, path, ..
            } => Some(format!("diff:{}:{repo_root}:{path}", tab.id)),
            _ => None,
        });
        if self.right_wb.selection_surface != next_surface {
            self.right_wb.selection_surface = next_surface;
            self.right_wb.selection = TimelineSelection::default();
            self.right_wb.context_menu_open.set(false);
        }
        let Some(active) = active else {
            return self.render_new_tab_launcher(cx).into_any_element();
        };
        if self.right_wb.restoring && !matches!(active.kind, WorkbenchTabKind::NewTab) {
            return div()
                .p_4()
                .text_sm()
                .child("正在恢复工作区…")
                .into_any_element();
        }
        if let Some(key) = active.kind.chat_source()
            && self
                .right_wb
                .side_chat_tabs
                .get(key)
                .is_some_and(|s| s.requests.current == SideChatRequest::Unloaded)
        {
            self.load_side_chat_detail(key, Intent::Read, cx);
        }
        if let Some(key) = active.kind.coding_key() {
            return self.render_coding_tab(key, cx);
        }
        match active.kind {
            WorkbenchTabKind::NewTab => self.render_new_tab_launcher(cx).into_any_element(),
            WorkbenchTabKind::Markdown { path } => {
                if self
                    .right_wb
                    .markdown_tabs
                    .get(&path)
                    .is_some_and(|m| m.request_gen == 0)
                {
                    self.reload_markdown_tab(&path, cx);
                }
                self.render_markdown_tab(&path, cx).into_any_element()
            }
            WorkbenchTabKind::PlanArtifact { key } => self
                .render_plan_artifact_tab(&key, window, cx)
                .into_any_element(),
            WorkbenchTabKind::SideChat { key } => {
                self.render_side_chat_tab(&key, window, cx).into_any_element()
            }
            WorkbenchTabKind::Terminal { session_id } => self
                .render_terminal_tab_body(session_id, window, cx)
                .into_any_element(),
            WorkbenchTabKind::Subagent {
                session_id,
                invocation_id,
                call_id,
                ..
            } => self
                .render_subagent_tab_body(&session_id, &invocation_id, &call_id, cx)
                .into_any_element(),
            WorkbenchTabKind::ShellTask {
                session_id,
                invocation_id,
                call_id,
            } => self.render_shell_task_tab_body(&active.id, &session_id, &invocation_id, &call_id, cx),
            WorkbenchTabKind::AsyncTasks => self.render_workbench_async_tasks_tab(&active.id, cx),
            WorkbenchTabKind::AsyncTask {
                session_id,
                task_id,
                ..
            } => self.render_async_task_tab_body(&active.id, &session_id, &task_id, cx),
            WorkbenchTabKind::GitChanges => self
                .render_workbench_git_changes_tab(&active.id, cx)
                .into_any_element(),
            WorkbenchTabKind::GitDiff {
                repo_root, path, ..
            } => {
                let key = (repo_root, path);
                if !self.right_wb.diff_cache.contains_key(&key) {
                    self.fetch_git_diff_for_tab(key.0.clone(), key.1.clone(), cx);
                }
                self.render_git_diff_tab(&active.id, &key.0, &key.1, cx)
                    .into_any_element()
            }
            WorkbenchTabKind::Context => self.render_context_tab(cx).into_any_element(),
        }
    }

    // ==================== Tab Body: New Tab Quick Launcher ====================

    fn render_new_tab_launcher(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        // Trigger file search reactively when query text changes.
        let current_q = self.right_wb.new_tab_search.read(cx).value().to_string();
        if current_q != self.right_wb.quick_files_query {
            self.refresh_quick_files(&current_q, cx);
        }

        let theme = cx.theme();
        let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
        let hover_bg = theme.accent.opacity(0.75);
        let repos = normalized_git_repos(&self.workspace.git);
        let dirty_count: usize = repos.iter().map(repo_change_count).sum();
        let active_async = self.active_async_task_count(cx);
        let total_async = self.total_async_task_count(cx);

        let quick_card = |id: &'static str,
                          icon: IconName,
                          title: &'static str,
                          subtitle: String| {
            v_flex()
                .id(id)
                .flex_1()
                .min_w(px(92.))
                .p_3()
                .gap_2()
                .rounded(px(14.))
                .border_1()
                .border_color(theme.transparent)
                .bg(theme.secondary)
                .hover(move |s| s.bg(hover_bg).border_color(card_border))
                .cursor_pointer()
                .child(Icon::new(icon).small().text_color(theme.foreground))
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.foreground)
                                .truncate()
                                .child(title),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(subtitle),
                        ),
                )
        };

        let term_hint = if cfg!(target_os = "macos") {
            "⌘J".to_string()
        } else {
            "Ctrl+J".to_string()
        };
        let side_hint = if cfg!(target_os = "macos") {
            "⌘⌥S".to_string()
        } else {
            "Ctrl+Alt+S".to_string()
        };

        let mut file_results = v_flex().w_full().gap_0p5();
        if !self.right_wb.quick_files.is_empty() {
            file_results = file_results.child(
                div()
                    .px_1()
                    .pb_1()
                    .text_xs()
                    .font_medium()
                    .text_color(theme.muted_foreground)
                    .child(if current_q.trim().is_empty() {
                        "工作区 Markdown 文档"
                    } else {
                        "匹配文件"
                    }),
            );
            for (idx, f) in self.right_wb.quick_files.iter().take(8).enumerate() {
                let full_path = f.full_path.clone();
                let is_md = f.is_markdown;
                file_results = file_results.child(
                    h_flex()
                        .id(named_id(format!("wb-quick-file:{idx}")))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded(px(8.))
                        .hover(move |s| s.bg(hover_bg))
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_markdown_preview_tab(full_path.clone(), cx);
                        }))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Icon::new(if is_md {
                                        IconName::FileText
                                    } else {
                                        IconName::File
                                    })
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(f.rel_path.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(if is_md { "预览" } else { "查看" }),
                        ),
                );
            }
        }

        div()
            .id("wb-new-tab-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_6()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(520.))
                    .mx_auto()
                    .pt_8()
                    .gap_6()
                    .child(
                        h_flex()
                            .w_full()
                            .px_3p5()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .rounded_full()
                            .border_1()
                            .border_color(card_border)
                            .bg(theme.popover)
                            .shadow_xs()
                            .child(
                                Icon::new(IconName::Search)
                                    .small()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Textarea::new(&self.right_wb.new_tab_search).appearance(false),
                                ),
                            ),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .gap_2p5()
                            .child(
                                div()
                                    .px_0p5()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.muted_foreground)
                                    .child("打开"),
                            )
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .w_full()
                                    .gap_2()
                                    .child(
                                        quick_card("wb-quick-term", IconName::Terminal, "终端", term_hint)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.show_terminal(None, true, window, cx);
                                            })),
                                    )
                                    .child(
                                        quick_card(
                                            "wb-quick-sidechat",
                                            IconName::MessageSquare,
                                            "侧边会话",
                                            side_hint,
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_new_side_chat(None, window, cx);
                                        })),
                                    )
                                    .child(
                                        quick_card(
                                            "wb-quick-diff",
                                            IconName::FileDiff,
                                            "变更",
                                            if dirty_count > 0 {
                                                format!("{dirty_count} 个文件")
                                            } else {
                                                "工作区干净".to_string()
                                            },
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_git_changes_tab(cx);
                                        })),
                                    )
                                    .child(
                                        quick_card(
                                            "wb-quick-tasks",
                                            IconName::Clock,
                                            "后台任务",
                                            if active_async > 0 {
                                                format!("{active_async} 进行中")
                                            } else if total_async > 0 {
                                                format!("{total_async} 个任务")
                                            } else {
                                                "暂无任务".to_string()
                                            },
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_async_tasks_tab(cx);
                                        })),
                                    )
                                    .child(
                                        quick_card(
                                            "wb-quick-context",
                                            IconName::Layers,
                                            "上下文",
                                            format!("{} 技能", self.workspace.context.skills.len()),
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_context_workbench_tab(cx);
                                        })),
                                    ),
                            ),
                    )
                    .child(file_results),
            )
    }

    // ==================== Tab Body: Markdown Preview ====================

    fn render_markdown_tab(&self, path: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let Some(entry) = self.right_wb.markdown_tabs.get(path) else {
            return v_flex().flex_1().into_any_element();
        };
        let path_refresh = path.to_string();
        let path_toggle = path.to_string();
        let path_copy = path.to_string();
        let path_reveal = path.to_string();
        let source_mode = entry.source_mode;
        let display_path = abbreviate_home(&entry.path);
        let is_local = self.api.remote.is_none();

        // Check if this markdown file has a git diff so we can offer 1-click Diff switch!
        let mut md_repos = normalized_git_repos(&self.workspace.git);
        md_repos.sort_by_key(|r| std::cmp::Reverse(r.root.len()));
        let matching_diff: Option<(String, String)> = md_repos
            .into_iter()
            .find_map(|repo| {
                let norm_root = repo.root.replace('\\', "/").trim_end_matches('/').to_string();
                let norm_path = entry.path.replace('\\', "/");
                let rel = norm_path
                    .strip_prefix(&format!("{norm_root}/"))
                    .unwrap_or(&norm_path);
                repo.files
                    .iter()
                    .find(|f| f.path == rel)
                    .map(|f| (repo.root.clone(), f.path.clone()))
            });

        let toolbar = h_flex()
            .h(px(36.))
            .px_3()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(theme.border.opacity(0.75))
            .child(
                selectable_value("wb-md-path", Role::Label, display_path)
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .truncate(),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new(named_id(format!("wb-md-mode:{path}")))
                            .secondary()
                            .xsmall()
                            .label(if source_mode { "预览" } else { "源码" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(m) = this.right_wb.markdown_tabs.get_mut(&path_toggle) {
                                    m.source_mode = !m.source_mode;
                                    cx.notify();
                                }
                            })),
                    )
                    .when_some(matching_diff, |el, (repo, rel)| {
                        el.child(
                            Button::new(named_id(format!("wb-md-diff:{path}")))
                                .ghost()
                                .xsmall()
                                .label("Diff")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_git_diff_tab(repo.clone(), rel.clone(), false, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new(named_id(format!("wb-md-refresh:{path}")))
                            .ghost()
                            .xsmall()
                            .tooltip("重新加载文件")
                            .icon(Icon::new(IconName::RefreshCw).xsmall())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reload_markdown_tab(&path_refresh, cx);
                            })),
                    )
                    .child(copy_button(
                        format!("wb-md-copy:{path}"),
                        path_copy,
                        "复制文件路径",
                        None,
                        cx,
                    ))
                    .when(is_local, |el| {
                        el.child(
                            Button::new(named_id(format!("wb-md-reveal:{path}")))
                                .ghost()
                                .xsmall()
                                .tooltip("在访达中显示")
                                .icon(Icon::new(IconName::ExternalLink).xsmall())
                                .on_click(move |_, _, cx| {
                                    cx.reveal_path(Path::new(&path_reveal));
                                }),
                        )
                    }),
            );

        let content: gpui::AnyElement = if entry.loading {
            h_flex()
                .p_6()
                .gap_2()
                .items_center()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(Spinner::new().small())
                .child("正在加载 Markdown 文件…")
                .into_any_element()
        } else if let Some(err) = &entry.error {
            a11y_alert("wb-md-error", format!("无法读取文件：{err}"))
                .p_6()
                .text_xs()
                .text_color(theme.danger)
                .into_any_element()
        } else if source_mode {
            with_surface_selection(&self.right_wb.selection, || {
                div()
                    .w_full()
                    .max_w(px(780.))
                    .mx_auto()
                    .p_4()
                    .rounded(px(10.))
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .text_size(typography::CODE)
                    .font_family(theme.mono_font_family.clone())
                    .child(selectable_text(
                        named_id(format!("wb-md-src:{path}")),
                        entry.raw_text.clone(),
                    ))
                    .into_any_element()
            })
        } else {
            let root_dir = self.workspace_root_for_path(Some(&entry.path));
            let doc_dir = markdown_parent_dir(&entry.path);
            with_surface_selection(&self.right_wb.selection, || {
                div()
                    .w_full()
                    .max_w(px(760.))
                    .mx_auto()
                    .py_5()
                    .px_5()
                    .child(
                        gpui::image_cache(self.session_image_cache.clone()).child(
                            render_markdown_doc_with_base(
                                &format!("wb-md:{}", entry.path),
                                &entry.markdown,
                                &root_dir,
                                doc_dir.as_deref(),
                                &self.api,
                                Some(&Self::work_preview(cx)),
                                cx,
                            ),
                        ),
                    )
                    .into_any_element()
            })
        };

        let owner = cx.weak_entity();
        let menu_open = self.right_wb.context_menu_open.clone();
        let quote_overlay = self.workbench_quote_overlay(cx);
        v_flex()
            .id(named_id(format!("wb-md-panel:{path}")))
            .flex_1()
            .min_h_0()
            .w_full()
            .child(toolbar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id(named_id(format!("wb-md-scroll:{path}")))
                            .size_full()
                            .overflow_y_scrollbar()
                            .child(content)
                            .context_menu(move |menu, window, cx| {
                                Self::populate_workbench_context_menu(
                                    &owner,
                                    menu_open.clone(),
                                    true,
                                    menu,
                                    window,
                                    cx,
                                )
                            })
                            .contain_text_selection("wb-markdown-selection"),
                    )
                    .child(quote_overlay),
            )
            .into_any_element()
    }

    // ==================== Tab Body: Plan / Walkthrough Artifact ====================

    fn render_plan_artifact_tab(
        &self,
        key: &str,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let artifacts = self.current_vm.work_artifacts();
        let Some(doc) = artifacts.documents.iter().find(|d| d.key == key) else {
            return div()
                .p_6()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("文档已不可用")
                .into_any_element();
        };
        let Some(plan_state) = self.right_wb.plan_tabs.get(key) else {
            return div().into_any_element();
        };
        self.render_plan_document_panel(doc, plan_state, window, cx)
            .into_any_element()
    }

    // ==================== Tab Body: Side Chat (Post-Fork Only) ====================

    fn side_chat_timeline_callbacks(
        &self,
        key: &str,
        cx: &Context<Self>,
    ) -> Rc<ChatTimelineCallbacks> {
        let entity = cx.entity().clone();
        let e_think = entity.clone();
        let e_tool = entity.clone();
        let e_activity = entity.clone();
        let e_agent = entity.clone();
        let e_copy = entity.clone();
        let e_rollback = entity.clone();
        let e_settings = entity.clone();
        let e_inspect = entity.clone();

        let st = self.right_wb.side_chat_tabs.get(key);
        let sid = st.and_then(|s| s.session_id.as_deref()).unwrap_or("");
        let running = st.is_some_and(|s| s.vm.running);
        let expanded_tools = st.map(|s| s.expanded_tools.clone()).unwrap_or_default();
        let (
            latest_steps,
            subagent_live_stats,
            subagent_usage,
            subagent_compaction,
            selected_agent,
        ) = self.collect_subagent_timeline_state(sid);

        let key_think = key.to_string();
        let key_tool = key.to_string();
        let key_activity = key.to_string();
        let key_rollback = key.to_string();
        let sid_agent = sid.to_string();
        let sid_shell = sid.to_string();
        let sid_bg_task = sid.to_string();
        let sid_question = sid.to_owned();
        let e_shell = entity.clone();
        let e_bg_task = entity.clone();
        let selected_shell = self.active_shell_call_for(sid, cx);
        let background_tasks = self.background_task_brief_map(sid, cx);

        Rc::new(ChatTimelineCallbacks {
            on_stage_terminal: self.stage_callback_for(sid, cx),
            on_work_action: self.work_handler_for(sid, cx),
            latest_steps,
            subagent_live_stats,
            subagent_usage,
            subagent_compaction,
            background_tasks,
            selected_agent,
            selected_shell,
            running,
            steps_mode: self.conversation_steps_mode,
            copied_key: cx
                .try_global::<CopyFeedback>()
                .and_then(|feedback| feedback.copied_key.clone()),
            on_copy_text: Rc::new(move |copy_key, text, cx| {
                e_copy.update(cx, |app, cx| {
                    app.copy_with_feedback(copy_key, text, cx);
                });
            }),
            on_open_agent: Rc::new(move |inv, call, cx| {
                let sid = sid_agent.clone();
                if sid.is_empty() {
                    return;
                }
                e_agent.update(cx, |app, cx| {
                    app.open_subagent_workbench_tab(sid, inv, call, cx);
                });
            }),
            on_cancel_subagent: {
                let app = cx.entity().clone();
                let parent = sid.to_owned();
                Rc::new(move |task, cx| app.update(cx, |app, cx| {
                    app.cancel_background_subagent(parent.clone(), task, cx);
                }))
            },
            on_open_shell: Some(Rc::new(move |inv, call, cx| {
                let sid = sid_shell.clone();
                if sid.is_empty() {
                    return;
                }
                e_shell.update(cx, |app, cx| {
                    app.open_shell_workbench_tab(sid, inv, call, cx);
                });
            })),
            on_open_background_task: Rc::new(move |task_id, cx| {
                let sid = sid_bg_task.clone();
                if sid.is_empty() {
                    return;
                }
                e_bg_task.update(cx, |app, cx| {
                    app.open_background_task_workbench_tab(sid, task_id, cx);
                });
            }),
            on_toggle_thinking: Rc::new(move |think_key, cx| {
                let tab_key = key_think.clone();
                e_think.update(cx, |this, cx| {
                    if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&tab_key) {
                        if !st.expanded_thinking.remove(&think_key) {
                            st.expanded_thinking.insert(think_key);
                        }
                        st.timeline_plan_cache.invalidate_disclosures();
                        cx.notify();
                    }
                });
            }),
            on_toggle_tool: Rc::new(move |tool_key, cx| {
                let tab_key = key_tool.clone();
                e_tool.update(cx, |this, cx| {
                    if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&tab_key) {
                        if tool_key.starts_with("todos:") {
                            st.follow_output = false;
                        }
                        if !st.expanded_tools.remove(&tool_key) {
                            st.expanded_tools.insert(tool_key);
                        }
                        st.timeline_plan_cache.invalidate_disclosures();
                        cx.notify();
                    }
                });
            }),
            on_toggle_activity: Rc::new(move |act_key, current_expansion, is_tail_range, action, cx| {
                let tab_key = key_activity.clone();
                e_activity.update(cx, |this, cx| {
                    let steps_mode = this.conversation_steps_mode;
                    if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&tab_key) {
                        toggle_activity_override(
                            &mut st.activity_overrides,
                            act_key,
                            current_expansion,
                            is_tail_range,
                            steps_mode,
                            action,
                        );
                        st.timeline_plan_cache.invalidate_activity_rows();
                        cx.notify();
                    }
                });
            }),
            expanded_tools,
            pending_call_id: self.pending_questions.get(sid).map(|question| {
                if question.call_id.is_empty() {
                    question.request_id.clone()
                } else {
                    question.call_id.clone()
                }
            }),
            on_focus_question: Rc::new(move |window, cx| {
                entity.update(cx, |app, cx| app.focus_question(&sid_question, window, cx));
            }),
            on_rollback: Rc::new(move |event_id, window, cx| {
                let entity = e_rollback.clone();
                let tab_key = key_rollback.clone();
                let (sid, initial_draft) = {
                    let app = entity.read(cx);
                    let Some(st) = app.right_wb.side_chat_tabs.get(&tab_key) else {
                        return;
                    };
                    let Some(sid) = st.session_id.clone() else {
                        return;
                    };
                    if !st.requests.allows(SideChatRequest::Rollback) {
                        return;
                    }
                    let restore_draft = st
                        .vm
                        .turns
                        .iter()
                        .find(|turn| turn.is_user() && turn.event_id == event_id)
                        .map(rollback_draft_from_turn);
                    (sid, restore_draft)
                };
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let entity = entity.clone();
                    let tab_key = tab_key.clone();
                    let sid = sid.clone();
                    let event_id = event_id.clone();
                    let initial_draft = initial_draft.clone();
                    alert
                        .title("回滚侧边会话到此轮？")
                        .description("此轮及后续侧边对话将被移除，正在运行的回复也会停止，本轮输入将替换当前草稿。回滚成功后会清空待发送队列。")
                        .confirm()
                        .ok_text("回滚")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("取消")
                        .on_ok(move |_, window, cx| {
                            let tab_key = tab_key.clone();
                            let sid = sid.clone();
                            let event_id = event_id.clone();
                            let initial_draft = initial_draft.clone();
                            entity.update(cx, |this, cx| {
                                let Some(st) = this.right_wb.side_chat_tabs.get_mut(&tab_key)
                                else {
                                    return;
                                };
                                if st.session_id.as_deref() != Some(sid.as_str()) {
                                    return;
                                }
                                let restore_draft = st
                                    .vm
                                    .turns
                                    .iter()
                                    .find(|turn| turn.is_user() && turn.event_id == event_id)
                                    .map(rollback_draft_from_turn)
                                    .or(initial_draft);
                                let Some(req_gen) = st.requests.begin(SideChatRequest::Rollback) else {
                                    return;
                                };
                                let previous = st.composer.read(cx).value();
                                st.cancelling = st.vm.running;
                                this.shared.streams.remove(&sid);
                                this.message_queue.pause(&sid);
                                this.pending_steers.remove(&sid);
                                this.compacting_sessions.remove(&sid);
                                let api = this.api.clone();
                                let rt = this.rt.clone();
                                let sid_req = sid.clone();
                                let observed = this.shared.snapshots.0.get(&sid)
                                    .map(|s| (s.history_epoch, s.revision));
                                let task = rt.spawn(async move {
                                    let detail =
                                        api.rollback_session(&sid_req, &event_id, observed).await?;
                                    let vm = replay_side_chat(&detail, &api);
                                    Ok::<_, anyhow::Error>(vm)
                                });
                                cx.spawn_in(window, async move |this, cx| {
                                    let res = task.await;
                                    let _ = this.update_in(cx, |this, window, cx| {
                                        let Some(st) = this.right_wb.side_chat_tabs.get_mut(&tab_key) else {
                                            return;
                                        };
                                        if !st.requests.finish(req_gen) {
                                            return;
                                        }
                                        st.cancelling = false;
                                        match res.map_err(anyhow::Error::from).and_then(|result| result) {
                                            Ok(vm) => {
                                                this.message_queue.clear_session(&sid);
                                                st.error = None;
                                                st.follow_output = true;
                                                st.apply_replay(vm);
                                                if let Some(draft) = restore_draft {
                                                    st.plan_mode = draft.plan_mode;
                                                    st.pending_attachments = draft.attachments;
                                                    st.restore_draft(&previous, draft.text, window, cx);
                                                }
                                                this.shared.snapshots.0.remove(&sid);
                                                this.request_run_snapshot(&sid, true, Intent::Reload, cx);
                                                this.clear_side_question(&tab_key);
                                                this.load_side_chats(Intent::Reload, cx);
                                                this.set_banner("侧边会话已回滚到选定轮次", false, cx);
                                            }
                                            Err(err) => {
                                                this.message_queue.park_session(&sid);
                                                // The server may have stopped the run even if the RPC failed.
                                                st.vm.running = false;
                                                st.pending_user_message = None;
                                                this.load_side_chat_detail(&tab_key, Intent::Reload, cx);
                                                this.set_banner(format!("回滚失败：{err}"), true, cx);
                                            }
                                        }
                                    });
                                })
                                .detach();
                                cx.notify();
                            });
                            true
                        })
                });
            }),
            on_open_settings: Rc::new(move |cx| {
                e_settings.update(cx, |this, cx| {
                    this.open_settings_tab(SettingsTab::Models, cx);
                });
            }),
            on_inspect_file: Rc::new(move |path, cx| {
                e_inspect.update(cx, |this, cx| {
                    this.load_file_diff(path, cx);
                });
            }),
            on_preview_image: Self::work_preview(cx),
            id_prefix: Some(format!("sc:{key}:")),
            a11y_prefix: Some(format!("tuka.side-chat.{key}")),
            allow_rollback: !sid.is_empty()
                && st.is_some_and(|s| s.requests.allows(SideChatRequest::Rollback)),
        })
    }

    fn side_chat_composer_menu(
        &self,
        key: &str,
        provider: &str,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let app = cx.weak_entity();
        let (images, files) = self
            .attachment_support
            .get(provider)
            .copied()
            .unwrap_or((true, true));
        let selection = self
            .right_wb
            .side_chat_tabs
            .get(key)
            .and_then(|st| st.chat_model.as_ref());
        let images = self
            .chat_models
            .supports_images_for(provider, selection)
            .unwrap_or(images);
        let key_owned = key.to_owned();
        Button::new(named_id(format!("sc-attach-file-btn:{key}")))
            .accessibility_id(format!("tuka.side-chat.{key}.attach"))
            .accessibility_label("添加附件与切换模式")
            .secondary()
            .small()
            .rounded_full()
            .icon(Icon::new(IconName::Plus).small())
            .dropdown_menu_with_anchor(gpui::Anchor::BottomLeft, move |mut menu, _, cx| {
                let Some(entity) = app.upgrade() else {
                    return menu;
                };
                let this = entity.read(cx);
                let st = this.right_wb.side_chat_tabs.get(&key_owned);
                let plan = st.is_some_and(|s| s.plan_mode);
                let locked = st.is_none_or(|s| s.is_loading() || s.rolling_back());
                let compact_disabled = !this.can_compact_side_chat(&key_owned);
                menu = menu.check_side(Side::Right);
                for (show, label, icon, images_only) in [
                    (images, "图片", IconName::Image, true),
                    (files, "文件", IconName::File, false),
                ] {
                    if !show {
                        continue;
                    }
                    let app = app.clone();
                    let key = key_owned.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .icon(icon)
                            .disabled(locked)
                            .on_click(move |_, _, cx| {
                                let _ = app.update(cx, |this, cx| {
                                    if let Some(st) = this.right_wb.side_chat_tabs.get(&key) {
                                        this.pick_attachment_for(
                                            AttachmentTarget::SideChat(st.composer.entity_id()),
                                            images_only,
                                            cx,
                                        );
                                    }
                                });
                            }),
                    );
                }
                if images || files {
                    menu = menu.separator();
                }
                let app_plan = app.clone();
                let key_plan = key_owned.clone();
                menu = menu.item(
                    PopupMenuItem::new("计划模式")
                        .icon(IconName::FilePen)
                        .checked(plan)
                        .disabled(locked)
                        .on_click(move |_, window, cx| {
                            let _ = app_plan.update(cx, |this, cx| {
                                if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&key_plan)
                                    && !st.is_loading()
                                    && !st.rolling_back()
                                {
                                    st.plan_mode = !st.plan_mode;
                                    st.composer.focus_handle(cx).focus(window, cx);
                                    cx.notify();
                                }
                            });
                        }),
                );
                let app_compact = app.clone();
                let key_compact = key_owned.clone();
                menu.item(
                    PopupMenuItem::new("压缩上下文")
                        .icon(IconName::Layers)
                        .disabled(compact_disabled)
                        .on_click(move |_, _, cx| {
                            let _ = app_compact.update(cx, |this, cx| {
                                this.trigger_side_chat_compaction(key_compact.clone(), cx);
                            });
                        }),
                )
            })
    }

    fn render_side_chat_tab(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if !self.right_wb.side_chat_tabs.contains_key(key) {
            return v_flex().flex_1().into_any_element();
        }
        // Keep placeholder aligned with Plan mode state.
        if let Some(st) = self.right_wb.side_chat_tabs.get(key) {
            let placeholder = if st.plan_mode {
                "Plan 模式：描述需求或修改意见，仅调研并编写方案…"
            } else if st.session_id.is_some() {
                "继续在侧边会话提问…"
            } else {
                "基于当前主会话上下文提问…"
            };
            if st.composer.read(cx).presentation().placeholder().as_ref() != placeholder {
                let composer = st.composer.clone();
                composer.update(cx, |state, cx| {
                    state.set_placeholder(placeholder, window, cx)
                });
            }
        }
        let callbacks = self.side_chat_timeline_callbacks(key, cx);
        let question = self.question_card_for(key, cx);
        let root_dir = self
            .current_vm
            .workspace_roots
            .first()
            .or_else(|| self.workspace.context.roots.first())
            .cloned()
            .unwrap_or_else(|| self.settings.workspace_dir.clone());
        let empty_ctx = ChatEmptyStateContext {
            primary_root: root_dir,
            show_model_setup_hint: false,
        };
        let is_dark = self.is_dark;
        let session_image_cache = self.session_image_cache.clone();
        let api = self.api.clone();

        // Snapshot read-only view data & shared composer controls before mutably borrowing `st`.
        let (
            effective_provider,
            plan_mode,
            has_attachments,
            uploading_attachments,
            composer_id,
            sid_opt,
            is_compacting,
            rolling_back,
            is_loading,
            unconfirmed_present,
            parent_matches,
            input_empty,
            composer_bounds,
            status_label,
        ) = {
            let st = &self.right_wb.side_chat_tabs[key];
            let sid = st.session_id.clone();
            let compacting = st.is_compacting()
                || sid
                    .as_deref()
                    .is_some_and(|s| self.compacting_sessions.contains(s));
            (
                self.side_chat_provider(st).to_owned(),
                st.plan_mode,
                !st.pending_attachments.is_empty(),
                st.uploading_attachments,
                st.composer.entity_id(),
                sid,
                compacting,
                st.rolling_back(),
                st.is_loading(),
                st.unconfirmed.is_some(),
                st.parent_session_id == self.current_vm.session_id,
                st.composer.read(cx).value().trim().is_empty(),
                st.slash_menu.composer_bounds.clone(),
                st.vm.active_status_label(),
            )
        };
        let slash_open = self.slash_menu_is_open_for_side(key, window, cx);
        let plus_menu = self.side_chat_composer_menu(key, &effective_provider, cx);
        let chat_selectors = self.render_side_chat_models(key, &effective_provider, cx);
        let openai_account_switcher = self.render_openai_account_switcher(
            &effective_provider,
            format!("sc-openai-account:{key}").into(),
            format!("tuka.side-chat.{key}.openai-account-selector"),
            cx,
        );
        let attachments_bar = (has_attachments || uploading_attachments > 0).then(|| {
            self.render_attachments_bar(
                &self.right_wb.side_chat_tabs[key].pending_attachments,
                uploading_attachments,
                &format!("sc:{key}:"),
                &format!("tuka.side-chat.{key}"),
                AttachmentTarget::SideChat(composer_id),
                cx,
            )
        });
        let plan_strip = {
            let st = &self.right_wb.side_chat_tabs[key];
            let artifacts = st.vm.work_artifacts();
            self.work_strip_for(
                plan_mode,
                artifacts.latest_plan(),
                &format!("sc-review:{key}"),
                &format!("sc-work-strip:{key}"),
                &format!("tuka.side-chat.{key}.plan_review"),
                &callbacks.on_work_action,
                cx,
            )
        };
        let queued_steers = sid_opt
            .as_deref()
            .and_then(|sid| self.pending_steers.get(sid).cloned())
            .unwrap_or_default();
        let queued_messages = sid_opt
            .as_deref()
            .map(|sid| self.message_queue.messages(sid))
            .unwrap_or_default();
        let queue_paused = sid_opt
            .as_deref()
            .is_some_and(|sid| self.message_queue.is_paused(sid));
        let question_pending = self.pending_questions.contains_key(key);
        let models_error = self.models_error.is_some();
        let models_loading = self.models_loading;
        let models_empty = self.models.is_empty();
        let can_drop_files = !rolling_back && !is_loading && !question_pending;

        let theme = cx.theme();
        let Some(st) = self.right_wb.side_chat_tabs.get_mut(key) else {
            return v_flex().flex_1().into_any_element();
        };
        let key_send = key.to_string();
        let key_steer = key.to_string();
        let key_queue = key.to_string();
        let key_stop = key.to_string();
        let key_insert = key.to_string();
        let key_scroll = key.to_string();
        let sid_del = st.session_id.clone();
        let running = st.vm.running;
        let cancelling = st.cancelling;
        let scroll_handle = st.scroll_handle.clone();
        // Wheel offsets settle after on_scroll. Read them before the next layout
        // changes max_offset, and use the same handle for thumb drags and content.
        if st.scroll_moved.replace(false) {
            st.follow_output = scroll_handle.max_offset().y + scroll_handle.offset().y <= px(48.);
        }
        let following = st.follow_output;
        if following {
            scroll_handle.scroll_to_bottom();
        }
        let scrollbar = TimelineScrollbar {
            list: None,
            handle: scroll_handle.clone(),
            used: st.scroll_moved.clone(),
        };
        let composer = st.composer.clone();
        let title = st.title.clone();
        let fork_turn_count = st.fork_turn_count;
        let composer_focused = composer.focus_handle(cx).is_focused(window);
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let focused_border = crate::ui::theme::focused_card_border(is_dark);
        let base_submit_disabled = models_empty
            || models_loading
            || models_error
            || !parent_matches
            || question_pending
            || rolling_back
            || is_loading
            || unconfirmed_present
            || uploading_attachments > 0
            || (input_empty && !has_attachments);

        let toolbar = h_flex()
            .h(px(36.))
            .px_3()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(theme.border.opacity(0.75))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .truncate()
                            .child(title),
                    )
                    .when(fork_turn_count > 0, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(5.))
                                .bg(theme.secondary)
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("分叉自第 {} 轮", fork_turn_count)),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new(named_id(format!("sc-insert-main:{key}")))
                            .secondary()
                            .xsmall()
                            .label("插入主对话")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.insert_side_chat_reply_to_main(&key_insert, window, cx);
                            })),
                    )
                    .when_some(sid_del, |el, sid| {
                        el.child(
                            Button::new(named_id(format!("sc-del:{key}")))
                                .ghost()
                                .xsmall()
                                .tooltip("删除此侧边会话")
                                .icon(Icon::new(IconName::Trash).xsmall().text_color(theme.danger))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.delete_side_chat_by_id(sid.clone(), window, cx);
                                })),
                        )
                    }),
            );

        let mut body = v_flex().w_full().min_w_0().pb_6();
        let has_turns = !st.vm.turns.is_empty();
        if st.requests.current == SideChatRequest::Loading && !has_turns {
            body = body.child(
                h_flex()
                    .px_4()
                    .pt_4()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child("正在加载侧边会话…"),
            );
        } else if !has_turns && st.pending_user_message.is_none() {
            body = body.child(
                v_flex()
                    .py_10()
                    .px_4()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .size(px(36.))
                            .justify_center()
                            .items_center()
                            .rounded(px(10.))
                            .bg(theme.secondary)
                            .child(
                                Icon::new(IconName::MessageSquare)
                                    .small()
                                    .text_color(theme.foreground),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .child("侧边会话"),
                    )
                    .child(
                        div()
                            .max_w(px(300.))
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("已从主会话当前状态全量分叉，独立演化不污染主会话；发首条消息时自动保存。"),
                    ),
            );
        } else if has_turns {
            let artifacts = st.vm.work_artifacts();
            let latest_plan = artifacts.latest_plan();
            let mut inline_artifacts: HashMap<_, _> = artifacts
                .documents
                .iter()
                .map(|doc| {
                    (
                        doc.key.clone(),
                        Self::render_inline_work_document(
                            doc,
                            &callbacks.on_work_action,
                            latest_plan.is_some_and(|p| p.key == doc.key),
                            cx,
                        ),
                    )
                })
                .collect();
            body = body.child(
                gpui::image_cache(session_image_cache)
                    .w_full()
                    .min_w_0()
                    .child(render_side_chat_timeline(
                        &st.vm,
                        &mut st.timeline_plan_cache,
                        &api,
                        &empty_ctx,
                        &st.expanded_thinking,
                        &st.expanded_tools,
                        &st.activity_overrides,
                        &callbacks,
                        &mut inline_artifacts,
                        cx,
                    )),
            );
        }
        if let Some(pending_msg) = &st.pending_user_message {
            let user_bubble = crate::ui::theme::user_bubble_bg(is_dark);
            body = body.child(
                div().w_full().px_4().pt_2().child(
                    v_flex()
                        .w_full()
                        .rounded(px(14.))
                        .border_1()
                        .border_color(card_border)
                        .bg(user_bubble)
                        .px_4()
                        .py_3()
                        .text_size(typography::USER_BUBBLE)
                        .when_some(typography::prose_weight(cx), |el, weight| {
                            el.font_weight(weight)
                        })
                        .line_height(typography::USER_BUBBLE_LINE_HEIGHT)
                        .text_color(theme.foreground)
                        .child(pending_msg.clone()),
                ),
            );
        }
        if let Some(message) = &st.unconfirmed {
            let restore_key = key.to_owned();
            let dismiss_key = key.to_owned();
            let refresh_key = key.to_owned();
            body = body.child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .text_sm()
                    .bg(theme.secondary)
                    .child("消息是否送达尚未确认，请先核对历史记录。")
                    .child(message.preview())
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("side-check-history")
                                    .small()
                                    .label("刷新记录")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.load_side_chat_detail(&refresh_key, Intent::Read, cx);
                                    })),
                            )
                            .child(
                                Button::new("side-recover-message")
                                    .small()
                                    .label("放回草稿")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(st) =
                                            this.right_wb.side_chat_tabs.get_mut(&restore_key)
                                            && let Some(draft) = st.unconfirmed.take()
                                        {
                                            st.pending_submission = Some(draft);
                                            st.restore_pending_message(window, cx);
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("side-dismiss-message")
                                    .small()
                                    .label("已送达")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&dismiss_key) {
                                            st.unconfirmed = None;
                                            cx.notify();
                                        }
                                    })),
                            ),
                    ),
            );
        }
        if let Some(err) = &st.error {
            body = body.child(
                div().px_4().pt_2().child(
                    a11y_alert("side-chat-error", err.clone())
                        .px_3()
                        .py_2()
                        .rounded(px(8.))
                        .bg(theme.danger.opacity(0.10))
                        .text_xs()
                        .text_color(theme.danger),
                ),
            );
        }

        let mut bottom_right = h_flex().items_center().gap_1p5().flex_shrink_0();
        if models_error {
            let side = key.to_owned();
            bottom_right = bottom_right.child(
                Button::new(named_id(format!("sc-retry-models:{key}")))
                    .secondary()
                    .xsmall()
                    .icon(Icon::new(IconName::RefreshCw).xsmall())
                    .label("重试模型")
                    .on_click(cx.listener(move |this, _, _, cx| this.load_models(Intent::Read, Some(side.clone()), cx))),
            );
        } else if models_loading {
            bottom_right = bottom_right.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("加载模型中…"),
            );
        }

        if rolling_back {
            bottom_right = bottom_right.child(div().text_xs().child("正在回滚…"));
        } else if running || is_compacting {
            let queue_disabled = base_submit_disabled || sid_opt.is_none();
            bottom_right = bottom_right
                .child(
                    Button::new(named_id(format!("sc-steer:{key}")))
                        .ghost()
                        .xsmall()
                        .label("实时引导")
                        .disabled(queue_disabled || cancelling || is_compacting)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.submit_side_chat_message(key_steer.clone(), true, window, cx);
                        })),
                )
                .child(
                    Button::new(named_id(format!("sc-queue:{key}")))
                        .accessibility_label("加入侧边会话消息队列，当前任务结束后发送")
                        .secondary()
                        .small()
                        .icon(Icon::new(IconName::ArrowUp).small())
                        .rounded_full()
                        .tooltip("加入队列（Enter），当前任务结束后发送")
                        .disabled(queue_disabled)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.submit_side_chat_message(key_queue.clone(), false, window, cx);
                        })),
                )
                .child(
                    Button::new(named_id(format!("sc-stop:{key}")))
                        .accessibility_label("停止侧边会话回复")
                        .primary()
                        .small()
                        .icon(Icon::new(IconName::Square).xsmall())
                        .rounded_full()
                        .tooltip(if cancelling {
                            "正在停止…"
                        } else {
                            "停止"
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.cancel_side_chat_run(&key_stop, cx);
                        })),
                );
        } else {
            bottom_right = bottom_right.child(
                Button::new(named_id(format!("sc-send:{key}")))
                    .accessibility_label("发送侧边会话消息")
                    .primary()
                    .small()
                    .icon(Icon::new(IconName::ArrowUp).small())
                    .rounded_full()
                    .tooltip("发送（Enter）")
                    .disabled(base_submit_disabled)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.send_side_chat_message(key_send.clone(), window, cx);
                    })),
            );
        }

        let paste_entity = cx.entity().clone();
        let mut inner_card = v_flex()
            .w_full()
            .px_3p5()
            .pt_2p5()
            .pb_2p5()
            .gap_2()
            .capture_action(cx.listener(
                move |this, _: &gpui_component::input::Paste, _window, cx| {
                    if cx.read_from_clipboard().is_none()
                        && this.handle_clipboard_paste_for(
                            AttachmentTarget::SideChat(composer_id),
                            None,
                            cx,
                        )
                    {
                        cx.stop_propagation();
                    }
                },
            ));

        if let Some(att_bar) = attachments_bar {
            inner_card = inner_card.child(att_bar);
        }

        inner_card = inner_card
            .child(
                div()
                    .w_full()
                    .capture_action(cx.listener(
                        |this, _: &gpui_component::input::MoveDown, window, cx| {
                            if this.move_slash_selection(1, window, cx) {
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .capture_action(cx.listener(
                        |this, _: &gpui_component::input::MoveUp, window, cx| {
                            if this.move_slash_selection(-1, window, cx) {
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .capture_action(cx.listener(
                        |this, _: &gpui_component::input::Escape, window, cx| {
                            if this.dismiss_slash_menu_if_open(window, cx) {
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .capture_action(cx.listener(
                        |this, _: &gpui_component::input::IndentInline, window, cx| {
                            if this.execute_selected_slash_command(window, cx) {
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .capture_action(cx.listener(
                        |this, event: &gpui_component::input::Enter, window, cx| {
                            if !event.shift
                                && !event.secondary
                                && this.execute_selected_slash_command(window, cx)
                            {
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .child(
                        Textarea::new(&composer)
                            .accessibility_id(format!("tuka.side-chat.{key}.input"))
                            .disabled(rolling_back)
                            .appearance(false)
                            .text_size(typography::COMPOSER)
                            .aria_label(if plan_mode {
                                "侧边会话计划模式输入"
                            } else {
                                "侧边会话输入"
                            })
                            .on_paste(move |clipboard, _window, cx| {
                                paste_entity.update(cx, |this, cx| {
                                    this.handle_clipboard_paste_for(
                                        AttachmentTarget::SideChat(composer_id),
                                        Some(clipboard),
                                        cx,
                                    )
                                })
                            }),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .pt_1()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .flex_wrap()
                            .child(plus_menu)
                            .children(chat_selectors)
                            .when_some(openai_account_switcher, |row, el| row.child(el)),
                    )
                    .child(bottom_right),
            );

        let mut composer_card = v_flex()
            .id(named_id(format!("sc-composer:{key}")))
            .accessibility_id(format!("tuka.side-chat.{key}.composer"))
            .role(Role::Region)
            .aria_label("侧边会话输入区")
            .w_full()
            .overflow_hidden()
            .rounded(px(16.))
            .bg(crate::ui::theme::composer_card_bg(is_dark))
            .border_1()
            .border_color(if composer_focused {
                focused_border
            } else {
                card_border
            });
        composer_card = if composer_focused {
            composer_card.shadow_md()
        } else {
            composer_card.shadow_sm()
        };
        let app_for_bounds = cx.weak_entity();
        let composer_card = composer_card
            .child(inner_card)
            .on_prepaint(move |bounds, _, cx| {
                let prev = composer_bounds.replace(bounds);
                if prev != bounds && slash_open {
                    let owner = app_for_bounds.clone();
                    cx.defer(move |cx| {
                        let _ = owner.update(cx, |_, cx| cx.notify());
                    });
                }
            });

        // Status banner, pending steers, queued messages & Plan strip above composer card.
        let mut composer_stack = v_flex().w_full().gap_1p5();

        if running || is_compacting {
            let status_text = if cancelling {
                "正在停止当前回复…".to_string()
            } else if is_compacting {
                "正在压缩侧边会话上下文…".to_string()
            } else if !status_label.is_empty() {
                status_label
            } else {
                "正在基于分叉上下文思考…".to_string()
            };
            let hint_text = if cancelling {
                "正在停止当前任务…"
            } else if is_compacting {
                "Enter 排队 · 压缩完成后自动发送"
            } else if cfg!(target_os = "macos") {
                "Enter 排队 · ⌘Enter 实时引导 · Shift+Enter 换行"
            } else {
                "Enter 排队 · Ctrl+Enter 实时引导 · Shift+Enter 换行"
            };
            composer_stack = composer_stack.child(
                h_flex()
                    .id(named_id(format!("sc-run-status:{key}")))
                    .role(Role::Status)
                    .w_full()
                    .py_0p5()
                    .justify_between()
                    .items_center()
                    .gap_x_3()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .items_center()
                            .gap_2()
                            .child(Spinner::new().xsmall().color(theme.primary))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .child(status_text),
                            ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .max_w(gpui::relative(0.6))
                            .truncate()
                            .text_xs()
                            .text_color(crate::ui::theme::quiet_text(is_dark))
                            .child(hint_text),
                    ),
            );

            if !queued_steers.is_empty() {
                let mut steer_strip = v_flex().w_full().gap_1();
                for s in &queued_steers {
                    steer_strip = steer_strip.child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .bg(theme.secondary)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("实时引导（正在切换）：")
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.foreground)
                                    .child(s.preview()),
                            ),
                    );
                }
                composer_stack = composer_stack.child(steer_strip);
            }
        }

        if question.is_none() && let Some(sid) = sid_opt.as_deref()
            && let Some(strip) = self.shared_strip(sid, cx)
        {
            composer_stack = composer_stack.child(strip);
        }
        if !queued_messages.is_empty()
            && let Some(sid_for_queue) = sid_opt.as_deref()
        {
            let mut queue_strip = v_flex()
                .id(named_id(format!("sc-queued-messages:{key}")))
                .role(Role::List)
                .aria_label("侧边会话待发送消息队列")
                .w_full()
                .max_h(px(160.))
                .overflow_y_scroll()
                .gap_1();
            let sid_resume = sid_for_queue.to_owned();
            queue_strip = queue_strip.child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "待发送（{}）{}",
                                queued_messages.len(),
                                if self.api.shared_runs() {
                                    " · 旧版本地待发，逐条确认导入"
                                } else if queue_paused {
                                    " · 已暂停"
                                } else {
                                    ""
                                }
                            )),
                    )
                    .when(queue_paused && !self.api.shared_runs(), |header| {
                        header.child(
                            Button::new(named_id(format!("sc-resume-queue:{key}")))
                                .secondary()
                                .xsmall()
                                .label("继续发送队列")
                                .disabled(
                                    running
                                        || is_compacting
                                        || is_loading
                                        || rolling_back
                                        || question_pending,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.message_queue.resume(&sid_resume);
                                    this.send_next_queued_side_chat_message(sid_resume.clone(), cx);
                                    cx.notify();
                                })),
                        )
                    }),
            );
            for message in queued_messages {
                let id = message.id;
                let sid_send = sid_for_queue.to_owned();
                let sid_remove = sid_for_queue.to_owned();
                let key_edit = key.to_owned();
                let request = &message.request;
                let attachment_count = request.images.len() + request.files.len();
                let mut chars = request.message.chars();
                let preview: String = chars.by_ref().take(96).collect();
                let suffix = if chars.next().is_some() { "…" } else { "" };
                let attachments = if attachment_count > 0 {
                    format!(" · {attachment_count} 个附件")
                } else {
                    String::new()
                };
                queue_strip = queue_strip.child(
                    h_flex()
                        .id(named_id(format!("sc-queued:{key}:{id}")))
                        .role(Role::ListItem)
                        .items_center()
                        .gap_1p5()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("{preview}{suffix}{attachments}")),
                        )
                        .child(
                            Button::new(named_id(format!("sc-send-queued:{key}:{id}")))
                                .ghost()
                                .xsmall()
                                .when(self.api.shared_runs(), |b| b.label("导入"))
                                .icon(Icon::new(IconName::ArrowUp).xsmall())
                                .tooltip(if self.api.shared_runs() {
                                    "将此条导入共享队列，空闲时会立即执行"
                                } else if message.sending {
                                    "正在发送…"
                                } else if is_compacting {
                                    "压缩完成后将自动发送"
                                } else if running {
                                    "立即发送，实时引导当前任务"
                                } else {
                                    "立即发送此条"
                                })
                                .disabled(
                                    message.sending
                                        || (!self.api.shared_runs()
                                            && (rolling_back
                                                || question_pending
                                                || is_loading
                                                || is_compacting)),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.api.shared_runs() {
                                        this.import_legacy_message(&sid_send, id, cx);
                                    } else if this
                                        .right_wb
                                        .side_chat_tabs
                                        .get(&sid_send)
                                        .is_some_and(|st| st.vm.running)
                                    {
                                        this.steer_queued_message(sid_send.clone(), id, cx);
                                    } else {
                                        this.send_queued_side_chat_message(
                                            sid_send.clone(),
                                            id,
                                            cx,
                                        );
                                    }
                                })),
                        )
                        .child(
                            Button::new(named_id(format!("sc-edit-queued:{key}:{id}")))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Pencil).xsmall())
                                .tooltip("编辑并放回输入框")
                                .disabled(
                                    message.sending
                                        || rolling_back
                                        || question_pending
                                        || is_loading,
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit_side_chat_queued_message(
                                        key_edit.clone(),
                                        id,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(named_id(format!("sc-rm-queued:{key}:{id}")))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::X).xsmall())
                                .tooltip("移出队列")
                                .disabled(message.sending)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.message_queue.remove(&sid_remove, id);
                                    cx.notify();
                                })),
                        ),
                );
            }
            composer_stack = composer_stack.child(queue_strip);
        }

        if let Some(strip) = plan_strip {
            composer_stack = composer_stack.child(strip);
        }

        composer_stack = composer_stack.child(composer_card);

        let composer_box = div()
            .flex_shrink_0()
            .w_full()
            .max_w(px(780.))
            .mx_auto()
            .px_4()
            .pt_1p5()
            .pb_4()
            .child(composer_stack);

        v_flex()
            .id(named_id(format!("wb-side-chat:{key}")))
            .flex_1()
            .min_h_0()
            .w_full()
            .when(can_drop_files, |el| {
                el.drag_over::<gpui::ExternalPaths>(|style, _, _, cx| {
                    style
                        .bg(cx.theme().primary.opacity(0.10))
                        .border_2()
                        .border_color(cx.theme().primary)
                })
                .on_drop(cx.listener(
                    move |this, paths: &gpui::ExternalPaths, _, cx| {
                        cx.stop_propagation();
                        this.import_attachments_for(
                            paths.paths().to_vec(),
                            AttachmentTarget::SideChat(composer_id),
                            cx,
                        );
                    },
                ))
            })
            .child(toolbar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id(named_id(format!("wb-side-chat-scroll:{key}")))
                            .size_full()
                            .track_scroll(&scroll_handle)
                            .overflow_y_scroll()
                            .restrict_scroll_to_axis()
                            .on_scroll(cx.listener(move |this, event: &gpui::ScrollEvent, _, cx| {
                                let delta = event.delta.pixel_delta(px(20.));
                                if delta.y.abs() < delta.x.abs() || delta.y == px(0.) {
                                    return;
                                }
                                let Some(st) = this.right_wb.side_chat_tabs.get_mut(&key_scroll)
                                else {
                                    return;
                                };
                                if delta.y > px(0.) && st.scroll_handle.max_offset().y > px(0.) {
                                    st.scroll_moved.set(false);
                                    st.follow_output = false;
                                    cx.notify();
                                } else if delta.y < px(0.) && !st.follow_output {
                                    st.scroll_moved.set(true);
                                    cx.notify();
                                }
                            }))
                            .child(body),
                    )
                    .vertical_scrollbar(&scrollbar)
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .h(px(22.))
                            .bg(gpui::linear_gradient(
                                180.,
                                gpui::linear_color_stop(theme.background.opacity(0.0), 0.0),
                                gpui::linear_color_stop(theme.background, 1.0),
                            )),
                    )
                    .when(!following, |area| {
                        let key = key.to_owned();
                        area.child(
                            div().absolute().bottom_5().right_5().rounded_full().shadow_sm().child(
                                Button::new(named_id(format!("wb-side-chat-latest:{key}")))
                                    .accessibility_label("回到最新消息")
                                    .secondary()
                                    .small()
                                    .rounded_full()
                                    .icon(Icon::new(IconName::ArrowDown).xsmall())
                                    .label("回到最新")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&key) {
                                            st.follow_output = true;
                                            cx.notify();
                                        }
                                    })),
                            ),
                        )
                    }),
            )
            .child(if let Some(question) = question {
                let mut panel = v_flex().w_full().flex_shrink_0().px_2();
                if let Some(strip) = self.shared_strip(key,cx) { panel = panel.child(strip); }
                if self.api.shared_runs() {
                    let sid = key.to_owned();
                    panel = panel.child(Button::new(named_id(format!("cancel-question:{key}")))
                        .secondary().xsmall().disabled(cancelling)
                        .label(if cancelling { "正在取消…" } else { "取消提问" })
                        .on_click(cx.listener(move |this,_,_,cx| { this.stop_shared(&sid,cx); })));
                }
                panel.child(question).into_any_element()
            } else { composer_box.into_any_element() })
            .contain_text_selection("wb-sidechat-selection")
            .into_any_element()
    }

    // ==================== Tab Body: Git Changes List ====================

    fn render_workbench_git_changes_tab(
        &self,
        tab_id: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
        let hover_bg = theme.accent.opacity(0.65);
        let repos = normalized_git_repos(&self.workspace.git);
        let dirty_count: usize = repos.iter().map(repo_change_count).sum();
        let total_added: i32 = repos.iter().map(|r| r.total_added).sum();
        let total_removed: i32 = repos.iter().map(|r| r.total_removed).sum();
        let multi_repo = repos.len() > 1;
        let review_disabled = self.current_vm.running || self.models.is_empty();

        let toolbar = h_flex()
            .h(px(36.))
            .px_3()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(theme.border.opacity(0.75))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .truncate()
                            .child(if multi_repo && dirty_count > 0 {
                                format!("变更文件（{dirty_count} · {} 个仓库）", repos.len())
                            } else if dirty_count > 0 {
                                format!("变更文件（{dirty_count}）")
                            } else if multi_repo {
                                format!("变更文件（{} 个仓库）", repos.len())
                            } else {
                                "变更文件".to_string()
                            }),
                    )
                    .when(total_added > 0 || total_removed > 0, |el| {
                        el.child(
                            h_flex()
                                .gap_1()
                                .flex_shrink_0()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .when(total_added > 0, |s| {
                                    s.child(
                                        div()
                                            .text_color(theme.success)
                                            .child(format!("+{total_added}")),
                                    )
                                })
                                .when(total_removed > 0, |s| {
                                    s.child(
                                        div()
                                            .text_color(theme.danger)
                                            .child(format!("-{total_removed}")),
                                    )
                                }),
                        )
                    })
                    .when(self.git_loading, |el| el.child(Spinner::new().xsmall())),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .when(dirty_count > 0, |el| {
                        el.child(
                            Button::new(named_id(format!("wb-changes-review:{tab_id}")))
                                .secondary()
                                .xsmall()
                                .disabled(review_disabled)
                                .tooltip("让 Agent 审查当前 Git 变更")
                                .icon(Icon::new(IconName::Sparkles).xsmall())
                                .label("审查")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.dispatch_message(
                                        "请检查当前工作区的 git status 和 git diff，逐文件做一次代码审查，指出潜在缺陷、边界问题和改进建议。".into(),
                                        cx,
                                    );
                                })),
                        )
                    })
                    .child(
                        Button::new(named_id(format!("wb-changes-refresh:{tab_id}")))
                            .ghost()
                            .xsmall()
                            .disabled(self.git_loading)
                            .tooltip("刷新 Git 变更")
                            .icon(Icon::new(IconName::RefreshCw).xsmall())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.refresh_git_status(cx);
                            })),
                    ),
            );

        let mut list_content = v_flex().w_full().gap_2p5();
        if repos.is_empty() {
            list_content = list_content.child(
                v_flex()
                    .p_4()
                    .gap_2p5()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.popover)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::GitBranch)
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(theme.foreground)
                                    .child("未检测到 Git 仓库"),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("选择一个 Git 仓库目录，即可查看分支、变更文件和逐行差异。"),
                    )
                    .child(
                        h_flex().child(
                            Button::new(named_id(format!("wb-changes-open-folder:{tab_id}")))
                                .secondary()
                                .xsmall()
                                .icon(Icon::new(IconName::FolderPlus).xsmall())
                                .label("打开本地项目文件夹…")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.quick_add_project(window, cx);
                                })),
                        ),
                    ),
            );
        } else {
            for (r_idx, repo) in repos.iter().enumerate() {
                let repo_root = repo.root.clone();
                let expanded = !self.right_wb.collapsed_git_repos.contains(&repo_root);
                let repo_toggle_key = repo_root.clone();
                let branch_label = if repo.branch.is_empty() {
                    "HEAD".to_string()
                } else {
                    repo.branch.clone()
                };
                let pointer_badge = repo.pointer_change.as_ref().map(|ptr| {
                    let badge_text = format_submodule_pointer_badge(ptr);
                    let tip = if !ptr.worktree_sha.is_empty() {
                        format!("HEAD → 暂存区 → 工作树：{badge_text}，点击查看两段差异")
                    } else if ptr.staged {
                        format!("子模块指针已变更（已暂存）：{badge_text}，点击查看提交摘要")
                    } else {
                        format!("子模块指针已变更：{badge_text}，点击查看提交摘要")
                    };
                    let parent_root = if !repo.parent_root.is_empty() {
                        repo.parent_root.clone()
                    } else {
                        self.workspace.git.root.clone()
                    };
                    let sub_rel = if !repo.submodule_rel_path.is_empty() {
                        repo.submodule_rel_path.clone()
                    } else {
                        repo.name.clone()
                    };
                    let tab_id_ptr = tab_id.to_string();
                    let staged = ptr.staged;
                    let badge_border = theme.border;
                    let badge_hover_border = theme.info.opacity(0.6);
                    let badge_bg = theme.secondary;
                    let badge_hover_bg = theme.accent;
                    h_flex()
                        .id(named_id(format!("wb-changes-repo-ptr:{tab_id}:{r_idx}")))
                        .cursor_pointer()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py_px()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(badge_border)
                        .bg(badge_bg)
                        .hover(move |s| s.bg(badge_hover_bg).border_color(badge_hover_border))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_git_diff_from_changes_tab(
                                &tab_id_ptr,
                                parent_root.clone(),
                                sub_rel.clone(),
                                cx,
                            );
                        }))
                        .when(staged, |el| {
                            el.child(
                                div()
                                    .text_size(px(10.5))
                                    .font_semibold()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.info)
                                    .child("S"),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(badge_text),
                        )
                });

                let mut repo_block = v_flex()
                    .w_full()
                    .gap_1()
                    .when(repo.is_submodule, |el| el.pl_2());

                repo_block = repo_block.child(
                    h_flex()
                        .id(named_id(format!("wb-changes-repo:{tab_id}:{r_idx}")))
                        .cursor_pointer()
                        .px_2()
                        .py_1p5()
                        .rounded(px(8.))
                        .hover(move |s| s.bg(hover_bg))
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.right_wb.collapsed_git_repos.remove(&repo_toggle_key) {
                                this.right_wb
                                    .collapsed_git_repos
                                    .insert(repo_toggle_key.clone());
                            }
                            cx.notify();
                        }))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Icon::new(if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                                )
                                .child(
                                    Icon::new(if repo.is_submodule {
                                        IconName::FolderGit2
                                    } else {
                                        IconName::GitBranch
                                    })
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(if multi_repo || repo.is_submodule {
                                            format!("{} · {}", repo.name, branch_label)
                                        } else {
                                            branch_label
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .flex_shrink_0()
                                .when_some(pointer_badge, |el, badge| el.child(badge))
                                .when(repo.total_added > 0 || repo.total_removed > 0, |el| {
                                    el.child(
                                        h_flex()
                                            .gap_1()
                                            .text_xs()
                                            .font_family(theme.mono_font_family.clone())
                                            .when(repo.total_added > 0, |s| {
                                                s.child(
                                                    div()
                                                        .text_color(theme.success)
                                                        .child(format!("+{}", repo.total_added)),
                                                )
                                            })
                                            .when(repo.total_removed > 0, |s| {
                                                s.child(
                                                    div()
                                                        .text_color(theme.danger)
                                                        .child(format!("-{}", repo.total_removed)),
                                                )
                                            }),
                                    )
                                }),
                        ),
                );

                if expanded {
                    if !repo.error.is_empty() {
                        repo_block = repo_block.child(
                            div()
                                .pl_6()
                                .py_1()
                                .text_xs()
                                .text_color(theme.danger)
                                .child(format!("读取失败：{}", repo.error)),
                        );
                    } else if repo.files.is_empty() {
                        if repo.pointer_change.is_some()
                            && !repo.parent_root.is_empty()
                            && !repo.submodule_rel_path.is_empty()
                        {
                            let parent_root = repo.parent_root.clone();
                            let sub_rel = repo.submodule_rel_path.clone();
                            let tab_id_row = tab_id.to_string();
                            repo_block = repo_block.child(
                                h_flex()
                                    .id(named_id(format!(
                                        "wb-changes-repo-ptr-row:{tab_id}:{r_idx}"
                                    )))
                                    .cursor_pointer()
                                    .pl_6()
                                    .pr_2()
                                    .py_1p5()
                                    .rounded(px(8.))
                                    .hover(move |s| s.bg(hover_bg))
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_git_diff_from_changes_tab(
                                            &tab_id_row,
                                            parent_root.clone(),
                                            sub_rel.clone(),
                                            cx,
                                        );
                                    }))
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                Icon::new(IconName::FileDiff)
                                                    .xsmall()
                                                    .text_color(theme.muted_foreground),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .truncate()
                                                    .child("仅指针变更 · 点击查看提交差异"),
                                            ),
                                    )
                                    .child(
                                        Icon::new(IconName::ChevronRight)
                                            .xsmall()
                                            .text_color(theme.muted_foreground.opacity(0.7)),
                                    ),
                            );
                        } else {
                            repo_block = repo_block.child(
                                h_flex()
                                    .mx_2()
                                    .p_3()
                                    .gap_2()
                                    .items_center()
                                    .rounded(px(10.))
                                    .bg(theme.success.opacity(0.08))
                                    .border_1()
                                    .border_color(theme.success.opacity(0.28))
                                    .child(
                                        Icon::new(IconName::CircleCheck)
                                            .xsmall()
                                            .text_color(theme.success),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("工作区干净，暂无未提交改动"),
                                    ),
                            );
                        }
                    } else {
                        for (f_idx, file) in repo.files.iter().enumerate() {
                            let (fname, fdir) = git_change_labels(file);
                            let repo_for_click = repo.root.clone();
                            let path_for_click = file.path.clone();
                            let tab_id_click = tab_id.to_string();
                            let status_color = match file.status.as_str() {
                                "A" | "?" => theme.success,
                                "D" => theme.danger,
                                "R" => theme.info,
                                _ => theme.warning,
                            };
                            repo_block = repo_block.child(
                                h_flex()
                                    .id(named_id(format!(
                                        "wb-changes-file:{tab_id}:{r_idx}:{f_idx}"
                                    )))
                                    .cursor_pointer()
                                    .pl(if multi_repo { px(24.) } else { px(12.) })
                                    .pr_2()
                                    .py_1p5()
                                    .rounded(px(8.))
                                    .hover(move |s| s.bg(hover_bg))
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_git_diff_from_changes_tab(
                                            &tab_id_click,
                                            repo_for_click.clone(),
                                            path_for_click.clone(),
                                            cx,
                                        );
                                    }))
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w(px(16.))
                                                    .flex_shrink_0()
                                                    .text_center()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_color(status_color)
                                                    .child(file.status.clone()),
                                            )
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_medium()
                                                            .text_color(theme.foreground)
                                                            .truncate()
                                                            .child(fname.to_string()),
                                                    )
                                                    .when(!fdir.is_empty(), |col| {
                                                        col.child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(
                                                                    theme
                                                                        .muted_foreground
                                                                        .opacity(0.8),
                                                                )
                                                                .truncate()
                                                                .child(fdir),
                                                        )
                                                    }),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .flex_shrink_0()
                                            .items_center()
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .text_xs()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .when(file.staged, |el| {
                                                        el.child(
                                                            div()
                                                                .text_color(theme.info)
                                                                .child("S"),
                                                        )
                                                    })
                                                    .when(file.added > 0, |el| {
                                                        el.child(
                                                            div()
                                                                .text_color(theme.success)
                                                                .child(format!("+{}", file.added)),
                                                        )
                                                    })
                                                    .when(file.removed > 0, |el| {
                                                        el.child(
                                                            div()
                                                                .text_color(theme.danger)
                                                                .child(format!(
                                                                    "-{}",
                                                                    file.removed
                                                                )),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                Icon::new(IconName::ChevronRight)
                                                    .xsmall()
                                                    .text_color(
                                                        theme.muted_foreground.opacity(0.65),
                                                    ),
                                            ),
                                    ),
                            );
                        }
                    }
                }
                list_content = list_content.child(repo_block);
            }
        }

        v_flex()
            .id(named_id(format!("wb-changes-panel:{tab_id}")))
            .flex_1()
            .min_h_0()
            .w_full()
            .child(toolbar)
            .child(
                div()
                    .id(named_id(format!("wb-changes-scroll:{tab_id}")))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .p_3()
                    .child(list_content),
            )
    }

    // ==================== Tab Body: Git Diff Detail ====================

    fn render_git_diff_tab(
        &self,
        tab_id: &str,
        repo_root: &str,
        rel_path: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let cache_key = (repo_root.to_string(), rel_path.to_string());
        let cache = self.right_wb.diff_cache.get(&cache_key);

        let all_repos = normalized_git_repos(&self.workspace.git);
        let multi_repo = all_repos.len() > 1;
        let active_repo_label = if multi_repo {
            all_repos
                .iter()
                .find(|r| r.root == repo_root && r.is_submodule)
                .map(|r| format!("{} / {}", r.name, rel_path))
                .unwrap_or_else(|| rel_path.to_string())
        } else {
            rel_path.to_string()
        };
        let all_files: Vec<(String, String)> = all_repos
            .into_iter()
            .flat_map(|r| {
                let mut entries = Vec::new();
                if r.pointer_change.is_some()
                    && !r.parent_root.is_empty()
                    && !r.submodule_rel_path.is_empty()
                {
                    entries.push((r.parent_root, r.submodule_rel_path));
                }
                let root = r.root;
                entries.extend(r.files.into_iter().map(move |f| (root.clone(), f.path)));
                entries
            })
            .collect();
        let cur_idx = all_files
            .iter()
            .position(|(r, p)| r == repo_root && p == rel_path);
        let prev_target = cur_idx.and_then(|i| {
            if all_files.len() > 1 {
                Some(all_files[(i + all_files.len() - 1) % all_files.len()].clone())
            } else {
                None
            }
        });
        let next_target = cur_idx.and_then(|i| {
            if all_files.len() > 1 {
                Some(all_files[(i + 1) % all_files.len()].clone())
            } else {
                None
            }
        });

        let tab_id_back = tab_id.to_string();
        let compact = !self.right_wb.workbench_expanded && self.right_pane_widths().2 < 480.;
        let file_counter = cur_idx.and_then(|i| {
            (all_files.len() > 1).then(|| format!("{}/{}", i + 1, all_files.len()))
        });
        let full_md_path = if is_markdown_file_path(rel_path) {
            if repo_root.is_empty() {
                Some(rel_path.to_string())
            } else {
                Some(
                    PathBuf::from(repo_root)
                        .join(rel_path)
                        .to_string_lossy()
                        .into_owned(),
                )
            }
        } else {
            None
        };
        let copy_target = rel_path.to_string();
        let repo_for_refresh = repo_root.to_string();
        let path_for_refresh = rel_path.to_string();

        let toolbar = h_flex()
            .h(px(36.))
            .px_3()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(theme.border.opacity(0.75))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new(named_id(format!("wb-diff-back:{tab_id}")))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::ArrowLeft).xsmall())
                            .label("返回变更列表")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.return_to_git_changes_list(&tab_id_back, cx);
                            })),
                    )
                    .child(
                        div()
                            .h(px(14.))
                            .w(px(1.))
                            .flex_shrink_0()
                            .bg(theme.border.opacity(0.75))
                            .mx_0p5(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .font_medium()
                            .text_color(theme.foreground)
                            .truncate()
                            .child(active_repo_label),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    // Keep file-specific actions left of the pager so its arrows stay put.
                    .when_some(full_md_path, |el, md_path| {
                        el.child(
                            Button::new(named_id(format!("wb-diff-md:{tab_id}")))
                                .secondary()
                                .xsmall()
                                .when(compact, |b| {
                                    b.icon(Icon::new(IconName::Eye).xsmall())
                                        .tooltip("预览 Markdown")
                                })
                                .when(!compact, |b| b.label("预览 Markdown"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_markdown_preview_tab(md_path.clone(), cx);
                                })),
                        )
                    })
                    .when_some(file_counter, |el, label| {
                        el.child(
                            div()
                                .px_1()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(label),
                        )
                    })
                    .when_some(prev_target, |el, (r, p)| {
                        el.child(
                            Button::new("wb-diff-prev")
                                .ghost()
                                .xsmall()
                                .tooltip("上一个变更文件")
                                .icon(Icon::new(IconName::ChevronLeft).xsmall())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_git_diff_tab(r.clone(), p.clone(), false, cx);
                                })),
                        )
                    })
                    .when_some(next_target, |el, (r, p)| {
                        el.child(
                            Button::new("wb-diff-next")
                                .ghost()
                                .xsmall()
                                .tooltip("下一个变更文件")
                                .icon(Icon::new(IconName::ChevronRight).xsmall())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_git_diff_tab(r.clone(), p.clone(), false, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new(named_id(format!("wb-diff-refresh:{tab_id}")))
                            .ghost()
                            .xsmall()
                            .tooltip("刷新 Diff")
                            .icon(Icon::new(IconName::RefreshCw).xsmall())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.fetch_git_diff_for_tab(
                                    repo_for_refresh.clone(),
                                    path_for_refresh.clone(),
                                    cx,
                                );
                            })),
                    )
                    .child(copy_button(
                        format!("wb-diff-copy:{tab_id}"),
                        copy_target,
                        "复制文件路径",
                        None,
                        cx,
                    )),
            );

        let body: gpui::AnyElement = if cache.is_none_or(|c| c.loading) {
            h_flex()
                .p_6()
                .gap_2()
                .items_center()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(Spinner::new().small())
                .child("正在加载 Diff…")
                .into_any_element()
        } else if let Some(err) = cache.and_then(|c| c.error.as_ref()) {
            a11y_alert("wb-diff-error", err.clone())
                .p_6()
                .text_xs()
                .text_color(theme.danger)
                .into_any_element()
        } else if let Some(diff) = cache.and_then(|c| c.diff.as_ref()) {
            if diff.diff.trim().is_empty() {
                div()
                    .p_6()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("（无文本差异内容）")
                    .into_any_element()
            } else {
                with_surface_selection(&self.right_wb.selection, || {
                    v_flex()
                        .w_full()
                        .child(render_unified_diff_view(
                            SharedString::from(format!("wb-diff:{repo_root}:{rel_path}")),
                            &diff.diff,
                            None,
                            cx,
                        ))
                        .when(diff.truncated, |col| {
                            col.child(
                                div()
                                    .px_3()
                                    .py_1p5()
                                    .text_xs()
                                    .text_color(theme.warning)
                                    .child("Diff 内容较长，已截断至 128 KiB"),
                            )
                        })
                        .into_any_element()
                })
            }
        } else {
            div().into_any_element()
        };

        let owner = cx.weak_entity();
        let menu_open = self.right_wb.context_menu_open.clone();
        let quote_overlay = self.workbench_quote_overlay(cx);
        v_flex()
            .id(named_id(format!("wb-diff-panel:{tab_id}")))
            .flex_1()
            .min_h_0()
            .w_full()
            .child(toolbar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id(named_id(format!("wb-diff-scroll:{tab_id}")))
                            .size_full()
                            .overflow_y_scrollbar()
                            .py_2()
                            .child(body)
                            .context_menu(move |menu, window, cx| {
                                Self::populate_workbench_context_menu(
                                    &owner,
                                    menu_open.clone(),
                                    false,
                                    menu,
                                    window,
                                    cx,
                                )
                            })
                            .contain_text_selection("wb-diff-selection"),
                    )
                    .child(quote_overlay),
            )
    }

    // ==================== Tab Body: Subagent Detail ====================

    fn render_subagent_tab_body(
        &self,
        sid: &str,
        inv: &str,
        call: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        if let Some(vm) = self.chat_vm(sid)
            && let Some(tc) = vm.tool_call(inv, call)
        {
            return self
                .render_subagent_detail_panel(tc, vm, cx)
                .into_any_element();
        }
        let message = match self.right_wb.side_chat_tabs.get(sid) {
            Some(st) if st.requests.current == SideChatRequest::Loading => "正在加载侧边会话…".to_owned(),
            Some(st) if st.error.is_some() => st.error.clone().unwrap_or_default(),
            _ => "未找到对应的子代理执行记录".to_owned(),
        };
        div()
            .p_6()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(message)
            .into_any_element()
    }
}

#[cfg(feature = "timeline-bench")]
impl TukaApp {
    pub(crate) fn replay_side_output(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ScrollHandle {
        if self.right_wb.active_side_chat_key().is_none() {
            self.open_new_side_chat(None, window, cx);
        }
        let key = self.right_wb.active_side_chat_key().unwrap();
        let st = self.right_wb.side_chat_tabs.get_mut(&key).unwrap();
        st.vm.running = true;
        st.vm.apply_event(&serde_json::from_value(json!({
            "author":"assistant", "partial":true, "responseId":"side-stream",
            "parts":[{"type":"text","text":"侧边流式段落。\n\n".repeat(50)}]
        })).unwrap());
        cx.notify();
        st.scroll_handle.clone()
    }

    pub(super) fn verify_side_chat_parking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let original = std::mem::replace(&mut self.right_wb, RightWorkbench::new(window, cx));
        let sid = std::mem::take(&mut self.current_vm.session_id);
        self.right_wb.session_scope = "parent".into();
        self.right_wb.side_chats_parent = "parent".into();
        let mut side = self.make_side_chat_tab(
            "side",
            "parent",
            "Side",
            SideChatDraft {
                session_id: Some("side".into()),
                fork_turn_count: 0,
                unconfirmed: None,
                text: "before".into(),
                ..Default::default()
            },
            window,
            cx,
        );
        side.requests.current = SideChatRequest::Idle;
        let upload = AttachmentTarget::SideChat(side.composer.entity_id());
        side.key = "temporary".into();
        self.right_wb
            .side_chat_tabs
            .insert("temporary".into(), side);
        self.adjust_uploading_attachments(&upload, 1);
        let mut side = self.right_wb.side_chat_tabs.remove("temporary").unwrap();
        side.key = "side".into();
        self.right_wb.side_chat_tabs.insert("side".into(), side);
        self.adjust_uploading_attachments(&upload, -1);
        self.push_attachment(
            &upload,
            MediaObject {
                id: "fixture".into(),
                uri: "media:fixture".into(),
                url: String::new(),
                name: "file.txt".into(),
                mime_type: "text/plain".into(),
                size: 1,
                width: 0,
                height: 0,
            },
        );
        let side = self.right_wb.side_chat_tabs.get_mut("side").unwrap();
        assert_eq!(side.uploading_attachments, 0);
        assert_eq!(side.pending_attachments.pop().unwrap().media.id, "fixture");
        self.right_wb.tabs.push(WorkbenchTab {
            id: "tab".into(),
            title: "Side".into(),
            kind: WorkbenchTabKind::SideChat { key: "side".into() },
        });
        self.right_wb.active_tab_id = Some("tab".into());

        // Two simultaneous questions may use the same question and option IDs.
        self.current_vm.session_id = "parent".into();
        self.right_wb.workbench_open = true;
        for (session, request) in [("parent", "main-request"), ("side", "side-request")] {
            let pending = serde_json::from_value(json!({
                "requestId": request, "sessionId": session, "callId": "ask",
                "questions": [
                    {"id": "one", "question": "Choose", "options": [{"label":"A"}]},
                    {"id": "two", "question": "Explain"}
                ]
            }))
            .unwrap();
            self.pending_questions.insert(session.into(), pending);
        }
        self.sync_question_draft(window, cx);
        assert!(self.question_card(cx).is_some());
        assert!(self.question_card_for("side", cx).is_some());
        assert_eq!(
            self.side_chat_timeline_callbacks("side", cx)
                .pending_call_id
                .as_deref(),
            Some("ask")
        );
        self.toggle_question_option("side-request", "one".into(), "A".into(), cx);
        self.advance_question("side-request", false, cx);
        let draft = &self.question_drafts["side-request"];
        assert_eq!(draft.active_index, 1);
        draft.custom_inputs["two"].update(cx, |s, cx| s.set_value("side reply", window, cx));
        let answers = draft.build_answers(&self.pending_questions["side"], cx);
        assert_eq!(answers[0].selected, ["A"]);
        assert_eq!(answers[1].custom_text, "side reply");
        assert!(self.question_drafts["main-request"].selections.is_empty());
        assert_eq!(self.question_drafts["main-request"].active_index, 0);
        self.right_wb.workbench_open = false;
        assert!(self.visible_question("side-request").is_none());
        self.clear_side_question("side");
        assert!(!self.question_drafts.contains_key("side-request"));
        assert!(self.visible_question("main-request").is_some());
        self.pending_questions.remove("parent");
        self.question_drafts.remove("main-request");
        self.active_question_focus = None;
        self.current_vm.session_id.clear();

        let side = self.right_wb.side_chat_tabs.get_mut("side").unwrap();
        side.pending_user_message = Some("first".into());
        side.restore_pending_message(window, cx);
        assert_eq!(side.composer.read(cx).value().as_ref(), "before\n\nfirst");
        side.pending_user_message = Some("rejected".into());
        side.finish_submission(SideChatDelivery::Rejected, window, cx);
        let edited = side.composer.read(cx).value();
        assert_eq!(edited.as_ref(), "before\n\nfirst\n\nrejected");
        side.pending_submission = Some(ComposerDraft {
            text: "uncertain".into(),
            attachments: vec![],
            plan_mode: true,
        });
        side.pending_user_message = Some("uncertain".into());
        side.finish_submission(SideChatDelivery::Unconfirmed, window, cx);
        assert!(!side.ready_to_send());
        let draft = side.unconfirmed.take().unwrap();
        assert!(draft.plan_mode);
        assert_eq!(draft.text, "uncertain");
        side.pending_user_message = Some("accepted".into());
        side.finish_submission(SideChatDelivery::Accepted, window, cx);
        assert_eq!(side.composer.read(cx).value(), edited);
        assert!(side.ready_to_send());
        let generation = side.requests.begin(SideChatRequest::Rollback).unwrap();

        // An early refresh for the blank VM must not consume the navigation.
        self.refresh_side_chats(cx);
        assert!(self.right_wb.side_chats_parent.is_empty());
        self.sync_workbench_context(cx);
        assert!(self.right_wb.tabs.is_empty());
        assert_eq!(self.right_wb.parked_sessions["parent"].tabs.len(), 1);
        assert!(self.busy_for_close());

        let side = self.right_wb.side_chat_tabs.get_mut("side").unwrap();
        side.composer
            .update(cx, |s, cx| s.set_value("new", window, cx));
        assert!(side.requests.finish(generation));
        side.restore_draft("before", "recovered".into(), window, cx);
        assert_eq!(side.composer.read(cx).value().as_ref(), "new\n\nrecovered");
        assert!(!self.busy_for_close());

        for i in 0..MAX_PARKED_SESSIONS {
            self.right_wb.parked_sessions.insert(
                format!("clean-{i}"),
                ParkedSessionTabs {
                    seq: i as u64 + 2,
                    ..Default::default()
                },
            );
        }
        self.right_wb.prune_parked_sessions("", cx);
        assert_eq!(self.right_wb.parked_sessions.len(), MAX_PARKED_SESSIONS);
        assert!(!self.right_wb.parked_sessions.contains_key("clean-0"));
        assert!(self.right_wb.parked_sessions.contains_key("parent"));
        assert!(self.right_wb.side_chat_tabs.contains_key("side"));
        self.current_vm.session_id = sid;
        self.right_wb = original;
        self.sync_inspector_visible_compat();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ParkedSessionTabs, SideChatRequest, SideChatRequests, WorkbenchContextState, WorkbenchTab,
        WorkbenchTabKind, WorkbenchTransitionOutcome, WorkspaceRootCache, active_terminal_in,
        markdown_parent_dir, merge_terminal_tabs, promote_shell_tab_in_tabs,
        purge_side_chat_in_parked, rekey_side_chat_in_maps, transition_workbench_context,
        workbench_width_basis,
    };
    use crate::terminal::{Group, Manager};
    use std::collections::{HashMap, HashSet};

    #[test]
    fn reorder_uses_live_tab_ids_and_preserves_preview_and_terminal() {
        let mut tabs = vec![
            WorkbenchTab::terminal(9, "shell".into()),
            WorkbenchTab {
                id: "preview".into(),
                title: "diff".into(),
                kind: WorkbenchTabKind::GitDiff {
                    repo_root: "/project".into(),
                    path: "lib.rs".into(),
                    preview: true,
                },
            },
            WorkbenchTab::terminal(7, "other".into()),
        ];
        let preview = tabs[1].kind.clone();
        assert!(super::reorder_tab(&mut tabs, "wb-term-9", 3));
        assert_eq!(tabs[0].kind, preview);
        assert_eq!(tabs[2].id, "wb-term-9");
        assert!(super::reorder_tab(&mut tabs, "preview", 2));
        assert_eq!(tabs[1].kind, preview);
        assert!(super::reorder_tab(&mut tabs, "wb-term-9", 0));
        assert_eq!(tabs[0].title, "shell");
        assert_eq!(active_terminal_in(&tabs, Some("wb-term-9")), Some(9));
        for slot in [2, 3, 4] {
            assert!(!super::reorder_tab(&mut tabs, "preview", slot));
        }
        assert!(!super::reorder_tab(&mut tabs, "closed", 0));
        assert_eq!(tabs[2].kind, preview);
    }

    #[test]
    fn delivery_distinguishes_rejection_from_an_interrupted_reply() {
        use super::SideChatDelivery::*;
        assert!(Unconfirmed.on_server_error("session_busy") == Rejected);
        assert!(Unconfirmed.on_server_error("") == Unconfirmed);
        assert!(Accepted.on_server_error("model_error") == Accepted);
        assert!(Accepted.on_server_error("model_switch_context_exceeded") == Rejected);
    }

    #[test]
    fn rollback_supersedes_stream_and_allows_failure_recovery() {
        use SideChatRequest::*;
        let mut requests = SideChatRequests::default();
        let stream = requests.begin(Streaming).unwrap();
        assert!(requests.begin(Loading).is_none());
        let rollback = requests.begin(Rollback).unwrap();
        assert!(!requests.finish(stream));
        assert!(requests.begin(Loading).is_none());
        assert!(requests.begin(Streaming).is_none());
        assert!(requests.finish(rollback));
        let reload = requests.begin(Loading).unwrap();
        assert!(!requests.finish(stream));
        assert!(!requests.finish(rollback));
        assert!(requests.finish(reload));
        assert!(requests.begin(Streaming).is_some());
    }

    #[test]
    fn idle_rollback_blocks_send_and_duplicate_requests_until_completion() {
        use SideChatRequest::*;
        let mut requests = SideChatRequests::default();
        let rollback = requests.begin(Rollback).unwrap();
        for request in [Streaming, Loading, Rollback] {
            assert!(requests.begin(request).is_none());
        }
        assert!(requests.finish(rollback));
        assert!(!requests.finish(rollback));
        assert!(requests.begin(Streaming).is_some());
    }

    #[test]
    fn restored_side_chat_loads_before_send_and_ignores_stale_details() {
        use SideChatRequest::*;
        let mut requests = SideChatRequests {
            current: Unloaded,
            ..Default::default()
        };
        assert!(requests.begin(Streaming).is_none());
        let first = requests.begin(Loading).unwrap();
        let last = requests.begin(Loading).unwrap();
        assert!(!requests.finish(first));
        assert!(requests.begin(Rollback).is_none());
        assert!(requests.finish(last));
        assert!(requests.begin(Streaming).is_some());
    }

    #[test]
    fn queue_wakeup_survives_replaced_replay_and_is_consumed_once() {
        use SideChatRequest::*;
        let mut requests = SideChatRequests::default();
        for run in [Compacting, Streaming, Streaming] {
            let generation = requests.begin(run).unwrap();
            assert!(!requests.defer_queue_if_loading());
            assert!(requests.finish(generation));
            let old = requests.begin(Loading).unwrap();
            assert!(requests.defer_queue_if_loading());
            let current = requests.begin(Loading).unwrap();
            assert_eq!(requests.finish_replay(old), None);
            assert_eq!(requests.finish_replay(current), Some(true));
            assert_eq!(requests.finish_replay(current), None);
            assert!(requests.allows(Streaming));
        }
        let refresh = requests.begin(Loading).unwrap();
        assert_eq!(requests.finish_replay(refresh), Some(false));
    }

    #[test]
    fn compacting_blocks_concurrent_requests_until_finished() {
        use SideChatRequest::*;
        let mut requests = SideChatRequests::default();
        let compact = requests.begin(Compacting).unwrap();
        for request in [Streaming, Compacting, Loading, Rollback] {
            assert!(requests.begin(request).is_none());
        }
        assert!(requests.finish(compact));
        assert!(!requests.finish(compact));
        assert!(requests.begin(Streaming).is_some());
    }

    #[test]
    fn workbench_width_excludes_only_a_visible_sidebar() {
        for (viewport, sidebar, available) in [
            (900., 236., 960.),
            (980., 236., 980.),
            (1280., 248., 1280.),
            (1600., 264., 1600.),
        ] {
            assert_eq!(workbench_width_basis(viewport, false), (sidebar, available));
            assert_eq!(
                workbench_width_basis(viewport, true),
                (sidebar, available - sidebar)
            );
        }
    }

    #[test]
    fn terminal_tabs_follow_the_workspace_and_keep_the_active_shell() {
        let mut manager = Manager::default();
        let group = Group("local".into(), "/a".into());
        let first = manager.open(group.clone(), "/a".into()).unwrap();
        let second = manager.open(group.clone(), "/extra".into()).unwrap();
        for other in [
            Group("local".into(), "/b".into()),
            Group("other".into(), "/a".into()),
        ] {
            manager.open(other, "/a".into()).unwrap();
        }
        let mut tabs = Vec::new();
        let mut active = None;
        for _ in 0..2 {
            merge_terminal_tabs(&mut tabs, &mut active, &manager, &group, false);
            assert_eq!(tabs.len(), 2);
            assert_eq!(tabs[0].title, "Shell");
            assert_eq!(tabs[1].title, "Shell");
            assert_eq!(
                tabs[0].kind,
                WorkbenchTabKind::Terminal {
                    session_id: first.id
                }
            );
            assert_eq!(
                tabs[1].kind,
                WorkbenchTabKind::Terminal {
                    session_id: second.id
                }
            );
            assert_eq!(active.as_ref(), Some(&tabs[1].id));
        }
        manager.close(second.id);
        merge_terminal_tabs(&mut tabs, &mut active, &manager, &group, false);
        assert_eq!(tabs.len(), 1);
        assert_eq!(active.as_ref(), Some(&tabs[0].id));
        merge_terminal_tabs(&mut tabs, &mut active, &manager, &group, true);
        assert!(tabs.is_empty() && active.is_none());
    }

    #[test]
    fn late_terminal_restore_preserves_new_tab_selection() {
        let mut manager = Manager::default();
        let group = Group("local".into(), "/a".into());
        let shell = manager.open(group.clone(), "/a".into()).unwrap();
        let mut tabs = vec![WorkbenchTab {
            id: "new".into(),
            title: "新标签页".into(),
            kind: WorkbenchTabKind::NewTab,
        }];
        let mut active = Some(tabs[0].id.clone());
        merge_terminal_tabs(&mut tabs, &mut active, &manager, &group, false);
        assert_eq!(active.as_deref(), Some("new"));
        assert_eq!(tabs.len(), 2);
        assert_eq!(
            tabs[1].kind,
            WorkbenchTabKind::Terminal {
                session_id: shell.id
            }
        );
    }

    #[test]
    fn extracts_markdown_parent_directory_across_posix_and_windows_paths() {
        assert_eq!(
            markdown_parent_dir("/Users/dev/tuka/docs/architecture.md").as_deref(),
            Some("/Users/dev/tuka/docs")
        );
        assert_eq!(
            markdown_parent_dir("docs/architecture.md").as_deref(),
            Some("docs")
        );
        assert_eq!(markdown_parent_dir("README.md"), None);
        assert_eq!(markdown_parent_dir("/README.md").as_deref(), Some("/"));
        assert_eq!(
            markdown_parent_dir(r"C:\repo\docs\guide.md").as_deref(),
            Some(r"C:\repo\docs")
        );
        assert_eq!(markdown_parent_dir(r"C:\README.md").as_deref(), Some("C:/"));
    }

    #[test]
    fn workspace_root_cache_matches_most_specific_root_and_invalidates_on_root_change() {
        let mut cache = WorkspaceRootCache::default();
        let roots = vec!["/srv/repo".to_string(), "/srv/repo/sub".to_string()];
        assert_eq!(
            cache
                .resolve(false, &roots, "/srv/repo/sub/docs/guide.md")
                .as_deref(),
            Some("/srv/repo/sub")
        );
        // Repeated lookup hits cache without changing result.
        assert_eq!(
            cache
                .resolve(false, &roots, "/srv/repo/sub/docs/guide.md")
                .as_deref(),
            Some("/srv/repo/sub")
        );
        assert_eq!(cache.resolve(false, &roots, "/other/file.md"), None);
        // Root change invalidates cached entries.
        let new_roots = vec!["/srv/repo".to_string()];
        assert_eq!(
            cache
                .resolve(false, &new_roots, "/srv/repo/sub/docs/guide.md")
                .as_deref(),
            Some("/srv/repo")
        );
    }

    #[test]
    fn git_rename_shows_both_paths_and_accepts_legacy_status() {
        let renamed = serde_json::from_str(
            r#"{"status":"R","originalPath":"old/sub","path":"new/sub","staged":true}"#,
        )
        .unwrap();
        assert_eq!(
            super::git_change_labels(&renamed),
            ("new/sub", "原路径 old/sub".into())
        );
        let legacy = serde_json::from_str(r#"{"status":"R","path":"new/sub"}"#).unwrap();
        assert_eq!(super::git_change_labels(&legacy), ("sub", "new".into()));
    }

    #[test]
    fn formats_submodule_pointer_badge_and_counts_repo_changes() {
        use super::{format_submodule_pointer_badge, total_git_change_count};
        use crate::api::types::{
            GitFileChange, GitRepoStatus, GitSubmodulePointerChange, WorkspaceGitStatus,
        };

        assert_eq!(
            format_submodule_pointer_badge(&GitSubmodulePointerChange {
                old_sha: "a1b2c3d".into(),
                new_sha: "e4f5g6h".into(),
                worktree_sha: String::new(),
                staged: false,
            }),
            "a1b2c3d→e4f5g6h"
        );
        assert_eq!(
            format_submodule_pointer_badge(&GitSubmodulePointerChange {
                old_sha: String::new(),
                new_sha: "e4f5g6h".into(),
                worktree_sha: String::new(),
                staged: true,
            }),
            "+e4f5g6h"
        );

        let mixed: GitSubmodulePointerChange = serde_json::from_str(
            r#"{"oldSha":"aaaaaaa","newSha":"bbbbbbb","staged":true,"worktreeSha":"aaaaaaa"}"#,
        )
        .unwrap();
        assert_eq!(
            format_submodule_pointer_badge(&mixed),
            "aaaaaaa→bbbbbbb→aaaaaaa"
        );

        let status = WorkspaceGitStatus {
            is_repo: true,
            root: "/ws".into(),
            branch: "main".into(),
            repos: vec![
                GitRepoStatus {
                    name: "ws".into(),
                    root: "/ws".into(),
                    branch: "main".into(),
                    files: vec![GitFileChange {
                        path: "README.md".into(),
                        status: "M".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                GitRepoStatus {
                    name: "sub_a".into(),
                    root: "/ws/sub_a".into(),
                    branch: "detached@e4f5g6h".into(),
                    is_submodule: true,
                    parent_root: "/ws".into(),
                    submodule_rel_path: "sub_a".into(),
                    pointer_change: Some(GitSubmodulePointerChange {
                        old_sha: "a1b2c3d".into(),
                        new_sha: "e4f5g6h".into(),
                        worktree_sha: String::new(),
                        staged: false,
                    }),
                    ..Default::default()
                },
                GitRepoStatus {
                    name: "sub_b".into(),
                    root: "/ws/sub_b".into(),
                    branch: "feat".into(),
                    is_submodule: true,
                    parent_root: "/ws".into(),
                    submodule_rel_path: "sub_b".into(),
                    files: vec![
                        GitFileChange {
                            path: "a.go".into(),
                            status: "M".into(),
                            ..Default::default()
                        },
                        GitFileChange {
                            path: "b.go".into(),
                            status: "?".into(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(total_git_change_count(&status), 4);
    }

    #[derive(Clone, Default)]
    struct TestWorkbenchHarness {
        tabs: Vec<WorkbenchTab>,
        active_tab_id: Option<String>,
        workbench_open: bool,
        workbench_expanded: bool,
        overview_open: bool,
        displaced_terminals: HashSet<u64>,
        parked_sessions: HashMap<String, ParkedSessionTabs>,
        park_seq: u64,
        project_scope: String,
        session_id: String,
        plan_notes: HashSet<String>,
        side_chat_parents: HashMap<String, String>,
        valid_plans: HashMap<String, HashSet<String>>,
    }

    impl TestWorkbenchHarness {
        fn switch_to(&mut self, scope: &str, sid: &str) -> WorkbenchTransitionOutcome {
            let prev_scope = self.project_scope.clone();
            let prev_sid = self.session_id.clone();
            let project_changed = !prev_scope.is_empty() && prev_scope != scope;
            let session_changed = prev_sid != sid;
            self.project_scope = scope.to_string();
            self.session_id = sid.to_string();
            let mut state = WorkbenchContextState {
                tabs: &mut self.tabs,
                active_tab_id: &mut self.active_tab_id,
                workbench_open: &mut self.workbench_open,
                workbench_expanded: &mut self.workbench_expanded,
                overview_open: self.overview_open,
                displaced_terminals: &mut self.displaced_terminals,
                parked_sessions: &mut self.parked_sessions,
                park_seq: &mut self.park_seq,
            };
            let outcome = transition_workbench_context(
                &mut state,
                &prev_sid,
                sid,
                project_changed,
                session_changed,
                |key| self.plan_notes.contains(key),
                |key, parent| {
                    self.side_chat_parents
                        .get(key)
                        .is_some_and(|p| p == parent)
                },
                |key| {
                    self.valid_plans
                        .get(sid)
                        .is_some_and(|keys| keys.contains(key))
                },
            );
            if session_changed {
                self.plan_notes.clear();
                for (key, note_open) in &outcome.restored_plans {
                    if *note_open {
                        self.plan_notes.insert(key.clone());
                    }
                }
            }
            outcome
        }
    }

    #[test]
    fn switching_sessions_and_returning_restores_side_chat_plan_and_subagent_tabs() {
        let mut h = TestWorkbenchHarness {
            project_scope: "projA\0/a".into(),
            session_id: "A1".into(),
            workbench_open: true,
            workbench_expanded: true,
            ..Default::default()
        };
        h.side_chat_parents.insert("sc1".into(), "A1".into());
        h.plan_notes.insert("plan-1".into());
        h.valid_plans
            .entry("A1".into())
            .or_default()
            .insert("plan-1".into());
        h.tabs = vec![
            WorkbenchTab {
                id: "wb-side-1".into(),
                title: "侧边讨论".into(),
                kind: WorkbenchTabKind::SideChat { key: "sc1".into() },
            },
            WorkbenchTab {
                id: "wb-plan-2".into(),
                title: "方案".into(),
                kind: WorkbenchTabKind::PlanArtifact {
                    key: "plan-1".into(),
                },
            },
            WorkbenchTab {
                id: "wb-agent-3".into(),
                title: "Browser".into(),
                kind: WorkbenchTabKind::Subagent {
                    session_id: "A1".into(),
                    invocation_id: "inv-1".into(),
                    call_id: "call-1".into(),
                    agent: super::SubagentKind::Browser,
                },
            },
        ];
        h.active_tab_id = Some("wb-side-1".into());

        // Switch to A2 (no tabs): workbench collapses and A1's tabs are parked.
        h.switch_to("projA\0/a", "A2");
        assert!(h.tabs.is_empty());
        assert!(!h.workbench_open);
        assert!(!h.workbench_expanded);
        assert!(h.parked_sessions.contains_key("A1"));

        // Hop through A3 without losing A1's parked tabs.
        h.switch_to("projA\0/a", "A3");
        assert!(h.tabs.is_empty());
        assert!(!h.workbench_open);
        assert!(h.parked_sessions.contains_key("A1"));

        // Switch back to A1: tabs, active side chat, expanded state, and plan note restore.
        let out = h.switch_to("projA\0/a", "A1");
        assert!(h.workbench_open);
        assert!(h.workbench_expanded);
        assert_eq!(h.active_tab_id.as_deref(), Some("wb-side-1"));
        assert_eq!(h.tabs.len(), 3);
        assert!(h.plan_notes.contains("plan-1"));
        assert!(out.visibility_changed);
        assert!(out.scroll_active);
    }

    #[test]
    fn coding_tabs_focus_by_parent_call_and_restore_independently() {
        let mut h = TestWorkbenchHarness {
            project_scope: "proj".into(),
            session_id: "A".into(),
            workbench_open: true,
            ..Default::default()
        };
        for call in ["one", "two", "one"] {
            let kind = WorkbenchTabKind::Subagent {
                session_id: "A".into(), invocation_id: "inv".into(), call_id: call.into(),
                agent: super::SubagentKind::Coding,
            };
            if !h.tabs.iter().any(|tab| tab.kind.shares_agent_tab(&kind)) {
                h.tabs.push(WorkbenchTab { id: call.into(), title: "编码子代理".into(), kind });
            }
            h.active_tab_id = Some(call.into());
        }
        assert_eq!(h.tabs.len(), 2);
        let key = h.tabs[0].kind.coding_key().unwrap();
        h.switch_to("proj", "B");
        assert!(h.tabs.is_empty());
        assert_eq!(h.parked_sessions["A"].tabs.len(), 2);
        let out = h.switch_to("proj", "A");
        assert_eq!(out.active_subagent, Some(key));
        assert_eq!(h.tabs.len(), 2);
        assert_eq!(h.active_tab_id.as_deref(), Some("one"));
    }

    #[test]
    fn manually_collapsed_side_chat_stays_collapsed_on_session_return() {
        let mut h = TestWorkbenchHarness {
            project_scope: "projA\0/a".into(),
            session_id: "A1".into(),
            workbench_open: false,
            ..Default::default()
        };
        h.side_chat_parents.insert("sc1".into(), "A1".into());
        h.tabs = vec![WorkbenchTab {
            id: "wb-side-1".into(),
            title: "侧边讨论".into(),
            kind: WorkbenchTabKind::SideChat { key: "sc1".into() },
        }];
        h.active_tab_id = Some("wb-side-1".into());

        h.switch_to("projA\0/a", "A2");
        assert!(h.tabs.is_empty());
        assert!(!h.workbench_open);

        h.switch_to("projA\0/a", "A1");
        assert_eq!(h.tabs.len(), 1);
        assert_eq!(h.active_tab_id.as_deref(), Some("wb-side-1"));
        assert!(
            !h.workbench_open,
            "user-collapsed workbench must stay closed"
        );
    }

    #[test]
    fn returning_to_session_restores_its_own_pane_visibility_and_expansion() {
        for (open, expanded, other_expanded) in [
            (false, false, true),
            (true, false, true),
            (true, true, false),
        ] {
            let mut h = TestWorkbenchHarness::default();
            for (sid, key) in [("A", "side-a"), ("B", "side-b")] {
                h.switch_to("project", sid);
                h.side_chat_parents.insert(key.into(), sid.into());
                h.tabs.push(WorkbenchTab {
                    id: key.into(),
                    title: key.into(),
                    kind: WorkbenchTabKind::SideChat { key: key.into() },
                });
                h.active_tab_id = Some(key.into());
                h.workbench_open = sid == "B" || open;
                h.workbench_expanded = if sid == "B" { other_expanded } else { expanded };
            }
            let outcome = h.switch_to("project", "A");
            assert_eq!(h.active_tab_id.as_deref(), Some("side-a"));
            assert_eq!(h.workbench_open, open);
            assert_eq!(h.workbench_expanded, expanded);
            assert_eq!(outcome.visibility_changed, !open);
        }
    }

    #[test]
    fn same_project_terminal_stays_open_while_side_chat_parks_and_restores_focus() {
        let mut h = TestWorkbenchHarness {
            project_scope: "projA\0/a".into(),
            session_id: "A1".into(),
            workbench_open: true,
            ..Default::default()
        };
        h.side_chat_parents.insert("sc1".into(), "A1".into());
        h.tabs = vec![
            WorkbenchTab::terminal(7, "Shell".into()),
            WorkbenchTab {
                id: "wb-side-1".into(),
                title: "侧边讨论".into(),
                kind: WorkbenchTabKind::SideChat { key: "sc1".into() },
            },
        ];
        h.active_tab_id = Some("wb-side-1".into());

        // Switching to A2 keeps Terminal open and falls back to it.
        let to_a2 = h.switch_to("projA\0/a", "A2");
        assert!(h.workbench_open);
        assert_eq!(h.tabs.len(), 1);
        assert_eq!(h.active_tab_id.as_deref(), Some("wb-term-7"));
        assert_eq!(to_a2.active_terminal_fallback, Some(7));

        // Returning to A1 restores SideChat and selects it again.
        let to_a1 = h.switch_to("projA\0/a", "A1");
        assert!(h.workbench_open);
        assert_eq!(h.tabs.len(), 2);
        assert_eq!(h.active_tab_id.as_deref(), Some("wb-side-1"));
        assert!(to_a1.detach_terminal);
    }

    #[test]
    fn cross_project_switch_drops_project_tabs_but_restores_session_side_chat() {
        let mut h = TestWorkbenchHarness {
            project_scope: "projA\0/a".into(),
            session_id: "A1".into(),
            workbench_open: true,
            ..Default::default()
        };
        h.side_chat_parents.insert("sc1".into(), "A1".into());
        h.tabs = vec![
            WorkbenchTab {
                id: "wb-md-1".into(),
                title: "README.md".into(),
                kind: WorkbenchTabKind::Markdown {
                    path: "README.md".into(),
                },
            },
            WorkbenchTab {
                id: "wb-diff-2".into(),
                title: "lib.rs".into(),
                kind: WorkbenchTabKind::GitDiff {
                    repo_root: "/a".into(),
                    path: "src/lib.rs".into(),
                    preview: false,
                },
            },
            WorkbenchTab {
                id: "wb-side-3".into(),
                title: "侧边讨论".into(),
                kind: WorkbenchTabKind::SideChat { key: "sc1".into() },
            },
        ];
        h.active_tab_id = Some("wb-side-3".into());

        h.switch_to("projB\0/b", "B1");
        assert!(h.tabs.is_empty());
        assert!(!h.workbench_open);

        h.switch_to("projA\0/a", "A1");
        assert!(h.workbench_open);
        assert_eq!(h.active_tab_id.as_deref(), Some("wb-side-3"));
        assert_eq!(h.tabs.len(), 1);
        assert_eq!(
            h.tabs[0].kind,
            WorkbenchTabKind::SideChat { key: "sc1".into() }
        );
    }

    #[test]
    fn cross_project_return_keeps_displaced_terminal_priority_over_background_side_chat() {
        use crate::terminal::{Group, Manager};

        let mut manager = Manager::default();
        let group_a = Group("local".into(), "/a".into());
        let shell = manager.open(group_a.clone(), "/a".into()).unwrap();

        let mut h = TestWorkbenchHarness {
            project_scope: "projA\0/a".into(),
            session_id: "A1".into(),
            workbench_open: true,
            ..Default::default()
        };
        h.side_chat_parents.insert("sc1".into(), "A1".into());
        h.tabs = vec![
            WorkbenchTab::terminal(shell.id, "Shell".into()),
            WorkbenchTab {
                id: "wb-side-1".into(),
                title: "侧边讨论".into(),
                kind: WorkbenchTabKind::SideChat { key: "sc1".into() },
            },
        ];
        h.active_tab_id = Some(format!("wb-term-{}", shell.id));

        h.switch_to("projB\0/b", "B1");
        assert!(h.tabs.is_empty());
        assert!(!h.workbench_open);
        assert!(h.displaced_terminals.contains(&shell.id));

        for other_terminal_open in [false, true] {
            let mut h = h.clone();
            if other_terminal_open {
                let other = WorkbenchTab::terminal(999, "Other".into());
                h.active_tab_id = Some(other.id.clone());
                h.tabs.push(other);
                h.workbench_open = true;
            }
            // Defer selection until the destination project's terminals are merged.
            h.switch_to("projA\0/a", "A1");
            assert_eq!(h.tabs.len(), 1);
            assert!(h.active_tab_id.is_none());
            assert!(!h.workbench_open);
            merge_terminal_tabs(&mut h.tabs, &mut h.active_tab_id, &manager, &group_a, false);
            assert_eq!(h.tabs.len(), 2);
            assert_eq!(
                active_terminal_in(&h.tabs, h.active_tab_id.as_deref()),
                Some(shell.id)
            );
            assert!(h.displaced_terminals.contains(&shell.id));
        }
    }

    #[test]
    fn parked_side_chat_rekey_and_purge_keep_state_consistent() {
        let mut h = TestWorkbenchHarness {
            project_scope: "projA\0/a".into(),
            session_id: "A1".into(),
            workbench_open: true,
            ..Default::default()
        };
        h.side_chat_parents.insert("draft-1".into(), "A1".into());
        h.tabs = vec![WorkbenchTab {
            id: "wb-side-1".into(),
            title: "新侧边会话".into(),
            kind: WorkbenchTabKind::SideChat {
                key: "draft-1".into(),
            },
        }];
        h.active_tab_id = Some("wb-side-1".into());

        // User switches away while create_side_chat is in flight, then server returns sid-99.
        h.switch_to("projA\0/a", "A2");
        h.side_chat_parents.remove("draft-1");
        h.side_chat_parents.insert("sid-99".into(), "A1".into());
        rekey_side_chat_in_maps(&mut h.tabs, &mut h.parked_sessions, "draft-1", "sid-99");

        h.switch_to("projA\0/a", "A1");
        assert!(h.workbench_open);
        assert_eq!(
            h.tabs[0].kind,
            WorkbenchTabKind::SideChat {
                key: "sid-99".into()
            }
        );

        // Switch away again, delete sid-99 remotely, and confirm A1 no longer reopens it.
        h.switch_to("projA\0/a", "A2");
        h.side_chat_parents.remove("sid-99");
        purge_side_chat_in_parked(&mut h.parked_sessions, "sid-99");
        assert!(!h.parked_sessions.contains_key("A1"));

        h.switch_to("projA\0/a", "A1");
        assert!(h.tabs.is_empty());
        assert!(!h.workbench_open);
    }

    #[test]
    fn side_chat_subagent_tab_parks_restores_and_purges_with_side_chat() {
        let mut h = TestWorkbenchHarness {
            project_scope: "projA\0/a".into(),
            session_id: "A1".into(),
            workbench_open: true,
            ..Default::default()
        };
        h.side_chat_parents.insert("sc-1".into(), "A1".into());
        h.tabs = vec![
            WorkbenchTab {
                id: "wb-side-1".into(),
                title: "侧边会话".into(),
                kind: WorkbenchTabKind::SideChat {
                    key: "sc-1".into(),
                },
            },
            WorkbenchTab {
                id: "wb-agent-1".into(),
                title: "浏览器子代理".into(),
                kind: WorkbenchTabKind::Subagent {
                    session_id: "sc-1".into(),
                    invocation_id: "inv-1".into(),
                    call_id: "call-1".into(),
                    agent: super::SubagentKind::Browser,
                },
            },
        ];
        h.active_tab_id = Some("wb-agent-1".into());
        assert_eq!(h.tabs[0].kind.chat_source(), Some("sc-1"));
        assert_eq!(h.tabs[1].kind.chat_source(), Some("sc-1"));

        // Switching to another main session parks both the side chat and its subagent tab.
        h.switch_to("projA\0/a", "A2");
        assert!(h.tabs.is_empty());
        assert_eq!(h.parked_sessions["A1"].tabs.len(), 2);

        // Returning to A1 restores the subagent tab belonging to A1's side chat.
        h.switch_to("projA\0/a", "A1");
        assert_eq!(h.tabs.len(), 2);
        assert_eq!(h.active_tab_id.as_deref(), Some("wb-agent-1"));

        // Switching away and purging sc-1 removes both tabs from parked state.
        h.switch_to("projA\0/a", "A2");
        h.side_chat_parents.remove("sc-1");
        purge_side_chat_in_parked(&mut h.parked_sessions, "sc-1");
        assert!(!h.parked_sessions.contains_key("A1"));
    }

    #[test]
    fn async_task_tab_title_distinguishes_background_tools() {
        assert_eq!(
            super::format_async_task_tab_title(Some("shell"), "eac94c1234"),
            "后台命令 #eac94c"
        );
        assert_eq!(
            super::format_async_task_tab_title(Some("bash_session"), "eac94c1234"),
            "后台命令 #eac94c"
        );
        assert_eq!(
            super::format_async_task_tab_title(Some("browser_agent"), "eac94c1234"),
            "后台浏览器 #eac94c"
        );
        assert_eq!(
            super::format_async_task_tab_title(Some("computer_agent"), "eac94c1234"),
            "后台桌面 #eac94c"
        );
        assert_eq!(
            super::format_async_task_tab_title(None, "eac94c1234"),
            "后台任务 #eac94c"
        );
    }

    #[test]
    fn async_tasks_landing_tab_follows_project_while_detail_tab_parks_per_session() {
        let mut h = TestWorkbenchHarness {
            project_scope: "projA\0/a".into(),
            session_id: "A1".into(),
            workbench_open: true,
            ..Default::default()
        };
        h.tabs = vec![
            WorkbenchTab {
                id: "wb-tasks-1".into(),
                title: "后台任务".into(),
                kind: WorkbenchTabKind::AsyncTasks,
            },
            WorkbenchTab {
                id: "wb-async-2".into(),
                title: "后台命令 #111111".into(),
                kind: WorkbenchTabKind::AsyncTask {
                    session_id: "A1".into(),
                    task_id: "111111aa".into(),
                    preview: true,
                },
            },
        ];
        h.active_tab_id = Some("wb-async-2".into());

        // Switching sessions within the same project keeps the AsyncTasks landing tab
        // and parks A1's AsyncTask detail tab.
        h.switch_to("projA\0/a", "A2");
        assert!(h.workbench_open);
        assert_eq!(h.tabs.len(), 1);
        assert_eq!(h.tabs[0].kind, WorkbenchTabKind::AsyncTasks);
        assert_eq!(h.active_tab_id.as_deref(), Some("wb-tasks-1"));
        assert_eq!(h.parked_sessions["A1"].tabs.len(), 1);

        // Returning to A1 restores the parked detail tab and makes it active again.
        h.switch_to("projA\0/a", "A1");
        assert!(h.workbench_open);
        assert_eq!(h.tabs.len(), 2);
        assert_eq!(h.active_tab_id.as_deref(), Some("wb-async-2"));

        // Switching projects drops AsyncTasks (like GitChanges) and parks A1's detail tab.
        h.switch_to("projB\0/b", "B1");
        assert!(h.tabs.is_empty());
        assert!(!h.workbench_open);
        assert_eq!(h.parked_sessions["A1"].tabs.len(), 1);
    }

    #[test]
    fn shell_task_tab_parks_and_restores_per_session() {
        let mut h = TestWorkbenchHarness {
            project_scope: "projA\0/a".into(),
            session_id: "A1".into(),
            workbench_open: true,
            ..Default::default()
        };
        h.tabs = vec![WorkbenchTab {
            id: "wb-shell-1".into(),
            title: "前台命令".into(),
            kind: WorkbenchTabKind::ShellTask {
                session_id: "A1".into(),
                invocation_id: "inv-1".into(),
                call_id: "call-1".into(),
            },
        }];
        h.active_tab_id = Some("wb-shell-1".into());
        assert_eq!(h.tabs[0].kind.chat_source(), Some("A1"));

        h.switch_to("projA\0/a", "A2");
        assert!(h.tabs.is_empty());
        assert_eq!(h.parked_sessions["A1"].tabs.len(), 1);

        h.switch_to("projA\0/a", "A1");
        assert_eq!(h.tabs.len(), 1);
        assert_eq!(h.active_tab_id.as_deref(), Some("wb-shell-1"));
    }

    #[test]
    fn inactive_shell_promotion_preserves_the_visible_preview() {
        let mut tabs = vec![
            WorkbenchTab {
                id: "a".into(),
                title: "Shell".into(),
                kind: WorkbenchTabKind::ShellTask {
                    session_id: "main".into(),
                    invocation_id: "inv".into(),
                    call_id: "call".into(),
                },
            },
            WorkbenchTab {
                id: "b".into(),
                title: "Task B".into(),
                kind: WorkbenchTabKind::AsyncTask {
                    session_id: "main".into(),
                    task_id: "task-b".into(),
                    preview: true,
                },
            },
        ];
        let mut active = Some("b".to_string());
        let visible = tabs[1].clone();
        assert!(promote_shell_tab_in_tabs(
            &mut tabs,
            &mut active,
            "main",
            "inv",
            "call",
            "task-a",
            "Task A".into(),
        ));
        assert_eq!(active.as_deref(), Some("b"));
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[1].id, visible.id);
        assert_eq!(tabs[1].kind, visible.kind);
        assert_eq!(tabs[1].title, visible.title);
        assert!(matches!(&tabs[0].kind, WorkbenchTabKind::AsyncTask {
            task_id, preview: false, ..
        } if task_id == "task-a"));
    }

    #[test]
    fn side_shell_promotion_retains_owner_across_switch_and_purge() {
        let mut h = TestWorkbenchHarness {
            project_scope: "projA".into(),
            session_id: "main".into(),
            workbench_open: true,
            ..Default::default()
        };
        h.side_chat_parents.insert("side".into(), "main".into());
        h.tabs.push(WorkbenchTab {
            id: "shell".into(),
            title: "Shell".into(),
            kind: WorkbenchTabKind::ShellTask {
                session_id: "side".into(),
                invocation_id: "inv".into(),
                call_id: "call".into(),
            },
        });
        h.active_tab_id = Some("shell".into());
        let mut side = super::SessionViewModel::new("side");
        let events: Vec<crate::api::types::EventView> = serde_json::from_value(serde_json::json!([
            {"id":"e1", "author":"agent", "invocationId":"inv", "parts":[
                {"type":"tool_call", "name":"shell", "callId":"call"}
            ]},
            {"id":"e2", "author":"agent", "invocationId":"inv", "parts":[
                {"type":"tool_result", "name":"shell", "callId":"call",
                 "result":{"task_id":"bg","background":true,"completed":false,"status":"running"}}
            ]}
        ]))
        .unwrap();
        side.apply_event(&events[0]);
        assert!(h.tabs[0].kind.shell_promotion(&side).is_none());
        side.apply_event(&events[1]);
        // The tool invocation has returned, but its process is still running.
        assert!(side.tool_call("inv", "call").unwrap().completed);
        let mut main = super::SessionViewModel::new("main");
        main.apply_events(&events);
        assert!(h.tabs[0].kind.shell_promotion(&main).is_none());
        let (inv, call, task) = h.tabs[0].kind.shell_promotion(&side).unwrap();
        assert!(promote_shell_tab_in_tabs(
            &mut h.tabs,
            &mut h.active_tab_id,
            &side.session_id,
            &inv,
            &call,
            &task,
            "Task".into(),
        ));
        h.switch_to("projA", "other");
        assert!(h.tabs.is_empty());
        h.switch_to("projA", "main");
        assert_eq!(h.active_tab_id.as_deref(), Some("shell"));
        assert_eq!(h.tabs[0].kind.chat_source(), Some("side"));
        assert!(matches!(&h.tabs[0].kind, WorkbenchTabKind::AsyncTask {
            session_id, task_id, ..
        } if session_id == "side" && task_id == "bg"));
        h.switch_to("projA", "other");
        purge_side_chat_in_parked(&mut h.parked_sessions, "side");
        assert!(!h.parked_sessions.contains_key("main"));
    }

    #[test]
    fn promote_shell_tab_in_tabs_covers_in_place_preview_and_existing_cases() {
        // Case 1: In-place conversion when no AsyncTask tab exists yet.
        let mut tabs = vec![WorkbenchTab {
            id: "wb-shell-1".into(),
            title: "前台命令".into(),
            kind: WorkbenchTabKind::ShellTask {
                session_id: "A1".into(),
                invocation_id: "inv-1".into(),
                call_id: "call-1".into(),
            },
        }];
        let mut active = Some("wb-shell-1".to_string());
        assert!(promote_shell_tab_in_tabs(
            &mut tabs,
            &mut active,
            "A1",
            "inv-1",
            "call-1",
            "abcdef1234",
            "后台命令 #abcdef".into(),
        ));
        assert_eq!(tabs.len(), 1);
        assert_eq!(active.as_deref(), Some("wb-shell-1"));
        assert_eq!(tabs[0].title, "后台命令 #abcdef");
        assert_eq!(
            tabs[0].kind,
            WorkbenchTabKind::AsyncTask {
                session_id: "A1".into(),
                task_id: "abcdef1234".into(),
                preview: true,
            }
        );

        // Case 2: Reuses existing preview AsyncTask tab instead of duplicating.
        let mut tabs = vec![
            WorkbenchTab {
                id: "wb-async-1".into(),
                title: "后台命令 #old".into(),
                kind: WorkbenchTabKind::AsyncTask {
                    session_id: "A1".into(),
                    task_id: "old-task".into(),
                    preview: true,
                },
            },
            WorkbenchTab {
                id: "wb-shell-2".into(),
                title: "前台命令".into(),
                kind: WorkbenchTabKind::ShellTask {
                    session_id: "A1".into(),
                    invocation_id: "inv-2".into(),
                    call_id: "call-2".into(),
                },
            },
        ];
        let mut active = Some("wb-shell-2".to_string());
        assert!(promote_shell_tab_in_tabs(
            &mut tabs,
            &mut active,
            "A1",
            "inv-2",
            "call-2",
            "new-task",
            "后台命令 #new-ta".into(),
        ));
        assert_eq!(tabs.len(), 1);
        assert_eq!(active.as_deref(), Some("wb-async-1"));
        assert_eq!(
            tabs[0].kind,
            WorkbenchTabKind::AsyncTask {
                session_id: "A1".into(),
                task_id: "new-task".into(),
                preview: true,
            }
        );

        // Case 3: Exact AsyncTask tab already open; inactive ShellTask closes without stealing focus.
        let mut tabs = vec![
            WorkbenchTab {
                id: "wb-ctx-1".into(),
                title: "上下文".into(),
                kind: WorkbenchTabKind::Context,
            },
            WorkbenchTab {
                id: "wb-async-9".into(),
                title: "后台命令 #999999".into(),
                kind: WorkbenchTabKind::AsyncTask {
                    session_id: "A1".into(),
                    task_id: "999999".into(),
                    preview: false,
                },
            },
            WorkbenchTab {
                id: "wb-shell-3".into(),
                title: "前台命令".into(),
                kind: WorkbenchTabKind::ShellTask {
                    session_id: "A1".into(),
                    invocation_id: "inv-3".into(),
                    call_id: "call-3".into(),
                },
            },
        ];
        let mut active = Some("wb-ctx-1".to_string());
        assert!(promote_shell_tab_in_tabs(
            &mut tabs,
            &mut active,
            "A1",
            "inv-3",
            "call-3",
            "999999",
            "后台命令 #999999".into(),
        ));
        assert_eq!(tabs.len(), 2);
        assert_eq!(active.as_deref(), Some("wb-ctx-1"));
    }
}
