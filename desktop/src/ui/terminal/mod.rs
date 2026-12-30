use gpui::prelude::FluentBuilder as _;
use gpui_component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::PopupMenuItem,
};
use gpui_kit_assets::IconName;
mod input;
mod paint;
use crate::terminal::ghostty::{Scroll, TermMode as Mode};
use crate::terminal::{
    Session,
    appearance::{self, Appearance},
};
use gpui::*;
use gpui_component::{ActiveTheme, WindowExt as _, menu::ContextMenuExt as _};
use std::{ops::Range, rc::Rc, sync::Arc};

pub enum Command {
    Close,
    Clear,
    SelectTab(usize),
    Quote,
    Paste(String),
    Changed,
}

pub(super) struct TerminalSettings {
    modes: [Arc<Appearance>; 2],
    fonts: [(Option<SharedString>, Option<FontFallbacks>); 2],
    pub error: Option<String>,
}
impl Global for TerminalSettings {}

impl TerminalSettings {
    pub fn apply(result: anyhow::Result<[Arc<Appearance>; 2]>, cx: &mut App) {
        let (modes, error) = match result {
            Ok(modes) => (modes, None),
            Err(err) => {
                let error = Some(format!("{err:#}"));
                if cx.has_global::<Self>() {
                    cx.global_mut::<Self>().error = error;
                    return;
                }
                (
                    [false, true].map(|dark| Arc::new(Appearance::defaults(dark))),
                    error,
                )
            }
        };
        let installed = super::theme::installed_font_names(cx);
        let fonts = modes
            .each_ref()
            .map(|style| terminal_fonts(&style.families, installed));
        cx.set_global(Self {
            modes,
            fonts,
            error,
        });
    }

    pub fn current(cx: &App) -> Arc<Appearance> {
        cx.global::<Self>().modes[cx.theme().mode.is_dark() as usize].clone()
    }
}

pub(crate) fn init_terminal_settings(cx: &mut App) {
    TerminalSettings::apply(appearance::load(&appearance::path()), cx);
}

fn terminal_fonts(
    families: &[String],
    installed: &[String],
) -> (Option<SharedString>, Option<FontFallbacks>) {
    const CANDIDATES: &[&str] = &[
        "Symbols Nerd Font Mono",
        "Symbols Nerd Font",
        "MesloLGS NF",
        "JetBrainsMono Nerd Font Mono",
        "JetBrainsMono Nerd Font",
        "Hack Nerd Font Mono",
        "Hack Nerd Font",
        "FiraCode Nerd Font Mono",
        "FiraCode Nerd Font",
        "CaskaydiaCove Nerd Font Mono",
        "CaskaydiaCove Nerd Font",
        "Cascadia Mono NF",
        "Cascadia Code NF",
        "Iosevka Nerd Font Mono",
        "SFMono Nerd Font",
    ];

    let mut configured = families
        .iter()
        .filter_map(|name| installed.iter().find(|f| f.eq_ignore_ascii_case(name)));
    let primary = configured.next().cloned().map(SharedString::from);
    let mut found: Vec<_> = configured.cloned().collect();
    let preferred = CANDIDATES
        .iter()
        .filter_map(|name| installed.iter().find(|f| f.eq_ignore_ascii_case(name)));
    // Also discover patched families outside the preferred list (e.g. 3270).
    // Single-cell glyphs fit the terminal grid better than proportional ones.
    let discovered = [" Nerd Font Mono", " Nerd Font", " Nerd Font Propo"]
        .into_iter()
        .flat_map(|suffix| installed.iter().filter(move |f| f.ends_with(suffix)));
    for family in preferred.chain(discovered) {
        if primary.as_deref() != Some(family.as_str()) && !found.contains(family) {
            found.push(family.clone());
        }
    }
    (
        primary,
        (!found.is_empty()).then(|| FontFallbacks::from_fonts(found)),
    )
}
type Dispatch = Rc<dyn Fn(Command, &mut Window, &mut App)>;

