use super::*;
use crate::markdown::incremental::IncrementalMarkdownDoc;
use crate::state::session_vm::{ArtifactStatus, TodoSnapshot, WorkDocument, todo_progress};
use crate::ui::markdown_view::render_markdown_doc_with_base;
use crate::ui::selectable_text::{selectable_text, with_surface_selection};
use gpui_base::FocusTrapElement as _;

#[derive(Default)]
pub(super) struct WorkPanel {
    pub(super) plan_mode: bool,
    reader: Option<Reader>,
}

// Side chats keep their own composer and history beneath the reader.
// Main-session documents use workbench tabs.
struct Reader {
    side_chat_id: String,
    key: String,
    focus: FocusHandle,
    previous: Option<FocusHandle>,
    note_open: bool,
    markdown: IncrementalMarkdownDoc,
}

#[derive(Clone, Copy)]
pub(crate) enum WorkAction {
    Execute,
    ExecuteWithCoding,
    ExitPlan,
    CopyPath,
    Reveal,
    Restore,
    Revise,
    Copy,
    Read,
    Close,
    ToggleNote,
}

pub(crate) type OnWorkAction = Rc<dyn Fn(WorkAction, &str, &mut Window, &mut App)>;

impl TukaApp {
    pub(super) fn work_reader_open(&self) -> bool {
        self.work.reader.is_some()
    }

    fn can_execute_plan(&self) -> bool {
        let sid = &self.current_vm.session_id;
        !sid.is_empty()
            && !self.session_loading
            && !self.current_vm.running
            && !self.running_sessions.contains(sid)
            && !self.compacting_sessions.contains(sid)
            && !self.pending_questions.contains_key(sid)
            && self.uploading_attachments == 0
            && !self.models_loading
            && self.models_error.is_none()
            && !self.models.is_empty()
    }

