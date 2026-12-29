use super::*;
use gpui::{Anchor, Bounds, Edges, MouseDownEvent, Pixels, anchored, deferred, point};
use gpui_component::ActiveTheme;
use std::cell::Cell;
use std::ops::Range;

const SLASH_MENU_GAP_PX: f32 = 8.;
const SLASH_MENU_MAX_HEIGHT_PX: f32 = 288.;
const SLASH_MENU_MIN_HEIGHT_PX: f32 = 120.;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SlashTrigger {
    /// Byte range in composer text covering `/<token>`.
    pub(super) range: Range<usize>,
    /// Text between `/` and the cursor (used for filtering).
    pub(super) query: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SlashCommandKind {
    Plan,
    Coding,
    SideChat,
    Compact,
    Skill { name: String, path: String },
}

#[derive(Debug, Clone)]
pub(super) struct SlashCommandItem {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) description: String,
    pub(super) icon: IconName,
    pub(super) kind: SlashCommandKind,
    pub(super) disabled: bool,
    pub(super) disabled_reason: Option<String>,
    pub(super) badge: Option<String>,
    pub(super) badge_accent: bool,
    pub(super) is_skill: bool,
}

pub(super) struct SlashCommandMenu {
    pub(super) selected_id: Option<String>,
    pub(super) dismissed_query: Option<String>,
    pub(super) scroll: ScrollHandle,
    pub(super) composer_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl Default for SlashCommandMenu {
    fn default() -> Self {
        Self {
            selected_id: None,
            dismissed_query: None,
            scroll: ScrollHandle::new(),
            composer_bounds: Rc::new(Cell::new(Bounds::default())),
        }
    }
}

impl SlashCommandMenu {
    pub(super) fn reset(&mut self) {
        self.selected_id = None;
        self.dismissed_query = None;
    }
}

#[derive(Debug, Clone)]
pub(super) struct SlashContextSnapshot {
    pub(super) plan_mode: bool,
    pub(super) session_loading: bool,
    pub(super) has_active_session: bool,
    pub(super) allow_side_chat: bool,
    pub(super) can_compact: bool,
    pub(super) is_compacting: bool,
    pub(super) is_running: bool,
    pub(super) coding_model_badge: Option<String>,
}

/// Detects an active leading slash command token at the caret.
///
/// Only triggers when the composer starts with `/`, has a collapsed caret inside
/// that leading token, and the token contains no whitespace or second `/` (so
/// file paths such as `/Users/alice/...` do not keep the menu open).
pub(super) fn detect_slash_trigger(text: &str, selected_range: Range<usize>) -> Option<SlashTrigger> {
    if selected_range.start != selected_range.end {
        return None;
    }
    let cursor = selected_range.start.min(text.len());
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let prefix = &text[..cursor];
    let query = prefix.strip_prefix('/')?;
    if query.chars().any(|c| c.is_whitespace() || c == '/') {
        return None;
    }
    let after = &text[cursor..];
    let after_len = after.find(char::is_whitespace).unwrap_or(after.len());
    let rest_in_token = &after[..after_len];
    if rest_in_token.contains('/') {
        return None;
    }
    Some(SlashTrigger {
        range: 0..(cursor + after_len),
        query: query.to_string(),
    })
}

/// Computes the byte range to replace for a slash command token, consuming one
/// immediately following ASCII space when present.
pub(super) fn slash_replace_range(
    text: &str,
    range: Range<usize>,
    consume_following_space_only_at_start: bool,
) -> Range<usize> {
    let start = range.start.min(text.len());
    let mut end = range.end.min(text.len());
    if (!consume_following_space_only_at_start || start == 0)
        && text.get(end..end + 1) == Some(" ")
    {
        end += 1;
    }
    start..end
}

fn coding_edit(text: &str, range: Range<usize>, plan_mode: &mut bool) -> (Range<usize>, &'static str) {
    *plan_mode = false;
    (slash_replace_range(text, range, false), "/coding ")
}

/// Removes the slash command token (and one immediately following ASCII space)
/// while preserving any remaining user text.
#[cfg(test)]
pub(super) fn strip_slash_token(text: &str, range: Range<usize>) -> (String, usize) {
    let replace = slash_replace_range(text, range, true);
    let mut out = String::with_capacity(text.len().saturating_sub(replace.end - replace.start));
    out.push_str(&text[..replace.start]);
    out.push_str(&text[replace.end..]);
    let cursor = out.len();
    (out, cursor)
}

/// Formats Tuka's skill reference prefix inserted in place of a slash command token.
pub(super) fn format_skill_insertion(skill_name: &str, skill_path: &str) -> String {
    format!("请读取并使用技能 {skill_name} ({skill_path})：")
}

/// Replaces the slash command token with Tuka's skill reference prefix and places
/// the caret right after the colon so the user can immediately continue typing.
#[cfg(test)]
pub(super) fn replace_slash_with_skill(
    text: &str,
    range: Range<usize>,
    skill_name: &str,
    skill_path: &str,
) -> (String, usize) {
    let replace = slash_replace_range(text, range, false);
    let insertion = format_skill_insertion(skill_name, skill_path);
    let mut out = String::with_capacity(
        text.len().saturating_sub(replace.end - replace.start) + insertion.len(),
    );
    out.push_str(&text[..replace.start]);
    out.push_str(&insertion);
    let cursor = out.len();
    out.push_str(&text[replace.end..]);
    (out, cursor)
}

fn compact_skill_description(skill: &WorkspaceSkill) -> String {
    let collapsed = skill
        .description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if !collapsed.is_empty() {
        collapsed
    } else {
        abbreviate_home(&skill.path)
    }
}

fn match_rank(query_lower: &str, name: &str, description: &str, aliases: &[&str]) -> Option<u8> {
    if query_lower.is_empty() {
        return Some(0);
    }
    let name_lower = name.to_ascii_lowercase();
    if name_lower == query_lower {
        return Some(0);
    }
    if name_lower.starts_with(query_lower) {
        return Some(1);
    }
    if aliases.iter().any(|a| a.to_ascii_lowercase() == query_lower) {
        return Some(1);
    }
    if name_lower.contains(query_lower)
        || aliases
            .iter()
            .any(|a| a.to_ascii_lowercase().starts_with(query_lower))
    {
        return Some(2);
    }
    if aliases
        .iter()
        .any(|a| a.to_ascii_lowercase().contains(query_lower))
        || description.to_ascii_lowercase().contains(query_lower)
    {
        return Some(3);
    }
    None
}

pub(super) fn build_slash_commands(
    query: &str,
    ctx: SlashContextSnapshot,
    skills: &[WorkspaceSkill],
) -> Vec<SlashCommandItem> {
    let q = query.trim().to_ascii_lowercase();
    let mut scored: Vec<(u8, usize, SlashCommandItem)> = Vec::new();
    let mut order = 0usize;

    let plan_desc = if ctx.plan_mode {
        "退出计划模式，恢复默认自动执行"
    } else {
        "进入计划模式，仅调研并编写方案，不做实际变更"
    };
    if let Some(rank) = match_rank(
        &q,
        "plan",
        plan_desc,
        &["plan", "计划", "计划模式", "方案"],
    ) {
        scored.push((
            rank,
            order,
            SlashCommandItem {
                id: "builtin:plan".to_string(),
                name: "plan".to_string(),
                description: plan_desc.to_string(),
                icon: IconName::ListChecks,
                kind: SlashCommandKind::Plan,
                disabled: ctx.session_loading,
                disabled_reason: ctx
                    .session_loading
                    .then(|| "会话加载中，请稍候".to_string()),
                badge: ctx.plan_mode.then(|| "已开启".to_string()),
                badge_accent: ctx.plan_mode,
                is_skill: false,
            },
        ));
    }
    order += 1;

    if ctx.allow_side_chat {
        let btw_desc = "新建侧边对话，在不打断主对话的情况下随时提问";
        if let Some(rank) = match_rank(
            &q,
            "btw",
            btw_desc,
            &["btw", "side", "sidechat", "侧边", "侧边对话", "侧边会话"],
        ) {
            scored.push((
                rank,
                order,
                SlashCommandItem {
                    id: "builtin:btw".to_string(),
                    name: "btw".to_string(),
                    description: btw_desc.to_string(),
                    icon: IconName::MessageSquare,
                    kind: SlashCommandKind::SideChat,
                    disabled: !ctx.has_active_session,
                    disabled_reason: (!ctx.has_active_session)
                        .then(|| "请先在主会话发送至少一条消息后再新建侧边会话".to_string()),
                    badge: (!ctx.has_active_session).then(|| "需先有主会话".to_string()),
                    badge_accent: false,
                    is_skill: false,
                },
            ));
        }
    }
    order += 1;

    let compact_desc = "立即压缩当前对话上下文，总结历史以释放上下文窗口";
    if let Some(rank) = match_rank(
        &q,
        "compact",
        compact_desc,
        &["compact", "compress", "压缩", "压缩上下文", "上下文"],
    ) {
        let (badge, disabled_reason) = if ctx.is_compacting {
            (
                Some("压缩中…".to_string()),
                Some("当前会话正在压缩上下文，请稍候".to_string()),
            )
        } else if !ctx.has_active_session {
            (
                Some("暂无历史".to_string()),
                Some("当前会话暂无可压缩历史".to_string()),
            )
        } else if ctx.is_running {
            (
                Some("执行中".to_string()),
                Some("请等待当前任务结束后再压缩上下文".to_string()),
            )
        } else if !ctx.can_compact {
            (
                Some("暂不可用".to_string()),
                Some("当前会话暂无可压缩的原始内容".to_string()),
            )
        } else {
            (None, None)
        };
        scored.push((
            rank,
            order,
            SlashCommandItem {
                id: "builtin:compact".to_string(),
                name: "compact".to_string(),
                description: compact_desc.to_string(),
                icon: IconName::Layers,
                kind: SlashCommandKind::Compact,
                disabled: !ctx.can_compact,
                disabled_reason,
                badge,
                badge_accent: false,
                is_skill: false,
            },
        ));
    }
    order += 1;

    let coding_desc = "通过编码子代理异步实现编码任务";
    if let Some(rank) = match_rank(
        &q, "coding", coding_desc, &["coding", "code", "编码", "编程", "编码子代理"],
    ) {
        let has_badge = ctx.coding_model_badge.is_some();
        scored.push((rank, order, SlashCommandItem {
            id: "builtin:coding".into(),
            name: "coding".into(),
            description: coding_desc.into(),
            icon: IconName::Terminal,
            kind: SlashCommandKind::Coding,
            disabled: ctx.session_loading,
            disabled_reason: ctx.session_loading.then(|| "会话加载中，请稍候".into()),
            badge: ctx.coding_model_badge.clone(),
            badge_accent: has_badge,
            is_skill: false,
        }));
    }
    order += 1;

    for skill in skills {
        let desc = compact_skill_description(skill);
        if let Some(rank) = match_rank(&q, &skill.name, &desc, &["skill", "skills", "技能"]) {
            scored.push((
                rank,
                order,
                SlashCommandItem {
                    id: format!("skill:{}:{}", skill.name, skill.path),
                    name: skill.name.clone(),
                    description: desc,
                    icon: IconName::Sparkles,
                    kind: SlashCommandKind::Skill {
                        name: skill.name.clone(),
                        path: skill.path.clone(),
                    },
                    disabled: false,
                    disabled_reason: None,
                    badge: Some("技能".to_string()),
                    badge_accent: false,
                    is_skill: true,
                },
            ));
        }
        order += 1;
    }

    scored.sort_by_key(|(rank, idx, _)| (*rank, *idx));
    scored.into_iter().map(|(_, _, item)| item).collect()
}

pub(super) fn resolve_selected_index(
    items: &[SlashCommandItem],
    selected_id: Option<&str>,
) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    if let Some(id) = selected_id
        && let Some(pos) = items.iter().position(|item| item.id == id)
    {
        return Some(pos);
    }
    items
        .iter()
        .position(|item| !item.disabled)
        .or(Some(0))
}

