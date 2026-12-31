//! Isolated replay window. No sidecar, preferences, network or real account.
use super::*;
use crate::{api::types::EventView, sidecar::DaemonEndpoint, ui};
use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Bounds, Context, PlatformInput, Render, ScrollDelta, ScrollEvent, ScrollHandle,
    Window, WindowBounds, WindowOptions, point, size,
};
use gpui_component::{Root, ThemeMode};
use serde_json::json;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

#[cfg(all(debug_assertions, feature = "ui-driver"))]
pub(crate) mod driver;

pub(crate) struct TableCellSample {
    pub surface: Bounds<gpui::Pixels>,
    pub layout: gpui::TextLayout,
    pub align: gpui::TextAlign,
    pub text: SharedString,
}

thread_local! {
    // Only the synthetic copy verifier installs a sink. Never overwrite the user's pasteboard.
    pub(crate) static COPY_SINK: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
    pub(crate) static SHELL_COMMAND: Cell<Option<(Bounds<gpui::Pixels>, Bounds<gpui::Pixels>)>> = const { Cell::new(None) };
    pub(crate) static QUOTE_POINT: Cell<Option<gpui::Point<gpui::Pixels>>> = const { Cell::new(None) };
    static TIMES:std::cell::RefCell<Vec<Instant>>=const{std::cell::RefCell::new(Vec::new())};
    static IDLE_ROWS: std::cell::RefCell<Option<Vec<usize>>> = const { std::cell::RefCell::new(None) };
    pub static ROWS:Cell<usize>=const{Cell::new(0)};
    pub static BLOCKS:Cell<usize>=const{Cell::new(0)};
    pub static PLAN_BUILDS: Cell<usize> = const { Cell::new(0) };
    pub static PLANNED_ROWS: Cell<usize> = const { Cell::new(0) };
    pub static TERMINAL_PAINT_NS: std::cell::RefCell<Option<Vec<u128>>> = const { std::cell::RefCell::new(None) };
    pub(crate) static INPUT_WAIT: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    pub static TERMINAL_RENDERS: Cell<usize> = const { Cell::new(0) };
    pub(crate) static TERMINAL_RUNS: Cell<usize> = const { Cell::new(0) };
    pub static WORKSPACE_RENDERS: Cell<usize> = const { Cell::new(0) };
    pub static TIMELINE_RENDERS: Cell<usize> = const { Cell::new(0) };
    pub static INVALIDATED:Cell<usize>=const{Cell::new(0)};
    pub(crate) static TABLE_CELLS: std::cell::RefCell<Option<Vec<TableCellSample>>> = const { std::cell::RefCell::new(None) };
    pub(crate) static LINE_MAPS: Cell<usize> = const { Cell::new(0) };
    pub(crate) static CLICK_LISTENERS: Cell<usize> = const { Cell::new(0) };
    pub(crate) static FAST_FINISHES: Cell<usize> = const { Cell::new(0) };
}

fn fixture(s: &str) -> SessionViewModel {
    if s == "S10" {
        let events: Vec<EventView> = serde_json::from_reader(std::io::stdin().lock())
            .expect("expected a local JSON array of EventView");
        let running = std::env::var_os("TUKA_BENCH_RUNNING").is_some();
        return SessionViewModel::from_replay(
            "local".into(),
            String::new(),
            String::new(),
            String::new(),
            running,
            &events,
        );
    }
    let mut vm = SessionViewModel::default();
    vm.session_id = "benchmark".into();
    let count = match s {
        "S1" => 10,
        "S2" => 100,
        "S3" => 173,
        "S4" | "S9" => 500,
        "S5" => 2000,
        "S6" | "S7" | "S11" => 1,
        "S8" => 100,
        _ => panic!("Unknown scene"),
    };
    for i in 0..count {
        let user = count > 1 && i % 5 == 0;
        let mut body = format!(
            "第 {i} 条记录。验证时间线滚动、文本复制和布局。\n\n第二段包含 **重点**、`inline` 和普通文本。"
        );
        match s {
            "S6" => body = (0..300).map(|j| format!("### 标题 {j}\n\n")).collect(),
            "S11" => {
                let long = "alpha ".repeat(20);
                body = format!(
                    "|first|right|center|\n|---|---:|:---:|\n|other|{long}rightword|{long}centerword|\n|other|middle|[short](https://example.org/test)|\n"
                );
            }
            "S7" => {
                let code = (0..2000)
                    .map(|j| format!("let v{j} = {j};\n"))
                    .collect::<String>();
                let rows = (0..500)
                    .map(|j| format!("|{j}|表格行|\n"))
                    .collect::<String>();
                body = format!("\n```rust\n{code}```\n\n|序号|内容|\n|---|---|\n{rows}");
            }
            "S3" if !user => body.push_str(
                &concat!(
                    "\n\n### 结论\n\n|项目|结果|备注|\n|---|---|---|\n",
                    "|一|正常|说明|\n|二|通过|说明|\n\n```rust\nlet value = 42;\n```\n"
                )
                .repeat(2),
            ),
            "S4" | "S5" | "S8" | "S9" if i % 4 == 1 => {
                body.push_str("\n\n- 结果一\n- 结果二\n\n```sh\necho test\n```")
            }
            _ => {}
        }
        if s == "S8" && !user && i % 4 == 1 && std::env::var_os("TUKA_BENCH_SOAK").is_some() {
            // Unlike the embedded icon, Mermaid uses the session thumbnail cache.
            body.push_str(&format!(
                "\n\n```mermaid\nflowchart LR\n  A --> B{i}\n```\n"
            ));
        }
        let mut parts = vec![];
        if s == "S8" && !user {
            if i % 7 == 1 {
                parts.push(json!({
                    "type":"tool_call","callId":format!("doc{i}"),"name":"write_artifact",
                    "args":{"type":"implementation_plan","title":"测试方案","content":"# 测试正文"}
                }));
                parts.push(json!({
                    "type":"tool_result","callId":format!("doc{i}"),"name":"write_artifact",
                    "result":{"artifact_id":format!("doc{i}"),"revision":1,"file_path":"demo.md"}
                }));
            }
            parts.push(json!({"type":"thinking","text":"分析步骤"}));
            parts.push(json!({
                "type":"tool_call","callId":format!("call{i}"),"name":"read_file",
                "args":{"path":"demo.rs"}
            }));
        }
        parts.push(json!({"type":"text","text":body}));
        if s == "S8" && user {
            parts.push(json!({
                "type":"image","name":"图.svg","mimeType":"image/svg+xml","url":"tuka/logo.svg"
            }));
        }
        let mut ev: EventView = serde_json::from_value(json!({
            "id":format!("e{i}"), "invocationId":format!("i{i}"),
            "author":if user{"user"}else{"assistant"},"parts":parts
        }))
        .unwrap();
        // Completed replies with usage have a whole-response button.
        if s == "S3" && i + 1 == count && std::env::var_os("TUKA_BENCH_VERIFY").is_some() {
            ev.usage = Some(UsageView {
                total_tokens: 42,
                ..Default::default()
            });
        }
        vm.apply_event(&ev);
    }
    assert_eq!(vm.turns.len(), count);
    vm
}

fn callbacks() -> ChatTimelineCallbacks {
    ChatTimelineCallbacks {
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
        id_prefix: None,
        a11y_prefix: None,
        allow_rollback: true,
    }
}

struct Replay {
    workspace: Option<gpui::Entity<ui::app_shell::TukaApp>>,
    vm: SessionViewModel,
    images: gpui::Entity<ui::image_cache::TukaImageCache>,
    api: ApiClient,
    plan: TimelinePlanCache,
    scroll: ScrollHandle,
}
impl Replay {
    fn list<'a>(&'a self, cx: &'a App) -> Option<&'a gpui::ListState> {
        match &self.workspace {
            Some(app) => app.read(cx).replay_list(),
            None => self.plan.rows.state.as_ref(),
        }
    }

    fn change(&mut self, cx: &mut Context<Self>, update: impl FnOnce(&mut SessionViewModel)) {
        if let Some(app) = &self.workspace {
            app.update(cx, |app, cx| {
                app.replay_change(update, cx);
            });
        } else {
            update(&mut self.vm);
            cx.notify();
        }
    }

    fn cards(&self, cb: &ChatTimelineCallbacks, cx: &App) -> HashMap<String, AnyElement> {
        let docs = self.vm.work_artifacts();
        docs.documents
            .iter()
            .map(|doc| {
                (
                    doc.key.clone(),
                    ui::app_shell::TukaApp::render_inline_work_document(
                        doc,
                        &cb.on_work_action,
                        docs.latest_plan().is_some_and(|p| p.key == doc.key),
                        cx,
                    ),
                )
            })
            .collect()
    }
}
impl Render for Replay {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        ui::selectable_text::begin_render_frame();
        let empty = ChatEmptyStateContext {
            primary_root: String::new(),
            show_model_setup_hint: false,
        };
        let body = if let Some(app) = &self.workspace {
            app.clone().into_any_element()
        } else if virtual_enabled() {
            let state = self.plan.prepare_list(
                &self.vm,
                false,
                false,
                &Default::default(),
                ConversationStepsMode::Default,
                _window,
            );
            let owner = cx.weak_entity();
            let cb = callbacks();
            let model = owner.clone();
            ChatTimelineView::element(
                state,
                self.plan.rows.selection.clone(),
                Rc::new(move |range, cx| {
                    let entity = model.upgrade().unwrap();
                    let replay = entity.read(cx);
                    replay.plan.selection_text(&replay.vm, range)
                }),
                _window,
                cx,
                move |i, cx| {
                    let entity = owner.upgrade().unwrap();
                    let replay = entity.read(cx);
                    let mut cards = if replay.plan.artifact_key(i).is_some() {
                        replay.cards(&cb, cx)
                    } else {
                        HashMap::new()
                    };
                    replay.plan.render_row(
                        i,
                        &replay.vm,
                        &replay.api,
                        &empty,
                        &Default::default(),
                        &Default::default(),
                        &Default::default(),
                        &cb,
                        &mut cards,
                        cx,
                    )
                },
            )
            .into_any_element()
        } else {
            let cb = callbacks();
            let mut cards = self.cards(&cb, cx);
            div()
                .id("legacy")
                .size_full()
                .track_scroll(&self.scroll)
                .overflow_y_scroll()
                .child(render_chat_timeline(
                    &self.vm,
                    &mut self.plan,
                    &self.api,
                    &empty,
                    &Default::default(),
                    &Default::default(),
                    &Default::default(),
                    &cb,
                    &mut cards,
                    cx,
                ))
                .into_any_element()
        };
        let body = if std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("panes") {
            use gpui_base::ElementExt as _;
            use ui::selectable_text::selectable_text;
            h_flex()
                .size_full()
                .child(
                    v_flex()
                        .flex_1()
                        .h_full()
                        .child(selectable_text("first", "FIRST").document_order(1 << 32))
                        .child(div().h(px(80.)))
                        .child(selectable_text("last", "LAST").document_order(2 << 32))
                        .contain_text_selection("main-pane"),
                )
                .child(
                    v_flex()
                        .w(px(240.))
                        .h_full()
                        .relative()
                        .pt(px(30.))
                        .child(selectable_text("step", "STEP"))
                        .child(selectable_text("reply", "REPLY"))
                        .child(
                            v_flex()
                                .absolute()
                                .top(px(130.))
                                .left_0()
                                .w_full()
                                .child(ui::a11y::a11y_alert("test-error", "失败 /tmp/测试.rs"))
                                .child(ui::a11y::selectable_value(
                                    "test-path",
                                    gpui::Role::Label,
                                    "/tmp/项目 A/main.rs",
                                )),
                        )
                        .contain_text_selection("side-pane"),
                )
                .into_any_element()
        } else {
            body
        };
        div()
            .size_full()
            .bg(cx.theme().background)
            .when(self.workspace.is_none(), |el| el.pt(px(85.)).pb(px(130.)))
            .child(
                gpui::image_cache(self.images.clone())
                    .size_full()
                    .child(body),
            )
            .child(
                gpui::canvas(
                    |_, _, _| {},
                    |_, _, _, _| {
                        TIMES.with_borrow_mut(|times| times.push(Instant::now()));
                        IDLE_ROWS.with_borrow_mut(|rows| {
                            if let Some(rows) = rows {
                                rows.push(ROWS.get());
                            }
                        });
                    },
                )
                .absolute(),
            )
    }
}