    pub(super) fn handle_work_action(
        &mut self,
        sid: &str,
        action: WorkAction,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(action, WorkAction::ExitPlan) {
            if let Some(st) = self.right_wb.side_chat_tabs.get_mut(sid) {
                st.plan_mode = false;
            } else {
                self.work.plan_mode = false;
            }
            cx.notify();
            return;
        }
        let Some(vm) = self.chat_vm(sid) else {
            return;
        };
        let side = self.right_wb.side_chat_tabs.get(sid);
        let artifacts = vm.work_artifacts();
        let doc = artifacts.documents.iter().find(|doc| doc.key == key);
        if self.api.remote.is_some() && matches!(action, WorkAction::Reveal | WorkAction::Restore) {
            return self.set_banner("远端仅展示已投影的内容", false, cx);
        }
        match action {
            WorkAction::ExitPlan => unreachable!(),
            WorkAction::Read => {
                let Some(doc) = doc else { return };
                if side.is_some() {
                    let focus = cx.focus_handle();
                    let previous = window.focused(cx);
                    focus.focus(window, cx);
                    self.work.reader = Some(Reader {
                        side_chat_id: sid.to_owned(),
                        key: key.to_owned(),
                        focus,
                        previous,
                        note_open: false,
                        markdown: IncrementalMarkdownDoc::from_complete(doc.markdown),
                    });
                } else {
                    self.open_plan_artifact_tab(key, cx);
                }
            }
            WorkAction::Close => {
                if side.is_some() {
                    self.close_work_overlay(window, cx);
                } else {
                    self.close_plan_artifact_tab(key, window, cx);
                }
            }
            WorkAction::ToggleNote => {
                if side.is_some() {
                    if let Some(reader) = &mut self.work.reader {
                        reader.note_open = !reader.note_open;
                    }
                } else if let Some(plan) = self.right_wb.plan_tabs.get_mut(key) {
                    plan.note_open = !plan.note_open;
                }
            }
            WorkAction::Restore => {
                let Some(doc) = doc.filter(|d| d.unavailable) else {
                    return;
                };
                let (Some(id), Some(file)) = (doc.artifact_id, doc.file) else {
                    return;
                };
                let (id, file, content) = (id.to_owned(), file.to_owned(), doc.markdown.to_owned());
                let api = self.api.clone();
                let sid = sid.to_owned();
                let task = self
                    .rt
                    .spawn(async move { api.restore_artifact(&sid, &id, &file, &content).await });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |this, cx| match result {
                        Ok(Ok(path)) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(path));
                            this.set_banner("已恢复独立副本并复制路径", false, cx);
                        }
                        _ => this.set_banner("恢复失败，请刷新会话并核对历史正文", true, cx),
                    });
                })
                .detach();
            }
            WorkAction::Reveal => {
                if let Some(path) = doc.and_then(|d| d.file_path) {
                    cx.reveal_path(std::path::Path::new(path));
                }
            }
            WorkAction::CopyPath => {
                let Some(path) = doc.and_then(|d| d.file_path) else {
                    return;
                };
                cx.write_to_clipboard(ClipboardItem::new_string(path.to_owned()));
                self.set_banner("已复制文件路径，可粘贴至同一 Tuka 的新会话", false, cx);
            }
            WorkAction::Copy => {
                let Some(doc) = doc else { return };
                cx.write_to_clipboard(ClipboardItem::new_string(doc.markdown.to_owned()));
                self.set_banner("已复制 Markdown", false, cx);
            }
            WorkAction::Revise | WorkAction::Execute | WorkAction::ExecuteWithCoding => {
                let Some(doc) = doc.filter(|doc| doc.is_plan()) else {
                    return;
                };
                let title = doc.title.to_owned();
                let revision = doc.revision;
                let artifact_id = doc.artifact_id.map(str::to_owned);
                let composer = side
                    .map(|st| st.composer.clone())
                    .unwrap_or_else(|| self.composer_input.clone());
                let is_latest = artifacts.latest_plan().is_some_and(|p| p.key == key);
                if matches!(action, WorkAction::Revise) {
                    if !is_latest {
                        let draft = composer.read(cx).value();
                        if draft.trim().is_empty() {
                            let prefix = match artifact_id.as_deref() {
                                Some(id) if !id.is_empty() => format!(
                                    "基于实施方案《{title}》(v{revision}, artifact_id: {id})修订："
                                ),
                                _ => format!("基于实施方案《{title}》(v{revision})修订："),
                            };
                            let end = prefix.len();
                            composer.update(cx, |s, cx| {
                                s.set_value(prefix, window, cx);
                                s.set_selected_range(end..end, cx);
                            });
                        }
                    }
                    self.work.reader = None;
                    if side.is_none() {
                        self.right_wb.workbench_expanded = false;
                        self.follow_output = true;
                        self.timeline_scroll.scroll_to_bottom();
                    }
                    composer.focus_handle(cx).focus(window, cx);
                } else {
                    let ready = if let Some(st) = side {
                        self.side_chat_ready(st)
                            && self.work.reader.as_ref().is_some_and(|r| {
                                r.side_chat_id == sid
                                    && r.key == key
                                    && r.markdown.raw_text() == doc.markdown
                            })
                    } else {
                        self.can_execute_plan()
                            && self
                                .right_wb
                                .plan_tabs
                                .get(key)
                                .is_some_and(|p| p.raw_text == doc.markdown)
                    };
                    if !ready {
                        return;
                    }
                    let via_coding = matches!(action, WorkAction::ExecuteWithCoding);
                    let (message, has_note) = {
                        let draft = composer.read(cx).value();
                        plan_execute_message(
                            &title,
                            revision,
                            artifact_id.as_deref(),
                            &draft,
                            via_coding,
                        )
                    };
                    if side.is_some() {
                        if has_note {
                            composer.update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        if let Some(st) = self.right_wb.side_chat_tabs.get_mut(sid) {
                            st.plan_mode = false;
                        }
                        self.close_work_overlay(window, cx);
                        self.dispatch_side_chat_message(sid.to_owned(), message, window, cx);
                        return;
                    }
                    if has_note {
                        composer.update(cx, |s, cx| s.set_value("", window, cx));
                    }
                    self.work.plan_mode = false;
                    self.close_plan_artifact_tab(key, window, cx);
                    self.close_work_overlay(window, cx);
                    self.dispatch_message_with_attachments(message, Vec::new(), Vec::new(), cx);
                }
            }
        }
        cx.notify();
    }
}
impl WorkDocument<'_> {
    fn kind_label(&self) -> &'static str {
        if self.is_plan() {
            "实施方案"
        } else {
            "完工说明"
        }
    }
}

fn artifact_status_badge(
    status: ArtifactStatus,
    theme: &gpui_component::Theme,
) -> (&'static str, gpui::Hsla) {
    match status {
        ArtifactStatus::Historical => ("历史版本", theme.muted_foreground),
        ArtifactStatus::Current => ("当前版本", theme.primary),
    }
}

fn work_button(
    scope: &str,
    key: &str,
    id: &str,
    label: &str,
    action: WorkAction,
    on_action: &OnWorkAction,
) -> Button {
    let on_action = on_action.clone();
    let key = key.to_owned();
    Button::new(named_id(format!("{scope}:{key}:{id}")))
        .small()
        .flex_shrink_0()
        .label(label.to_owned())
        .accessibility_label(label.to_owned())
        .on_click(move |_, window, cx| on_action(action, &key, window, cx))
}