pub(super) fn step_selection_index(
    items: &[SlashCommandItem],
    current: Option<usize>,
    delta: isize,
) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let len = items.len();
    let has_enabled = items.iter().any(|item| !item.disabled);
    let mut idx = current.unwrap_or(0).min(len - 1);
    for _ in 0..len {
        idx = if delta >= 0 {
            (idx + 1) % len
        } else if idx == 0 {
            len - 1
        } else {
            idx - 1
        };
        if !has_enabled || !items[idx].disabled {
            return Some(idx);
        }
    }
    Some(idx)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SlashTarget {
    Main,
    SideChat(String),
}

impl TukaApp {
    fn slash_context_snapshot(&self, target: &SlashTarget) -> SlashContextSnapshot {
        match target {
            SlashTarget::Main => {
                let sid = &self.current_vm.session_id;
                SlashContextSnapshot {
                    plan_mode: self.work.plan_mode,
                    session_loading: self.session_loading,
                    has_active_session: !sid.is_empty(),
                    allow_side_chat: true,
                    can_compact: self.can_compact_current_session(),
                    is_compacting: !sid.is_empty() && self.compacting_sessions.contains(sid),
                    is_running: self.current_vm.running
                        || (!sid.is_empty() && self.running_sessions.contains(sid)),
                    coding_model_badge: self.chat_models.coding_badge(),
                }
            }
            SlashTarget::SideChat(key) => {
                let st = self.right_wb.side_chat_tabs.get(key);
                let sid = st.and_then(|s| s.session_id.as_deref()).unwrap_or("");
                SlashContextSnapshot {
                    plan_mode: st.is_some_and(|s| s.plan_mode),
                    session_loading: st.is_some_and(|s| s.is_loading() || s.rolling_back()),
                    has_active_session: !sid.is_empty(),
                    allow_side_chat: false,
                    can_compact: self.can_compact_side_chat(key),
                    is_compacting: st.is_some_and(|s| s.is_compacting())
                        || (!sid.is_empty() && self.compacting_sessions.contains(sid)),
                    is_running: st.is_some_and(|s| s.vm.running),
                    coding_model_badge: self.chat_models.coding_badge(),
                }
            }
        }
    }