// Hold the pointer stationary. Only the selection layer may send wheel events.
async fn verify_edge_scroll(cx: &mut gpui::AsyncWindowContext, view: &gpui::Entity<Replay>) {
    // Window activation and initial bounds changes end GPUI selection gestures.
    cx.background_executor()
        .timer(Duration::from_millis(450))
        .await;
    use gpui::{MouseDownEvent, MouseMoveEvent, MouseUpEvent};
    let list = cx
        .update(|_, cx| view.read(cx).plan.rows.state.clone().unwrap())
        .unwrap();
    for (down, start_row) in [(false, 140), (true, 140), (false, 9), (true, 274)] {
        cx.update(|window, cx| {
            gpui_base::TextSelection::clear(window, cx);
            list.scroll_to(gpui::ListOffset {
                item_ix: start_row,
                offset_in_item: px(0.),
            });
            window.refresh();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
        let (edge, before) = cx
            .update(|window, cx| {
                let bounds = list.viewport_bounds();
                let x = bounds.center().x - px(350.);
                let start = point(
                    x,
                    list.bounds_for_item(start_row + 6).unwrap().bottom() - px(10.),
                );
                let edge = point(
                    x,
                    if down {
                        bounds.bottom() - px(1.)
                    } else {
                        bounds.top() + px(1.)
                    },
                );
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position: start,
                        button: MouseButton::Left,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: edge,
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    }),
                    cx,
                );
                window.refresh();
                window.draw(cx).clear(cx);
                (
                    edge,
                    gpui_base::TextSelection::selected_text(window, cx)
                        .lines()
                        .count(),
                )
            })
            .unwrap();
        cx.background_executor()
            .timer(Duration::from_millis(850))
            .await;
        let stopped = cx
            .update(|window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position: edge,
                        button: MouseButton::Left,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
                window.refresh();
                window.draw(cx).clear(cx);
                let after = gpui_base::TextSelection::selected_text(window, cx)
                    .lines()
                    .count();
                let offset = list.logical_scroll_top();
                println!("down={down} offset={offset:?} selected rows {before} -> {after}");
                assert!(if down {
                    offset.item_ix > start_row + 3
                } else {
                    offset.item_ix < start_row - 3
                });
                assert!(before > 0 && after > before + 3);
                offset
            })
            .unwrap();
        cx.background_executor()
            .timer(Duration::from_millis(150))
            .await;
        assert_eq!(list.logical_scroll_top(), stopped);
    }
    println!("PASS: held drag scrolls up/down, extends selection and stops on release");
    cx.update(|_, cx| cx.quit()).unwrap();
}

/// Runs inside a real GPUI window with S6. Exercise the same registration,
/// off-screen endpoint retention and window copy query used by the app.
fn verify_selection(stage: u32, view: &gpui::Entity<Replay>, window: &mut Window, cx: &mut App) {
    use gpui::{MouseDownEvent, MouseMoveEvent, MouseUpEvent};
    use gpui_base::TextSelection;
    let list = view.read(cx).plan.rows.state.clone().expect("virtual only");
    let bounds = list.viewport_bounds();
    let move_to = |position, window: &mut Window, cx: &mut App| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: Some(MouseButton::Left),
                ..Default::default()
            }),
            cx,
        );
    };
    let top = point(bounds.center().x, bounds.top() + px(80.));
    match stage {
        0 => {
            assert!(list.is_following_tail());
            let pos = point(bounds.center().x - px(351.), bounds.bottom() - px(120.));
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: pos,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
            move_to(top, window, cx);
        }
        1 => {
            assert!(
                !TextSelection::selected_text(window, cx).is_empty(),
                "drag did not start"
            );
            list.scroll_to(gpui::ListOffset {
                item_ix: 20,
                offset_in_item: px(0.),
            });
            window.refresh();
        }
        2 => {
            assert_eq!(list.logical_scroll_top().item_ix, 20);
            move_to(top, window, cx);
        }
        3 => {
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: top,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
        }
        4 => {
            let selected = TextSelection::selected_text(window, cx);
            for i in 50..250 {
                assert_eq!(
                    selected
                        .lines()
                        .filter(|line| *line == format!("标题 {i}"))
                        .count(),
                    1,
                    "missing or repeated row {i}, got {} lines from {:?} to {:?}",
                    selected.lines().count(),
                    selected.lines().next(),
                    selected.lines().last()
                );
            }
            let replay = view.read(cx);
            let text = replay.plan.selection_text(&replay.vm, 0..usize::MAX);
            let selection = replay.plan.rows.selection.clone();
            selection.select_all(text, window, cx);
        }
        5 => {
            let copied = TextSelection::selected_text(window, cx);
            assert_eq!(copied.lines().count(), 300, "full document");
            assert!(copied.starts_with("标题 0\n") && copied.ends_with("标题 299"));
            TextSelection::clear(window, cx);
            list.set_follow_mode(gpui::FollowMode::Tail);
            window.refresh();
        }
        _ => {
            assert!(TextSelection::selected_text(window, cx).is_empty());
            assert!(list.is_following_tail());
            println!("PASS: cross-screen drag, all 300 blocks, clear and tail");
            cx.quit();
        }
    }
}

// Drive actual hitboxes and the window's copy/quote paths without touching the clipboard.
async fn verify_table(cx: &mut gpui::AsyncWindowContext, view: &gpui::Entity<Replay>) {
    use gpui::{MouseDownEvent, MouseMoveEvent, MouseUpEvent};
    use gpui_base::TextSelection;
    cx.background_executor()
        .timer(Duration::from_millis(250))
        .await;
    let cells = cx
        .update(|window, cx| {
            // Keep the pointer off the link while forcing a fresh unselected frame.
            window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(px(1.), px(1.)),
                    ..Default::default()
                }),
                cx,
            );
            for frame in 0..3 {
                TABLE_CELLS.set(Some(Vec::new()));
                LINE_MAPS.set(0);
                CLICK_LISTENERS.set(0);
                FAST_FINISHES.set(0);
                window.refresh();
                window.draw(cx).clear(cx);
                assert_eq!(FAST_FINISHES.get(), 1, "no-selection fast path: {frame}");
                assert_eq!(LINE_MAPS.get(), 0, "unexpected eager hit-test geometry");
                assert_eq!(
                    CLICK_LISTENERS.get(),
                    1,
                    "one multi-click listener per slice"
                );
            }
            TABLE_CELLS.take().unwrap()
        })
        .unwrap();
    for word in ["rightword", "centerword", "short"] {
        let sample = cells
            .iter()
            .rev()
            .find(|cell| cell.text.ends_with(word))
            .unwrap();
        let cell = sample.surface;
        // Calculate the expected last row independently from the hit-test code.
        let layout = sample.layout.line_layout_for_index(0).unwrap();
        let (last_start, x) = layout.wrap_boundaries.last().map_or((0, px(0.)), |b| {
            let glyph = &layout.unwrapped_layout.runs[b.run_ix].glyphs[b.glyph_ix];
            (glyph.index, glyph.position.x)
        });
        let bounds = sample.layout.bounds();
        let width = layout.unwrapped_layout.width - x;
        let height = sample.layout.line_height();
        let left = match sample.align {
            gpui::TextAlign::Right => bounds.right() - width,
            gpui::TextAlign::Center => bounds.center().x - width * 0.5,
            gpui::TextAlign::Left => panic!("expected an aligned column"),
        };
        let line = Bounds::new(point(left, bounds.bottom() - height), size(width, height));
        assert_eq!(last_start > 0, word != "short", "wrap: {word}");
        assert!(last_start <= sample.text.len() - word.len());
        assert!(line.size.width < cell.size.width);
        let start = point(line.left() + px(1.), line.center().y);
        let end = point(cell.right() - px(2.), line.center().y);
        if word == "short" {
            cx.update(|window, cx| {
                LINE_MAPS.set(0);
                for _ in 0..2 {
                    window.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position: start,
                            ..Default::default()
                        }),
                        cx,
                    );
                }
                assert_eq!(
                    LINE_MAPS.get(),
                    1,
                    "reuse the link map across pointer events"
                );
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position: start,
                        button: MouseButton::Right,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
                let link = ui::selectable_text::take_pending_context_link().unwrap();
                assert_eq!(link.copy_text, "https://example.org/test");
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position: start,
                        button: MouseButton::Right,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
            })
            .unwrap();
        }
        for click_count in 1..=3 {
            let position = if click_count == 1 {
                start
            } else {
                point(line.right() - px(3.), line.center().y)
            };
            cx.update(|window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position,
                        button: MouseButton::Left,
                        click_count,
                        ..Default::default()
                    }),
                    cx,
                );
                if click_count == 1 {
                    window.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position: end,
                            pressed_button: Some(MouseButton::Left),
                            ..Default::default()
                        }),
                        cx,
                    );
                }
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position: if click_count == 1 { end } else { position },
                        button: MouseButton::Left,
                        click_count,
                        ..Default::default()
                    }),
                    cx,
                );
                window.refresh();
                window.draw(cx).clear(cx);
                let copied = TextSelection::selected_text(window, cx);
                match click_count {
                    1 => assert_eq!(copied, &sample.text[last_start..], "drag: {word}"),
                    2 => assert_eq!(copied, word, "double click"),
                    _ => assert_eq!(copied, sample.text.as_ref(), "triple click"),
                }
                assert!(view.read(cx).plan.rows.selection.quote_anchor(cx).is_some());
            })
            .unwrap();
        }
    }
    println!(
        "PASS: 3 fast frames, 0 eager line maps, 1 shared listener, link hit, wrapped right/center and padded cells, drag, double/triple click, copy and quote"
    );
    cx.update(|_, cx| cx.quit()).unwrap();
}

