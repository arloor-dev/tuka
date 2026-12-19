use super::*;
use crate::{
    MainWindowHost,
    terminal::{self, Group, Manager, Session, Status},
    ui::terminal::{Command, View},
};
use gpui::{Bounds, MouseMoveEvent, MouseUpEvent, Pixels, PromptLevel, canvas};
use std::cell::{Cell, RefCell};

#[cfg(all(target_os = "macos", feature = "timeline-bench"))]
mod lab;

type Source = (String, String, u64, u64);
type Key = (Group, String, String);
pub(super) struct Route {
    source: Source,
    group: Group,
    dirs: Vec<(String, PathBuf)>,
}
#[derive(Clone)]
pub(super) struct Draft {
    source: String,
    text: String,
    target: Option<u64>,
}
pub(super) type Drafts = HashMap<Key, Draft>;
#[derive(Default)]
pub(super) struct Panel {
    pub(super) view: Option<Entity<View>>,
    pub(super) route: Option<Route>,
    drafts: HashMap<Key, (Draft, Entity<TextareaState>)>,
    area: Rc<Cell<Bounds<Pixels>>>,
    dragging: bool,
    ratio: Option<f32>,
    focus: Option<u64>,
    manage: bool,
    submitting: std::collections::HashSet<gpui::EntityId>,
    #[cfg(feature = "timeline-bench")]
    replay: bool,
}
impl Panel {
    pub(super) fn detach(&mut self, cx: &mut Context<TukaApp>) {
        if let Some(v) = self.view.take() {
            v.update(cx, |v, _| {
                v.watch.take();
            });
        }
    }
    pub(super) fn park(&self, cx: &App) -> Drafts {
        self.drafts
            .iter()
            .map(|(k, (d, e))| {
                let mut d = d.clone();
                d.text = e.read(cx).value().to_string();
                (k.clone(), d)
            })
            .collect()
    }
    pub(super) fn restore(&mut self, drafts: Drafts, w: &mut Window, cx: &mut Context<TukaApp>) {
        for (k, d) in drafts {
            self.insert(k, d, w, cx)
        }
    }
    fn insert(&mut self, k: Key, mut d: Draft, w: &mut Window, cx: &mut Context<TukaApp>) {
        let input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(1, 3)
                .submit_on_enter(false)
        });
        input.update(cx, |s, cx| s.set_value(std::mem::take(&mut d.text), w, cx));
        self.drafts.insert(k, (d, input));
    }
}
fn button(id: &str, title: &str) -> Button {
    let id = format!("tuka.terminal.{id}");
    Button::new(named_id(id.clone()))
        .accessibility_id(id)
        .accessibility_label(title.to_owned())
        .tooltip(title.to_owned())
        .ghost()
        .xsmall()
        .label(title.to_owned())
}
fn icon_button(id: &str, title: &str, icon: IconName, color: gpui::Hsla) -> Button {
    let id = format!("tuka.terminal.{id}");
    Button::new(named_id(id.clone()))
        .accessibility_id(id)
        .accessibility_label(title.to_owned())
        .tooltip(title.to_owned())
        .ghost()
        .xsmall()
        .icon(Icon::new(icon).xsmall().text_color(color))
}
fn status_dot(status: Status, cx: &App) -> gpui::Hsla {
    let theme = cx.theme();
    match status {
        Status::Running => theme.success,
        Status::Starting | Status::Closing => theme.warning,
        Status::Failed => theme.danger,
        Status::Exited(_) | Status::Closed => theme.muted_foreground.opacity(0.6),
    }
}
fn tab_display_label(s: &Session) -> String {
    let title = s.title();
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return s.name();
    }
    // Keep concise display: prefer short dynamic title (e.g. "vim" or folder) without overflowing tab width
    let short: String = trimmed.chars().take(18).collect();
    if trimmed.chars().count() > 18 {
        format!("{short}…")
    } else {
        short
    }
}
fn height(h: f32, ratio: f32) -> f32 {
    (h * ratio).clamp(140., (h - 240.).max(140.)).min(h.max(0.))
}
impl TukaApp {
    pub(super) fn terminal_source(&self) -> Source {
        (
            self.selected_project.clone(),
            self.current_vm.session_id.clone(),
            self.view_epoch,
            self.context_request,
        )
    }
    fn local_terminal_available(&self) -> bool {
        #[cfg(feature = "timeline-bench")]
        if self.terminal.replay {
            return true;
        }
        self.api.is_managed_local() && cfg!(any(target_os = "macos", windows))
    }
    fn manager(cx: &App) -> Option<Rc<RefCell<Manager>>> {
        #[cfg(feature = "timeline-bench")]
        if let Some(f) = cx.try_global::<ReplayManager>() {
            return Some(f.0.clone());
        }
        cx.try_global::<MainWindowHost>()
            .map(|h| h.terminals.clone())
    }
    pub(super) fn live_terminals(cx: &App) -> bool {
        Self::manager(cx).is_some_and(|m| m.borrow().live())
    }
    pub(super) fn resolve_terminal_roots(&mut self, cx: &mut Context<Self>) {
        if !self.local_terminal_available() {
            return;
        }
        let Some(h) = cx.try_global::<MainWindowHost>() else {
            return;
        };
        let instance = if h.windows.local_id.is_empty() {
            "managed-local".to_string()
        } else {
            h.windows.local_id.clone()
        };
        let source = self.terminal_source();
        let roots = if !self.current_vm.session_id.is_empty()
            && !self.current_vm.workspace_roots.is_empty()
        {
            self.current_vm.workspace_roots.clone()
        } else {
            self.workspace_context.roots.clone()
        };
        let task = self.rt.spawn_blocking(move || {
            let mut dirs = Vec::new();
            for (i, r) in roots.into_iter().enumerate() {
                match terminal::directory(Path::new(&r)) {
                    Ok(dir) => dirs.push((r, dir)),
                    Err(_) if i == 0 => return None,
                    _ => (),
                }
            }
            // Already canonicalized; do not trim trailing spaces on a valid Unix directory.
            let key = dirs.first()?.1.to_str()?.to_owned();
            #[cfg(windows)]
            let key = key.to_lowercase();
            Some(Route {
                source,
                group: Group(instance, key),
                dirs,
            })
        });
        cx.spawn(async move |owner, cx| {
            if let Ok(Some(route)) = task.await {
                let _ = owner.update(cx, |t, cx| {
                    if t.terminal_source() == route.source && t.local_terminal_available() {
                        t.terminal.route = Some(route);
                        cx.notify()
                    }
                });
            }
        })
        .detach();
    }
    fn route(&self) -> Result<&Route, &'static str> {
        if !self.local_terminal_available() {
            return Err("仅支持应用托管的本机实例");
        }
        if self.session_loading || self.workspace_loading {
            return Err("正在加载工作区");
        }
        if self.active_page != ActivePage::Chat
            || self.search_visible
            || self.image_viewer.is_some()
            || self.diff_fullscreen
            || self.work_reader_open()
            || self.instances.visible
            || self.picker.is_some()
            || self.permission_guide_open
        {
            return Err("请先返回聊天工作台");
        }
        self.terminal
            .route
            .as_ref()
            .filter(|r| r.source == self.terminal_source())
            .ok_or("工作区目录不可用，请刷新工作区")
    }
    fn draft_key(&self, g: &Group) -> Key {
        (
            g.clone(),
            self.selected_project.clone(),
            self.current_composer_key(),
        )
    }
    pub(super) fn terminal_focused(&self, w: &Window, cx: &App) -> bool {
        self.terminal
            .view
            .as_ref()
            .is_some_and(|v| v.read(cx).focus.is_focused(w))
            || self
                .terminal
                .drafts
                .values()
                .any(|(_, e)| e.focus_handle(cx).is_focused(w))
    }
    pub(super) fn terminal_shortcut(
        &mut self,
        e: &gpui::KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let k = &e.keystroke;
        if self
            .terminal
            .view
            .as_ref()
            .is_some_and(|v| v.read(cx).composing())
            || self
                .terminal
                .drafts
                .values()
                .any(|(_, e)| e.focus_handle(cx).is_focused(w) && e.read(cx).is_composing())
        {
            return;
        }
        if w.has_active_dialog(cx) || self.active_page != ActivePage::Chat {
            return;
        }
        let toggle = if cfg!(target_os = "macos") {
            k.modifiers.platform
                && !k.modifiers.control
                && !k.modifiers.alt
                && !k.modifiers.shift
                && k.key.eq_ignore_ascii_case("j")
        } else {
            k.modifiers.control
                && !k.modifiers.platform
                && !k.modifiers.alt
                && !k.modifiers.shift
                && k.key.eq_ignore_ascii_case("j")
        };
        if toggle {
            cx.stop_propagation();
            self.show_terminal(None, false, w, cx);
            return;
        }
        // Global new-tab shortcut: Ctrl+Shift+` (on macOS GPUI, Shift+` normalizes to "~" with shift=false).
        if k.modifiers.control
            && !k.modifiers.platform
            && !k.modifiers.alt
            && matches!(k.key.as_str(), "`" | "~" | "backquote")
            && (k.modifiers.shift || k.key.as_str() == "~")
        {
            cx.stop_propagation();
            self.show_terminal(None, true, w, cx)
        }
    }
    fn terminal_panel_shortcut(
        &mut self,
        e: &gpui::KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if w.has_active_dialog(cx) || self.terminal_editor_focused(w, cx) {
            return;
        }
        let k = &e.keystroke;
        let mods = k.modifiers;
        let key = k.key.as_str();
        if mods.control && !mods.platform && !mods.alt && key == "tab" {
            self.switch_terminal_tab(if mods.shift { -1 } else { 1 }, cx);
            cx.stop_propagation();
            return;
        }
        if key == "escape" && self.terminal.manage {
            self.terminal.manage = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let is_mac = cfg!(target_os = "macos");
        let handled = if is_mac && mods.platform && !mods.control && !mods.alt {
            if mods.shift || matches!(key, "{" | "}") {
                match key {
                    "[" | "{" => {
                        self.switch_terminal_tab(-1, cx);
                        true
                    }
                    "]" | "}" => {
                        self.switch_terminal_tab(1, cx);
                        true
                    }
                    _ => false,
                }
            } else {
                match key {
                    "w" => {
                        if let Some(id) = self.active_terminal_id(cx) {
                            self.close_terminal(id, w, cx);
                        }
                        true
                    }
                    "t" => {
                        self.show_terminal(None, true, w, cx);
                        true
                    }
                    "k" => {
                        if let Some(s) = self.active_terminal_session(cx) {
                            s.clear_screen_and_history();
                        }
                        true
                    }
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" => {
                        let idx = (key.as_bytes()[0] - b'1') as usize;
                        self.select_terminal_tab(idx, cx);
                        true
                    }
                    "9" => {
                        self.select_terminal_tab(usize::MAX, cx);
                        true
                    }
                    _ => false,
                }
            }
        } else if !is_mac && mods.control && mods.shift && !mods.alt && !mods.platform {
            match key {
                "w" => {
                    if let Some(id) = self.active_terminal_id(cx) {
                        self.close_terminal(id, w, cx);
                    }
                    true
                }
                "t" => {
                    self.show_terminal(None, true, w, cx);
                    true
                }
                "k" => {
                    if let Some(s) = self.active_terminal_session(cx) {
                        s.clear_screen_and_history();
                    }
                    true
                }
                _ => false,
            }
        } else {
            false
        };
        if handled {
            cx.stop_propagation();
        }
    }
    fn terminal_editor_focused(&self, w: &Window, cx: &App) -> bool {
        self.terminal
            .drafts
            .values()
            .any(|(_, e)| e.focus_handle(cx).is_focused(w))
    }
    fn active_terminal_session(&self, cx: &App) -> Option<Arc<Session>> {
        let m = Self::manager(cx)?;
        let r = self.route().ok()?;
        let s = m.borrow().active(&r.group)?;
        Some(s)
    }
    fn active_terminal_id(&self, cx: &App) -> Option<u64> {
        self.active_terminal_session(cx).map(|s| s.id)
    }
    fn select_terminal_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(m), Ok(r)) = (Self::manager(cx), self.route()) else {
            return;
        };
        let g = r.group.clone();
        let key = self.draft_key(&g);
        let mut m = m.borrow_mut();
        let mut iter = m.tabs.iter().filter(|s| s.group == g && !s.closed());
        let id = if index == usize::MAX {
            iter.next_back().map(|s| s.id)
        } else {
            iter.nth(index).map(|s| s.id)
        };
        if let Some(id) = id {
            m.layouts.entry(g).or_default().active = Some(id);
            self.terminal.focus = Some(id);
            if let Some((d, _)) = self.terminal.drafts.get_mut(&key) {
                d.target = Some(id);
            }
            cx.notify();
        }
    }
    fn switch_terminal_tab(&mut self, delta: isize, cx: &mut Context<Self>) {
        let (Some(m), Ok(r)) = (Self::manager(cx), self.route()) else {
            return;
        };
        let g = r.group.clone();
        let key = self.draft_key(&g);
        let mut m = m.borrow_mut();
        let ids: Vec<u64> = m
            .tabs
            .iter()
            .filter(|s| s.group == g && !s.closed())
            .map(|s| s.id)
            .collect();
        if ids.len() <= 1 {
            return;
        }
        let cur = m
            .layouts
            .get(&g)
            .and_then(|l| l.active)
            .and_then(|active| ids.iter().position(|&id| id == active))
            .unwrap_or(0);
        let next = (cur as isize + delta).rem_euclid(ids.len() as isize) as usize;
        let id = ids[next];
        m.layouts.entry(g).or_default().active = Some(id);
        self.terminal.focus = Some(id);
        if let Some((d, _)) = self.terminal.drafts.get_mut(&key) {
            d.target = Some(id);
        }
        cx.notify();
    }
    pub(super) fn terminal_toggle(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let card_border = if is_dark {
            theme.border.opacity(0.95)
        } else {
            theme.border
        };
        let hover_border = if is_dark {
            theme.muted_foreground.opacity(0.42)
        } else {
            theme.border
        };
        let reason = self.route().err();
        let expanded = self.route().ok().is_some_and(|r| {
            Self::manager(cx).is_some_and(|m| {
                m.borrow()
                    .layouts
                    .get(&r.group)
                    .is_some_and(|l| l.expanded)
            })
        });
        let (total_tabs, live_tabs) = Self::manager(cx)
            .map(|m| {
                let m = m.borrow();
                let total = m.tabs.iter().filter(|s| !s.closed()).count();
                let live = m.tabs.iter().filter(|s| !s.closed() && s.status().live()).count();
                (total, live)
            })
            .unwrap_or((0, 0));
        let tooltip_text = reason.unwrap_or(match (expanded, cfg!(target_os = "macos")) {
            (true, true) => "收起本机终端 (⌘J)",
            (false, true) => "展开本机终端 (⌘J)",
            (true, false) => "收起本机终端 (Ctrl+J)",
            (false, false) => "展开本机终端 (Ctrl+J)",
        });
        let disabled = reason.is_some();
        let popover = theme.popover;
        let transparent = theme.transparent;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let success = theme.success;
        let mut toggle_btn = h_flex()
            .id("tuka-terminal-toggle")
            .accessibility_id("tuka.terminal.toggle")
            .role(Role::Button)
            .aria_label("终端")
            .aria_expanded(expanded)
            .tooltip(move |window, cx| Tooltip::new(tooltip_text).build(window, cx))
            .h(px(28.))
            .px_2p5()
            .gap_1p5()
            .items_center()
            .rounded(px(8.))
            .border_1()
            .border_color(if expanded { card_border } else { transparent })
            .bg(if expanded { popover } else { transparent })
            .text_size(typography::CHROME_LABEL)
            .font_medium()
            .text_color(if disabled {
                muted.opacity(0.5)
            } else if expanded {
                fg
            } else {
                muted
            })
            .when(!disabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| {
                        if expanded {
                            s.bg(popover).border_color(hover_border)
                        } else {
                            s.bg(popover.opacity(0.7)).border_color(card_border)
                        }
                    })
                    .on_click(cx.listener(|t, _, w, cx| t.show_terminal(None, false, w, cx)))
            })
            .child(
                Icon::new(IconName::Terminal)
                    .xsmall()
                    .text_color(if disabled {
                        muted.opacity(0.5)
                    } else if expanded {
                        fg
                    } else {
                        muted
                    }),
            )
            .child("终端")
            .when(live_tabs > 0, |d| {
                d.child(div().size(px(6.)).rounded_full().bg(success))
            });
        if expanded {
            toggle_btn = toggle_btn.shadow_xs();
        }
        let manage_open = self.terminal.manage;
        h_flex()
            .items_center()
            .gap_1()
            .child(toggle_btn)
            .when(total_tabs > 0 && self.local_terminal_available(), |el| {
                let manage_tip = format!(
                    "全部本机终端 · 运行中 {live_tabs}/{}（共 {total_tabs} 个标签）",
                    terminal::MAX_LIVE_TABS
                );
                let mut mgr_btn = h_flex()
                    .id("tuka-terminal-manage")
                    .accessibility_id("tuka.terminal.manage")
                    .role(Role::Button)
                    .aria_label("全部本机终端")
                    .aria_expanded(manage_open)
                    .tooltip(move |window, cx| Tooltip::new(manage_tip.clone()).build(window, cx))
                    .h(px(28.))
                    .px_2()
                    .gap_1()
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if manage_open { card_border } else { transparent })
                    .bg(if manage_open { popover } else { transparent })
                    .text_xs()
                    .font_medium()
                    .text_color(if manage_open { fg } else { muted })
                    .cursor_pointer()
                    .hover(move |s| {
                        if manage_open {
                            s.bg(popover).border_color(hover_border)
                        } else {
                            s.bg(popover.opacity(0.7)).border_color(card_border)
                        }
                    })
                    .on_click(cx.listener(|t, _, _, cx| {
                        t.terminal.manage = !t.terminal.manage;
                        cx.notify()
                    }))
                    .child(
                        Icon::new(IconName::Layers)
                            .xsmall()
                            .text_color(if manage_open { fg } else { muted }),
                    )
                    .child(format!("{total_tabs}"));
                if manage_open {
                    mgr_btn = mgr_btn.shadow_xs();
                }
                el.child(mgr_btn)
            })
    }
    pub(super) fn terminal_directory(
        &self,
        index: usize,
        path: String,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let valid = self
            .route()
            .is_ok_and(|r| r.dirs.iter().any(|(p, _)| p == &path));
        let source = self.terminal_source();
        let id = format!("tuka.terminal.directory.{index}");
        Button::new(named_id(id.clone()))
            .accessibility_id(id)
            .accessibility_label("在内置终端打开")
            .outline()
            .xsmall()
            .disabled(!valid)
            .tooltip(self.route().err().unwrap_or(if valid {
                "在内置终端打开"
            } else {
                "启动目录不可用"
            }))
            .icon(
                Icon::new(IconName::Terminal)
                    .xsmall()
                    .text_color(if valid {
                        theme.foreground
                    } else {
                        theme.muted_foreground.opacity(0.5)
                    }),
            )
            .label("内置")
            .on_click(cx.listener(move |t, _, w, cx| {
                if source == t.terminal_source() {
                    t.show_terminal(Some(path.clone()), true, w, cx)
                }
            }))
    }
    fn show_terminal(
        &mut self,
        path: Option<String>,
        new: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if w.has_active_dialog(cx) {
            return;
        }
        let Some(m) = Self::manager(cx) else { return };
        let r = match self.route() {
            Ok(r) => r,
            Err(e) => return self.set_banner(e, true, cx),
        };
        let g = r.group.clone();
        let key = self.draft_key(&g);
        let mut m = m.borrow_mut();
        let expanded = m.layouts.get(&g).is_some_and(|l| l.expanded);
        if expanded && !new {
            m.layouts.get_mut(&g).unwrap().expanded = false;
            self.terminal.detach(cx);
            self.terminal.focus = None;
            self.composer_input.focus_handle(cx).focus(w, cx)
        } else if new || m.active(&g).is_none() {
            if !self.api.is_managed_local() {
                return;
            }
            let Some((_, dir)) = r
                .dirs
                .iter()
                .find(|(p, _)| path.as_ref().is_none_or(|d| p == d))
            else {
                return;
            };
            match m.open(g, dir.clone()) {
                Ok(s) => {
                    self.terminal.focus = Some(s.id);
                    if let Some((d, _)) = self.terminal.drafts.get_mut(&key) {
                        d.target = Some(s.id)
                    }
                }
                Err(e) => {
                    self.terminal.manage = true;
                    self.set_banner(e, true, cx)
                }
            }
        } else {
            let l = m.layouts.get_mut(&g).unwrap();
            l.expanded = true;
            self.terminal.focus = l.active
        }
        cx.notify()
    }
    fn close_terminal(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = Self::manager(cx) else { return };
        let Some(s) = m.borrow().get(id) else { return };
        // Close exited/failed or idle shell tabs immediately without a blocking modal prompt.
        if !s.status().live() || !s.has_foreground_job() {
            m.borrow_mut().close(id);
            for (d, _) in self.terminal.drafts.values_mut() {
                if d.target == Some(id) {
                    d.target = None
                }
            }
            cx.notify();
            cx.spawn(async move |_, cx| {
                while !s.finished_closing() {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(50))
                        .await;
                }
                m.borrow_mut().reap();
            })
            .detach();
            return;
        }
        let choice = w.prompt(
            PromptLevel::Warning,
            "关闭将结束此终端及其中运行的程序",
            Some(&format!("{} · 启动目录 {}", s.name(), s.dir.display())),
            &["取消", "关闭终端"],
            cx,
        );
        cx.spawn(async move |owner, cx| {
            if choice.await == Ok(1) {
                let _ = owner.update(cx, |t, cx| {
                    m.borrow_mut().close(id);
                    for (d, _) in t.terminal.drafts.values_mut() {
                        if d.target == Some(id) {
                            d.target = None
                        }
                    }
                    cx.notify()
                });
                while !s.finished_closing() {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(50))
                        .await;
                }
                m.borrow_mut().reap();
            }
        })
        .detach()
    }
    fn terminal_command(
        &mut self,
        id: u64,
        command: Command,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(command, Command::Changed) {
            cx.notify();
            return;
        }
        let Some(m) = Self::manager(cx) else { return };
        let Ok(r) = self.route() else { return };
        if m.borrow().active(&r.group).is_none_or(|s| s.id != id) || w.has_active_dialog(cx) {
            return;
        }
        match command {
            Command::Close => self.close_terminal(id, w, cx),
            Command::NewTab => self.show_terminal(None, true, w, cx),
            Command::Clear => {
                if let Some(s) = m.borrow().get(id) {
                    s.clear_screen_and_history();
                }
            }
            Command::SelectTab(index) => self.select_terminal_tab(index, cx),
            Command::SwitchTab(delta) => self.switch_terminal_tab(delta, cx),
            Command::Quote => self.quote_terminal(id, w, cx),
            Command::Paste(s) => self.paste_terminal(id, s, false, w, cx),
            Command::Changed => (),
        }
    }
    fn attach_terminal(
        &mut self,
        s: Arc<Session>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<View> {
        let id = s.id;
        if self
            .terminal
            .view
            .as_ref()
            .is_none_or(|v| v.read(cx).session.id != id)
        {
            let owner = cx.weak_entity();
            let source = self.terminal_source();
            let weak = owner.clone();
            let expected = source.clone();
            let valid = Rc::new(move |cx: &App| {
                let Some(entity) = weak.upgrade() else {
                    return false;
                };
                let t = entity.read(cx);
                t.window_visible
                    && t.terminal_source() == expected
                    && t.route().is_ok_and(|r| {
                        Self::manager(cx).is_some_and(|m| {
                            let m = m.borrow();
                            m.layouts
                                .get(&r.group)
                                .is_some_and(|l| l.expanded && l.active == Some(id))
                        })
                    })
            });
            self.terminal.detach(cx);
            let dispatch = Rc::new(move |command, w: &mut Window, cx: &mut App| {
                let _ = owner.update(cx, |t, cx| {
                    if t.terminal_source() == source {
                        t.terminal_command(id, command, w, cx)
                    }
                });
            });
            self.terminal.view = Some(cx.new(|cx| View::new(s, dispatch, valid, w, cx)))
        }
        let view = self.terminal.view.clone().unwrap();
        if self.terminal.focus.take() == Some(id) {
            view.read(cx).focus.clone().focus(w, cx)
        }
        view
    }
    fn render_terminal_manager_popover(
        &self,
        m: &Rc<RefCell<Manager>>,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme();
        let current_group = self.route().ok().map(|r| r.group.clone());
        let mut tabs: Vec<Arc<Session>> = m
            .borrow()
            .tabs
            .iter()
            .filter(|s| !s.closed())
            .cloned()
            .collect();
        tabs.sort_by_key(|s| (s.group.1.clone(), s.id));
        let live_total = tabs.iter().filter(|s| s.status().live()).count();
        let mut body = v_flex()
            .id("terminal-manager-list")
            .max_h(px(260.))
            .overflow_y_scroll()
            .p_1p5()
            .gap_1();
        if tabs.is_empty() {
            body = body.child(
                div()
                    .px_2()
                    .py_3()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("当前没有运行中的本机终端"),
            );
        } else {
            let mut group = None;
            for s in &tabs {
                let id = s.id;
                if group.as_ref() != Some(&s.group) {
                    group = Some(s.group.clone());
                    let count = tabs.iter().filter(|t| t.group == s.group).count();
                    let is_current = current_group.as_ref() == Some(&s.group);
                    let group_path = abbreviate_home(&s.group.1);
                    body = body.child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2()
                            .pt_1p5()
                            .pb_0p5()
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Icon::new(IconName::Folder)
                                            .xsmall()
                                            .text_color(theme.muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .font_medium()
                                            .text_color(theme.muted_foreground)
                                            .child(group_path),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(4.))
                                    .bg(theme.secondary.opacity(0.6))
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(if is_current {
                                        format!("当前 · {count}")
                                    } else {
                                        format!("{count} 个标签")
                                    }),
                            ),
                    );
                }
                let is_current_group = current_group.as_ref() == Some(&s.group);
                let dot = status_dot(s.status(), cx);
                let dir_short = abbreviate_home(&s.dir.to_string_lossy());
                let row_hover = theme.secondary.opacity(0.55);
                let mut row = h_flex()
                    .id(named_id(format!("term-mgr-row:{id}")))
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .rounded(px(6.))
                    .hover(move |st| st.bg(row_hover))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(dot))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_xs()
                                                    .font_medium()
                                                    .text_color(theme.foreground)
                                                    .child(s.name()),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(s.status().label()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(dir_short),
                                    ),
                            ),
                    )
                    .child(
                        icon_button(
                            &format!("manage.close.{id}"),
                            &format!("关闭 {}", s.name()),
                            IconName::X,
                            theme.muted_foreground,
                        )
                        .on_click(cx.listener(move |t, _, w, cx| {
                            cx.stop_propagation();
                            t.close_terminal(id, w, cx);
                        })),
                    );
                if is_current_group {
                    row = row.cursor_pointer().on_click(cx.listener(move |t, _, _, cx| {
                        if let (Some(m), Ok(r)) = (Self::manager(cx), t.route()) {
                            let g = r.group.clone();
                            let key = t.draft_key(&g);
                            let mut m = m.borrow_mut();
                            if m.get(id).is_some_and(|s| !s.closed() && s.group == g) {
                                let l = m.layouts.entry(g).or_default();
                                l.expanded = true;
                                l.active = Some(id);
                                t.terminal.focus = Some(id);
                                t.terminal.manage = false;
                                if let Some((d, _)) = t.terminal.drafts.get_mut(&key) {
                                    d.target = Some(id);
                                }
                                cx.notify();
                            }
                        }
                    }));
                }
                body = body.child(row);
            }
        }
        v_flex()
            .id("terminal-manager")
            .accessibility_id("tuka.terminal.manager")
            .absolute()
            .top_2()
            .right_3()
            .w(px(390.))
            .max_w(px(440.))
            .rounded(px(10.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_lg()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.sidebar)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::Terminal)
                                    .xsmall()
                                    .text_color(theme.foreground),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(theme.foreground)
                                    .child("全部本机终端"),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(4.))
                                    .bg(theme.secondary.opacity(0.65))
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("运行中 {live_total}/{}", terminal::MAX_LIVE_TABS)),
                            ),
                    )
                    .child(
                        icon_button(
                            "manage.dismiss",
                            "收起终端列表",
                            IconName::X,
                            theme.muted_foreground,
                        )
                        .on_click(cx.listener(|t, _, _, cx| {
                            t.terminal.manage = false;
                            cx.notify()
                        })),
                    ),
            )
            .child(body)
            .into_any_element()
    }
    pub(super) fn with_terminal(
        &mut self,
        chat: gpui::AnyElement,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(m) = Self::manager(cx) else {
            return chat;
        };
        let show_manage = self.terminal.manage && self.local_terminal_available();
        let mut content = v_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden();
        let Some(g) = self.route().ok().map(|r| r.group.clone()).filter(|g| {
            self.window_visible && m.borrow().layouts.get(g).is_some_and(|l| l.expanded)
        }) else {
            self.terminal.detach(cx);
            if show_manage {
                let popover = self.render_terminal_manager_popover(&m, cx);
                return content
                    .child(div().flex_1().min_h_0().w_full().overflow_hidden().child(chat))
                    .child(popover)
                    .into_any_element();
            }
            return chat;
        };
        let area = self.terminal.area.clone();
        let max = m.borrow().layouts[&g].maximized;
        let active = m.borrow().active(&g);
        let key = self.draft_key(&g);
        let staged = self.terminal.drafts.contains_key(&key);
        let h = f32::from(area.get().size.height);
        let ratio = self
            .terminal
            .ratio
            .unwrap_or(self.preferences.terminal_height_ratio);
        let owner = cx.weak_entity();
        let measure = owner.clone();
        content = content.child(
            canvas(
                move |b, window, cx| {
                    let old = area.replace(b);
                    if old.size.height != b.size.height {
                        let measure = measure.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = measure.update(cx, |_, cx| cx.notify());
                        })
                    }
                },
                move |_, _, window, _| {
                    let mv = owner.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, p, _, cx| {
                        if p.capture() {
                            let _ = mv.update(cx, |t, cx| {
                                if t.terminal.dragging {
                                    let b = t.terminal.area.get();
                                    if b.size.height > px(0.) {
                                        t.terminal.ratio = Some(
                                            ((b.bottom() - e.position.y) / b.size.height)
                                                .clamp(0.1, 0.9),
                                        );
                                        cx.notify()
                                    }
                                }
                            });
                        }
                    });
                    window.on_mouse_event(move |e: &MouseUpEvent, p, w, cx| {
                        if p.capture() && e.button == MouseButton::Left {
                            let _ = owner.update(cx, |t, cx| {
                                if std::mem::take(&mut t.terminal.dragging) {
                                    if let Some(r) = t.terminal.ratio.take() {
                                        t.preferences.terminal_height_ratio = r;
                                        t.save_window_preferences(w, false, cx);
                                    }
                                    cx.stop_propagation()
                                }
                            });
                        }
                    });
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        );
        if !max {
            content = content.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(chat),
            )
        }
        let theme = cx.theme();
        let border = theme.border;
        let primary = theme.primary;
        let popover_bg = theme.popover;
        let sidebar_bg = theme.sidebar;
        let bg = theme.background;
        let fg = theme.foreground;
        let muted_fg = theme.muted_foreground;
        let transparent = theme.transparent;
        let dragging = self.terminal.dragging;

        let mut tabs = h_flex()
            .id("terminal-tabs")
            .items_center()
            .min_w_0()
            .overflow_x_scroll()
            .gap_1();
        let group_tabs: Vec<Arc<Session>> = m
            .borrow()
            .tabs
            .iter()
            .filter(|s| s.group == g && !s.closed())
            .cloned()
            .collect();
        for (idx, s) in group_tabs.iter().enumerate() {
            let id = s.id;
            let selected = active.as_ref().is_some_and(|a| a.id == id);
            let name = s.name();
            let display = tab_display_label(s);
            let title = s.title();
            let dot = status_dot(s.status(), cx);
            let tip = if title.is_empty() {
                format!(
                    "{name} · {} · 启动目录 {}",
                    s.status().label(),
                    abbreviate_home(&s.dir.to_string_lossy())
                )
            } else {
                format!(
                    "{name} · {title} · {} · 启动目录 {}",
                    s.status().label(),
                    abbreviate_home(&s.dir.to_string_lossy())
                )
            };
            let tab_id = format!("tuka.terminal.tab.{id}");
            let close_id = format!("tuka.terminal.close.{id}");
            let mut pill = h_flex()
                .id(named_id(format!("term-pill:{id}")))
                .flex_shrink_0()
                .items_center()
                .h(px(26.))
                .pl_2()
                .pr_0p5()
                .gap_1()
                .rounded(px(7.))
                .border_1()
                .border_color(if selected { border } else { transparent })
                .bg(if selected { popover_bg } else { transparent })
                .hover(move |st| {
                    if selected {
                        st.bg(popover_bg)
                    } else {
                        st.bg(popover_bg.opacity(0.65)).border_color(border.opacity(0.6))
                    }
                })
                .child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(dot))
                .child(
                    div()
                        .id(named_id(tab_id.clone()))
                        .accessibility_id(tab_id)
                        .role(Role::Tab)
                        .aria_label(format!("{name}（第 {} 个标签）", idx + 1))
                        .aria_selected(selected)
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .cursor_pointer()
                        .text_xs()
                        .font_medium()
                        .text_color(if selected { fg } else { muted_fg })
                        .max_w(px(160.))
                        .truncate()
                        .on_click(cx.listener(move |t, _, _, cx| {
                            if let (Some(m), Ok(r)) = (Self::manager(cx), t.route()) {
                                let g = r.group.clone();
                                let key = t.draft_key(&g);
                                let mut m = m.borrow_mut();
                                if m.get(id).is_some_and(|s| !s.closed() && s.group == g) {
                                    m.layouts.entry(g).or_default().active = Some(id);
                                    t.terminal.focus = Some(id);
                                    if let Some((d, _)) = t.terminal.drafts.get_mut(&key) {
                                        d.target = Some(id)
                                    }
                                    cx.notify()
                                }
                            }
                        }))
                        .child(display),
                )
                .child(
                    Button::new(named_id(close_id.clone()))
                        .accessibility_id(close_id)
                        .accessibility_label(format!("关闭 {name}"))
                        .tooltip(if cfg!(target_os = "macos") {
                            format!("关闭 {name} (⌘W)")
                        } else {
                            format!("关闭 {name} (Ctrl+Shift+W)")
                        })
                        .ghost()
                        .xsmall()
                        .icon(
                            Icon::new(IconName::X)
                                .xsmall()
                                .text_color(if selected { muted_fg } else { muted_fg.opacity(0.75) }),
                        )
                        .on_click(cx.listener(move |t, _, w, cx| {
                            cx.stop_propagation();
                            t.close_terminal(id, w, cx);
                        })),
                );
            if selected {
                pill = pill.shadow_xs();
            }
            tabs = tabs.child(pill);
        }
        let target = active.as_ref().map(|s| s.id);
        let source = self.terminal_source();
        let selected_text = active.as_ref().is_some_and(|s| s.has_selection());
        let new_tip = if cfg!(target_os = "macos") {
            "新建本机终端 (⌘T / Ctrl+Shift+`)"
        } else {
            "新建本机终端 (Ctrl+Shift+T / Ctrl+Shift+`)"
        };
        let clear_tip = if cfg!(target_os = "macos") {
            "清屏 (⌘K)"
        } else {
            "清屏 (Ctrl+Shift+K)"
        };
        let quote_tip = if cfg!(target_os = "macos") {
            "将选中终端文本引用到对话 (⌘⇧L)"
        } else {
            "将选中终端文本引用到对话 (Ctrl+Shift+L)"
        };
        let new_btn = if target.is_none() {
            button("new", "新建终端")
                .accessibility_label("新建本机终端")
                .tooltip(new_tip)
                .icon(Icon::new(IconName::Plus).xsmall())
                .on_click(cx.listener(|t, _, w, cx| t.show_terminal(None, true, w, cx)))
        } else {
            icon_button("new", new_tip, IconName::Plus, muted_fg)
                .accessibility_label("新建本机终端")
                .on_click(cx.listener(|t, _, w, cx| t.show_terminal(None, true, w, cx)))
        };
        let mut panel = v_flex()
            .id("terminal-panel")
            .accessibility_id("tuka.terminal.panel")
            .role(Role::Group)
            .aria_label("本机终端")
            .key_context("TerminalPanel")
            .on_key_down(cx.listener(Self::terminal_panel_shortcut))
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .bg(bg)
            .when(max, |p| p.flex_1())
            .when(!max, |p| {
                p.flex_shrink_0()
                    .h(px(if h > 0. { height(h, ratio) } else { 200. }))
            });
        // Crisp 1px divider inside a 5px transparent drag hit-target (hidden when maximized).
        if !max {
            let divider_line = if dragging { primary } else { border };
            let divider_hover = primary.opacity(0.75);
            panel = panel.child(
                div()
                    .id("terminal-resize-handle")
                    .w_full()
                    .h(px(5.))
                    .flex_shrink_0()
                    .cursor(gpui::CursorStyle::ResizeUpDown)
                    .hover(move |s| s.bg(divider_hover.opacity(0.12)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|t, e: &gpui::MouseDownEvent, _, cx| {
                            if e.click_count >= 2 {
                                if let (Some(m), Ok(r)) = (Self::manager(cx), t.route()) {
                                    let mut m = m.borrow_mut();
                                    let l = m.layouts.entry(r.group.clone()).or_default();
                                    l.maximized = !l.maximized;
                                    cx.notify();
                                }
                            } else {
                                t.terminal.dragging = true;
                            }
                        }),
                    )
                    .child(div().w_full().h(px(1.)).bg(divider_line)),
            );
        }
        let source_clear = source.clone();
        panel = panel.child(
            h_flex()
                .h(px(36.))
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2p5()
                .bg(sidebar_bg)
                .border_b_1()
                .border_color(border)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1()
                        .child(
                            Icon::new(IconName::Terminal)
                                .xsmall()
                                .text_color(muted_fg),
                        )
                        .child(tabs)
                        .child(new_btn),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_0p5()
                        .when_some(target, |el, id| {
                            let source_clear = source_clear.clone();
                            el.child(
                                button("clear", "清屏")
                                    .tooltip(clear_tip)
                                    .on_click(cx.listener(move |t, _, w, cx| {
                                        if source_clear == t.terminal_source() {
                                            t.terminal_command(id, Command::Clear, w, cx);
                                        }
                                    })),
                            )
                        })
                        .child(
                            button("quote", "引用到对话")
                                .tooltip(quote_tip)
                                .icon(
                                    Icon::new(IconName::TextQuote).xsmall().text_color(
                                        if selected_text && self.quote_enabled() {
                                            fg
                                        } else {
                                            muted_fg.opacity(0.5)
                                        },
                                    ),
                                )
                                .disabled(!selected_text || !self.quote_enabled())
                                .on_click(cx.listener(move |t, _, w, cx| {
                                    if source == t.terminal_source()
                                        && let Some(id) = target
                                    {
                                        t.terminal_command(id, Command::Quote, w, cx)
                                    }
                                })),
                        )
                        .child(
                            icon_button(
                                "maximize",
                                if max { "还原高度" } else { "最大化终端" },
                                if max {
                                    IconName::Minimize
                                } else {
                                    IconName::Maximize
                                },
                                muted_fg,
                            )
                            .on_click(cx.listener(move |t, _, _, cx| {
                                if let (Some(m), Ok(r)) = (Self::manager(cx), t.route()) {
                                    m.borrow_mut()
                                        .layouts
                                        .entry(r.group.clone())
                                        .or_default()
                                        .maximized = !max;
                                    cx.notify()
                                }
                            })),
                        )
                        .child(
                            icon_button(
                                "collapse",
                                if cfg!(target_os = "macos") {
                                    "收起终端 (⌘J)"
                                } else {
                                    "收起终端 (Ctrl+J)"
                                },
                                IconName::ChevronDown,
                                muted_fg,
                            )
                            .on_click(cx.listener(|t, _, w, cx| t.show_terminal(None, false, w, cx))),
                        ),
                ),
        );
        if let Some(s) = active {
            let status = s.status();
            if !status.live() {
                let path = self
                    .route()
                    .ok()
                    .and_then(|r| r.dirs.iter().find(|(_, p)| p == &s.dir))
                    .map(|(p, _)| p.clone());
                let id = s.id;
                let dot = status_dot(status, cx);
                panel = panel.child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .bg(sidebar_bg)
                        .border_b_1()
                        .border_color(border)
                        .text_xs()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .text_color(muted_fg)
                                .child(div().size(px(6.)).rounded_full().bg(dot))
                                .child(format!("终端会话已结束 · {}", status.label())),
                        )
                        .child(
                            button("retry", "重新打开")
                                .outline()
                                .icon(Icon::new(IconName::RotateCcw).xsmall())
                                .disabled(path.is_none())
                                .on_click(cx.listener(move |t, _, w, cx| {
                                    if let Some(m) = Self::manager(cx) {
                                        m.borrow_mut().close(id)
                                    }
                                    t.show_terminal(path.clone(), true, w, cx)
                                })),
                        ),
                )
            }
            let view = self.attach_terminal(s, w, cx);
            panel = panel.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .px_3()
                    .py_2()
                    .bg(bg)
                    .child(view),
            )
        } else {
            self.terminal.detach(cx);
            panel = panel.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(muted_fg)
                    .child("暂无活动终端，点击「新建终端」开始"),
            )
        }
        if staged {
            panel = panel.child(self.stage_bar(key, cx))
        }
        content = content.child(panel);
        if show_manage {
            content = content.child(self.render_terminal_manager_popover(&m, cx));
        }
        content.into_any_element()
    }
}

