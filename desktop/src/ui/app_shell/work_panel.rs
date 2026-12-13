use super::*;
use crate::markdown::incremental::IncrementalMarkdownDoc;
use crate::state::session_vm::{ArtifactStatus, TodoSnapshot, WorkDocument, todo_progress};
use crate::ui::markdown_view::render_markdown_doc;
use gpui_base::FocusTrapElement as _;

#[derive(Default)]
pub(super) struct WorkPanel {
    pub(super) exiting: bool,
    todos_open: Option<String>,
    reader: Option<Reader>,
}

struct Reader {
    key: String,
    ticket: Option<String>,
    focus: FocusHandle,
    previous: Option<FocusHandle>,
    note_open: bool,
    markdown: IncrementalMarkdownDoc,
}

#[derive(Clone, Copy)]
pub(crate) enum WorkAction {
    Approve,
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
    pub(super) fn exit_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.work.exiting = true;
        let draft = self.composer_input.read(cx).value();
        cx.notify();
        let sid = self.current_vm.session_id.clone();
        let id = sid.clone();
        let api = self.api.clone();
        let ticket = self
            .current_vm
            .work_artifacts()
            .pending()
            .and_then(|doc| doc.ticket)
            .unwrap_or_default()
            .to_owned();
        let task = self
            .rt
            .spawn(async move { api.change_work_mode(&id, "auto", &ticket).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.current_vm.session_id != sid {
                    return;
                }
                this.work.exiting = false;
                cx.notify();
                match result {
                    Ok(Ok(detail)) => {
                        if let Some(event) = detail
                            .events
                            .iter()
                            .rev()
                            .find(|e| e.parts.iter().any(|p| p.part_type == "work_mode"))
                        {
                            this.current_vm.apply_event(event);
                            if let Some(body) = plan_body(&draft)
                                && this.composer_input.read(cx).value() == draft
                            {
                                this.set_plan_draft(body.to_owned(), window, cx);
                            }
                        }
                    }
                    _ => this.set_banner("切换模式失败，请刷新会话或升级服务端", true, cx),
                }
            });
        })
        .detach();
    }
    fn can_review_work(&self) -> bool {
        let sid = &self.current_vm.session_id;
        !sid.is_empty()
            && !self.work.exiting
            && !self.session_loading
            && !self.current_vm.running
            && !self.running_sessions.contains(sid)
            && !self.pending_questions.contains_key(sid)
            && self.uploading_attachments == 0
            && !self.models_loading
            && self.models_error.is_none()
            && !self.models.is_empty()
    }

    pub(super) fn handle_work_action(
        &mut self,
        action: WorkAction,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let artifacts = self.current_vm.work_artifacts();
        let doc = artifacts.documents.iter().find(|doc| doc.key == key);
        match action {
            WorkAction::Read => {
                let Some(doc) = doc else { return };
                let focus = cx.focus_handle();
                let previous = self
                    .work
                    .reader
                    .take()
                    .and_then(|r| r.previous)
                    .or_else(|| window.focused(cx));
                focus.focus(window, cx);
                self.work.todos_open = None;
                self.work.reader = Some(Reader {
                    key: key.to_owned(),
                    ticket: doc.ticket.map(str::to_owned),
                    focus,
                    previous,
                    note_open: false,
                    markdown: IncrementalMarkdownDoc::from_complete(doc.markdown),
                });
            }
            WorkAction::Close => {
                self.close_work_overlay(window, cx);
            }
            WorkAction::ToggleNote => {
                if let Some(reader) = &mut self.work.reader {
                    reader.note_open = !reader.note_open;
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
                let sid = self.current_vm.session_id.clone();
                let task = self
                    .rt
                    .spawn(async move { api.restore_artifact(&sid, &id, &file, &content).await });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |this, cx| match result {
                        Ok(Ok(path)) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(path));
                            this.set_banner("已恢复独立副本并复制路径，原审批不变", false, cx);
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
            WorkAction::Revise | WorkAction::Approve => {
                let Some(doc) = doc.filter(|doc| doc.is_plan()) else {
                    return;
                };
                let current = self.current_vm.reviewing_plan()
                    && artifacts.pending().is_some_and(|p| p.key == key);
                if matches!(action, WorkAction::Revise) {
                    if !current && let Some(id) = doc.artifact_id {
                        let value = self.composer_input.read(cx).value();
                        let draft = value.strip_prefix("/plan ").unwrap_or(&value);
                        let draft = draft
                            .strip_prefix("@artifact:")
                            .and_then(|s| s.split_once(' '))
                            .map_or(draft, |(_, text)| text);
                        let next = format!("/plan @artifact:{id}:{} {draft}", doc.revision);
                        self.composer_input
                            .update(cx, |s, cx| s.set_value(next, window, cx));
                    }
                    self.work.reader = None;
                    self.follow_output = true;
                    self.timeline_scroll.scroll_to_bottom();
                    self.composer_input.focus_handle(cx).focus(window, cx);
                } else {
                    if !current
                        || !self.can_review_work()
                        || !self.work.reader.as_ref().is_some_and(|r| {
                            r.key == key
                                && r.ticket.as_deref() == doc.ticket
                                && r.markdown.raw_text() == doc.markdown
                        })
                    {
                        return;
                    }
                    let Some(ticket) = doc.ticket else { return };
                    if doc.status != ArtifactStatus::Pending {
                        return;
                    }
                    let (message, has_note) = {
                        let draft = self.composer_input.read(cx).value();
                        let note = draft.trim();
                        if note.is_empty() {
                            (format!("/approve {ticket}"), false)
                        } else {
                            (format!("/approve {ticket} {note}"), true)
                        }
                    };
                    if has_note {
                        self.composer_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                    }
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
        ArtifactStatus::Pending => ("待审阅", theme.primary),
        ArtifactStatus::Approved => ("已批准", theme.success),
        ArtifactStatus::Kept => ("已保留", theme.muted_foreground),
        ArtifactStatus::Historical => ("历史版本", theme.muted_foreground),
        ArtifactStatus::Current => ("当前版本", theme.muted_foreground),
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
        } else if self.work.todos_open.take().is_none() {
            return false;
        }
        cx.notify();
        true
    }

    pub(super) fn render_inline_work_document(
        &self,
        doc: &WorkDocument<'_>,
        action: &OnWorkAction,
        pending: bool,
        cx: &App,
    ) -> gpui::AnyElement {
        let theme = cx.theme();
        let key = doc.key.clone();
        let read = action.clone();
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
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(Icon::new(IconName::FileText).small())
                    .child(
                        div()
                            .id(named_id(format!("timeline:{key}:title")))
                            .role(Role::Heading)
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_semibold()
                            .line_clamp(2)
                            .cursor_pointer()
                            .child(doc.title.to_owned())
                            .on_click(move |_, window, cx| {
                                if !TextSelection::has_selection(window, cx) {
                                    read(WorkAction::Read, &key, window, cx);
                                }
                            }),
                    )
                    .child(status_badge(doc, cx))
                    .child(more_menu("timeline", doc, action)),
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
                    .flex_wrap()
                    .justify_between()
                    .gap_1()
                    .child(
                        work_button(
                            "timeline",
                            &doc.key,
                            "read",
                            if pending {
                                "审阅方案 →"
                            } else {
                                "查看全文"
                            },
                            WorkAction::Read,
                            action,
                        )
                        .when(pending, |b| b.primary())
                        .when(!pending, |b| b.secondary()),
                    )
                    .when(doc.file_path.is_some(), |row| {
                        row.child(
                            work_button(
                                "timeline",
                                &doc.key,
                                "path",
                                "复制路径",
                                WorkAction::CopyPath,
                                action,
                            )
                            .ghost(),
                        )
                    })
                    .when(doc.unavailable, |row| {
                        row.child(div().text_xs().child("文件不可用"))
                    }),
            )
            .into_any_element()
    }

    pub(super) fn work_strip(
        &self,
        pending: Option<&WorkDocument<'_>>,
        todos: Option<TodoSnapshot<'_>>,
        action: &OnWorkAction,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let todos =
            todos.filter(|t| !t.finished() || self.work.todos_open.as_deref() == Some(t.work_id));
        if pending.is_none() && todos.is_none() {
            return None;
        }
        let theme = cx.theme();
        let mut strip = h_flex()
            .id("work-strip")
            .relative()
            .w_full()
            .min_w_0()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme.secondary.opacity(0.5));
        if let Some(doc) = pending {
            strip = strip
                .accessibility_id("tuka.chat.plan_review")
                .role(Role::Region)
                .aria_label("待审方案")
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_medium()
                        .child(format!("待审 · {}", doc.title)),
                )
                .child(
                    work_button(
                        "review",
                        &doc.key,
                        "read",
                        "审阅方案",
                        WorkAction::Read,
                        action,
                    )
                    .primary(),
                );
        }
        if let Some(t) = todos {
            let open = self.work.todos_open.as_deref() == Some(t.work_id);
            let id = t.work_id.to_owned();
            let (done, total) = todo_progress(t.items);
            let label = format!("{done}/{total}");
            let task = if let Some(blocked) = t.items.iter().find(|i| i["status"] == "blocked") {
                format!("阻塞 · {}", blocked["reason"].as_str().unwrap_or_default())
            } else {
                current_task(t).unwrap_or("任务清单").to_owned()
            };
            strip = strip.child(
                Button::new("work-todos-toggle")
                    .accessibility_id("tuka.chat.todos.toggle")
                    .accessibility_label(format!("任务清单 {label} {task}"))
                    .aria_expanded(open)
                    .small()
                    .ghost()
                    .when(pending.is_none(), |b| b.flex_1().min_w_0())
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_semibold()
                                    .text_color(theme.primary)
                                    .child(label),
                            )
                            .when(pending.is_none(), |row| {
                                row.child(div().flex_1().min_w_0().truncate().child(task))
                            })
                            .child(
                                Icon::new(if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronUp
                                })
                                .small(),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.work.todos_open = (!open).then(|| id.clone());
                        cx.notify();
                    })),
            );
            if open {
                let max_h = (window.viewport_size().height * 0.4).min(px(360.));
                // The popover is positioned outside its trigger's layout bounds.
                let bounds = Rc::new(std::cell::Cell::new(gpui::Bounds::default()));
                let measured = bounds.clone();
                strip = strip
                    .child(
                        v_flex()
                            .id("work-progress-popover")
                            .role(Role::Region)
                            .aria_label("任务清单")
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom(px(38.))
                            .max_h(max_h)
                            .occlude()
                            .bg(theme.popover)
                            .border_1()
                            .border_color(theme.border)
                            .rounded_lg()
                            .shadow_lg()
                            .p_3()
                            .gap_2()
                            .child(
                                gpui::canvas(move |rect, _, _| measured.set(rect), |_, _, _, _| {})
                                    .absolute()
                                    .inset_0()
                                    .size_full(),
                            )
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(div().text_sm().font_semibold().child("任务清单"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("已完成 {done} / {total}")),
                                    ),
                            )
                            .child(
                                div()
                                    .min_h_0()
                                    .child(render_todos(t.items, cx))
                                    .overflow_y_scrollbar()
                                    .id("work-progress-scroll"),
                            ),
                    )
                    .on_mouse_down_out(cx.listener(
                        move |this, event: &gpui::MouseDownEvent, _, cx| {
                            if bounds.get().contains(&event.position) {
                                return;
                            }
                            this.work.todos_open = None;
                            cx.notify();
                        },
                    ));
            }
        }
        Some(strip.into_any_element())
    }

    pub(super) fn sync_work_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.work.reader.is_none() && self.work.todos_open.is_none() {
            return;
        }
        let work = self.current_vm.work_artifacts();
        if self.work.todos_open.as_deref() != work.todos.map(|t| t.work_id)
            || self.active_page != ActivePage::Chat
        {
            self.work.todos_open = None;
        }
        if self.work.reader.as_ref().is_some_and(|r| {
            self.active_page != ActivePage::Chat
                || !work.documents.iter().any(|d| {
                    d.key == r.key
                        && d.ticket == r.ticket.as_deref()
                        && d.markdown == r.markdown.raw_text()
                })
        }) {
            self.work.reader = None;
            if self.active_page == ActivePage::Chat {
                self.focus_handle.focus(window, cx);
            }
        }
    }

    pub(super) fn work_reader(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let reader = self.work.reader.as_ref()?;
        let artifacts = self.current_vm.work_artifacts();
        let doc = artifacts.documents.iter().find(|d| d.key == reader.key)?;
        let action = self.work_handler(cx);
        let theme = cx.theme();
        let pending = artifacts
            .pending()
            .filter(|_| self.current_vm.reviewing_plan());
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
        let root = self
            .current_vm
            .workspace_roots
            .first()
            .unwrap_or(&self.settings.workspace_dir);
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
            .child(
                gpui::image_cache(self.session_image_cache.clone()).child(render_markdown_doc(
                    &format!("reader:{}", doc.key),
                    &reader.markdown,
                    root,
                    &self.api,
                    Some(&Self::work_preview(cx)),
                    cx,
                )),
            );
        panel = panel.child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px_4()
                .child(body)
                .overflow_y_scrollbar()
                .id(named_id(format!("reader-body:{}", doc.key))),
        );
        if pending.is_some_and(|p| p.key == doc.key && p.ticket == reader.ticket.as_deref()) {
            let draft = self.composer_input.read(cx).value();
            let note = draft.trim();
            let disabled = !self.can_review_work();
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
                                    .child(format!("批准将附上草稿：{note}")),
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
            if !self.pending_attachments.is_empty() {
                footer = footer.child("附件不会随审批发送，将留在输入框中。");
            }
            let hint = if self.current_vm.running
                || self.running_sessions.contains(&self.current_vm.session_id)
            {
                "本轮结束后可批准"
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
                "发送修改意见只会修订方案，不会执行"
            };
            panel = panel.child(
                footer.child(
                    h_flex()
                        .w_full()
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
                            work_button(
                                "reader",
                                &doc.key,
                                "revise",
                                "提出修改",
                                WorkAction::Revise,
                                &action,
                            )
                            .secondary(),
                        )
                        .child(
                            work_button(
                                "reader",
                                &doc.key,
                                "approve",
                                if note.is_empty() {
                                    "批准并执行"
                                } else {
                                    "附注并批准"
                                },
                                WorkAction::Approve,
                                &action,
                            )
                            .primary()
                            .disabled(disabled),
                        ),
                ),
            );
        } else if let Some(latest) = pending.filter(|p| doc.is_plan() && p.work_id == doc.work_id) {
            panel = panel.child(
                h_flex().p_3().justify_end().child(
                    work_button(
                        "reader",
                        &latest.key,
                        "latest",
                        "查看最新方案",
                        WorkAction::Read,
                        &action,
                    )
                    .secondary(),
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
    let revise = doc.is_plan()
        && doc.artifact_id.is_some()
        && !doc.unavailable
        && doc.status != ArtifactStatus::Pending;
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
    ["in_progress", "blocked", "pending"]
        .into_iter()
        .find_map(|status| {
            t.items
                .iter()
                .find(|i| i["status"] == status)?
                .get("content")?
                .as_str()
        })
}
fn progress_label(t: TodoSnapshot<'_>, previous: Option<TodoSnapshot<'_>>) -> String {
    let (done, total) = todo_progress(t.items);
    if t.finished() {
        return if done == total {
            format!("✓ {done} 项已完成")
        } else {
            format!("已结束 · {done} 完成 · {} 取消", total - done)
        };
    }
    if let Some(item) = t.items.iter().find(|i| i["status"] == "blocked") {
        return format!(
            "阻塞 · {}：{}",
            item["content"].as_str().unwrap_or_default(),
            item["reason"].as_str().unwrap_or_default()
        );
    }
    let current = current_task(t).unwrap_or_default();
    if let Some(prev) = previous {
        if let Some(item) = t.items.iter().find(|i| {
            i["status"] == "completed"
                && i["id"].is_string()
                && prev
                    .items
                    .iter()
                    .any(|p| p["id"] == i["id"] && p["status"] != "completed")
        }) {
            return format!(
                "✓ {} · {done}/{total}  →  {current}",
                item["content"].as_str().unwrap_or_default()
            );
        }
        format!("进度 {done}/{total} · {current}")
    } else {
        format!("已规划 {total} 项 · {current}")
    }
}

pub(crate) fn progress_event(
    key: &str,
    calls: &[ToolCallItem],
    prior: Option<TodoSnapshot<'_>>,
    expanded: bool,
    toggle: Rc<dyn Fn(String, &mut App)>,
    cx: &App,
) -> gpui::AnyElement {
    let Some(t) = calls.last().and_then(TodoSnapshot::from_call) else {
        return div().into_any_element();
    };
    let label = progress_label(t, prior);
    let key = key.to_owned();
    let blocked = t.items.iter().any(|i| i["status"] == "blocked");
    let color = if blocked {
        cx.theme().warning
    } else {
        cx.theme().muted_foreground
    };
    let mut row = v_flex().w_full().min_w_0().gap_1().child(
        Button::new(named_id(key.clone()))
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
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .when(calls.len() > 1, |r| {
                        r.child(div().text_xs().child(format!("{} 次更新", calls.len())))
                    }),
            )
            .on_click(move |_, _, cx| toggle(key.clone(), cx)),
    );
    if expanded {
        for snapshot in calls.iter().rev().filter_map(TodoSnapshot::from_call) {
            row = row.child(
                v_flex()
                    .pl_5()
                    .py_1()
                    .gap_1p5()
                    .when(calls.len() > 1, |r| {
                        r.child(
                            div()
                                .text_xs()
                                .text_color(color)
                                .child(format!("第 {} 次更新", snapshot.revision)),
                        )
                    })
                    .child(render_todos(snapshot.items, cx)),
            );
        }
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
                                .filter(|s| !s.is_empty())
                                .map(|s| div().text_xs().child(s.to_owned())),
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
        let mut items = [
            json!({"id":"a","status":"completed","content":"Read"}),
            json!({"id":"b","status":"blocked","content":"Run","reason":"缺少输入"}),
        ];
        let t = TodoSnapshot {
            work_id: "w",
            revision: 2,
            items: &items,
        };
        assert!(!t.finished());
        assert_eq!(progress_label(t, None), "阻塞 · Run：缺少输入");
        items[1]["status"] = json!("cancelled");
        let t = TodoSnapshot {
            work_id: "w",
            revision: 3,
            items: &items,
        };
        assert!(t.finished());
        assert_eq!(progress_label(t, None), "已结束 · 1 完成 · 1 取消");
        items[1]["status"] = json!("completed");
        let t = TodoSnapshot {
            work_id: "w",
            revision: 4,
            items: &items,
        };
        assert_eq!(progress_label(t, None), "✓ 2 项已完成");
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
            result: Some(json!({"work_id":"w","revision":1})),
            completed: true,
            patch_files: vec![],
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
}