pub fn run(scene: String) {
    let scale = std::env::var("TUKA_BENCH_SCALE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(1.);
    // Offline replays never drive Tokio; the opt-in HTTP fixture needs a
    // worker while GPUI owns the main thread.
    let mut builder = if matches!(std::env::var("TUKA_BENCH_VERIFY").as_deref(), Ok("async-client" | "session-runs")) {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder.worker_threads(1);
        builder
    } else {
        tokio::runtime::Builder::new_current_thread()
    };
    let rt = builder.enable_all().build().unwrap();
    let _guard = rt.enter();
    gpui_platform::application()
        .with_assets(crate::TukaAssets)
        .run(move |cx| open_replay(scene, scale, cx));
}

fn open_replay(scene: String, scale: f64, cx: &mut App) {
    gpui_component::init(cx);
    ui::theme::init_bundled_fonts(cx);
    let workspace = std::env::var_os("TUKA_BENCH_WORKSPACE").is_some();
    let custom_titlebar = cfg!(target_os = "macos") && workspace;
    let options = WindowOptions {
        app_owns_titlebar_drag: custom_titlebar,
        titlebar: Some(gpui::TitlebarOptions {
            appears_transparent: true,
            traffic_light_position: custom_titlebar.then_some(point(px(14.), px(14.))),
            ..Default::default()
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(980.), px(951.)),
            cx,
        ))),
        ..Default::default()
    };
    let task = cx.open_window(options, move |window, cx| {
        ui::theme::apply(ThemeMode::Light, 100, Default::default(), Default::default(), window, cx);
        if std::env::var_os("TUKA_BENCH_STEADY_BAR").is_some() {
            // Update the Base projection too, since it owns the scrollbar.
            gpui_component::Theme::set_scrollbar_mode(
                gpui_component::scroll::ScrollbarMode::Always,
                cx,
            );
        }
        // The stream verifier counts timeline renders, not unrelated blink refreshes.
        if std::env::var_os("TUKA_BENCH_STEADY_CARET").is_some()
            || std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("stream")
        {
            gpui_component::Theme::update(cx, |theme| {
                theme.cursor_blink = gpui_base::input::CursorBlink::steady();
            });
        }
        let scroll = ScrollHandle::new();
        scroll.scroll_to_bottom();
        let start = Instant::now();
        let images = ui::image_cache::TukaImageCache::new_thumbnail(cx);
        let mut vm = fixture(&scene);
        let turns = vm.turns.len();
        let workspace = workspace.then(|| {
            cx.new(|cx| {
                ui::app_shell::TukaApp::replay_workspace(
                    std::mem::take(&mut vm),
                    scroll.clone(),
                    window,
                    cx,
                )
            })
        });
        let view = cx.new(|_| Replay {
            workspace,
            images,
            vm,
            api: ApiClient::new(DaemonEndpoint {
                base_url: "http://127.0.0.1:1".into(),
                token: String::new(),
                managed: false,
                data_dir: String::new(),
            }),
            plan: Default::default(),
            scroll: scroll.clone(),
        });

        let root = view.clone();
        if std::env::var_os("TUKA_BENCH_STAY_OPEN").is_none() {
            window
                .spawn(cx, async move |cx| {
                    drive(cx, view, scene, scale, start, turns, scroll).await;
                })
                .detach();
        }
        cx.new(|cx| Root::new(root, window, cx))
    });
    cx.spawn(async move |cx| {
        task.await.unwrap();
        cx.update(|cx| cx.activate(true));
    })
    .detach();
}

// Ask the platform adapter for this replay's own tree, without enabling a
// system-wide screen reader or requiring access to other applications.
#[cfg(target_os = "macos")]
fn activate_accessibility() {
    use objc2::{MainThreadMarker, msg_send, runtime::AnyObject};
    let app = objc2_app_kit::NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
    let Some(window) = app.keyWindow() else {
        eprintln!("Accessibility replay requires a foreground window in an unlocked session.");
        std::process::exit(2);
    };
    let content = window.contentView().unwrap();
    // NSView implements NSAccessibility. The returned array is autoreleased.
    let _: *mut AnyObject = unsafe { msg_send![&*content, accessibilityChildren] };
}

// Check mounted nodes via AppKit, including release builds where GPUI's debug
// tree is unavailable. Never log node text or inspect another process.
#[cfg(target_os = "macos")]
fn replay_accessibility_ids(
    mut on_copy: impl FnMut(&str, gpui::Point<gpui::Pixels>),
) -> HashSet<String> {
    use objc2::{MainThreadMarker, msg_send, rc::Retained, runtime::AnyObject};
    use objc2_foundation::{NSArray, NSString};
    let app = objc2_app_kit::NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
    let Some(key) = app.keyWindow() else {
        eprintln!("Accessibility verification lost the foreground window.");
        std::process::exit(2);
    };
    let frame = key.frame();
    let content = key.contentView().unwrap();
    let mut ids = HashSet::new();
    // SAFETY: NSView is an Objective-C object with the same retain semantics.
    let mut stack = vec![unsafe { Retained::cast_unchecked::<AnyObject>(content) }];
    // Keep wrappers alive so AppKit cannot reuse a visited address mid-walk.
    let mut retained = Vec::new();
    let mut visited = HashSet::new();
    while let Some(node) = stack.pop() {
        let node: Retained<AnyObject> = node;
        if !visited.insert(Retained::as_ptr(&node)) {
            continue;
        }
        // Both NSView and its AccessKit children implement NSAccessibility.
        let id: Option<Retained<NSString>> = unsafe { msg_send![&*node, accessibilityIdentifier] };
        if let Some(id) = id {
            let id = id.to_string();
            if id.ends_with(".copy") {
                // NSAccessibility frames and window frames share the AppKit screen space.
                let title: Option<Retained<NSString>> =
                    unsafe { msg_send![&*node, accessibilityTitle] };
                let rect: objc2_foundation::NSRect =
                    unsafe { msg_send![&*node, accessibilityFrame] };
                if let Some(title) = title {
                    on_copy(
                        &title.to_string(),
                        point(
                            px((rect.origin.x + rect.size.width / 2. - frame.origin.x) as f32),
                            px((frame.origin.y + frame.size.height
                                - rect.origin.y
                                - rect.size.height / 2.) as f32),
                        ),
                    );
                }
            }
            ids.insert(id);
        }
        let children: Option<Retained<NSArray<AnyObject>>> =
            unsafe { msg_send![&*node, accessibilityChildren] };
        if let Some(children) = children {
            for index in 0..children.count() {
                stack.push(children.objectAtIndex(index));
            }
        }
        retained.push(node);
    }
    ids
}

async fn verify_quote(cx: &mut gpui::AsyncWindowContext, view: &gpui::Entity<Replay>) {
    use gpui::{Keystroke, MouseDownEvent, MouseMoveEvent, MouseUpEvent};
    use gpui_base::TextSelection;
    let key = if cfg!(target_os = "macos") {
        "cmd-l"
    } else {
        "ctrl-l"
    };
    let undo = if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    };
    let mut expected = "已有草稿🦀".to_string();
    let mut first_quote = String::new();
    for stage in 0..=8 {
        cx.background_executor()
            .timer(Duration::from_millis(150))
            .await;
        // Synthetic events do not wait for a display tick. Project the
        // selection and update hitboxes before sampling or clicking them.
        QUOTE_POINT.set(None);
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        cx.update(|window, cx| {
            let app = view.read(cx).workspace.clone().unwrap();
            let list = view.read(cx).list(cx).unwrap().clone();
            let bounds = list.viewport_bounds();
            let row = |offset| {
                list.bounds_for_item(list.logical_scroll_top().item_ix + offset)
                    .unwrap()
            };
            let start = point(bounds.center().x - px(355.), row(3).bottom() - px(10.));
            let end = point(
                start.x + px(70.),
                if stage <= 2 || stage == 7 {
                    row(6).bottom() - px(10.)
                } else {
                    start.y
                },
            );
            let down = |position| {
                PlatformInput::MouseDown(MouseDownEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                })
            };
            let up = |position| {
                PlatformInput::MouseUp(MouseUpEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                })
            };
            let drag = |position| {
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: Some(MouseButton::Left),
                    ..Default::default()
                })
            };
            match stage {
                0 => app.update(cx, |app, cx| app.replay_edit(&expected, window, cx)),
                1 | 3 => {
                    window.dispatch_event(down(start), cx);
                    window.dispatch_event(drag(end), cx);
                    window.dispatch_event(up(end), cx);
                }
                2 | 4 | 8 => {
                    let selected = TextSelection::selected_text(window, cx);
                    #[cfg(target_os = "macos")]
                    if std::env::var_os("TUKA_BENCH_AX").is_some() {
                        let ids = replay_accessibility_ids(|_, _| {});
                        assert!(
                            ids.contains("tuka.chat.quote-selection"),
                            "missing quote button at stage {stage}, {} IDs, {} selected lines, top {:?}",
                            ids.len(), selected.lines().count(), list.logical_scroll_top()
                        );
                    }
                    if stage != 4 {
                        assert!(
                            selected.lines().count() >= 2,
                            "expected multiple selected headings at stage {stage}, top {:?}",
                            list.logical_scroll_top()
                        );
                        if stage == 2 {
                            expected.push_str("\n\n");
                        } else {
                            let middle =
                                (50..250).map(|i| format!("标题 {i}\n")).collect::<String>();
                            assert!(
                                selected.contains(&middle),
                                "missing or reordered off-screen headings"
                            );
                        }
                        assert!(window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx));
                    } else {
                        assert_eq!(selected.lines().count(), 1);
                        first_quote.clone_from(&expected);
                        let position = QUOTE_POINT.get().expect("quote toolbar was not laid out");
                        window.dispatch_event(down(position), cx);
                        window.dispatch_event(up(position), cx);
                    }
                    for line in selected.lines() {
                        expected.push_str(&format!("> {line}\n"));
                    }
                    expected.push('\n');
                }
                5 => {
                    window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
                }
                6 => {
                    assert!(window.dispatch_keystroke(Keystroke::parse(undo).unwrap(), cx));
                    expected.clone_from(&first_quote);
                    window.dispatch_event(
                        PlatformInput::Scroll(ScrollEvent {
                            position: bounds.center(),
                            delta: ScrollDelta::Pixels(point(px(0.), px(300.))),
                            ..Default::default()
                        }),
                        cx,
                    );
                }
                7 => {
                    assert!(!list.is_following_tail());
                    window.dispatch_event(down(end), cx);
                    window.dispatch_event(drag(start), cx);
                    window.refresh();
                    window.draw(cx).clear(cx);
                    assert!(TextSelection::has_selection(window, cx));
                    // Keep the synthetic button held across a list redraw
                    // without interleaving native mouse-move events.
                    list.scroll_to(gpui::ListOffset {
                        item_ix: 20,
                        offset_in_item: px(0.),
                    });
                    window.refresh();
                    window.draw(cx).clear(cx);
                    assert_eq!(list.logical_scroll_top().item_ix, 20);
                    let to = point(start.x + px(8.), row(2).bottom() - px(10.));
                    window.dispatch_event(drag(to), cx);
                    window.dispatch_event(up(to), cx);
                }
                _ => unreachable!(),
            }
            if matches!(stage, 2 | 4..=6 | 8) {
                let (value, cursor) = app.read(cx).replay_draft(cx);
                assert_eq!(value.as_ref(), expected, "quote at stage {stage}");
                assert_eq!(cursor, expected.len());
                assert!(app.read(cx).replay_composer_focused(window, cx));
                assert!(!TextSelection::has_selection(window, cx));
            }
        })
        .unwrap();
    }
    println!(
        "PASS: shortcut, bubble, draft, caret, focus, no selection, undo and cross-screen quote"
    );
}