use crate::state::session_vm::TurnSegment;
use crate::ui::terminal::{Stage, StageCallback};
impl TukaApp {
    fn quote_terminal(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        if !self.quote_enabled() || self.composer_input.read(cx).is_composing() {
            return;
        }
        let (Some(m), Ok(r)) = (Self::manager(cx), self.route()) else {
            return;
        };
        let Some(s) = m.borrow().active(&r.group).filter(|s| s.id == id) else {
            return;
        };
        let Some(text) = s.selection().filter(|t| !t.trim().is_empty()) else {
            return self.set_banner("请先选择终端文本", true, cx);
        };
        if text.len() > 32768 {
            return self.set_banner("选区超过 32 KiB，请缩小范围", true, cx);
        }
        m.borrow_mut()
            .layouts
            .entry(r.group.clone())
            .or_default()
            .maximized = false;
        Self::append_quote(self.composer_input.clone(), &text, false, w, cx);
        self.set_banner("仅加入草稿，发送前请检查敏感信息", false, cx)
    }
    pub(super) fn stage_callback(&self, cx: &Context<Self>) -> Option<StageCallback> {
        if !self.local_terminal_available() {
            return None;
        }
        let owner = cx.weak_entity();
        let source = self.terminal_source();
        Some(Rc::new(move |payload, w, cx| {
            let _ = owner.update(cx, |t, cx| {
                if source == t.terminal_source() {
                    t.stage(payload, false, w, cx)
                }
            });
        }))
    }
    fn stage(&mut self, payload: Stage, replace: bool, w: &mut Window, cx: &mut Context<Self>) {
        if w.has_active_dialog(cx) || self.composer_session != self.current_composer_key() {
            return;
        }
        let (Some(m), Ok(r)) = (Self::manager(cx), self.route()) else {
            return self.set_banner("工作区未就绪，请刷新后重试", true, cx);
        };
        let key = self.draft_key(&r.group);
        if !replace
            && self
                .terminal
                .drafts
                .get(&key)
                .is_some_and(|(_, e)| !e.read(cx).value().is_empty())
        {
            let choice = w.prompt(
                PromptLevel::Warning,
                "替换现有待输入内容？",
                None,
                &["取消", "替换"],
                cx,
            );
            let source = self.terminal_source();
            cx.spawn_in(w, async move |owner, cx| {
                if choice.await == Ok(1) {
                    let _ = owner.update_in(cx, |t, w, cx| {
                        if source == t.terminal_source() {
                            t.stage(payload, true, w, cx)
                        }
                    });
                }
            })
            .detach();
            return;
        }
        let (source, text) = match payload {
            Stage::Tool(inv, call, text) => {
                let Some(args) = self
                    .current_vm
                    .turns
                    .iter()
                    .flat_map(|t| &t.tool_calls)
                    .find(|t| {
                        t.name == "shell"
                            && t.completed
                            && !t.is_interrupted_result()
                            && t.invocation_id == inv
                            && t.call_id == call
                    })
                    .and_then(|t| t.args.as_ref())
                else {
                    return;
                };
                if args.get("command").and_then(|v| v.as_str()) != Some(text.as_ref()) {
                    return;
                }
                let cwd = args
                    .get("working_directory")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                (
                    if cwd.is_empty() {
                        "Shell 工具".into()
                    } else {
                        format!("Shell 工具 · {cwd}（不会切换目录）")
                    },
                    text,
                )
            }
            Stage::Code(turn, seg, revision, lang, text) => {
                let Some(TurnSegment::Text(doc)) = self
                    .current_vm
                    .turns
                    .iter()
                    .find(|t| t.key == turn && !t.partial && t.activity_revision == revision)
                    .and_then(|t| t.segments.get(seg))
                else {
                    return;
                };
                if !doc
                    .committed_blocks()
                    .iter()
                    .chain(doc.tail_blocks())
                    .any(|block| {
                        matches!(block, crate::markdown::incremental::MdBlock::CodeBlock {
                        language, code, closed: true, ..
                    } if language == &lang && &**code == text.as_ref())
                    })
                {
                    return;
                }
                (format!("{lang} 代码块"), text)
            }
        };
        let mut m = m.borrow_mut();
        m.layouts.entry(r.group.clone()).or_default().expanded = true;
        let target = m.active(&r.group).map(|s| s.id);
        self.terminal.insert(
            key.clone(),
            Draft {
                source,
                text: text.replace("\r\n", "\n").replace('\r', "\n"),
                target,
            },
            w,
            cx,
        );
        self.terminal.drafts[&key].1.focus_handle(cx).focus(w, cx);
        cx.notify()
    }
    fn stage_bar(&self, key: Key, cx: &Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let (d, e) = &self.terminal.drafts[&key];
        let target = d.target.and_then(|id| {
            Self::manager(cx)?
                .borrow()
                .active(&key.0)
                .filter(|s| s.id == id)
        });
        let enabled = !self.terminal.submitting.contains(&e.entity_id())
            && target
                .as_ref()
                .is_some_and(|s| s.status() == Status::Running);
        let label = target
            .map(|s| {
                format!(
                    "{} · {}",
                    s.name(),
                    abbreviate_home(&s.dir.to_string_lossy())
                )
            })
            .unwrap_or_else(|| "请选择目标标签或新建终端".into());
        let source = self.terminal_source();
        let source_key = source.clone();
        let k_btn = key.clone();
        let k_key = key.clone();
        let k_discard = key.clone();
        let id = d.target;
        let paste_tip = if cfg!(target_os = "macos") {
            "粘入当前终端，移除末尾换行且不追加回车 (⌘↵)"
        } else {
            "粘入当前终端，移除末尾换行且不追加回车 (Ctrl+↵)"
        };
        v_flex()
            .key_context("TerminalEditor")
            .w_full()
            .flex_shrink_0()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .text_xs()
            .gap_1p5()
            .on_key_down(cx.listener(move |t, ev: &gpui::KeyDownEvent, w, cx| {
                let ks = &ev.keystroke;
                let key_str = ks.key.as_str();
                if let Some((_, editor)) = t.terminal.drafts.get(&k_key)
                    && editor.read(cx).is_composing()
                {
                    return;
                }
                let submit_mod = if cfg!(target_os = "macos") {
                    ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt
                } else {
                    ks.modifiers.control && !ks.modifiers.platform && !ks.modifiers.alt
                };
                if submit_mod && matches!(key_str, "enter" | "return") {
                    cx.stop_propagation();
                    if source_key == t.terminal_source()
                        && let (Some(id), Some((d, e))) = (id, t.terminal.drafts.get(&k_key))
                        && d.target == Some(id)
                        && !t.terminal.submitting.contains(&e.entity_id())
                    {
                        t.paste_terminal(id, e.read(cx).value().to_string(), true, w, cx);
                    }
                } else if key_str == "escape"
                    && !ks.modifiers.platform
                    && !ks.modifiers.control
                    && !ks.modifiers.alt
                {
                    cx.stop_propagation();
                    t.terminal.drafts.remove(&k_key);
                    if let Some(v) = &t.terminal.view {
                        v.read(cx).focus.clone().focus(w, cx);
                    }
                    cx.notify();
                }
            }))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::Terminal)
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .id("terminal-target")
                                    .role(Role::Group)
                                    .accessibility_id("tuka.terminal.target")
                                    .aria_label(format!("目标 {label}"))
                                    .text_color(theme.muted_foreground)
                                    .child(format!("待输入 · {} → {label}", d.source)),
                            ),
                    )
                    .child(
                        button("paste", "粘入当前终端")
                            .primary()
                            .tooltip(paste_tip)
                            .disabled(!enabled)
                            .on_click(cx.listener(move |t, _, w, cx| {
                                if source != t.terminal_source() {
                                    return;
                                }
                                if let (Some(id), Some((d, e))) = (id, t.terminal.drafts.get(&k_btn))
                                    && d.target == Some(id)
                                    && !e.read(cx).is_composing()
                                {
                                    t.paste_terminal(
                                        id,
                                        e.read(cx).value().to_string(),
                                        true,
                                        w,
                                        cx,
                                    )
                                }
                            })),
                    )
                    .child(
                        button("discard", "丢弃")
                            .tooltip("丢弃待输入内容 (Esc)")
                            .on_click(cx.listener(move |t, _, w, cx| {
                                t.terminal.drafts.remove(&k_discard);
                                if let Some(v) = &t.terminal.view {
                                    v.read(cx).focus.clone().focus(w, cx);
                                }
                                cx.notify()
                            })),
                    ),
            )
            .child(
                Textarea::new(e)
                    .aria_label("终端待输入")
                    .accessibility_id("tuka.terminal.input"),
            )
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .child("仅粘贴预览，不追加回车 · Enter 换行 · 粘入前请确认终端处于空闲状态"),
            )
            .into_any_element()
    }
    fn paste_terminal(
        &mut self,
        id: u64,
        text: String,
        staged: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(m), Ok(r)) = (Self::manager(cx), self.route()) else {
            return;
        };
        let Some(s) = m.borrow().active(&r.group).filter(|s| s.id == id) else {
            return;
        };
        let key = self.draft_key(&r.group);
        let source = self.terminal_source();
        let Ok((mode, epoch)) = s.mode() else { return };
        let (bytes, multi) = match terminal::paste(&text, mode, staged) {
            Ok(v) => v,
            Err(e) => return self.set_banner(e, true, cx),
        };
        let editor = if staged {
            let Some((_, editor)) = self.terminal.drafts.get(&key) else {
                return;
            };
            let eid = editor.entity_id();
            if self.terminal.submitting.contains(&eid) {
                return;
            }
            Some(eid)
        } else {
            None
        };
        #[cfg(all(target_os = "macos", feature = "timeline-bench"))]
        let multi = if multi && crate::terminal_lab::active() {
            // Inject only the dialog decision. Keep the deferred production revalidation and writer.
            if !lab::PASTE_DECISION.take().expect("missing fixture confirmation") {
                return;
            }
            false
        } else {
            multi
        };
        let confirm = multi.then(|| {
            w.prompt(
                PromptLevel::Warning,
                "确认粘入多行文本？",
                Some("请确认当前程序能安全接收括号粘贴。"),
                &["取消", "粘入"],
                cx,
            )
        });
        cx.spawn_in(w, async move |owner, cx| {
            if let Some(confirm) = confirm
                && confirm.await != Ok(1)
            {
                return;
            }
            let Ok(Some(rx)) = owner.update_in(cx, |t, w, cx| {
                let valid = t.terminal_source() == source
                    && t.route().is_ok_and(|r| r.group == key.0)
                    && t.draft_key(&key.0) == key
                    && t.window_visible
                    && !w.has_active_dialog(cx)
                    && m.borrow().active(&key.0).is_some_and(|a| a.id == id)
                    && t.terminal
                        .view
                        .as_ref()
                        .is_some_and(|v| v.read(cx).session.id == id && !v.read(cx).composing())
                    && (!staged
                        || t.terminal.drafts.get(&key).is_some_and(|(d, e)| {
                            d.target == Some(id)
                                && Some(e.entity_id()) == editor
                                && !t.terminal.submitting.contains(&e.entity_id())
                                && t.composer_session == key.2
                                && !e.read(cx).is_composing()
                                && e.read(cx).value().as_ref() == text
                        }))
                    && s.mode() == Ok((mode, epoch));
                if !valid {
                    t.set_banner("终端或输入已变更，未粘入", true, cx);
                    return None;
                }
                match s.submit(bytes, epoch) {
                    Ok(rx) => {
                        if let Some(eid) = editor {
                            t.terminal.submitting.insert(eid);
                            cx.notify();
                        }
                        Some(rx)
                    }
                    Err(e) => {
                        t.set_banner(e, true, cx);
                        None
                    }
                }
            }) else {
                return;
            };
            let result = rx
                .recv()
                .await
                .unwrap_or(Err("终端已退出，可能只输入了部分内容"));
            let _ = owner.update_in(cx, |t, w, cx| {
                if let Some(eid) = editor {
                    t.terminal.submitting.remove(&eid);
                    cx.notify();
                }
                if result.is_ok()
                    && staged
                    && t.terminal.drafts.get(&key).is_some_and(|(d, e)| {
                        Some(e.entity_id()) == editor
                            && d.target == Some(id)
                            && e.read(cx).value().as_ref() == text
                    })
                {
                    t.terminal.drafts.remove(&key);
                    cx.notify()
                }
                if source != t.terminal_source() {
                    return;
                }
                if let Err(e) = result {
                    t.set_banner(e, true, cx)
                } else if let Some(v) = &t.terminal.view
                    && v.read(cx).session.id == id
                    && !w.has_active_dialog(cx)
                    && t.terminal_focused(w, cx)
                {
                    v.read(cx).focus.clone().focus(w, cx)
                }
            });
        })
        .detach()
    }
}
#[test]
fn height_limits() {
    assert_eq!(height(900., 1. / 3.), 300.);
    assert_eq!(height(800., 0.9), 560.);
    assert_eq!(height(90., 0.5), 90.)
}

