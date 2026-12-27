use super::*;

#[derive(Clone)]
struct SavedSideChat {
    parent: String,
    title: String,
    draft: SideChatDraft,
}

/// Only tab identities, layout and editable text survive window destruction.
/// Views, subscriptions, file contents, replay VMs and diff caches stay window-local.
#[derive(Clone, Default)]
pub(in crate::ui::app_shell) struct WorkbenchSnapshot {
    tabs: Vec<WorkbenchTab>,
    active_tab_id: Option<String>,
    displaced_terminals: HashSet<u64>,
    next_tab_seq: u64,
    project_scope: String,
    session_scope: String,
    open: bool,
    expanded: bool,
    overview_open: bool,
    width_ratio: Option<f32>,
    collapsed_git_repos: HashSet<String>,
    search: String,
    markdown: HashMap<String, (Option<String>, bool)>,
    open_notes: HashSet<String>,
    side_chats: HashMap<String, SavedSideChat>,
    parked_sessions: HashMap<String, ParkedSessionTabs>,
    park_seq: u64,
}

impl SideChatDraft {
    fn preserve_submission(&mut self, mut submission: ComposerDraft) {
        // Before fork completion no POST was possible. Otherwise require confirmation.
        if self.session_id.is_some() {
            self.unconfirmed = Some(submission);
            return;
        }
        if !submission.text.is_empty() && self.text != submission.text {
            if !self.text.is_empty() {
                self.text.push_str("\n\n");
            }
            self.text.push_str(&submission.text);
        }
        submission.attachments.append(&mut self.pending_attachments);
        self.pending_attachments = submission.attachments;
        self.plan_mode |= submission.plan_mode;
    }
}

impl RightWorkbench {
    fn snapshot_side_chat(&self, key: &str, cx: &App) -> Option<SavedSideChat> {
        let st = self.side_chat_tabs.get(key)?;
        let mut draft = SideChatDraft {
            session_id: st.session_id.clone(),
            fork_turn_count: st.fork_turn_count,
            text: st.composer.read(cx).value().to_string(),
            unconfirmed: st.unconfirmed.clone(),
            plan_mode: st.plan_mode,
            pending_attachments: st.pending_attachments.clone(),
            chat_model: st.chat_model.clone(),
            chat_model_dirty: st.chat_model_dirty,
        };
        // Queued messages are parked by MessageQueue, not reconstructed from preview text.
        if st.pending_user_message.is_some()
            && let Some(submission) = &st.pending_submission
        {
            draft.preserve_submission(submission.clone());
        }
        Some(SavedSideChat {
            parent: st.parent_session_id.clone(),
            title: st.title.clone(),
            draft,
        })
    }

    pub(in crate::ui::app_shell) fn snapshot(&self, cx: &App) -> WorkbenchSnapshot {
        let mut snapshot = WorkbenchSnapshot {
            tabs: self.tabs.clone(),
            active_tab_id: self.active_tab_id.clone(),
            displaced_terminals: self.displaced_terminals.clone(),
            next_tab_seq: self.next_tab_seq,
            project_scope: self.project_scope.clone(),
            session_scope: self.session_scope.clone(),
            open: self.workbench_open,
            expanded: self.workbench_expanded,
            overview_open: self.overview_open,
            width_ratio: self.width_ratio,
            collapsed_git_repos: self.collapsed_git_repos.clone(),
            parked_sessions: self.parked_sessions.clone(),
            park_seq: self.park_seq,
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
                _ => {}
            }
        }
        for tab in self
            .tabs
            .iter()
            .chain(self.parked_sessions.values().flat_map(|p| &p.tabs))
        {
            if let Some(key) = tab.kind.chat_source()
                && !snapshot.side_chats.contains_key(key)
                && let Some(saved) = self.snapshot_side_chat(key, cx)
            {
                snapshot.side_chats.insert(key.to_owned(), saved);
            }
        }
        snapshot
    }
}

impl TukaApp {
    fn restore_chat_sources(
        &mut self,
        saved: &mut WorkbenchSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (key, source) in saved.side_chats.drain() {
            let state = self.make_side_chat_tab(
                &key,
                &source.parent,
                &source.title,
                source.draft,
                window,
                cx,
            );
            self.right_wb.side_chat_tabs.insert(key, state);
        }
        self.right_wb.parked_sessions.clear();
        for (parent_sid, mut parked) in saved.parked_sessions.drain() {
            parked.tabs.retain(|tab| {
                !matches!(&tab.kind, WorkbenchTabKind::SideChat { key }
                    if !self.right_wb.side_chat_tabs.contains_key(key))
            });
            if let Some(active_id) = parked.active_tab_id.as_deref()
                && !parked.tabs.iter().any(|t| t.id == active_id)
            {
                parked.active_tab_id = None;
                parked.reopen = false;
                parked.expanded = false;
            }
            if !parked.tabs.is_empty() {
                self.right_wb.parked_sessions.insert(parent_sid, parked);
            }
        }
        self.right_wb.park_seq = saved.park_seq;
    }