// Occluded AppKit windows can miss display ticks. Drive layout in functional
// replays only; refresh() would force cached views to render and mask bugs.
fn draw_if_occluded(cx: &mut gpui::AsyncWindowContext) {
    cx.update(|window, cx| {
        if !window.is_visible() {
            window.draw(cx).clear(cx);
        }
    })
    .unwrap();
}

async fn verify_stream(cx: &mut gpui::AsyncWindowContext, view: &gpui::Entity<Replay>) {
    let executor = cx.background_executor().clone();
    let mut anchor = gpui::ListOffset::default();
    let mut count = 0;
    for stage in 0..=27 {
        let delay = if (5..=24).contains(&stage) { 50 } else { 300 };
        executor.timer(Duration::from_millis(delay)).await;
        draw_if_occluded(cx);
        cx.update(|window, cx| {
            let list = view.read(cx).list(cx).unwrap().clone();
            let append = |cx: &mut App| {
                let delta = serde_json::from_value(json!({
                    "author":"assistant", "partial":true,"responseId":"stream",
                    "parts":[{"type":"text","text":format!("流式段落 {stage}。\n\n")}]
                }))
                .unwrap();
                view.update(cx, |v, cx| {
                    v.change(cx, |vm| {
                        vm.running = true;
                        vm.apply_event(&delta);
                    })
                });
            };
            match stage {
                0 => append(cx),
                1 => {
                    assert!(list.is_following_tail());
                    window.dispatch_event(
                        PlatformInput::Scroll(ScrollEvent {
                            position: list.viewport_bounds().center(),
                            delta: ScrollDelta::Pixels(point(px(0.), px(2400.))),
                            ..Default::default()
                        }),
                        cx,
                    );
                }
                // Moving the anchor bypasses caching once. Allow the first stable
                // layout to establish a reusable prepaint range before counting.
                2 | 3 => view.update(cx, |_, cx| cx.notify()),
                4 => {
                    assert!(!list.is_following_tail());
                    anchor = list.logical_scroll_top();
                    count = list.item_count();
                    println!(
                        "stream replay: visible={} count={count}",
                        window.is_visible()
                    );
                    TIMELINE_RENDERS.set(0);
                    PLAN_BUILDS.set(0);
                    PLANNED_ROWS.set(0);
                }
                5..=24 => {
                    assert_eq!(list.logical_scroll_top(), anchor);
                    append(cx);
                }
                25 => {
                    println!(
                        "offscreen: rows={} added={} plans={} renders={}",
                        PLANNED_ROWS.get(),
                        list.item_count() as isize - count as isize,
                        PLAN_BUILDS.get(),
                        TIMELINE_RENDERS.get()
                    );
                    assert_eq!(list.logical_scroll_top(), anchor);
                    assert_eq!(list.item_count(), count + 20);
                    assert_eq!(PLANNED_ROWS.get(), 20);
                    assert_eq!(PLAN_BUILDS.get(), 0);
                    assert_eq!(TIMELINE_RENDERS.get(), 0);
                    list.set_follow_mode(gpui::FollowMode::Tail);
                    view.read(cx)
                        .workspace
                        .clone()
                        .unwrap()
                        .update(cx, |_, cx| cx.notify());
                }
                26 => {
                    assert!(list.is_following_tail());
                    assert!(list.bounds_for_item(count + 19).is_some());
                    TIMELINE_RENDERS.set(0);
                    append(cx);
                }
                _ => {
                    assert!(TIMELINE_RENDERS.get() > 0);
                    assert_eq!(list.item_count(), count + 21);
                    assert!(list.bounds_for_item(count + 20).is_some());
                    assert_eq!(list.is_scrolled_to_end(), Some(true));
                }
            }
        })
        .unwrap();
    }
    let workspace = view.read_with(cx, |v, _| v.workspace.clone().unwrap());
    let side = cx.update(|w, cx| {
        workspace.update(cx, |app, cx| app.replay_side_output(w, cx))
    }).unwrap();
    let mut previous = px(0.);
    let mut paused = px(0.);
    for stage in 0..6 {
        executor.timer(Duration::from_millis(300)).await;
        draw_if_occluded(cx);
        cx.update(|window, cx| {
            let max = side.max_offset().y;
            let y = -side.offset().y;
            assert!(max > px(0.), "side viewport must overflow");
            if matches!(stage, 2 | 3) {
                assert!(y < max - px(48.));
                if stage == 2 {
                    paused = y;
                } else {
                    assert_eq!(y, paused);
                }
            } else {
                assert_eq!(y, max, "side tail at stage {stage}");
            }
            if stage % 2 == 0 {
                workspace.update(cx, |app, cx| app.replay_side_output(window, cx));
            } else {
                assert!(max > previous, "append must grow the side timeline");
                if stage != 5 {
                    window.dispatch_event(PlatformInput::Scroll(ScrollEvent {
                        position: side.bounds().center(),
                        delta: ScrollDelta::Pixels(point(px(0.), if stage == 1 { px(300.) } else { -max })),
                        ..Default::default()
                    }), cx);
                }
            }
            previous = max;
        }).unwrap();
    }
    println!("PASS: offscreen streaming, history anchor, tail follow and visible append; side pause and resume");
    cx.update(|_, cx| cx.quit()).unwrap();
}

async fn verify_shell_logs(cx: &mut gpui::AsyncWindowContext, view: &gpui::Entity<Replay>) {
    let app = cx
        .update(|_, cx| view.read(cx).workspace.clone().unwrap())
        .unwrap();
    let open = |cx: &mut gpui::AsyncWindowContext, short| {
        SHELL_COMMAND.set(None);
        cx.update(|_, cx| app.update(cx, |app, cx| app.replay_open_shell_logs(short, cx)))
            .unwrap();
        // Completed tool results populate the two lists in a deferred update.
        for _ in 0..3 {
            cx.update(|w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
            })
            .unwrap();
        }
        cx.update(|_, cx| app.read(cx).replay_shell_logs()).unwrap()
    };
    let [out, err] = open(cx, false);
    let wheel = |cx: &mut gpui::AsyncWindowContext, position, delta, touch_phase| {
        cx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position,
                    delta,
                    touch_phase,
                    ..Default::default()
                }),
                cx,
            );
            w.draw(cx).clear(cx);
        })
        .unwrap();
    };
    use gpui::TouchPhase::{Ended, Moved, Started};
    let pixels = |y| ScrollDelta::Pixels(point(px(0.), px(y)));
    let check_layout = |cx: &mut gpui::AsyncWindowContext| {
        let height = cx.update(|w, _| w.viewport_size().height).unwrap();
        let (stdout, stderr) = (out.viewport_bounds(), err.viewport_bounds());
        println!("shell logs: height={height:?}, stdout={stdout:?}, stderr={stderr:?}");
        assert!(stdout.size.height > px(40.) && stderr.size.height > px(40.));
        assert!(stdout.bottom() < stderr.top());
        assert!(stderr.bottom() <= height && height - stderr.bottom() < px(100.));
        assert!(out.max_offset_for_scrollbar().y > px(0.));
        assert!(err.max_offset_for_scrollbar().y > px(0.));
    };
    check_layout(cx);
    let bounds = out.viewport_bounds();
    let err_bounds = err.viewport_bounds();
    // The long command above stdout owns its own scrollable viewport.
    let (command, text) = SHELL_COMMAND.get().unwrap();
    assert!(command.bottom() < bounds.top() && command.size.height > px(40.));
    wheel(
        cx,
        command.center(),
        ScrollDelta::Lines(point(0., -3.)),
        Moved,
    );
    let (after, scrolled) = SHELL_COMMAND.get().unwrap();
    assert_eq!(after, command);
    assert!(scrolled.top() < text.top(), "command did not scroll");
    assert_eq!(
        out.viewport_bounds(),
        bounds,
        "outer panel moved with the command"
    );
    let pos = bounds.center();
    wheel(cx, pos, pixels(-80.), Moved);
    assert!(
        out.scroll_px_offset_for_scrollbar().y < px(0.),
        "stdout did not scroll"
    );
    assert_eq!(
        out.viewport_bounds(),
        bounds,
        "outer panel moved with stdout"
    );
    assert_eq!(err.scroll_px_offset_for_scrollbar().y, px(0.));

    cx.update(|w, cx| {
        out.set_follow_mode(gpui::FollowMode::Tail);
        w.refresh();
        w.draw(cx).clear(cx);
    })
    .unwrap();
    wheel(cx, pos, pixels(0.), Started);
    wheel(cx, pos, pixels(80.), Moved);
    assert!(!out.is_following_tail(), "scrolling up should pause follow");
    wheel(cx, pos, pixels(-80.), Moved);
    assert!(
        out.is_following_tail(),
        "returning to the bottom should resume follow"
    );
    assert_eq!(out.viewport_bounds(), bounds);
    // Scrolling through either edge cannot move another card or the panel.
    wheel(cx, pos, pixels(-40.), Moved);
    assert_eq!(out.viewport_bounds(), bounds);
    assert!(out.is_following_tail());
    wheel(cx, pos, pixels(60.), Moved);
    assert!(!out.is_following_tail());
    wheel(cx, pos, pixels(10000.), Moved);
    wheel(cx, pos, pixels(40.), Moved);
    assert_eq!(out.scroll_px_offset_for_scrollbar().y, px(0.));
    assert_eq!(out.viewport_bounds(), bounds);
    assert_eq!(err.viewport_bounds(), err_bounds);
    assert_eq!(err.scroll_px_offset_for_scrollbar().y, px(0.));

    // Move directly between the two lists with no click or lift.
    wheel(cx, err_bounds.center(), pixels(-40.), Moved);
    wheel(cx, err_bounds.center(), pixels(0.), Ended);
    assert!(err.scroll_px_offset_for_scrollbar().y < px(0.));
    assert_eq!(out.scroll_px_offset_for_scrollbar().y, px(0.));
    let err_offset = err.scroll_px_offset_for_scrollbar();
    wheel(cx, pos, ScrollDelta::Lines(point(0., -3.)), Moved);
    assert!(out.scroll_px_offset_for_scrollbar().y < px(0.));
    assert_eq!(err.scroll_px_offset_for_scrollbar(), err_offset);

    cx.update(|w, _| w.resize(size(px(980.), px(640.))))
        .unwrap();
    cx.background_executor()
        .timer(Duration::from_millis(250))
        .await;
    cx.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
    })
    .unwrap();
    check_layout(cx);
    assert!(out.viewport_bounds().size.height < bounds.size.height);
    assert!(err.viewport_bounds().size.height < err_bounds.size.height);
    let previous = out.viewport_bounds();
    let [out, err] = open(cx, true);
    let (command, text) = SHELL_COMMAND.get().unwrap();
    println!(
        "short command: {command:?}, stdout={:?}, stderr={:?}",
        out.viewport_bounds(),
        err.viewport_bounds()
    );
    assert!(command.size.height >= text.size.height);
    assert!(
        out.viewport_bounds().top() < previous.top(),
        "short command did not shrink"
    );
    assert!(out.viewport_bounds().size.height > previous.size.height);
    assert!(err.viewport_bounds().size.height >= px(19.));
    assert_eq!(err.max_offset_for_scrollbar().y, px(0.));
    println!("PASS: independent shell scrolling and responsive layout");
}