    fn slash_trigger_for_input(input: &Entity<TextareaState>, cx: &App) -> Option<SlashTrigger> {
        let state = input.read(cx);
        let value = state.value();
        let range = state.selected_range();
        detect_slash_trigger(value.as_ref(), range)
    }

    fn current_slash_trigger(&self, target: &SlashTarget, cx: &App) -> Option<SlashTrigger> {
        match target {
            SlashTarget::Main => Self::slash_trigger_for_input(&self.composer_input, cx),
            SlashTarget::SideChat(key) => self
                .right_wb
                .side_chat_tabs
                .get(key)
                .and_then(|st| Self::slash_trigger_for_input(&st.composer, cx)),
        }
    }

    fn slash_menu_for(&self, target: &SlashTarget) -> Option<&SlashCommandMenu> {
        match target {
            SlashTarget::Main => Some(&self.slash_menu),
            SlashTarget::SideChat(key) => self
                .right_wb
                .side_chat_tabs
                .get(key)
                .map(|st| &st.slash_menu),
        }
    }

    fn slash_menu_for_mut(&mut self, target: &SlashTarget) -> Option<&mut SlashCommandMenu> {
        match target {
            SlashTarget::Main => Some(&mut self.slash_menu),
            SlashTarget::SideChat(key) => self
                .right_wb
                .side_chat_tabs
                .get_mut(key)
                .map(|st| &mut st.slash_menu),
        }
    }

