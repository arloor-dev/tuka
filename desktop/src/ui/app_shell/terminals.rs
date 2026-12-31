use super::*;
use crate::{
    MainWindowHost,
    terminal::{self, Group, Manager, Session, Status},
    ui::terminal::{Command, TerminalSettings, View},
};
use gpui::{Bounds, Pixels, PromptButton, PromptLevel, canvas};
use std::cell::{Cell, RefCell};

#[cfg(all(target_os = "macos", feature = "timeline-bench"))]
mod lab;

type Source = (String, String, u64, u64);
type Key = (Group, String, String);
pub(super) struct Route {
    source: Source,
    pub(super) group: Group,
    dirs: Vec<(String, Option<PathBuf>)>,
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
    #[allow(dead_code)]
    ratio: Option<f32>,
    pub(super) focus: Option<u64>,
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
        let manager = TukaApp::manager(cx);
        for (k, mut d) in drafts {
            d.target = d.target.filter(|id| manager.as_ref().is_some_and(|m| {
                m.borrow().get(*id).is_some_and(|s| !s.closed())
            }));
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
        Status::Starting | Status::Reconnecting | Status::Closing => theme.warning,
        Status::Failed => theme.danger,
        Status::Exited(_) | Status::Closed => theme.muted_foreground.opacity(0.6),
    }
}
pub(super) fn tab_display_label(s: &Session) -> String {
    let title = tab_title(s);
    if s.is_remote() {
        format!("远程 · {} | {title}", s.instance_label())
    } else {
        title
    }
}
fn tab_title(s: &Session) -> String {
    let title = s.title();
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return s.shell_name();
    }
    // Keep concise display: prefer short dynamic title (e.g. "vim" or folder) without overflowing tab width
    let short: String = trimmed.chars().take(18).collect();
    if trimmed.chars().count() > 18 {
        format!("{short}…")
    } else {
        short
    }
}
impl TukaApp {
    pub(super) fn render_terminal_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let error = cx
            .try_global::<TerminalSettings>()
            .and_then(|s| s.error.clone());
        v_flex()
            .gap_1p5()
            .child(
                h_flex().justify_between().gap_2().flex_wrap()
                    .child(div().text_size(typography::SETTINGS_LABEL).font_medium().child("内置终端"))
                    .child(
                        h_flex().gap_2()
                            .child(Button::new("terminal-config-edit").small().secondary()
                                .label("编辑配置")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Err(err) = terminal::appearance::edit() {
                                        this.set_banner(format!("打开终端配置失败，{err:#}"), true, cx);
                                    }
                                })))
                            .child(Button::new("terminal-config-reload").small().secondary()
                                .label("重新加载")
                                .on_click(cx.listener(|_, _, _, cx| {
                                    let load = cx.background_spawn(async {
                                        terminal::appearance::load(&terminal::appearance::path())
                                    });
                                    cx.spawn(async move |this, cx| {
                                        let result = load.await;
                                        let _ = this.update(cx, |this, cx| {
                                            let success = result.is_ok();
                                            TerminalSettings::apply(result, cx);
                                            if success {
                                                Self::sync_terminal_appearance(cx);
                                                this.set_banner("已重新加载终端配置", false, cx);
                                            }
                                            cx.refresh_windows();
                                            cx.notify();
                                        });
                                    }).detach();
                                })))
                    )
            )
            .child(div().text_xs().text_color(cx.theme().muted_foreground)
                .child("用 Ghostty 语法单独设置字体、字号和配色。保存后点击「重新加载」，本机和远程终端均生效。"))
            .when_some(error, |el, error| el.child(div().text_xs().text_color(cx.theme().warning)
                .child(format!("终端配置未生效，{error}"))))
    }

    pub(super) fn sync_terminal_appearance(cx: &App) {
        if cx.has_global::<TerminalSettings>()
            && let Some(manager) = Self::manager(cx)
        {
            let style = TerminalSettings::current(cx);
            for session in &manager.borrow().tabs {
                session.queue_appearance(&style);
            }
        }
    }

    pub(super) fn terminal_source(&self) -> Source {
        (
            self.selected_project.clone(),
            self.current_vm.session_id.clone(),
            self.view_epoch,
            self.context_request,
        )
    }
    fn terminal_available(&self) -> bool {
        #[cfg(feature = "timeline-bench")]
        if self.terminal.replay {
            return true;
        }
        if self.api.remote.is_some() {
            let caps = self.api.caps();
            caps.can("useTerminal")
                && caps.features.get("remoteTerminal") == Some(&true)
                && caps.features.get("remoteTerminalV2") == Some(&true)
        } else {
            self.api.is_managed_local() && cfg!(any(target_os = "macos", windows))
        }
    }
    fn terminal_label(&self) -> String {
        if self.api.remote.is_some() {
            format!("远程终端（{}）", self.api.label())
        } else {
            "本机终端".into()
        }
    }
    pub(super) fn terminal_manager(cx: &App) -> Option<Rc<RefCell<Manager>>> {
        Self::manager(cx)
    }
    pub(super) fn terminal_route(&self) -> Result<&Route, &'static str> {
        self.route()
    }
    pub(super) fn terminal_session_status_color(
        &self,
        id: u64,
        cx: &App,
    ) -> Option<gpui::Hsla> {
        let m = Self::manager(cx)?;
        let s = m.borrow().get(id)?;
        Some(status_dot(s.status(), cx))
    }
    pub(super) fn terminal_session_display_title(
        &self,
        id: u64,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        let m = Self::manager(cx)?;
        let s = m.borrow().get(id)?;
        // The grid view is detached for inactive tabs. Watch titles for the
        // lifetime of each tab in the strip, independently of grid output.
        window.use_keyed_state(("terminal-title", id), cx, |_, cx| {
            let mut changes = s.subscribe_title();
            cx.spawn(async move |state, cx| {
                while changes.changed().await.is_ok() {
                    if state.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
        });
        Some(tab_display_label(&s))
    }
    pub(super) fn terminal_session_tooltip(&self, id: u64, cx: &App) -> Option<String> {
        let m = Self::manager(cx)?;
        let s = m.borrow().get(id)?;
        let cwd = s.display_cwd();
        if s.is_remote() {
            let platform = s.remote_platform().unwrap_or_default();
            if platform.is_empty() {
                Some(format!("远程 · {} · {cwd}", s.instance_label()))
            } else {
                Some(format!("远程 · {} · {platform} · {cwd}", s.instance_label()))
            }
        } else {
            Some(cwd)
        }
    }
    pub(super) fn close_terminal_tab_from_workbench(
        &mut self,
        id: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if Self::manager(cx).is_none_or(|m| m.borrow().get(id).is_none()) {
            self.remove_terminal_workbench_tab(id, w, cx);
            return;
        }
        self.close_terminal(id, w, cx);
    }
    fn manager(cx: &App) -> Option<Rc<RefCell<Manager>>> {
        #[cfg(feature = "timeline-bench")]
        if let Some(f) = cx.try_global::<ReplayManager>() {
            return Some(f.0.clone());
        }
        cx.try_global::<MainWindowHost>()
            .map(|h| h.terminals.clone())
    }
    pub(crate) fn visible_terminal_id(&self) -> Option<u64> {
        if self.window_visible && self.active_page == ActivePage::Chat && self.right_wb.workbench_open {
            self.right_wb.active_terminal_tab_id()
        } else {
            None
        }
    }

    // Background cleanup must not move focus or reopen a collapsed workbench.
    pub(crate) fn prune_closed_terminals(&mut self, cx: &mut Context<Self>) {
        let Some(manager) = Self::manager(cx) else { return };
        let manager = manager.borrow();
        let open = |id: u64| manager.get(id).is_some_and(|s| !s.closed());
        for (draft, _) in self.terminal.drafts.values_mut() {
            draft.target = draft.target.filter(|id| open(*id));
        }
        let wb = &mut self.right_wb;
        let len = wb.tabs.len();
        wb.tabs.retain(|tab| match tab.kind {
            right_workbench::WorkbenchTabKind::Terminal { session_id } => open(session_id),
            _ => true,
        });
        if wb.tabs.len() != len {
            if wb.active_tab().is_none() {
                wb.active_tab_id = wb.tabs.first().map(|t| t.id.clone());
                self.terminal.detach(cx);
                self.terminal.focus = None;
            }
            if wb.tabs.is_empty() {
                wb.workbench_open = false;
                wb.workbench_expanded = false;
                self.sync_inspector_visible_compat();
            }
            cx.notify();
        }
    }

    pub(super) fn live_terminals(cx: &App) -> bool {
        Self::manager(cx).is_some_and(|m| m.borrow().live())
    }
    fn apply_terminal_route(&mut self, route: Option<Route>, cx: &mut Context<Self>) {
        self.terminal.route = route;
        self.restore_terminal_tabs(cx);
    }
    pub(super) fn resolve_terminal_roots(&mut self, cx: &mut Context<Self>) {
        if !self.terminal_available() {
            return;
        }
        let source = self.terminal_source();
        let roots = if !self.current_vm.session_id.is_empty()
            && !self.current_vm.workspace_roots.is_empty()
        {
            self.current_vm.workspace_roots.clone()
        } else {
            self.workspace.context.roots.clone()
        };
        if self.api.remote.is_some() {
            let platform = self.api.caps().platform;
            let route = roots.first().filter(|r| !r.is_empty()).map(|root| {
                let key = terminal::remote_root_key(root, &platform);
                Route {
                    source,
                    group: Group(self.api.remote_id().to_owned(), key),
                    dirs: roots
                        .iter()
                        .filter(|r| !r.is_empty())
                        .map(|r| (r.clone(), None))
                        .collect(),
                }
            });
            self.apply_terminal_route(route, cx);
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
        let task = self.rt.spawn_blocking(move || {
            let mut dirs = Vec::new();
            for (i, r) in roots.into_iter().enumerate() {
                match terminal::directory(Path::new(&r)) {
                    Ok(dir) => dirs.push((r, Some(dir))),
                    Err(_) if i == 0 => return None,
                    _ => (),
                }
            }
            // Already canonicalized; do not trim trailing spaces on a valid Unix directory.
            let key = dirs.first()?.1.as_ref()?.to_str()?.to_owned();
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
                    if t.api.remote.is_none()
                        && t.terminal_source() == route.source
                        && t.terminal_available()
                    {
                        t.apply_terminal_route(Some(route), cx);
                        cx.notify()
                    }
                });
            }
        })
        .detach();
    }
    fn route(&self) -> Result<&Route, &'static str> {
        if !self.api.online() {
            return Err("远端实例离线，请重连后打开终端");
        }
        if !self.terminal_available() {
            if self.api.remote.is_none() {
                return Err("本机终端仅支持应用托管的桌面实例");
            }
            if self.api.caps().features.get("remoteTerminalV2") != Some(&true) {
                return Err("请升级远端 tukad 至支持终端 V2 的版本");
            }
            if self.api.caps().features.get("remoteTerminal") != Some(&true) {
                return Err("请先在远端设置中开启远程终端");
            }
            return Err("当前连接缺少实例管理权限，无法打开终端");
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
        self.current_terminal_route()
            .ok_or("工作区目录不可用，请刷新工作区")
    }
    fn current_terminal_route(&self) -> Option<&Route> {
        self.terminal.route.as_ref().filter(|r| {
            r.source == self.terminal_source()
                && (self.api.remote.is_none() || r.group.0 == self.api.remote_id())
        })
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
        if key == "escape" && self.terminal.manage {
            self.terminal.manage = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let is_mac = cfg!(target_os = "macos");
        let handled = if is_mac && mods.platform && !mods.control && !mods.alt && !mods.shift {
            match key {
                "w" => {
                    if let Some(id) = self.active_terminal_id(cx) {
                        self.close_terminal(id, w, cx);
                    }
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
        } else if !is_mac && mods.control && mods.shift && !mods.alt && !mods.platform {
            match key {
                "w" if !cfg!(windows) => {
                    if let Some(id) = self.active_terminal_id(cx) {
                        self.close_terminal(id, w, cx);
                    }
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
        let picked = {
            let mut m = m.borrow_mut();
            let mut iter = m.tabs.iter().filter(|s| s.group == g && !s.closed());
            let found = if index == usize::MAX {
                iter.next_back().cloned()
            } else {
                iter.nth(index).cloned()
            };
            if let Some(s) = found {
                let id = s.id;
                let title = tab_display_label(&s);
                m.layouts.entry(g).or_default().active = Some(id);
                if let Some((d, _)) = self.terminal.drafts.get_mut(&key) {
                    d.target = Some(id);
                }
                Some((id, title))
            } else {
                None
            }
        };
        if let Some((id, title)) = picked {
            self.open_terminal_workbench_tab(id, title, cx);
        }
    }
    #[allow(dead_code)]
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
        let action = if expanded { "收起" } else { "展开" };
        let shortcut = if cfg!(target_os = "macos") {
            "⌘J"
        } else {
            "Ctrl+J"
        };
        let tooltip_text = reason
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{action}{} ({shortcut})", self.terminal_label()));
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
            .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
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
            .when(total_tabs > 0 && self.terminal_available(), |el| {
                let manage_tip = format!(
                    "全部终端 · 运行中 {live_tabs}（共 {total_tabs} 个标签）"
                );
                let mut mgr_btn = h_flex()
                    .id("tuka-terminal-manage")
                    .accessibility_id("tuka.terminal.manage")
                    .role(Role::Button)
                    .aria_label("全部终端")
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
        let label = format!("在{}打开", self.terminal_label());
        Button::new(named_id(id.clone()))
            .accessibility_id(id)
            .accessibility_label(label.clone())
            .outline()
            .xsmall()
            .disabled(!valid)
            .tooltip(if valid {
                label
            } else {
                self.route().err().unwrap_or("启动目录不可用").to_owned()
            })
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
    pub(super) fn show_terminal(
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
        let active_is_terminal =
            self.right_wb.workbench_open && self.right_wb.active_terminal_tab_id().is_some();

        // Keep Cmd+J muscle memory: if right workbench is currently showing a terminal tab, collapse it.
        if active_is_terminal && !new && path.is_none() {
            if let Some(l) = m.borrow_mut().layouts.get_mut(&g) {
                l.expanded = false;
            }
            self.right_wb.workbench_open = false;
            self.right_wb.workbench_expanded = false;
            self.right_wb.clear_selection_tracker();
            self.sync_inspector_visible_compat();
            self.terminal.detach(cx);
            self.terminal.focus = None;
            self.composer_input.focus_handle(cx).focus(w, cx);
            cx.notify();
            return;
        }

        let opened_session: Option<(u64, String)> = {
            let mut mgr = m.borrow_mut();
            if new || mgr.active(&g).is_none() {
                let Some((cwd, dir)) = r
                    .dirs
                    .iter()
                    .find(|(p, _)| path.as_ref().is_none_or(|d| p == d))
                else {
                    return;
                };
                let opened = match (dir, &self.api.remote) {
                    #[cfg(feature = "timeline-bench")]
                    (Some(dir), None) if self.terminal.replay => mgr
                        .open_local(g.clone(), dir.clone())
                        .inspect(|s| s.fixture()),
                    (Some(dir), None) if self.api.is_managed_local() => {
                        mgr.open_local(g.clone(), dir.clone())
                    }
                    (None, Some(remote)) => mgr.open_target(
                        g.clone(),
                        terminal::LaunchTarget::Remote {
                            api: self.api.clone(),
                            rt: self.rt.clone(),
                            instance_id: self.api.remote_id().to_owned(),
                            instance_label: remote.profile.name.clone(),
                            cwd: cwd.clone(),
                            platform: self.api.caps().platform,
                            project_id: self.selected_project.clone(),
                            session_id: self.current_vm.session_id.clone(),
                        },
                    ),
                    _ => return,
                };
                match opened {
                    Ok(s) => {
                        if let Some((d, _)) = self.terminal.drafts.get_mut(&key) {
                            d.target = Some(s.id);
                        }
                        Some((s.id, tab_display_label(&s)))
                    }
                    Err(e) => {
                        self.terminal.manage = true;
                        self.set_banner(e, true, cx);
                        None
                    }
                }
            } else {
                let s = mgr.active(&g).unwrap();
                mgr.layouts.entry(g.clone()).or_default().expanded = true;
                Some((s.id, tab_display_label(&s)))
            }
        };

        if let Some((sid, title)) = opened_session {
            self.open_terminal_workbench_tab(sid, title, cx);
            // Opening a tab at capacity may have evicted an old exit screen.
            self.prune_closed_terminals(cx);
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
            self.remove_terminal_workbench_tab(id, w, cx);
            cx.notify();
            cx.spawn(async move |owner, cx| {
                while !s.finished_closing() {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(50))
                        .await;
                }
                m.borrow_mut().reap();
                let _ = owner.update(cx, |_, cx| cx.notify());
            })
            .detach();
            return;
        }
        let choice = w.prompt(
            PromptLevel::Warning,
            "关闭将结束此终端及其中运行的程序",
            Some(&format!(
                "{} · {} · 启动目录 {}",
                s.instance_label(),
                s.name(),
                s.cwd()
            )),
            // Use PromptButton variants explicitly: string literals only recognize English
            // "cancel", leaving Chinese "取消" with AppKit's default Return (\r) and accent color.
            &[PromptButton::ok("关闭终端"), PromptButton::cancel("取消")],
            cx,
        );
        cx.spawn_in(w, async move |owner, cx| {
            if choice.await == Ok(0) {
                let _ = owner.update_in(cx, |t, w, cx| {
                    m.borrow_mut().close(id);
                    for (d, _) in t.terminal.drafts.values_mut() {
                        if d.target == Some(id) {
                            d.target = None
                        }
                    }
                    t.remove_terminal_workbench_tab(id, w, cx);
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
        // Defer commands that can mutate tabs or detach/update the active terminal View
        // so View::key finishes and releases its GPUI entity update lease first (avoids re-entrancy panic).
        let owner = cx.weak_entity();
        match command {
            Command::Close => {
                w.defer(cx, move |w, cx| {
                    let _ = owner.update(cx, |t, cx| t.close_terminal(id, w, cx));
                });
            }
            Command::Clear => {
                if let Some(s) = m.borrow().get(id) {
                    s.clear_screen_and_history();
                }
            }
            Command::SelectTab(index) => {
                w.defer(cx, move |_, cx| {
                    let _ = owner.update(cx, |t, cx| t.select_terminal_tab(index, cx));
                });
            }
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
        tabs.sort_by_key(|s| (s.is_remote(), s.group.0.clone(), s.group.1.clone(), s.id));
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
                    .child("当前没有终端"),
            );
        } else {
            let mut group = None;
            let mut instance = None;
            for s in &tabs {
                if instance != Some(s.instance_id()) {
                    instance = Some(s.instance_id());
                    let label = if s.is_remote() {
                        format!("远程 · {}", s.instance_label())
                    } else {
                        "本机".into()
                    };
                    body = body.child(div().px_2().pt_2().text_sm().font_semibold().child(label));
                }
                let id = s.id;
                if group.as_ref() != Some(&s.group) {
                    group = Some(s.group.clone());
                    let count = tabs.iter().filter(|t| t.group == s.group).count();
                    let is_current = current_group.as_ref() == Some(&s.group);
                    let group_path = if s.is_remote() {
                        s.group.1.clone()
                    } else {
                        abbreviate_home(&s.group.1)
                    };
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
                let dir_short = s.display_cwd();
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
                            let picked = {
                                let mut m = m.borrow_mut();
                                if let Some(s) =
                                    m.get(id).filter(|s| !s.closed() && s.group == g)
                                {
                                    let title = tab_display_label(&s);
                                    let l = m.layouts.entry(g).or_default();
                                    l.expanded = true;
                                    l.active = Some(id);
                                    t.terminal.manage = false;
                                    if let Some((d, _)) = t.terminal.drafts.get_mut(&key) {
                                        d.target = Some(id);
                                    }
                                    Some((id, title))
                                } else {
                                    None
                                }
                            };
                            if let Some((id, title)) = picked {
                                t.open_terminal_workbench_tab(id, title, cx);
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
                                    .child("全部终端"),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(4.))
                                    .bg(theme.secondary.opacity(0.65))
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("运行中 {live_total}")),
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
    /// Renders a single native PTY terminal inside the Right Workbench (full height).
    pub(super) fn render_terminal_tab_body(
        &mut self,
        session_id: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let sidebar_bg = theme.sidebar;
        let bg = theme.background;
        let fg = theme.foreground;
        let muted_fg = theme.muted_foreground;

        let Some(m) = Self::manager(cx) else {
            return div().flex_1().into_any_element();
        };
        // Keep the existing screen visible while the instance is offline.
        // Creation and input still pass through route() and Session::enqueue.
        let route_group = self.current_terminal_route().map(|r| r.group.clone());
        let session = m.borrow().get(session_id).filter(|s| {
            !s.closed()
                && s.is_remote() == self.api.remote.is_some()
                && route_group.as_ref().is_some_and(|g| &s.group == g)
        });
        let staged_key = route_group.as_ref().map(|g| self.draft_key(g));
        let staged = staged_key
            .as_ref()
            .is_some_and(|k| self.terminal.drafts.contains_key(k));
        let label = self.terminal_label();

        let area = self.terminal.area.clone();
        let mut panel = v_flex()
            .id("terminal-panel")
            .accessibility_id("tuka.terminal.panel")
            .role(Role::Group)
            .aria_label(label)
            .key_context("TerminalPanel")
            .on_key_down(cx.listener(Self::terminal_panel_shortcut))
            .relative()
            .flex_1()
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .bg(bg)
            .child(
                canvas(
                    move |b, _, _| {
                        area.set(b);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            );

        if let Some(s) = session {
            let status = s.status();
            if status == Status::Reconnecting {
                let reconnect = s.clone();
                panel = panel.child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .bg(theme.warning.opacity(0.2))
                        .text_color(fg)
                        .text_xs()
                        .child("远程终端重连中，已暂停输入")
                        .child(
                            button("reconnect", "立即重连")
                                .outline()
                                .on_click(move |_, _, _| reconnect.trigger_reconnect()),
                        ),
                );
            } else if !status.live() {
                let path = self
                    .route()
                    .ok()
                    .and_then(|r| {
                        r.dirs.iter().find(|(raw, dir)| {
                            dir.as_ref()
                                .map_or(raw == s.cwd(), |p| p == Path::new(s.cwd()))
                        })
                    })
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
                                        m.borrow_mut().close(id);
                                    }
                                    t.remove_terminal_workbench_tab(id, w, cx);
                                    t.show_terminal(path.clone(), true, w, cx);
                                })),
                        ),
                );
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
            );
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
                    .child(if m.borrow().get(session_id).is_some_and(|s| !s.closed()) {
                        "正在等待工作区连接"
                    } else {
                        "此终端会话已关闭"
                    }),
            );
        }
        if staged
            && let Some(key) = staged_key
        {
            panel = panel.child(self.stage_bar(key, cx));
        }
        panel.into_any_element()
    }

    pub(super) fn with_terminal(
        &mut self,
        chat: gpui::AnyElement,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // Terminal now lives inside the Right Workbench; only render the optional
        // global terminal manager popover overlay here when toggled open.
        if self.terminal.manage
            && self.terminal_available()
            && let Some(m) = Self::manager(cx)
        {
            let popover = self.render_terminal_manager_popover(&m, cx);
            return v_flex()
                .relative()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(div().flex_1().min_h_0().w_full().overflow_hidden().child(chat))
                .child(popover)
                .into_any_element();
        }
        chat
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
        self.stage_callback_for(&self.current_vm.session_id, cx)
    }

    pub(super) fn stage_callback_for(
        &self,
        sid: &str,
        cx: &Context<Self>,
    ) -> Option<StageCallback> {
        let sid = sid.to_owned();
        if !self.terminal_available() {
            return None;
        }
        let owner = cx.weak_entity();
        let source = self.terminal_source();
        Some(Rc::new(move |payload, w, cx| {
            let _ = owner.update(cx, |t, cx| {
                if source == t.terminal_source() {
                    t.stage(&sid, payload, false, w, cx)
                }
            });
        }))
    }
    fn stage(
        &mut self,
        sid: &str,
        payload: Stage,
        replace: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                &[PromptButton::ok("替换"), PromptButton::cancel("取消")],
                cx,
            );
            let source = self.terminal_source();
            let sid = sid.to_owned();
            cx.spawn_in(w, async move |owner, cx| {
                if choice.await == Ok(0) {
                    let _ = owner.update_in(cx, |t, w, cx| {
                        if source == t.terminal_source() {
                            t.stage(&sid, payload, true, w, cx)
                        }
                    });
                }
            })
            .detach();
            return;
        }
        let Some(vm) = self.chat_vm(sid) else {
            return;
        };
        let (source, text) = match payload {
            Stage::Tool(inv, call, text) => {
                let Some(args) = vm
                    .tool_call(&inv, &call)
                    .filter(|t| t.name == "shell" && t.completed && !t.is_interrupted_result())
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
                let Some(TurnSegment::Text(doc)) = vm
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
        let (target, open_info) = {
            let mut m = m.borrow_mut();
            m.layouts.entry(r.group.clone()).or_default().expanded = true;
            if let Some(s) = m.active(&r.group) {
                (Some(s.id), Some((s.id, tab_display_label(&s))))
            } else {
                (None, None)
            }
        };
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
        if let Some((sid, title)) = open_info {
            self.open_terminal_workbench_tab(sid, title, cx);
        } else {
            self.show_terminal(None, true, w, cx);
        }
        // Opening a tab normally focuses the grid on its next render. Keep typing in the preview.
        self.terminal.focus = None;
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
                    "{} · {} · {}",
                    s.instance_label(),
                    s.name(),
                    s.display_cwd()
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
        let (mode, epoch) = match s.paste_mode(staged) {
            Ok(value) => value,
            Err(e) => return self.set_banner(e, true, cx),
        };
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
                &[PromptButton::ok("粘入"), PromptButton::cancel("取消")],
                cx,
            )
        });
        cx.spawn_in(w, async move |owner, cx| {
            if let Some(confirm) = confirm
                && confirm.await != Ok(0)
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
                // Removing a focused preview also drops its focus handle.
                let terminal_focused = t.terminal_focused(w, cx);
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
                    && terminal_focused
                {
                    v.read(cx).focus.clone().focus(w, cx)
                }
            });
        })
        .detach()
    }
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
    fn replay_terminal_workspace(&mut self, project: &str, cx: &mut Context<Self>) {
        // Mirror refresh_workspace, substituting only the offline directory lookup.
        self.selected_project = project.into();
        self.view_epoch += 1;
        assert!(self.route().is_err());
        self.terminal.route = None;
        self.terminal.detach(cx);
        self.context_request += 1;
        let route = Route {
            source: self.terminal_source(),
            group: Group("fixture".into(), project.into()),
            dirs: vec![(project.into(), Some(project.into()))],
        };
        self.apply_terminal_route(Some(route), cx);
    }
    pub(crate) fn verify_workbench_tab_switching(app: &Entity<Self>, w: &mut Window, cx: &mut App) {
        use right_workbench::WorkbenchTabKind::{Context, NewTab, Terminal};

        let session_id = app.read(cx).right_wb.active_terminal_tab_id().unwrap();
        app.update(cx, |t, cx| {
            t.open_context_workbench_tab(cx);
            t.open_new_workbench_tab(w, cx);
        });
        w.refresh();
        w.draw(cx).clear(cx);
        // Exercise real hit testing on the strip, then restore the original
        // order for the keyboard, focus and terminal lifecycle checks below.
        let strip = app.read(cx).right_wb.tab_bar_scroll.clone();
        for (from, target, after) in [(1, 2, true), (2, 1, false)] {
            use gpui::{MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
            let start = strip.bounds_for_item(from).unwrap().center() + strip.offset();
            let bounds = strip.bounds_for_item(target).unwrap();
            let end = bounds.center() + strip.offset()
                + gpui::point(if after { px(6.) } else { px(-6.) }, px(0.));
            w.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                position: start,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }), cx);
            for position in [start + gpui::point(px(6.), px(0.)), end] {
                w.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: Some(MouseButton::Left),
                    ..Default::default()
                }), cx);
                w.draw(cx).clear(cx);
            }
            assert!(cx.has_active_drag(), "workbench tab drag did not start");
            w.dispatch_event(PlatformInput::MouseUp(MouseUpEvent {
                position: end,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }), cx);
            w.refresh();
            w.draw(cx).clear(cx);
            let wb = &app.read(cx).right_wb;
            assert_eq!(wb.tabs[target].kind, Context);
            assert_eq!(wb.active_tab().unwrap().kind, NewTab);
            assert_eq!(wb.tabs[0].kind, Terminal { session_id });
        }
        let mut press = |key, expected| {
            w.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
            w.refresh();
            w.draw(cx).clear(cx);
            let t = app.read(cx);
            assert_eq!(t.right_wb.active_tab().unwrap().kind, expected, "{key}");
            if matches!(expected, Terminal { .. }) {
                assert!(t.replay_terminal_view().read(cx).focus.is_focused(w));
            }
        };
        press("ctrl-tab", Terminal { session_id });
        press("ctrl-shift-tab", NewTab);
        press("ctrl-shift-tab", Context);
        press("ctrl-shift-tab", Terminal { session_id });
        press("ctrl-tab", Context);
        press("ctrl-tab", NewTab);
        #[cfg(windows)]
        {
            press("ctrl-1", Terminal { session_id });
            press("ctrl-shift-w", Terminal { session_id });
            press("ctrl-2", Context);
            press("ctrl-8", Context);
            press("ctrl-9", NewTab);
            press("ctrl-shift-]", Terminal { session_id });
            press("ctrl-shift-[", NewTab);
            press("ctrl-}", Terminal { session_id });
            press("ctrl-{", NewTab);
        }
        press("ctrl-w", Context);
        press("ctrl-w", Terminal { session_id });
        #[cfg(windows)]
        {
            // Open a fixture without retargeting the staged paste on the original terminal.
            app.update(cx, |t, cx| {
                let group = t.route().unwrap().group.clone();
                let extra = Self::manager(cx)
                    .unwrap()
                    .borrow_mut()
                    .open(group, "workspace-a".into())
                    .unwrap();
                extra.fixture();
                t.open_terminal_workbench_tab(extra.id, tab_display_label(&extra), cx);
            });
            w.refresh();
            w.draw(cx).clear(cx);
            let grid = app.read(cx).replay_terminal_view();
            assert_ne!(grid.read(cx).session.id, session_id);
            assert!(grid.read(cx).focus.is_focused(w));
            w.dispatch_keystroke(gpui::Keystroke::parse("ctrl-w").unwrap(), cx);
            w.refresh();
            w.draw(cx).clear(cx);
            assert!(grid.read(cx).session.closed());
            assert_eq!(
                app.read(cx).right_wb.active_terminal_tab_id(),
                Some(session_id)
            );
        }
    }
    pub(crate) fn verify_terminal(&mut self, phase: u8, w: &mut Window, cx: &mut Context<Self>) {
        let group = Group("fixture".into(), "workspace-a".into());
        if phase == 0 {
            assert!(!self.terminal_available() && !cx.has_global::<MainWindowHost>());
            cx.set_global(ReplayManager(Default::default()));
            self.terminal.replay = true;
            self.verify_side_chat_parking(w, cx);
            self.replay_terminal_workspace("workspace-a", cx);
            self.composer_session = self.current_composer_key();
            self.replay_edit("已有草稿", w, cx);
            let ev=serde_json::from_value(json!({"id":"fixture-terminal","author":"assistant","invocationId":"terminal","parts":[{"type":"text","text":"```sh\necho ok\n```\n"}]})).unwrap();
            self.current_vm.apply_event(&ev);
            assert!(!self.terminal.drafts.contains_key(&self.draft_key(&group)));
            cx.notify();
            return;
        }
        let m = Self::manager(cx).unwrap();
        let key = self.draft_key(&group);
        let s = m.borrow().active(&group).expect("staged terminal");
        if phase == 1 {
            assert_eq!(
                self.terminal.drafts[&key].1.read(cx).value().as_ref(),
                "echo ok\n"
            );
            assert_eq!(m.borrow().tabs.len(), 1);
            assert_eq!(self.right_wb.active_terminal_tab_id(), Some(s.id));
            assert_eq!(self.terminal.drafts[&key].0.target, Some(s.id));
            assert!(self.terminal.drafts[&key].1.focus_handle(cx).is_focused(w));
            assert!(s.take_fixture_input().is_none());
            // Deliberately leave the editor for the grid input and accessibility probes.
            self.replay_terminal_view()
                .read(cx)
                .focus
                .clone()
                .focus(w, cx);
            return;
        }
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
                let mut lock = s.grid.lock().unwrap();
                let e = lock.as_mut().unwrap();
                let start = e.term.history_size() * e.size.cols as usize;
                e.term.select(1, start, start + 4);
                drop(lock);
                self.quote_terminal(s.id, w, cx);
                assert!(self.replay_draft(cx).0.starts_with("已有草稿\n\n> READY"));
                assert!(self.replay_composer_focused(w, cx));
                assert!(!m.borrow().layouts[&group].maximized);
            }
            4 => {
                self.paste_terminal(s.id, "echo ok\n".into(), true, w, cx);
                self.replay_terminal_workspace("workspace-b", cx);
                crate::ui::chat_view::bench::TERMINAL_RENDERS.set(0);
                s.fixture_hidden_output();
                assert!(!self.terminal.drafts.contains_key(&self.draft_key(&group)));
            }
            5 => {
                let hidden = crate::ui::chat_view::bench::TERMINAL_RENDERS.get();
                assert_eq!(hidden, 0, "unmounted grid refreshed");
                println!("terminal-hidden: renders={hidden}");
                assert!(s.take_fixture_input().is_none());
                assert!(self.terminal.view.is_none());
                assert!(self.right_wb.active_terminal_tab_id().is_none());
                self.replay_terminal_workspace("workspace-a", cx);
            }
            6 => {
                assert!(
                    self.replay_terminal_view()
                        .read(cx)
                        .frame_contains("HIDDEN-TAIL")
                );
                assert!(self.right_wb.workbench_open && self.inspector_visible);
                assert_eq!(self.right_wb.active_terminal_tab_id(), Some(s.id));
                assert_eq!(m.borrow().tabs.len(), 1);
                assert!(self.replay_composer_focused(w, cx));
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
                assert!(
                    self.replay_terminal_view()
                        .read(cx)
                        .frame_contains("END-OF-BURST")
                );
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
                        background_status: None,
                        edit_preview: Default::default(),
                    });
                // Same tool IDs, distinct commands. Validate against the originating
                // side chat and preserve both the main draft and the terminal input.
                self.open_new_side_chat(None, w, cx);
                let draft = self.right_wb.active_side_chat_key().unwrap();
                let sid = "fixture-side";
                let mut side = self.right_wb.side_chat_tabs.remove(&draft).unwrap();
                side.key = sid.into();
                side.session_id = Some(sid.into());
                side.vm.session_id = sid.into();
                side.vm.apply_event(&serde_json::from_value(json!({
                    "id":"side-event", "invocationId":"terminal", "author":"assistant",
                    "parts":[
                        {"type":"tool_call","name":"shell","callId":"fixture-shell","args":{"command":"echo side"}},
                        {"type":"tool_result","name":"shell","callId":"fixture-shell","result":{"exit_code":0}},
                        {"type":"tool_call","name":"write_artifact","callId":"plan","args":{"title":"Side plan","content":"# Side"}},
                        {"type":"tool_result","name":"write_artifact","callId":"plan","result":{"artifact_id":"side-plan","revision":1}}
                    ]
                })).unwrap());
                let plan = side.vm.work_artifacts().latest_plan().unwrap().key.clone();
                self.right_wb.side_chat_tabs.insert(sid.into(), side);
                self.right_wb.rekey_side_chat(&draft, sid);
                self.handle_work_action(sid, work_panel::WorkAction::Read, &plan, w, cx);
                self.sync_work_overlays(w, cx);
                assert!(self.work_reader(w, cx).is_some());
                self.handle_work_action(sid, work_panel::WorkAction::Revise, &plan, w, cx);
                assert!(!self.work_reader_open());
                assert!(
                    self.right_wb.side_chat_tabs[sid]
                        .composer
                        .focus_handle(cx)
                        .is_focused(w)
                );
                assert!(self.replay_draft(cx).0.starts_with("已有草稿"));
                for (text, expected) in [("echo from-tool", false), ("echo side", true)] {
                    self.stage(
                        sid,
                        Stage::Tool("terminal".into(), "fixture-shell".into(), text.into()),
                        false,
                        w,
                        cx,
                    );
                    assert_eq!(self.terminal.drafts.contains_key(&key), expected);
                }
                assert_eq!(
                    self.terminal.drafts[&key].1.read(cx).value().as_ref(),
                    "echo side"
                );
                assert!(s.take_fixture_input().is_none());
                self.terminal.drafts.clear();
                self.right_wb.purge_side_chat(sid);
                let main_sid = self.current_vm.session_id.clone();
                for (text, expected) in [("not a command", false), ("echo from-tool", true)] {
                    self.stage(
                        &main_sid,
                        Stage::Tool("terminal".into(), "fixture-shell".into(), text.into()),
                        false,
                        w,
                        cx,
                    );
                    assert_eq!(self.terminal.drafts.contains_key(&key), expected);
                }
                let parked = self.terminal.park(cx);
                assert_eq!(m.borrow().tabs.len(), 1);
                assert_eq!(self.right_wb.active_terminal_tab_id(), Some(s.id));
                assert_eq!(self.terminal.drafts[&key].0.target, Some(s.id));
                self.terminal.drafts.clear();
                self.terminal.restore(parked, w, cx);
                assert_eq!(
                    self.terminal.drafts[&key].1.read(cx).value().as_ref(),
                    "echo from-tool"
                );
                assert!(s.take_fixture_input().is_none());
                // A user-collapsed workbench must stay closed on the same trip.
                self.toggle_workbench(w, cx);
                assert!(!self.right_wb.workbench_open);
                self.replay_terminal_workspace("workspace-b", cx);
                self.replay_terminal_workspace("workspace-a", cx);
                assert_eq!(self.right_wb.active_terminal_tab_id(), Some(s.id));
                assert!(!self.right_wb.workbench_open && self.terminal.view.is_none());
                self.terminal.detach(cx);
                m.borrow_mut().close(s.id);
                assert!(m.borrow().tabs.is_empty());
            }
            _ => unreachable!(),
        };
        cx.notify()
    }
}