async fn verify_workspace(cx: &mut gpui::AsyncWindowContext, view: &gpui::Entity<Replay>) {
    let executor = cx.background_executor().clone();
    let mut anchor = gpui::ListOffset::default();
    let mut height = px(0.);
    let mut initial_viewport = None;
    let ax = cfg!(target_os = "macos") && std::env::var_os("TUKA_BENCH_AX").is_some();
    for stage in 0..=if ax { 19 } else { 14 } {
        executor.timer(Duration::from_millis(250)).await;
        draw_if_occluded(cx);
        cx.update(|window, cx| {
            let list = view.read(cx).list(cx).unwrap().clone();
            let bounds = list.viewport_bounds();
            let workspace = view.read(cx).workspace.clone().unwrap();
            if matches!(stage, 0 | 1 | 2) {
                assert!(workspace.read(cx).replay_composer_focused(window, cx), "lost composer focus at {stage}");
            }
            let edit = |value: &str, window: &mut Window, cx: &mut App| {
                workspace.update(cx, |app, cx| app.replay_edit(value, window, cx));
            };
            let append = |cx: &mut App| {
                let event = json!({"id":format!("stream{stage}"),"author":"assistant",
                            "responseId":"stream","partial":true,"parts":[{"type":"text","text":"新增段落。\n\n"}]});
                view.update(cx, |v, cx| {
                    v.change(cx, |vm| {
                        vm.apply_event(&serde_json::from_value(event).unwrap());
                    })
                });
            };
            #[cfg(target_os = "macos")]
            if matches!(stage, 0 | 3 | 13) && std::env::var_os("TUKA_BENCH_AX").is_some() {
                let ids = replay_accessibility_ids(|_, _| {});
                let blocks = ids
                    .iter()
                    .filter(|key| key.starts_with("tuka.chat.turn.0.block"))
                    .count();
                println!(
                    "AX stage {stage}: {} IDs, {blocks} off-first blocks",
                    ids.len()
                );
                for id in ["tuka.chat.timeline", "tuka.chat.composer", "tuka.top-chrome"] {
                    assert!(ids.contains(id), "missing {id} at stage {stage}");
                }
                match stage {
                    0 => assert!(ids.contains("tuka.chat.turn.0.block299.0") && blocks < 100),
                    3 => {
                        assert!(ids.contains("tuka.chat.turn.0"));
                        assert!(!ids.contains("tuka.chat.turn.0.block299.0"));
                    }
                    13 => assert!(ids.contains("tuka.chat.turn.9")),
                    _ => unreachable!(),
                }
            }
            match stage {
                0 => {
                    assert!(list.is_following_tail());
                    window.dispatch_event(
                        PlatformInput::Scroll(ScrollEvent {
                            position: bounds.center(),
                            delta: ScrollDelta::Pixels(point(px(0.), px(500.))),
                            ..Default::default()
                        }),
                        cx,
                    );
                }
                1 => {
                    assert!(!list.is_following_tail(), "wheel should pause follow");
                    anchor = list.logical_scroll_top();
                    append(cx);
                }
                2 => {
                    assert_eq!(list.logical_scroll_top(), anchor, "stream moved history");
                    list.scrollbar_drag_started();
                    list.set_offset_from_scrollbar(point(px(0.), px(0.)));
                }
                3 => {
                    assert_eq!(list.logical_scroll_top().item_ix, 0);
                    assert!(list.is_scrollbar_dragging());
                    let max = list.max_offset_for_scrollbar().y;
                    list.set_offset_from_scrollbar(point(px(0.), -max * 0.5));
                }
                4 => {
                    let i = list.logical_scroll_top().item_ix;
                    assert!(i > 0 && i < list.item_count() - 1);
                    list.scrollbar_drag_ended();
                    assert!(!list.is_scrollbar_dragging());
                    let pos = point(bounds.right() - px(70.), bounds.bottom() - px(32.));
                    window.dispatch_event(
                        PlatformInput::MouseDown(gpui::MouseDownEvent {
                            position: pos,
                            button: gpui::MouseButton::Left,
                            click_count: 1,
                            ..Default::default()
                        }),
                        cx,
                    );
                    window.dispatch_event(
                        PlatformInput::MouseUp(gpui::MouseUpEvent {
                            position: pos,
                            button: gpui::MouseButton::Left,
                            click_count: 1,
                            ..Default::default()
                        }),
                        cx,
                    );
                }
                5 => {
                    assert!(list.is_following_tail(), "jump button");
                    append(cx);
                }
                6 => {
                    assert!(list.is_following_tail());
                    assert_eq!(list.is_scrolled_to_end(), Some(true));
                    height = bounds.size.height;
                    edit("一\n二\n三\n四\n五", window, cx);
                }
                7 => {
                    assert!(bounds.size.height < height, "composer did not grow");
                    edit("", window, cx);
                }
                8 => {
                    assert_eq!(bounds.size.height, height);
                    // AppKit can round the centered window's initial size by one
                    // logical pixel. Restore the actual viewport for the height check.
                    initial_viewport = Some(window.viewport_size());
                    window.resize(size(px(720.), px(760.)));
                }
                9 => {
                    assert!(bounds.size.width < px(760.));
                    assert_eq!(list.is_scrolled_to_end(), Some(true));
                    window.resize(initial_viewport.unwrap());
                }
                10 => {
                    assert_eq!(bounds.size.height, height);
                    ui::theme::apply(ThemeMode::Light, 125, Default::default(), Default::default(), window, cx);
                }
                11 => {
                    assert_eq!(window.rem_size(), ui::theme::typography::scaled_rem_base(125));
                    assert_eq!(list.is_scrolled_to_end(), Some(true));
                    ui::theme::apply(ThemeMode::Light, 100, Default::default(), Default::default(), window, cx);
                }
                12 => {
                    assert_eq!(window.rem_size(), ui::theme::typography::scaled_rem_base(100));
                    assert_eq!(list.is_scrolled_to_end(), Some(true));
                    view.update(cx, |v, cx| {
                        v.change(cx, |vm| {
                            *vm = fixture("S1");
                            vm.session_id = "short".into();
                        })
                    });
                }
                13 => {
                    assert!(list.item_count() < 100 && list.is_following_tail());
                    view.update(cx, |v, cx| v.change(cx, |vm| *vm = fixture("S6")));
                }
                14 if ax => {
                    assert!(list.item_count() >= 300 && list.is_following_tail());
                    view.update(cx, |v, cx| v.change(cx, |vm| {
                        *vm = fixture("S3");
                        vm.session_id = "rich".into();
                    }));
                    COPY_SINK.set(Some(Vec::new()));
                }
                #[cfg(target_os = "macos")]
                15 => {
                    // Trigger a sibling redraw without forcing a full refresh. Verify
                    // the next click uses replayed AX nodes and event listeners.
                    ROWS.set(0);
                    TIMES.with_borrow_mut(|v| v.clear());
                    view.update(cx, |_, cx| cx.notify());
                    return;
                }
                #[cfg(target_os = "macos")]
                16..=18 => {
                    if stage == 16 {
                        assert!(TIMES.with_borrow(|v| !v.is_empty()));
                        assert_eq!(ROWS.get(), 0, "sibling redraw rebuilt timeline");
                    }
                    let wanted = ["复制 rust 代码", "复制表格", "复制本轮回答"][stage - 16];
                    let mut buttons = Vec::new();
                    replay_accessibility_ids(|name, pos| buttons.push((name.to_owned(), pos)));
                    let position = buttons.iter()
                        .filter(|(name, pos)| name == wanted && bounds.contains(pos))
                        .map(|(_, pos)| *pos).max_by_key(|pos| pos.y)
                        .unwrap_or_else(|| panic!("missing {wanted}: {buttons:?}"));
                    window.dispatch_event(PlatformInput::MouseDown(gpui::MouseDownEvent {
                        position, button: gpui::MouseButton::Left, click_count: 1, ..Default::default()
                    }), cx);
                    window.dispatch_event(PlatformInput::MouseUp(gpui::MouseUpEvent {
                        position, button: gpui::MouseButton::Left, click_count: 1, ..Default::default()
                    }), cx);
                }
                _ => {
                    if ax {
                        let copied = COPY_SINK.take().unwrap();
                        assert_eq!(copied.len(), 3);
                        assert_eq!(copied[0].trim(), "let value = 42;");
                        assert!(copied[1].contains("项目") && copied[1].contains("通过"));
                        assert!(copied[2].contains("第 172 条记录") && copied[2].matches("let value = 42;").count() == 2);
                        println!("PASS: AX code, table and full response copy callbacks");
                    } else {
                        assert!(list.item_count() >= 300 && list.is_following_tail());
                    }
                    println!(
                        "PASS: wheel, stream anchor, scrollbar, jump, tail, composer, resize, sessions. AX={}",
                        window.is_a11y_active()
                    );
                }
            }
            window.refresh();
        }).unwrap();
    }
    verify_final_anchor(cx, view).await;
    cx.update(|_, cx| cx.quit()).unwrap();
}