impl TukaApp {
    pub(super) fn close_work_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(reader) = self.work.reader.take() {
            reader
                .previous
                .unwrap_or_else(|| self.focus_handle.clone())
                .focus(window, cx);
        } else {
            return false;
        }
        cx.notify();
        true
    }

    pub(crate) fn render_inline_work_document(
        doc: &WorkDocument<'_>,
        action: &OnWorkAction,
        pending: bool,
        cx: &App,
    ) -> gpui::AnyElement {
        let theme = cx.theme();
        let key = doc.key.clone();
        let read = action.clone();
        let hover_bg = theme.secondary.opacity(0.38);
        let hover_border = if pending {
            theme.primary.opacity(0.45)
        } else {
            theme.border
        };
        v_flex()
            .id(named_id(format!("artifact:{key}")))
            .role(Role::Article)
            .aria_label(doc.title.to_owned())
            .w_full()
            .min_w_0()
            .gap_1p5()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.23))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg).border_color(hover_border))
            .on_click(move |_, window, cx| {
                if !TextSelection::has_selection(window, cx) {
                    read(WorkAction::Read, &key, window, cx);
                }
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(IconName::FileText).small())
                    .child(
                        div()
                            .id(named_id(format!("timeline:{}:title", doc.key)))
                            .role(Role::Heading)
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_semibold()
                            .line_clamp(2)
                            .child(doc.title.to_owned()),
                    )
                    .child(status_badge(doc, cx))
                    .child(
                        div()
                            .flex_shrink_0()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(more_menu("timeline", doc, action)),
                    ),
            )
            .children(summary(doc).map(|text| {
                div()
                    .w_full()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .line_clamp(2)
                    .child(text)
            }))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(if pending {
                                theme.primary
                            } else {
                                theme.muted_foreground
                            })
                            .child(if pending {
                                "点击审阅方案 →"
                            } else {
                                "点击查看全文 →"
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .when(doc.unavailable, |row| {
                                row.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.warning)
                                        .child("文件不可用"),
                                )
                            })
                            .when(doc.file_path.is_some(), |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_mouse_up(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .child(
                                            work_button(
                                                "timeline",
                                                &doc.key,
                                                "path",
                                                "复制路径",
                                                WorkAction::CopyPath,
                                                action,
                                            )
                                            .ghost(),
                                        ),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn work_strip(
        &self,
        latest_plan: Option<&WorkDocument<'_>>,
        action: &OnWorkAction,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        self.work_strip_for(
            self.work.plan_mode,
            latest_plan,
            "review",
            "work-strip",
            "tuka.chat.plan_review",
            action,
            cx,
        )
    }

    pub(super) fn work_strip_for(
        &self,
        plan_mode: bool,
        latest_plan: Option<&WorkDocument<'_>>,
        scope: &str,
        strip_id: &str,
        a11y_id: &str,
        action: &OnWorkAction,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if !plan_mode {
            return None;
        }
        let label = match latest_plan {
            Some(doc) => format!("Plan 模式 · {}", doc.title),
            None => "Plan 模式 · 仅调研与编写方案，不做实际变更".to_owned(),
        };
        let mut strip = h_flex()
            .id(named_id(strip_id.to_owned()))
            .relative()
            .w_full()
            .min_w_0()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(cx.theme().secondary.opacity(0.5))
            .accessibility_id(a11y_id.to_owned())
            .role(Role::Region)
            .aria_label("计划模式")
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_medium()
                    .child(label),
            );
        if let Some(doc) = latest_plan {
            strip = strip.child(
                work_button(
                    scope,
                    &doc.key,
                    "read",
                    "审阅方案",
                    WorkAction::Read,
                    action,
                )
                .primary(),
            );
        }
        strip = strip.child(
            work_button(
                scope,
                "plan",
                "exit",
                "退出 Plan",
                WorkAction::ExitPlan,
                action,
            )
            .ghost(),
        );
        Some(strip.into_any_element())
    }

    pub(super) fn sync_work_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let work = self.current_vm.work_artifacts();
        // Keep Plan tabs in the Right Workbench synchronized when document content updates.
        if !self.right_wb.restoring && !self.right_wb.plan_tabs.is_empty() {
            let mut to_update: Vec<(String, String)> = Vec::new();
            let mut to_remove: Vec<String> = Vec::new();
            for (k, st) in &self.right_wb.plan_tabs {
                if let Some(doc) = work.documents.iter().find(|d| d.key == *k) {
                    if doc.markdown != st.raw_text {
                        to_update.push((k.clone(), doc.markdown.to_string()));
                    }
                } else {
                    to_remove.push(k.clone());
                }
            }
            for (k, md) in to_update {
                if let Some(st) = self.right_wb.plan_tabs.get_mut(&k) {
                    st.markdown = IncrementalMarkdownDoc::from_complete(&md);
                    st.raw_text = md;
                }
            }
            for k in to_remove {
                self.right_wb.plan_tabs.remove(&k);
            }
        }
        if self.work.reader.as_ref().is_some_and(|r| {
            self.active_page != ActivePage::Chat
                || self.chat_vm(&r.side_chat_id).is_none_or(|vm| {
                    !vm.work_artifacts()
                        .documents
                        .iter()
                        .any(|d| d.key == r.key && d.markdown == r.markdown.raw_text())
                })
        }) {
            self.work.reader = None;
            if self.active_page == ActivePage::Chat {
                self.focus_handle.focus(window, cx);
            }
        }
    }

    pub(super) fn render_plan_document_panel(
        &self,
        doc: &WorkDocument<'_>,
        plan: &super::right_workbench::PlanTabState,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let action = self.work_handler(cx);
        let theme = cx.theme();
        let mut panel = v_flex()
            .id(named_id(format!("wb-plan:{}", doc.key)))
            .accessibility_id("tuka.work.reader")
            .flex_1()
            .w_full()
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .bg(theme.background)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(36.))
                    .w_full()
                    .gap_2()
                    .px_3()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.75))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_semibold()
                            .child(doc.kind_label()),
                    )
                    .child(status_badge(doc, cx))
                    .when(doc.file_path.is_some(), |h| {
                        h.child(
                            work_button(
                                "reader",
                                &doc.key,
                                "path",
                                "复制路径",
                                WorkAction::CopyPath,
                                &action,
                            )
                            .ghost(),
                        )
                    })
                    .child(more_menu("reader", doc, &action)),
            );
        let heading = doc
            .markdown
            .trim_start()
            .lines()
            .next()
            .and_then(|s| s.strip_prefix("# "))
            .map(str::trim);
        let root = self.workspace_root_for_path(doc.file_path);
        let doc_dir = doc
            .file_path
            .and_then(super::right_workbench::markdown_parent_dir);
        let body = with_surface_selection(&self.right_wb.selection, || {
            v_flex()
                .w_full()
                .max_w(px(760.))
                .min_w_0()
                .mx_auto()
                .py_5()
                .gap_3()
                .when(heading != Some(doc.title.trim()), |b| {
                    b.child(div().text_xl().font_semibold().child(selectable_text(
                        named_id(format!("reader-title:{}", doc.key)),
                        doc.title.to_owned(),
                    )))
                })
                .children(doc.source.map(|s| {
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("导入自 {s}"))
                }))
                .when(doc.unavailable, |b| {
                    b.child(div().text_sm().child("文件不可用 · 可从更多菜单恢复副本"))
                })
                .child(
                    gpui::image_cache(self.session_image_cache.clone()).child(
                        render_markdown_doc_with_base(
                            &format!("reader:{}", doc.key),
                            &plan.markdown,
                            &root,
                            doc_dir.as_deref(),
                            &self.api,
                            Some(&Self::work_preview(cx)),
                            cx,
                        ),
                    ),
                )
        });
        let owner = cx.weak_entity();
        let menu_open = self.right_wb.context_menu_open.clone();
        let quote_overlay = self.workbench_quote_overlay(cx);
        panel = panel.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    div()
                        .size_full()
                        .px_5()
                        .child(body)
                        .overflow_y_scrollbar()
                        .id(named_id(format!("reader-body:{}", doc.key)))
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
                        .contain_text_selection("wb-plan-selection"),
                )
                .child(quote_overlay),
        );
        if doc.is_plan() {
            let draft = self.composer_input.read(cx).value();
            let note = draft.trim();
            let disabled = !self.can_execute_plan();
            let mut footer = v_flex()
                .flex_shrink_0()
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.sidebar)
                .px_4()
                .py_3()
                .gap_2()
                .text_sm();
            if !note.is_empty() {
                footer = footer
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(format!("执行将附上草稿：{note}")),
                            )
                            .child(
                                work_button(
                                    "reader",
                                    &doc.key,
                                    "note",
                                    if plan.note_open {
                                        "收起"
                                    } else {
                                        "核对附注"
                                    },
                                    WorkAction::ToggleNote,
                                    &action,
                                )
                                .ghost(),
                            ),
                    )
                    .when(plan.note_open, |f| {
                        f.child(
                            div()
                                .id("approval-note")
                                .max_h(window.viewport_size().height * 0.16)
                                .overflow_y_scroll()
                                .child(note.to_owned()),
                        )
                    });
            }
            if !self.pending_attachments.is_empty() {
                footer = footer.child("附件不会随本次快捷执行发送，将留在输入框中。");
            }
            let hint = if self.current_vm.running
                || self.running_sessions.contains(&self.current_vm.session_id)
            {
                "本轮结束后可执行"
            } else if self.uploading_attachments > 0 {
                "等待附件上传完成"
            } else if self
                .pending_questions
                .contains_key(&self.current_vm.session_id)
            {
                "请先回答待确认问题"
            } else if disabled {
                "等待会话和模型就绪"
            } else {
                "确认后执行，或在左侧对话修订"
            };
            let coding_tooltip = coding_execute_tooltip(self.chat_models.coding_badge().as_deref());
            panel = panel.child(
                footer.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(hint),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    work_button(
                                        "reader",
                                        &doc.key,
                                        "revise",
                                        "提出修改",
                                        WorkAction::Revise,
                                        &action,
                                    )
                                    .ghost(),
                                )
                                .child(
                                    work_button(
                                        "reader",
                                        &doc.key,
                                        "execute-coding",
                                        if note.is_empty() {
                                            "编码子代理执行"
                                        } else {
                                            "附注交由子代理"
                                        },
                                        WorkAction::ExecuteWithCoding,
                                        &action,
                                    )
                                    .icon(Icon::new(IconName::Terminal).xsmall())
                                    .tooltip(coding_tooltip)
                                    .secondary()
                                    .disabled(disabled),
                                )
                                .child(
                                    work_button(
                                        "reader",
                                        &doc.key,
                                        "execute",
                                        if note.is_empty() {
                                            "按此方案执行"
                                        } else {
                                            "附注并执行"
                                        },
                                        WorkAction::Execute,
                                        &action,
                                    )
                                    .primary()
                                    .disabled(disabled),
                                ),
                        ),
                ),
            );
        }
        panel
    }

    pub(super) fn work_reader(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let reader = self.work.reader.as_ref()?;
        let side = self.right_wb.side_chat_tabs.get(&reader.side_chat_id)?;
        let artifacts = side.vm.work_artifacts();
        let doc = artifacts.documents.iter().find(|d| d.key == reader.key)?;
        let action = self.work_handler_for(&reader.side_chat_id, cx);
        let theme = cx.theme();
        let mut panel = v_flex()
            .w_full()
            .max_w(px(1040.))
            .h_full()
            .min_h_0()
            .rounded_xl()
            .overflow_hidden()
            .bg(theme.background)
            .shadow_lg()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_semibold()
                            .child(doc.kind_label()),
                    )
                    .child(status_badge(doc, cx))
                    .when(doc.file_path.is_some(), |h| {
                        h.child(
                            work_button(
                                "reader",
                                &doc.key,
                                "path",
                                "复制路径",
                                WorkAction::CopyPath,
                                &action,
                            )
                            .ghost(),
                        )
                    })
                    .child(more_menu("reader", doc, &action))
                    .child(
                        work_button(
                            "reader",
                            &doc.key,
                            "close",
                            "关闭",
                            WorkAction::Close,
                            &action,
                        )
                        .ghost(),
                    ),
            );
        let heading = doc
            .markdown
            .trim_start()
            .lines()
            .next()
            .and_then(|s| s.strip_prefix("# "))
            .map(str::trim);
        let root = self.workspace_root_for_path(doc.file_path);
        let doc_dir = doc
            .file_path
            .and_then(super::right_workbench::markdown_parent_dir);
        let body = v_flex()
            .w_full()
            .max_w(px(820.))
            .min_w_0()
            .mx_auto()
            .py_5()
            .gap_3()
            .when(heading != Some(doc.title.trim()), |b| {
                b.child(div().text_xl().font_semibold().child(doc.title.to_owned()))
            })
            .children(doc.source.map(|s| {
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("导入自 {s}"))
            }))
            .when(doc.unavailable, |b| {
                b.child(div().text_sm().child("文件不可用 · 可从更多菜单恢复副本"))
            })
            .child(gpui::image_cache(self.session_image_cache.clone()).child(
                render_markdown_doc_with_base(
                    &format!("reader:{}", doc.key),
                    &reader.markdown,
                    &root,
                    doc_dir.as_deref(),
                    &self.api,
                    Some(&Self::work_preview(cx)),
                    cx,
                ),
            ));
        let reader_banner_owner = cx.weak_entity();
        panel = panel.child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px_4()
                .child(body)
                .overflow_y_scrollbar()
                .id(named_id(format!("reader-body:{}", doc.key)))
                .context_menu(move |menu, window, cx| {
                    let banner_owner = reader_banner_owner.clone();
                    crate::ui::markdown_view::populate_markdown_context_menu(
                        menu,
                        window,
                        cx,
                        Some(Arc::new(move |msg, cx| {
                            let _ = banner_owner.update(cx, |this, cx| {
                                this.set_banner(msg, false, cx);
                            });
                        })),
                    )
                }),
        );
        if doc.is_plan() {
            let draft = side.composer.read(cx).value();
            let note = draft.trim();
            let disabled = !self.side_chat_ready(side);
            let mut footer = v_flex()
                .flex_shrink_0()
                .border_t_1()
                .border_color(theme.border)
                .px_4()
                .py_3()
                .gap_2()
                .text_sm();
            if !note.is_empty() {
                footer = footer
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(format!("执行将附上草稿：{note}")),
                            )
                            .child(
                                work_button(
                                    "reader",
                                    &doc.key,
                                    "note",
                                    if reader.note_open {
                                        "收起"
                                    } else {
                                        "核对附注"
                                    },
                                    WorkAction::ToggleNote,
                                    &action,
                                )
                                .ghost(),
                            ),
                    )
                    .when(reader.note_open, |f| {
                        f.child(
                            div()
                                .id("approval-note")
                                .max_h(window.viewport_size().height * 0.16)
                                .overflow_y_scroll()
                                .child(note.to_owned()),
                        )
                    });
            }
            let hint = if side.vm.running {
                "侧边会话本轮结束后可执行"
            } else if disabled {
                "等待侧边会话和模型就绪"
            } else {
                "将在当前侧边会话中执行"
            };
            let coding_tooltip = coding_execute_tooltip(self.chat_models.coding_badge().as_deref());
            panel = panel.child(
                footer.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(hint),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    work_button(
                                        "reader",
                                        &doc.key,
                                        "revise",
                                        "提出修改",
                                        WorkAction::Revise,
                                        &action,
                                    )
                                    .ghost(),
                                )
                                .child(
                                    work_button(
                                        "reader",
                                        &doc.key,
                                        "execute-coding",
                                        if note.is_empty() {
                                            "编码子代理执行"
                                        } else {
                                            "附注交由子代理"
                                        },
                                        WorkAction::ExecuteWithCoding,
                                        &action,
                                    )
                                    .icon(Icon::new(IconName::Terminal).xsmall())
                                    .tooltip(coding_tooltip)
                                    .secondary()
                                    .disabled(disabled),
                                )
                                .child(
                                    work_button(
                                        "reader",
                                        &doc.key,
                                        "execute",
                                        if note.is_empty() {
                                            "按此方案执行"
                                        } else {
                                            "附注并执行"
                                        },
                                        WorkAction::Execute,
                                        &action,
                                    )
                                    .primary()
                                    .disabled(disabled),
                                ),
                        ),
                ),
            );
        }
        Some(
            div()
                .id("work-reader")
                .role(Role::Dialog)
                .aria_label(format!("审阅 · {}", doc.title))
                .accessibility_id("tuka.work.reader")
                .track_focus(&reader.focus)
                .absolute()
                .inset_0()
                .occlude()
                .bg(gpui::black().opacity(0.38))
                .flex()
                .items_center()
                .justify_center()
                .p(if window.viewport_size().width < px(720.) {
                    px(6.)
                } else {
                    px(24.)
                })
                .child(panel)
                .focus_trap("work-reader-trap", &reader.focus)
                .into_any_element(),
        )
    }
}
fn plan_execute_message(
    title: &str,
    revision: u64,
    artifact_id: Option<&str>,
    draft: &str,
    via_coding: bool,
) -> (String, bool) {
    let prefix = if via_coding { "/coding " } else { "" };
    let target_ref = match artifact_id {
        Some(id) if !id.is_empty() => {
            format!("{prefix}按实施方案《{title}》(v{revision}, artifact_id: {id})开始执行。")
        }
        _ => format!("{prefix}按实施方案《{title}》(v{revision})开始执行。"),
    };
    let raw_note = draft.trim();
    let note = if via_coding {
        match WorkCommand::parse(raw_note) {
            Some(WorkCommand::Coding(rest)) => rest.trim(),
            _ => raw_note,
        }
    } else {
        raw_note
    };
    if note.is_empty() {
        (target_ref, !raw_note.is_empty())
    } else {
        (format!("{target_ref}\n\n补充说明：{note}"), true)
    }
}

