use super::*;
use crate::markdown::incremental::IncrementalMarkdownDoc;
use crate::state::session_vm::SessionViewModel;
use crate::ui::markdown_view::{
    is_markdown_file_path, render_markdown_doc, render_markdown_doc_with_base,
};
use crate::ui::selectable_text::{TimelineSelection, selectable_text, with_surface_selection};
use gpui::{Bounds, MouseMoveEvent, MouseUpEvent, Pixels, canvas};
use std::cell::{Cell, RefCell};

mod reopen;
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
        is_browser: bool,
    },
    GitChanges,
    GitDiff {
        repo_root: String,
        path: String,
        preview: bool,
    },
    Context,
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

#[derive(Clone)]
struct SideChatDraft {
    session_id: Option<String>,
    fork_turn_count: i32,
    text: String,
}

pub(super) struct SideChatTabState {
    pub(super) key: String,
    pub(super) session_id: Option<String>,
    pub(super) parent_session_id: String,
    pub(super) title: String,
    pub(super) fork_turn_count: i32,
    pub(super) vm: SessionViewModel,
    pub(super) composer: Entity<TextareaState>,
    pub(super) _composer_sub: Subscription,
    pub(super) pending_user_message: Option<String>,
    pub(super) loading: bool,
    pub(super) running: bool,
    // A reopened tab can observe a running session without owning its SSE stream.
    pub(super) owns_stream: bool,
    pub(super) cancelling: bool,
    pub(super) error: Option<String>,
    pub(super) request_gen: u64,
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
    pub(super) restoring: bool,
    pub(super) tab_bar_scroll: ScrollHandle,
    pub(super) next_tab_seq: u64,
    pub(super) collapsed_git_repos: HashSet<String>,
    pub(super) project_scope: String,
    pub(super) side_chats_parent: String,
    pub(super) side_chats: Vec<SideChatListItem>,
    pub(super) side_chats_loading: bool,
    pub(super) side_chats_request: u64,
    pub(super) side_chat_tabs: HashMap<String, SideChatTabState>,
    pub(super) markdown_tabs: HashMap<String, MarkdownTabState>,
    pub(super) plan_tabs: HashMap<String, PlanTabState>,
    pub(super) diff_cache: HashMap<(String, String), DiffTabCache>,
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
            restoring: false,
            tab_bar_scroll: ScrollHandle::new(),
            next_tab_seq: 1,
            collapsed_git_repos: HashSet::new(),
            project_scope: String::new(),
            side_chats_parent: String::new(),
            side_chats: Vec::new(),
            side_chats_loading: false,
            side_chats_request: 0,
            side_chat_tabs: HashMap::new(),
            markdown_tabs: HashMap::new(),
            plan_tabs: HashMap::new(),
            diff_cache: HashMap::new(),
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