// drop_image evicts across windows. Count visible views, not placements or
// strong references (which also include the emulator and GPUI's last scene).
#[derive(Default)]
struct VisibleImages(std::collections::HashMap<*const RenderImage, usize>);
impl Global for VisibleImages {}
impl VisibleImages {
    fn add(&mut self, image: &Arc<RenderImage>) {
        *self.0.entry(Arc::as_ptr(image)).or_default() += 1;
    }
    fn remove(&mut self, image: &Arc<RenderImage>) -> bool {
        let key = Arc::as_ptr(image);
        let Some(count) = self.0.get_mut(&key) else {
            return false;
        };
        *count -= 1;
        if *count != 0 {
            return false;
        }
        self.0.remove(&key);
        true
    }
}
pub struct View {
    pub session: Arc<Session>,
    pub focus: FocusHandle,
    dispatch: Dispatch,
    bounds: Bounds<Pixels>,
    cell: Size<Pixels>,
    cursor: Bounds<Pixels>,
    marked: String,
    selection: Range<usize>,
    drag: bool,
    pressed: std::collections::HashSet<String>,
    remainder: f32,
    pub watch: Option<Task<()>>,
    valid: Rc<dyn Fn(&App) -> bool>,
    frame: Option<Rc<paint::Frame>>,
    frame_ack: Option<tokio::sync::oneshot::Sender<()>>,
    retrying_snapshot: bool,
}
impl View {
    #[cfg(all(target_os = "macos", feature = "timeline-bench"))]
    pub(crate) fn lab_cell(&self, col: f32, row: f32) -> Point<Pixels> {
        self.bounds.origin + point(self.cell.width * col, self.cell.height * row)
    }
    pub fn new(
        session: Arc<Session>,
        dispatch: Dispatch,
        valid: Rc<dyn Fn(&App) -> bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        cx.on_focus(&focus, window, |view, _, _| {
            if view
                .session
                .mode()
                .is_ok_and(|(m, _)| m.contains(Mode::FOCUS))
            {
                view.session.finish_output(b"\x1b[I".to_vec())
            }
        })
        .detach();
        cx.on_blur(&focus, window, |view, _, _| {
            view.pressed.clear();
            if view
                .session
                .mode()
                .is_ok_and(|(m, _)| m.contains(Mode::FOCUS))
            {
                view.session.finish_output(b"\x1b[O".to_vec())
            }
        })
        .detach();
        session.attach_view();
        if !cx.has_global::<VisibleImages>() {
            cx.set_global(VisibleImages::default());
        }
        let rx = session.subscribe();
        cx.on_release(|view, cx| {
            // Even a brief visit between two sweeps restarts the background timeout.
            view.session.mark_activity();
            if view.session.detach_view() {
                let session = view.session.clone();
                cx.background_executor()
                    .spawn(async move {
                        session.release_hidden_viewport();
                    })
                    .detach();
            }
            if let Some(frame) = view.frame.take() {
                let images: Vec<_> = frame.images().cloned().collect();
                if !images.is_empty() {
                    // Run after GPUI has returned the borrowed window to App.windows.
                    cx.spawn(async move |cx| {
                        cx.update(|cx| {
                            for image in images {
                                if cx.global_mut::<VisibleImages>().remove(&image) {
                                    cx.drop_image(image, None);
                                }
                            }
                        })
                    })
                    .detach();
                }
            }
        })
        .detach();
        let mut status = session.status();
        let mut selection = session.has_selection();
        let watch = cx.spawn_in(window, async move |view, cx| {
            while rx.recv().await.is_ok() {
                // One request in flight per view. The capacity-one subscription
                // keeps the final wake even if the producer stops between frames.
                let (tx, painted) = tokio::sync::oneshot::channel();
                if view
                    .update_in(cx, |this, window, cx| {
                        this.frame_ack = Some(tx);
                        let current = this.session.status();
                        let selected = this.session.has_selection();
                        if current != status || selection != selected {
                            selection = selected;
                            status = current;
                            let dispatch = this.dispatch.clone();
                            window.defer(cx, move |w, cx| dispatch(Command::Changed, w, cx));
                        }
                        cx.notify()
                    })
                    .is_err()
                {
                    break;
                }
                if painted.await.is_err() {
                    break;
                }
            }
        });
        Self {
            session,
            focus,
            dispatch,
            bounds: Bounds::default(),
            cell: size(px(8.), px(16.)),
            cursor: Bounds::default(),
            marked: String::new(),
            selection: 0..0,
            drag: false,
            pressed: Default::default(),
            remainder: 0.,
            watch: Some(watch),
            valid,
            frame: None,
            frame_ack: None,
            retrying_snapshot: false,
        }
    }
    #[cfg(feature = "timeline-bench")]
    pub(crate) fn frame_contains(&self, marker: &str) -> bool {
        let mut label = String::new();
        if let Some(frame) = &self.frame {
            frame.append_label(&mut label);
        }
        label.contains(marker)
    }
    pub fn composing(&self) -> bool {
        !self.marked.is_empty()
    }
    fn copy(&self, cx: &mut App) {
        if let Some(s) = self.session.selection().filter(|s| !s.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(s))
        }
    }
    fn mouse(
        &mut self,
        p: Point<Pixels>,
        shift: bool,
        code: u8,
        click_count: usize,
        cx: &mut Context<Self>,
    ) {
        if !(self.valid)(cx) {
            return;
        }
        let mut lock = self.session.grid.lock().unwrap();
        let Some(e) = lock.as_mut() else { return };
        let m = e.term.mode();
        let col =
            ((p.x - self.bounds.left()) / self.cell.width).clamp(0., e.size.cols as f32 - 0.01);
        let row = ((p.y - self.bounds.top()) / self.cell.height).clamp(0., e.size.rows as f32 - 1.);
        if !shift && m.intersects(Mode::MOUSE_MODE) {
            let bytes = e.term.mouse(col, row, code);
            drop(lock);
            if !bytes.is_empty() {
                self.session.input(bytes)
            }
            return;
        }
        if code == 35 {
            return;
        }
        if code >= 64 {
            let delta = if code == 64 { 1 } else { -1 };
            if m.contains(Mode::ALT_SCREEN) {
                drop(lock);
                self.session
                    .input(input::arrow(if delta > 0 { 'A' } else { 'B' }, m, 1))
            } else {
                e.term.scroll_display(Scroll::Delta(delta));
                cx.notify()
            }
            return;
        }
        if code == 32 && (p.y < self.bounds.top() || p.y > self.bounds.bottom()) {
            e.term
                .scroll_display(Scroll::Delta(if p.y < self.bounds.top() { 1 } else { -1 }))
        }
        e.term
            .mouse_selection(col, row as usize, code == 0, click_count);
        cx.notify()
    }
}
impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "timeline-bench")]
        super::chat_view::bench::TERMINAL_RENDERS.with(|n| n.set(n.get() + 1));
        let entity = cx.entity();
        let focus = self.focus.clone();
        let dispatch = self.dispatch.clone();
        let session = self.session.clone();
        let is_dark = cx.theme().mode.is_dark();
        if !cx.has_global::<TerminalSettings>() {
            // Isolated UI fixtures have no MainWindowHost or user configuration.
            TerminalSettings::apply(
                Ok([false, true].map(|d| Arc::new(Appearance::defaults(d)))),
                cx,
            );
        }
        let style = TerminalSettings::current(cx);
        if let Ok(mut g) = session.grid.try_lock() {
            if g.is_none() {
                session.queue_appearance(&style);
            }
            if let Some(e) = g.as_mut()
                && !e.awaiting_captions()
            {
                session.apply_pending_appearance(e);
                e.set_appearance(&style);
                let next = paint::Frame::capture(e, self.frame.as_deref());
                drop(g);
                if let Some(next) = next {
                    self.retrying_snapshot = false;
                    for image in next.images() {
                        cx.global_mut::<VisibleImages>().add(image);
                    }
                    if let Some(old) = &self.frame {
                        for image in old.images() {
                            if cx.global_mut::<VisibleImages>().remove(image) {
                                cx.drop_image(image.clone(), Some(window));
                            }
                        }
                    }
                    self.frame = Some(Rc::new(next));
                } else if !self.retrying_snapshot {
                    // Retry once in full. A persistent SDK failure must not animate.
                    self.retrying_snapshot = true;
                    window.request_animation_frame();
                }
            }
        } else {
            window.request_animation_frame()
        }
        if let Some(tx) = self.frame_ack.take() {
            let _ = tx.send(());
        }
        let frame = self.frame.clone();
        let scrolled = frame.as_ref().is_some_and(|f| f.offset() > 0);
        let has_selection = session.has_selection();
        let mut label = if session.is_remote() {
            format!("远程终端 · {}", session.instance_label())
        } else {
            "本机终端".to_string()
        };
        if window.is_a11y_active()
            && let Some(frame) = &frame
        {
            frame.append_label(&mut label);
        }
        let (family, fallbacks) = &cx.global::<TerminalSettings>().fonts[is_dark as usize];
        let mut font = font(
            family
                .as_ref()
                .unwrap_or(&cx.theme().mono_font_family)
                .clone(),
        );
        font.features = FontFeatures::disable_ligatures();
        font.fallbacks = fallbacks.clone();
        let fs = style.size.map(px).unwrap_or(cx.theme().mono_font_size);
        let ui_fg = cx.theme().foreground;
        let fg = style.foreground.map_or(ui_fg, |v| rgb(v).into());
        let bg = style
            .background
            .map_or(cx.theme().background, |v| rgb(v).into());
        let border = cx.theme().border;
        let popover = cx.theme().popover;
        let muted_fg = cx.theme().muted_foreground;
        let warning = cx.theme().warning;
        let advance = window
            .text_system()
            .advance(window.text_system().resolve_font(&font), fs, 'M')
            .map(|a| a.width)
            .unwrap_or(fs * 0.62);
        let scale = window.scale_factor();
        let cell = size(advance, px((f32::from(fs) * 1.4 * scale).ceil() / scale));
        let ime = self.marked.clone();
        let weak = cx.weak_entity();
        let menu_view = weak.clone();
        let scroll_session = session.clone();
        let scroll_focus = focus.clone();
        let notice_session = session.clone();
        div()
            .id("terminal-grid")
            .accessibility_id("tuka.terminal.grid")
            .aria_label(label)
            .role(Role::Terminal)
            .key_context("Terminal")
            .track_focus(&focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(bg)
            .cursor_text()
            .on_key_down(cx.listener(Self::key))
            .on_key_up(cx.listener(Self::key_up))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, w, cx| {
                    this.focus.focus(w, cx);
                    this.drag = true;
                    this.mouse(e.position, e.modifiers.shift, 0, e.click_count, cx);
                    cx.stop_propagation()
                }),
            )
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                cx.stop_propagation();
                this.remainder += e.delta.pixel_delta(this.cell.height * 3.).y / this.cell.height;
                let lines = this.remainder.trunc() as i32;
                this.remainder -= lines as f32;
                for _ in 0..lines.unsigned_abs().min(64) {
                    this.mouse(
                        e.position,
                        e.modifiers.shift,
                        if lines > 0 { 64 } else { 65 },
                        1,
                        cx,
                    )
                }
            }))
            .child(
                canvas(
                    move |b, w, cx| {
                        let _ = weak.update(cx, |v, _| {
                            v.bounds = b;
                            v.cell = cell;
                        });
                        if w.is_visible()
                            && b.size.width >= cell.width * 2.
                            && b.size.height >= cell.height
                        {
                            session.resize(crate::terminal::Size {
                                cols: (b.size.width / cell.width).clamp(2., 400.) as u16,
                                rows: (b.size.height / cell.height).clamp(1., 200.) as u16,
                                width: (f32::from(cell.width) * scale).round().clamp(1., 128.)
                                    as u16,
                                height: (f32::from(cell.height) * scale).round().clamp(1., 128.)
                                    as u16,
                            })
                        }
                    },
                    move |b, _, w, cx| {
                        let drag = entity.downgrade();
                        w.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                            if phase.capture() {
                                let _ = drag.update(cx, |v, cx| {
                                    if !v.drag
                                        && v.bounds.contains(&e.position)
                                        && v.session
                                            .mode()
                                            .is_ok_and(|(m, _)| m.contains(Mode::MOUSE_MOTION))
                                    {
                                        v.mouse(e.position, e.modifiers.shift, 35, 1, cx)
                                    } else if v.drag {
                                        if e.pressed_button == Some(MouseButton::Left) {
                                            v.mouse(e.position, e.modifiers.shift, 32, 1, cx)
                                        } else {
                                            v.drag = false
                                        }
                                    }
                                });
                            }
                        });
                        let up = entity.downgrade();
                        w.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                            if phase.capture() && e.button == MouseButton::Left {
                                let _ = up.update(cx, |v, cx| {
                                    if v.drag {
                                        v.drag = false;
                                        v.mouse(e.position, e.modifiers.shift, 3, 1, cx);
                                        let dispatch = v.dispatch.clone();
                                        window.defer(cx, move |w, cx| {
                                            dispatch(Command::Changed, w, cx)
                                        });
                                        cx.stop_propagation()
                                    }
                                });
                            }
                        });
                        if let Some(frame) = frame {
                            #[cfg(feature = "timeline-bench")]
                            let started = std::time::Instant::now();
                            let cursor = frame.paint(
                                b,
                                cell,
                                font,
                                fs,
                                fg,
                                bg,
                                &style,
                                &ime,
                                focus.is_focused(w),
                                w,
                                cx,
                            );
                            #[cfg(feature = "timeline-bench")]
                            super::chat_view::bench::TERMINAL_PAINT_NS.with(|samples| {
                                if let Some(samples) = samples.borrow_mut().as_mut() {
                                    samples.push(started.elapsed().as_nanos());
                                }
                            });
                            #[cfg(all(target_os = "macos", feature = "timeline-bench"))]
                            crate::terminal_lab::painted(|text| frame.append_label(text));
                            entity.update(cx, |v, _| v.cursor = cursor)
                        }
                        w.handle_input(&focus, ElementInputHandler::new(b, entity), cx);
                    },
                )
                .size_full(),
            )
            .when(scrolled, |el| {
                el.child(
                    div().absolute().bottom_2().right_3().child(
                        Button::new("terminal-scroll-bottom")
                            .accessibility_id("tuka.terminal.scroll-bottom")
                            .tooltip("回到底部 (Shift+End)")
                            .outline()
                            .xsmall()
                            .icon(Icon::new(IconName::ArrowDown).xsmall())
                            .label("回到底部")
                            .on_click(move |_, w, cx| {
                                scroll_session.scroll_display(Scroll::Bottom);
                                scroll_focus.focus(w, cx);
                                cx.stop_propagation();
                            }),
                    ),
                )
            })
            .when_some(self.session.notice(), |el, n| {
                el.child(
                    h_flex()
                        .absolute()
                        .top_1()
                        .right_2()
                        .items_center()
                        .gap_1p5()
                        .px_2p5()
                        .py_1()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(border)
                        .bg(popover)
                        .shadow_sm()
                        .text_xs()
                        .text_color(ui_fg)
                        .child(
                            Icon::new(IconName::CircleAlert)
                                .xsmall()
                                .text_color(warning),
                        )
                        .child(n)
                        .child(
                            Button::new("terminal-notice-dismiss")
                                .accessibility_label("关闭提示")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::X).xsmall().text_color(muted_fg))
                                .on_click(move |_, _, cx| {
                                    notice_session.clear_notice();
                                    cx.stop_propagation();
                                }),
                        ),
                )
            })
            .context_menu(move |m, _, _| {
                let dispatch_paste = dispatch.clone();
                let dispatch_quote = dispatch.clone();
                let dispatch_clear = dispatch.clone();
                let dispatch_sel = dispatch.clone();
                let view_copy = menu_view.clone();
                let view_sel = menu_view.clone();
                m.item(
                    PopupMenuItem::new("复制")
                        .disabled(!has_selection)
                        .on_click(move |_, _, cx| {
                            let _ = view_copy.update(cx, |v, cx| v.copy(cx));
                        }),
                )
                .item(PopupMenuItem::new("粘贴").on_click(move |_, w, cx| {
                    if let Some(s) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        dispatch_paste(Command::Paste(s), w, cx);
                    }
                }))
                .item(
                    PopupMenuItem::new("引用到对话")
                        .disabled(!has_selection)
                        .on_click(move |_, w, cx| dispatch_quote(Command::Quote, w, cx)),
                )
                .separator()
                .item(PopupMenuItem::new("全选").on_click(move |_, w, cx| {
                    let _ = view_sel.update(cx, |v, cx| {
                        v.session.select_all();
                        cx.notify();
                    });
                    dispatch_sel(Command::Changed, w, cx);
                }))
                .item(
                    PopupMenuItem::new("清屏")
                        .on_click(move |_, w, cx| dispatch_clear(Command::Clear, w, cx)),
                )
            })
    }
}