fn coding_execute_tooltip(coding_badge: Option<&str>) -> String {
    match coding_badge {
        Some(badge) => format!("通过编码子代理异步执行（{badge}）"),
        None => "通过编码子代理异步执行（跟随对话模型）".to_owned(),
    }
}

fn summary(doc: &WorkDocument<'_>) -> Option<String> {
    let mut fence = None;
    let text = doc
        .summary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            doc.markdown.lines().find_map(|line| {
                let s = line.trim();
                if let Some(mark) = fence {
                    if s.starts_with(mark) {
                        fence = None;
                    }
                    return None;
                }
                if let Some(mark) = ["```", "~~~"].into_iter().find(|m| s.starts_with(m)) {
                    fence = Some(mark);
                    return None;
                }
                if line.starts_with("    ")
                    || s.is_empty()
                    || s.starts_with(['#', '|', '!', '<'])
                    || s.contains('|')
                    || s == doc.title
                    || s == "---"
                {
                    return None;
                }
                Some(s)
            })
        })?;
    Some(
        text.chars()
            .take(240)
            .collect::<String>()
            .replace(['\r', '\n'], " "),
    )
}

fn status_badge(doc: &WorkDocument<'_>, cx: &App) -> impl IntoElement {
    let (status, color) = artifact_status_badge(doc.status, cx.theme());
    div()
        .flex_shrink_0()
        .px_1p5()
        .py_0p5()
        .rounded_md()
        .text_xs()
        .text_color(color)
        .bg(color.opacity(0.10))
        .child(format!("v{} · {status}", doc.revision))
}
fn more_menu(scope: &str, doc: &WorkDocument<'_>, action: &OnWorkAction) -> impl IntoElement {
    let key = doc.key.clone();
    let action = action.clone();
    let reveal = doc.file_path.is_some();
    let restore = doc.unavailable && doc.artifact_id.is_some() && doc.file.is_some();
    let revise = doc.is_plan() && !doc.unavailable;
    Button::new(named_id(format!("{scope}:{key}:more")))
        .ghost()
        .small()
        .accessibility_label("文档操作")
        .tooltip("更多操作")
        .icon(Icon::new(IconName::Ellipsis).small())
        .dropdown_menu(move |mut menu, _, _| {
            for (visible, label, op) in [
                (true, "复制 Markdown", WorkAction::Copy),
                (reveal, "定位文件", WorkAction::Reveal),
                (restore, "恢复副本并复制路径", WorkAction::Restore),
                (revise, "基于此版修订", WorkAction::Revise),
            ] {
                if visible {
                    let key = key.clone();
                    let action = action.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .on_click(move |_, window, cx| action(op, &key, window, cx)),
                    );
                }
            }
            menu
        })
}