    fn slash_overlay_globals_allowed(&self, window: &mut Window, cx: &mut App) -> bool {
        self.active_page == ActivePage::Chat
            && !self.diff_fullscreen
            && self.image_viewer.is_none()
            && !self.search_visible
            && self.picker.is_none()
            && !self.instances.visible
            && !self.permission_guide_open
            && !self.work_reader_open()
            && !window.has_active_dialog(cx)
    }

    fn active_slash_target(&self, window: &mut Window, cx: &mut App) -> Option<SlashTarget> {
        if !self.slash_overlay_globals_allowed(window, cx) {
            return None;
        }
        if !self
            .pending_questions
            .contains_key(&self.current_vm.session_id)
            && self.composer_input.focus_handle(cx).is_focused(window)
        {
            return Some(SlashTarget::Main);
        }
        if self.right_wb.workbench_open
            && let Some(key) = self.right_wb.active_side_chat_key()
            && let Some(st) = self.right_wb.side_chat_tabs.get(&key)
            && !st.rolling_back()
            && !self.pending_questions.contains_key(&st.key)
            && st.composer.focus_handle(cx).is_focused(window)
        {
            return Some(SlashTarget::SideChat(key));
        }
        None
    }

    fn active_slash_menu(
        &self,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<(SlashTarget, SlashTrigger, Vec<SlashCommandItem>, usize)> {
        let target = self.active_slash_target(window, cx)?;
        let menu = self.slash_menu_for(&target)?;
        let trigger = self.current_slash_trigger(&target, cx)?;
        if menu.dismissed_query.as_deref() == Some(trigger.query.as_str()) {
            return None;
        }
        let items = build_slash_commands(
            &trigger.query,
            self.slash_context_snapshot(&target),
            &self.workspace.context.skills,
        );
        let selected = resolve_selected_index(&items, menu.selected_id.as_deref())?;
        Some((target, trigger, items, selected))
    }

    pub(super) fn slash_menu_is_open(&self, window: &mut Window, cx: &mut App) -> bool {
        self.active_slash_menu(window, cx).is_some()
    }

    pub(super) fn slash_menu_is_open_for_side(
        &self,
        key: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        matches!(
            self.active_slash_menu(window, cx),
            Some((SlashTarget::SideChat(ref k), _, _, _)) if k == key
        )
    }

    pub(super) fn on_composer_input_changed(&mut self, cx: &mut Context<Self>) {
        match Self::slash_trigger_for_input(&self.composer_input, cx) {
            Some(trigger) => {
                if self.slash_menu.dismissed_query.as_deref() != Some(trigger.query.as_str()) {
                    self.slash_menu.dismissed_query = None;
                }
            }
            None => {
                self.slash_menu.reset();
            }
        }
    }

    pub(super) fn on_side_chat_composer_changed(&mut self, key: &str, cx: &mut Context<Self>) {
        let trigger = self
            .right_wb
            .side_chat_tabs
            .get(key)
            .and_then(|st| Self::slash_trigger_for_input(&st.composer, cx));
        if let Some(st) = self.right_wb.side_chat_tabs.get_mut(key) {
            match trigger {
                Some(trigger) => {
                    if st.slash_menu.dismissed_query.as_deref() != Some(trigger.query.as_str()) {
                        st.slash_menu.dismissed_query = None;
                    }
                }
                None => {
                    st.slash_menu.reset();
                }
            }
        }
    }

    pub(super) fn dismiss_slash_menu_if_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((target, trigger, _, _)) = self.active_slash_menu(window, cx) else {
            return false;
        };
        if let Some(menu) = self.slash_menu_for_mut(&target) {
            menu.dismissed_query = Some(trigger.query);
        }
        cx.notify();
        true
    }