#[derive(Clone)]
pub enum Stage {
    Tool(String, String, SharedString),
    Code(String, usize, u64, String, SharedString),
}
pub type StageCallback = super::WindowCallback<Stage>;
#[derive(Clone, Copy)]
pub struct Reply<'a> {
    cb: &'a StageCallback,
    turn: &'a str,
    segment: usize,
    revision: u64,
}
impl<'a> Reply<'a> {
    pub fn new(
        t: &'a crate::state::session_vm::DisplayTurn,
        segment: usize,
        callbacks: &'a super::chat_view::ChatTimelineCallbacks,
    ) -> Option<Self> {
        if t.partial {
            return None;
        }
        Some(Self {
            cb: callbacks.on_stage_terminal.as_ref()?,
            turn: &t.key,
            segment,
            revision: t.activity_revision,
        })
    }
    pub fn payload(
        self,
        lang: &str,
        code: &crate::markdown::incremental::CodeText,
    ) -> (StageCallback, Stage) {
        (
            self.cb.clone(),
            Stage::Code(
                self.turn.into(),
                self.segment,
                self.revision,
                lang.into(),
                code.shared(),
            ),
        )
    }
}
#[cfg(feature = "timeline-bench")]
thread_local! {
    pub(crate) static STAGE_POSITION: std::cell::Cell<Option<Point<Pixels>>> = const {std::cell::Cell::new(None)};
    pub(crate) static STAGE_TOOL: std::cell::Cell<bool> = const {std::cell::Cell::new(false)};
}

