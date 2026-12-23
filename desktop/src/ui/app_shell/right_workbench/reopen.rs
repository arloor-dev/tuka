use super::*;

/// Only tab identities, layout and editable text survive window destruction.
/// Views, subscriptions, file contents, replay VMs and diff caches stay window-local.
#[derive(Clone, Default)]
pub(in crate::ui::app_shell) struct WorkbenchSnapshot {
    tabs: Vec<WorkbenchTab>,
    active_tab_id: Option<String>,
    displaced_terminals: HashSet<u64>,
    next_tab_seq: u64,
    project_scope: String,
    open: bool,
    expanded: bool,
    overview_open: bool,
    width_ratio: Option<f32>,
    collapsed_git_repos: HashSet<String>,
    search: String,
    markdown: HashMap<String, (Option<String>, bool)>,
    open_notes: HashSet<String>,
    side_chats: HashMap<String, SideChatDraft>,
}

impl RightWorkbench {
    pub(in crate::ui::app_shell) fn snapshot(&self, cx: &App) -> WorkbenchSnapshot {
        let mut snapshot = WorkbenchSnapshot {
            tabs: self.tabs.clone(),
            active_tab_id: self.active_tab_id.clone(),
            displaced_terminals: self.displaced_terminals.clone(),
            next_tab_seq: self.next_tab_seq,
            project_scope: self.project_scope.clone(),
            open: self.workbench_open,
            expanded: self.workbench_expanded,
            overview_open: self.overview_open,
            width_ratio: self.width_ratio,
            collapsed_git_repos: self.collapsed_git_repos.clone(),
            ..Default::default()
        };
        for tab in &self.tabs {
            match &tab.kind {
                WorkbenchTabKind::NewTab => {
                    snapshot.search = self.new_tab_search.read(cx).value().to_string();
                }
                WorkbenchTabKind::Markdown { path } => {
                    if let Some(md) = self.markdown_tabs.get(path) {
                        snapshot
                            .markdown
                            .insert(path.clone(), (md.fallback_path.clone(), md.source_mode));
                    }
                }
                WorkbenchTabKind::PlanArtifact { key } => {
                    if self.plan_tabs.get(key).is_some_and(|p| p.note_open) {
                        snapshot.open_notes.insert(key.clone());
                    }
                }
                WorkbenchTabKind::SideChat { key } => {
                    if let Some(st) = self.side_chat_tabs.get(key) {
                        let mut text = st.composer.read(cx).value().to_string();
                        // A fork not yet created has no server-side history to replay.
                        if st.session_id.is_none() && text.is_empty() {
                            text = st.pending_user_message.clone().unwrap_or_default();
                        }
                        snapshot.side_chats.insert(
                            key.clone(),
                            SideChatDraft {
                                session_id: st.session_id.clone(),
                                fork_turn_count: st.fork_turn_count,
                                text,
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        snapshot
    }
}

impl TukaApp {
    pub(in crate::ui::app_shell) fn restore_workbench(
        &mut self,
        mut saved: WorkbenchSnapshot,
        session_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let manager = Self::terminal_manager(cx);
        for tab in saved.tabs {
            match &tab.kind {
                WorkbenchTabKind::Terminal { session_id } => {
                    if !manager
                        .as_ref()
                        .is_some_and(|m| m.borrow().get(*session_id).is_some_and(|s| !s.closed()))
                    {
                        continue;
                    }
                }
                WorkbenchTabKind::Markdown { path } => {
                    let (fallback_path, source_mode) =
                        saved.markdown.remove(path).unwrap_or_default();
                    self.right_wb.markdown_tabs.insert(
                        path.clone(),
                        MarkdownTabState::new(path.clone(), fallback_path, source_mode),
                    );
                }
                WorkbenchTabKind::PlanArtifact { key } => {
                    // sync_work_overlays fills the document from the replayed main session.
                    self.right_wb.plan_tabs.insert(
                        key.clone(),
                        PlanTabState {
                            raw_text: String::new(),
                            markdown: IncrementalMarkdownDoc::from_complete(""),
                            note_open: saved.open_notes.contains(key),
                        },
                    );
                }
                WorkbenchTabKind::SideChat { key } => {
                    let Some(draft) = saved.side_chats.remove(key) else {
                        continue;
                    };
                    let state =
                        self.make_side_chat_tab(key, session_id, &tab.title, draft, window, cx);
                    self.right_wb.side_chat_tabs.insert(key.clone(), state);
                }
                WorkbenchTabKind::NewTab => {
                    if !saved.search.is_empty() {
                        self.right_wb.new_tab_search.update(cx, |s, cx| {
                            s.set_value(std::mem::take(&mut saved.search), window, cx)
                        });
                    }
                }
                WorkbenchTabKind::Subagent {
                    session_id,
                    invocation_id,
                    call_id,
                    ..
                } => {
                    if saved.active_tab_id.as_ref() == Some(&tab.id) {
                        self.selected_agent =
                            Some((session_id.clone(), invocation_id.clone(), call_id.clone()));
                    }
                }
                WorkbenchTabKind::GitChanges
                | WorkbenchTabKind::GitDiff { .. }
                | WorkbenchTabKind::Context => {}
            }
            self.right_wb.tabs.push(tab);
        }
        let wb = &mut self.right_wb;
        wb.active_tab_id = saved
            .active_tab_id
            .filter(|id| wb.tabs.iter().any(|t| t.id == *id))
            .or_else(|| wb.tabs.first().map(|t| t.id.clone()));
        wb.next_tab_seq = saved.next_tab_seq.max(1);
        wb.displaced_terminals = saved.displaced_terminals;
        wb.project_scope = saved.project_scope;
        wb.side_chats_parent = session_id.to_owned();
        wb.restoring = true;
        wb.workbench_open = saved.open && !wb.tabs.is_empty();
        wb.workbench_expanded = wb.workbench_open && saved.expanded;
        wb.overview_open = saved.overview_open;
        wb.width_ratio = saved.width_ratio;
        wb.collapsed_git_repos = saved.collapsed_git_repos;
        self.sync_inspector_visible_compat();
        self.scroll_active_workbench_tab_into_view();
    }
}