// Let normal model notifications drive layout, including the cached view.
// A forced window.refresh() here would hide missing invalidations.
async fn verify_final_anchor(cx: &mut gpui::AsyncWindowContext, view: &gpui::Entity<Replay>) {
    let executor = cx.background_executor().clone();
    let text: String = (0..100)
        .map(|i| format!("正在生成的正文 {i}\n\n"))
        .collect();
    let answer: EventView = serde_json::from_value(json!({
        "id":"answer","invocationId":"run","responseId":"response","author":"assistant",
        "parts":[{"type":"text","text":text}],"usage":{"totalTokens":42}
    }))
    .unwrap();
    let mut preview = answer.clone();
    preview.partial = true;
    preview.usage = None;
    // Grow the rows on reload so proportional and absolute offsets differ.
    let mut stored = answer.clone();
    stored.parts[0].text = text.replace("\n\n", "  \n补充行\n\n");
    for follow in [true, false] {
        let session = format!("final-{follow}");
        let mut reading = None;
        let mut row_height = px(0.);
        for stage in 0..=5 {
            executor.timer(Duration::from_millis(200)).await;
            draw_if_occluded(cx);
            cx.update(|window, cx| {
                let list = view.read(cx).list(cx).unwrap().clone();
                if stage >= 2 {
                    // Header, 100 paragraphs and, only after final, a footer.
                    assert_eq!(list.item_count(), 101 + usize::from(stage >= 3));
                    assert_eq!(list.is_following_tail(), follow, "stage {stage}");
                    if follow {
                        assert_eq!(list.is_scrolled_to_end(), Some(true));
                    } else {
                        let top = list.logical_scroll_top();
                        let bounds = list.bounds_for_item(top.item_ix).unwrap();
                        let y = bounds.top();
                        let expected = reading.get_or_insert((top, y));
                        assert_eq!((top, y), *expected, "reading position at stage {stage}");
                        if stage == 5 {
                            assert!(bounds.size.height > row_height, "stale row after replay");
                        }
                        row_height = bounds.size.height;
                    }
                }
                match stage {
                    0 => view.update(cx, |v, cx| {
                        v.change(cx, |vm| {
                            *vm = SessionViewModel::default();
                            vm.session_id.clone_from(&session);
                            vm.running = true;
                            vm.apply_event(&preview);
                        })
                    }),
                    1 if !follow => {
                        window.dispatch_event(
                            PlatformInput::Scroll(ScrollEvent {
                                position: list.viewport_bounds().center(),
                                delta: ScrollDelta::Pixels(point(px(0.), px(500.))),
                                ..Default::default()
                            }),
                            cx,
                        );
                    }
                    2 => view.update(cx, |v, cx| v.change(cx, |vm| vm.apply_event(&answer))),
                    3 => view.update(cx, |v, cx| v.change(cx, |vm| vm.running = false)),
                    4 => {
                        let mut snapshot = SessionViewModel::default();
                        snapshot.session_id.clone_from(&session);
                        snapshot.apply_event(&stored);
                        let workspace = view.read(cx).workspace.clone().unwrap();
                        workspace.update(cx, |app, cx| {
                            app.apply_session_replay(snapshot);
                            cx.notify();
                        });
                    }
                    _ => {}
                }
            })
            .unwrap();
        }
        println!("PASS: final, done, session replay; follow={follow}, reading={reading:?}");
    }
}