    pub(super) fn move_slash_selection(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((target, _, items, current)) = self.active_slash_menu(window, cx) else {
            return false;
        };
        if let Some(next) = step_selection_index(&items, Some(current), delta) {
            if let Some(menu) = self.slash_menu_for_mut(&target) {
                menu.selected_id = Some(items[next].id.clone());
                menu.scroll.scroll_to_item(next);
            }
            cx.notify();
        }
        true
    }

    pub(super) fn execute_selected_slash_command(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((target, trigger, items, selected)) = self.active_slash_menu(window, cx) else {
            return false;
        };
        let Some(item) = items.get(selected).cloned() else {
            return false;
        };
        self.execute_slash_command(target, trigger, item, window, cx);
        true
    }

    fn execute_slash_command(
        &mut self,
        target: SlashTarget,
        trigger: SlashTrigger,
        item: SlashCommandItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if item.disabled {
            if let Some(reason) = item.disabled_reason {
                self.set_banner(reason, false, cx);
            }
            if let Some(menu) = self.slash_menu_for_mut(&target) {
                menu.dismissed_query = Some(trigger.query);
            }
            cx.notify();
            return;
        }
        let composer = match &target {
            SlashTarget::Main => self.composer_input.clone(),
            SlashTarget::SideChat(key) => {
                let Some(st) = self.right_wb.side_chat_tabs.get(key) else {
                    return;
                };
                st.composer.clone()
            }
        };
        let current_text = composer.read(cx).value().to_string();
        match item.kind {
            SlashCommandKind::Coding => {
                let mut plan_mode = match &target {
                    SlashTarget::Main => self.work.plan_mode,
                    SlashTarget::SideChat(key) => self
                        .right_wb
                        .side_chat_tabs
                        .get(key)
                        .is_some_and(|st| st.plan_mode),
                };
                let (range, insertion) = coding_edit(&current_text, trigger.range, &mut plan_mode);
                match &target {
                    SlashTarget::Main => self.work.plan_mode = plan_mode,
                    SlashTarget::SideChat(key) => {
                        if let Some(st) = self.right_wb.side_chat_tabs.get_mut(key) {
                            st.plan_mode = plan_mode;
                        }
                    }
                }
                composer.update(cx, |s, cx| {
                    s.set_selected_range(range, cx);
                    s.replace(insertion, window, cx);
                    let end = s.value().len();
                    s.set_selected_range(end..end, cx);
                });
                if let Some(menu) = self.slash_menu_for_mut(&target) {
                    menu.reset();
                }
                composer.focus_handle(cx).focus(window, cx);
                cx.notify();
            }
            SlashCommandKind::Plan => {
                let replace_range = slash_replace_range(&current_text, trigger.range, true);
                composer.update(cx, |s, cx| {
                    s.set_selected_range(replace_range, cx);
                    s.replace("", window, cx);
                    let end = s.value().len();
                    s.set_selected_range(end..end, cx);
                });
                match &target {
                    SlashTarget::Main => self.work.plan_mode = !self.work.plan_mode,
                    SlashTarget::SideChat(key) => {
                        if let Some(st) = self.right_wb.side_chat_tabs.get_mut(key) {
                            st.plan_mode = !st.plan_mode;
                        }
                    }
                }
                if let Some(menu) = self.slash_menu_for_mut(&target) {
                    menu.reset();
                }
                composer.focus_handle(cx).focus(window, cx);
                cx.notify();
            }
            SlashCommandKind::SideChat => {
                let replace_range = slash_replace_range(&current_text, trigger.range, true);
                composer.update(cx, |s, cx| {
                    s.set_selected_range(replace_range, cx);
                    s.replace("", window, cx);
                    let end = s.value().len();
                    s.set_selected_range(end..end, cx);
                });
                if let Some(menu) = self.slash_menu_for_mut(&target) {
                    menu.reset();
                }
                self.open_new_side_chat(None, window, cx);
            }
            SlashCommandKind::Compact => {
                let replace_range = slash_replace_range(&current_text, trigger.range, true);
                composer.update(cx, |s, cx| {
                    s.set_selected_range(replace_range, cx);
                    s.replace("", window, cx);
                    let end = s.value().len();
                    s.set_selected_range(end..end, cx);
                });
                if let Some(menu) = self.slash_menu_for_mut(&target) {
                    menu.reset();
                }
                match &target {
                    SlashTarget::Main => self.trigger_manual_compaction(cx),
                    SlashTarget::SideChat(key) => self.trigger_side_chat_compaction(key.clone(), cx),
                }
                composer.focus_handle(cx).focus(window, cx);
            }
            SlashCommandKind::Skill { name, path } => {
                let replace_range = slash_replace_range(&current_text, trigger.range, false);
                let insertion = format_skill_insertion(&name, &path);
                composer.update(cx, |s, cx| {
                    s.set_selected_range(replace_range, cx);
                    s.replace(insertion, window, cx);
                });
                if let Some(menu) = self.slash_menu_for_mut(&target) {
                    menu.reset();
                }
                composer.focus_handle(cx).focus(window, cx);
                cx.notify();
            }
        }
    }