pub fn stage_button(key: &str, cb: StageCallback, stage: Stage) -> impl IntoElement {
    let id = format!("tuka.terminal.stage.{key}");
    #[cfg(feature = "timeline-bench")]
    let tool = matches!(stage, Stage::Tool(..));
    let button = Button::new(super::a11y::named_id(id.clone()))
        .accessibility_id(id)
        .accessibility_label("发送到终端")
        .tooltip("发送到终端 · 仅预览，不执行")
        .ghost()
        .xsmall()
        .icon(Icon::new(IconName::Terminal).xsmall())
        .label("发送到终端")
        .on_click(move |_, w, cx| {
            cx.stop_propagation();
            cb(stage.clone(), w, cx)
        });
    #[cfg(feature = "timeline-bench")]
    if matches!(
        std::env::var("TUKA_BENCH_VERIFY").as_deref(),
        Ok("terminal" | "pty-input")
    ) {
        return div()
            .child(button)
            .on_children_prepainted(move |bounds, _, _| {
                if tool == STAGE_TOOL.get() {
                    STAGE_POSITION.set(bounds.first().map(|b| b.center()));
                }
            })
            .into_any_element();
    }
    button.into_any_element()
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn terminal_font_priorities_and_symbol_fallbacks() {
    let installed = ["Menlo", "SF Mono", "Symbols Nerd Font Mono"].map(String::from);
    let families = ["Missing", "sf mono", "Menlo"].map(String::from);
    let (main, fallbacks) = terminal_fonts(&families, &installed);
    assert_eq!(main.as_deref(), Some("SF Mono"));
    assert_eq!(
        fallbacks.unwrap().fallback_list(),
        ["Menlo", "Symbols Nerd Font Mono"]
    );
    assert!(terminal_fonts(&families, &[]).0.is_none());
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn discovers_nerd_font_families_without_replacing_the_grid_font() {
    let installed = [
        "3270 Nerd Font Propo",
        "3270 Nerd Font",
        "3270 Nerd Font Mono",
        "3270 Nerd Font Mono",
        "Menlo",
    ]
    .map(String::from);
    let (main, fallbacks) = terminal_fonts(&[], &installed);
    assert!(main.is_none());
    assert_eq!(
        fallbacks.unwrap().fallback_list(),
        [
            "3270 Nerd Font Mono",
            "3270 Nerd Font",
            "3270 Nerd Font Propo"
        ]
    );
    let (main, fallbacks) = terminal_fonts(&installed[2..3], &installed);
    assert_eq!(main.as_deref(), Some("3270 Nerd Font Mono"));
    assert_eq!(
        fallbacks.unwrap().fallback_list(),
        ["3270 Nerd Font", "3270 Nerd Font Propo"]
    );
}