    pub(in crate::ui::app_shell) fn restore_workbench(
        &mut self,
        mut saved: WorkbenchSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restore_chat_sources(&mut saved, window, cx);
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
                    if !self.right_wb.side_chat_tabs.contains_key(key) {
                        continue;
                    }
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
                WorkbenchTabKind::ShellTask { .. }
                | WorkbenchTabKind::AsyncTasks
                | WorkbenchTabKind::AsyncTask { .. }
                | WorkbenchTabKind::GitChanges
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
        wb.session_scope = saved.session_scope;
        wb.restoring = true;
        wb.workbench_open = saved.open && !wb.tabs.is_empty();
        wb.workbench_expanded = wb.workbench_open && saved.expanded;
        wb.overview_open = saved.overview_open;
        wb.width_ratio = saved.width_ratio;
        wb.collapsed_git_repos = saved.collapsed_git_repos;
        self.sync_inspector_visible_compat();
        self.scroll_active_workbench_tab_into_view();
    }

    /// Parks a saved workbench snapshot when reopening into a different target session
    /// (for example, clicking a desktop notification), so returning to the previous
    /// session or project still restores its tabs without flashing them during load.
    pub(in crate::ui::app_shell) fn restore_workbench_parked(
        &mut self,
        mut saved: WorkbenchSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut park_seq = saved.park_seq;
        if saved.open
            && let Some(active_id) = saved.active_tab_id.as_deref()
            && let Some(WorkbenchTabKind::Terminal { session_id: tid }) = saved
                .tabs
                .iter()
                .find(|t| t.id == active_id)
                .map(|t| &t.kind)
        {
            saved.displaced_terminals.insert(*tid);
        }
        if !saved.session_scope.is_empty() {
            let session_tabs: Vec<WorkbenchTab> = saved
                .tabs
                .iter()
                .filter(|t| is_session_scoped_tab(&t.kind))
                .cloned()
                .collect();
            if !session_tabs.is_empty() {
                let active_in_session = saved
                    .active_tab_id
                    .as_deref()
                    .is_some_and(|id| session_tabs.iter().any(|t| t.id == id));
                park_seq += 1;
                saved.parked_sessions.insert(
                    saved.session_scope.clone(),
                    ParkedSessionTabs {
                        tabs: session_tabs,
                        active_tab_id: active_in_session
                            .then(|| saved.active_tab_id.clone())
                            .flatten(),
                        reopen: saved.open && active_in_session,
                        expanded: saved.open && saved.expanded && active_in_session,
                        open_notes: std::mem::take(&mut saved.open_notes),
                        seq: park_seq,
                    },
                );
            }
        }
        saved.park_seq = park_seq;
        self.restore_chat_sources(&mut saved, window, cx);
        let wb = &mut self.right_wb;
        wb.next_tab_seq = saved.next_tab_seq.max(1);
        wb.displaced_terminals = saved.displaced_terminals;
        wb.width_ratio = saved.width_ratio;
        wb.collapsed_git_repos = saved.collapsed_git_repos;
        wb.restoring = false;
        self.sync_inspector_visible_compat();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_only_plan_is_restored_before_fork_or_held_for_confirmation() {
        let submission = ComposerDraft {
            text: String::new(),
            attachments: vec![PendingAttachment {
                is_image: true,
                media: MediaObject {
                    id: "image".into(),
                    uri: "media:image".into(),
                    url: String::new(),
                    name: "image.png".into(),
                    mime_type: "image/png".into(),
                    size: 12,
                    width: 1,
                    height: 1,
                },
            }],
            plan_mode: true,
        };
        let mut draft = SideChatDraft {
            text: "later".into(),
            ..Default::default()
        };
        draft.preserve_submission(submission.clone());
        assert_eq!(draft.text, "later");
        assert!(draft.plan_mode);
        assert_eq!(draft.pending_attachments, submission.attachments);
        assert!(draft.unconfirmed.is_none());
        let mut existing = SideChatDraft {
            session_id: Some("side".into()),
            ..Default::default()
        };
        existing.preserve_submission(submission.clone());
        assert!(existing.pending_attachments.is_empty());
        assert!(existing.text.is_empty());
        assert_eq!(existing.unconfirmed, Some(submission));
    }
}