    pub(super) fn render_slash_command_menu(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let (target, trigger, items, selected_idx) = self.active_slash_menu(window, cx)?;
        let menu_state = self.slash_menu_for(&target)?;
        let bounds = menu_state.composer_bounds.get();
        if bounds.size.width <= px(1.) {
            return None;
        }
        let scroll = menu_state.scroll.clone();
        let composer_bounds = menu_state.composer_bounds.clone();

        let theme = cx.theme();
        let is_dark = self.is_dark;
        let card_bg = crate::ui::theme::composer_card_bg(is_dark);
        let border_color = crate::ui::theme::subtle_card_border(is_dark);
        let selected_bg = if is_dark {
            theme.secondary.opacity(0.9)
        } else {
            theme.secondary.opacity(0.95)
        };
        let hover_bg = theme.secondary.opacity(0.55);
        let max_h = (bounds.origin.y - px(24.))
            .clamp(px(SLASH_MENU_MIN_HEIGHT_PX), px(SLASH_MENU_MAX_HEIGHT_PX));
        let first_skill_idx = items.iter().position(|it| it.is_skill);
        let has_builtin = items.iter().any(|it| !it.is_skill);

        let mut list = v_flex()
            .id("slash-command-list")
            .accessibility_id("tuka.chat.slash-menu.list")
            .role(Role::List)
            .aria_label("斜杠快捷命令列表")
            .w_full()
            .max_h(max_h)
            .py_1p5()
            .overflow_y_scroll()
            .track_scroll(&scroll);

        for (idx, item) in items.iter().enumerate() {
            let is_selected = idx == selected_idx;
            let disabled = item.disabled;
            let trigger_click = trigger.clone();
            let item_click = item.clone();
            let item_id_hover = item.id.clone();
            let target_hover = target.clone();
            let target_click = target.clone();
            let show_skill_divider = has_builtin && first_skill_idx == Some(idx);

            let icon_color = if disabled {
                theme.muted_foreground.opacity(0.45)
            } else if is_selected {
                theme.foreground.opacity(0.85)
            } else {
                theme.muted_foreground
            };
            let name_color = if disabled {
                theme.foreground.opacity(0.42)
            } else {
                theme.foreground
            };
            let desc_color = if disabled {
                theme.muted_foreground.opacity(0.45)
            } else {
                theme.muted_foreground
            };

            let mut row = h_flex()
                .id(named_id(format!("slash-cmd:{idx}:{}", item.id)))
                .accessibility_id(format!("tuka.chat.slash-menu.item.{}", item.name))
                .role(Role::ListItem)
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2p5()
                .px_3p5()
                .py_2()
                .when(show_skill_divider, |el| {
                    el.mt_1()
                        .pt_2p5()
                        .border_t_1()
                        .border_color(theme.border.opacity(0.55))
                })
                .when(is_selected, |el| el.bg(selected_bg))
                .when(!disabled, |el| {
                    el.cursor_pointer().hover(move |s| {
                        if is_selected {
                            s.bg(selected_bg)
                        } else {
                            s.bg(hover_bg)
                        }
                    })
                })
                .when(disabled, |el| el.cursor_default())
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered
                        && !disabled
                        && let Some(menu) = this.slash_menu_for_mut(&target_hover)
                        && menu.selected_id.as_deref() != Some(item_id_hover.as_str())
                    {
                        menu.selected_id = Some(item_id_hover.clone());
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.execute_slash_command(
                            target_click.clone(),
                            trigger_click.clone(),
                            item_click.clone(),
                            window,
                            cx,
                        );
                    }),
                )
                .child(
                    Icon::new(item.icon.clone())
                        .small()
                        .flex_shrink_0()
                        .text_color(icon_color),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_sm()
                        .font_medium()
                        .text_color(name_color)
                        .child(item.name.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(desc_color)
                        .child(item.description.clone()),
                );

            if let Some(badge) = &item.badge {
                let (badge_bg, badge_fg) = if item.badge_accent {
                    (theme.primary.opacity(0.14), theme.primary)
                } else {
                    (
                        theme.secondary.opacity(if is_dark { 0.7 } else { 0.85 }),
                        theme.muted_foreground.opacity(if disabled { 0.7 } else { 0.95 }),
                    )
                };
                row = row.child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded(px(6.))
                        .bg(badge_bg)
                        .text_xs()
                        .text_color(badge_fg)
                        .child(badge.clone()),
                );
            }

