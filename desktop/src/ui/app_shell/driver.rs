//! Allowlisted offline controls only. Never render the production shell in a driver window.
use super::*;
use crate::ui::chat_view::bench::COPY_SINK;
use gpui_base::TestSupportExt as _;
use gpui_component::ThemeMode;

pub(super) struct Fixture {
    title: &'static str,
    question: bool,
    pub(super) submitted: usize,
    pub(super) result: String,
    code: IncrementalMarkdownDoc,
}
impl TukaApp {
    pub(crate) fn prepare_driver(
        &mut self,
        title: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.driver = Some(Fixture {
            title,
            question: false,
            submitted: 0,
            result: "ready".into(),
            code: IncrementalMarkdownDoc::from_complete("```rust\nfn main() { /* 🎨 */ }\n```\n"),
        });
        self.current_vm.session_id = title.into();
        self.active_page = ActivePage::Chat;
        self.settings.memory.enabled = true;
        self.memory_workspace.doc = MemoryDocState::Editing {
            target: MemoryEditTarget::New {
                previous_path: None,
            },
            previewing: false,
            preview_doc: IncrementalMarkdownDoc::new(),
        };
        for i in 1..=3 {
            let item = json!({
                "id":format!("s{i}"), "title":format!("Demo {i}"),
                "updatedAt":format!("2026-01-0{}T00:00:00Z",4-i),
            });
            self.task_lists
                .entry(TaskListScope::Global)
                .or_default()
                .page
                .sessions
                .push(serde_json::from_value(item).unwrap());
        }
        self.focus_handle.focus(w, cx);
    }
    pub(super) fn render_driver(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let mut root = v_flex()
            .id("fixture")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .p_4()
            .gap_2()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .capture_action(|_: &gpui_component::input::Paste, _, cx| cx.stop_propagation())
            .capture_action(|_: &gpui_component::input::Copy, _, cx| cx.stop_propagation())
            .capture_action(|_: &gpui_component::input::Cut, _, cx| cx.stop_propagation());
        let search = Button::new("search")
            .label("搜索")
            .on_click(cx.listener(|this, _, w, cx| this.open_search_overlay(w, cx)));
        let question = Button::new("question").label("提问").on_click(cx.listener(
            |this, _, _, cx| {
                let sid = this.current_vm.session_id.clone();
                let pending = json!({
                    "requestId":"demo", "sessionId":sid,
                    "questions":[
                        {"id":"first", "question":"第一题", "options":[{"label":"Alpha"},{"label":"Beta"}]},
                        {"id":"second", "question":"第二题", "multiSelect":true,
                         "options":[{"label":"Gamma"},{"label":"Delta"}]}
                    ]
                });
                this.pending_questions.insert(sid, serde_json::from_value(pending).unwrap());
                this.driver.as_mut().unwrap().question = true;
                this.active_question_focus = None;
                cx.notify();
            },
        ));
        let theme = Button::new("theme")
            .label("主题")
            .on_click(cx.listener(|_, _, w, cx| {
                let mode = if cx.theme().mode.is_dark() {
                    ThemeMode::Light
                } else {
                    ThemeMode::Dark
                };
                crate::ui::theme::apply(mode, 100, Default::default(), Default::default(), w, cx);
                cx.notify();
            }));
        let gallery =
            Button::new("gallery")
                .label("图片")
                .on_click(cx.listener(|this, _, w, cx| {
                    let items = (0..2)
                        .map(|i| {
                            let data = image::RgbaImage::from_pixel(
                                32,
                                32,
                                image::Rgba([80, 100 + i * 100, 150, 255]),
                            );
                            let frame = gpui::RenderImage::new([image::Frame::new(data)]);
                            ImagePreviewItem {
                                key: format!("img{i}"),
                                title: format!("Image {i}"),
                                source: gpui::ImageSource::Render(std::sync::Arc::new(frame)),
                                open_target: None,
                            }
                        })
                        .collect();
                    this.image_viewer = ImageViewerState::open(items, 0);
                    this.image_viewer_focus.focus(w, cx);
                    cx.notify();
                }));
        let inspect = Button::new("inspect-copy")
            .label("检查复制")
            .on_click(cx.listener(|this, _, _, cx| {
                let ok = COPY_SINK.with_borrow_mut(|sink| {
                    sink.as_mut().unwrap().pop().as_deref() == Some("fn main() { /* 🎨 */ }\n")
                });
                this.driver.as_mut().unwrap().result = format!("copy={ok}");
                cx.notify();
            }));
        root = root.child(
            h_flex()
                .gap_2()
                .children([search, question, theme, gallery, inspect]),
        );
        if self.driver.as_ref().unwrap().question {
            self.sync_question_draft(w, cx);
            root = root.children(self.question_card(cx));
        } else {
            root = root
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .id("memory-name")
                                .w(px(320.))
                                .child(self.memory_workspace.name_field(&self.settings_inputs)),
                        )
                        .child(
                            Button::new("memory-save")
                                .label("保存记忆")
                                .on_click(cx.listener(|this, _, w, cx| this.save_memory(w, cx))),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .id("schedule-time")
                                .w(px(320.))
                                .child(Input::new(&self.settings_inputs.sched_time)),
                        )
                        .child(Button::new("schedule-check").label("检查时间").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.schedule_validation = true;
                                cx.notify();
                            }),
                        )),
                );
            if self.schedule_validation
                && let Some(error) = ScheduleErrors::from_inputs(&self.settings_inputs, cx).time
            {
                root =
                    root.child(crate::ui::a11y::a11y_alert("schedule-error", error).test_support());
            }
            root = root.child(crate::ui::markdown_view::render_markdown_doc(
                "sample",
                &self.driver.as_ref().unwrap().code,
                "",
                &self.api,
                None,
                cx,
            ));
        }
        let d = self.driver.as_ref().unwrap();
        let draft = self.question_drafts.get("demo");
        let status = format!(
            "{} {} count={} focus={} dark={} page={:?} tab={:?} choices={:?}",
            d.title,
            d.result,
            d.submitted,
            self.focus_handle.is_focused(w),
            cx.theme().mode.is_dark(),
            self.image_viewer.as_ref().map(|v| v.current_index),
            draft.map(|d| d.active_index),
            draft.map(|d| &d.selections)
        );
        root = root.child(crate::ui::a11y::a11y_label("result", status).test_support());
        if let Some(viewer) = &self.image_viewer {
            root = root.child(self.viewer_overlay(viewer, w, cx));
        }
        if self.search_visible {
            root = root.child(self.render_quick_search_overlay(w, cx));
        }
        root
    }
}