#[cfg(feature = "timeline-bench")]
struct ReplayManager(Rc<RefCell<Manager>>);
#[cfg(feature = "timeline-bench")]
impl gpui::Global for ReplayManager {}
#[cfg(feature = "timeline-bench")]
impl TukaApp {
    pub(crate) fn replay_terminal_view(&self) -> Entity<View> {
        self.terminal.view.clone().unwrap()
    }
    pub(crate) fn verify_terminal(&mut self, phase: u8, w: &mut Window, cx: &mut Context<Self>) {
        use alacritty_terminal::{
            index::{Column, Line, Point, Side},
            selection::{Selection, SelectionType},
        };
        let group = Group("fixture".into(), "workspace-a".into());
        let key = self.draft_key(&group);
        if phase == 0 {
            assert!(!self.local_terminal_available() && !cx.has_global::<MainWindowHost>());
            cx.set_global(ReplayManager(Default::default()));
            self.terminal.replay = true;
            self.terminal.route = Some(Route {
                source: self.terminal_source(),
                group: group.clone(),
                dirs: vec![],
            });
            self.composer_session = self.current_composer_key();
            self.replay_edit("已有草稿", w, cx);
            let ev=serde_json::from_value(json!({"id":"fixture-terminal","author":"assistant","invocationId":"terminal","parts":[{"type":"text","text":"```sh\necho ok\n```\n"}]})).unwrap();
            self.current_vm.apply_event(&ev);
            assert!(!self.terminal.drafts.contains_key(&key));
            cx.notify();
            return;
        }
        let m = Self::manager(cx).unwrap();
        if phase == 1 {
            assert_eq!(
                self.terminal.drafts[&key].1.read(cx).value().as_ref(),
                "echo ok\n"
            );
            assert!(m.borrow().tabs.is_empty());
            let s = m.borrow_mut().open(group, "fixture".into()).unwrap();
            s.fixture();
            self.terminal.focus = Some(s.id);
            self.terminal.drafts.get_mut(&key).unwrap().0.target = Some(s.id);
            cx.notify();
            return;
        }
        let s = m.borrow().active(&group).unwrap();
        match phase {
            2 => {
                assert!(
                    self.terminal
                        .view
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .focus
                        .is_focused(w)
                );
                assert_eq!(s.take_fixture_input().unwrap(), "中文".as_bytes());
                for b in [2, 3, 27] {
                    assert_eq!(s.take_fixture_input(), Some(vec![b]));
                }
                assert!(s.take_fixture_input().is_none());
                m.borrow_mut().layouts.get_mut(&group).unwrap().maximized = true;
                self.terminal.ratio = Some(0.4);
            }
            3 => {
                assert!(self.terminal.area.get().size.height > px(0.));
                let mut sel = Selection::new(
                    SelectionType::Simple,
                    Point::new(Line(0), Column(0)),
                    Side::Left,
                );
                sel.update(Point::new(Line(0), Column(4)), Side::Right);
                s.grid.lock().unwrap().as_mut().unwrap().term.selection = Some(sel);
                self.quote_terminal(s.id, w, cx);
                assert!(self.replay_draft(cx).0.starts_with("已有草稿\n\n> READY"));
                assert!(self.replay_composer_focused(w, cx));
                assert!(!m.borrow().layouts[&group].maximized);
            }
            4 => {
                self.paste_terminal(s.id, "echo ok\n".into(), true, w, cx);
                self.view_epoch += 1;
                self.selected_project = "workspace-b".into();
                assert!(self.route().is_err());
                assert!(!self.terminal.drafts.contains_key(&self.draft_key(&group)));
            }
            5 => {
                assert!(s.take_fixture_input().is_none());
                assert!(self.terminal.view.is_none());
                self.selected_project = self.terminal.route.as_ref().unwrap().source.0.clone();
                self.terminal.route.as_mut().unwrap().source.2 = self.view_epoch;
            }
            6 => {
                assert_eq!(
                    self.terminal.view.as_ref().unwrap().read(cx).session.id,
                    s.id
                );
                self.paste_terminal(s.id, "echo ok\n".into(), true, w, cx);
                // A second click before the writer's acknowledgement must not duplicate input.
                self.paste_terminal(s.id, "echo ok\n".into(), true, w, cx);
            }
            7 => {
                assert_eq!(
                    s.take_fixture_input().unwrap(),
                    b"\x1b[200~echo ok\x1b[201~"
                );
                assert!(s.take_fixture_input().is_none())
            }
            8 => {
                assert!(self.terminal.drafts.is_empty());
                let turn = self.current_vm.turns.last_mut().unwrap();
                turn.tool_calls
                    .push(crate::state::session_vm::ToolCallItem {
                        invocation_id: "terminal".into(),
                        call_id: "fixture-shell".into(),
                        name: "shell".into(),
                        args: Some(
                            json!({"command":"echo from-tool", "working_directory":"/fixture"}),
                        ),
                        result: Some(json!({"stdout":"not a command"})),
                        completed: true,
                        patch_files: vec![],
                        edit_preview: Default::default(),
                    });
                for (text, expected) in [("not a command", false), ("echo from-tool", true)] {
                    self.stage(
                        Stage::Tool("terminal".into(), "fixture-shell".into(), text.into()),
                        false,
                        w,
                        cx,
                    );
                    assert_eq!(self.terminal.drafts.contains_key(&key), expected);
                }
                let parked = self.terminal.park(cx);
                self.terminal.drafts.clear();
                self.terminal.restore(parked, w, cx);
                assert_eq!(
                    self.terminal.drafts[&key].1.read(cx).value().as_ref(),
                    "echo from-tool"
                );
                assert!(s.take_fixture_input().is_none());
                self.terminal.detach(cx);
                m.borrow_mut().close(s.id);
                assert!(m.borrow().tabs.is_empty());
            }
            _ => unreachable!(),
        };
        cx.notify()
    }
}
