//! Assertions on the offline workbench. The recorder is the only possible PTY child.
use super::right_workbench::WorkbenchTabKind;
use super::*;
use crate::terminal_lab::home;
use crate::ui::chat_view::ActivityExpansion;
thread_local! {pub(super) static PASTE_DECISION: Cell<Option<bool>> = const {Cell::new(None)};}

fn long_script() -> String {
    (0..400).map(|i| format!("echo fixture-{i}\n")).collect()
}

const PLAN_KEY: &str = "test-plan:implementation_plan:1";

fn replay_workbench_events(vm: &mut crate::state::session_vm::SessionViewModel) {
    vm.apply_event(
        &serde_json::from_value(json!({
            "id":"workbench","author":"assistant","invocationId":"workbench","parts":[
                {"type":"tool_call","name":"browser_agent","callId":"browser","args":{}},
                {"type":"tool_call","name":"write_artifact","callId":"plan",
                    "args":{"title":"Test plan","content":"# Test plan"}},
                {"type":"tool_result","name":"write_artifact","callId":"plan",
                    "result":{"artifact_id":"test-plan","revision":1}}
            ]
        }))
        .unwrap(),
    );
}

impl TukaApp {
    pub(crate) fn lab_init(
        &mut self,
        state: Option<WindowReopenState>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preferences_path = Some(home().join("data/lab-settings.json"));
        self.current_vm.session_id = "A1".into();
        self.composer_session = self.current_composer_key();
        self.workspace_loading = false;
        self.current_vm.workspace_roots = ["alias", "B 中文"]
            .map(|d| home().join(d).to_str().unwrap().to_owned())
            .to_vec();
        assert!(!self.api.is_managed_local());
        assert!(self.stage_callback(cx).is_none());
        assert!(Self::manager(cx).unwrap().borrow().tabs.is_empty() || state.is_some());
        let mut endpoint = self.api.endpoint();
        endpoint.managed = true;
        self.api.update_endpoint(endpoint);
        self.banner_message = None;
        if let Some(state) = state {
            // Production opens an empty VM before the session and roots arrive.
            let mut vm = std::mem::take(&mut self.current_vm);
            self.restore_reopen_state(state, None, w, cx);
            self.session_loading = true;
            self.sync_workbench_context(cx);
            self.sync_work_overlays(w, cx);
            assert_eq!(self.capture_reopen_state(cx).session_id, "A1");
            self.session_loading = false;
            replay_workbench_events(&mut vm);
            self.apply_session_replay(vm);
            self.workspace_loading = true;
            self.sync_workbench_context(cx);
            self.workspace_loading = false;
        } else {
            self.replay_edit("draft-A1", w, cx);
            self.pending_attachments.push(PendingAttachment {
                media: serde_json::from_value(json!({
                    "id":"attachment-A1","uri":"","url":"","name":"A1.txt","mimeType":"text/plain","size":1
                })).unwrap(),
                is_image:false
            });
        }
        self.resolve_terminal_roots(cx);
    }
    pub(crate) fn lab_divider(&self) -> gpui::Point<gpui::Pixels> {
        let area = self.right_wb.shell_area.get();
        let left = area.right() - px(self.right_pane_widths().2);
        gpui::point(left + px(2.), area.center().y)
    }
    pub(crate) fn lab_terminal_width(&self) -> gpui::Pixels {
        self.terminal.area.get().size.width
    }
    pub(crate) fn lab_phase(&mut self, stage: &str, w: &mut Window, cx: &mut Context<Self>) {
        let m = Self::manager(cx).unwrap();
        let root = home().join("A");
        let g = Group("A".into(), root.to_str().unwrap().into());
        let key = self.draft_key(&g);
        let active = m.borrow().active(&g);
        let s = || active.as_ref().expect("active recorder");
        match stage {
            "routing" => {
                assert!(self.route().unwrap().group == g);
                let managed = self.api.endpoint();
                let mut external = managed.clone();
                external.managed = false;
                self.api.update_endpoint(external);
                assert!(self.stage_callback(cx).is_none());
                self.show_terminal(None, true, w, cx);
                self.api.update_endpoint(managed);
                use crate::targets::{Profile, Remote, Transport};
                let relay =
                    Transport::Direct(format!("https://relay.invalid/i/{}", "a".repeat(64)));
                assert!(relay.is_relay());
                for transport in [
                    Transport::Direct("https://direct.invalid".into()),
                    Transport::Ssh {
                        host: "offline.invalid".into(),
                        port: None,
                        service: 1,
                    },
                    relay,
                ] {
                    // No dial, secret store or client validation. Even a stale managed
                    // endpoint flag must not grant a remote profile a local terminal.
                    self.api.remote = Some(std::sync::Arc::new(Remote {
                        profile: Profile {
                            id: "remote".into(),
                            name: "offline".into(),
                            transport,
                            background: Default::default(),
                            expected: String::new(),
                        },
                        relay: None,
                        remembered: Default::default(),
                        closed: Default::default(),
                        close: Default::default(),
                        events: tokio::sync::broadcast::channel(1).0,
                        workspace: Default::default(),
                        retry: Default::default(),
                        callback: Default::default(),
                        wake: Default::default(),
                        pool: Default::default(),
                        dial_lock: Default::default(),
                        tunnel: Default::default(),
                        caps: Default::default(),
                        generation: Default::default(),
                        online: Default::default(),
                    }));
                    assert!(!self.terminal_available() && self.stage_callback(cx).is_none());
                    self.show_terminal(None, true, w, cx);
                    self.show_terminal(
                        Some(self.current_vm.workspace_roots[0].clone()),
                        true,
                        w,
                        cx,
                    );
                    self.api.remote = None;
                }
                self.session_loading = true;
                self.show_terminal(None, true, w, cx);
                self.session_loading = false;
                self.show_terminal(Some("missing".into()), true, w, cx);
                assert!(m.borrow().tabs.is_empty());
                self.banner_message = None;
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("OSC52-test".into()));
                self.current_vm.apply_event(
                    &serde_json::from_value(json!({
                        "id":"code","author":"assistant","invocationId":"code",
                        "parts":[{"type":"text","text":"```sh\necho ok\n```\n"}]
                    }))
                    .unwrap(),
                );
                println!("PASS: PTY routing");
            }
            "code" => {
                assert_eq!(m.borrow().tabs.len(), 1);
                assert_eq!(s().id, 1);
                assert_eq!(Path::new(s().cwd()), root);
                assert_eq!(self.right_wb.active_terminal_tab_id(), Some(s().id));
                assert_eq!(self.terminal.drafts[&key].0.target, Some(s().id));
                assert_eq!(
                    self.terminal.drafts[&key].1.read(cx).value().as_ref(),
                    "echo ok\n"
                );
            }
            "focus-grid" => {
                assert!(self.terminal.drafts[&key].1.focus_handle(cx).is_focused(w));
                self.replay_terminal_view()
                    .read(cx)
                    .focus
                    .clone()
                    .focus(w, cx);
            }
            "stale" => {
                assert!(
                    cx.read_from_clipboard().and_then(|c| c.text()).as_deref()
                        == Some("OSC52-test")
                );
                self.paste_terminal(s().id, "echo ok\n".into(), true, w, cx);
                self.current_vm.session_id = "A2".into();
                self.view_epoch += 1;
                // Mirror refresh_workspace without its network request. Never keep a
                // grid whose input callbacks captured the previous task's source.
                self.terminal.route = None;
                self.terminal.detach(cx);
                self.context_request += 1;
                assert!(!self.terminal.drafts.contains_key(&self.draft_key(&g)));
                self.resolve_terminal_roots(cx);
            }
            "restore" => {
                assert!(self.route().unwrap().group == g);
                assert_eq!(self.replay_terminal_view().read(cx).session.id, s().id);
                self.current_vm.session_id = "A1".into();
                self.view_epoch += 1;
                self.terminal.route = None;
                self.terminal.detach(cx);
                self.context_request += 1;
                self.resolve_terminal_roots(cx);
            }
            "double" => {
                assert!(self.route().is_ok());
                for _ in 0..2 {
                    self.paste_terminal(s().id, "echo ok\n".into(), true, w, cx);
                }
            }
            "tool" => {
                assert!(self.terminal.drafts.is_empty());
                crate::ui::terminal::STAGE_POSITION.take();
                crate::ui::terminal::STAGE_TOOL.set(true);
                self.current_vm.apply_event(&serde_json::from_value(json!({"id":"tool","author":"assistant","invocationId":"tool","parts":[
                    {"type":"tool_call","name":"shell","callId":"cmd","args":{"command":"echo from-tool","working_directory":"/other"}},
                    {"type":"tool_result","name":"shell","callId":"cmd","result":{"stdout":"not a command","exit_code":0}}]})).unwrap());
                self.expanded_tools.insert("tool:tool:cmd".into());
                self.activity_overrides
                    .insert("activity:A1:tool:1".into(), ActivityExpansion::Expanded);
            }
            "preview" => {
                let (d, e) = &self.terminal.drafts[&key];
                assert!(d.source.contains("/other"));
                assert_eq!(e.read(cx).value().as_ref(), "echo from-tool");
                assert_eq!(m.borrow().tabs.len(), 1);
                assert_eq!(s().id, 1);
                assert_eq!(Path::new(s().cwd()), root);
                assert_eq!(self.right_wb.active_terminal_tab_id(), Some(s().id));
                assert_eq!(d.target, Some(s().id));
                assert!(e.focus_handle(cx).is_focused(w));
                println!("PASS: PTY preview");
            }
            "newline" => {
                let editor = &self.terminal.drafts[&key].1;
                assert!(editor.focus_handle(cx).is_focused(w));
                assert_eq!(editor.read(cx).value().as_ref(), "\necho from-tool");
            }
            "resume" => {
                use gpui::EntityInputHandler;
                assert_eq!(
                    self.banner_message.as_deref(),
                    Some("终端或输入已变更，未粘入")
                );
                self.banner_message = None;
                self.window_visible = true;
                let project = &self.terminal.route.as_ref().unwrap().source.0;
                if self.selected_project != *project {
                    self.selected_project = project.clone();
                    self.restore_terminal_tabs(cx);
                    assert_eq!(self.right_wb.active_terminal_tab_id(), Some(s().id));
                }
                let key = self.draft_key(&g);
                self.terminal.drafts.get_mut(&key).unwrap().0.target = Some(s().id);
                if let Some(v) = &self.terminal.view {
                    v.update(cx, |v, cx| v.unmark_text(w, cx));
                }
            }
            "cancel" | "edit" | "hidden" | "target" | "project" | "composing" | "multi" => {
                use gpui::EntityInputHandler;
                self.banner_message = None;
                let editor = self.terminal.drafts[&key].1.clone();
                let text = "first\nsecond";
                if stage == "edit" {
                    assert_eq!(editor.read(cx).value().as_ref(), text);
                }
                if stage == "hidden" {
                    assert_eq!(editor.read(cx).value().as_ref(), "changed");
                }
                editor.update(cx, |e, cx| e.set_value(text, w, cx));
                PASTE_DECISION.set(Some(stage != "cancel"));
                if stage == "multi" {
                    editor.focus_handle(cx).focus(w, cx);
                    // The driver dispatches Cmd+Enter after this entity update returns.
                    return;
                }
                self.paste_terminal(s().id, text.into(), true, w, cx);
                assert!(PASTE_DECISION.take().is_none());
                match stage {
                    "edit" => editor.update(cx, |e, cx| e.set_value("changed", w, cx)),
                    "hidden" => self.window_visible = false,
                    "target" => self.terminal.drafts.get_mut(&key).unwrap().0.target = None,
                    "project" => self.selected_project = "other".into(),
                    "composing" => self.replay_terminal_view().update(cx, |v, cx| {
                        v.replace_and_mark_text_in_range(None, "zhong", None, w, cx);
                    }),
                    _ => (),
                }
            }
            "quote-limits" => {
                use alacritty_terminal::{
                    grid::Dimensions,
                    index::{Column, Line, Point, Side},
                    selection::{Selection, SelectionType},
                };
                for len in [32767, 32768, 32769] {
                    {
                        let mut lock = s().grid.lock().unwrap();
                        let term = &mut lock.as_mut().unwrap().term;
                        let row = (-(term.grid().history_size() as i32)..0)
                            .find(|&i| term.grid()[Line(i)][Column(0)].c == 'x')
                            .unwrap();
                        let cols = term.grid().columns();
                        let mut sel = Selection::new(
                            SelectionType::Simple,
                            Point::new(Line(row), Column(0)),
                            Side::Left,
                        );
                        sel.update(
                            Point::new(
                                Line(row + ((len - 1) / cols) as i32),
                                Column((len - 1) % cols),
                            ),
                            Side::Right,
                        );
                        term.selection = Some(sel);
                    }
                    assert_eq!(s().selection().unwrap().len(), len);
                    self.replay_edit("draft-A1", w, cx);
                    self.quote_terminal(s().id, w, cx);
                    let expected = if len > 32768 {
                        "draft-A1".to_owned()
                    } else {
                        format!("draft-A1\n\n> {}\n\n", "x".repeat(len))
                    };
                    assert!(self.replay_draft(cx).0.as_ref() == expected);
                    assert_eq!(self.pending_attachments[0].media.id, "attachment-A1");
                }
                println!("PASS: PTY quote-limits");
            }
            "quote" => {
                assert!(PASTE_DECISION.take().is_none());
                assert!(self.terminal.drafts.is_empty());
                println!("PASS: PTY paste");
                self.quote_terminal(s().id, w, cx);
                assert!(self.replay_draft(cx).0.starts_with("draft-A1\n\n> READY"));
                assert!(self.replay_composer_focused(w, cx));
                assert_eq!(self.pending_attachments[0].media.id, "attachment-A1");
                println!("PASS: PTY quote");
            }
            "open-fence" | "partial" | "other-language" | "running" | "interrupted" | "long" => {
                let mut parts = vec![];
                let tool = matches!(stage, "running" | "interrupted");
                if tool {
                    parts.push(json!({"type":"tool_call","callId":"cmd","name":"shell","args":{"command":"echo never"}}));
                    if stage == "interrupted" {
                        parts.push(json!({"type":"tool_result","callId":"cmd","name":"shell","result":{"error_code":"cancelled"}}));
                    }
                    self.expanded_tools.insert(format!("tool:{stage}:cmd"));
                    self.activity_overrides
                        .insert(format!("activity:A1:{stage}:0"), ActivityExpansion::Expanded);
                } else {
                    let body = match stage {
                        "other-language" => "```rust\nfn main() {}\n```\n".to_owned(),
                        "long" => format!("```zsh\n{}```\n", long_script()),
                        _ => "```sh\necho incomplete\n".to_owned(),
                    };
                    parts.push(json!({"type":"text","text":body}));
                }
                let event = serde_json::from_value(json!({
                    "id":stage,"invocationId":stage,"responseId":stage,"author":"assistant",
                    "partial":stage=="partial","parts":parts
                }))
                .unwrap();
                let mut vm = SessionViewModel::from_replay(
                    "A1".into(),
                    String::new(),
                    String::new(),
                    String::new(),
                    matches!(stage, "partial" | "running"),
                    &[event],
                );
                assert_eq!(vm.turns.len(), 1);
                if tool {
                    assert_eq!(vm.turns[0].tool_calls.len(), 1);
                }
                vm.workspace_roots = self.current_vm.workspace_roots.clone();
                self.apply_session_replay(vm);
                self.follow_output = stage == "long";
                crate::ui::terminal::STAGE_TOOL.set(tool);
                crate::ui::terminal::STAGE_POSITION.take();
                self.replay_edit("draft-A1", w, cx);
            }
            "long-preview" => {
                assert!(self.terminal.drafts[&key].1.read(cx).value().as_ref() == long_script());
                assert_eq!(m.borrow().tabs.len(), 1);
                println!("PASS: PTY sources");
            }
            "replace-tab" => {
                PASTE_DECISION.set(Some(true));
                self.paste_terminal(s().id, long_script(), true, w, cx);
                assert!(PASTE_DECISION.take().is_none());
                self.close_terminal(s().id, w, cx);
                self.show_terminal(
                    Some(self.current_vm.workspace_roots[1].clone()),
                    true,
                    w,
                    cx,
                );
            }
            "replaced" => {
                assert_eq!(
                    self.banner_message.as_deref(),
                    Some("终端或输入已变更，未粘入")
                );
                assert_eq!(self.terminal.drafts[&key].0.target, Some(s().id));
                assert!(self.terminal.drafts[&key].1.read(cx).value().as_ref() == long_script());
                assert_eq!(Path::new(s().cwd()), home().join("B 中文"));
                assert_eq!(self.right_wb.active_terminal_tab_id(), Some(s().id));
                assert!(
                    !self.right_wb.tabs.iter().any(|t| {
                        matches!(t.kind, WorkbenchTabKind::Terminal { session_id: 1 })
                    })
                );
                self.banner_message = None;
                println!("PASS: PTY replaced");
            }
            "collapsed" | "expanded" => {
                assert_eq!(m.borrow().layouts[&g].expanded, stage == "expanded");
                assert_eq!(self.terminal.view.is_some(), stage == "expanded");
            }
            "groups" => {
                let mut m = m.borrow_mut();
                m.reap();
                assert_eq!(m.tabs.len(), 2, "Ctrl+Shift+` must open a new tab");
                assert_eq!(Path::new(s().cwd()), root);
                let other = home().join("C");
                let a3 = Group("A".into(), other.to_str().unwrap().into());
                let c = Group(g.0.clone(), "other-workspace".into());
                for _ in 0..7 {
                    for (group, dir) in [(&a3, &other), (&c, &root)] {
                        let tab = m.open(group.clone(), dir.clone()).unwrap();
                        tab.resize(terminal::Size {
                            rows: 20,
                            cols: 80,
                            width: 8,
                            height: 16,
                        });
                        assert_eq!(m.active(group).unwrap().id, tab.id);
                        assert_eq!(m.active(&g).unwrap().id, s().id);
                    }
                }
                assert_eq!(m.live_count(), terminal::MAX_LIVE_TABS);
                assert!(m.open(g, root).is_err());
            }
            "exited" => {
                assert_eq!(s().id, 3);
                // Exited tab retains last screen without consuming a live slot.
                assert_eq!(m.borrow().live_count(), terminal::MAX_LIVE_TABS - 1);
            }
            "tab-closed" => {
                assert_eq!(s().id, 2);
                assert!(m.borrow().get(3).is_none());
                assert_eq!(m.borrow().tabs.len(), terminal::MAX_LIVE_TABS - 1);
                println!("PASS: PTY cmd-w");
            }
            "wider" | "narrower" => {
                let path = self.preferences_path.as_ref().unwrap();
                assert!(path.is_file());
                let ratio = DesktopPreferences::load(path).right_workbench_ratio;
                assert_eq!(self.preferences.right_workbench_ratio, ratio);
                println!("panel {stage} ratio={ratio}");
                assert!(!self.sidebar_visible);
                let width = self.last_viewport_width * ratio;
                assert!((width - self.right_pane_widths().2).abs() < 1.);
            }
            "close" => {
                self.terminal.detach(cx);
                m.borrow_mut().shutdown();
            }
            "start" => {
                assert!(self.route().unwrap().group == g);
                replay_workbench_events(&mut self.current_vm);
                self.open_context_workbench_tab(cx);
                self.open_git_changes_tab(cx);
                self.open_git_diff_tab(
                    root.to_string_lossy().into_owned(),
                    "a.rs".into(),
                    false,
                    cx,
                );
                self.open_markdown_preview_tab("README.md".into(), cx);
                self.right_wb
                    .markdown_tabs
                    .get_mut("README.md")
                    .unwrap()
                    .source_mode = true;
                self.open_new_side_chat(Some("draft-side".into()), w, cx);
                self.open_plan_artifact_tab(PLAN_KEY, cx);
                self.right_wb.plan_tabs.get_mut(PLAN_KEY).unwrap().note_open = true;
                self.open_subagent_workbench_tab(
                    "A1".into(),
                    "workbench".into(),
                    "browser".into(),
                    cx,
                );
                self.show_terminal(None, true, w, cx);
                self.right_wb.width_ratio = Some(0.42);
                let dir = home().join("C");
                let other = m
                    .borrow_mut()
                    .open(Group("A".into(), dir.to_str().unwrap().into()), dir)
                    .unwrap();
                other.resize(terminal::Size {
                    rows: 20,
                    cols: 80,
                    width: 8,
                    height: 16,
                });
                self.terminal.insert(
                    key,
                    Draft {
                        source: "offline".into(),
                        text: "draft-pty".into(),
                        target: Some(1),
                    },
                    w,
                    cx,
                );
            }
            "restored" => {
                assert!(self.route().unwrap().group == g);
                assert!(self.right_wb.workbench_open && self.inspector_visible);
                assert_eq!(self.right_wb.width_ratio, Some(0.42));
                assert_eq!(self.right_wb.active_terminal_tab_id(), Some(s().id));
                let kinds: Vec<_> = self.right_wb.tabs.iter().map(|tab| &tab.kind).collect();
                assert!(matches!(
                    kinds.as_slice(),
                    [
                        WorkbenchTabKind::Context,
                        WorkbenchTabKind::GitChanges,
                        WorkbenchTabKind::GitDiff { preview: true, .. },
                        WorkbenchTabKind::Markdown { .. },
                        WorkbenchTabKind::SideChat { .. },
                        WorkbenchTabKind::PlanArtifact { .. },
                        WorkbenchTabKind::Subagent { .. },
                        WorkbenchTabKind::Terminal { .. },
                    ]
                ));
                assert_eq!(self.right_wb.plan_tabs[PLAN_KEY].raw_text, "# Test plan");
                assert!(self.right_wb.plan_tabs[PLAN_KEY].note_open);
                assert!(self.right_wb.markdown_tabs["README.md"].source_mode);
                let side = self.right_wb.side_chat_tabs.values().next().unwrap();
                assert!(side.composer.read(cx).value().contains("draft-side"));
                assert_eq!(self.replay_terminal_view().read(cx).session.id, s().id);
                assert_eq!(
                    self.terminal.drafts[&key].1.read(cx).value().as_ref(),
                    "draft-pty"
                );
                assert_eq!(self.replay_draft(cx).0.as_ref(), "draft-A1");
                assert_eq!(self.pending_attachments[0].media.id, "attachment-A1");
                println!("PASS: PTY restored");
            }
            "restored-new-tab" => {
                assert!(self.right_wb.workbench_open);
                assert_eq!(
                    self.right_wb.active_tab().unwrap().kind,
                    WorkbenchTabKind::NewTab
                );
                assert_eq!(self.right_wb.tabs.len(), 9);
                assert_eq!(
                    self.right_wb.tabs[7].kind,
                    WorkbenchTabKind::Terminal { session_id: s().id }
                );
                assert_eq!(m.borrow().tabs.len(), 2, "Cmd+T must not spawn a PTY");
                self.right_wb
                    .new_tab_search
                    .update(cx, |s, cx| s.set_value("query", w, cx));
                self.right_wb.workbench_expanded = true;
                println!("PASS: PTY restored-new-tab");
            }
            "collapse" => self.toggle_workbench(w, cx),
            "restored-open" | "restored-collapsed" => {
                assert_eq!(self.right_wb.workbench_open, stage == "restored-open");
                assert_eq!(self.right_wb.workbench_expanded, stage == "restored-open");
                assert_eq!(self.right_wb.tabs.len(), 9);
                assert_eq!(
                    self.right_wb.active_tab().unwrap().kind,
                    WorkbenchTabKind::NewTab
                );
                assert_eq!(
                    self.right_wb.new_tab_search.read(cx).value().as_ref(),
                    "query"
                );
                if !self.right_wb.workbench_open {
                    self.toggle_workbench(w, cx);
                    assert_eq!(self.right_wb.tabs.len(), 9);
                }
                println!("PASS: PTY {stage}");
            }
            _ => unreachable!(),
        }
        cx.notify();
    }
}