async fn drive(
    cx: &mut gpui::AsyncWindowContext,
    view: gpui::Entity<Replay>,
    scene: String,
    scale: f64,
    start: Instant,
    turns: usize,
    scroll: ScrollHandle,
) {
    let executor = cx.background_executor().clone();
    #[cfg(target_os = "macos")]
    if std::env::var_os("TUKA_BENCH_AX").is_some() {
        executor.timer(Duration::from_millis(250)).await;
        activate_accessibility();
        executor.timer(Duration::from_millis(200)).await;
        assert!(
            cx.update(|w, _| w.is_a11y_active()).unwrap(),
            "AccessKit did not activate"
        );
    }
    if std::env::var_os("TUKA_BENCH_VERIFY").is_some() {
        #[cfg(feature = "code-highlighting")]
        if std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("highlight") {
            assert_eq!(scene, "S7");
            executor.timer(Duration::from_millis(300)).await;
            let anchor = cx
                .update(|w, cx| {
                    let list = view.read(cx).list(cx).unwrap().clone();
                    list.scroll_to(gpui::ListOffset {
                        item_ix: 1,
                        offset_in_item: px(0.),
                    });
                    w.refresh();
                    w.draw(cx).clear(cx);
                    list.logical_scroll_top()
                })
                .unwrap();
            for _ in 0..60 {
                executor.timer(Duration::from_millis(50)).await;
                if cx
                    .update(|w, cx| ui::code_highlight::stats(w, cx).hits > 0)
                    .unwrap()
                {
                    break;
                }
            }
            cx.update(|w, cx| {
                let replay = view.read(cx);
                let list = replay.list(cx).unwrap().clone();
                assert_eq!(list.logical_scroll_top(), anchor);
                let text = replay.plan.selection_text(&replay.vm, 0..usize::MAX);
                let code = (0..2000)
                    .map(|j| format!("let v{j} = {j};\n"))
                    .collect::<String>();
                assert!(text.contains(code.trim_end()));
                replay.plan.rows.selection.clone().select_all(text, w, cx);
                list.scroll_to(gpui::ListOffset {
                    item_ix: 5,
                    offset_in_item: px(0.),
                });
                w.refresh();
            })
            .unwrap();
            executor.timer(Duration::from_millis(250)).await;
            cx.update(|w, cx| {
                let stats = ui::code_highlight::stats(w, cx);
                assert_eq!(stats.runs, 1);
                assert!(stats.hits >= 2, "hits={}", stats.hits);
                let copied = gpui_base::TextSelection::selected_text(w, cx);
                let replay = view.read(cx);
                let original = replay.plan.selection_text(&replay.vm, 0..usize::MAX);
                assert_eq!(copied.as_bytes(), original.as_bytes());
                println!(
                    "PASS: highlighted 2000 lines, anchor and copy; parses={} hits={} elapsed_ms={} styles_us={}",
                    stats.runs, stats.hits, stats.elapsed_ms, stats.styles_us
                );
                cx.quit();
            })
            .unwrap();
            return;
        }
        if std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("stream") {
            verify_stream(cx, &view).await;
            return;
        }
        if std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("edges") {
            verify_edge_scroll(cx, &view).await;
            return;
        }
        if std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("panes") {
            use gpui::{MouseDownEvent, MouseMoveEvent, MouseUpEvent};
            for side in [false, true, false] {
                cx.update(|window, cx| {
                    let x = if side {
                        window.viewport_size().width - px(239.)
                    } else {
                        px(1.)
                    };
                    let position = point(x, px(if side { 120. } else { 90. }));
                    window.dispatch_event(
                        PlatformInput::MouseDown(MouseDownEvent {
                            position,
                            button: MouseButton::Left,
                            click_count: 1,
                            ..Default::default()
                        }),
                        cx,
                    );
                    // Move down and back through the paragraph gap, passing both
                    // sidebar rows by Y. Check every frame, not just mouse-up.
                    let mut end = position;
                    let path: &[f32] = if side {
                        &[155.]
                    } else {
                        &[110., 125., 145., 165., 130.]
                    };
                    for &y in path {
                        let cursor_x = if !side && y == 145. {
                            window.viewport_size().width - px(180.)
                        } else {
                            x + px(100.)
                        };
                        end = point(cursor_x, px(y));
                        window.dispatch_event(
                            PlatformInput::MouseMove(MouseMoveEvent {
                                position: end,
                                pressed_button: Some(MouseButton::Left),
                                ..Default::default()
                            }),
                            cx,
                        );
                        window.refresh();
                        window.draw(cx).clear(cx);
                        assert_eq!(
                            gpui_base::TextSelection::selected_text(window, cx),
                            if side { "STEP\nREPLY" } else { "FIRST" },
                            "drag at y={y}"
                        );
                    }
                    let position = end;
                    window.dispatch_event(
                        PlatformInput::MouseUp(MouseUpEvent {
                            position,
                            button: MouseButton::Left,
                            click_count: 1,
                            ..Default::default()
                        }),
                        cx,
                    );
                })
                .unwrap();
                executor.timer(Duration::from_millis(150)).await;
                cx.update(|window, cx| {
                    let text = gpui_base::TextSelection::selected_text(window, cx);
                    assert_eq!(text, if side { "STEP\nREPLY" } else { "FIRST" });
                })
                .unwrap();
            }
            cx.update(|window, cx| {
                let side = window.viewport_size().width - px(230.);
                // Shift and blank drags must not cross panes. Drag across the
                // two selectable values in both directions to check isolation.
                for (start, end, shift, expected) in [
                    (point(side, px(119.)), point(side + px(85.), px(154.)), true, None),
                    (
                        point(px(12.), px(150.)),
                        point(side + px(85.), px(154.)),
                        false,
                        None,
                    ),
                    (
                        point(px(12.), px(12.)),
                        point(side + px(85.), px(154.)),
                        false,
                        None,
                    ),
                    (
                        point(side - px(9.), px(223.)),
                        point(side + px(210.), px(265.)),
                        false,
                        Some("失败 /tmp/测试.rs"),
                    ),
                    (
                        point(side + px(170.), px(246.)),
                        point(side - px(9.), px(223.)),
                        false,
                        Some("/tmp/项目 A/main.rs"),
                    ),
                ] {
                    let modifiers = gpui::Modifiers {
                        shift,
                        ..Default::default()
                    };
                    window.dispatch_event(
                        PlatformInput::MouseDown(MouseDownEvent {
                            position: start,
                            button: MouseButton::Left,
                            click_count: 1,
                            modifiers,
                            ..Default::default()
                        }),
                        cx,
                    );
                    window.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position: end,
                            pressed_button: Some(MouseButton::Left),
                            modifiers,
                            ..Default::default()
                        }),
                        cx,
                    );
                    window.dispatch_event(
                        PlatformInput::MouseUp(MouseUpEvent {
                            position: end,
                            button: MouseButton::Left,
                            click_count: 1,
                            modifiers,
                            ..Default::default()
                        }),
                        cx,
                    );
                    window.draw(cx).clear(cx);
                    let text = gpui_base::TextSelection::selected_text(window, cx);
                    if let Some(expected) = expected {
                        assert_eq!(text, expected, "selection crossed adjacent values");
                    } else if shift {
                        assert!(
                            !text.contains("FIRST") && !text.contains("LAST"),
                            "shift crossed panes: {text}"
                        );
                    } else {
                        assert!(
                            !text.contains("STEP") && !text.contains("REPLY"),
                            "blank drag crossed panes: {text}"
                        );
                    }
                }
            })
            .unwrap();
            println!("PASS: isolated timeline and subagent selections, Shift, blank drags, error and path");
            cx.update(|_, cx| cx.quit()).unwrap();
            return;
        }
        if scene == "S11" {
            verify_table(cx, &view).await;
            return;
        }
        if std::env::var_os("TUKA_BENCH_WORKSPACE").is_some() {
            if std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("logs") {
                verify_shell_logs(cx, &view).await;
                cx.update(|_, cx| cx.quit()).unwrap();
                return;
            }
            if std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("session-runs") {
                let app = cx.update(|_, cx| view.read(cx).workspace.clone().unwrap()).unwrap();
                let sid = cx.update(|_, cx| app.update(cx, |app, cx| app.replay_queue_start(cx))).unwrap().await.unwrap().unwrap();
                let deadline = Instant::now() + Duration::from_secs(24);
                let mut step=0;
                loop {
                    executor.timer(Duration::from_millis(100)).await;
                    let done=cx.update(|w,cx|{
                        w.refresh();w.draw(cx).clear(cx);
                        let (done,bounds)=app.update(cx,|app,cx|app.replay_queue_step(&sid,step,w,cx));
                        if let Some(b)=bounds {
                            let position=b.center();
                            w.dispatch_event(PlatformInput::MouseDown(gpui::MouseDownEvent{position,button:MouseButton::Left,click_count:1,..Default::default()}),cx);
                            w.dispatch_event(PlatformInput::MouseUp(gpui::MouseUpEvent{position,button:MouseButton::Left,click_count:1,..Default::default()}),cx);
                            step+=1;
                        }
                        done
                    }).unwrap();
                    if done {break;}
                    assert!(Instant::now()<deadline,"shared queue UI stalled at step {step}");
                }
                for (title_first, title) in [(true, "标题先到"), (false, "标题后到")] {
                    cx.update(|_, cx| app.update(cx, |app, cx| app.replay_opening(title_first, cx))).unwrap();
                    let deadline = Instant::now() + Duration::from_secs(12);
                    let mut saw_first = false;
                    loop {
                        executor.timer(Duration::from_millis(50)).await;
                        let (header, sidebar, finished) = cx.update(|w, cx| {
                            w.refresh();
                            w.draw(cx).clear(cx);
                            app.read(cx).replay_opening_state(title)
                        }).unwrap();
                        saw_first |= if title_first { header && sidebar && !finished } else { finished && !header && !sidebar };
                        if header && sidebar && finished {
                            assert!(saw_first, "missing intermediate state: {title}");
                            break;
                        }
                        assert!(Instant::now() < deadline, "{title}: header={header} sidebar={sidebar} finished={finished}");
                    }
                }
                for step in 0..4 {
                    let deadline = Instant::now() + Duration::from_secs(12);
                    loop {
                        executor.timer(Duration::from_millis(50)).await;
                        if cx.update(|w, cx| {
                            w.refresh();
                            w.draw(cx).clear(cx);
                            app.update(cx, |app, cx| app.replay_notice_step(step, cx))
                        }).unwrap() {
                            break;
                        }
                        assert!(Instant::now() < deadline, "run notice recovery stalled at step {step}");
                    }
                }
                println!("PASS: native shared queue paused and edited; header and sidebar updated in both title orders; quota notice cleared on retry");
                cx.update(|_, cx| cx.quit()).unwrap();return;
            }
            if std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("async-client") {
                let app = cx
                    .update(|_, cx| view.read(cx).workspace.clone().unwrap())
                    .unwrap();
                cx.update(|_, cx| app.update(cx, |app, cx| app.replay_start_async_fixture(cx)))
                    .unwrap()
                    .await
                    .unwrap()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(24);
                let mut clicked_banner = false;
                let mut opened_task = false;
                let mut stopping = false;
                loop {
                    executor.timer(Duration::from_millis(100)).await;
                    let ready = cx
                        .update(|w, cx| {
                            w.refresh();
                            w.draw(cx).clear(cx);
                            if !clicked_banner
                                && let Some(bounds) = app.read(cx).replay_async_banner(cx)
                            {
                                let position = point(bounds.left() + px(32.), bounds.center().y);
                                w.dispatch_event(
                                    PlatformInput::MouseDown(gpui::MouseDownEvent {
                                        position,
                                        button: MouseButton::Left,
                                        click_count: 1,
                                        ..Default::default()
                                    }),
                                    cx,
                                );
                                w.dispatch_event(
                                    PlatformInput::MouseUp(gpui::MouseUpEvent {
                                        position,
                                        button: MouseButton::Left,
                                        click_count: 1,
                                        ..Default::default()
                                    }),
                                    cx,
                                );
                                clicked_banner = true;
                            } else if clicked_banner && !opened_task {
                                opened_task =
                                    app.update(cx, |a, cx| a.replay_open_first_async_task(cx));
                            }
                            opened_task
                                && app
                                    .update(cx, |app, cx| app.replay_async_stop(&mut stopping, cx))
                        })
                        .unwrap();
                    if ready {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "async task stalled: banner_clicked={clicked_banner}, opened_task={opened_task}, stopping={stopping}"
                    );
                }
                println!("PASS: native task card opened fixture stdout and confirmed cancellation");
                cx.update(|_, cx| cx.quit()).unwrap();
                return;
            }
            if std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("terminal") {
                assert_eq!(scene, "S6");
                cx.update(|_, cx| cx.bind_keys(crate::app_key_bindings()))
                    .unwrap();
                for phase in 0..=8 {
                    executor.timer(Duration::from_millis(180)).await;
                    if phase == 2 && cfg!(windows) {
                        // Keep the synthetic, focused grid mounted for the PID-scoped UIA probe.
                        executor.timer(Duration::from_secs(5)).await;
                    }
                    if phase == 8 {
                        let session = cx
                            .update(|_, cx| {
                                let app = view.read(cx).workspace.as_ref().unwrap().read(cx);
                                app.replay_terminal_view().read(cx).session.clone()
                            })
                            .unwrap();
                        if std::env::var_os("TUKA_BENCH_TERMINAL_IMAGES").is_some() {
                            use futures_util::FutureExt as _;
                            cx.update(|w, cx| {
                                let app = view.read(cx).workspace.as_ref().unwrap().read(cx);
                                let focus = app.replay_terminal_view().read(cx).focus.clone();
                                focus.focus(w, cx);
                            })
                            .unwrap();
                            executor.timer(Duration::from_millis(100)).await;
                            let producer = session.clone();
                            let mut images =
                                executor.spawn(async move { producer.fixture_images() });
                            let mut waits = Vec::new();
                            let key = gpui::Keystroke::parse("ctrl-g").unwrap();
                            while (&mut images).now_or_never().is_none() {
                                executor.timer(Duration::from_millis(2)).await;
                                cx.update(|w, cx| {
                                    INPUT_WAIT.set(Duration::ZERO);
                                    w.dispatch_keystroke(key.clone(), cx);
                                    waits.push(INPUT_WAIT.get().as_micros());
                                    assert_eq!(session.take_fixture_input(), Some(vec![7]));
                                })
                                .unwrap();
                            }
                            waits.sort_unstable();
                            let n = waits.len();
                            assert!(n > 0);
                            println!(
                                "terminal-ui: images=1000 n={n} wait_us={}/{}/{}",
                                waits[n / 2],
                                waits[n * 95 / 100],
                                waits[n * 99 / 100]
                            );
                        }
                        TERMINAL_PAINT_NS.with(|s| *s.borrow_mut() = Some(Vec::new()));
                        TERMINAL_RUNS.set(0);
                        TERMINAL_RENDERS.set(0);
                        TIMELINE_RENDERS.set(0);
                        WORKSPACE_RENDERS.set(0);
                        let start = Instant::now();
                        executor.spawn(async move { session.fixture_burst() }).await;
                        let elapsed = start.elapsed();
                        executor.timer(Duration::from_millis(150)).await;
                        let mut samples =
                            TERMINAL_PAINT_NS.with(|s| s.borrow_mut().take().unwrap());
                        samples.sort_unstable();
                        let n = samples.len();
                        assert!(n > 0, "terminal never painted");
                        println!(
                            "terminal-paint: n={n} ns={}/{}/{}",
                            samples[n / 2],
                            samples[n * 95 / 100],
                            samples[n * 99 / 100]
                        );
                        let frames = TERMINAL_RENDERS.get();
                        println!("terminal-runs: rebuilt={}", TERMINAL_RUNS.get());
                        println!(
                            "terminal: 100000 lines in {elapsed:?}, grid renders={frames}, workspace renders={}, timeline renders={}",
                            WORKSPACE_RENDERS.get(),
                            TIMELINE_RENDERS.get()
                        );
                        assert!((1..1000).contains(&frames));
                        assert!(WORKSPACE_RENDERS.get() < 100 && TIMELINE_RENDERS.get() < 100);
                    }
                    cx.update(|w, cx| {
                        w.refresh();
                        w.draw(cx).clear(cx);
                    })
                    .unwrap();
                    cx.update(|w, cx| {
                        let workspace = view.read(cx).workspace.clone().unwrap();
                        if phase == 1 {
                            #[cfg(windows)]
                            w.activate_window();
                            let position = crate::ui::terminal::STAGE_POSITION
                                .take()
                                .expect("missing stage button");
                            w.dispatch_event(
                                PlatformInput::MouseDown(gpui::MouseDownEvent {
                                    position,
                                    button: MouseButton::Left,
                                    click_count: 1,
                                    ..Default::default()
                                }),
                                cx,
                            );
                            w.dispatch_event(
                                PlatformInput::MouseUp(gpui::MouseUpEvent {
                                    position,
                                    button: MouseButton::Left,
                                    click_count: 1,
                                    ..Default::default()
                                }),
                                cx,
                            );
                            // Mount the automatically opened tab before checking preview focus.
                            w.refresh();
                            w.draw(cx).clear(cx);
                        }
                        #[cfg(target_os = "macos")]
                        if phase == 2 && std::env::var_os("TUKA_BENCH_AX").is_some() {
                            let ids = replay_accessibility_ids(|_, _| {});
                            for name in ["panel", "grid", "paste"] {
                                assert!(
                                    ids.contains(&format!("tuka.terminal.{name}")),
                                    "missing terminal AX {name}"
                                );
                            }
                            println!("PASS: terminal AX grid, panel and controls");
                        }
                        if phase == 2 {
                            use gpui::EntityInputHandler;
                            ui::app_shell::TukaApp::verify_workbench_tab_switching(
                                &workspace, w, cx,
                            );
                            let grid = workspace.read(cx).replay_terminal_view();
                            grid.update(cx, |v, cx| {
                                v.replace_and_mark_text_in_range(None, "拼🦀", Some(3..3), w, cx);
                                assert_eq!(v.marked_text_range(w, cx), Some(0..3));
                                v.unmark_text(w, cx);
                                v.replace_and_mark_text_in_range(None, "zhong", None, w, cx);
                                v.replace_text_in_range(None, "中文", w, cx);
                            });
                            for key in ["ctrl-b", "ctrl-c", "escape"] {
                                w.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
                            }
                        }
                        workspace.update(cx, |app, cx| app.verify_terminal(phase, w, cx));
                    })
                    .unwrap();
                }
                println!("PASS: terminal, focus, workspace, staging, quote, cleanup");
                cx.update(|_, cx| cx.quit()).unwrap();
                return;
            }
            if std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("quote") {
                assert_eq!(scene, "S6");
                verify_quote(cx, &view).await;
                cx.update(|_, cx| cx.quit()).unwrap();
                return;
            }
            verify_workspace(cx, &view).await;
            return;
        }
        assert_eq!(scene, "S6");
        for stage in 0..=6 {
            executor.timer(Duration::from_millis(150)).await;
            // A timer is not a display tick. In particular the jump redraw
            // precedes the drag event: the gap copy handles are only registered
            // on a subsequent prepaint. Project before sampling, as in verify_quote.
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            })
            .unwrap();
            cx.update(|window, cx| verify_selection(stage, &view, window, cx))
                .unwrap();
        }
        return;
    }
    let mut last = 0.;
    let mut direction = -1.;
    let mut dist = 0f32;
    let mut previous = 0f32;
    let mut visible = HashMap::<usize, f32>::new();
    let mut started = 0.;
    let mut step = 0;
    let mut snapshots = None;
    let mut first = 0.;
    let mut stream = 0;
    let mut hidden = 0.;
    let mut inactive = 0.;
    let mut last_switch = 0;
    let soak = std::env::var_os("TUKA_BENCH_SOAK").is_some();
    let manual = std::env::var_os("TUKA_BENCH_MANUAL").is_some();
    let mut cache_mib = Vec::new();
    let mut standby = soak.then(|| fixture("S8"));
    if let Some(vm) = &mut standby {
        vm.session_id = "second".into();
    }
    let probe = std::env::var_os("TUKA_BENCH_IDLE_PROBE").is_some();
    let mut stopped = None;
    let clock = Instant::now();
    loop {
        let t = clock.elapsed().as_secs_f64();
        let phase = if soak {
            if t < 10. {
                t
            } else if t < 610. {
                10. + (t - 10.) / 15.
            } else {
                50. + t - 610.
            }
        } else {
            t / scale
        };
        // Exclude time spent sleeping through the idle phase.
        let dt = if phase >= 10. && snapshots.is_none() {
            1. / 120.
        } else {
            t - last
        };
        last = t;
        let done = cx.update(|window, cx| {
            let (offset, max) = if let Some(state) = view.read(cx).list(cx) {
                (
                    -f32::from(state.scroll_px_offset_for_scrollbar().y),
                    f32::from(state.max_offset_for_scrollbar().y),
                )
            } else {
                (
                    -f32::from(scroll.offset().y),
                    f32::from(scroll.max_offset().y),
                )
            };
            if first == 0.
                && let Some(paint) = TIMES.with_borrow(|v| v.first().copied())
            {
                first = (paint - start).as_secs_f64() * 1000.;
            }
            if snapshots.is_some() {
                if !window.is_visible() {
                    hidden += dt;
                }
                if !window.is_window_active() {
                    inactive += dt;
                }
            }
            if phase >= 10. && phase < 50. && snapshots.is_none() {
                snapshots = Some((
                    window.frame_duration_snapshot(),
                    window.input_latency_snapshot(),
                ));
                started = t;
                TIMES.with_borrow_mut(|v| v.clear());
                ROWS.set(0);
                BLOCKS.set(0);
                INVALIDATED.set(0);
                PLAN_BUILDS.set(0);
                PLANNED_ROWS.set(0);
                TIMELINE_RENDERS.set(0);
                println!("START {}", t);
            }
            let mut delta = (offset - previous).abs();
            // Use a common measured row, excluding shifts in estimated height above it.
            if let Some(state) = view.read(cx).list(cx) {
                let mut current = HashMap::new();
                for i in state.logical_scroll_top().item_ix..state.item_count() {
                    let Some(bounds) = state.bounds_for_item(i) else {
                        break;
                    };
                    let y = f32::from(bounds.top());
                    if let Some(old) = visible.get(&i) {
                        delta = (old - y).abs();
                    }
                    current.insert(i, y);
                    if bounds.top() > state.viewport_bounds().bottom() {
                        break;
                    }
                }
                visible = current;
            }
            if snapshots.is_some() {
                dist += delta;
            }
            previous = offset;
            if phase >= 50.
                && let Some((old, input)) = snapshots.take()
            {
                let mut h = window.frame_duration_snapshot();
                let mut latency = window.input_latency_snapshot().latency_histogram;
                latency.subtract(&input.latency_histogram).unwrap();
                h.draw_duration_histogram
                    .subtract(&old.draw_duration_histogram)
                    .unwrap();
                h.present_interval_histogram
                    .subtract(&old.present_interval_histogram)
                    .unwrap();
                let draw = h.draw_duration_histogram;
                let ms = |q| draw.value_at_quantile(q) as f64 / 1e6;
                let over = |ns| draw.count_between(ns, u64::MAX) as f64 / draw.len().max(1) as f64;
                let mut intervals = TIMES.with_borrow(|v| {
                    v.windows(2)
                        .map(|w| (w[1] - w[0]).as_secs_f64() * 1000.)
                        .collect::<Vec<_>>()
                });
                intervals.sort_by(f64::total_cmp);
                let bins = draw
                    .iter_recorded()
                    .map(|v| (v.value_iterated_to(), v.count_since_last_iteration()))
                    .collect::<Vec<_>>();
                let result = json!({
                    "cache_samples":cache_mib,
                    "turns":turns,"hidden_s":hidden,"inactive_s":inactive,
                    "ax":window.is_a11y_active(),"max_paint_gap":intervals.last(),
                    "duration":t-started,"bins":bins,
                    "paint_interval95":intervals.get(intervals.len()*95/100),
                    "first_ms":first,"distance":dist,"max":max,"frames":draw.len(),
                    "draw50":ms(0.5),"draw95":ms(0.95),"draw99":ms(0.99),
                    "over8":over(8333334),"over16":over(16666667),"over33":over(33333334),
                    "interval95":(!h.present_interval_histogram.is_empty()).then(||h.present_interval_histogram.value_at_quantile(0.95) as f64/1e6),
                    "latency95":(!latency.is_empty()).then(||latency.value_at_quantile(0.95) as f64/1e6),
                    "rows":ROWS.get(),"blocks":BLOCKS.get(),"invalidated":INVALIDATED.get(),
                    "plan_builds":PLAN_BUILDS.get(),"planned_rows":PLANNED_ROWS.get(),
                    "timeline_renders":TIMELINE_RENDERS.get(),
                    "size":format!("{:?}",window.viewport_size())
                });
                println!("RESULT {result}");
                if probe {
                    stopped = Some(Instant::now());
                    IDLE_ROWS.set(Some(Vec::new()));
                    TIMES.with_borrow_mut(|v| v.clear());
                    ROWS.set(0);
                }
            }
            if let Some(stop) = stopped {
                if stop.elapsed() < Duration::from_secs(15) {
                    return false;
                }
                let paints = TIMES.with_borrow(|times| times.iter().map(|p| p.duration_since(stop).as_secs_f64()).collect::<Vec<_>>());
                let focused = view.read(cx).workspace.as_ref().map(|app| app.read(cx).replay_composer_focused(window, cx));
                println!("IDLE {}", json!({"paints":paints,"cumulative_rows":IDLE_ROWS.take(),"rows":ROWS.get(),"focused":focused,
                    "foreground":window.is_visible() && window.is_window_active()}));
                cx.quit();
                return true;
            }
            if phase >= 55. {
                cx.quit();
                return true;
            }
            if (5.0..10.0).contains(&phase) || phase >= 50. {
                return false;
            }
            if let Some(vm) = &mut standby
                && t as usize / 10 != last_switch
            {
                last_switch = t as usize / 10;
                if let Some(app) = &view.read(cx).workspace {
                    let bytes = app.read(cx).replay_image_bytes(cx);
                    cache_mib.push((last_switch, bytes as f64 / 1048576., crate::ui::image_cache::REPLAY_LOADS.get()));
                }
                view.update(cx, |v, cx| {
                    v.change(cx, |current| std::mem::swap(current, vm));
                    v.scroll.scroll_to_bottom();
                });
                visible.clear();
            }
            if scene == "S9" && phase >= 10. && t * 5. > stream as f64 {
                stream = (t * 5.).ceil() as usize;
                view.update(cx, |v, cx| {
                    let event = json!({
                        "id":format!("delta{stream}"),"author":"assistant","responseId":"stream",
                        "partial":true,"parts":[{"type":"text","text":"流式追加内容。\n\n"}]
                    });
                    v.change(cx, |vm| { vm.apply_event(&serde_json::from_value(event).unwrap()); });
                });
            }
            if manual {
                return false;
            }
            if offset < 0.5 {
                direction = -1.;
            } else if offset >= max - 0.5 {
                direction = 1.;
            }
            if phase >= 40. && t as usize != step {
                step = t as usize;
                direction *= -1.;
            }
            let speed = match phase as u32 {
                10..20 => 300.,
                30..40 => 4000.,
                _ => 1500.,
            };
            window.on_next_frame(|_, _| {});
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: point(px(490.), px(400.)),
                    delta: ScrollDelta::Pixels(point(px(0.), px((direction * speed * dt) as f32))),
                    ..Default::default()
                }),
                cx,
            );
            false
        });
        if done.unwrap_or(true) {
            break;
        }
        let wait = ((clock.elapsed().as_secs_f64() * 120.).ceil() / 120.
            - clock.elapsed().as_secs_f64())
        .max(0.0001);
        let sleep = if let Some(stop) = stopped {
            (15.0 - stop.elapsed().as_secs_f64()).max(0.)
        } else if (5.0..10.0).contains(&phase) {
            (10. - phase) * if soak { 1. } else { scale }
        } else if phase >= 50. {
            (55. - phase) * if soak { 1. } else { scale }
        } else {
            wait
        };
        executor.timer(Duration::from_secs_f64(sleep)).await;
    }
}