            list = list.child(row);
        }

        let dismiss_query = trigger.query;
        let target_dismiss = target.clone();
        let popup = v_flex()
            .id("slash-command-popup")
            .accessibility_id("tuka.chat.slash-menu")
            .role(Role::Region)
            .aria_label("快捷命令菜单")
            .occlude()
            .w(bounds.size.width)
            .rounded(px(16.))
            .bg(card_bg)
            .border_1()
            .border_color(border_color)
            .shadow_lg()
            .overflow_hidden()
            .capture_any_mouse_down(|_, window, _| window.prevent_default())
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if !composer_bounds.get().contains(&event.position) {
                    if let Some(menu) = this.slash_menu_for_mut(&target_dismiss) {
                        menu.dismissed_query = Some(dismiss_query.clone());
                    }
                    cx.notify();
                }
            }))
            .child(
                div()
                    .relative()
                    .w_full()
                    .child(list)
                    .vertical_scrollbar(&scroll),
            );

        Some(
            deferred(
                anchored()
                    .position(point(bounds.origin.x, bounds.origin.y - px(SLASH_MENU_GAP_PX)))
                    .anchor(Anchor::BottomLeft)
                    .snap_to_window_with_margin(Edges::all(px(12.)))
                    .child(popup),
            )
            .with_priority(gpui_base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_skills() -> Vec<WorkspaceSkill> {
        vec![
            WorkspaceSkill {
                name: "codebase-mr".to_string(),
                description: "创建或更新 Codebase MR、排查 CI 失败".to_string(),
                path: "/Users/test/.agents/skills/codebase-mr/SKILL.md".to_string(),
            },
            WorkspaceSkill {
                name: "desktop-app-dev".to_string(),
                description: "跨平台桌面应用开发规范（Rust + GPUI）".to_string(),
                path: "/Users/test/.agents/skills/desktop-app-dev/SKILL.md".to_string(),
            },
        ]
    }

    fn ready_ctx() -> SlashContextSnapshot {
        SlashContextSnapshot {
            plan_mode: false,
            session_loading: false,
            has_active_session: true,
            allow_side_chat: true,
            can_compact: true,
            is_compacting: false,
            is_running: false,
            coding_model_badge: None,
        }
    }

    #[test]
    fn detect_slash_trigger_handles_valid_and_invalid_inputs() {
        assert_eq!(
            detect_slash_trigger("/", 1..1),
            Some(SlashTrigger {
                range: 0..1,
                query: String::new(),
            })
        );
        assert_eq!(
            detect_slash_trigger("/pl", 3..3),
            Some(SlashTrigger {
                range: 0..3,
                query: "pl".to_string(),
            })
        );
        assert_eq!(
            detect_slash_trigger("/pl 帮我分析", 3..3),
            Some(SlashTrigger {
                range: 0..3,
                query: "pl".to_string(),
            })
        );
        // Trailing space closes the popup so `/plan 需求` can be sent directly.
        assert_eq!(detect_slash_trigger("/plan ", 6..6), None);
        // Unix paths with a second `/` do not trigger.
        assert_eq!(detect_slash_trigger("/Users/test", 11..11), None);
        assert_eq!(detect_slash_trigger("/Users/test", 3..3), None);
        // Non-leading `/` does not trigger.
        assert_eq!(detect_slash_trigger("hello /plan", 11..11), None);
        // Active text selection does not trigger.
        assert_eq!(detect_slash_trigger("/plan", 1..5), None);
    }

    #[test]
    fn strip_and_skill_replace_preserve_remaining_text() {
        assert_eq!(strip_slash_token("/plan", 0..5), (String::new(), 0));
        assert_eq!(
            strip_slash_token("/pl 帮我写方案", 0..3),
            ("帮我写方案".to_string(), "帮我写方案".len())
        );

        let (text, cursor) = replace_slash_with_skill(
            "/desk",
            0..5,
            "desktop-app-dev",
            "/tmp/desktop-app-dev/SKILL.md",
        );
        assert_eq!(
            text,
            "请读取并使用技能 desktop-app-dev (/tmp/desktop-app-dev/SKILL.md)："
        );
        assert_eq!(cursor, text.len());

        let (text2, cursor2) = replace_slash_with_skill(
            "/desk 排查卡顿",
            0..5,
            "desktop-app-dev",
            "/tmp/desktop-app-dev/SKILL.md",
        );
        assert_eq!(
            text2,
            "请读取并使用技能 desktop-app-dev (/tmp/desktop-app-dev/SKILL.md)：排查卡顿"
        );
        assert_eq!(
            &text2[..cursor2],
            "请读取并使用技能 desktop-app-dev (/tmp/desktop-app-dev/SKILL.md)："
        );
    }

    #[test]
    fn build_slash_commands_lists_builtins_and_skills_and_filters() {
        let skills = sample_skills();
        let all = build_slash_commands("", ready_ctx(), &skills);
        let names: Vec<&str> = all.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["plan", "btw", "compact", "coding", "codebase-mr", "desktop-app-dev"]
        );

        let filtered_cn = build_slash_commands("侧边", ready_ctx(), &skills);
        assert_eq!(filtered_cn.len(), 1);
        assert_eq!(filtered_cn[0].name, "btw");

        let filtered_skill = build_slash_commands("desktop", ready_ctx(), &skills);
        assert_eq!(filtered_skill.len(), 1);
        assert_eq!(filtered_skill[0].name, "desktop-app-dev");
        assert!(filtered_skill[0].is_skill);

        let filtered_compact = build_slash_commands("comp", ready_ctx(), &skills);
        assert_eq!(filtered_compact.len(), 1);
        assert_eq!(filtered_compact[0].name, "compact");

        assert!(build_slash_commands("nonexistent-xyz", ready_ctx(), &skills).is_empty());
    }

    #[test]
    fn coding_aliases_replace_token_and_leave_plan() {
        for alias in ["coding", "code", "编码", "编程", "编码子代理"] {
            let mut text = format!("/{alias}");
            let trigger = detect_slash_trigger(&text, text.len()..text.len()).unwrap();
            let items = build_slash_commands(&trigger.query, ready_ctx(), &sample_skills());
            assert_eq!(items[0].kind, SlashCommandKind::Coding);
            let mut plan = true;
            let (range, insertion) = coding_edit(&text, trigger.range, &mut plan);
            text.replace_range(range, insertion);
            assert_eq!(text, "/coding ");
            assert!(!plan);
            assert!(detect_slash_trigger(&text, text.len()..text.len()).is_none());
        }
    }

    #[test]
    fn selection_skips_disabled_items_when_enabled_exists() {
        let ctx = SlashContextSnapshot {
            plan_mode: false,
            session_loading: false,
            has_active_session: false,
            allow_side_chat: true,
            can_compact: false,
            is_compacting: false,
            is_running: false,
            coding_model_badge: Some("gpt-6.3-astra · 高".to_string()),
        };
        let items = build_slash_commands("", ctx, &sample_skills());
        assert!(!items[0].disabled); // plan
        assert!(items[1].disabled); // btw
        assert!(items[2].disabled); // compact
        assert!(!items[3].disabled); // coding
        assert_eq!(items[3].badge.as_deref(), Some("gpt-6.3-astra · 高"));
        assert!(items[3].badge_accent);

        assert_eq!(resolve_selected_index(&items, None), Some(0));
        // Stepping down from plan (0) skips disabled btw (1) and compact (2), landing on coding (3).
        assert_eq!(step_selection_index(&items, Some(0), 1), Some(3));
        // Stepping up from coding (3) lands back on plan (0).
        assert_eq!(step_selection_index(&items, Some(3), -1), Some(0));
    }

    #[test]
    fn side_chat_slash_commands_hide_btw_and_keep_plan_compact_coding_and_skills() {
        let mut ctx = ready_ctx();
        ctx.allow_side_chat = false;
        let items = build_slash_commands("", ctx, &sample_skills());
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["plan", "compact", "coding", "codebase-mr", "desktop-app-dev"]
        );
    }
}