fn current_task(t: TodoSnapshot<'_>) -> Option<&str> {
    t.items
        .iter()
        .find(|i| i["status"] == "in_progress")
        .or_else(|| t.items.iter().find(|i| i["status"] == "pending"))?
        .get("content")?
        .as_str()
}

fn progress_label(t: TodoSnapshot<'_>) -> String {
    let (done, total) = todo_progress(t.items);
    if t.finished() {
        return if done == total {
            format!("✓ {done} 项已完成")
        } else {
            format!("已结束 · {done} 完成 · {} 取消", total - done)
        };
    }
    let mut label = format!("任务清单 {done}/{total}");
    if let Some(item) = t.items.iter().find(|i| i["status"] == "blocked") {
        label.push_str(" · 阻塞");
        let content = item["content"].as_str().unwrap_or_default().trim();
        if !content.is_empty() {
            label.push_str(&format!(" · {content}"));
        }
        let reason = item["reason"].as_str().unwrap_or_default().trim();
        if !reason.is_empty() {
            label.push_str(&format!("：{reason}"));
        }
    } else if let Some(current) = current_task(t).map(str::trim).filter(|s| !s.is_empty()) {
        label.push_str(&format!(" · {current}"));
    }
    label
}

pub(crate) fn progress_event(
    key: &str,
    t: TodoSnapshot<'_>,
    expanded: bool,
    toggle: crate::ui::AppCallback<String>,
    cx: &App,
) -> gpui::AnyElement {
    let label = progress_label(t);
    let theme = cx.theme();
    let finished = t.finished();
    let blocked = t.items.iter().any(|i| i["status"] == "blocked");
    let color = if blocked {
        theme.warning
    } else if finished {
        theme.muted_foreground
    } else {
        theme.foreground.opacity(0.88)
    };
    let toggle_key = key.to_owned();
    let mut row = v_flex()
        .w_full()
        .min_w_0()
        .gap_1()
        .rounded(px(10.))
        .border_1()
        .border_color(cx.theme().border.opacity(0.65))
        .bg(cx.theme().muted.opacity(0.35))
        .p_1()
        .child(
            Button::new(named_id(key.to_owned()))
                .accessibility_id(format!("tuka.chat.{key}"))
                .ghost()
                .small()
                .w_full()
                .aria_expanded(expanded)
                .accessibility_label(label.clone())
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .text_color(color)
                        .child(
                            Icon::new(if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .small(),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .when(!finished, |text| text.font_medium())
                                .child(label),
                        ),
                )
                .on_click(move |_, _, cx| toggle(toggle_key.clone(), cx)),
        );
    if expanded {
        row = row.child(
            div()
                .id(named_id(format!("{key}:list")))
                .w_full()
                .max_h(px(340.))
                .restrict_scroll_to_axis()
                .border_t_1()
                .border_color(theme.border.opacity(0.45))
                .px_3()
                .py_2()
                .child(render_todos(t.items, cx))
                .overflow_y_scrollbar(),
        );
    }
    row.into_any_element()
}
fn render_todos(items: &[serde_json::Value], cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let mut list = v_flex().gap_2().w_full().min_w_0().text_sm();
    for item in items {
        let active = item["status"] == "in_progress";
        let (mark, color) = match item["status"].as_str() {
            Some("completed") => ("✓", theme.muted_foreground),
            Some("in_progress") => ("◉", theme.primary),
            Some("blocked") => ("阻塞", theme.warning),
            Some("cancelled") => ("取消", theme.muted_foreground),
            _ => ("○", theme.foreground),
        };
        list = list.child(
            h_flex()
                .items_start()
                .w_full()
                .gap_2()
                .text_color(color)
                .child(div().w(px(34.)).flex_shrink_0().text_center().child(mark))
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .when(active, |v| v.font_semibold())
                        .child(item["content"].as_str().unwrap_or_default().to_owned())
                        .children(
                            item["reason"]
                                .as_str()
                                .filter(|s| !s.trim().is_empty())
                                .map(|s| div().font_normal().text_xs().child(s.to_owned())),
                        ),
                ),
        );
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_distinguishes_blocked_cancelled_and_done() {
        fn snapshot(items: &[serde_json::Value]) -> TodoSnapshot<'_> {
            TodoSnapshot { work_id: None, items }
        }
        let mut items = [
            json!({"id":"a","status":"completed","content":"Read"}),
            json!({"id":"b","status":"blocked","content":"Run","reason":"缺少输入"}),
            json!({"id":"c","status":"in_progress","content":"Verify"}),
        ];
        assert!(!snapshot(&items).finished());
        assert_eq!(
            progress_label(snapshot(&items)),
            "任务清单 1/3 · 阻塞 · Run：缺少输入"
        );
        items[1]["reason"] = json!("");
        assert_eq!(
            progress_label(snapshot(&items)),
            "任务清单 1/3 · 阻塞 · Run"
        );
        items[1]["status"] = json!("pending");
        assert_eq!(progress_label(snapshot(&items)), "任务清单 1/3 · Verify");
        assert_eq!(progress_label(snapshot(&items[..2])), "任务清单 1/2 · Run");
        items[1]["content"] = json!(" ");
        assert_eq!(progress_label(snapshot(&items[..2])), "任务清单 1/2");
        items[1]["status"] = json!("cancelled");
        assert!(snapshot(&items[..2]).finished());
        assert_eq!(
            progress_label(snapshot(&items[..2])),
            "已结束 · 1 完成 · 1 取消"
        );
        items[1]["status"] = json!("completed");
        assert_eq!(progress_label(snapshot(&items[..2])), "✓ 2 项已完成");
    }

    #[test]
    fn card_summary_prefers_metadata_and_skips_markdown_structure() {
        let mut call = ToolCallItem {
            invocation_id: "i".into(),
            call_id: "a".into(),
            name: "write_artifact".into(),
            args: Some(
                json!({"type":"implementation_plan","title":"示例","summary":"摘要","content":"# 示例\n```rs\nlet x=1;\n```\n|x|y|\n\n正文"}),
            ),
            result: Some(json!({"artifact_id":"a","revision":1})),
            completed: true,
            patch_files: vec![],
            background_status: None,
            edit_preview: Default::default(),
        };
        assert_eq!(
            summary(&WorkDocument::from_call(&call).unwrap()).as_deref(),
            Some("摘要")
        );
        call.args.as_mut().unwrap()["summary"] = json!(null);
        assert_eq!(
            summary(&WorkDocument::from_call(&call).unwrap()).as_deref(),
            Some("正文")
        );
    }

    #[test]
    fn plan_execute_message_formats_direct_and_coding_modes() {
        assert_eq!(
            plan_execute_message("迁移方案", 0, Some("art-1"), "", false),
            (
                "按实施方案《迁移方案》(v0, artifact_id: art-1)开始执行。".to_owned(),
                false
            )
        );
        assert_eq!(
            plan_execute_message("迁移方案", 2, Some("art-1"), "", true),
            (
                "/coding 按实施方案《迁移方案》(v2, artifact_id: art-1)开始执行。".to_owned(),
                false
            )
        );
        assert_eq!(
            plan_execute_message("迁移方案", 1, None, "补齐单测", true),
            (
                "/coding 按实施方案《迁移方案》(v1)开始执行。\n\n补充说明：补齐单测".to_owned(),
                true
            )
        );
        assert_eq!(
            plan_execute_message("迁移方案", 1, Some("art-1"), "/coding 先改接口", true),
            (
                "/coding 按实施方案《迁移方案》(v1, artifact_id: art-1)开始执行。\n\n补充说明：先改接口".to_owned(),
                true
            )
        );
        assert_eq!(
            plan_execute_message("迁移方案", 1, Some("art-1"), "/coding", true),
            (
                "/coding 按实施方案《迁移方案》(v1, artifact_id: art-1)开始执行。".to_owned(),
                true
            )
        );
    }
}