    pub(super) fn active_side_chat_key(&self) -> Option<String> {
        match &self.active_tab()?.kind {
            WorkbenchTabKind::SideChat { key } => Some(key.clone()),
            _ => None,
        }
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
            &self.workspace_context.roots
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
            self.sync_inspector_visible_compat();
            self.restore_focus_after_inspector_hide(window, cx);
        } else {
            self.ensure_workbench_responsive();
            if self.right_wb.tabs.is_empty() {
                self.open_new_workbench_tab(window, cx);
                return;
            }
            if let Some(WorkbenchTabKind::Terminal { session_id }) =
                self.right_wb.active_tab().map(|t| t.kind.clone())
            {
                if let (Some(m), Ok(r)) = (Self::terminal_manager(cx), self.terminal_route()) {
                    let g = r.group.clone();
                    let mut m = m.borrow_mut();
                    if m.get(session_id).is_some_and(|s| !s.closed() && s.group == g) {
                        let l = m.layouts.entry(g).or_default();
                        l.expanded = true;
                        l.active = Some(session_id);
                    }
                }
            }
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
            _ => {
                self.terminal.detach(cx);
                self.right_wb.focus_handle.focus(window, cx);
            }
        }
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
                    } else if !st.running {
                        st.vm = SessionViewModel::default();
                    }
                }
            }
            WorkbenchTabKind::Subagent {
                session_id,
                invocation_id,
                call_id,
                ..
            } => {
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
            _ => {}
        }
        if self.right_wb.tabs.is_empty() {
            self.right_wb.active_tab_id = None;
            self.right_wb.workbench_open = false;
            self.right_wb.workbench_expanded = false;
            self.right_wb.overview_open = false;
            self.right_wb.clear_selection_tracker();
            self.terminal.detach(cx);
            self.sync_inspector_visible_compat();
            self.restore_focus_after_inspector_hide(window, cx);
        } else if self.right_wb.active_tab_id.as_deref() == Some(&removed.id) {
            let next_idx = idx.saturating_sub(1).min(self.right_wb.tabs.len() - 1);
            let next_id = self.right_wb.tabs[next_idx].id.clone();
            self.select_workbench_tab(&next_id, window, cx);
            return;
        }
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
                &self.workspace_context.roots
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
        // instances so canonicalize, workspace-root, denied-dir, regular-file, and size
        // security checks are uniformly enforced.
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
        let is_submodule_pointer = normalized_git_repos(&self.git_status).iter().any(|r| {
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

    pub(super) fn open_subagent_workbench_tab(
        &mut self,
        session_id: String,
        invocation_id: String,
        call_id: String,
        cx: &mut Context<Self>,
    ) {
        let tc = self
            .current_vm
            .turns
            .iter()
            .flat_map(|t| &t.tool_calls)
            .find(|t| t.invocation_id == invocation_id && t.call_id == call_id);
        let is_browser = tc.is_none_or(|t| t.name == "browser_agent");
        let label = if is_browser {
            "浏览器子代理"
        } else {
            "桌面控制子代理"
        };
        let target = (session_id.clone(), invocation_id.clone(), call_id.clone());
        self.selected_agent = Some(target);

        if let Some(existing) = self.right_wb.tabs.iter().find(|t| {
            matches!(
                &t.kind,
                WorkbenchTabKind::Subagent {
                    session_id: s,
                    invocation_id: i,
                    call_id: c,
                    ..
                } if s == &session_id && i == &invocation_id && c == &call_id
            )
        }) {
            let id = existing.id.clone();
            self.ensure_workbench_responsive();
            self.right_wb.active_tab_id = Some(id);
            cx.notify();
            return;
        }
        let tab_id = self.right_wb.alloc_tab_id("agent");
        self.insert_or_replace_new_tab(WorkbenchTab {
            id: tab_id,
            title: label.to_string(),
            kind: WorkbenchTabKind::Subagent {
                session_id,
                invocation_id,
                call_id,
                is_browser,
            },
        });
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
        if self.right_wb.restoring {
            return;
        }
        let parent_id = self.current_vm.session_id.clone();
        if parent_id.is_empty() {
            self.right_wb.side_chats_parent.clear();
            self.right_wb.side_chats.clear();
            self.right_wb.side_chats_loading = false;
            return;
        }
        if self.right_wb.side_chats_parent != parent_id {
            self.right_wb.side_chats.clear();
        }
        self.right_wb.side_chats_parent = parent_id.clone();
        self.right_wb.side_chats_loading = true;
        self.right_wb.side_chats_request += 1;
        let req_id = self.right_wb.side_chats_request;
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { api.list_side_chats(&parent_id).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.right_wb.side_chats_request != req_id {
                    return;
                }
                this.right_wb.side_chats_loading = false;
                if let Ok(Ok(items)) = result {
                    this.right_wb.side_chats = items;
                }
                cx.notify();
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
        let placeholder = if draft.session_id.is_some() {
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
                cx.notify();
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        shift: false,
                        secondary: false,
                    }
                ) {
                    let eid = composer_for_sub.entity_id();
                    if let Some(key) = this
                        .right_wb
                        .side_chat_tabs
                        .iter()
                        .find(|(_, st)| st.composer.entity_id() == eid)
                        .map(|(k, _)| k.clone())
                    {
                        this.send_side_chat_message(key, window, cx);
                    }
                }
            },
        );
        SideChatTabState {
            key: key.to_owned(),
            parent_session_id: parent_session_id.to_owned(),
            title: title.to_owned(),
            loading: draft.session_id.is_some(),
            session_id: draft.session_id,
            fork_turn_count: draft.fork_turn_count,
            vm: SessionViewModel::default(),
            composer,
            _composer_sub: sub,
            pending_user_message: None,
            running: false,
            owns_stream: false,
            cancelling: false,
            error: None,
            request_gen: 0,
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
                text: if selected.trim().is_empty() {
                    String::new()
                } else {
                    format_blockquote(&selected)
                },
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
            self.load_side_chat_detail(&key, cx);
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
                    text: String::new(),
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
        self.load_side_chat_detail(&key, cx);
        composer.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn load_side_chat_detail(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(st) = self.right_wb.side_chat_tabs.get_mut(key) else {
            return;
        };
        if st.owns_stream {
            return;
        }
        let Some(sid) = st.session_id.clone() else {
            return;
        };
        st.loading = true;
        st.request_gen += 1;
        let req_gen = st.request_gen;
        let key_owned = key.to_string();
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let sid_req = sid.clone();
            let result = rt
                .spawn(async move { api.get_session(&sid_req, None).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(st) = this.right_wb.side_chat_tabs.get_mut(&key_owned) else {
                    return;
                };
                if st.request_gen != req_gen || st.owns_stream {
                    return;
                }
                st.loading = false;
                match result {
                    Ok(Ok(detail)) => {
                        st.title = detail.session.title.clone();
                        if let Some(info) = &detail.side_chat {
                            st.fork_turn_count = info.fork_turn_count;
                        }
                        st.running = detail.running;
                        if !st.running {
                            st.cancelling = false;
                        }
                        st.pending_user_message = None;
                        if let Some(err) = detail
                            .last_run_error
                            .as_ref()
                            .filter(|e| !e.message.trim().is_empty())
                        {
                            st.error = Some(err.message.clone());
                        }
                        st.vm = SessionViewModel::from_replay(
                            detail.session.id.clone(),
                            detail.session.title.clone(),
                            detail.session.model.clone(),
                            detail.session.source.clone(),
                            detail.running,
                            &detail.events,
                        );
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
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn can_send_side_chat(&self, st: &SideChatTabState, cx: &App) -> bool {
        !self.models.is_empty()
            && !self.models_loading
            && self.models_error.is_none()
            && !st.loading
            && !st.running
            && !st.composer.read(cx).value().trim().is_empty()
    }

    pub(super) fn send_side_chat_message(
        &mut self,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (message, existing_sid, parent_sid, composer) = {
            let Some(st) = self.right_wb.side_chat_tabs.get(&key) else {
                return;
            };
            if !self.can_send_side_chat(st, cx) {
                return;
            }
            let raw = st.composer.read(cx).value().to_string();
            let trimmed = raw.trim().to_string();
            (
                trimmed,
                st.session_id.clone(),
                st.parent_session_id.clone(),
                st.composer.clone(),
            )
        };
        composer.update(cx, |s, cx| s.set_value("", window, cx));

        let title_hint: String = message
            .lines()
            .map(|l| l.trim_start_matches('>').trim())
            .find(|l| !l.is_empty())
            .unwrap_or(&message)
            .chars()
            .take(24)
            .collect();

        let Some(st) = self.right_wb.side_chat_tabs.get_mut(&key) else {
            return;
        };
        st.running = true;
        st.owns_stream = existing_sid.is_some();
        st.cancelling = false;
        st.loading = false;
        st.error = None;
        st.pending_user_message = Some(message.clone());
        st.request_gen += 1;
        let req_gen = st.request_gen;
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
        let model = self.selected_model.clone();
        let chat_model = self.chat_models.queued_selection(&model);
        let key_owned = key.clone();
        let msg_for_restore = message.clone();

        cx.spawn_in(window, async move |this, cx| {
            // Lazy persist: fork main session on the first message only!
            let resolved_sid = match existing_sid {
                Some(sid) => sid,
                None => {
                    let api_fork = api.clone();
                    let parent_req = parent_sid.clone();
                    let title_req = title_hint.clone();
                    let fork_res = rt
                        .spawn(async move {
                            api_fork
                                .create_side_chat(
                                    &parent_req,
                                    (!title_req.is_empty()).then_some(title_req.as_str()),
                                )
                                .await
                        })
                        .await;
                    match fork_res {
                        Ok(Ok(created)) => {
                            let new_sid = created.id.clone();
                            let cancelled_during_create = this
                                .update_in(cx, |this, window, cx| {
                                    let Some(mut st) =
                                        this.right_wb.side_chat_tabs.remove(&key_owned)
                                    else {
                                        return true;
                                    };
                                    if st.request_gen != req_gen || st.cancelling {
                                        st.running = false;
                                        st.cancelling = false;
                                        st.pending_user_message = None;
                                        st.composer.update(cx, |s, cx| {
                                            s.set_value(msg_for_restore.clone(), window, cx)
                                        });
                                        this.right_wb.side_chat_tabs.insert(key_owned.clone(), st);
                                        cx.notify();
                                        return true;
                                    }
                                    st.key = new_sid.clone();
                                    st.session_id = Some(new_sid.clone());
                                    st.owns_stream = true;
                                    st.fork_turn_count = created.fork_turn_count;
                                    this.right_wb.side_chat_tabs.insert(new_sid.clone(), st);
                                    if let Some(tab) = this.right_wb.tabs.iter_mut().find(|t| {
                                        matches!(&t.kind, WorkbenchTabKind::SideChat { key: k } if k == &key_owned)
                                    }) {
                                        tab.kind = WorkbenchTabKind::SideChat {
                                            key: new_sid.clone(),
                                        };
                                    }
                                    this.refresh_side_chats(cx);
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
                        Ok(Err(err)) => {
                            let _ = this.update_in(cx, |this, window, cx| {
                                if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&key_owned)
                                    && st.request_gen == req_gen
                                {
                                    st.running = false;
                                    st.cancelling = false;
                                    st.pending_user_message = None;
                                    st.error = Some(format!("创建侧边会话失败：{err}"));
                                    st.composer.update(cx, |s, cx| {
                                        s.set_value(msg_for_restore.clone(), window, cx)
                                    });
                                }
                                cx.notify();
                            });
                            return;
                        }
                        Err(err) => {
                            let _ = this.update_in(cx, |this, window, cx| {
                                if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&key_owned)
                                    && st.request_gen == req_gen
                                {
                                    st.running = false;
                                    st.cancelling = false;
                                    st.pending_user_message = None;
                                    st.error = Some(format!("创建侧边会话失败：{err}"));
                                    st.composer.update(cx, |s, cx| {
                                        s.set_value(msg_for_restore.clone(), window, cx)
                                    });
                                }
                                cx.notify();
                            });
                            return;
                        }
                    }
                }
            };

            let (tx, rx) = async_channel::unbounded();
            let req = RunSSERequest {
                project_id: None,
                session_id: Some(resolved_sid.clone()),
                message,
                mode: None,
                model: (!model.is_empty()).then_some(model),
                chat_model,
                images: Vec::new(),
                files: Vec::new(),
            };
            let api_stream = api.clone();
            rt.spawn(async move {
                if let Err(err) = api_stream.run_sse(req, tx.clone()).await {
                    let _ = tx
                        .send(RunStreamMessage::Error(ErrorView {
                            previous_model: String::new(),
                            previous_thinking_level: String::new(),
                            code: "stream_error".into(),
                            message: format!("侧边会话流错误：{err}"),
                            retryable: true,
                        }))
                        .await;
                }
            });

            let state_key = resolved_sid.clone();
            let mut had_error = false;
            while let Ok(msg) = rx.recv().await {
                let keep_going = this
                    .update(cx, |this, cx| {
                        let Some(st) = this.right_wb.side_chat_tabs.get_mut(&state_key) else {
                            return false;
                        };
                        if st.request_gen != req_gen {
                            return false;
                        }
                        match msg {
                            RunStreamMessage::Session(_) => {}
                            RunStreamMessage::Event(ev) => {
                                if ev.author == "user" {
                                    st.pending_user_message = None;
                                }
                                st.vm.apply_events(std::slice::from_ref(ev.as_ref()));
                            }
                            RunStreamMessage::Error(err) => {
                                had_error = true;
                                st.error = Some(err.message);
                                st.running = false;
                                st.cancelling = false;
                                st.pending_user_message = None;
                                cx.notify();
                                return false;
                            }
                            RunStreamMessage::Done => {
                                st.running = false;
                                st.cancelling = false;
                                st.pending_user_message = None;
                                cx.notify();
                                return false;
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&state_key)
                    && st.request_gen == req_gen
                {
                    st.running = false;
                    st.owns_stream = false;
                    st.cancelling = false;
                    st.pending_user_message = None;
                }
                if !had_error {
                    this.load_side_chat_detail(&state_key, cx);
                }
                this.refresh_side_chats(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn cancel_side_chat_run(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(st) = self.right_wb.side_chat_tabs.get_mut(key) else {
            return;
        };
        st.cancelling = true;
        let Some(sid) = st.session_id.clone() else {
            cx.notify();
            return;
        };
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
        let api = self.api.clone();
        let rt = self.rt.clone();
        let id_req = side_chat_id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = rt
                .spawn(async move { api.delete_session(&id_req).await })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(DeleteSessionOutcome::Deleted | DeleteSessionOutcome::NotFound)) => {
                    if let Some(idx) = this.right_wb.tabs.iter().position(|t| {
                        matches!(&t.kind, WorkbenchTabKind::SideChat { key } if key == &side_chat_id)
                    }) {
                        this.remove_workbench_tab_at(idx, window, cx);
                    }
                    this.right_wb.side_chat_tabs.remove(&side_chat_id);
                    this.right_wb.side_chats.retain(|s| s.id != side_chat_id);
                    this.refresh_side_chats(cx);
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
        } else {
            &self.workspace_context.roots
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
            if self.right_wb.side_chats_parent == self.current_vm.session_id {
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
        let project_changed =
            !self.right_wb.project_scope.is_empty() && self.right_wb.project_scope != scope;
        let session_changed = self.right_wb.side_chats_parent != active_sid;
        if !project_changed && !session_changed {
            if self.right_wb.project_scope.is_empty() {
                self.right_wb.project_scope = scope;
            }
            return;
        }
        self.right_wb.project_scope = scope;
        if project_changed {
            if self.right_wb.workbench_open
                && let Some(id) = self.right_wb.active_terminal_tab_id()
            {
                self.right_wb.displaced_terminals.insert(id);
            }
            // Project changed: drop old project's terminal/markdown/diff/context tabs (background PTYs stay alive in Manager).
            self.right_wb.tabs.retain(|t| {
                matches!(
                    t.kind,
                    WorkbenchTabKind::NewTab
                        | WorkbenchTabKind::SideChat { .. }
                        | WorkbenchTabKind::Subagent { .. }
                        | WorkbenchTabKind::PlanArtifact { .. }
                )
            });
            self.right_wb.markdown_tabs.clear();
            self.right_wb.diff_cache.clear();
            self.right_wb.quick_files.clear();
            self.right_wb.quick_files_query.clear();
            self.right_wb.quick_files_loading = false;
            self.right_wb.quick_files_request += 1;
            self.terminal.detach(cx);
            if matches!(
                self.right_wb.active_tab().map(|t| &t.kind),
                Some(WorkbenchTabKind::NewTab)
            ) {
                self.refresh_quick_files("", cx);
            }
        }
        if session_changed {
            self.right_wb.tabs.retain(|t| match &t.kind {
                WorkbenchTabKind::Subagent { session_id, .. } => session_id == &active_sid,
                WorkbenchTabKind::PlanArtifact { .. } => false,
                WorkbenchTabKind::SideChat { key } => self
                    .right_wb
                    .side_chat_tabs
                    .get(key)
                    .is_some_and(|s| s.parent_session_id == active_sid),
                _ => true,
            });
            self.right_wb.plan_tabs.clear();
            // Evict unreachable unsaved draft side chats from previous main session.
            self.right_wb
                .side_chat_tabs
                .retain(|_, s| s.session_id.is_some() || s.parent_session_id == active_sid);
            self.refresh_side_chats(cx);
        }
        if let Some(active_id) = &self.right_wb.active_tab_id
            && !self.right_wb.tabs.iter().any(|t| &t.id == active_id)
        {
            self.right_wb.clear_selection_tracker();
            let next_tab = self.right_wb.tabs.first().cloned();
            self.right_wb.active_tab_id = next_tab.as_ref().map(|t| t.id.clone());
            if let Some(tab) = next_tab {
                if let WorkbenchTabKind::Terminal { session_id } = tab.kind {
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
                } else {
                    self.terminal.detach(cx);
                }
            } else {
                self.right_wb.workbench_open = false;
                self.right_wb.workbench_expanded = false;
                self.terminal.detach(cx);
                self.sync_inspector_visible_compat();
            }
        }
    }

    // ==================== Rendering: Top Chrome Dual Controls ====================

    pub(super) fn render_right_chrome_controls(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = self.is_dark;
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let hover_border = crate::ui::theme::focused_card_border(is_dark);
        let ring = theme.ring;

        let repos = normalized_git_repos(&self.git_status);
        let dirty_files: usize = repos.iter().map(repo_change_count).sum();
        let badge_count = dirty_files + self.right_wb.side_chats.len();

        let overview_open = self.right_wb.overview_open;
        let overview_tip = if cfg!(target_os = "macos") {
            "概览：Git 变更与侧边会话 (⌘⌥O)"
        } else {
            "概览：Git 变更与侧边会话 (Ctrl+Alt+O)"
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
            || self.right_wb.side_chat_tabs.values().any(|s| s.running);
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
                                    .tooltip("刷新 Git 状态与侧边会话")
                                    .icon(Icon::new(IconName::RefreshCw).xsmall())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_git_status(cx);
                                        this.refresh_side_chats(cx);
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
        let theme = cx.theme();
        let repos = normalized_git_repos(&self.git_status);
        let total_added: i32 = repos.iter().map(|r| r.total_added).sum();
        let total_removed: i32 = repos.iter().map(|r| r.total_removed).sum();

        let mut root = v_flex().w_full().gap_3p5();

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
                        format!(
                            "子模块指针已变更（已暂存）：{badge_text}，点击查看提交摘要"
                        )
                    } else {
                        format!("子模块指针已变更：{badge_text}，点击查看提交摘要")
                    };
                    let parent_root = if !repo.parent_root.is_empty() {
                        repo.parent_root.clone()
                    } else {
                        self.git_status.root.clone()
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
                        .is_some_and(|s| s.running);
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
                                        .child(item.title.clone()),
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
        let roots_count = self.workspace_context.roots.len();
        let rules_count = self.workspace_context.instructions.len();
        let skills_count = self.workspace_context.skills.len();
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
        let mut tab_strip = h_flex()
            .id("wb-tab-strip")
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_1()
            .overflow_x_scroll()
            .track_scroll(&self.right_wb.tab_bar_scroll);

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
                WorkbenchTabKind::Subagent { is_browser, .. } => {
                    if *is_browser {
                        IconName::Globe
                    } else {
                        IconName::Laptop
                    }
                }
                WorkbenchTabKind::GitChanges | WorkbenchTabKind::GitDiff { .. } => {
                    IconName::FileDiff
                }
                WorkbenchTabKind::Context => IconName::Layers,
            };
            let is_preview = matches!(
                tab.kind,
                WorkbenchTabKind::GitDiff { preview: true, .. }
            );
            let live_dot_color: Option<gpui::Hsla> = match &tab.kind {
                WorkbenchTabKind::Terminal { session_id } => {
                    self.terminal_session_status_color(*session_id, cx)
                }
                WorkbenchTabKind::SideChat { key } => self
                    .right_wb
                    .side_chat_tabs
                    .get(key)
                    .filter(|s| s.running)
                    .map(|_| success),
                _ => None,
            };
            let display_title = match &tab.kind {
                WorkbenchTabKind::Terminal { session_id } => self
                    .terminal_session_display_title(*session_id, window, cx)
                    .unwrap_or_else(|| tab.title.clone()),
                WorkbenchTabKind::GitChanges => {
                    let count = total_git_change_count(&self.git_status);
                    if count > 0 {
                        format!("变更 ({count})")
                    } else {
                        "变更".to_string()
                    }
                }
                _ => tab.title.clone(),
            };
            let mut tab_tooltip = match &tab.kind {
                WorkbenchTabKind::Terminal { session_id } => {
                    self.terminal_session_tooltip(*session_id, cx)
                }
                _ => None,
            };

            if is_active && tabs_snapshot.len() > 1 {
                let tip = tab_tooltip.get_or_insert_with(|| display_title.clone());
                tip.push_str("\n下一页 Ctrl+Tab · 上一页 Ctrl+Shift+Tab");
            }

            // Keep the tab details and the close shortcut on separate hover targets.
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
                        .max_w(px(124.))
                        .truncate()
                        .text_xs()
                        .font_weight(if is_active {
                            gpui::FontWeight::SEMIBOLD
                        } else {
                            gpui::FontWeight::MEDIUM
                        })
                        .when(is_preview, |d| d.italic())
                        .text_color(if is_active { fg } else { muted_fg })
                        .child(display_title),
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
                if self
                    .right_wb
                    .side_chat_tabs
                    .get(&key)
                    .is_some_and(|s| s.session_id.is_some() && s.request_gen == 0)
                {
                    self.load_side_chat_detail(&key, cx);
                }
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
        let repos = normalized_git_repos(&self.git_status);
        let dirty_count: usize = repos.iter().map(repo_change_count).sum();

        let quick_card = |id: &'static str,
                          icon: IconName,
                          title: &'static str,
                          subtitle: String| {
            v_flex()
                .id(id)
                .flex_1()
                .min_w(px(76.))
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
                                .child(title),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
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
                                            "wb-quick-context",
                                            IconName::Layers,
                                            "上下文",
                                            format!("{} 技能", self.workspace_context.skills.len()),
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
        let mut md_repos = normalized_git_repos(&self.git_status);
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
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(display_path),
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
            div()
                .p_6()
                .text_xs()
                .text_color(theme.danger)
                .child(format!("无法读取文件：{err}"))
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

    fn render_side_chat_tab(
        &self,
        key: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let Some(st) = self.right_wb.side_chat_tabs.get(key) else {
            return v_flex().flex_1().into_any_element();
        };
        let key_send = key.to_string();
        let key_stop = key.to_string();
        let key_insert = key.to_string();
        let sid_del = st.session_id.clone();
        let running = st.running;
        let root_dir = self
            .current_vm
            .workspace_roots
            .first()
            .or_else(|| self.workspace_context.roots.first())
            .cloned()
            .unwrap_or_else(|| self.settings.workspace_dir.clone());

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
                            .child(st.title.clone()),
                    )
                    .when(st.fork_turn_count > 0, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(5.))
                                .bg(theme.secondary)
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("分叉自第 {} 轮", st.fork_turn_count)),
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

        let mut msgs = v_flex().w_full().px_4().pt_4().pb_6().gap_3();
        if st.loading && st.vm.turns.is_empty() {
            msgs = msgs.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child("正在加载侧边会话…"),
            );
        } else if st.vm.turns.is_empty() {
            msgs = msgs.child(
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
                            .child("已从主会话当前状态全量分叉；仅展示分叉后的新对话，发首条消息时自动保存。"),
                    ),
            );
        } else {
            let user_bubble = crate::ui::theme::user_bubble_bg(self.is_dark);
            for (idx, turn) in st.vm.turns.iter().enumerate() {
                if !turn.user_text.trim().is_empty() {
                    msgs = msgs.child(
                        h_flex().w_full().justify_end().child(
                            div()
                                .max_w(px(460.))
                                .px_3()
                                .py_2()
                                .rounded(px(12.))
                                .bg(user_bubble)
                                .text_size(typography::COMPACT_BODY)
                                .text_color(theme.foreground)
                                .child(turn.user_text.clone()),
                        ),
                    );
                }
                if !turn.tool_calls.is_empty() {
                    msgs = msgs.child(
                        div()
                            .px_2p5()
                            .py_1()
                            .rounded(px(8.))
                            .bg(theme.secondary.opacity(0.65))
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("已调用 {} 个工具", turn.tool_calls.len())),
                    );
                }
                let assistant_text = if !turn.is_user() {
                    turn.full_response_text()
                } else {
                    String::new()
                };
                if !assistant_text.trim().is_empty() {
                    let md = IncrementalMarkdownDoc::from_complete(&assistant_text);
                    msgs = msgs.child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.muted_foreground)
                                    .child("Tuka · 侧边会话"),
                            )
                            .child(
                                gpui::image_cache(self.session_image_cache.clone()).child(
                                    render_markdown_doc(
                                        &format!("sc-md:{key}:{idx}"),
                                        &md,
                                        &root_dir,
                                        &self.api,
                                        Some(&Self::work_preview(cx)),
                                        cx,
                                    ),
                                ),
                            ),
                    );
                }
            }
        }
        if let Some(pending_msg) = &st.pending_user_message {
            let user_bubble = crate::ui::theme::user_bubble_bg(self.is_dark);
            msgs = msgs.child(
                h_flex().w_full().justify_end().child(
                    div()
                        .max_w(px(460.))
                        .px_3()
                        .py_2()
                        .rounded(px(12.))
                        .bg(user_bubble)
                        .text_size(typography::COMPACT_BODY)
                        .text_color(theme.foreground)
                        .child(pending_msg.clone()),
                ),
            );
        }
        if running {
            msgs = msgs.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child("正在基于分叉上下文回复…"),
            );
        }
        if let Some(err) = &st.error {
            msgs = msgs.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(px(8.))
                    .bg(theme.danger.opacity(0.10))
                    .text_xs()
                    .text_color(theme.danger)
                    .child(err.clone()),
            );
        }

        let composer_focused = st.composer.focus_handle(cx).is_focused(window);
        let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
        let focused_border = crate::ui::theme::focused_card_border(self.is_dark);
        let send_disabled = !self.can_send_side_chat(st, cx);

        let bottom_right = h_flex().items_center().gap_1p5().flex_shrink_0().child(
            if running {
                Button::new(named_id(format!("sc-stop:{key}")))
                    .accessibility_label("停止侧边会话回复")
                    .primary()
                    .small()
                    .icon(Icon::new(IconName::Square).xsmall())
                    .rounded_full()
                    .tooltip(if st.cancelling {
                        "正在停止…"
                    } else {
                        "停止"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cancel_side_chat_run(&key_stop, cx);
                    }))
            } else {
                Button::new(named_id(format!("sc-send:{key}")))
                    .accessibility_label("发送侧边会话消息")
                    .primary()
                    .small()
                    .icon(Icon::new(IconName::ArrowUp).small())
                    .rounded_full()
                    .tooltip("发送（Enter）")
                    .disabled(send_disabled)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.send_side_chat_message(key_send.clone(), window, cx);
                    }))
            },
        );

        let inner_card = v_flex()
            .w_full()
            .px_3p5()
            .pt_2p5()
            .pb_2p5()
            .gap_2()
            .child(
                div().w_full().child(
                    Textarea::new(&st.composer)
                        .appearance(false)
                        .text_size(typography::COMPOSER)
                        .aria_label("侧边会话输入"),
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
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1()
                                    .h(px(28.))
                                    .px_2p5()
                                    .rounded_full()
                                    .bg(theme.secondary)
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(Icon::new(IconName::GitBranch).xsmall().flex_shrink_0())
                                    .child(div().truncate().child("独立演化 · 不污染主会话")),
                            ),
                    )
                    .child(bottom_right),
            );

        let mut composer_card = v_flex()
            .id(named_id(format!("sc-composer:{key}")))
            .role(Role::Region)
            .aria_label("侧边会话输入区")
            .w_full()
            .overflow_hidden()
            .rounded(px(16.))
            .bg(crate::ui::theme::composer_card_bg(self.is_dark))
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

        let composer_box = div()
            .flex_shrink_0()
            .w_full()
            .max_w(px(780.))
            .mx_auto()
            .px_4()
            .pt_1p5()
            .pb_4()
            .child(composer_card.child(inner_card));

        v_flex()
            .id(named_id(format!("wb-side-chat:{key}")))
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
                    .child(
                        div()
                            .id(named_id(format!("wb-side-chat-scroll:{key}")))
                            .size_full()
                            .overflow_y_scrollbar()
                            .child(msgs),
                    )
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
                    ),
            )
            .child(composer_box)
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
        let repos = normalized_git_repos(&self.git_status);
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
                        self.git_status.root.clone()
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

        let all_repos = normalized_git_repos(&self.git_status);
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
            div()
                .p_6()
                .text_xs()
                .text_color(theme.danger)
                .child(err.clone())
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
        if sid == self.current_vm.session_id
            && let Some(tc) = self
                .current_vm
                .turns
                .iter()
                .flat_map(|t| &t.tool_calls)
                .find(|t| t.invocation_id == inv && t.call_id == call)
        {
            return self
                .render_subagent_detail_panel(tc, sid, cx)
                .into_any_element();
        }
        div()
            .p_6()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child("未找到对应的子代理执行记录")
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        WorkbenchTab, WorkbenchTabKind, WorkspaceRootCache, markdown_parent_dir,
        merge_terminal_tabs, workbench_width_basis,
    };
    use crate::terminal::{Group, Manager};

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
}
