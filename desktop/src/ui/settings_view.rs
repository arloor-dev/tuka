mod provider_picker;
use crate::api::client::OpenCodeUsageSnapshot;
use crate::api::types::*;
use crate::autostart::AutostartStatus;
use crate::ui::a11y::{
    a11y_alert, a11y_heading, a11y_label, a11y_status, is_activation_key, named_id,
};
use crate::ui::app_shell::copy_button;
use crate::ui::model_icons::{model_logo_badge, model_logo_icon};
use crate::ui::spinner::Spinner;
use crate::ui::theme::typography;
use crate::updater::{
    DownloadSource, GITHUB_RELEASES_WEB_URL, UpdatePhase, UpdateReleaseInfo, UpdateSnapshot,
    format_bytes_human, format_published_date,
};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled,
    Window, div, px,
};
use gpui_base::{A11yDisabledExt as _, Selectable as _};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputContentType, InputState, Textarea, TextareaState};
use gpui_component::switch::Switch;
use gpui_component::tooltip::Tooltip;
use gpui_component::{
    ActiveTheme, Disableable as _, Icon, Sizable as _, StyledExt, h_flex, v_flex,
};
use gpui_kit_assets::IconName;
use provider_picker::{ProviderPicker, render_picker};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    Models,
    Browser,
    RemoteAccess,
    Channels,
    Schedules,
    Memory,
    Workspace,
}

impl SettingsTab {
    pub fn all() -> &'static [SettingsTab] {
        &[
            SettingsTab::Models,
            SettingsTab::Browser,
            SettingsTab::RemoteAccess,
            SettingsTab::Channels,
            SettingsTab::Schedules,
            SettingsTab::Memory,
            SettingsTab::Workspace,
        ]
    }

    pub fn preference_tabs() -> &'static [SettingsTab] {
        &[
            SettingsTab::Models,
            SettingsTab::Browser,
            SettingsTab::RemoteAccess,
            SettingsTab::Channels,
            SettingsTab::Workspace,
        ]
    }

    pub fn is_standalone_workspace(self) -> bool {
        matches!(self, SettingsTab::Schedules | SettingsTab::Memory)
    }

    pub fn label(self) -> &'static str {
        match self {
            SettingsTab::Models => "模型与密钥",
            SettingsTab::Browser => "浏览器插件",
            SettingsTab::RemoteAccess => "远程访问",
            SettingsTab::Channels => "消息渠道",
            SettingsTab::Schedules => "定时任务",
            SettingsTab::Memory => "长期记忆",
            SettingsTab::Workspace => "通用与存储",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            SettingsTab::Models => "models",
            SettingsTab::Browser => "browser",
            SettingsTab::RemoteAccess => "remote",
            SettingsTab::Channels => "channels",
            SettingsTab::Schedules => "schedules",
            SettingsTab::Memory => "memory",
            SettingsTab::Workspace => "workspace",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            SettingsTab::Models => IconName::Cpu,
            SettingsTab::Browser => IconName::Layers,
            SettingsTab::RemoteAccess => IconName::Globe,
            SettingsTab::Channels => IconName::MessageSquare,
            SettingsTab::Schedules => IconName::Clock,
            SettingsTab::Memory => IconName::Brain,
            SettingsTab::Workspace => IconName::Folder,
        }
    }
}

#[derive(Clone, Copy)]
pub enum UsageRefresh {
    PageOpen,
    Automatic,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UsageLevel {
    Normal,
    Warning,
    Danger,
}

fn usage_level(percent: u8) -> UsageLevel {
    if percent >= 90 {
        UsageLevel::Danger
    } else if percent >= 70 {
        UsageLevel::Warning
    } else {
        UsageLevel::Normal
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenCodeUsageMeter {
    id: &'static str,
    title: &'static str,
    percent: u8,
    reset_text: Option<String>,
}

#[derive(Default)]
pub struct OpenCodeUsage {
    pending: Option<u64>,
    last_attempt: Option<Instant>,
    snapshot: Option<OpenCodeUsageSnapshot>,
    error: Option<String>,
}

impl OpenCodeUsage {
    pub fn begin(&mut self, trigger: UsageRefresh, now: Instant, generation: u64) -> bool {
        let interval = match trigger {
            UsageRefresh::PageOpen => Duration::from_secs(30),
            UsageRefresh::Automatic => Duration::from_secs(5 * 60),
            UsageRefresh::Manual => Duration::ZERO,
        };
        if self.pending.is_some()
            || self
                .last_attempt
                .is_some_and(|last| now.duration_since(last) < interval)
        {
            return false;
        }
        // Throttle failed attempts too, including repeated window visibility changes.
        self.last_attempt = Some(now);
        self.pending = Some(generation);
        true
    }

    pub fn finish(
        &mut self,
        generation: u64,
        result: Result<OpenCodeUsageSnapshot, String>,
    ) -> bool {
        if self.pending != Some(generation) {
            return false;
        }
        self.pending = None;
        match result {
            Ok(values) => {
                self.snapshot = Some(values);
                self.error = None;
            }
            Err(err) => self.error = Some(err),
        }
        true
    }

    fn meters(&self) -> Option<[OpenCodeUsageMeter; 3]> {
        self.meters_at(unix_now_secs())
    }

    fn meters_at(&self, now: i64) -> Option<[OpenCodeUsageMeter; 3]> {
        let snapshot = self.snapshot?;
        let make = |id: &'static str, title: &'static str, idx: usize| OpenCodeUsageMeter {
            id,
            title,
            percent: snapshot.percentages[idx],
            reset_text: snapshot.resets_at[idx].map(|reset| format_reset_countdown(reset, now)),
        };
        Some([
            make("rolling", "5 小时", 0),
            make("weekly", "本周", 1),
            make("monthly", "本月", 2),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CodexUsageMeter {
    id: String,
    title: String,
    percent: u8,
    reset_text: Option<String>,
}

#[derive(Default)]
pub struct CodexUsage {
    pending: Option<u64>,
    last_attempt: Option<Instant>,
    snapshot: Option<CodexUsageSnapshot>,
    error: Option<String>,
}

impl CodexUsage {
    pub fn begin(&mut self, trigger: UsageRefresh, now: Instant, generation: u64) -> bool {
        let interval = match trigger {
            UsageRefresh::PageOpen => Duration::from_secs(30),
            UsageRefresh::Automatic => Duration::from_secs(5 * 60),
            UsageRefresh::Manual => Duration::ZERO,
        };
        if self.pending.is_some()
            || self
                .last_attempt
                .is_some_and(|last| now.duration_since(last) < interval)
        {
            return false;
        }
        self.last_attempt = Some(now);
        self.pending = Some(generation);
        true
    }

    pub fn finish(
        &mut self,
        generation: u64,
        result: Result<CodexUsageSnapshot, String>,
    ) -> bool {
        if self.pending != Some(generation) {
            return false;
        }
        self.pending = None;
        match result {
            Ok(snapshot) => {
                self.snapshot = Some(snapshot);
                self.error = None;
            }
            Err(err) => self.error = Some(err),
        }
        true
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    fn matched_account_id(&self, accounts: &[OpenAiOAuthAccount]) -> Option<String> {
        let snapshot = self.snapshot.as_ref()?;
        match_codex_usage_account(snapshot, accounts)
    }

    fn meters(&self) -> Vec<CodexUsageMeter> {
        self.meters_at(unix_now_secs())
    }

    fn meters_at(&self, now: i64) -> Vec<CodexUsageMeter> {
        let Some(snapshot) = self.snapshot.as_ref().filter(|s| s.available) else {
            return Vec::new();
        };
        let mut windows = snapshot.windows.clone();
        windows.sort_by(|a, b| match (a.limit_window_seconds > 0, b.limit_window_seconds > 0) {
            (true, true) => a.limit_window_seconds.cmp(&b.limit_window_seconds),
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (false, false) => std::cmp::Ordering::Equal,
        });
        windows
            .into_iter()
            .map(|win| {
                let reset_text =
                    crate::ui::sidebar_model::parse_rfc3339_unix_secs(&win.reset_at)
                        .map(|(unix, _, _)| format_reset_countdown(unix, now));
                CodexUsageMeter {
                    title: format_codex_window_title(win.limit_window_seconds, &win.id),
                    id: win.id,
                    percent: win.used_percent.min(100),
                    reset_text,
                }
            })
            .collect()
    }
}

fn match_codex_usage_account(
    snapshot: &CodexUsageSnapshot,
    accounts: &[OpenAiOAuthAccount],
) -> Option<String> {
    let matched = snapshot.matched_account_id.trim();
    if !matched.is_empty() && accounts.iter().any(|acct| acct.id == matched) {
        return Some(matched.to_string());
    }

    let target_acct_id = snapshot.chatgpt_account_id.trim();
    if !target_acct_id.is_empty() {
        if let Some(acct) = accounts.iter().find(|acct| {
            let ws = acct.chatgpt_account_id.trim();
            !ws.is_empty() && ws.eq_ignore_ascii_case(target_acct_id)
        }) {
            return Some(acct.id.clone());
        }
    }

    let target_email = snapshot.email.trim();
    if !target_email.is_empty() {
        let mut first_match: Option<&OpenAiOAuthAccount> = None;
        for acct in accounts {
            if acct.email.trim().eq_ignore_ascii_case(target_email) {
                if acct.active {
                    return Some(acct.id.clone());
                }
                if first_match.is_none() {
                    first_match = Some(acct);
                }
            }
        }
        if let Some(acct) = first_match {
            return Some(acct.id.clone());
        }
    }

    let target_name = snapshot.name.trim();
    if !target_name.is_empty() {
        let mut first_match: Option<&OpenAiOAuthAccount> = None;
        for acct in accounts {
            if !target_email.is_empty() && !acct.email.trim().is_empty() {
                continue;
            }
            if acct.name.trim().eq_ignore_ascii_case(target_name) {
                if acct.active {
                    return Some(acct.id.clone());
                }
                if first_match.is_none() {
                    first_match = Some(acct);
                }
            }
        }
        if let Some(acct) = first_match {
            return Some(acct.id.clone());
        }
    }

    None
}

fn format_codex_window_title(limit_window_seconds: i64, id: &str) -> String {
    if limit_window_seconds <= 0 {
        return if id == "secondary" {
            "次级窗口".to_string()
        } else {
            "当前窗口".to_string()
        };
    }
    if limit_window_seconds == 86_400 {
        return "24 小时".to_string();
    }
    if limit_window_seconds > 86_400 && limit_window_seconds % 86_400 == 0 {
        return format!("{} 天", limit_window_seconds / 86_400);
    }
    if limit_window_seconds % 3_600 == 0 {
        return format!("{} 小时", limit_window_seconds / 3_600);
    }
    if limit_window_seconds % 60 == 0 {
        return format!("{} 分钟", limit_window_seconds / 60);
    }
    format!("{} 小时", (limit_window_seconds + 1_800) / 3_600)
}

fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

fn format_reset_countdown(reset_unix_secs: i64, now_unix_secs: i64) -> String {
    let remaining = reset_unix_secs.saturating_sub(now_unix_secs);
    if remaining < 60 {
        return "即将重置".to_string();
    }
    let minutes = remaining / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    if days > 0 {
        let rem_hours = hours % 24;
        if rem_hours == 0 {
            format!("{days} 天后重置")
        } else {
            format!("{days} 天 {rem_hours} 小时后重置")
        }
    } else if hours > 0 {
        let rem_minutes = minutes % 60;
        if rem_minutes == 0 {
            format!("{hours} 小时后重置")
        } else {
            format!("{hours} 小时 {rem_minutes} 分后重置")
        }
    } else {
        format!("{minutes} 分钟后重置")
    }
}

fn render_opencode_usage_panel<T: 'static>(
    usage: &OpenCodeUsage,
    cx: &Context<T>,
    on_query_usage: impl Fn(&mut T, &mut Context<T>) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let panel_bg = if is_dark {
        theme.background.opacity(0.55)
    } else {
        theme.muted.opacity(0.65)
    };
    let tile_bg = if is_dark {
        theme.popover.opacity(0.90)
    } else {
        theme.popover
    };
    let track_bg = theme.border.opacity(if is_dark { 0.90 } else { 0.85 });

    let pending = usage.pending.is_some();
    let meters = usage.meters();
    let error = usage.error.clone();
    let has_snapshot = meters.is_some();
    let has_error = error.is_some();
    let stale_error = if has_snapshot { error.clone() } else { None };

    let header = h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.foreground)
                        .child("套餐用量"),
                )
                .when_some(stale_error, |row, err| {
                    row.child(
                        div()
                            .id("opencode-usage-stale-error")
                            .px_1p5()
                            .py_0p5()
                            .rounded_full()
                            .bg(theme.warning.opacity(if is_dark { 0.16 } else { 0.12 }))
                            .border_1()
                            .border_color(theme.warning.opacity(0.30))
                            .text_xs()
                            .text_color(theme.warning)
                            .tooltip(move |window, cx| {
                                Tooltip::new(err.clone()).build(window, cx)
                            })
                            .child("刷新失败 · 显示上次数据"),
                    )
                }),
        )
        .child(
            Button::new("opencode-usage")
                .secondary()
                .xsmall()
                .icon(Icon::new(IconName::RefreshCw).xsmall())
                .disabled(pending)
                .label(if pending {
                    "刷新中…"
                } else if has_error && !has_snapshot {
                    "重试"
                } else {
                    "刷新"
                })
                .tooltip("模型页可见时约每 5 分钟自动刷新")
                .on_click(cx.listener(move |this, _, _, cx| on_query_usage(this, cx))),
        );

    let mut panel = v_flex()
        .id("opencode-usage-panel")
        .role(Role::Group)
        .aria_label("OpenCode Go 套餐用量")
        .w_full()
        .gap_2p5()
        .p_3()
        .rounded(px(10.))
        .bg(panel_bg)
        .border_1()
        .border_color(card_border)
        .child(header);

    if let Some(meters) = meters {
        let show_reset_row = meters.iter().any(|meter| meter.reset_text.is_some());
        let mut grid = h_flex().w_full().gap_2p5();
        for meter in meters {
            let level = usage_level(meter.percent);
            let bar_color = match level {
                UsageLevel::Normal => theme.primary,
                UsageLevel::Warning => theme.warning,
                UsageLevel::Danger => theme.danger,
            };
            let percent_color = match level {
                UsageLevel::Normal => theme.foreground,
                UsageLevel::Warning => theme.warning,
                UsageLevel::Danger => theme.danger,
            };
            let ratio = (meter.percent as f32 / 100.0).clamp(0.0, 1.0);
            let aria_label = match &meter.reset_text {
                Some(reset) => format!("{}已用 {}%，{}", meter.title, meter.percent, reset),
                None => format!("{}已用 {}%", meter.title, meter.percent),
            };
            let mut tile = v_flex()
                .id(named_id(format!("opencode-usage-meter:{}", meter.id)))
                .role(Role::Group)
                .aria_label(aria_label)
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .px_3()
                .py_2p5()
                .rounded(px(8.))
                .bg(tile_bg)
                .border_1()
                .border_color(card_border)
                .child(
                    h_flex()
                        .w_full()
                        .items_baseline()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(meter.title),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .text_color(percent_color)
                                .child(format!("{}%", meter.percent)),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(5.))
                        .rounded_full()
                        .overflow_hidden()
                        .bg(track_bg)
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(ratio))
                                .rounded_full()
                                .bg(bar_color),
                        ),
                );
            if show_reset_row {
                tile = tile.child(
                    div()
                        .text_xs()
                        .text_color(quiet)
                        .truncate()
                        .child(meter.reset_text.unwrap_or_else(|| "—".to_string())),
                );
            }
            grid = grid.child(tile);
        }
        panel = panel.child(grid);
    } else if let Some(err) = error {
        panel = panel.child(
            a11y_alert("opencode-usage-error", err)
                .text_xs()
                .text_color(theme.danger),
        );
    } else if pending {
        panel = panel.child(
            h_flex()
                .items_center()
                .gap_2()
                .child(Spinner::new().xsmall().color(quiet))
                .child(div().text_xs().text_color(quiet).child("正在获取套餐用量…")),
        );
    } else {
        panel = panel.child(
            div()
                .text_xs()
                .text_color(quiet)
                .child("点击右上角刷新查看当前套餐用量"),
        );
    }

    panel.into_any_element()
}

pub struct SettingsInputs {
    pub pickers: std::collections::HashMap<&'static str, ProviderPicker>,
    pub catalog_generation: u64,
    pub deepseek_key: Entity<InputState>,
    pub deepseek_base: Entity<InputState>,
    pub openai_key: Entity<InputState>,
    pub openai_base: Entity<InputState>,
    pub openai_oauth_model: Entity<InputState>,
    pub openai_model: Entity<InputState>,
    pub opencode_key: Entity<InputState>,
    pub opencode_model: Entity<InputState>,
    pub opencode_usage: OpenCodeUsage,
    pub codex_usage: CodexUsage,
    pub grok_key: Entity<InputState>,
    pub grok_base: Entity<InputState>,
    pub grok_model: Entity<InputState>,
    pub gemini_key: Entity<InputState>,
    pub gemini_model: Entity<InputState>,
    pub gemini_project: Entity<InputState>,
    pub gemini_location: Entity<InputState>,
    pub gemini_credentials_file: Entity<InputState>,
    pub gemini_base: Entity<InputState>,
    pub google_ai_studio_key: Entity<InputState>,
    pub google_ai_studio_model: Entity<InputState>,

    pub feishu_app_id: Entity<InputState>,
    pub feishu_app_secret: Entity<InputState>,
    pub feishu_pairing_code: Entity<InputState>,
    pub feishu_allowed_groups: Entity<InputState>,
    pub weixin_verify_code: Entity<InputState>,

    pub sched_name: Entity<InputState>,
    pub sched_time: Entity<InputState>,
    pub sched_prompt: Entity<TextareaState>,

    pub memory_editor: Entity<TextareaState>,
    pub memory_name: Entity<InputState>,
    pub memory_summary: Entity<InputState>,
    pub memory_scope: Entity<InputState>,
    pub memory_search: Entity<InputState>,

    pub remote_addr: Entity<InputState>,
    pub remote_public_url: Entity<InputState>,
    pub remote_allowed_origins: Entity<TextareaState>,
    pub remote_relay_url: Entity<InputState>,
    pub remote_instance_id: Entity<InputState>,
    pub remote_secret_import: Entity<InputState>,

    pub idle_compaction_minutes: Entity<InputState>,
    pub idle_compaction_min_tokens: Entity<InputState>,
}

impl SettingsInputs {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            pickers: Default::default(),
            catalog_generation: 0,
            deepseek_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("输入 DeepSeek API Key")
            }),
            deepseek_base: cx
                .new(|cx| InputState::new(window, cx).placeholder("https://api.deepseek.com")),
            openai_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("输入 OpenAI API Key")
            }),
            openai_base: cx
                .new(|cx| InputState::new(window, cx).placeholder("https://api.openai.com/v1")),
            openai_oauth_model: cx.new(|cx| InputState::new(window, cx).placeholder("gpt-6.2-sol")),
            openai_model: cx.new(|cx| {
                InputState::new(window, cx).placeholder("留空按认证模式自动使用默认模型")
            }),
            opencode_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("输入 OpenCode Go API Key")
            }),
            opencode_model: cx
                .new(|cx| InputState::new(window, cx).placeholder("deepseek-v4.1-flash")),
            opencode_usage: OpenCodeUsage::default(),
            codex_usage: CodexUsage::default(),
            grok_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("输入 Grok API Key")
            }),
            grok_base: cx.new(|cx| InputState::new(window, cx).placeholder("https://api.x.ai/v1")),
            grok_model: cx.new(|cx| InputState::new(window, cx).placeholder("grok-4.6")),
            gemini_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("输入 Vertex AI API Key（或留空走 GCP 项目凭证）")
            }),
            gemini_model: cx.new(|cx| InputState::new(window, cx).placeholder("gemini-4-hydrogen")),
            gemini_project: cx.new(|cx| {
                InputState::new(window, cx).placeholder("GCP Project ID（使用 ADC/服务账号时填写）")
            }),
            gemini_location: cx.new(|cx| InputState::new(window, cx).placeholder("global")),
            gemini_credentials_file: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("服务账号 JSON 路径（留空自动使用本机 gcloud ADC）")
            }),
            gemini_base: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("可选：自定义 Vertex AI Base URL（留空按 Location 自动推导）")
            }),
            google_ai_studio_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("输入 Google AI Studio API Key")
            }),
            google_ai_studio_model: cx
                .new(|cx| InputState::new(window, cx).placeholder("gemini-4-hydrogen")),

            feishu_app_id: cx.new(|cx| InputState::new(window, cx).placeholder("cli_xxxxxxxx")),
            feishu_app_secret: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("输入 App Secret")
            }),
            feishu_pairing_code: cx.new(|cx| {
                InputState::new(window, cx).placeholder("输入飞书 /bind 返回的 6 位配对码")
            }),
            feishu_allowed_groups: cx.new(|cx| {
                InputState::new(window, cx).placeholder("逗号分隔群 chat_id（留空默认禁用群聊）")
            }),
            weixin_verify_code: cx.new(|cx| {
                InputState::new(window, cx).placeholder("输入手机微信上显示的数字验证码")
            }),

            sched_name: cx.new(|cx| InputState::new(window, cx).placeholder("如：每日科技早报")),
            sched_time: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value("09:00")
                    .placeholder("HH:MM")
            }),
            sched_prompt: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 5)
                    .placeholder("输入定时任务指令…")
            }),

            memory_editor: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(6)
                    .placeholder("支持 Markdown，写下需要 AI 记住的具体内容…")
            }),
            memory_name: cx.new(|cx| {
                InputState::new(window, cx).placeholder("输入记忆标题，例如：回答语言偏好")
            }),
            memory_summary: cx.new(|cx| {
                InputState::new(window, cx).placeholder("一句话概括要点，AI 检索时会优先读取")
            }),
            memory_scope: cx.new(|cx| InputState::new(window, cx).placeholder("global 或项目名")),
            memory_search: cx.new(|cx| {
                InputState::new(window, cx).placeholder("搜索名称、摘要、范围或正文…")
            }),

            remote_addr: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value("127.0.0.1:18789")
                    .placeholder("127.0.0.1:18789 或 0.0.0.0:18789")
            }),
            remote_public_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("留空自动探测局域网 IP，或填反代 URL")
            }),
            remote_allowed_origins: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(1, 4)
                    .placeholder("https://web.example.com")
            }),
            remote_relay_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("留空使用官方中继（https://relay.arloor.com），或填写自建 HTTPS 地址")
            }),
            remote_instance_id: cx.new(|cx| InputState::new(window, cx).placeholder("home-pc")),
            remote_secret_import: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("64 位小写 hex，留空保持不变")
            }),

            idle_compaction_minutes: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value("20")
                    .placeholder("20（范围 1–1440）")
            }),
            idle_compaction_min_tokens: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value("85000")
                    .placeholder("85000（范围 5000–500000）")
            }),
        }
    }

    pub fn hydrate_models(&self, settings: &PublicSettings, window: &mut Window, cx: &mut App) {
        self.hydrate_model_sources(settings, &MODEL_SOURCES, window, cx);
    }

    pub fn hydrate_model_sources(
        &self,
        settings: &PublicSettings,
        sources: &[&str],
        window: &mut Window,
        cx: &mut App,
    ) {
        for source in sources {
            let (saved, input) = self.model_fields(source, settings);
            for (_, field, value) in self.connection_fields(source, saved) {
                field.update(cx, |state, cx| {
                    state.set_value(value.to_owned(), window, cx)
                });
            }
            if let Some(input) = input {
                input.update(cx, |state, cx| {
                    state.set_value(saved.model(source).to_owned(), window, cx);
                    state.set_placeholder(saved.default_model(source).to_owned(), window, cx);
                });
            }
        }
        for (_, key, placeholder) in [
            (
                "deepseek",
                &self.deepseek_key,
                if settings.deepseek.has_api_key {
                    "留空保持现有密钥"
                } else {
                    "输入 DeepSeek API Key"
                },
            ),
            (
                "openai",
                &self.openai_key,
                if settings.openai.has_api_key {
                    "留空保持现有密钥"
                } else {
                    "输入 OpenAI API Key"
                },
            ),
            (
                "opencode-go",
                &self.opencode_key,
                if settings.opencode_go.has_api_key {
                    "留空保持现有密钥"
                } else {
                    "输入 OpenCode Go API Key"
                },
            ),
            (
                "grok",
                &self.grok_key,
                if settings.grok.has_api_key {
                    "留空保持现有密钥"
                } else {
                    "输入 Grok API Key"
                },
            ),
            (
                "gemini",
                &self.gemini_key,
                if settings.gemini.has_api_key {
                    "留空保持现有密钥或走 GCP 项目凭证"
                } else {
                    "输入 Vertex AI API Key（或留空走 GCP 项目凭证）"
                },
            ),
            (
                "googleAiStudio",
                &self.google_ai_studio_key,
                if settings.google_ai_studio.has_api_key {
                    "留空保持现有密钥"
                } else {
                    "输入 Google AI Studio API Key"
                },
            ),
        ]
        .into_iter()
        .filter(|(source, _, _)| sources.contains(source))
        {
            key.update(cx, |s, cx| {
                s.set_value("", window, cx);
                s.set_placeholder(placeholder, window, cx);
            });
        }
    }

    pub fn hydrate_feishu(&self, settings: &PublicSettings, window: &mut Window, cx: &mut App) {
        let secret_placeholder = if settings.feishu.has_app_secret {
            "留空保持现有 Secret"
        } else {
            "输入 App Secret"
        };
        self.feishu_app_secret.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.set_placeholder(secret_placeholder, window, cx);
        });
        self.feishu_app_id.update(cx, |s, cx| {
            s.set_value(settings.feishu.app_id.clone(), window, cx)
        });
        self.feishu_allowed_groups.update(cx, |s, cx| {
            s.set_value(
                settings.feishu.allowed_group_chat_ids.join(", "),
                window,
                cx,
            )
        });
    }

    pub fn models_dirty(
        &self,
        settings: &PublicSettings,
        use_openai_oauth: bool,
        use_google_ai_studio: bool,
        keys_to_clear: &std::collections::HashSet<String>,
        cx: &App,
    ) -> bool {
        MODEL_SOURCES
            .into_iter()
            .any(|source| self.provider_fields_dirty(source, settings, keys_to_clear, cx))
            || active_model_sources(use_openai_oauth, use_google_ai_studio)
                .into_iter()
                .any(|source| self.provider_level_dirty(source, settings, cx))
    }

    pub fn feishu_dirty(&self, settings: &PublicSettings, cx: &App) -> bool {
        self.feishu_app_id.read(cx).value().as_str() != settings.feishu.app_id
            || !self.feishu_app_secret.read(cx).value().is_empty()
            || self
                .feishu_allowed_groups
                .read(cx)
                .value()
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ne(settings
                    .feishu
                    .allowed_group_chat_ids
                    .iter()
                    .map(String::as_str))
    }

    pub fn hydrate_remote(&self, settings: &PublicSettings, window: &mut Window, cx: &mut App) {
        let addr = if settings.remote_access.addr.trim().is_empty() {
            "127.0.0.1:18789".to_string()
        } else {
            settings.remote_access.addr.clone()
        };
        let (_, saved_lan_public_url) = effective_saved_remote_urls(settings);
        self.remote_addr
            .update(cx, |s, cx| s.set_value(addr, window, cx));
        self.remote_public_url
            .update(cx, |s, cx| s.set_value(saved_lan_public_url, window, cx));
        self.remote_allowed_origins.update(cx, |s, cx| {
            s.set_value(
                settings.remote_access.allowed_origins.join("\n"),
                window,
                cx,
            )
        });
        let is_v1 = is_legacy_v1_tunnel(&settings.remote_access.tunnel);
        let relay_placeholder = if is_v1 {
            "https://relay.example.com"
        } else {
            "留空使用官方中继（https://relay.arloor.com），或填写自建 HTTPS 地址"
        };
        self.remote_relay_url.update(cx, |s, cx| {
            s.set_value(
                settings.remote_access.tunnel.relay_url.clone(),
                window,
                cx,
            );
            s.set_placeholder(relay_placeholder, window, cx);
        });
        self.remote_instance_id.update(cx, |s, cx| {
            s.set_value(
                settings.remote_access.tunnel.instance_id.clone(),
                window,
                cx,
            )
        });
        self.remote_secret_import
            .update(cx, |s, cx| s.set_value("", window, cx));
    }

    pub fn hydrate_context(&self, settings: &PublicSettings, window: &mut Window, cx: &mut App) {
        let minutes = if settings.context.idle_compaction_minutes > 0 {
            settings.context.idle_compaction_minutes
        } else {
            20
        };
        let min_tokens = if settings.context.idle_compaction_min_tokens > 0 {
            settings.context.idle_compaction_min_tokens
        } else {
            85_000
        };
        self.idle_compaction_minutes
            .update(cx, |s, cx| s.set_value(minutes.to_string(), window, cx));
        self.idle_compaction_min_tokens
            .update(cx, |s, cx| s.set_value(min_tokens.to_string(), window, cx));
    }

    pub fn context_dirty(&self, settings: &PublicSettings, cx: &App) -> bool {
        let saved_minutes = if settings.context.idle_compaction_minutes > 0 {
            settings.context.idle_compaction_minutes
        } else {
            20
        }
        .to_string();
        let saved_tokens = if settings.context.idle_compaction_min_tokens > 0 {
            settings.context.idle_compaction_min_tokens
        } else {
            85_000
        }
        .to_string();
        self.idle_compaction_minutes.read(cx).value().trim() != saved_minutes
            || self.idle_compaction_min_tokens.read(cx).value().trim() != saved_tokens
    }

    pub fn remote_relay_dirty(&self, settings: &PublicSettings, cx: &App) -> bool {
        self.remote_relay_url.read(cx).value().trim()
            != settings.remote_access.tunnel.relay_url.trim()
            || self.remote_instance_id.read(cx).value().trim()
                != settings.remote_access.tunnel.instance_id.trim()
            || !self
                .remote_secret_import
                .read(cx)
                .value()
                .trim()
                .is_empty()
    }

    pub fn remote_lan_dirty(&self, settings: &PublicSettings, cx: &App) -> bool {
        let saved_addr = if settings.remote_access.addr.trim().is_empty() {
            "127.0.0.1:18789"
        } else {
            settings.remote_access.addr.as_str()
        };
        let (_, saved_lan_public_url) = effective_saved_remote_urls(settings);
        self.remote_addr.read(cx).value().trim() != saved_addr
            || self.remote_public_url.read(cx).value().trim() != saved_lan_public_url.as_str()
    }

    pub fn remote_dirty(&self, settings: &PublicSettings, cx: &App) -> bool {
        self.remote_relay_dirty(settings, cx)
            || self.remote_lan_dirty(settings, cx)
            || self
                .remote_allowed_origins
                .read(cx)
                .value()
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .ne(settings
                    .remote_access
                    .allowed_origins
                    .iter()
                    .map(String::as_str))
    }
}

pub(super) const MODEL_SOURCES: [&str; 7] = [
    "opencode-go",
    "deepseek",
    "openai",
    "openaiOAuth",
    "grok",
    "gemini",
    "googleAiStudio",
];

pub const DEEPSEEK_WEB_SEARCH_MODE_NATIVE: &str = "deepseek_native";
pub const DEEPSEEK_WEB_SEARCH_MODE_HOSTED: &str = "hosted_model";
pub const DEEPSEEK_WEB_SEARCH_PROVIDERS: [&str; 3] = ["grok", "openai", "gemini"];

pub fn normalize_deepseek_web_search_mode(mode: &str) -> &'static str {
    if mode
        .trim()
        .eq_ignore_ascii_case(DEEPSEEK_WEB_SEARCH_MODE_HOSTED)
    {
        DEEPSEEK_WEB_SEARCH_MODE_HOSTED
    } else {
        DEEPSEEK_WEB_SEARCH_MODE_NATIVE
    }
}

pub fn normalize_deepseek_web_search_priority(priority: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(DEEPSEEK_WEB_SEARCH_PROVIDERS.len());
    for raw in priority {
        let normalized = raw.trim().to_ascii_lowercase();
        if let Some(&canonical) = DEEPSEEK_WEB_SEARCH_PROVIDERS
            .iter()
            .find(|&&candidate| candidate == normalized)
            && !out.iter().any(|existing| existing == canonical)
        {
            out.push(canonical.to_owned());
        }
    }
    for &fallback in &DEEPSEEK_WEB_SEARCH_PROVIDERS {
        if !out.iter().any(|existing| existing == fallback) {
            out.push(fallback.to_owned());
        }
    }
    out
}

pub fn move_deepseek_web_search_priority(
    priority: &[String],
    index: usize,
    delta: isize,
) -> Vec<String> {
    let mut list = normalize_deepseek_web_search_priority(priority);
    let target = index as isize + delta;
    if index < list.len() && target >= 0 && (target as usize) < list.len() {
        list.swap(index, target as usize);
    }
    list
}

fn deepseek_web_search_provider_label(provider: &str) -> &'static str {
    match provider {
        "grok" => "Grok",
        "gemini" => "Gemini",
        "openai" => "OpenAI",
        _ => "模型",
    }
}

pub(super) fn active_model_sources(
    use_openai_oauth: bool,
    use_google_ai_studio: bool,
) -> [&'static str; 5] {
    [
        "opencode-go",
        if use_openai_oauth {
            "openaiOAuth"
        } else {
            "openai"
        },
        "deepseek",
        if use_google_ai_studio {
            "googleAiStudio"
        } else {
            "gemini"
        },
        "grok",
    ]
}

pub(super) fn thinking_level_label(level: &str) -> &str {
    match level {
        "auto" => "模型默认",
        "off" => "关闭",
        "minimal" => "极低",
        "low" => "低",
        "medium" => "中",
        "high" => "高",
        "xhigh" => "超高",
        "max" => "最高",
        other => other,
    }
}

pub fn render_section_card(id: &str, title: &str, subtitle: &str, cx: &App) -> Stateful<Div> {
    render_section_card_with_header(id, title, subtitle, None, None, cx)
}

fn render_section_card_with_header(
    id: &str,
    title: &str,
    subtitle: &str,
    leading: Option<AnyElement>,
    badge: Option<AnyElement>,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let mut title_group = h_flex().items_center().gap_2p5().min_w_0();
    if let Some(leading) = leading {
        title_group = title_group.child(leading);
    }
    title_group = title_group.child(
        a11y_heading(
            named_id(format!("settings-card:{id}:title")),
            2,
            title.to_string(),
        )
        .text_size(typography::SECTION_TITLE)
        .font_semibold()
        .text_color(theme.foreground),
    );
    let mut header_row = h_flex()
        .w_full()
        .justify_between()
        .items_center()
        .gap_3()
        .child(title_group);
    if let Some(badge) = badge {
        header_row = header_row.child(badge);
    }
    let has_subtitle = !subtitle.is_empty();
    let mut header = v_flex()
        .when(has_subtitle, |el| el.pb_3())
        .when(!has_subtitle, |el| el.pb_2p5())
        .border_b_1()
        .border_color(theme.border.opacity(0.7))
        .gap_1()
        .child(header_row);
    if has_subtitle {
        header = header.child(
            a11y_label(
                named_id(format!("settings-card:{id}:subtitle")),
                subtitle.to_string(),
            )
            .text_size(typography::SETTINGS_LABEL)
            .text_color(theme.muted_foreground),
        );
    }
    let mut card = v_flex()
        .id(named_id(format!("settings-card:{id}")))
        .accessibility_id(format!("tuka.settings.{id}"))
        .role(Role::Region)
        .aria_label(title.to_string())
        .w_full()
        .rounded(px(14.))
        .border_1()
        .border_color(crate::ui::theme::subtle_card_border(is_dark))
        .bg(theme.popover)
        .shadow_xs()
        .p_5()
        .gap_4();
    if has_subtitle {
        card = card.aria_description(subtitle.to_string());
    }
    card.child(header)
}

fn render_config_badge(configured: bool, text: &str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let (dot_color, bg_color, text_color, border_color) = if configured {
        (
            theme.success,
            theme.success.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.success,
            theme.success.opacity(0.30),
        )
    } else {
        (
            crate::ui::theme::quiet_text(is_dark),
            theme.muted,
            theme.muted_foreground,
            crate::ui::theme::subtle_card_border(is_dark),
        )
    };
    h_flex()
        .flex_shrink_0()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_0p5()
        .rounded_full()
        .bg(bg_color)
        .border_1()
        .border_color(border_color)
        .text_xs()
        .font_medium()
        .text_color(text_color)
        .child(div().size(px(6.)).rounded_full().bg(dot_color))
        .child(text.to_string())
        .into_any_element()
}

fn render_copyable_path_box(
    id: &'static str,
    a11y_id: &'static str,
    path: String,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let copy_val = path.clone();
    let path_tooltip = path.clone();
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .pl_3()
        .pr_1p5()
        .py_1p5()
        .rounded(px(9.))
        .bg(theme.secondary.opacity(0.75))
        .border_1()
        .border_color(crate::ui::theme::subtle_card_border(is_dark))
        .child(
            a11y_label(id, path)
                .accessibility_id(a11y_id)
                .tooltip(move |window, cx| Tooltip::new(path_tooltip.clone()).build(window, cx))
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(theme.foreground.opacity(0.88)),
        )
        .child(copy_button(
            format!("copy-{id}"),
            copy_val,
            "复制路径",
            None,
            cx,
        ))
        .into_any_element()
}

pub fn render_labeled_input(
    id: &str,
    label: &str,
    aria_label: &str,
    state: &Entity<InputState>,
    content_type: Option<InputContentType>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let mut input = Input::new(state)
        .accessibility_id(format!("tuka.settings.{id}"))
        .aria_label(aria_label.to_string());
    if let Some(ct) = content_type {
        if matches!(ct, InputContentType::Password) {
            // Do not set native InputContentType::Password on API key / App Secret fields:
            // macOS maps it to NSTextContentTypePassword and spawns SafariPlatformSupport's
            // persistent "AutoFill (Tuka)" helper popup. InputState::masked(true) alone still
            // exposes Role::PasswordInput for screen readers & redacted accessibility reads.
            input = input.mask_toggle();
        } else {
            input = input.content_type(ct);
        }
    }
    v_flex()
        .gap_1()
        .flex_1()
        .child(
            a11y_label(
                named_id(format!("settings-field:{id}:label")),
                label.to_string(),
            )
            .text_size(typography::SETTINGS_LABEL)
            .font_medium()
            .text_color(theme.muted_foreground),
        )
        .child(input)
        .into_any_element()
}

fn render_radio_group<V: 'static>(
    group_id: &'static str,
    options: &[&'static str],
    selected_index: usize,
    on_change: impl Fn(&mut V, usize, &mut Window, &mut Context<V>) + 'static,
    cx: &Context<V>,
) -> AnyElement {
    let theme = cx.theme();
    let primary = theme.primary;
    let foreground = theme.foreground;
    let muted = theme.muted_foreground;
    let border = theme.input;
    let ring = theme.ring;
    let bg = theme.background;
    let on_change = std::rc::Rc::new(on_change);

    let mut group = h_flex()
        .id(named_id(group_id))
        .accessibility_id(group_id)
        .role(Role::RadioGroup)
        .items_center()
        .gap_5();

    let total = options.len();
    for (idx, label) in options.iter().enumerate() {
        let selected = idx == selected_index;
        let on_click_cb = on_change.clone();
        let on_key_cb = on_change.clone();
        group = group.child(
            h_flex()
                .id(named_id(format!("{group_id}:{idx}")))
                .accessibility_id(format!("{group_id}.{idx}"))
                .role(Role::RadioButton)
                .aria_label(*label)
                .aria_selected(selected)
                .aria_position_in_set(idx + 1)
                .aria_size_of_set(total)
                .focusable()
                .tab_stop(true)
                .items_center()
                .gap_2()
                .py_0p5()
                .rounded_md()
                .cursor_pointer()
                .focus_visible(move |s| s.border_color(ring))
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_click_cb(this, idx, window, cx);
                }))
                .on_key_down(cx.listener(move |this, event, window, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        on_key_cb(this, idx, window, cx);
                    }
                }))
                .child(
                    div()
                        .size(px(16.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .bg(bg)
                        .border_1()
                        .border_color(if selected { primary } else { border })
                        .when(selected, |el| {
                            el.child(div().size(px(8.)).rounded_full().bg(primary))
                        }),
                )
                .child(
                    div()
                        .text_sm()
                        .when(selected, |el| el.font_medium())
                        .text_color(if selected { foreground } else { muted })
                        .child(*label),
                ),
        );
    }

    group.into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_models_panel<T: 'static>(
    is_remote: bool,
    oauth_available: bool,
    settings: &PublicSettings,
    inputs: &SettingsInputs,
    selected_default_model: &str,
    default_is_draft: bool,
    running_models: &std::collections::HashMap<String, ChatModel>,
    use_google_ai_studio: bool,
    use_openai_oauth: bool,
    openai_oauth_busy: bool,
    openai_oauth_authorize_url: Option<&str>,
    cache_safe_fork_compaction_enabled: bool,
    idle_compaction_enabled: bool,
    keys_to_clear: &std::collections::HashSet<String>,
    cx: &mut Context<T>,
    refresh: impl Fn(&mut T, &'static str, &mut Context<T>) + Copy + 'static,
    choose: impl Fn(&mut T, &'static str, String, &mut Context<T>) + Copy + 'static,
    on_select_default: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
    on_select_search_mode: impl Fn(&mut T, &'static str, String, &mut Window, &mut Context<T>)
    + Copy
    + 'static,
    on_move_search_priority: impl Fn(&mut T, &'static str, usize, isize, &mut Window, &mut Context<T>)
    + Copy
    + 'static,
    on_query_usage: impl Fn(&mut T, &mut Context<T>) + 'static,
    on_query_codex_usage: impl Fn(&mut T, &mut Context<T>) + 'static,
    on_select_gemini_mode: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_select_openai_mode: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_start_openai_oauth: impl Fn(&mut T, bool, Option<String>, &mut Window, &mut Context<T>)
    + Copy
    + 'static,
    on_switch_openai_oauth: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
    on_cancel_openai_oauth: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_logout_openai_oauth: impl Fn(&mut T, Option<String>, &mut Window, &mut Context<T>)
    + Copy
    + 'static,
    on_toggle_cache_safe_fork_compaction: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_toggle_idle_compaction: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_apply_idle_compaction: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_clear_key: impl Fn(&mut T, &str, &mut Window, &mut Context<T>) + Copy + 'static,
    on_pick_gemini_file: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let ring = theme.ring;
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let openai_oauth = settings.open_ai_oauth.clone().unwrap_or_default();
    let openai_oauth_ready =
        openai_oauth.connected && openai_oauth.plan_usage_granted && !openai_oauth.needs_reauth;
    let openai_configured = if use_openai_oauth {
        openai_oauth_ready
    } else {
        settings.openai.has_api_key
    };
    let gemini_configured = if use_google_ai_studio {
        settings.google_ai_studio.has_api_key
    } else {
        settings.gemini.has_api_key
            || !settings.gemini.project.trim().is_empty()
            || !settings.gemini.credentials_file.trim().is_empty()
            || !settings.gemini.base_url.trim().is_empty()
    };

    let sources = active_model_sources(use_openai_oauth, use_google_ai_studio);
    let providers = [
        ("opencode-go", "OpenCode Go"),
        ("openai", "OpenAI"),
        ("deepseek", "DeepSeek"),
        ("gemini", "Gemini"),
        ("grok", "Grok"),
    ];
    let configured_flags = std::array::from_fn::<_, 5, _>(|index| {
        let (prov, _) = providers[index];
        let source = sources[index];
        let running = running_models
            .get(prov)
            .is_some_and(|model| model.catalog_provider == source);
        inputs.will_be_configured(source, settings, keys_to_clear, running, cx)
    });
    let mut default_summary = String::new();
    for (index, ((provider, name), source)) in providers.into_iter().zip(sources).enumerate() {
        if provider == selected_default_model {
            if !configured_flags[index] {
                let fallback_name = providers
                    .into_iter()
                    .zip(configured_flags)
                    .find_map(|((_, label), ok)| ok.then_some(label));
                default_summary = match fallback_name {
                    Some(next) => format!(
                        "{name} 凭据已移除，保存后将自动切换默认模型为 {next}"
                    ),
                    None => format!("{name} 凭据尚未配置，请在下方完成配置后保存"),
                };
                break;
            }
            let auth = match source {
                "openaiOAuth" => "ChatGPT OAuth",
                "googleAiStudio" => "Google AI Studio API Key",
                "gemini"
                    if inputs.provider_key(source, cx).trim().is_empty()
                        && (!settings.gemini.has_api_key || keys_to_clear.contains(source)) =>
                {
                    "Vertex AI 凭证"
                }
                "gemini" => "Vertex AI API Key",
                _ => "API Key",
            };
            let pending =
                default_is_draft || inputs.provider_dirty(source, settings, keys_to_clear, cx);
            let runtime = running_models.get(provider).filter(|_| !pending);
            let summary = inputs.model_summary(source, settings, runtime, cx);
            let status = if pending { " · 待保存生效" } else { "" };
            default_summary = format!("{name}（{auth}） · {summary}{status}");
            break;
        }
    }

    let mut default_bar = h_flex()
        .id("default-model-group")
        .accessibility_id("tuka.settings.models.default-group")
        .role(Role::Group)
        .aria_label("默认对话模型选择")
        .w_full()
        .p_1()
        .gap_1()
        .rounded(px(11.))
        .bg(theme.muted)
        .border_1()
        .border_color(card_border)
        .items_center();
    for (index, (prov, display_name)) in providers.into_iter().enumerate() {
        let configured = configured_flags[index];
        let active = selected_default_model == prov;
        let dot_color = if configured {
            theme.success
        } else {
            quiet.opacity(0.55)
        };
        let mut seg = h_flex()
            .id(named_id(SharedString::from(format!("dm:{prov}"))))
            .accessibility_id(format!("tuka.settings.models.default.{prov}"))
            .role(Role::Button)
            .aria_label(format!("默认模型 {display_name}"))
            .aria_selected(active)
            .flex_1()
            .h(px(34.))
            .justify_center()
            .items_center()
            .gap_1p5()
            .px_3()
            .rounded(px(8.))
            .border_1()
            .border_color(if active {
                card_border
            } else {
                theme.transparent
            })
            .bg(if active {
                theme.popover
            } else {
                theme.transparent
            })
            .text_size(typography::SETTINGS_TAB)
            .font_weight(if active {
                gpui::FontWeight::SEMIBOLD
            } else {
                gpui::FontWeight::MEDIUM
            })
            .text_color(if active {
                theme.foreground
            } else {
                theme.muted_foreground
            })
            .when(configured, |el| {
                el.focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| s.border_color(ring))
                    .hover(move |s| s.bg(theme.popover.opacity(if active { 1.0 } else { 0.55 })))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_select_default(this, prov.to_owned(), window, cx);
                    }))
                    .on_key_down(cx.listener(move |this, event, window, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            on_select_default(this, prov.to_owned(), window, cx);
                        }
                    }))
            })
            .when(!configured, |el| {
                el.aria_description("请先在下方配置凭据")
                    .opacity(0.55)
                    .tooltip(|window, cx| Tooltip::new("请先在下方配置凭据").build(window, cx))
            })
            .child(model_logo_icon(prov, cx).size(px(15.)))
            .child(display_name)
            .child(div().size(px(6.)).rounded_full().bg(dot_color));
        if active {
            seg = seg.shadow_xs();
        }
        default_bar = default_bar.child(seg.a11y_disabled(!configured));
    }

    let clear_key = |provider: &'static str, configured: bool| {
        let clearing = keys_to_clear.contains(provider);
        Button::new(named_id(format!("clear-key:{provider}")))
            .ghost()
            .small()
            .label(if clearing {
                "撤销清除密钥"
            } else {
                "清除已保存密钥"
            })
            .disabled(!configured)
            .on_click(
                cx.listener(move |this, _, window, cx| on_clear_key(this, provider, window, cx)),
            )
    };
    let key_scope = if is_remote { "当前实例" } else { "本机" };
    let ds_hint = if settings.deepseek.has_api_key {
        format!("密钥已保存在{key_scope} ({})", settings.deepseek.api_key_masked)
    } else {
        format!("尚未填写 API Key · 密钥保存在{key_scope}")
    };
    let oa_hint = if use_openai_oauth {
        let acct_count = openai_oauth.accounts.len();
        if openai_oauth_ready {
            let acct = if !openai_oauth.email.is_empty() {
                openai_oauth.email.clone()
            } else if !openai_oauth.name.is_empty() {
                openai_oauth.name.clone()
            } else {
                "已连接 ChatGPT 账号".to_string()
            };
            let count_suffix = if acct_count > 1 {
                format!(" · 共 {acct_count} 个账号")
            } else {
                String::new()
            };
            if !openai_oauth.plan_type.is_empty() {
                format!(
                    "已授权 ChatGPT 订阅额度（{acct} · {}{count_suffix}）· 令牌仅保存在{key_scope}",
                    format_openai_plan_label(&openai_oauth.plan_type)
                )
            } else {
                format!("已授权 ChatGPT 订阅额度（{acct}{count_suffix}）· 令牌仅保存在{key_scope}")
            }
        } else if openai_oauth.needs_reauth {
            if acct_count > 1 {
                "当前 ChatGPT 账号授权已失效，请重新登录或切换其他账号".into()
            } else {
                "ChatGPT 登录授权已失效，请重新登录".into()
            }
        } else if openai_oauth.connected && !openai_oauth.plan_usage_granted {
            "已完成登录，但未授予订阅额度权限，请重新授权".into()
        } else if openai_oauth.pending {
            "正在等待浏览器完成 ChatGPT 授权…".into()
        } else {
            "通过官方 Sign in with ChatGPT 使用您的 ChatGPT / Codex 订阅额度（默认模型 gpt-6.2-sol），支持多账号登录与切换".into()
        }
    } else if settings.openai.has_api_key {
        format!("密钥已保存在{key_scope} ({})", settings.openai.api_key_masked)
    } else {
        "尚未填写 API Key".into()
    };
    let gr_hint = if settings.grok.has_api_key {
        format!("密钥已保存在{key_scope} ({})", settings.grok.api_key_masked)
    } else {
        "尚未填写 API Key".into()
    };
    let gm_hint = if use_google_ai_studio {
        if settings.google_ai_studio.has_api_key {
            format!(
                "密钥已保存在{key_scope} ({})",
                settings.google_ai_studio.api_key_masked
            )
        } else {
            "使用在 Google AI Studio 创建的 API Key".into()
        }
    } else if settings.gemini.has_api_key {
        format!(
            "已配置 API Key ({}) · 支持 Vertex AI 与 GCP ADC",
            settings.gemini.api_key_masked
        )
    } else if !settings.gemini.project.trim().is_empty() {
        let loc = if settings.gemini.location.trim().is_empty() {
            "global"
        } else {
            settings.gemini.location.trim()
        };
        format!(
            "已配置 GCP 项目 ({} · {})",
            settings.gemini.project.trim(),
            loc
        )
    } else if !settings.gemini.credentials_file.trim().is_empty() {
        "已配置服务账号 JSON".into()
    } else if !settings.gemini.base_url.trim().is_empty() {
        "已配置自定义端点".into()
    } else {
        "填写 Vertex AI API Key，或填写 GCP Project ID 配合本机 gcloud ADC / 服务账号 JSON".into()
    };

    let search_settings = |source: &'static str| {
        let (saved, _) = inputs.model_fields(source, settings);
        let picker = inputs.pickers.get(source);
        let use_deepseek_native_search = normalize_deepseek_web_search_mode(
            picker
                .and_then(|p| p.search_mode.as_deref())
                .unwrap_or(&saved.web_search_mode),
        ) == DEEPSEEK_WEB_SEARCH_MODE_NATIVE;
        let normalized_priority = normalize_deepseek_web_search_priority(
            picker
                .and_then(|p| p.search_priority.as_deref())
                .unwrap_or(&saved.web_search_priority),
        );
        let provider_configured = |prov: &str| match prov {
            "openai" => configured_flags[1],
            "gemini" => configured_flags[3],
            "grok" => configured_flags[4],
            _ => false,
        };
        let effective_search_provider = normalized_priority
            .iter()
            .find(|prov| provider_configured(prov.as_str()))
            .cloned();

        v_flex()
            .pt_3()
            .border_t_1()
            .border_color(theme.border.opacity(0.6))
            .gap_2p5()
            .child(
                a11y_label(named_id(format!("settings-field:models.{source}.web-search:label")), "网络搜索")
                    .text_size(typography::SETTINGS_LABEL)
                    .font_medium()
                    .text_color(theme.muted_foreground),
            )
            .child(render_radio_group(
                if source == "deepseek" {
                    "tuka.settings.models.deepseek.web-search-mode"
                } else {
                    "tuka.settings.models.opencode-go.web-search-mode"
                },
                &["DeepSeek 原生（产生 DeepSeek 费用）", "其他模型内置搜索能力"],
                usize::from(!use_deepseek_native_search),
                move |this, index, window, cx| {
                    let mode = if index == 0 {
                        DEEPSEEK_WEB_SEARCH_MODE_NATIVE
                    } else {
                        DEEPSEEK_WEB_SEARCH_MODE_HOSTED
                    };
                    on_select_search_mode(this, source, mode.to_owned(), window, cx);
                },
                cx,
            ))
            .when(use_deepseek_native_search, |section| {
                section.child(
                    div()
                        .p_3()
                        .rounded(px(10.))
                        .bg(theme.muted.opacity(if is_dark { 0.45 } else { 0.65 }))
                        .border_1()
                        .border_color(card_border)
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(if source == "opencode-go" && !configured_flags[2] {
                            "请先在 DeepSeek 设置中填写 API Key，或选择其他模型内置搜索。未配置不影响普通对话。"
                        } else {
                            "使用 DeepSeek 设置中的 API Key 和 Base URL 调用独立搜索接口，费用由 DeepSeek 账户承担。"
                        }),
                )
            })
            .when(!use_deepseek_native_search, |section| {
                let total = normalized_priority.len();
                let mut list = v_flex()
                    .id(named_id(format!("{source}-web-search-priority-list")))
                    .accessibility_id(format!("tuka.settings.models.{source}.web-search-priority"))
                    .role(Role::List)
                    .aria_label("联网搜索模型提供商优先级")
                    .gap_1p5();
                for (idx, prov) in normalized_priority.iter().enumerate() {
                    let label = deepseek_web_search_provider_label(prov);
                    let is_configured = provider_configured(prov);
                    let is_effective =
                        effective_search_provider.as_deref() == Some(prov.as_str());
                    let row_bg = if is_effective {
                        theme.background.opacity(if is_dark { 0.85 } else { 0.96 })
                    } else {
                        theme.background.opacity(if is_dark { 0.45 } else { 0.7 })
                    };
                    let row_border = if is_effective {
                        ring.opacity(0.65)
                    } else {
                        card_border
                    };
                    list = list.child(
                        h_flex()
                            .id(named_id(format!("{source}-search-priority:{prov}")))
                            .accessibility_id(format!(
                                "tuka.settings.models.{source}.web-search-priority.{prov}"
                            ))
                            .role(Role::ListItem)
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(8.))
                            .bg(row_bg)
                            .border_1()
                            .border_color(row_border)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .size(px(18.))
                                            .rounded_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .bg(if is_effective {
                                                theme.primary.opacity(0.14)
                                            } else {
                                                theme.muted
                                            })
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(if is_effective {
                                                theme.primary
                                            } else {
                                                theme.muted_foreground
                                            })
                                            .child(format!("{}", idx + 1)),
                                    )
                                    .child(model_logo_icon(prov, cx).size(px(15.)))
                                    .child(
                                        div()
                                            .text_sm()
                                            .when(is_effective, |d| d.font_medium())
                                            .text_color(if is_configured {
                                                theme.foreground
                                            } else {
                                                theme.muted_foreground
                                            })
                                            .child(label),
                                    )
                                    .when(is_effective, |r| {
                                        r.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_full()
                                                .bg(theme.primary.opacity(0.14))
                                                .text_xs()
                                                .font_medium()
                                                .text_color(theme.primary)
                                                .child("当前生效"),
                                        )
                                    })
                                    .when(!is_effective && is_configured, |r| {
                                        r.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_full()
                                                .bg(theme.success.opacity(if is_dark {
                                                    0.16
                                                } else {
                                                    0.10
                                                }))
                                                .text_xs()
                                                .text_color(theme.success)
                                                .child("已配置"),
                                        )
                                    })
                                    .when(!is_configured, |r| {
                                        r.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_full()
                                                .bg(theme.muted)
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child("未配置"),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new(named_id(format!(
                                            "{source}-search-priority-up:{prov}"
                                        )))
                                        .accessibility_id(format!(
                                            "tuka.settings.models.{source}.web-search-priority.{prov}.up"
                                        ))
                                        .accessibility_label(format!("提高 {label} 搜索优先级"))
                                        .tooltip("上移")
                                        .secondary()
                                        .xsmall()
                                        .icon(Icon::new(IconName::ArrowUp).xsmall())
                                        .disabled(idx == 0)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_move_search_priority(
                                                this, source, idx, -1, window, cx,
                                            );
                                        })),
                                    )
                                    .child(
                                        Button::new(named_id(format!(
                                            "{source}-search-priority-down:{prov}"
                                        )))
                                        .accessibility_id(format!(
                                            "tuka.settings.models.{source}.web-search-priority.{prov}.down"
                                        ))
                                        .accessibility_label(format!("降低 {label} 搜索优先级"))
                                        .tooltip("下移")
                                        .secondary()
                                        .xsmall()
                                        .icon(Icon::new(IconName::ArrowDown).xsmall())
                                        .disabled(idx + 1 >= total)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_move_search_priority(
                                                this, source, idx, 1, window, cx,
                                            );
                                        })),
                                    ),
                            ),
                    );
                }
                section.child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded(px(10.))
                        .bg(theme.muted.opacity(if is_dark { 0.45 } else { 0.65 }))
                        .border_1()
                        .border_color(card_border)
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("按优先级顺序自动选用首个已配置模型的内置联网搜索能力："),
                        )
                        .child(list)
                        .when(effective_search_provider.is_none(), |box_el| {
                            box_el.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.warning)
                                    .child("未配置可用的搜索模型，请先配置任一候选模型或切换为「DeepSeek 原生」。"),
                            )
                        }),
                )
            })
    };

    v_flex()
        .w_full()
        .gap_4()
        .child(
            render_section_card(
                "models.default",
                "默认对话模型",
                "默认模型用于新建桌面对话、飞书对话与定时任务。",
                cx,
            )
            .child(default_bar)
            .when(!default_summary.is_empty(), |card| {
                card.child(div().text_sm().text_color(quiet).child(default_summary))
            }),
        )
        .child(
            render_section_card_with_header(
                "models.opencode-go",
                "OpenCode Go",
                "填写订阅工作区的 API Key。使用 DeepSeek 时，请在 OpenCode 隐私设置中开启「允许使用托管在中国的模型」。",
                Some(model_logo_badge("opencode-go", cx)),
                Some(render_config_badge(
                    configured_flags[0],
                    if configured_flags[0] { "已配置" } else { "未配置" },
                    cx,
                )),
                cx,
            )
            .child(
                h_flex().gap_3().items_end()
                    .child(render_labeled_input(
                        "models.opencode-go.key",
                        "API Key",
                        "OpenCode Go API Key",
                        &inputs.opencode_key,
                        Some(InputContentType::Password),
                        cx,
                    ))
                    .child(clear_key("opencode-go", settings.opencode_go.has_api_key))
                    .child(render_labeled_input(
                        "models.opencode-go.model",
                        &format!("模型名（留空默认 {}）", settings.opencode_go.default_model("opencode-go")),
                        "OpenCode Go 模型名",
                        &inputs.opencode_model,
                        None,
                        cx,
                    )),
            )
            .child(render_picker("opencode-go", settings, inputs, cx, refresh, choose))
            .when(
                configured_flags[0] && !inputs.provider_connection_dirty("opencode-go", settings, cx),
                |card| {
                    card.child(render_opencode_usage_panel(
                        &inputs.opencode_usage,
                        cx,
                        on_query_usage,
                    ))
                },
            )
            .child(search_settings("opencode-go")),
        )
        .child(
            render_section_card_with_header(
                "models.openai",
                "OpenAI (Responses API)",
                &oa_hint,
                Some(model_logo_badge("openai", cx)),
                Some(render_config_badge(
                    openai_configured,
                    if openai_configured {
                        "已配置"
                    } else if use_openai_oauth && openai_oauth.needs_reauth {
                        "需重登"
                    } else {
                        "未配置"
                    },
                    cx,
                )),
                cx,
            )
            .when(oauth_available,|card|card.child(render_radio_group(
                "tuka.settings.models.openai.mode",
                &["Sign in with ChatGPT（订阅额度）", "API Key"],
                usize::from(!use_openai_oauth),
                move |this, index, window, cx| {
                    on_select_openai_mode(this, index == 0, window, cx);
                },
                cx,
            )))
            .when(use_openai_oauth, |card| {
                let auth_url_copy = openai_oauth_authorize_url.map(str::to_string);
                let accounts = openai_oauth.accounts.clone();
                let acct_count = accounts.len();
                let is_pending = openai_oauth.pending;
                let is_connected = openai_oauth.connected || acct_count > 0;
                let status_text = if is_pending {
                    if openai_oauth.pending_mode == "add" && acct_count > 0 {
                        "正在等待系统浏览器完成新账号授权…（如需使用其他浏览器或无痕窗口，可复制链接）".to_string()
                    } else {
                        "正在等待系统浏览器完成授权回调…".to_string()
                    }
                } else if openai_oauth_ready {
                    let who = if !openai_oauth.email.is_empty() {
                        openai_oauth.email.as_str()
                    } else if !openai_oauth.name.is_empty() {
                        openai_oauth.name.as_str()
                    } else {
                        "ChatGPT 账号"
                    };
                    if acct_count > 1 {
                        format!(
                            "当前使用：{who} · 已登录 {acct_count} 个账号（直连官方 https://api.openai.com/v1）"
                        )
                    } else {
                        format!("已连接：{who}（直连官方 https://api.openai.com/v1）")
                    }
                } else if openai_oauth.needs_reauth {
                    if acct_count > 1 {
                        "当前账号授权令牌已失效，请重新授权或切换到下方其他可用账号".to_string()
                    } else {
                        "授权令牌已失效，请重新点击下方按钮完成登录".to_string()
                    }
                } else if openai_oauth.connected && !openai_oauth.plan_usage_granted {
                    "已登录但缺少 chatgpt.tokens.use.direct 权限，请重新授权并允许使用订阅额度".to_string()
                } else {
                    "未登录 ChatGPT 账号。点击登录后将在本机默认浏览器打开 OpenAI 官方授权页。".to_string()
                };
                let status_dot = if openai_oauth_ready {
                    theme.success
                } else if openai_oauth.needs_reauth
                    || (openai_oauth.connected && !openai_oauth.plan_usage_granted)
                {
                    theme.warning
                } else {
                    quiet
                };
                let last_err = openai_oauth.last_error.clone();
                let codex_usage = &inputs.codex_usage;
                let codex_usage_pending = codex_usage.is_pending();
                let codex_snapshot = codex_usage.snapshot.as_ref();
                let codex_matched_id = codex_usage.matched_account_id(&accounts);
                let codex_meters = codex_usage.meters();
                let codex_error = codex_usage.error.clone();
                let track_bg = theme.border.opacity(if is_dark { 0.90 } else { 0.85 });

                let mut email_counts: std::collections::HashMap<String, usize> =
                    std::collections::HashMap::new();
                for acct in &accounts {
                    let key = acct.email.trim().to_ascii_lowercase();
                    if !key.is_empty() {
                        *email_counts.entry(key).or_insert(0) += 1;
                    }
                }

                card.child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded(px(10.))
                        .bg(theme.muted.opacity(if is_dark { 0.45 } else { 0.65 }))
                        .border_1()
                        .border_color(card_border)
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .flex_1()
                                        .min_w_0()
                                        .child(div().size(px(8.)).rounded_full().bg(status_dot))
                                        .child(
                                            a11y_status(
                                                "openai-oauth-status-text",
                                                status_text.clone(),
                                                status_text,
                                            )
                                            .text_sm()
                                            .text_color(theme.foreground),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .when(is_pending, |row| {
                                            row.when_some(auth_url_copy.clone(), |r, url| {
                                                r.child(copy_button(
                                                    "openai-oauth-copy-url",
                                                    url,
                                                    "复制授权链接",
                                                    Some("复制链接"),
                                                    cx,
                                                ))
                                            })
                                            .child(
                                                Button::new("openai-oauth-cancel")
                                                    .secondary()
                                                    .xsmall()
                                                    .label("取消")
                                                    .disabled(openai_oauth_busy)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            on_cancel_openai_oauth(
                                                                this, window, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        })
                                        .when(!is_pending && is_connected && !accounts.is_empty(), |row| {
                                            row.child(
                                                Button::new("openai-oauth-usage-refresh")
                                                    .secondary()
                                                    .xsmall()
                                                    .icon(Icon::new(IconName::RefreshCw).xsmall())
                                                    .label(if codex_usage_pending {
                                                        "刷新中…"
                                                    } else {
                                                        "刷新用量"
                                                    })
                                                    .tooltip("读取本机 ~/.codex/auth.json 查询订阅用量，模型页可见时约每 5 分钟自动刷新")
                                                    .disabled(codex_usage_pending)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        on_query_codex_usage(this, cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new("openai-oauth-add-account")
                                                    .secondary()
                                                    .xsmall()
                                                    .icon(Icon::new(IconName::Plus).xsmall())
                                                    .label("添加账号")
                                                    .disabled(openai_oauth_busy)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            on_start_openai_oauth(
                                                                this, true, None, window, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        })
                                        .when(!is_pending && is_connected && accounts.is_empty(), |row| {
                                            row.child(
                                                Button::new("openai-oauth-reauth")
                                                    .secondary()
                                                    .xsmall()
                                                    .label("重新授权")
                                                    .disabled(openai_oauth_busy)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            on_start_openai_oauth(
                                                                this, false, None, window, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new("openai-oauth-logout")
                                                    .ghost()
                                                    .xsmall()
                                                    .label("退出登录")
                                                    .disabled(openai_oauth_busy)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            on_logout_openai_oauth(
                                                                this, None, window, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        })
                                        .when(!is_pending && !is_connected, |row| {
                                            row.child(
                                                Button::new("openai-oauth-login")
                                                    .primary()
                                                    .small()
                                                    .label("使用 ChatGPT 登录")
                                                    .disabled(openai_oauth_busy)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            on_start_openai_oauth(
                                                                this, true, None, window, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        }),
                                ),
                        )
                        .when(!accounts.is_empty(), |box_el| {
                            let mut list = v_flex()
                                .id("openai-oauth-accounts-list")
                                .role(Role::List)
                                .aria_label("已登录的 ChatGPT 账号列表")
                                .gap_1p5();
                            for (idx, acct) in accounts.iter().enumerate() {
                                let acct_id_switch = acct.id.clone();
                                let acct_id_reauth = acct.id.clone();
                                let acct_id_logout = acct.id.clone();
                                let is_active = acct.active;
                                let is_ready = acct.is_ready();
                                let dot_color = if is_ready {
                                    theme.success
                                } else {
                                    theme.warning
                                };
                                let label = acct.display_label();
                                let matched_codex = codex_matched_id
                                    .as_deref()
                                    .is_some_and(|id| id == acct.id);
                                let effective_plan = if !acct.plan_type.trim().is_empty() {
                                    acct.plan_type.as_str()
                                } else if matched_codex {
                                    codex_snapshot
                                        .map(|s| s.plan_type.as_str())
                                        .unwrap_or("")
                                } else {
                                    ""
                                };
                                let plan_label = format_openai_plan_label(effective_plan);
                                let show_codex_meters =
                                    matched_codex && codex_snapshot.is_some_and(|s| s.available);
                                let show_codex_expired = matched_codex
                                    && codex_snapshot.is_some_and(|s| {
                                        !s.available && s.reason == "token_expired"
                                    });
                                let show_codex_inline = show_codex_meters || show_codex_expired;
                                let dup_email = email_counts
                                    .get(&acct.email.trim().to_ascii_lowercase())
                                    .copied()
                                    .unwrap_or(0)
                                    > 1;
                                let mut meta_parts: Vec<String> = Vec::new();
                                if !acct.name.trim().is_empty()
                                    && !acct.name.trim().eq_ignore_ascii_case(acct.email.trim())
                                {
                                    meta_parts.push(acct.name.trim().to_string());
                                }
                                if dup_email && !acct.chatgpt_account_id.trim().is_empty() {
                                    let raw_ws = acct.chatgpt_account_id.trim();
                                    let short_ws: String = raw_ws
                                        .chars()
                                        .rev()
                                        .take(6)
                                        .collect::<String>()
                                        .chars()
                                        .rev()
                                        .collect();
                                    meta_parts.push(format!("Workspace · {short_ws}"));
                                }
                                let sub_meta = meta_parts.join(" · ");
                                let acct_err = acct.last_error.clone();
                                let row_bg = if is_active {
                                    theme.background.opacity(if is_dark { 0.85 } else { 0.96 })
                                } else {
                                    theme.background.opacity(if is_dark { 0.45 } else { 0.7 })
                                };
                                let row_border = if is_active {
                                    ring.opacity(0.65)
                                } else {
                                    card_border
                                };
                                list = list.child(
                                    h_flex()
                                        .id(named_id(format!("openai-oauth-account-{idx}")))
                                        .role(Role::ListItem)
                                        .items_center()
                                        .justify_between()
                                        .gap_3()
                                        .px_3()
                                        .py_2()
                                        .rounded(px(8.))
                                        .bg(row_bg)
                                        .border_1()
                                        .border_color(row_border)
                                        .child(
                                            v_flex()
                                                .when(!show_codex_inline, |col| col.flex_1())
                                                .when(show_codex_inline, |col| {
                                                    col.flex_shrink(1.0).max_w(px(280.))
                                                })
                                                .min_w_0()
                                                .gap_1()
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .min_w_0()
                                                        .child(
                                                            div()
                                                                .size(px(7.))
                                                                .flex_shrink_0()
                                                                .rounded_full()
                                                                .bg(dot_color),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_sm()
                                                                .when(is_active, |d| d.font_medium())
                                                                .text_color(theme.foreground)
                                                                .truncate()
                                                                .child(label.clone()),
                                                        )
                                                        .when(is_active, |r| {
                                                            r.child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .px_1p5()
                                                                    .py_0p5()
                                                                    .rounded_full()
                                                                    .bg(theme.primary.opacity(0.14))
                                                                    .text_xs()
                                                                    .font_medium()
                                                                    .text_color(theme.primary)
                                                                    .child("当前使用"),
                                                            )
                                                        })
                                                        .when(acct.needs_reauth, |r| {
                                                            r.child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .px_1p5()
                                                                    .py_0p5()
                                                                    .rounded_full()
                                                                    .bg(theme.warning.opacity(0.16))
                                                                    .text_xs()
                                                                    .text_color(theme.warning)
                                                                    .child("需重登"),
                                                            )
                                                        })
                                                        .when(
                                                            !acct.needs_reauth
                                                                && !acct.plan_usage_granted,
                                                            |r| {
                                                                r.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .px_1p5()
                                                                        .py_0p5()
                                                                        .rounded_full()
                                                                        .bg(theme
                                                                            .warning
                                                                            .opacity(0.16))
                                                                        .text_xs()
                                                                        .text_color(theme.warning)
                                                                        .child("缺少额度权限"),
                                                                )
                                                            },
                                                        ),
                                                )
                                                .when(
                                                    !plan_label.is_empty() || !sub_meta.is_empty(),
                                                    |col| {
                                                        col.child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1p5()
                                                                .min_w_0()
                                                                .when(!plan_label.is_empty(), |r| {
                                                                    r.child(
                                                                        div()
                                                                            .flex_shrink_0()
                                                                            .px_1p5()
                                                                            .rounded(px(4.))
                                                                            .bg(theme.muted)
                                                                            .text_size(px(11.))
                                                                            .line_height(px(16.))
                                                                            .font_medium()
                                                                            .text_color(
                                                                                theme.muted_foreground,
                                                                            )
                                                                            .child(plan_label),
                                                                    )
                                                                })
                                                                .when(!sub_meta.is_empty(), |r| {
                                                                    r.child(
                                                                        div()
                                                                            .text_xs()
                                                                            .text_color(
                                                                                theme.muted_foreground,
                                                                            )
                                                                            .truncate()
                                                                            .child(sub_meta),
                                                                    )
                                                                }),
                                                        )
                                                    },
                                                )
                                                .when(!acct_err.is_empty(), |col| {
                                                    col.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(theme.danger)
                                                            .child(acct_err),
                                                    )
                                                }),
                                        )
                                        .when(show_codex_inline, |row| {
                                            let mut slot = h_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .items_center()
                                                .justify_start()
                                                .gap_3()
                                                .pl_3()
                                                .border_l_1()
                                                .border_color(card_border);
                                            if show_codex_meters {
                                                let snapshot = codex_snapshot.unwrap();
                                                if codex_meters.is_empty() {
                                                    let summary = if snapshot
                                                        .credits
                                                        .as_ref()
                                                        .is_some_and(|c| c.unlimited)
                                                    {
                                                        "无限额度"
                                                    } else {
                                                        "当前无窗口限制"
                                                    };
                                                    slot = slot.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(theme.muted_foreground)
                                                            .child(summary),
                                                    );
                                                } else if codex_meters.len() == 1 {
                                                    let meter = &codex_meters[0];
                                                    let level = usage_level(meter.percent);
                                                    let bar_color = match level {
                                                        UsageLevel::Normal => theme.primary,
                                                        UsageLevel::Warning => theme.warning,
                                                        UsageLevel::Danger => theme.danger,
                                                    };
                                                    let percent_color = match level {
                                                        UsageLevel::Normal => theme.foreground,
                                                        UsageLevel::Warning => theme.warning,
                                                        UsageLevel::Danger => theme.danger,
                                                    };
                                                    let ratio = (meter.percent as f32 / 100.0)
                                                        .clamp(0.0, 1.0);
                                                    let aria_label = match &meter.reset_text {
                                                        Some(reset) => format!(
                                                            "{}已用 {}%，{}",
                                                            meter.title, meter.percent, reset
                                                        ),
                                                        None => format!(
                                                            "{}已用 {}%",
                                                            meter.title, meter.percent
                                                        ),
                                                    };
                                                    let tile = v_flex()
                                                        .id(named_id(format!(
                                                            "openai-oauth-usage:{idx}:{}",
                                                            meter.id
                                                        )))
                                                        .role(Role::Group)
                                                        .aria_label(aria_label)
                                                        .flex_1()
                                                        .min_w(px(160.))
                                                        .max_w(px(320.))
                                                        .gap_1p5()
                                                        .child(
                                                            h_flex()
                                                                .w_full()
                                                                .items_baseline()
                                                                .justify_between()
                                                                .gap_2()
                                                                .child(
                                                                    h_flex()
                                                                        .items_baseline()
                                                                        .gap_1p5()
                                                                        .min_w_0()
                                                                        .child(
                                                                            div()
                                                                                .flex_shrink_0()
                                                                                .text_xs()
                                                                                .font_medium()
                                                                                .text_color(
                                                                                    theme.foreground,
                                                                                )
                                                                                .child(
                                                                                    meter.title
                                                                                        .clone(),
                                                                                ),
                                                                        )
                                                                        .when_some(
                                                                            meter.reset_text
                                                                                .clone(),
                                                                            |r, reset| {
                                                                                r.child(
                                                                                    div()
                                                                                        .text_xs()
                                                                                        .text_color(
                                                                                            quiet,
                                                                                        )
                                                                                        .truncate()
                                                                                        .child(format!(
                                                                                            "· {reset}"
                                                                                        )),
                                                                                )
                                                                            },
                                                                        ),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .text_xs()
                                                                        .font_semibold()
                                                                        .text_color(percent_color)
                                                                        .child(format!(
                                                                            "{}%",
                                                                            meter.percent
                                                                        )),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .w_full()
                                                                .h(px(4.))
                                                                .rounded_full()
                                                                .overflow_hidden()
                                                                .bg(track_bg)
                                                                .child(
                                                                    div()
                                                                        .h_full()
                                                                        .w(gpui::relative(ratio))
                                                                        .rounded_full()
                                                                        .bg(bar_color),
                                                                ),
                                                        );
                                                    slot = slot.child(tile);
                                                } else {
                                                    for (m_idx, meter) in
                                                        codex_meters.iter().enumerate()
                                                    {
                                                        let level = usage_level(meter.percent);
                                                        let bar_color = match level {
                                                            UsageLevel::Normal => theme.primary,
                                                            UsageLevel::Warning => theme.warning,
                                                            UsageLevel::Danger => theme.danger,
                                                        };
                                                        let percent_color = match level {
                                                            UsageLevel::Normal => theme.foreground,
                                                            UsageLevel::Warning => theme.warning,
                                                            UsageLevel::Danger => theme.danger,
                                                        };
                                                        let ratio = (meter.percent as f32 / 100.0)
                                                            .clamp(0.0, 1.0);
                                                        let aria_label = match &meter.reset_text {
                                                            Some(reset) => format!(
                                                                "{}已用 {}%，{}",
                                                                meter.title, meter.percent, reset
                                                            ),
                                                            None => format!(
                                                                "{}已用 {}%",
                                                                meter.title, meter.percent
                                                            ),
                                                        };
                                                        let mut tile = v_flex()
                                                            .id(named_id(format!(
                                                                "openai-oauth-usage:{idx}:{}",
                                                                meter.id
                                                            )))
                                                            .role(Role::Group)
                                                            .aria_label(aria_label)
                                                            .flex_1()
                                                            .min_w(px(120.))
                                                            .max_w(px(200.))
                                                            .gap_1()
                                                            .when(m_idx > 0, |el| {
                                                                el.pl_3()
                                                                    .border_l_1()
                                                                    .border_color(card_border)
                                                            })
                                                            .child(
                                                                h_flex()
                                                                    .w_full()
                                                                    .items_baseline()
                                                                    .justify_between()
                                                                    .gap_1p5()
                                                                    .child(
                                                                        div()
                                                                            .text_xs()
                                                                            .font_medium()
                                                                            .text_color(
                                                                                theme.foreground,
                                                                            )
                                                                            .child(
                                                                                meter.title.clone(),
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_xs()
                                                                            .font_semibold()
                                                                            .text_color(
                                                                                percent_color,
                                                                            )
                                                                            .child(format!(
                                                                                "{}%",
                                                                                meter.percent
                                                                            )),
                                                                    ),
                                                            )
                                                            .child(
                                                                div()
                                                                    .w_full()
                                                                    .h(px(4.))
                                                                    .rounded_full()
                                                                    .overflow_hidden()
                                                                    .bg(track_bg)
                                                                    .child(
                                                                        div()
                                                                            .h_full()
                                                                            .w(gpui::relative(
                                                                                ratio,
                                                                            ))
                                                                            .rounded_full()
                                                                            .bg(bar_color),
                                                                    ),
                                                            );
                                                        if let Some(reset) = &meter.reset_text {
                                                            tile = tile.child(
                                                                div()
                                                                    .text_size(px(11.))
                                                                    .line_height(px(14.))
                                                                    .text_color(quiet)
                                                                    .truncate()
                                                                    .child(reset.clone()),
                                                            );
                                                        }
                                                        slot = slot.child(tile);
                                                    }
                                                }
                                                if snapshot.limit_reached {
                                                    slot = slot.child(
                                                        div()
                                                            .px_1p5()
                                                            .py_0p5()
                                                            .rounded_full()
                                                            .bg(theme.danger.opacity(0.14))
                                                            .text_xs()
                                                            .text_color(theme.danger)
                                                            .child("已达上限"),
                                                    );
                                                }
                                                if let Some(err) = codex_error.clone() {
                                                    slot = slot.child(
                                                        div()
                                                            .id(named_id(format!(
                                                                "openai-oauth-usage-stale:{idx}"
                                                            )))
                                                            .px_1p5()
                                                            .py_0p5()
                                                            .rounded_full()
                                                            .bg(theme.warning.opacity(if is_dark {
                                                                0.16
                                                            } else {
                                                                0.12
                                                            }))
                                                            .border_1()
                                                            .border_color(
                                                                theme.warning.opacity(0.30),
                                                            )
                                                            .text_xs()
                                                            .text_color(theme.warning)
                                                            .tooltip(move |window, cx| {
                                                                Tooltip::new(err.clone())
                                                                    .build(window, cx)
                                                            })
                                                            .child("刷新失败"),
                                                    );
                                                }
                                            } else if show_codex_expired {
                                                let msg = codex_snapshot
                                                    .map(|s| s.message.clone())
                                                    .filter(|m| !m.is_empty())
                                                    .unwrap_or_else(|| {
                                                        "本机 Codex CLI 登录凭据已过期，请先重新登录 Codex 后刷新".to_string()
                                                    });
                                                slot = slot.child(
                                                    div()
                                                        .id(named_id(format!(
                                                            "openai-oauth-usage-expired:{idx}"
                                                        )))
                                                        .px_2()
                                                        .py_1()
                                                        .rounded(px(6.))
                                                        .bg(theme.warning.opacity(if is_dark {
                                                            0.14
                                                        } else {
                                                            0.10
                                                        }))
                                                        .border_1()
                                                        .border_color(theme.warning.opacity(0.28))
                                                        .text_xs()
                                                        .text_color(theme.warning)
                                                        .tooltip(move |window, cx| {
                                                            Tooltip::new(msg.clone())
                                                                .build(window, cx)
                                                        })
                                                        .child("Codex 凭据已过期，请重新登录后刷新"),
                                                );
                                            }
                                            row.child(slot)
                                        })
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .flex_shrink_0()
                                                .when(!is_active, |r| {
                                                    r.child(
                                                        Button::new(named_id(format!(
                                                            "openai-oauth-switch-{idx}"
                                                        )))
                                                        .secondary()
                                                        .xsmall()
                                                        .label("切换")
                                                        .disabled(openai_oauth_busy || is_pending)
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                on_switch_openai_oauth(
                                                                    this,
                                                                    acct_id_switch.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                    )
                                                })
                                                .child({
                                                    let btn = Button::new(named_id(format!(
                                                        "openai-oauth-reauth-{idx}"
                                                    )))
                                                    .xsmall()
                                                    .label("重新授权")
                                                    .disabled(openai_oauth_busy || is_pending)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            on_start_openai_oauth(
                                                                this,
                                                                false,
                                                                Some(acct_id_reauth.clone()),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ));
                                                    if !is_ready {
                                                        btn.secondary()
                                                    } else {
                                                        btn.ghost()
                                                    }
                                                })
                                                .child(
                                                    Button::new(named_id(format!(
                                                        "openai-oauth-logout-{idx}"
                                                    )))
                                                    .ghost()
                                                    .xsmall()
                                                    .label("退出")
                                                    .disabled(openai_oauth_busy || is_pending)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            on_logout_openai_oauth(
                                                                this,
                                                                Some(acct_id_logout.clone()),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                                ),
                                        ),
                                );
                            }
                            box_el.child(list)
                        })
                        .when_some(
                            if accounts.is_empty() {
                                None
                            } else if codex_matched_id.is_none() {
                                if let Some(snap) = codex_snapshot.filter(|s| s.available) {
                                    let codex_who = if !snap.email.trim().is_empty() {
                                        snap.email.trim()
                                    } else if !snap.name.trim().is_empty() {
                                        snap.name.trim()
                                    } else {
                                        "未知用户"
                                    };
                                    Some((
                                        format!(
                                            "本机 ~/.codex/auth.json 登录账号（{codex_who}）与以上已登录账号不匹配，未关联用量"
                                        ),
                                        false,
                                    ))
                                } else if let Some(err) = codex_error {
                                    Some((format!("本机 Codex 用量查询失败：{err}"), true))
                                } else {
                                    None
                                }
                            } else {
                                None
                            },
                            |box_el, (hint, is_warn)| {
                                box_el.child(
                                    div()
                                        .text_xs()
                                        .text_color(if is_warn {
                                            theme.warning
                                        } else {
                                            quiet
                                        })
                                        .child(hint),
                                )
                            },
                        )
                        .when(!last_err.is_empty(), |box_el| {
                            box_el.child(
                                a11y_alert("openai-oauth-error", last_err)
                                    .text_xs()
                                    .text_color(theme.danger),
                            )
                        })
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    a11y_label(
                                        "openai-oauth-policy-note",
                                        "OpenAI 官方政策说明：Sign in with ChatGPT 允许开源本地应用经您授权直接使用 Plus / Pro / Business 套餐内的 ChatGPT / Codex 订阅额度（不会访问您的聊天记录与 Memory）。令牌仅保存在本机 0600 文件中，直连官方接口并自动使用本地上下文压缩；您可随时在 ChatGPT 设置中限制每周用量或撤销授权。",
                                    )
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_3()
                                        .child(
                                            Button::new("openai-oauth-terms-link")
                                                .link()
                                                .xsmall()
                                                .label("Sign in with ChatGPT 官方条款 ↗")
                                                .on_click(|_, _, cx| {
                                                    cx.open_url("https://openai.com/policies/sign-in-with-chatgpt-terms/");
                                                }),
                                        )
                                        .child(
                                            Button::new("openai-oauth-docs-link")
                                                .link()
                                                .xsmall()
                                                .label("OpenAI 官方 DevKit ↗")
                                                .on_click(|_, _, cx| {
                                                    cx.open_url("https://github.com/openai/sign-in-with-chatgpt-devkit");
                                                }),
                                        )
                                        .child(
                                            Button::new("openai-oauth-usage-link")
                                                .link()
                                                .xsmall()
                                                .label("管理 ChatGPT 用量上限 ↗")
                                                .on_click(|_, _, cx| {
                                                    cx.open_url("https://chatgpt.com/settings/usage");
                                                }),
                                        ),
                                ),
                        ),
                )
                .child(render_labeled_input(
                    "models.openai.oauth-model",
                    &format!("模型名（留空默认 {}）", settings.openai.default_model("openaiOAuth")),
                    "OpenAI 模型名",
                    &inputs.openai_oauth_model,
                    None,
                    cx,
                ))
            })
            .when(!use_openai_oauth, |card| {
                card.child(
                    h_flex()
                        .gap_3()
                        .items_end()
                        .child(render_labeled_input(
                            "models.openai.key",
                            "API Key",
                            "OpenAI API Key",
                            &inputs.openai_key,
                            Some(InputContentType::Password),
                            cx,
                        ))
                        .child(clear_key("openai", settings.openai.has_api_key))
                        .child(render_labeled_input(
                            "models.openai.model",
                            &format!("模型名（留空默认 {}）", settings.openai.default_model("openai")),
                            "OpenAI 模型名",
                            &inputs.openai_model,
                            None,
                            cx,
                        )),
                )
                .child(render_labeled_input(
                    "models.openai.base",
                    "Base URL",
                    "OpenAI Base URL",
                    &inputs.openai_base,
                    Some(InputContentType::Url),
                    cx,
                ))
            })
            .child(render_picker(if use_openai_oauth { "openaiOAuth" } else { "openai" }, settings, inputs, cx, refresh, choose)),
        )
        .child(
            render_section_card_with_header(
                "models.deepseek",
                "DeepSeek (deepseek-flash)",
                &ds_hint,
                Some(model_logo_badge("deepseek", cx)),
                Some(render_config_badge(
                    settings.deepseek.has_api_key,
                    if settings.deepseek.has_api_key {
                        "已配置"
                    } else {
                        "未配置"
                    },
                    cx,
                )),
                cx,
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_end()
                    .child(render_labeled_input(
                        "models.deepseek.key",
                        "API Key",
                        "DeepSeek API Key",
                        &inputs.deepseek_key,
                        Some(InputContentType::Password),
                        cx,
                    ))
                    .child(clear_key("deepseek", settings.deepseek.has_api_key)),
            )
            .child(render_labeled_input(
                "models.deepseek.base",
                "Base URL",
                "DeepSeek Base URL",
                &inputs.deepseek_base,
                Some(InputContentType::Url),
                cx,
            ))
            .child(render_picker("deepseek", settings, inputs, cx, refresh, choose))
            .child(search_settings("deepseek")),
        )
        .child(
            render_section_card_with_header(
                "models.gemini",
                "Gemini",
                &gm_hint,
                Some(model_logo_badge("gemini", cx)),
                Some(render_config_badge(
                    gemini_configured,
                    if gemini_configured {
                        "已配置"
                    } else {
                        "未配置"
                    },
                    cx,
                )),
                cx,
            )
            .child(render_radio_group(
                "tuka.settings.models.gemini.mode",
                &["Google AI Studio", "Vertex AI"],
                usize::from(!use_google_ai_studio),
                move |this, index, window, cx| {
                    on_select_gemini_mode(this, index == 0, window, cx);
                },
                cx,
            ))
            .when(use_google_ai_studio, |card| {
                card.child(
                    h_flex()
                        .gap_3()
                        .child(render_labeled_input(
                            "models.gemini.ai-studio.key",
                            "Google AI Studio API Key",
                            "Google AI Studio API Key",
                            &inputs.google_ai_studio_key,
                            Some(InputContentType::Password),
                            cx,
                        ))
                        .child(clear_key("googleAiStudio", settings.google_ai_studio.has_api_key))
                        .child(render_labeled_input(
                            "models.gemini.ai-studio.model",
                            &format!("模型名（留空默认 {}）", settings.google_ai_studio.default_model("googleAiStudio")),
                            "Google AI Studio 模型名",
                            &inputs.google_ai_studio_model,
                            None,
                            cx,
                        )),
                )
            })
            .when(!use_google_ai_studio, |card| {
                card.child(
                    h_flex()
                        .gap_3()
                        .items_end()
                        .child(render_labeled_input(
                            "models.gemini.key",
                            "Vertex AI API Key（可选）",
                            "Gemini Vertex AI API Key",
                            &inputs.gemini_key,
                            Some(InputContentType::Password),
                            cx,
                        ))
                        .child(clear_key("gemini", settings.gemini.has_api_key))
                        .child(render_labeled_input(
                            "models.gemini.model",
                            &format!("模型名（留空默认 {}）", settings.gemini.default_model("gemini")),
                            "Gemini 模型名",
                            &inputs.gemini_model,
                            None,
                            cx,
                        )),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .child(render_labeled_input(
                            "models.gemini.project",
                            "GCP Project ID",
                            "GCP Project ID",
                            &inputs.gemini_project,
                            None,
                            cx,
                        ))
                        .child(render_labeled_input(
                            "models.gemini.location",
                            "Location（默认 global）",
                            "GCP Location",
                            &inputs.gemini_location,
                            None,
                            cx,
                        )),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .items_end()
                        .child(render_labeled_input(
                            "models.gemini.credentials-file",
                            "服务账号 / ADC JSON 路径（可选）",
                            "GCP Credentials JSON 文件路径",
                            &inputs.gemini_credentials_file,
                            None,
                            cx,
                        ))
                        .child(
                            Button::new("gemini-pick-file")
                                .secondary()
                                .small()
                                .label("选择 JSON")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_pick_gemini_file(this, window, cx)
                                })),
                        )
                        .child(render_labeled_input(
                            "models.gemini.base",
                            "Base URL（可选）",
                            "Gemini Vertex AI Base URL",
                            &inputs.gemini_base,
                            Some(InputContentType::Url),
                            cx,
                        )),
                )
            })
            .child(render_picker(if use_google_ai_studio { "googleAiStudio" } else { "gemini" }, settings, inputs, cx, refresh, choose)),
        )
        .child(
            render_section_card_with_header(
                "models.grok",
                "Grok (Responses API)",
                &gr_hint,
                Some(model_logo_badge("grok", cx)),
                Some(render_config_badge(
                    settings.grok.has_api_key,
                    if settings.grok.has_api_key {
                        "已配置"
                    } else {
                        "未配置"
                    },
                    cx,
                )),
                cx,
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_end()
                    .child(render_labeled_input(
                        "models.grok.key",
                        "API Key",
                        "Grok API Key",
                        &inputs.grok_key,
                        Some(InputContentType::Password),
                        cx,
                    ))
                    .child(clear_key("grok", settings.grok.has_api_key))
                    .child(render_labeled_input(
                        "models.grok.model",
                        &format!("模型名（留空默认 {}）", settings.grok.default_model("grok")),
                        "Grok 模型名",
                        &inputs.grok_model,
                        None,
                        cx,
                    )),
            )
            .child(render_labeled_input(
                "models.grok.base",
                "Base URL",
                "Grok Base URL",
                &inputs.grok_base,
                Some(InputContentType::Url),
                cx,
            ))
            .child(render_picker("grok", settings, inputs, cx, refresh, choose)),
        )
        .child(
            div()
                .pt_2()
                .text_xs()
                .font_semibold()
                .text_color(theme.muted_foreground)
                .child("上下文策略"),
        )
        .child(
            render_section_card_with_header(
                "models.cache-safe-fork-compaction",
                "同上下文全量压缩（Cache-Safe Fork）",
                "默认启用实验性模式，复用主请求前缀与工具声明以提高 Prompt Cache 命中率，默认全量重写，尾留 0 条。关闭后回退到传统压缩（将对话转录为文本后独立生成摘要，前台默认保留最近 10 条事件，闲时最多保留 4 条）。",
                None,
                Some(render_config_badge(
                    cache_safe_fork_compaction_enabled,
                    if cache_safe_fork_compaction_enabled {
                        "实验性 · 已启用"
                    } else {
                        "实验性 · 未启用"
                    },
                    cx,
                )),
                cx,
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        a11y_label(
                            "cache-safe-fork-compaction-enabled-label",
                            "切换后自动重启本地引擎生效",
                        )
                        .text_sm()
                        .font_medium(),
                    )
                    .child(
                        Switch::new("cache-safe-fork-compaction-switch")
                            .accessibility_label("启用同上下文全量压缩（实验性）")
                            .checked(cache_safe_fork_compaction_enabled)
                            .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                on_toggle_cache_safe_fork_compaction(this, *checked, window, cx);
                            })),
                    ),
            ),
        )
        .child(
            render_section_card_with_header(
                "models.idle-compaction",
                "闲时自动压缩上下文",
                "会话停止活跃一段时间后，自动在后台将长上下文压缩为高保真摘要，避免 Prompt Cache 过期后全量重算，降低后续 Token 消耗与等待时间。",
                None,
                Some(render_config_badge(
                    idle_compaction_enabled,
                    if idle_compaction_enabled {
                        "已启用"
                    } else {
                        "未启用"
                    },
                    cx,
                )),
                cx,
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        a11y_label(
                            "idle-compaction-enabled-label",
                            "启用闲时自动压缩（开关实时生效）",
                        )
                        .text_sm()
                        .font_medium(),
                    )
                    .child(
                        Switch::new("idle-compaction-enabled-switch")
                            .accessibility_label("启用闲时自动压缩（实时生效）")
                            .checked(idle_compaction_enabled)
                            .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                on_toggle_idle_compaction(this, *checked, window, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_end()
                    .child(render_labeled_input(
                        "models.idle-compaction.minutes",
                        "空闲时长（分钟）",
                        "闲时自动压缩触发空闲时长（分钟）",
                        &inputs.idle_compaction_minutes,
                        None,
                        cx,
                    ))
                    .child(render_labeled_input(
                        "models.idle-compaction.min-tokens",
                        "最小上下文阈值（Token）",
                        "闲时自动压缩最小上下文 Token 阈值",
                        &inputs.idle_compaction_min_tokens,
                        None,
                        cx,
                    ))
                    .child(
                        Button::new("idle-compaction-apply-btn")
                            .accessibility_id("tuka.settings.models.idle-compaction.apply")
                            .secondary()
                            .small()
                            .label("立即应用")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_apply_idle_compaction(this, window, cx);
                            })),
                    ),
            )
            .child(
                a11y_label(
                    "idle-compaction-hint",
                    "此卡片参数修改后点击「立即应用」即时生效，运行中、等待回复或已归档的会话不会被打扰。",
                )
                .text_xs()
                .text_color(theme.muted_foreground),
            ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_channel_status_row(
    row_id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    badge_id: &'static str,
    badge_a11y_id: &'static str,
    conn_label: &str,
    conn_spoken: &str,
    conn_dot: gpui::Hsla,
    conn_badge_bg: gpui::Hsla,
    conn_badge_fg: gpui::Hsla,
    conn_badge_border: gpui::Hsla,
    error: &str,
    error_id: &'static str,
    error_a11y_id: &'static str,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let mut row = v_flex()
        .id(row_id)
        .w_full()
        .gap_1p5()
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap_3()
                .child(
                    v_flex()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .text_color(theme.foreground)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(subtitle),
                        ),
                )
                .child(
                    h_flex()
                        .id(badge_id)
                        .accessibility_id(badge_a11y_id)
                        .role(Role::Status)
                        .aria_label(conn_spoken.to_string())
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .px_3()
                        .py_1()
                        .rounded_full()
                        .bg(conn_badge_bg)
                        .border_1()
                        .border_color(conn_badge_border)
                        .text_xs()
                        .font_medium()
                        .text_color(conn_badge_fg)
                        .child(div().size(px(7.)).rounded_full().bg(conn_dot))
                        .child(conn_label.to_string()),
                ),
        );
    if !error.is_empty() {
        row = row.child(
            a11y_alert(error_id, error.to_string())
                .accessibility_id(error_a11y_id)
                .text_xs()
                .text_color(theme.danger),
        );
    }
    row.into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_channels_panel<T: 'static>(
    is_remote: bool,
    weixin_available: bool,
    settings: &PublicSettings,
    feishu_status: &FeishuRuntimeStatus,
    feishu_bind: &FeishuBindStatus,
    weixin_status: &WeixinRuntimeStatus,
    weixin_login: Option<&WeixinLoginState>,
    weixin_qr_image: Option<std::sync::Arc<gpui::Image>>,
    inputs: &SettingsInputs,
    allow_unbound_dm: bool,
    cx: &mut Context<T>,
    on_toggle_unbound: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_save_feishu_creds: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_confirm_feishu_code: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
    on_unbind_feishu: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_start_weixin_login: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_submit_weixin_verify: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + 'static,
    on_reconnect_weixin: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_logout_weixin: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_copy_text: impl Fn(&mut T, String, SharedString, &mut Window, &mut Context<T>) + Clone + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let subtle_border = crate::ui::theme::subtle_card_border(is_dark);

    let (
        feishu_conn_label,
        feishu_conn_spoken,
        feishu_conn_dot,
        feishu_conn_bg,
        feishu_conn_fg,
        feishu_conn_border,
    ) = match feishu_status.state.as_str() {
        "connected" => (
            "长连接在线 (WebSocket)",
            "飞书长连接在线，WebSocket 已连接",
            theme.success,
            theme.success.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.success,
            theme.success.opacity(0.32),
        ),
        "connecting" | "reconnecting" => (
            "正在连接飞书长连接…",
            "正在连接飞书长连接",
            theme.warning,
            theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.warning,
            theme.warning.opacity(0.32),
        ),
        "error" => (
            "连接异常",
            "飞书长连接异常",
            theme.danger,
            theme.danger.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.danger,
            theme.danger.opacity(0.32),
        ),
        "disabled" | "" => (
            "未启用（请填写 AppID 与 AppSecret）",
            "飞书长连接未启用，请填写 App ID 与 App Secret",
            quiet,
            theme.muted,
            theme.muted_foreground,
            subtle_border,
        ),
        other => (
            other,
            other,
            theme.muted_foreground,
            theme.muted,
            theme.muted_foreground,
            subtle_border,
        ),
    };

    let (
        weixin_conn_label,
        weixin_conn_spoken,
        weixin_conn_dot,
        weixin_conn_bg,
        weixin_conn_fg,
        weixin_conn_border,
    ) = match weixin_status.state.as_str() {
        "connected" => (
            "个人微信在线",
            "个人微信已连接",
            theme.success,
            theme.success.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.success,
            theme.success.opacity(0.32),
        ),
        "connecting" | "reconnecting" => (
            "正在连接微信…",
            "正在连接个人微信",
            theme.warning,
            theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.warning,
            theme.warning.opacity(0.32),
        ),
        "paused_cooldown" => (
            "凭据过期冷却中（-14）",
            "微信凭据已过期，冷却中",
            theme.warning,
            theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.warning,
            theme.warning.opacity(0.32),
        ),
        "error" => (
            "连接异常",
            "微信连接异常",
            theme.danger,
            theme.danger.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.danger,
            theme.danger.opacity(0.32),
        ),
        "disabled" => (
            "不可用（仅限本地桌面端）",
            "微信连接仅限本地桌面端可用",
            quiet,
            theme.muted,
            theme.muted_foreground,
            subtle_border,
        ),
        "unconfigured" | "" => (
            "未绑定微信账号",
            "尚未扫码绑定微信账号",
            quiet,
            theme.muted,
            theme.muted_foreground,
            subtle_border,
        ),
        other => (
            other,
            other,
            theme.muted_foreground,
            theme.muted,
            theme.muted_foreground,
            subtle_border,
        ),
    };

    let status_card = v_flex()
        .id("settings-card:channels.status")
        .accessibility_id("tuka.settings.channels.status")
        .role(Role::Region)
        .aria_label("消息渠道连接状态")
        .w_full()
        .rounded(px(14.))
        .border_1()
        .border_color(subtle_border)
        .bg(theme.popover)
        .shadow_xs()
        .p_5()
        .gap_3()
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    a11y_heading("settings-card:channels.status:title", 2, "连接状态")
                        .text_size(typography::SECTION_TITLE)
                        .font_semibold()
                        .text_color(theme.foreground),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("飞书长连接与个人微信（ClawBot）均无需公网域名与 Webhook，内网/家庭网络直连"),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .gap_3()
                .pt_1()
                .child(render_channel_status_row(
                    "channel-status-row:feishu",
                    "飞书长连接",
                    "WebSocket 长连接 · 私聊/群聊对话与定时任务卡片推送",
                    "feishu-conn-status",
                    "tuka.settings.feishu.conn-status",
                    feishu_conn_label,
                    feishu_conn_spoken,
                    feishu_conn_dot,
                    feishu_conn_bg,
                    feishu_conn_fg,
                    feishu_conn_border,
                    &feishu_status.error,
                    "feishu-conn-error",
                    "tuka.settings.feishu.error",
                    cx,
                ))
                .child(div().w_full().h(px(1.)).bg(theme.border.opacity(0.6)))
                .child(render_channel_status_row(
                    "channel-status-row:weixin",
                    "个人微信（ClawBot）",
                    "微信 iLink 长轮询直连 · 私聊对话与定时任务推送",
                    "weixin-conn-status",
                    "tuka.settings.weixin.conn-status",
                    weixin_conn_label,
                    weixin_conn_spoken,
                    weixin_conn_dot,
                    weixin_conn_bg,
                    weixin_conn_fg,
                    weixin_conn_border,
                    &weixin_status.error,
                    "weixin-conn-error",
                    "tuka.settings.weixin.error",
                    cx,
                )),
        );

    let creds_configured =
        !settings.feishu.app_id.trim().is_empty() && settings.feishu.has_app_secret;

    let mut feishu_bind_card = render_section_card(
        "feishu.pairing",
        "飞书账号安全配对（6 位配对码）",
        if creds_configured || feishu_bind.bound {
            if is_remote {
                "为保护目标实例 Shell 与文件工具，未配对的飞书私聊默认拒绝执行。请在飞书私聊机器人发送 /bind 获取 6 位配对码后在此确认。"
            } else {
                "为保护本机 Shell 与文件工具，未配对的飞书私聊默认拒绝执行。请在飞书私聊机器人发送 /bind 获取 6 位配对码后在此确认。"
            }
        } else {
            "请先在下方填写并保存 App ID 与 App Secret，连接建立后再在飞书私聊发送 /bind 获取 6 位配对码。"
        },
        cx,
    );

    if feishu_bind.bound {
        feishu_bind_card = feishu_bind_card.child(
            h_flex()
                .id("feishu-bound-status")
                .accessibility_id("tuka.settings.feishu.bound")
                .role(Role::Status)
                .aria_label(format!("已绑定飞书账号，OpenID {}", feishu_bind.open_id))
                .justify_between()
                .items_center()
                .p_3()
                .rounded_md()
                .bg(theme.secondary)
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            a11y_label("feishu-bound-title", "已绑定飞书账号")
                                .text_sm()
                                .font_semibold(),
                        )
                        .child(
                            a11y_label(
                                "feishu-bound-openid",
                                format!("OpenID: {}", feishu_bind.open_id),
                            )
                            .text_xs()
                            .text_color(theme.muted_foreground),
                        ),
                )
                .child(
                    Button::new("feishu-unbind-btn")
                        .accessibility_id("tuka.settings.feishu.unbind")
                        .accessibility_label("解除飞书账号绑定")
                        .danger()
                        .small()
                        .label("解除绑定")
                        .on_click(
                            cx.listener(move |this, _, window, cx| {
                                on_unbind_feishu(this, window, cx)
                            }),
                        ),
                ),
        );
    } else {
        let code_input = inputs.feishu_pairing_code.clone();
        feishu_bind_card = feishu_bind_card.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div().flex_1().child(
                        Input::new(&inputs.feishu_pairing_code)
                            .accessibility_id("tuka.settings.feishu.pairing-code")
                            .aria_label("飞书 6 位配对码"),
                    ),
                )
                .child(
                    Button::new("feishu-confirm-code-btn")
                        .accessibility_id("tuka.settings.feishu.confirm-code")
                        .accessibility_label("确认飞书配对")
                        .primary()
                        .disabled(!creds_configured)
                        .label("确认配对")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let code = code_input.read(cx).value().to_string();
                            on_confirm_feishu_code(this, code, window, cx);
                        })),
                ),
        );

        if !feishu_bind.pending.is_empty() {
            let pending_count = feishu_bind.pending.len();
            let mut pending_list = v_flex()
                .id("feishu-pending-list")
                .accessibility_id("tuka.settings.feishu.pending-list")
                .role(Role::List)
                .aria_label("待确认飞书配对请求")
                .gap_1p5()
                .pt_1();
            for (idx, p) in feishu_bind.pending.iter().enumerate() {
                let code_val = p.code.clone();
                let summary = format!("待确认请求：配对码 {} · OpenID {}", p.code, p.open_id);
                pending_list = pending_list.child(
                    h_flex()
                        .id(named_id(format!("feishu-pending:{idx}")))
                        .role(Role::ListItem)
                        .aria_position_in_set(idx + 1)
                        .aria_size_of_set(pending_count)
                        .justify_between()
                        .items_center()
                        .px_3()
                        .py_1p5()
                        .rounded_md()
                        .bg(theme.secondary)
                        .child(
                            a11y_label(named_id(format!("feishu-pending:{idx}:label")), summary)
                                .text_xs(),
                        )
                        .child(
                            Button::new(named_id(SharedString::from(format!("approve:{idx}"))))
                                .accessibility_id(format!("tuka.settings.feishu.approve.{idx}"))
                                .accessibility_label(format!(
                                    "批准配对码 {}，OpenID {}",
                                    p.code, p.open_id
                                ))
                                .primary()
                                .xsmall()
                                .label("一键批准")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_confirm_feishu_code(this, code_val.clone(), window, cx);
                                })),
                        ),
                );
            }
            feishu_bind_card = feishu_bind_card.child(pending_list);
        }
    }

    let secret_hint = if settings.feishu.has_app_secret {
        format!("AppSecret 已配置 ({})", settings.feishu.app_secret_masked)
    } else {
        "AppSecret 未配置".into()
    };

    let feishu_creds_card = render_section_card(
        "feishu.credentials",
        "飞书应用凭据与安全策略",
        &secret_hint,
        cx,
    )
    .child(
        h_flex()
            .gap_3()
            .child(render_labeled_input(
                "feishu.app-id",
                "App ID",
                "飞书 App ID",
                &inputs.feishu_app_id,
                None,
                cx,
            ))
            .child(render_labeled_input(
                "feishu.app-secret",
                "App Secret",
                "飞书 App Secret",
                &inputs.feishu_app_secret,
                Some(InputContentType::Password),
                cx,
            )),
    )
    .child(render_labeled_input(
        "feishu.allowed-groups",
        "允许的群聊 Chat ID 白名单",
        "允许的群聊 Chat ID 白名单",
        &inputs.feishu_allowed_groups,
        None,
        cx,
    ))
    .child(
        h_flex()
            .justify_between()
            .items_center()
            .child(
                a11y_label(
                    "feishu-allow-unbound-label",
                    "允许未配对飞书私聊直接访问（保存后生效）",
                )
                .text_xs()
                .text_color(theme.muted_foreground),
            )
            .child(
                Switch::new("feishu-allow-unbound")
                    .accessibility_label("允许未配对飞书私聊直接访问（保存后生效）")
                    .checked(allow_unbound_dm)
                    .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                        on_toggle_unbound(this, *checked, window, cx);
                    })),
            ),
    )
    .child(
        h_flex().justify_end().child(
            Button::new("save-feishu-btn")
                .accessibility_id("tuka.settings.feishu.save")
                .accessibility_label("保存飞书配置并重连")
                .primary()
                .label("保存飞书配置并重连")
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_save_feishu_creds(this, window, cx)
                })),
        ),
    );

    let mut weixin_account_card = render_section_card(
        "weixin.account",
        "个人微信扫码登录（ClawBot）",
        if weixin_status.bound {
            if is_remote {
                "微信已与当前实例 Tuka 账号绑定，仅响应你本人微信号发送的私聊消息。"
            } else {
                "微信已与当前本机 Tuka 账号绑定，仅响应你本人微信号发送的私聊消息。"
            }
        } else {
            "在手机微信「我 → 设置 → 插件」启用 ClawBot 后，点击下方按钮生成二维码并扫码绑定。"
        },
        cx,
    );

    if weixin_status.bound {
        let mut action_row = h_flex().gap_2();
        if matches!(
            weixin_status.state.as_str(),
            "paused_cooldown" | "error" | "reconnecting"
        ) {
            action_row = action_row.child(
                Button::new("weixin-reconnect-btn")
                    .accessibility_id("tuka.settings.weixin.reconnect")
                    .secondary()
                    .small()
                    .label("立即重连")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_reconnect_weixin(this, window, cx);
                    })),
            );
        }
        action_row = action_row.child(
            Button::new("weixin-logout-btn")
                .accessibility_id("tuka.settings.weixin.logout")
                .danger()
                .small()
                .label("退出微信连接")
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_logout_weixin(this, window, cx);
                })),
        );

        let mut info_col = v_flex()
            .gap_0p5()
            .child(
                a11y_label("weixin-bound-title", "已绑定个人微信")
                    .text_sm()
                    .font_semibold(),
            )
            .child(
                a11y_label(
                    "weixin-bound-user",
                    format!(
                        "微信用户 ID：{} · Bot ID：{}",
                        if weixin_status.ilink_user_id.is_empty() {
                            "已授权"
                        } else {
                            weixin_status.ilink_user_id.as_str()
                        },
                        weixin_status.account_id
                    ),
                )
                .text_xs()
                .text_color(theme.muted_foreground),
            );
        if !weixin_status.paused_until.is_empty() {
            info_col = info_col.child(
                div()
                    .text_xs()
                    .text_color(theme.warning)
                    .child("若在冷却期，可重新扫码或点击「立即重连」恢复。"),
            );
        }

        weixin_account_card = weixin_account_card.child(
            h_flex()
                .id("weixin-bound-status")
                .accessibility_id("tuka.settings.weixin.bound")
                .role(Role::Status)
                .justify_between()
                .items_center()
                .gap_3()
                .p_3()
                .rounded_md()
                .bg(theme.secondary)
                .child(info_col)
                .child(action_row),
        );
    }

    let is_polling = weixin_login.is_some_and(|st| {
        matches!(
            st.status.as_str(),
            "wait" | "scaned" | "need_verifycode"
        )
    });
    let btn_label = if weixin_status.bound {
        "重新扫码绑定"
    } else if weixin_login.is_some() {
        "重新生成二维码"
    } else {
        "生成微信登录二维码"
    };
    weixin_account_card = weixin_account_card.child(
        h_flex()
            .justify_between()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if let Some(st) = weixin_login {
                        if !st.message.is_empty() {
                            st.message.clone()
                        } else {
                            "请使用手机微信扫描二维码".to_string()
                        }
                    } else {
                        "扫码完成后即可在手机微信「微信 ClawBot」中直接对话。".to_string()
                    }),
            )
            .child(
                Button::new("weixin-start-login-btn")
                    .accessibility_id("tuka.settings.weixin.start-login")
                    .primary()
                    .small()
                    .disabled(weixin_status.state == "disabled")
                    .label(btn_label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_start_weixin_login(this, window, cx);
                    })),
            ),
    );

    if let Some(st) = weixin_login {
        if !st.qrcode_url.is_empty()
            && !matches!(st.status.as_str(), "confirmed" | "already_connected")
        {
            let qr_url_copy = st.qrcode_url.clone();
            let on_copy = on_copy_text;
            let mut qr_row = h_flex().gap_4().items_start().flex_wrap().pt_2();
            if let Some(img) = weixin_qr_image {
                qr_row = qr_row.child(
                    div()
                        .p_2()
                        .rounded_lg()
                        .bg(gpui::rgb(0xFFFFFF))
                        .border_1()
                        .border_color(theme.border)
                        .child(gpui::img(img).size(px(184.))),
                );
            }
            let mut detail_col = v_flex()
                .flex_1()
                .min_w(px(220.))
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .when(is_polling, |row| row.child(Spinner::new().small()))
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(theme.foreground)
                                .child(if st.status == "scaned" {
                                    "已扫码，请在手机微信点击确认"
                                } else if st.need_verify_code {
                                    "需要输入手机微信显示的验证码"
                                } else if st.status == "expired" {
                                    "二维码已过期，请点击重新生成"
                                } else {
                                    "等待手机微信扫码…"
                                }),
                        ),
                )
                .child(
                    h_flex().gap_2().child(
                        Button::new("weixin-copy-qr-url")
                            .secondary()
                            .small()
                            .label("复制备用链接")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_copy(
                                    this,
                                    qr_url_copy.clone(),
                                    "已复制微信登录链接".into(),
                                    window,
                                    cx,
                                );
                            })),
                    ),
                );
            if st.need_verify_code {
                let verify_input = inputs.weixin_verify_code.clone();
                detail_col = detail_col
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().child(Input::new(&inputs.weixin_verify_code)))
                            .child(
                                Button::new("weixin-submit-verify-btn")
                                    .accessibility_id("tuka.settings.weixin.submit-verify")
                                    .primary()
                                    .small()
                                    .label("提交验证码")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let code = verify_input.read(cx).value().to_string();
                                        on_submit_weixin_verify(this, code, window, cx);
                                    })),
                            ),
                    )
                    .when(st.verify_code_failed, |col| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(theme.danger)
                                .child("验证码不匹配，请核对手机微信显示的数字后重试。"),
                        )
                    });
            }
            qr_row = qr_row.child(detail_col);
            weixin_account_card = weixin_account_card.child(qr_row);
        }
    }

    let guide_card = render_section_card(
        "channels.guide",
        "支持能力与常用命令",
        "飞书与微信端对话均与当前实例共享同一套会话列表、模型设置、本地技能、长期记忆与定时任务推送。",
        cx,
    )
    .child(
        v_flex()
            .gap_1()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child("1. 飞书：配置应用凭据并在飞书私聊发送 /bind 获取 6 位配对码完成绑定；支持私聊、群聊白名单与定时任务卡片推送。")
            .child("2. 微信：手机微信打开「我 → 设置 → 插件」，启用「微信 ClawBot」，扫码连接后即可在通讯录中找到对话窗口。")
            .child("3. 支持文本、图片、文件/视频附件、语音转文字与引用回复，也支持「询问用户（ask_user）」交互续跑。")
            .child("4. 常用斜杠指令：/new 新建会话、/sessions 历史会话、/use <序号|ID> 切换、/model 切换模型、/memory 长期记忆、/stop 停止、/unbind 解绑。"),
    );

    let mut page = v_flex().w_full().gap_4().child(status_card);
    if creds_configured || feishu_bind.bound {
        page = page.child(feishu_bind_card).child(feishu_creds_card);
    } else {
        page = page.child(feishu_creds_card).child(feishu_bind_card);
    }
    page.when(weixin_available, |page| {
        page.child(weixin_account_card).child(guide_card)
    })
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_schedules_panel<T: 'static>(
    schedules: &[ScheduleView],
    inputs: &SettingsInputs,
    draft_kind: &str,
    weekday: i32,
    validation: Option<&str>,
    cx: &mut Context<T>,
    on_pick_kind: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
    on_weekday: impl Fn(&mut T, i32, &mut Window, &mut Context<T>) + Copy + 'static,
    on_create: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_run_now: impl Fn(&mut T, i64, &mut Window, &mut Context<T>) + Copy + 'static,
    on_open_session: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
    on_delete: impl Fn(&mut T, i64, &mut Window, &mut Context<T>) + Copy + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let ring = theme.ring;
    let mut kind_bar = h_flex()
        .id("schedule-kind-group")
        .accessibility_id("tuka.settings.schedules.kind-group")
        .role(Role::Group)
        .aria_label("定时执行频率")
        .w_full()
        .p_1()
        .gap_1()
        .rounded(px(11.))
        .bg(theme.muted)
        .border_1()
        .border_color(card_border)
        .items_center();
    for (k, label) in [
        ("daily", "每天"),
        ("weekdays", "工作日"),
        ("weekly", "每周"),
    ] {
        let active = draft_kind == k;
        let mut seg = h_flex()
            .id(named_id(SharedString::from(format!("skind:{k}"))))
            .accessibility_id(format!("tuka.settings.schedules.kind.{k}"))
            .role(Role::Button)
            .aria_label(format!("执行频率：{label}"))
            .aria_selected(active)
            .focusable()
            .tab_stop(true)
            .flex_1()
            .h(px(32.))
            .justify_center()
            .items_center()
            .rounded(px(8.))
            .border_1()
            .border_color(if active {
                card_border
            } else {
                theme.transparent
            })
            .bg(if active {
                theme.popover
            } else {
                theme.transparent
            })
            .text_size(typography::SETTINGS_TAB)
            .font_weight(if active {
                gpui::FontWeight::SEMIBOLD
            } else {
                gpui::FontWeight::MEDIUM
            })
            .text_color(if active {
                theme.foreground
            } else {
                theme.muted_foreground
            })
            .focus_visible(move |s| s.border_color(ring))
            .hover(move |s| {
                if active {
                    s.bg(theme.popover)
                } else {
                    s.bg(theme.popover.opacity(0.55))
                        .text_color(theme.foreground)
                }
            })
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                on_pick_kind(this, k.to_string(), window, cx);
            }))
            .on_key_down(cx.listener(move |this, event, window, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    on_pick_kind(this, k.to_string(), window, cx);
                }
            }))
            .child(label);
        if active {
            seg = seg.shadow_xs();
        }
        kind_bar = kind_bar.child(seg);
    }

    let create_card = render_section_card(
        "schedules.create",
        "新建定时任务",
        "到点后自动执行并写入本地会话列表；若已绑定飞书，将同时通过流式卡片推送到飞书私聊。",
        cx,
    )
    .child(
        h_flex()
            .gap_3()
            .child(render_labeled_input(
                "schedules.name",
                "任务名称",
                "定时任务名称",
                &inputs.sched_name,
                None,
                cx,
            ))
            .child(render_labeled_input(
                "schedules.time",
                "执行时间 · UTC+8 (HH:MM)",
                "执行时间，格式 HH:MM，UTC+8",
                &inputs.sched_time,
                None,
                cx,
            )),
    )
    .child(kind_bar)
    .when(draft_kind == "weekly", |card| {
        let mut weekdays = h_flex().gap_1().flex_wrap();
        for (name, day) in [
            ("一", 1),
            ("二", 2),
            ("三", 3),
            ("四", 4),
            ("五", 5),
            ("六", 6),
            ("日", 0),
        ] {
            let btn = Button::new(named_id(format!("weekday:{day}")))
                .xsmall()
                .label(format!("周{name}"))
                .selected(day == weekday);
            weekdays = weekdays.child(
                if day == weekday {
                    btn.primary()
                } else {
                    btn.secondary()
                }
                .on_click(
                    cx.listener(move |this, _, window, cx| on_weekday(this, day, window, cx)),
                ),
            );
        }
        card.child(weekdays)
    })
    .when_some(validation, |card, message| {
        card.child(
            a11y_alert("schedule-validation", message.to_owned())
                .text_xs()
                .text_color(theme.danger),
        )
    })
    .child(
        Textarea::new(&inputs.sched_prompt)
            .accessibility_id("tuka.settings.schedules.prompt")
            .aria_label("定时任务指令")
            .h(px(80.)),
    )
    .child(
        h_flex().justify_end().child(
            Button::new("create-sched-btn")
                .accessibility_id("tuka.settings.schedules.create-btn")
                .accessibility_label("创建定时任务")
                .primary()
                .small()
                .label("创建定时任务")
                .on_click(cx.listener(move |this, _, window, cx| on_create(this, window, cx))),
        ),
    );

    let mut list_card = render_section_card(
        "schedules.list",
        "已有定时任务",
        &format!("共 {} 个任务", schedules.len()),
        cx,
    );
    if !schedules.is_empty() {
        let sched_count = schedules.len();
        let mut sched_list = v_flex()
            .id("schedules-list")
            .accessibility_id("tuka.settings.schedules.items")
            .role(Role::List)
            .aria_label("已有定时任务列表")
            .gap_2();
        for (idx, task) in schedules.iter().enumerate() {
            let tid = task.id;
            let last_sid = task.last_session_id.clone();
            let mut actions = h_flex().gap_1p5().child(
                Button::new(named_id(SharedString::from(format!("sched-run:{tid}"))))
                    .accessibility_id(format!("tuka.settings.schedules.{tid}.run"))
                    .accessibility_label(format!("立即执行定时任务 {}", task.name))
                    .secondary()
                    .xsmall()
                    .label("立即执行")
                    .on_click(
                        cx.listener(move |this, _, window, cx| on_run_now(this, tid, window, cx)),
                    ),
            );
            if !last_sid.is_empty() {
                let sid_open = last_sid.clone();
                actions = actions.child(
                    Button::new(named_id(SharedString::from(format!("sched-open:{tid}"))))
                        .accessibility_id(format!("tuka.settings.schedules.{tid}.open"))
                        .accessibility_label(format!("查看定时任务 {} 的执行结果", task.name))
                        .ghost()
                        .xsmall()
                        .label("查看结果")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_open_session(this, sid_open.clone(), window, cx);
                        })),
                );
            }
            actions = actions.child(
                Button::new(named_id(SharedString::from(format!("sched-del:{tid}"))))
                    .accessibility_id(format!("tuka.settings.schedules.{tid}.delete"))
                    .accessibility_label(format!("删除定时任务 {}", task.name))
                    .danger()
                    .xsmall()
                    .label("删除")
                    .on_click(
                        cx.listener(move |this, _, window, cx| on_delete(this, tid, window, cx)),
                    ),
            );

            let status_text = format!(
                "状态: {} {}",
                if task.last_status.is_empty() {
                    "待运行"
                } else {
                    &task.last_status
                },
                task.last_error
            );
            sched_list = sched_list.child(
                h_flex()
                    .id(named_id(format!("sched-item:{tid}")))
                    .role(Role::ListItem)
                    .aria_position_in_set(idx + 1)
                    .aria_size_of_set(sched_count)
                    .justify_between()
                    .items_center()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        v_flex()
                            .gap_0p5()
                            .flex_1()
                            .child(
                                a11y_label(
                                    named_id(format!("sched-item:{tid}:title")),
                                    format!("{} · {}", task.name, task.schedule_label),
                                )
                                .text_sm()
                                .font_semibold(),
                            )
                            .child(
                                a11y_label(
                                    named_id(format!("sched-item:{tid}:status")),
                                    status_text,
                                )
                                .text_xs()
                                .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(actions),
            );
        }
        list_card = list_card.child(sched_list);
    }

    v_flex()
        .w_full()
        .gap_4()
        .child(create_card)
        .child(list_card)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_update_card<T: 'static>(
    snapshot: &UpdateSnapshot,
    auto_check: bool,
    auto_download: bool,
    download_source: DownloadSource,
    skipped_version: Option<&str>,
    quarantine_tip_expanded: bool,
    cx: &mut Context<T>,
    on_check_now: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_download_and_install: impl Fn(&mut T, UpdateReleaseInfo, &mut Window, &mut Context<T>) + 'static,
    on_install_ready: impl Fn(&mut T, UpdateReleaseInfo, std::path::PathBuf, &mut Window, &mut Context<T>)
        + 'static,
    on_toggle_auto_check: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_toggle_auto_download: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_select_source: impl Fn(&mut T, DownloadSource, &mut Window, &mut Context<T>) + Copy + 'static,
    on_skip_version: impl Fn(&mut T, Option<String>, &mut Window, &mut Context<T>) + 'static,
    on_dismiss_prev_error: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_copy_fix_command: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + 'static,
    on_toggle_quarantine_tip: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let quiet = crate::ui::theme::quiet_text(is_dark);

    let (badge_dot, badge_bg, badge_fg, badge_border, badge_text, badge_spinning) =
        match &snapshot.phase {
            UpdatePhase::Idle => (
                quiet,
                theme.muted,
                theme.muted_foreground,
                crate::ui::theme::subtle_card_border(is_dark),
                format!("当前 v{}", snapshot.current_version),
                false,
            ),
            UpdatePhase::Checking => (
                theme.primary,
                theme.primary.opacity(if is_dark { 0.18 } else { 0.10 }),
                theme.primary,
                theme.primary.opacity(0.30),
                "正在检查更新…".to_string(),
                true,
            ),
            UpdatePhase::UpToDate => (
                theme.success,
                theme.success.opacity(if is_dark { 0.16 } else { 0.10 }),
                theme.success,
                theme.success.opacity(0.30),
                format!("已是最新 v{}", snapshot.current_version),
                false,
            ),
            UpdatePhase::Available { release } => (
                theme.primary,
                theme.primary.opacity(if is_dark { 0.18 } else { 0.10 }),
                theme.primary,
                theme.primary.opacity(0.30),
                format!("发现新版本 v{}", release.version),
                false,
            ),
            UpdatePhase::Downloading {
                downloaded_bytes,
                total_bytes,
                ..
            } => {
                let pct = total_bytes
                    .filter(|t| *t > 0)
                    .map(|t| ((*downloaded_bytes as f64 / t as f64) * 100.0).clamp(0.0, 100.0))
                    .map(|p| format!("下载中 {:.0}%", p))
                    .unwrap_or_else(|| format!("下载中 {}", format_bytes_human(*downloaded_bytes)));
                (
                    theme.primary,
                    theme.primary.opacity(if is_dark { 0.18 } else { 0.10 }),
                    theme.primary,
                    theme.primary.opacity(0.30),
                    pct,
                    true,
                )
            }
            UpdatePhase::ReadyToInstall { release, .. } => (
                theme.success,
                theme.success.opacity(if is_dark { 0.16 } else { 0.10 }),
                theme.success,
                theme.success.opacity(0.30),
                format!("v{} 已下载就绪", release.version),
                false,
            ),
            UpdatePhase::Installing { release } => (
                theme.primary,
                theme.primary.opacity(if is_dark { 0.18 } else { 0.10 }),
                theme.primary,
                theme.primary.opacity(0.30),
                format!("正在安装 v{}…", release.version),
                true,
            ),
            UpdatePhase::Error { .. } => (
                theme.danger,
                theme.danger.opacity(if is_dark { 0.16 } else { 0.10 }),
                theme.danger,
                theme.danger.opacity(0.30),
                "更新异常".to_string(),
                false,
            ),
        };

    let status_badge = h_flex()
        .id("app-update-status-badge")
        .accessibility_id("tuka.settings.update.status")
        .role(Role::Status)
        .flex_shrink_0()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_0p5()
        .rounded_full()
        .bg(badge_bg)
        .border_1()
        .border_color(badge_border)
        .text_xs()
        .font_medium()
        .text_color(badge_fg)
        .child(if badge_spinning {
            Spinner::new().xsmall().color(badge_fg).into_any_element()
        } else {
            div()
                .size(px(6.))
                .rounded_full()
                .bg(badge_dot)
                .into_any_element()
        })
        .child(badge_text)
        .into_any_element();

    let leading_icon = h_flex()
        .size(px(28.))
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .bg(theme.primary.opacity(if is_dark { 0.18 } else { 0.10 }))
        .child(Icon::new(IconName::Download).small().text_color(theme.primary))
        .into_any_element();

    let mut card = render_section_card_with_header(
        "workspace.updates",
        "应用更新",
        "基于 GitHub Releases 检查更新，校验 SHA-256 后由你手动确认重启并安装（不会后台静默替换应用）。",
        Some(leading_icon),
        Some(status_badge),
        cx,
    );

    if let Some(prev_err) = &snapshot.previous_install_error {
        card = card.child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(px(8.))
                .bg(theme.danger.opacity(if is_dark { 0.16 } else { 0.10 }))
                .border_1()
                .border_color(theme.danger.opacity(0.35))
                .child(
                    a11y_alert(
                        "update-prev-error",
                        format!("上次更新安装未完成：{prev_err}"),
                    )
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(theme.danger),
                )
                .child(
                    Button::new("update-dismiss-prev-error")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::X).xsmall())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_dismiss_prev_error(this, window, cx);
                        })),
                ),
        );
    }

    card = card.child(
        v_flex()
            .gap_2p5()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                a11y_label("update-auto-check-label", "自动检查更新")
                                    .text_sm()
                                    .font_medium(),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "当前版本 v{} · 启动后自动检查并每 4 小时定期静默检查 GitHub Releases。",
                                        snapshot.current_version
                                    )),
                            ),
                    )
                    .child(
                        Switch::new("update-auto-check-switch")
                            .accessibility_label("自动检查更新")
                            .checked(auto_check)
                            .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                on_toggle_auto_check(this, *checked, window, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                a11y_label("update-auto-download-label", "发现新版本时自动后台下载")
                                    .text_sm()
                                    .font_medium(),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(if let Some(reason) = &snapshot.install_unsupported_reason {
                                        reason.clone()
                                    } else {
                                        "仅后台静默下载并完成 SHA-256 校验，不会自动替换当前应用；需手动点击「立即重启并安装」后才执行升级。".to_string()
                                    }),
                            ),
                    )
                    .child(
                        Switch::new("update-auto-download-switch")
                            .accessibility_label("发现新版本时自动后台下载")
                            .checked(auto_download && snapshot.can_auto_install)
                            .disabled(!snapshot.can_auto_install)
                            .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                on_toggle_auto_download(this, *checked, window, cx);
                            })),
                    ),
            ),
    );

    let pill_border = crate::ui::theme::subtle_card_border(is_dark);
    let ring = theme.ring;
    let hover_fg = theme.foreground;
    let mut sources = h_flex()
        .id("update-download-source")
        .accessibility_id("tuka.settings.update.download-source")
        .role(Role::TabList)
        .aria_label("更新下载线路")
        .flex_shrink_0()
        .items_center()
        .gap_0p5()
        .p_0p5()
        .rounded_full()
        .bg(theme.muted)
        .border_1()
        .border_color(pill_border.opacity(0.85));
    for source in DownloadSource::options() {
        let selected = source == download_source;
        let key = source.key();
        let label = source.label();
        sources = sources.child(
            div()
                .id(named_id(format!("update-source-{key}")))
                .accessibility_id(format!("tuka.settings.update.download-source.{key}"))
                .role(Role::Tab)
                .aria_label(label)
                .aria_selected(selected)
                .focusable()
                .tab_stop(true)
                .px_2p5()
                .py_1()
                .rounded_full()
                .border_1()
                .border_color(if selected {
                    pill_border
                } else {
                    theme.transparent
                })
                .bg(if selected {
                    theme.background
                } else {
                    theme.transparent
                })
                .text_xs()
                .font_medium()
                .text_color(if selected {
                    theme.foreground
                } else {
                    theme.muted_foreground
                })
                .hover(move |s| {
                    if selected {
                        s
                    } else {
                        s.text_color(hover_fg)
                    }
                })
                .focus_visible(move |s| s.border_color(ring))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_select_source(this, source, window, cx);
                }))
                .on_key_down(cx.listener(move |this, event, window, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        on_select_source(this, source, window, cx);
                    }
                }))
                .child(label),
        );
    }
    let source_hint = if matches!(snapshot.phase, UpdatePhase::Downloading { .. }) {
        format!("{} 当前下载不受影响，新线路将在下次下载生效。", download_source.description())
    } else {
        download_source.description().to_string()
    };
    card = card.child(
        h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .justify_between()
            .items_center()
            .gap_3()
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(220.))
                    .gap_0p5()
                    .child(
                        a11y_label("update-source-label", "更新下载线路")
                            .text_sm()
                            .font_medium(),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(source_hint),
                    ),
            )
            .child(sources),
    );

    if let Some(fix_cmd) = &snapshot.macos_quarantine_fix_command {
        let cmd_to_copy = fix_cmd.clone();
        let force_expand = snapshot.previous_install_error.is_some()
            || matches!(snapshot.phase, UpdatePhase::Error { .. });
        let expanded = quarantine_tip_expanded || force_expand;
        let mut tip_box = v_flex()
            .id("update-macos-quarantine-tip")
            .accessibility_id("tuka.settings.update.macos-quarantine-tip")
            .gap_2()
            .px_3()
            .py_2()
            .rounded(px(8.))
            .bg(theme.warning.opacity(if is_dark { 0.12 } else { 0.07 }))
            .border_1()
            .border_color(theme.warning.opacity(if is_dark { 0.28 } else { 0.22 }))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .xsmall()
                                    .text_color(theme.warning),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .child("macOS 未公证签名说明与隔离修复命令"),
                            ),
                    )
                    .child(
                        Button::new("update-toggle-macos-fix-tip")
                            .accessibility_id("tuka.settings.update.toggle-macos-fix-tip")
                            .ghost()
                            .xsmall()
                            .icon(
                                Icon::new(if expanded {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                })
                                .xsmall(),
                            )
                            .label(if expanded { "收起" } else { "查看" })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_toggle_quarantine_tip(this, window, cx);
                            })),
                    ),
            );
        if expanded {
            tip_box = tip_box
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("当前 macOS 版本未使用 Apple Developer 公证，因此不会后台静默替换应用。首次成功打开以及点击「立即重启并安装」时都会自动清理隔离属性；若新版本启动失败将自动回滚。若仍被系统拦截无法打开，请到「系统设置 → 隐私与安全性」点「仍要打开」（旧版 macOS 也可在访达中右键选择「打开」），或在终端执行："),
                )
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_1p5()
                        .rounded(px(6.))
                        .bg(theme.background.opacity(if is_dark { 0.65 } else { 0.85 }))
                        .border_1()
                        .border_color(crate::ui::theme::subtle_card_border(is_dark))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.foreground)
                                .child(fix_cmd.clone()),
                        )
                        .child(
                            Button::new("update-copy-macos-fix-cmd")
                                .accessibility_id("tuka.settings.update.copy-macos-fix-cmd")
                                .secondary()
                                .xsmall()
                                .icon(Icon::new(IconName::Copy).xsmall())
                                .label("复制命令")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_copy_fix_command(this, cmd_to_copy.clone(), window, cx);
                                })),
                        ),
                );
        }
        card = card.child(tip_box);
    }

    if let UpdatePhase::Downloading {
        release,
        source,
        downloaded_bytes,
        total_bytes,
    } = &snapshot.phase
    {
        let ratio = total_bytes
            .filter(|t| *t > 0)
            .map(|t| (*downloaded_bytes as f32 / t as f32).clamp(0.0, 1.0))
            .unwrap_or(0.0);
        let progress_label = match total_bytes.filter(|t| *t > 0) {
            Some(total) => format!(
                "{} · 正在下载 {} · {} / {} ({:.0}%)",
                source.label(),
                release.asset_name,
                format_bytes_human(*downloaded_bytes),
                format_bytes_human(total),
                ratio * 100.0
            ),
            None => format!(
                "{} · 正在下载 {} · {}",
                source.label(),
                release.asset_name,
                format_bytes_human(*downloaded_bytes)
            ),
        };
        card = card.child(
            v_flex()
                .gap_1p5()
                .p_3()
                .rounded(px(8.))
                .bg(theme.secondary.opacity(if is_dark { 0.45 } else { 0.55 }))
                .border_1()
                .border_color(crate::ui::theme::subtle_card_border(is_dark))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(progress_label),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(6.))
                        .rounded_full()
                        .overflow_hidden()
                        .bg(theme.muted)
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(ratio))
                                .rounded_full()
                                .bg(theme.primary),
                        ),
                ),
        );
    }

    if let Some(release) = snapshot.available_release() {
        let published = format_published_date(&release.published_at);
        let meta = if published.is_empty() {
            format!(
                "{} · {}",
                release.asset_name,
                format_bytes_human(release.asset_size)
            )
        } else {
            format!(
                "发布于 {} · {} · {}",
                published,
                release.asset_name,
                format_bytes_human(release.asset_size)
            )
        };
        let notes_preview = summarize_release_notes(&release.notes);
        let mut release_box = v_flex()
            .gap_1p5()
            .p_3()
            .rounded(px(8.))
            .bg(theme.secondary.opacity(if is_dark { 0.45 } else { 0.55 }))
            .border_1()
            .border_color(crate::ui::theme::subtle_card_border(is_dark))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(theme.foreground)
                            .child(format!("{} ({})", release.title, release.tag_name)),
                    )
                    .child(div().text_xs().text_color(quiet).child(meta)),
            );
        if !notes_preview.is_empty() {
            release_box = release_box.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(notes_preview),
            );
        }
        card = card.child(release_box);
    }

    if let UpdatePhase::Error { message, .. } = &snapshot.phase {
        card = card.child(
            a11y_alert("update-current-error", message.clone())
                .px_3()
                .py_2()
                .rounded(px(8.))
                .bg(theme.danger.opacity(if is_dark { 0.16 } else { 0.10 }))
                .border_1()
                .border_color(theme.danger.opacity(0.35))
                .text_xs()
                .text_color(theme.danger),
        );
    }

    let is_busy = snapshot.is_busy();
    let release_url = snapshot
        .available_release()
        .map(|r| r.html_url.clone())
        .unwrap_or_else(|| GITHUB_RELEASES_WEB_URL.to_string());

    let mut actions = h_flex().items_center().gap_2().flex_wrap();
    match &snapshot.phase {
        UpdatePhase::ReadyToInstall {
            release,
            downloaded_path,
        } if snapshot.can_auto_install => {
            let rel = release.clone();
            let path = downloaded_path.clone();
            actions = actions
                .child(
                    Button::new("update-install-ready-btn")
                        .accessibility_id("tuka.settings.update.install")
                        .primary()
                        .small()
                        .icon(Icon::new(IconName::Download).xsmall())
                        .label(format!("立即重启并安装 v{}", release.version))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_install_ready(this, rel.clone(), path.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new("update-recheck-btn")
                        .accessibility_id("tuka.settings.update.check")
                        .secondary()
                        .small()
                        .disabled(is_busy)
                        .label("重新检查")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_check_now(this, window, cx);
                        })),
                );
        }
        UpdatePhase::Available { release } if snapshot.can_auto_install => {
            let rel = release.clone();
            actions = actions
                .child(
                    Button::new("update-download-install-btn")
                        .accessibility_id("tuka.settings.update.download")
                        .primary()
                        .small()
                        .icon(Icon::new(IconName::Download).xsmall())
                        .label(format!("下载并安装 v{}", release.version))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_download_and_install(this, rel.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new("update-recheck-btn")
                        .accessibility_id("tuka.settings.update.check")
                        .secondary()
                        .small()
                        .disabled(is_busy)
                        .label("重新检查")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_check_now(this, window, cx);
                        })),
                );
        }
        UpdatePhase::Error {
            release: Some(release),
            ..
        } if snapshot.can_auto_install => {
            let rel = release.clone();
            actions = actions
                .child(
                    Button::new("update-retry-download-btn")
                        .accessibility_id("tuka.settings.update.retry")
                        .primary()
                        .small()
                        .icon(Icon::new(IconName::Download).xsmall())
                        .label(format!("重试下载并安装 v{}", release.version))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_download_and_install(this, rel.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new("update-recheck-btn")
                        .accessibility_id("tuka.settings.update.check")
                        .secondary()
                        .small()
                        .disabled(is_busy)
                        .label("重新检查")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_check_now(this, window, cx);
                        })),
                );
        }
        _ => {
            actions = actions.child(
                Button::new("update-check-now-btn")
                    .accessibility_id("tuka.settings.update.check")
                    .primary()
                    .small()
                    .disabled(is_busy)
                    .label(if matches!(snapshot.phase, UpdatePhase::Checking) {
                        "检查中…"
                    } else {
                        "立即检查更新"
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_check_now(this, window, cx);
                    })),
            );
        }
    }

    actions = actions.child(
        Button::new("update-open-releases-btn")
            .accessibility_id("tuka.settings.update.open-release")
            .secondary()
            .small()
            .icon(Icon::new(IconName::ExternalLink).xsmall())
            .label("打开发布页")
            .on_click(move |_, _, cx| {
                cx.open_url(&release_url);
            }),
    );

    if let Some(release) = snapshot.available_release()
        && !is_busy
    {
        let is_skipped = skipped_version.is_some_and(|v| v == release.version);
        let next_skip = if is_skipped {
            None
        } else {
            Some(release.version.clone())
        };
        actions = actions.child(
            Button::new("update-skip-version-btn")
                .ghost()
                .small()
                .label(if is_skipped {
                    "恢复此版本提醒"
                } else {
                    "跳过此版本"
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_skip_version(this, next_skip.clone(), window, cx);
                })),
        );
    }

    card.child(actions).into_any_element()
}

fn summarize_release_notes(raw: &str) -> String {
    let mut lines = Vec::new();
    let mut in_code_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence || trimmed.is_empty() || trimmed == "---" {
            continue;
        }
        if trimmed.starts_with("### SHA-256") || trimmed.starts_with("## Tuka Desktop") {
            continue;
        }
        lines.push(trimmed.trim_start_matches('#').trim());
        if lines.len() >= 5 {
            break;
        }
    }
    lines.join("\n")
}

pub fn render_workspace_panel<T: 'static>(
    is_remote: bool,
    settings: &PublicSettings,
    autostart: &AutostartStatus,
    cx: &mut Context<T>,
    on_toggle_autostart: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_pick_workspace: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_open_dir: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let ws = settings.workspace_dir.clone();
    let dd = settings.data_dir.clone();
    let autostart_subtitle = if cfg!(target_os = "windows") {
        "登录 Windows 时自动静默启动到系统托盘（通过当前用户注册表 Run 项），保持飞书长连接与定时任务持续在线。"
    } else if cfg!(target_os = "macos") {
        "登录 macOS 时自动静默启动到菜单栏托盘（通过用户 LaunchAgent），保持飞书长连接与定时任务持续在线。"
    } else {
        "当前平台暂不支持开机自启动集成。"
    };
    let mut autostart_card =
        render_section_card("workspace.autostart", "开机自启动", autostart_subtitle, cx).child(
            h_flex()
                .justify_between()
                .items_center()
                .gap_3()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            a11y_label(
                                "autostart-enabled-label",
                                "登录系统时自动启动 Tuka（实时生效）",
                            )
                            .text_sm()
                            .font_medium(),
                        )
                        .child(
                            a11y_label("autostart-detail", autostart.detail.clone())
                                .accessibility_id("tuka.settings.workspace.autostart-detail")
                                .text_xs()
                                .text_color(theme.muted_foreground),
                        ),
                )
                .child(
                    Switch::new("autostart-enabled-switch")
                        .accessibility_label("登录系统时自动启动 Tuka（实时生效）")
                        .checked(autostart.enabled)
                        .disabled(!autostart.supported)
                        .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                            on_toggle_autostart(this, *checked, window, cx);
                        })),
                ),
        );
    if !autostart.target_display.is_empty() {
        autostart_card = autostart_card.child(render_copyable_path_box(
            "autostart-target-path",
            "tuka.settings.workspace.autostart-target",
            autostart.target_display.clone(),
            cx,
        ));
    }

    let mut panel = v_flex().w_full().gap_4().child(autostart_card);
    if is_remote {
        panel = panel.child(
            div()
                .pt_2()
                .text_xs()
                .font_semibold()
                .text_color(theme.muted_foreground)
                .child("远端实例目录（保存在目标机器）"),
        );
    }
    panel
        .child(
            render_section_card(
                "workspace.agent-dir",
                if is_remote {
                    "远端 Agent 工作区目录"
                } else {
                    "Agent 工作区目录"
                },
                if is_remote {
                    "远端实例上 shell、Read、Write、Edit、Grep、Glob 的默认工作目录，与数据目录严格隔离。"
                } else {
                    "shell、Read、Write、Edit、Grep、Glob 的默认工作目录，与本地数据目录严格隔离。"
                },
                cx,
            )
            .child(render_copyable_path_box(
                "workspace-dir-path",
                "tuka.settings.workspace.path",
                ws.clone(),
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("ws-pick-btn")
                            .accessibility_id("tuka.settings.workspace.pick")
                            .accessibility_label("选择 Agent 工作区目录")
                            .primary()
                            .icon(Icon::new(IconName::FolderOpen).xsmall())
                            .label("选择工作区目录")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_pick_workspace(this, window, cx)
                            })),
                    )
                    .when(!is_remote, |row| {
                        row.child(
                            Button::new("ws-open-btn")
                                .accessibility_id("tuka.settings.workspace.open")
                                .accessibility_label(if cfg!(target_os = "windows") {
                                    "在资源管理器中打开工作区目录"
                                } else {
                                    "在访达中打开工作区目录"
                                })
                                .secondary()
                                .icon(Icon::new(IconName::ExternalLink).xsmall())
                                .label(if cfg!(target_os = "windows") {
                                    "在资源管理器中打开"
                                } else {
                                    "在访达中打开"
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_open_dir(this, ws.clone(), window, cx)
                                })),
                        )
                    }),
            ),
        )
        .child(
            render_section_card(
                "workspace.data-dir",
                if is_remote {
                    "远端数据存储目录"
                } else {
                    "本地数据存储目录"
                },
                "包含 tuka.db（SQLite WAL）、media/blobs/、memory/、browser-extension/ 与 config.json。",
                cx,
            )
            .child(render_copyable_path_box(
                "data-dir-path",
                "tuka.settings.workspace.data-dir",
                dd.clone(),
                cx,
            ))
            .when(!is_remote, |card| {
                let ext_dir = std::path::PathBuf::from(&dd)
                    .join("browser-extension")
                    .to_string_lossy()
                    .to_string();
                card.child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            Button::new("data-open-btn")
                                .accessibility_id("tuka.settings.workspace.open-data-dir")
                                .accessibility_label(if cfg!(target_os = "windows") {
                                    "在资源管理器中打开本地数据存储目录"
                                } else {
                                    "在访达中打开本地数据存储目录"
                                })
                                .secondary()
                                .icon(Icon::new(IconName::ExternalLink).xsmall())
                                .label(if cfg!(target_os = "windows") {
                                    "在资源管理器中打开数据目录"
                                } else {
                                    "在访达中打开数据目录"
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_open_dir(this, dd.clone(), window, cx)
                                })),
                        )
                        .child(
                            Button::new("ext-open-btn")
                                .accessibility_id("tuka.settings.workspace.open-browser-extension")
                                .accessibility_label("打开 Edge/Chrome Browser Bridge 扩展目录")
                                .secondary()
                                .icon(Icon::new(IconName::Layers).xsmall())
                                .label("打开 Browser Bridge 扩展目录")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_open_dir(this, ext_dir.clone(), window, cx)
                                })),
                        ),
                )
            }),
        )
        .into_any_element()
}

pub fn accept_remote_sensitive_response(
    generation: u64,
    request_generation: u64,
    request_seq: u64,
    current_seq: u64,
    on_remote_page: bool,
) -> bool {
    on_remote_page && generation == request_generation && request_seq == current_seq
}

pub fn mask_remote_secret(secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 6 {
        return "••••••".to_string();
    }
    let prefix: String = chars[..3].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••{suffix}")
}

pub const TUKA_RELAY_GITHUB_URL: &str = "https://github.com/arloor-dev/tuka/tree/master/relay";
pub const DEFAULT_OFFICIAL_RELAY_URL: &str = "https://relay.arloor.com";

pub fn is_legacy_v1_tunnel(tunnel: &TunnelSettingsView) -> bool {
    !tunnel.e2ee && (!tunnel.instance_id.trim().is_empty() || tunnel.has_secret)
}

pub fn is_custom_relay_url(relay_url: &str) -> bool {
    let trimmed = relay_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return false;
    }
    let normalized = trimmed
        .to_ascii_lowercase()
        .replacen("wss://", "https://", 1);
    let normalized = normalized.strip_suffix(":443").unwrap_or(&normalized);
    normalized != DEFAULT_OFFICIAL_RELAY_URL
}

pub(super) fn tunnel_secret_sync_hint(relay_url: &str) -> String {
    let target = match relay_url.trim() {
        "" => "Relay 服务端",
        url => url,
    };
    format!("请在 {target} 更新环境变量 TUKA_RELAY_INSTANCES 中该实例的密钥并重启 tuka-relay 生效。")
}

fn extract_url_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (_, rest) = trimmed.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(authority.to_ascii_lowercase())
}

pub fn effective_saved_remote_urls(settings: &PublicSettings) -> (String, String) {
    let ra = &settings.remote_access;
    let tunnel_pub = ra.tunnel.public_base_url.trim();
    let top_pub = ra.public_base_url.trim();
    if !tunnel_pub.is_empty() {
        return (tunnel_pub.to_string(), top_pub.to_string());
    }
    if !ra.enabled
        && !top_pub.is_empty()
        && let (Some(pub_host), Some(relay_host)) = (
            extract_url_host(top_pub),
            extract_url_host(&ra.tunnel.relay_url),
        )
        && pub_host == relay_host
    {
        return (top_pub.to_string(), String::new());
    }
    (String::new(), top_pub.to_string())
}

pub fn resolve_remote_pairing_targets(
    revealed: &RemoteTokenReveal,
    settings: &PublicSettings,
) -> ((String, String), (String, String)) {
    let relay = if !revealed.relay_connect_url.trim().is_empty() {
        (
            revealed.relay_base_url.trim().to_string(),
            revealed.relay_connect_url.trim().to_string(),
        )
    } else if settings.remote_access.tunnel.enabled && !revealed.connect_url.trim().is_empty() {
        (
            revealed.base_url.trim().to_string(),
            revealed.connect_url.trim().to_string(),
        )
    } else {
        (String::new(), String::new())
    };
    let lan = if !revealed.lan_connect_url.trim().is_empty() {
        (
            revealed.lan_base_url.trim().to_string(),
            revealed.lan_connect_url.trim().to_string(),
        )
    } else if !settings.remote_access.tunnel.enabled && !revealed.connect_url.trim().is_empty() {
        (
            revealed.base_url.trim().to_string(),
            revealed.connect_url.trim().to_string(),
        )
    } else {
        (String::new(), String::new())
    };
    (relay, lan)
}

pub fn format_relay_env_kv(instance_id: &str, secret: &str) -> String {
    let id = instance_id.trim();
    let sec = secret.trim();
    let instance = if id.is_empty() { "home-pc" } else { id };
    format!("TUKA_RELAY_INSTANCES={instance}={sec}")
}

/// Inserts display-only line breaks into long unbroken strings (such as 64-char
/// hex secrets or `tuka://connect?...` URIs) so GPUI never overflows containers.
/// Clipboard copy buttons always use the original unmodified value.
pub(super) fn format_wrapped_mono_display(raw: &str, max_chars_per_line: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || max_chars_per_line == 0 {
        return String::new();
    }
    let mut lines = Vec::new();
    for line in trimmed.lines() {
        let chars: Vec<char> = line.chars().collect();
        if chars.len() <= max_chars_per_line {
            lines.push(line.to_string());
            continue;
        }
        for chunk in chars.chunks(max_chars_per_line) {
            lines.push(chunk.iter().collect());
        }
    }
    lines.join("\n")
}

pub(super) fn derived_relay_pairing_base_url(relay_url: &str, instance_id: &str) -> Option<String> {
    let relay = relay_url.trim().trim_end_matches('/');
    let id = instance_id.trim();
    if relay.is_empty() || id.is_empty() {
        return None;
    }
    let normalized = if let Some(rest) = relay.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if relay.starts_with("https://") {
        relay.to_string()
    } else {
        return None;
    };
    Some(format!("{normalized}/i/{id}"))
}

#[allow(clippy::too_many_arguments)]
pub fn build_remote_access_payload(
    enabled: bool,
    addr: &str,
    public_base_url: &str,
    allowed_origins: &[String],
    tunnel_enabled: bool,
    e2ee: bool,
    relay_url: &str,
    instance_id: &str,
    secret_import: &str,
) -> serde_json::Value {
    let mut tunnel = serde_json::json!({
        "enabled": tunnel_enabled,
        "relayUrl": relay_url.trim(),
        "publicBaseUrl": "",
    });
    if e2ee {
        tunnel["e2ee"] = serde_json::json!(true);
        tunnel["instanceId"] = serde_json::json!("");
    } else {
        tunnel["instanceId"] = serde_json::json!(instance_id.trim());
        let secret = secret_import.trim();
        if !secret.is_empty() {
            tunnel["secret"] = serde_json::json!(secret);
        }
    }
    serde_json::json!({
        "remoteAccess": {
            "enabled": enabled,
            "addr": addr.trim(),
            "publicBaseUrl": public_base_url.trim(),
            "allowedOrigins": allowed_origins,
            "hasAllowedOrigins": true,
            "tunnel": tunnel,
        }
    })
}

pub fn build_relay_v2_upgrade_payload(relay_url: &str) -> serde_json::Value {
    serde_json::json!({
        "remoteAccess": {
            "tunnel": {
                "e2ee": true,
                "enabled": true,
                "relayUrl": relay_url.trim(),
                "publicBaseUrl": "",
            }
        }
    })
}

pub fn build_relay_official_switch_payload(enabled: bool) -> serde_json::Value {
    serde_json::json!({
        "remoteAccess": {
            "tunnel": {
                "e2ee": true,
                "enabled": enabled,
                "relayUrl": "",
                "publicBaseUrl": "",
            }
        }
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayV2Action {
    RefreshDevices,
    RequestRevokeDevice { id: String, label: SharedString },
    ToggleUpgradePanel(bool),
    SelectUpgradeUseOfficial(bool),
    ConfirmUpgrade { use_official: bool },
    DismissUpgradedNotice,
    SwitchToOfficialRelay,
}

pub struct RemotePanelState<'a> {
    pub enabled_draft: bool,
    pub tunnel_enabled_draft: bool,
    pub revealed: Option<&'a RemoteTokenReveal>,
    pub relay_pairing_open: bool,
    pub lan_pairing_open: bool,
    pub token_open: bool,
    pub tunnel_import_open: bool,
    pub relay_qr_image: Option<std::sync::Arc<gpui::Image>>,
    pub lan_qr_image: Option<std::sync::Arc<gpui::Image>>,
    pub tunnel_secret_revealed: Option<&'a str>,
    pub v2_upgrade_open: bool,
    pub v2_upgrade_use_official: bool,
    pub v2_upgraded_notice: bool,
    pub is_remote_instance: bool,
    pub saving: bool,
}

fn render_remote_pill(
    id: &str,
    label: impl Into<String>,
    dot_color: Option<gpui::Hsla>,
    bg: gpui::Hsla,
    fg: gpui::Hsla,
    border_color: gpui::Hsla,
) -> Stateful<Div> {
    let text = label.into();
    let mut pill = h_flex()
        .id(named_id(id.to_string()))
        .flex_shrink_0()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py(px(3.))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border_color);
    if let Some(dot) = dot_color {
        pill = pill.child(div().size(px(6.)).rounded_full().bg(dot));
    }
    pill.child(
        div()
            .text_xs()
            .font_medium()
            .text_color(fg)
            .child(text),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_remote_pairing_section<T: 'static>(
    key: &'static str,
    title: &'static str,
    is_open: bool,
    has_unsaved_edits: bool,
    base_url: String,
    connect_url: String,
    qr_image: Option<std::sync::Arc<gpui::Image>>,
    empty_hint: &'static str,
    extra_notice: Option<&'static str>,
    cx: &mut Context<T>,
    on_toggle_open: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_copy_text: impl Fn(&mut T, String, String, &mut Window, &mut Context<T>) + 'static + Clone,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let subtle_border = crate::ui::theme::subtle_card_border(is_dark);

    let toggle_btn = if is_open {
        Button::new(SharedString::from(format!("remote-{key}-hide-pairing")))
            .secondary()
            .small()
            .label("收起")
            .on_click(cx.listener(move |this, _, window, cx| {
                on_toggle_open(this, false, window, cx);
            }))
    } else {
        Button::new(SharedString::from(format!("remote-{key}-show-pairing")))
            .secondary()
            .small()
            .label("显示配对码")
            .on_click(cx.listener(move |this, _, window, cx| {
                on_toggle_open(this, true, window, cx);
            }))
    };

    let mut section = v_flex()
        .pt_3()
        .border_t_1()
        .border_color(theme.border.opacity(0.65))
        .gap_3()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_3()
                .flex_wrap()
                .child(
                    a11y_label(named_id(format!("remote-{key}-pairing-title")), title)
                        .text_sm()
                        .font_medium()
                        .text_color(theme.foreground),
                )
                .child(toggle_btn),
        );

    if is_open {
        if has_unsaved_edits {
            section = section.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }))
                    .border_1()
                    .border_color(theme.warning.opacity(0.35))
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .xsmall()
                            .flex_shrink_0()
                            .mt(px(2.))
                            .text_color(theme.warning),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(theme.foreground)
                            .child("有未保存修改，配对码按已保存配置生成，请先保存。"),
                    ),
            );
        }

        if connect_url.is_empty() {
            section = section.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2p5()
                    .rounded_md()
                    .bg(theme.secondary.opacity(if is_dark { 0.55 } else { 0.75 }))
                    .border_1()
                    .border_color(subtle_border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(empty_hint),
            );
        } else {
            if let Some(notice) = extra_notice {
                section = section.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(theme.secondary.opacity(if is_dark { 0.5 } else { 0.75 }))
                        .border_1()
                        .border_color(subtle_border)
                        .child(
                            Icon::new(IconName::CircleAlert)
                                .xsmall()
                                .flex_shrink_0()
                                .mt(px(2.))
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(notice),
                        ),
                );
            }

            let uri_copy = connect_url.clone();
            let uri_display = format_wrapped_mono_display(&connect_url, 64);
            let base_display = format_wrapped_mono_display(&base_url, 64);
            let on_copy_uri = on_copy_text;

            let mut row = h_flex()
                .w_full()
                .min_w_0()
                .gap_4()
                .items_start()
                .flex_wrap()
                .p_3()
                .rounded(px(10.))
                .bg(theme.secondary.opacity(if is_dark { 0.42 } else { 0.58 }))
                .border_1()
                .border_color(subtle_border);

            if let Some(img) = qr_image {
                row = row.child(
                    div()
                        .flex_shrink_0()
                        .p_1p5()
                        .rounded_lg()
                        .bg(gpui::rgb(0xFFFFFF))
                        .border_1()
                        .border_color(theme.border)
                        .child(gpui::img(img).size(px(148.))),
                );
            }

            row = row.child(
                v_flex()
                    .flex_1()
                    .min_w(px(240.))
                    .overflow_hidden()
                    .gap_2()
                    .child(
                        a11y_label(
                            named_id(format!("remote-{key}-base-url")),
                            base_display,
                        )
                        .w_full()
                        .min_w_0()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .font_medium()
                        .text_color(theme.foreground),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .p_2()
                            .rounded_md()
                            .bg(theme.background.opacity(if is_dark { 0.72 } else { 0.94 }))
                            .border_1()
                            .border_color(subtle_border)
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(uri_display),
                    )
                    .child(
                        h_flex().gap_2().flex_wrap().child(
                            Button::new(SharedString::from(format!("remote-{key}-copy-uri")))
                                .primary()
                                .small()
                                .icon(Icon::new(IconName::Copy).xsmall())
                                .label("复制配对链接")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_copy_uri(
                                        this,
                                        uri_copy.clone(),
                                        "已复制配对链接（tuka://connect）".into(),
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                    ),
            );
            section = section.child(row);
        }
    }

    section.into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_remote_panel<T: 'static>(
    settings: &PublicSettings,
    status: &RemoteRuntimeStatus,
    inputs: &SettingsInputs,
    state: RemotePanelState<'_>,
    cx: &mut Context<T>,
    on_toggle_enabled: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_toggle_tunnel: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_toggle_relay_pairing: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + Clone + 'static,
    on_toggle_lan_pairing: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_toggle_token_reveal: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_rotate_token: impl Fn(&mut T, &mut Window, &mut Context<T>) + Clone + 'static,
    on_reveal_tunnel_secret: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_hide_tunnel_secret: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_rotate_tunnel_secret: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_relay_v2_action: impl Fn(&mut T, RelayV2Action, &mut Window, &mut Context<T>) + Clone + 'static,
    on_toggle_tunnel_import: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_copy_text: impl Fn(&mut T, String, String, &mut Window, &mut Context<T>) + 'static + Clone,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let subtle_border = crate::ui::theme::subtle_card_border(is_dark);

    let tunnel_cfg = &settings.remote_access.tunnel;
    let encrypted = !is_legacy_v1_tunnel(tunnel_cfg);
    let tunnel_status = &status.tunnel;
    let (tunnel_pill_text, tunnel_pill_dot, tunnel_pill_bg, tunnel_pill_fg, tunnel_pill_border) =
        match tunnel_status.state.as_str() {
            "connected" => (
                if encrypted {
                    "已连接".to_string()
                } else if tunnel_status.instance_id.trim().is_empty() {
                    "已连接".to_string()
                } else {
                    format!("已连接 · {}", tunnel_status.instance_id.trim())
                },
                theme.success,
                theme.success.opacity(if is_dark { 0.16 } else { 0.10 }),
                theme.success,
                theme.success.opacity(0.32),
            ),
            "connecting" => (
                "连接中…".to_string(),
                theme.warning,
                theme.warning.opacity(if is_dark { 0.18 } else { 0.12 }),
                theme.warning,
                theme.warning.opacity(0.35),
            ),
            "error" => (
                "连接失败".to_string(),
                theme.danger,
                theme.danger.opacity(if is_dark { 0.18 } else { 0.10 }),
                theme.danger,
                theme.danger.opacity(0.35),
            ),
            _ => (
                "未开启".to_string(),
                crate::ui::theme::quiet_text(is_dark),
                theme.muted,
                theme.muted_foreground,
                subtle_border,
            ),
        };

    let tunnel_detail_banner = match tunnel_status.state.as_str() {
        "error" => Some((
            format!(
                "中继连接失败：{}",
                if tunnel_status.last_error.trim().is_empty() {
                    "未知错误"
                } else {
                    tunnel_status.last_error.trim()
                }
            ),
            theme.danger,
            true,
        )),
        "connecting" => Some((
            format!(
                "正在向 {} 拨号建立加密隧道…",
                if tunnel_status.relay_url.trim().is_empty() {
                    "Relay 服务端"
                } else {
                    tunnel_status.relay_url.trim()
                }
            ),
            theme.warning,
            false,
        )),
        _ => None,
    };

    let (lan_pill_text, lan_pill_dot, lan_pill_bg, lan_pill_fg, lan_pill_border) =
        match status.state.as_str() {
            "listening" => {
                let bound = if status.bound_addr.trim().is_empty() {
                    status.addr.trim()
                } else {
                    status.bound_addr.trim()
                };
                (
                    format!("监听中 · {bound}"),
                    theme.success,
                    theme.success.opacity(if is_dark { 0.16 } else { 0.10 }),
                    theme.success,
                    theme.success.opacity(0.32),
                )
            }
            "error" => (
                "监听失败".to_string(),
                theme.danger,
                theme.danger.opacity(if is_dark { 0.18 } else { 0.10 }),
                theme.danger,
                theme.danger.opacity(0.35),
            ),
            _ => (
                "未开启".to_string(),
                crate::ui::theme::quiet_text(is_dark),
                theme.muted,
                theme.muted_foreground,
                subtle_border,
            ),
        };

    let lan_detail_banner = match status.state.as_str() {
        "error" => Some((
            format!("监听失败：{}", status.last_error.trim()),
            theme.danger,
            true,
        )),
        _ => None,
    };

    let relay_dirty = inputs.remote_relay_dirty(settings, cx)
        || state.tunnel_enabled_draft != settings.remote_access.tunnel.enabled;
    let lan_dirty = inputs.remote_lan_dirty(settings, cx)
        || state.enabled_draft != settings.remote_access.enabled;

    let ((relay_base_url, relay_connect_url), (lan_base_url, lan_connect_url)) = state
        .revealed
        .map(|info| resolve_remote_pairing_targets(info, settings))
        .unwrap_or_default();

    let draft_instance_id = inputs.remote_instance_id.read(cx).value().trim().to_string();
    let guide_instance_id = if !draft_instance_id.is_empty() {
        draft_instance_id.as_str()
    } else if !tunnel_cfg.instance_id.trim().is_empty() {
        tunnel_cfg.instance_id.trim()
    } else {
        "home-pc"
    };
    let draft_relay_url = inputs.remote_relay_url.read(cx).value().trim().to_string();

    // -------------------------------------------------------------------------
    // Card 1 (Preferred): 公网中继
    // -------------------------------------------------------------------------
    let tunnel_masked = if tunnel_cfg.has_secret {
        tunnel_cfg.secret_masked.clone()
    } else {
        "尚未生成".to_string()
    };

    let show_import_input = state.tunnel_import_open
        || !inputs
            .remote_secret_import
            .read(cx)
            .value()
            .trim()
            .is_empty();

    let mut relay_secret_box = v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .px_3()
        .py_2p5()
        .rounded(px(10.))
        .bg(theme.secondary.opacity(if is_dark { 0.42 } else { 0.56 }))
        .border_1()
        .border_color(subtle_border)
        .gap_2p5()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(180.))
                        .items_center()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            a11y_label("remote-tunnel-secret-title", "隧道密钥")
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.foreground),
                        )
                        .child(
                            a11y_label("remote-tunnel-secret-masked", tunnel_masked)
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .text_color(theme.muted_foreground),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1p5()
                        .child(
                            Button::new("remote-toggle-tunnel-import")
                                .ghost()
                                .xsmall()
                                .label(if show_import_input { "收起导入" } else { "导入" })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_toggle_tunnel_import(this, window, cx);
                                })),
                        )
                        .child(if state.tunnel_secret_revealed.is_some() {
                            Button::new("remote-hide-tunnel-secret")
                                .secondary()
                                .xsmall()
                                .label("隐藏")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_hide_tunnel_secret(this, window, cx);
                                }))
                        } else {
                            Button::new("remote-reveal-tunnel-secret")
                                .secondary()
                                .xsmall()
                                .label("显示")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_reveal_tunnel_secret(this, window, cx);
                                }))
                        })
                        .child(
                            Button::new("remote-rotate-tunnel-secret")
                                .danger()
                                .xsmall()
                                .label("重置")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_rotate_tunnel_secret(this, window, cx);
                                })),
                        ),
                ),
        );

    if let Some(secret) = state.tunnel_secret_revealed {
        let secret_display = format_wrapped_mono_display(secret, 80);
        let env_kv = format_relay_env_kv(guide_instance_id, secret);
        let on_copy_env = on_copy_text.clone();
        relay_secret_box = relay_secret_box.child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .p_2()
                        .rounded_md()
                        .bg(theme.background.opacity(if is_dark { 0.72 } else { 0.94 }))
                        .border_1()
                        .border_color(subtle_border)
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(secret_display),
                )
                .child(
                    h_flex().gap_2().flex_wrap().child(
                        Button::new("remote-copy-tunnel-env")
                            .primary()
                            .small()
                            .icon(Icon::new(IconName::Copy).xsmall())
                            .label("复制为 tuka-relay 环境变量")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_copy_env(
                                    this,
                                    env_kv.clone(),
                                    "已复制 tuka-relay 环境变量（TUKA_RELAY_INSTANCES）".into(),
                                    window,
                                    cx,
                                );
                            })),
                    ),
                ),
        );
    }

    if show_import_input {
        relay_secret_box = relay_secret_box.child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .child(
                    a11y_label("remote-tunnel-import-label", "导入已有密钥")
                        .w_full()
                        .min_w_0()
                        .text_xs()
                        .text_color(theme.muted_foreground),
                )
                .child(Input::new(&inputs.remote_secret_import)),
        );
    }

    let mut relay_form = v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_3();

    if encrypted {
        relay_form = relay_form.child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(
                    a11y_label(
                        "remote-relay-readme-hint",
                        "开启并保存后点击下方「显示配对码」，每次仅供一台设备使用，5 分钟内有效。",
                    )
                    .flex_1()
                    .min_w(px(240.))
                    .text_xs()
                    .text_color(theme.muted_foreground),
                )
                .child(
                    Button::new("remote-relay-github-link")
                        .link()
                        .xsmall()
                        .label("tuka-relay README ↗")
                        .on_click(|_, _, cx| {
                            cx.open_url(TUKA_RELAY_GITHUB_URL);
                        }),
                ),
        );

        if state.v2_upgraded_notice {
            let dismiss = on_relay_v2_action.clone();
            let show_pairing = on_toggle_relay_pairing.clone();
            let rotate_token = on_rotate_token.clone();
            let step1_text = match tunnel_status.state.as_str() {
                "connected" => "1. 隧道已连接，端到端加密已生效。".to_string(),
                "connecting" => format!(
                    "1. 正在连接 {} 建立端到端加密隧道…",
                    if tunnel_status.relay_url.trim().is_empty() {
                        DEFAULT_OFFICIAL_RELAY_URL
                    } else {
                        tunnel_status.relay_url.trim()
                    }
                ),
                "error" => "1. 当前连接失败，请参考下方排查提示或一键改用官方中继。".to_string(),
                _ => "1. 已完成 V2 升级，开启右上角开关即可连接。".to_string(),
            };
            let mut step2_row = h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.))
                        .text_xs()
                        .text_color(theme.foreground)
                        .child("2. 重新配对设备：旧版 V1 中继配对已失效，请重新扫码或粘贴新配对链接。"),
                );
            if !state.relay_pairing_open && !state.is_remote_instance {
                step2_row = step2_row.child(
                    Button::new("remote-v2-post-show-pairing")
                        .primary()
                        .xsmall()
                        .label("显示配对码")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            show_pairing(this, true, window, cx);
                        })),
                );
            }
            let step3_row = h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.))
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("3. 安全建议（可选）：如旧版管理 Token 曾外借，建议顺手重置一次。"),
                )
                .child(
                    Button::new("remote-v2-post-rotate-token")
                        .secondary()
                        .xsmall()
                        .label("重置共享 Token")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            rotate_token(this, window, cx);
                        })),
                );

            relay_form = relay_form.child(
                v_flex()
                    .id("remote-v2-upgraded-banner")
                    .w_full()
                    .min_w_0()
                    .p_3()
                    .rounded(px(10.))
                    .bg(theme.success.opacity(if is_dark { 0.14 } else { 0.08 }))
                    .border_1()
                    .border_color(theme.success.opacity(0.32))
                    .gap_2()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(IconName::Shield)
                                            .small()
                                            .text_color(theme.success),
                                    )
                                    .child(
                                        a11y_label(
                                            "remote-v2-upgraded-title",
                                            "已升级至 V2 端到端加密中继",
                                        )
                                        .text_sm()
                                        .font_semibold()
                                        .text_color(theme.foreground),
                                    ),
                            )
                            .child(
                                Button::new("remote-v2-upgraded-dismiss")
                                    .ghost()
                                    .xsmall()
                                    .label("知道了")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        dismiss(
                                            this,
                                            RelayV2Action::DismissUpgradedNotice,
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(step1_text),
                    )
                    .child(step2_row)
                    .child(step3_row),
            );
        }
    } else {
        let saved_custom_relay = is_custom_relay_url(&tunnel_cfg.relay_url)
            .then(|| tunnel_cfg.relay_url.trim().to_string());
        let has_custom_relay = saved_custom_relay.is_some();
        let effective_use_official = !has_custom_relay || state.v2_upgrade_use_official;

        let toggle_upgrade = on_relay_v2_action.clone();
        let upgrade_open = state.v2_upgrade_open;
        let mut upgrade_card = v_flex()
            .id("remote-v1-upgrade-card")
            .w_full()
            .min_w_0()
            .p_3()
            .rounded(px(10.))
            .bg(theme.warning.opacity(if is_dark { 0.13 } else { 0.08 }))
            .border_1()
            .border_color(theme.warning.opacity(0.32))
            .gap_2p5()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w(px(240.))
                            .items_start()
                            .gap_2()
                            .child(
                                Icon::new(IconName::Shield)
                                    .small()
                                    .flex_shrink_0()
                                    .mt(px(2.))
                                    .text_color(theme.warning),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        a11y_label(
                                            "remote-v1-upgrade-title",
                                            "当前使用旧版中继（V1）— 可升级至 V2 端到端加密",
                                        )
                                        .text_sm()
                                        .font_semibold()
                                        .text_color(theme.foreground),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("旧版 V1 在中继节点终止 TLS 且依赖服务端预设密钥；升级到 V2 后全程端到端加密、免配置隧道密钥，支持按设备独立扫码配对与单设备撤销。"),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_2()
                            .child(if upgrade_open {
                                Button::new("remote-v2-upgrade-toggle")
                                    .accessibility_id("tuka.settings.remote.v2-upgrade-toggle")
                                    .secondary()
                                    .small()
                                    .label("收起指引")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        toggle_upgrade(
                                            this,
                                            RelayV2Action::ToggleUpgradePanel(false),
                                            window,
                                            cx,
                                        );
                                    }))
                            } else {
                                Button::new("remote-v2-upgrade-toggle")
                                    .accessibility_id("tuka.settings.remote.v2-upgrade-toggle")
                                    .primary()
                                    .small()
                                    .label("升级到 V2…")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        toggle_upgrade(
                                            this,
                                            RelayV2Action::ToggleUpgradePanel(true),
                                            window,
                                            cx,
                                        );
                                    }))
                            }),
                    ),
            );

        if upgrade_open {
            let mut guide_body = v_flex()
                .w_full()
                .min_w_0()
                .pt_2p5()
                .border_t_1()
                .border_color(theme.warning.opacity(0.24))
                .gap_3();

            // Step 1: Target relay selection
            let mut step1_box = v_flex().w_full().min_w_0().gap_2().child(
                a11y_label("remote-v2-step1-title", "1. 选择升级后的中继服务")
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.foreground),
            );

            if let Some(custom_url) = saved_custom_relay {
                let select_official = on_relay_v2_action.clone();
                let select_self = on_relay_v2_action.clone();

                let radio_dot = |selected: bool| {
                    h_flex()
                        .size(px(14.))
                        .mt(px(2.))
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_1()
                        .border_color(if selected {
                            theme.primary
                        } else {
                            theme.muted_foreground.opacity(0.5)
                        })
                        .when(selected, |d| {
                            d.child(div().size(px(7.)).rounded_full().bg(theme.primary))
                        })
                };

                let official_selected = effective_use_official;
                let self_selected = !effective_use_official;

                let official_card = div()
                    .id("remote-v2-target-official")
                    .accessibility_id("tuka.settings.remote.v2-target-official")
                    .role(Role::RadioButton)
                    .aria_label("切换到官方公共中继（推荐 · 零运维）")
                    .aria_selected(official_selected)
                    .cursor_pointer()
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(if official_selected {
                        theme.primary.opacity(if is_dark { 0.16 } else { 0.08 })
                    } else {
                        theme.background.opacity(if is_dark { 0.55 } else { 0.82 })
                    })
                    .border_1()
                    .border_color(if official_selected {
                        theme.primary.opacity(0.55)
                    } else {
                        subtle_border
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        select_official(
                            this,
                            RelayV2Action::SelectUpgradeUseOfficial(true),
                            window,
                            cx,
                        );
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .gap_2()
                            .child(radio_dot(official_selected))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .flex_wrap()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .text_color(theme.foreground)
                                                    .child("切换到官方公共中继（推荐 · 零运维）"),
                                            )
                                            .child(
                                                div()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(DEFAULT_OFFICIAL_RELAY_URL),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("无需升级或维护自建 tuka-relay，升级后立即可用。"),
                                    ),
                            ),
                    );

                let mut self_content = v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(theme.foreground)
                                    .child("保留当前自建中继"),
                            )
                            .child(
                                div()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(custom_url),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("继续使用自有域名；升级前请确认自建服务端已开启 V2 入口。"),
                    );

                if self_selected {
                    self_content = self_content.child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .mt_1()
                            .px_2p5()
                            .py_2()
                            .rounded_md()
                            .bg(theme.secondary.opacity(if is_dark { 0.55 } else { 0.78 }))
                            .border_1()
                            .border_color(subtle_border)
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .child("自建服务端升级前检查清单："),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("• tuka-relay 已更新到支持 V2 的版本"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("• 如仍保留 TUKA_RELAY_INSTANCES 兼容其他 V1 设备，已设置 TUKA_RELAY_PUBLIC=true；否则直接移除该环境变量"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("• 反向代理已转发 /tunnel/v2/connect 与 /i/（开启 WebSocket Upgrade）"),
                            ),
                    );
                }

                let self_card = div()
                    .id("remote-v2-target-selfhosted")
                    .accessibility_id("tuka.settings.remote.v2-target-selfhosted")
                    .role(Role::RadioButton)
                    .aria_label("保留当前自建中继")
                    .aria_selected(self_selected)
                    .cursor_pointer()
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(if self_selected {
                        theme.primary.opacity(if is_dark { 0.16 } else { 0.08 })
                    } else {
                        theme.background.opacity(if is_dark { 0.55 } else { 0.82 })
                    })
                    .border_1()
                    .border_color(if self_selected {
                        theme.primary.opacity(0.55)
                    } else {
                        subtle_border
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        select_self(
                            this,
                            RelayV2Action::SelectUpgradeUseOfficial(false),
                            window,
                            cx,
                        );
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .gap_2()
                            .child(radio_dot(self_selected))
                            .child(self_content),
                    );

                step1_box = step1_box.child(official_card).child(self_card);
            } else {
                step1_box = step1_box.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(theme.background.opacity(if is_dark { 0.55 } else { 0.82 }))
                        .border_1()
                        .border_color(subtle_border)
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(format!(
                            "升级后将自动连接官方公共中继（{DEFAULT_OFFICIAL_RELAY_URL}），免服务端部署，升级后立即可用。"
                        )),
                );
            }

            // Step 2: Impact transparency
            let mut step2_box = v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .child(
                    a11y_label("remote-v2-step2-title", "2. 升级影响说明")
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.foreground),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("• 不可降级：将自动生成本机 P-256 设备身份并清除旧版 V1 隧道密钥，升级后无法退回 V1。"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("• 需重新配对：通过旧版 V1 中继连接的手机 / Web / 桌面端将断开，升级后请点击「显示配对码」重新扫码（局域网直连不受影响）。"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("• 安全建议：旧版 V1 与局域网共用管理 Token，如曾外借旧版链接，升级后建议在下方重置一次。"),
                );

            if state.is_remote_instance {
                step2_box = step2_box.child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(theme.warning)
                        .child("• 远端管理提示：若当前正通过旧版中继连接该主机，升级会立即断开当前连接；V2 配对码需在目标主机本机查看。"),
                );
            }

            let confirm_action = on_relay_v2_action.clone();
            let cancel_action = on_relay_v2_action.clone();
            let confirm_label = if effective_use_official {
                "确认升级并使用官方中继"
            } else {
                "确认升级并保留自建中继"
            };

            guide_body = guide_body
                .child(step1_box)
                .child(step2_box)
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    Button::new("remote-v2-upgrade-confirm")
                                        .accessibility_id("tuka.settings.remote.v2-upgrade-confirm")
                                        .primary()
                                        .small()
                                        .disabled(state.saving)
                                        .label(confirm_label)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            confirm_action(
                                                this,
                                                RelayV2Action::ConfirmUpgrade {
                                                    use_official: effective_use_official,
                                                },
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("remote-v2-upgrade-cancel")
                                        .secondary()
                                        .small()
                                        .label("取消")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cancel_action(
                                                this,
                                                RelayV2Action::ToggleUpgradePanel(false),
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        )
                        .child(
                            Button::new("remote-v2-upgrade-readme")
                                .link()
                                .xsmall()
                                .label("查看自建 V2 配置文档 ↗")
                                .on_click(|_, _, cx| {
                                    cx.open_url(TUKA_RELAY_GITHUB_URL);
                                }),
                        ),
                );

            upgrade_card = upgrade_card.child(guide_body);
        }

        relay_form = relay_form.child(upgrade_card).child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(
                    a11y_label(
                        "remote-relay-readme-hint",
                        "以下为旧版 V1 静态实例配置（需与服务端 TUKA_RELAY_INSTANCES 一致）。",
                    )
                    .flex_1()
                    .min_w(px(240.))
                    .text_xs()
                    .text_color(theme.muted_foreground),
                )
                .child(
                    Button::new("remote-relay-github-link")
                        .link()
                        .xsmall()
                        .label("tuka-relay README ↗")
                        .on_click(|_, _, cx| {
                            cx.open_url(TUKA_RELAY_GITHUB_URL);
                        }),
                ),
        );
    }

    if let Some((detail, dot_color, is_err)) = tunnel_detail_banner {
        let show_v2_self_hosted_recovery =
            encrypted && is_err && is_custom_relay_url(&tunnel_cfg.relay_url);
        let mut status_content = v_flex().flex_1().min_w_0().gap_2().child(
            a11y_status("remote-tunnel-status", detail.clone(), detail)
                .w_full()
                .min_w_0()
                .text_xs()
                .text_color(theme.foreground),
        );
        if show_v2_self_hosted_recovery {
            let switch_official = on_relay_v2_action.clone();
            status_content = status_content
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("自建 V2 中继排查：确认 tuka-relay 已升级到 V2、若保留 TUKA_RELAY_INSTANCES 则设置 TUKA_RELAY_PUBLIC=true，且反代已放行 /tunnel/v2/connect 与 /i/ 的 WebSocket 转发。"),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            Button::new("remote-v2-error-use-official")
                                .accessibility_id("tuka.settings.remote.v2-error-use-official")
                                .secondary()
                                .xsmall()
                                .disabled(state.saving)
                                .label("一键改用官方中继")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    switch_official(
                                        this,
                                        RelayV2Action::SwitchToOfficialRelay,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("remote-v2-error-readme")
                                .link()
                                .xsmall()
                                .label("查看 V2 配置文档 ↗")
                                .on_click(|_, _, cx| {
                                    cx.open_url(TUKA_RELAY_GITHUB_URL);
                                }),
                        ),
                );
        }
        relay_form = relay_form.child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .gap_2()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(if is_err {
                    theme.danger.opacity(if is_dark { 0.16 } else { 0.09 })
                } else {
                    theme.secondary
                })
                .border_1()
                .border_color(if is_err {
                    theme.danger.opacity(0.32)
                } else {
                    subtle_border
                })
                .child(div().size(px(8.)).mt(px(4.)).flex_shrink_0().rounded_full().bg(dot_color))
                .child(status_content),
        );
    }

    if encrypted {
        let draft_is_custom = is_custom_relay_url(&draft_relay_url);
        let relay_entity = inputs.remote_relay_url.clone();
        let mut relay_label_row = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                a11y_label("remote-tunnel-relay-label", "中继地址（可选）")
                    .text_xs()
                    .font_medium(),
            );
        if draft_is_custom {
            relay_label_row = relay_label_row.child(
                Button::new("remote-v2-reset-official-relay")
                    .ghost()
                    .xsmall()
                    .label("恢复官方中继")
                    .on_click(cx.listener(move |_, _, window, cx| {
                        relay_entity.update(cx, |s, cx| {
                            s.set_value(DEFAULT_OFFICIAL_RELAY_URL, window, cx);
                        });
                    })),
            );
        }
        relay_form = relay_form.child(
            v_flex()
                .gap_1()
                .child(relay_label_row)
                .child(Input::new(&inputs.remote_relay_url))
                .child(
                    a11y_label(
                        "remote-tunnel-v2-relay-helper",
                        if draft_is_custom {
                            format!(
                                "当前配置为自建 V2 中继；留空或恢复为 {DEFAULT_OFFICIAL_RELAY_URL} 并保存可切回官方公共中继。"
                            )
                        } else {
                            format!(
                                "留空默认连接官方公共中继（{DEFAULT_OFFICIAL_RELAY_URL}），免服务端部署；也可填写自建 V2 中继的 HTTPS 地址。"
                            )
                        },
                    )
                    .w_full()
                    .min_w_0()
                    .text_xs()
                    .text_color(theme.muted_foreground),
                ),
        );
        let refresh = on_relay_v2_action.clone();
        relay_form = relay_form.child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_sm()
                        .child(format!("已配对设备 · {}", tunnel_cfg.devices.len())),
                )
                .child(
                    Button::new("relay-refresh")
                        .xsmall()
                        .secondary()
                        .label("刷新")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            refresh(this, RelayV2Action::RefreshDevices, window, cx)
                        })),
                ),
        );
        let mut devices: Vec<_> = tunnel_cfg.devices.iter().collect();
        devices.sort_by(|a, b| b.1.created.cmp(&a.1.created));
        for (index, (id, device)) in devices.into_iter().enumerate() {
            let revoke = on_relay_v2_action.clone();
            let id = id.clone();
            let label = SharedString::from(format!(
                "{} · {} · {:.8}",
                device.client, device.created, id
            ));
            relay_form = relay_form.child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().child(label.clone()))
                    .child(
                        Button::new(("relay-revoke", index))
                            .xsmall()
                            .danger()
                            .label("撤销")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let action = RelayV2Action::RequestRevokeDevice {
                                    id: id.clone(),
                                    label: label.clone(),
                                };
                                revoke(this, action, window, cx);
                            })),
                    ),
            );
        }
    } else {
        let relay_pairing_preview =
            derived_relay_pairing_base_url(&draft_relay_url, &draft_instance_id)
                .map(|u| format!("配对地址：{u}"))
                .unwrap_or_else(|| "配对地址：https://<Relay域名>/i/<实例ID>".to_string());

        relay_form = relay_form
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_3()
                            .items_start()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        a11y_label("remote-tunnel-relay-label", "Relay 地址")
                                            .text_xs()
                                            .font_medium(),
                                    )
                                    .child(Input::new(&inputs.remote_relay_url)),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        a11y_label("remote-tunnel-instance-label", "实例 ID")
                                            .text_xs()
                                            .font_medium(),
                                    )
                                    .child(Input::new(&inputs.remote_instance_id)),
                            ),
                    )
                    .child(
                        a11y_label("remote-tunnel-pairing-preview", relay_pairing_preview)
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    ),
            )
            .child(relay_secret_box);
    }

    let (version_pill_text, version_pill_bg, version_pill_fg, version_pill_border) = if encrypted {
        (
            "V2 加密",
            theme.primary.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.primary,
            theme.primary.opacity(0.28),
        )
    } else {
        (
            "旧版 V1",
            theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.warning,
            theme.warning.opacity(0.32),
        )
    };

    let relay_header_badge = h_flex()
        .items_center()
        .gap_2()
        .child(render_remote_pill(
            "remote-tunnel-version-pill",
            version_pill_text,
            None,
            version_pill_bg,
            version_pill_fg,
            version_pill_border,
        ))
        .child(render_remote_pill(
            "remote-tunnel-header-status",
            tunnel_pill_text,
            Some(tunnel_pill_dot),
            tunnel_pill_bg,
            tunnel_pill_fg,
            tunnel_pill_border,
        ))
        .child(
            Switch::new("remote-tunnel-enabled-switch")
                .checked(state.tunnel_enabled_draft)
                .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                    on_toggle_tunnel(this, *checked, window, cx);
                })),
        )
        .into_any_element();

    let relay_leading = h_flex()
        .items_center()
        .gap_2()
        .child(
            h_flex()
                .size(px(28.))
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .bg(theme.primary.opacity(if is_dark { 0.2 } else { 0.12 }))
                .child(Icon::new(IconName::Globe).small().text_color(theme.primary)),
        )
        .into_any_element();

    let relay_card = render_section_card_with_header(
        "remote.tunnel",
        "公网中继（首选）",
        "本机主动出站连接 tuka-relay，免公网端口暴露。",
        Some(relay_leading),
        Some(relay_header_badge),
        cx,
    )
    .child(relay_form)
    .child(render_remote_pairing_section(
        "relay",
        "公网中继配对码",
        state.relay_pairing_open,
        relay_dirty,
        relay_base_url,
        relay_connect_url,
        state.relay_qr_image,
        if encrypted {
            "请先开启并保存公网中继。"
        } else {
            "请先填写并保存「Relay 地址」与「实例 ID」。"
        },
        None,
        cx,
        on_toggle_relay_pairing,
        on_copy_text.clone(),
    ));

    // -------------------------------------------------------------------------
    // Card 2 (Secondary): 局域网监听
    // -------------------------------------------------------------------------
    let theme = cx.theme();
    let mut lan_form = v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_3();

    if let Some((detail, dot_color, is_err)) = lan_detail_banner {
        lan_form = lan_form.child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .gap_2()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(if is_err {
                    theme.danger.opacity(if is_dark { 0.16 } else { 0.09 })
                } else {
                    theme.secondary
                })
                .border_1()
                .border_color(if is_err {
                    theme.danger.opacity(0.32)
                } else {
                    subtle_border
                })
                .child(div().size(px(8.)).mt(px(4.)).flex_shrink_0().rounded_full().bg(dot_color))
                .child(
                    a11y_status("remote-runtime-status", detail.clone(), detail)
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(theme.foreground),
                ),
        );
    }

    lan_form = lan_form.child(
        h_flex()
            .w_full()
            .min_w_0()
            .gap_3()
            .items_start()
            .flex_wrap()
            .child(
                v_flex()
                    .flex_basis(px(260.))
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .min_w(px(220.))
                    .gap_1()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                a11y_label("remote-addr-label", "监听地址")
                                    .text_xs()
                                    .font_medium(),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child({
                                        let addr_entity = inputs.remote_addr.clone();
                                        Button::new("remote-preset-loopback")
                                            .ghost()
                                            .xsmall()
                                            .label("仅本机")
                                            .on_click(cx.listener(move |_, _, window, cx| {
                                                addr_entity.update(cx, |s, cx| {
                                                    s.set_value("127.0.0.1:18789", window, cx);
                                                });
                                            }))
                                    })
                                    .child({
                                        let addr_entity = inputs.remote_addr.clone();
                                        Button::new("remote-preset-lan")
                                            .ghost()
                                            .xsmall()
                                            .label("局域网")
                                            .on_click(cx.listener(move |_, _, window, cx| {
                                                addr_entity.update(cx, |s, cx| {
                                                    s.set_value("0.0.0.0:18789", window, cx);
                                                });
                                            }))
                                    }),
                            ),
                    )
                    .child(Input::new(&inputs.remote_addr)),
            )
            .child(
                v_flex()
                    .flex_basis(px(320.))
                    .flex_grow(1.3)
                    .flex_shrink(1.0)
                    .min_w(px(240.))
                    .gap_1()
                    .child(
                        a11y_label("remote-public-url-label", "访问地址（可选）")
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .font_medium(),
                    )
                    .child(Input::new(&inputs.remote_public_url)),
            ),
    );

    let lan_header_badge = h_flex()
        .items_center()
        .gap_2p5()
        .child(render_remote_pill(
            "remote-lan-header-status",
            lan_pill_text,
            Some(lan_pill_dot),
            lan_pill_bg,
            lan_pill_fg,
            lan_pill_border,
        ))
        .child(
            Switch::new("remote-enabled-switch")
                .checked(state.enabled_draft)
                .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                    on_toggle_enabled(this, *checked, window, cx);
                })),
        )
        .into_any_element();

    let lan_leading = h_flex()
        .items_center()
        .gap_2()
        .child(
            h_flex()
                .size(px(28.))
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .bg(theme.secondary)
                .border_1()
                .border_color(subtle_border)
                .child(
                    Icon::new(IconName::Laptop)
                        .small()
                        .text_color(theme.muted_foreground),
                ),
        )
        .into_any_element();

    let lan_is_loopback = lan_base_url.starts_with("http://127.0.0.1")
        || lan_base_url.starts_with("http://localhost")
        || lan_base_url.starts_with("http://[::1]");
    let lan_loopback_notice = lan_is_loopback
        .then_some("当前为本机回环地址，其他设备直连请改监听 0.0.0.0:18789 或填写访问地址。");

    let lan_card = render_section_card_with_header(
        "remote.listener",
        "局域网监听",
        "同局域网直连（监听 0.0.0.0）；如需公网访问，反向代理与 HTTPS 证书需自行解决。",
        Some(lan_leading),
        Some(lan_header_badge),
        cx,
    )
    .child(lan_form)
    .child(render_remote_pairing_section(
        "lan",
        "局域网配对码",
        state.lan_pairing_open,
        lan_dirty,
        lan_base_url,
        lan_connect_url,
        state.lan_qr_image,
        "暂未获取到局域网配对地址，请先保存后重试。",
        lan_loopback_notice,
        cx,
        on_toggle_lan_pairing,
        on_copy_text.clone(),
    ));

    // -------------------------------------------------------------------------
    // Card 3 (Shared): 配对 Token 与跨域白名单
    // -------------------------------------------------------------------------
    let theme = cx.theme();
    let masked = if settings.remote_access.has_token {
        settings.remote_access.token_masked.clone()
    } else {
        "尚未生成".to_string()
    };

    let security_leading = h_flex()
        .size(px(28.))
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .bg(theme.secondary)
        .border_1()
        .border_color(subtle_border)
        .child(
            Icon::new(IconName::Shield)
                .small()
                .text_color(theme.muted_foreground),
        )
        .into_any_element();

    let mut security_card = render_section_card_with_header(
        "remote.pairing",
        "配对 Token 与跨域",
        if encrypted {
            "此 Token 用于局域网管理，请勿分享。重置后，所有已配对的中继设备也需要重新扫码。"
        } else {
            "旧版中继与局域网共用管理 Token，曾外借请立即轮换。"
        },
        Some(security_leading),
        None,
        cx,
    )
    .child(
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_3()
            .flex_wrap()
            .px_3()
            .py_2p5()
            .rounded(px(10.))
            .bg(theme.secondary.opacity(if is_dark { 0.42 } else { 0.56 }))
            .border_1()
            .border_color(subtle_border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(200.))
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        a11y_label("remote-token-title", "配对 Token")
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.foreground),
                    )
                    .child(
                        a11y_label("remote-token-masked", masked)
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .child(if state.token_open {
                        Button::new("remote-hide-token")
                            .secondary()
                            .xsmall()
                            .label("隐藏")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_toggle_token_reveal(this, false, window, cx);
                            }))
                    } else {
                        Button::new("remote-reveal-token")
                            .secondary()
                            .xsmall()
                            .label("显示")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_toggle_token_reveal(this, true, window, cx);
                            }))
                    })
                    .child(
                        Button::new("remote-rotate-token")
                            .danger()
                            .xsmall()
                            .label("重置")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_rotate_token(this, window, cx);
                            })),
                    ),
            ),
    );

    if state.token_open
        && let Some(info) = state.revealed
    {
        let token_val = info.token.clone();
        let token_display = format_wrapped_mono_display(&info.token, 80);
        let on_copy_token = on_copy_text;
        security_card = security_card.child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .p_3()
                .rounded(px(10.))
                .bg(theme.secondary.opacity(if is_dark { 0.42 } else { 0.56 }))
                .border_1()
                .border_color(subtle_border)
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .p_2()
                        .rounded_md()
                        .bg(theme.background.opacity(if is_dark { 0.72 } else { 0.94 }))
                        .border_1()
                        .border_color(subtle_border)
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(token_display),
                )
                .child(
                    h_flex().gap_2().child(
                        Button::new("remote-copy-token")
                            .primary()
                            .small()
                            .icon(Icon::new(IconName::Copy).xsmall())
                            .label("复制配对 Token")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_copy_token(
                                    this,
                                    token_val.clone(),
                                    "已复制共享配对 Token".into(),
                                    window,
                                    cx,
                                );
                            })),
                    ),
                ),
        );
    }

    security_card = security_card.child(
        v_flex()
            .pt_3()
            .border_t_1()
            .border_color(theme.border.opacity(0.65))
            .gap_1p5()
            .child(
                a11y_label("remote-origins-label", "允许跨域的 Web Origin（每行一个）")
                    .text_xs()
                    .font_medium(),
            )
            .child(Textarea::new(&inputs.remote_allowed_origins))
            .child(
                a11y_label(
                    "remote-origins-hint",
                    "仅在浏览器使用 Web 端直连本机时需要填写；填协议 + 域名（含非默认端口），如 https://tuka.example.com，不含路径。",
                )
                .w_full()
                .min_w_0()
                .text_xs()
                .text_color(theme.muted_foreground),
            ),
    );

    v_flex()
        .w_full()
        .gap_4()
        .child(relay_card)
        .child(lan_card)
        .child(security_card)
        .into_any_element()
}

fn render_guide_step(
    step_num: &str,
    title: &str,
    description: &str,
    extra: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let mut body = v_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_sm()
                .font_medium()
                .text_color(theme.foreground)
                .child(title.to_string()),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(description.to_string()),
        );
    if let Some(extra) = extra {
        body = body.child(div().pt_1().child(extra));
    }
    h_flex()
        .items_start()
        .gap_3()
        .p_3()
        .rounded(px(10.))
        .bg(theme.secondary.opacity(if is_dark { 0.45 } else { 0.55 }))
        .border_1()
        .border_color(crate::ui::theme::subtle_card_border(is_dark))
        .child(
            h_flex()
                .flex_shrink_0()
                .size(px(22.))
                .mt(px(1.))
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(theme.primary.opacity(if is_dark { 0.22 } else { 0.12 }))
                .text_xs()
                .font_semibold()
                .text_color(theme.primary)
                .child(step_num.to_string()),
        )
        .child(body)
        .into_any_element()
}

pub struct BrowserPanelState {
    pub bridge_connected: Option<bool>,
    pub bridge_status_unavailable: bool,
    pub guide_expanded: bool,
}

pub fn render_browser_panel<T: 'static>(
    data_dir: &str,
    BrowserPanelState {
        bridge_connected,
        bridge_status_unavailable,
        guide_expanded,
    }: BrowserPanelState,
    cx: &mut Context<T>,
    on_open_dir: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + 'static + Clone,
    on_copy_text: impl Fn(&mut T, String, String, &mut Window, &mut Context<T>) + 'static + Clone,
    on_toggle_guide: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let ext_dir = if data_dir.trim().is_empty() {
        String::new()
    } else {
        std::path::PathBuf::from(data_dir)
            .join("browser-extension")
            .to_string_lossy()
            .into_owned()
    };

    let (badge_dot, badge_bg, badge_fg, badge_border, status_text, status_hint) =
        if bridge_status_unavailable {
            (
                crate::ui::theme::quiet_text(is_dark),
                theme.muted,
                theme.muted_foreground,
                crate::ui::theme::subtle_card_border(is_dark),
                "无法确认状态",
                "暂时无法查询本地引擎的桥接状态，请确认 Tuka 引擎运行正常。",
            )
        } else {
            match bridge_connected {
                Some(true) => (
                    theme.success,
                    theme.success.opacity(if is_dark { 0.16 } else { 0.10 }),
                    theme.success,
                    theme.success.opacity(0.30),
                    "扩展已连接",
                    "Tuka Browser Bridge 已就绪，浏览器任务将零弹窗直连当前已登录的 Edge / Chrome。",
                ),
                Some(false) => (
                    theme.warning,
                    theme.warning.opacity(if is_dark { 0.18 } else { 0.12 }),
                    theme.warning,
                    theme.warning.opacity(0.35),
                    "尚未连接",
                    "完成下方两步加载扩展后，状态会在 1–2 秒内自动变为绿色「扩展已连接」。",
                ),
                None => (
                    crate::ui::theme::quiet_text(is_dark),
                    theme.muted,
                    theme.muted_foreground,
                    crate::ui::theme::subtle_card_border(is_dark),
                    "检测中",
                    "正在检查浏览器桥接状态，或当前连接的远程引擎未启用本机浏览器桥接。",
                ),
            }
        };

    let status_badge = h_flex()
        .id("browser-bridge-status-badge")
        .accessibility_id("tuka.settings.browser.status")
        .role(Role::Status)
        .flex_shrink_0()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_0p5()
        .rounded_full()
        .bg(badge_bg)
        .border_1()
        .border_color(badge_border)
        .text_xs()
        .font_medium()
        .text_color(badge_fg)
        .child(div().size(px(6.)).rounded_full().bg(badge_dot))
        .child(status_text)
        .into_any_element();

    let leading_icon = h_flex()
        .size(px(28.))
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .bg(theme.primary.opacity(if is_dark { 0.18 } else { 0.10 }))
        .child(Icon::new(IconName::Layers).small().text_color(theme.primary))
        .into_any_element();

    let on_copy_edge = on_copy_text.clone();
    let on_copy_chrome = on_copy_text.clone();
    let step1_extra = h_flex()
        .gap_2()
        .flex_wrap()
        .child(
            Button::new("copy-edge-extensions-url")
                .accessibility_id("tuka.settings.browser.copy-edge-url")
                .primary()
                .small()
                .icon(Icon::new(IconName::Copy).xsmall())
                .label("复制 edge://extensions")
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_copy_edge(
                        this,
                        "edge://extensions".into(),
                        "已复制 edge://extensions，请在 Edge 地址栏粘贴并回车".into(),
                        window,
                        cx,
                    )
                })),
        )
        .child(
            Button::new("copy-chrome-extensions-url")
                .accessibility_id("tuka.settings.browser.copy-chrome-url")
                .secondary()
                .small()
                .icon(Icon::new(IconName::Copy).xsmall())
                .label("复制 chrome://extensions")
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_copy_chrome(
                        this,
                        "chrome://extensions".into(),
                        "已复制 chrome://extensions，请在 Chrome 地址栏粘贴并回车".into(),
                        window,
                        cx,
                    )
                })),
        )
        .into_any_element();

    let is_connected = bridge_connected == Some(true) && !bridge_status_unavailable;
    let show_steps = !is_connected || guide_expanded;

    let mut card = render_section_card_with_header(
        "browser.bridge",
        "Tuka Browser Bridge 浏览器扩展",
        "免弹窗直连本机已登录的 Microsoft Edge（或 Chrome），操控期间支持页内一键「我要接管」。",
        Some(leading_icon),
        Some(status_badge),
        cx,
    )
    .child(
        a11y_status("browser-bridge-status-hint", status_hint, status_hint)
            .text_xs()
            .text_color(theme.muted_foreground),
    );

    if is_connected {
        let mut quick_actions = h_flex().gap_2().flex_wrap().items_center();
        if !ext_dir.is_empty() {
            let open_dir_quick = ext_dir.clone();
            let on_open_quick = on_open_dir.clone();
            quick_actions = quick_actions.child(
                Button::new("browser-open-ext-quick-btn")
                    .accessibility_id("tuka.settings.browser.open-ext-dir")
                    .accessibility_label(if cfg!(target_os = "windows") {
                        "在资源管理器中打开浏览器扩展目录"
                    } else {
                        "在访达中打开浏览器扩展目录"
                    })
                    .secondary()
                    .small()
                    .icon(Icon::new(IconName::FolderOpen).xsmall())
                    .label(if cfg!(target_os = "windows") {
                        "打开扩展目录"
                    } else {
                        "在访达中打开扩展目录"
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_open_quick(this, open_dir_quick.clone(), window, cx)
                    })),
            );
        }
        quick_actions = quick_actions.child(
            Button::new("browser-toggle-guide-btn")
                .accessibility_id("tuka.settings.browser.toggle-guide")
                .ghost()
                .small()
                .icon(
                    Icon::new(if show_steps {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .xsmall(),
                )
                .label(if show_steps {
                    "收起安装与重装步骤"
                } else {
                    "查看安装与重装步骤"
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_toggle_guide(this, window, cx)
                })),
        );
        card = card.child(quick_actions);
    }

    if show_steps {
        card = card.child(render_guide_step(
            "1",
            "在浏览器中打开扩展管理页并开启「开发人员模式」",
            "浏览器出于安全策略限制外部直接跳转内部页面，请复制地址并在浏览器地址栏粘贴回车。",
            Some(step1_extra),
            cx,
        ));

        if !ext_dir.is_empty() {
            let open_dir_val = ext_dir.clone();
            let step2_extra = v_flex()
                .gap_2()
                .child(render_copyable_path_box(
                    "browser-ext-dir-path",
                    "tuka.settings.browser.ext-path",
                    ext_dir.clone(),
                    cx,
                ))
                .child(
                    h_flex().gap_2().flex_wrap().child(
                        Button::new("browser-open-ext-btn")
                            .accessibility_id("tuka.settings.browser.open-ext-dir-step")
                            .accessibility_label(if cfg!(target_os = "windows") {
                                "在资源管理器中打开浏览器扩展目录"
                            } else {
                                "在访达中打开浏览器扩展目录"
                            })
                            .secondary()
                            .small()
                            .icon(Icon::new(IconName::FolderOpen).xsmall())
                            .label(if cfg!(target_os = "windows") {
                                "打开目录"
                            } else {
                                "在访达中打开"
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_open_dir(this, open_dir_val.clone(), window, cx)
                            })),
                    ),
                )
                .into_any_element();

            card = card.child(render_guide_step(
                "2",
                "加载解压缩的扩展并选择下方目录",
                "点击浏览器中的「加载解压缩的扩展」（Chrome 为「加载已解压的扩展程序」），粘贴路径选择该目录即可（请勿删除该目录）。",
                Some(step2_extra),
                cx,
            ));
        } else {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("当前未获取到本机数据目录路径（若连接到远端引擎，请在本地桌面端安装扩展）。"),
            );
        }
    }

    card = card.child(
        div()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child("提示：发行版已内置 agent-browser；升级 Tuka 后在扩展页点击「重新加载」即可同步最新扩展。"),
    );

    v_flex()
        .w_full()
        .gap_4()
        .child(card)
        .into_any_element()
}

pub(crate) fn format_openai_plan_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "pro" => "Pro".to_string(),
        "prolite" => "Pro Lite".to_string(),
        "plus" => "Plus".to_string(),
        "go" => "Go".to_string(),
        "team" => "Team".to_string(),
        "business" => "Business".to_string(),
        "enterprise" => "Enterprise".to_string(),
        "edu" => "Edu".to_string(),
        "free" => "Free".to_string(),
        _ => {
            let mut chars = trimmed.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub fn render_notification_card<T: 'static>(
    cx: &mut Context<T>,
    on_test_notification: fn(&mut T, &mut Window, &mut Context<T>),
) -> impl IntoElement + use<T> {
    use crate::notifications::permission::{self, Permission, Status};

    const NOTIFICATIONS_SETTINGS_URL: &str =
        "x-apple.systempreferences:com.apple.preference.notifications";

    let status = cx
        .try_global::<Permission>()
        .map(|p| p.status)
        .unwrap_or_default();
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();

    let (badge_dot, badge_bg, badge_fg, badge_border, badge_label, description) = match status {
        Status::Checking => (
            theme.muted_foreground,
            theme.muted,
            theme.muted_foreground,
            theme.border,
            "检测中",
            "正在读取 macOS 通知权限状态…",
        ),
        Status::Requesting => (
            theme.warning,
            theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.warning,
            theme.warning.opacity(0.30),
            "等待授权",
            "请在系统弹窗中确认是否允许 Tuka 发送通知。",
        ),
        Status::NotDetermined => (
            theme.warning,
            theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.warning,
            theme.warning.opacity(0.30),
            "未授权",
            "尚未向系统请求通知权限，授权后可在后台或托盘驻留时收到提醒。",
        ),
        Status::Allowed => (
            theme.success,
            theme.success.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.success,
            theme.success.opacity(0.30),
            "已授权",
            "已开启系统通知；若未看到横幅，请检查系统通知样式或专注模式。",
        ),
        Status::Denied => (
            theme.warning,
            theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.warning,
            theme.warning.opacity(0.30),
            "已拒绝",
            "系统已拒绝通知权限，请在「系统设置 → 通知 → Tuka」中开启（无需重启）。",
        ),
        Status::Failed => (
            theme.danger,
            theme.danger.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.danger,
            theme.danger.opacity(0.30),
            "检测失败",
            "未能读取通知权限状态，可重试检测或前往系统设置查看。",
        ),
        Status::Unbundled => (
            theme.muted_foreground,
            theme.muted,
            theme.muted_foreground,
            theme.border,
            "未打包",
            "当前为未打包开发环境，请从 Tuka.app 启动以启用系统通知。",
        ),
    };

    let status_badge = h_flex()
        .id("macos-notification-status")
        .accessibility_id("tuka.settings.notifications.status")
        .role(Role::Status)
        .flex_shrink_0()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_0p5()
        .rounded_full()
        .bg(badge_bg)
        .border_1()
        .border_color(badge_border)
        .text_xs()
        .font_medium()
        .text_color(badge_fg)
        .child(div().size(px(6.)).rounded_full().bg(badge_dot))
        .child(badge_label)
        .into_any_element();

    let leading_icon = h_flex()
        .size(px(28.))
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .bg(theme.primary.opacity(if is_dark { 0.18 } else { 0.10 }))
        .child(Icon::new(IconName::Bell).small().text_color(theme.primary))
        .into_any_element();

    let open_settings_btn = |primary: bool| {
        let btn = Button::new("macos-notification-open-settings")
            .accessibility_id("tuka.settings.notifications.open-settings")
            .accessibility_label("打开系统通知设置")
            .small()
            .icon(Icon::new(IconName::ExternalLink).xsmall())
            .label("打开设置")
            .on_click(|_, _, cx| cx.open_url(NOTIFICATIONS_SETTINGS_URL));
        if primary {
            btn.primary()
        } else {
            btn.secondary()
        }
    };

    let mut actions = h_flex().flex_shrink_0().items_center().gap_2();
    match status {
        Status::NotDetermined => {
            actions = actions.child(
                Button::new("macos-notification-request")
                    .accessibility_id("tuka.settings.notifications.request")
                    .accessibility_label("请求系统通知授权")
                    .small()
                    .primary()
                    .label("请求授权")
                    .on_click(|_, _, cx| permission::request(cx)),
            );
        }
        Status::Allowed => {
            actions = actions
                .child(
                    Button::new("macos-notification-test")
                        .accessibility_id("tuka.settings.notifications.test")
                        .accessibility_label("发送测试通知")
                        .small()
                        .secondary()
                        .label("发送测试通知")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_test_notification(this, window, cx);
                        })),
                )
                .child(open_settings_btn(false));
        }
        Status::Denied => {
            actions = actions.child(open_settings_btn(true)).child(
                Button::new("macos-notification-refresh")
                    .accessibility_id("tuka.settings.notifications.refresh")
                    .accessibility_label("重新检测通知权限")
                    .small()
                    .secondary()
                    .label("重新检测")
                    .on_click(|_, _, cx| permission::refresh(cx)),
            );
        }
        Status::Failed => {
            actions = actions
                .child(
                    Button::new("macos-notification-refresh")
                        .accessibility_id("tuka.settings.notifications.refresh")
                        .accessibility_label("重新检测通知权限")
                        .small()
                        .primary()
                        .label("重新检测")
                        .on_click(|_, _, cx| permission::refresh(cx)),
                )
                .child(open_settings_btn(false));
        }
        Status::Checking => {
            actions = actions.child(
                Button::new("macos-notification-checking")
                    .small()
                    .secondary()
                    .disabled(true)
                    .label("检测中…"),
            );
        }
        Status::Requesting => {
            actions = actions.child(
                Button::new("macos-notification-requesting")
                    .small()
                    .secondary()
                    .disabled(true)
                    .label("等待确认…"),
            );
        }
        Status::Unbundled => {}
    }

    render_section_card_with_header(
        "workspace.notifications",
        "系统通知",
        "对话完成、失败或需要你回复时通过 macOS 通知中心提醒。",
        Some(leading_icon),
        Some(status_badge),
        cx,
    )
    .child(
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(description),
            )
            .when(status != Status::Unbundled, |row| row.child(actions)),
    )
}

pub struct PermissionActions<T: 'static> {
    pub on_open_settings:
        fn(&mut T, crate::macos_permissions::PermissionPane, &mut Window, &mut Context<T>),
    pub on_refresh: fn(&mut T, &mut Context<T>),
    pub on_reset: fn(&mut T, &mut Context<T>),
    pub on_relaunch: fn(&mut T, &mut Window, &mut Context<T>),
}

pub fn render_macos_permissions_content<T: 'static>(
    id_prefix: &'static str,
    status: &crate::macos_permissions::MacOsPermissionStatus,
    highlight_restart: bool,
    PermissionActions {
        on_open_settings,
        on_refresh,
        on_reset,
        on_relaunch,
    }: PermissionActions<T>,
    cx: &Context<T>,
) -> impl IntoElement + use<T> {
    use crate::macos_permissions::PermissionPane;

    let theme = cx.theme();
    let mut content = v_flex().gap_1();
    for (pane, key, granted, title) in [
        (
            PermissionPane::Accessibility,
            "accessibility",
            status.accessibility,
            "辅助功能",
        ),
        (
            PermissionPane::ScreenRecording,
            "screen-recording",
            status.screen_recording,
            "屏幕录制",
        ),
    ] {
        let color = if granted {
            theme.success
        } else {
            theme.warning
        };
        content = content.child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .py_1p5()
                .border_b_1()
                .border_color(theme.border.opacity(0.6))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(div().text_sm().font_medium().child(title))
                        .child(
                            div()
                                .id(SharedString::from(format!("{id_prefix}-{key}")))
                                .role(Role::Status)
                                .rounded_full()
                                .px_2()
                                .py_0p5()
                                .text_xs()
                                .bg(color.opacity(0.12))
                                .text_color(color)
                                .child(if granted { "已授权" } else { "未授权" }),
                        ),
                )
                .child(
                    Button::new(SharedString::from(format!("{id_prefix}-{key}-settings")))
                        .small()
                        .when(granted, |button| button.secondary())
                        .when(!granted, |button| button.primary())
                        .label("打开设置")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_open_settings(this, pane, window, cx);
                        })),
                ),
        );
    }

    content.child(
        h_flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .pt_2()
            .child(
                Button::new(SharedString::from(format!("{id_prefix}-macos-permissions-refresh")))
                    .small()
                    .secondary()
                    .label("重新检测")
                    .on_click(cx.listener(move |this, _, _, cx| on_refresh(this, cx))),
            )
            .child(
                Button::new(SharedString::from(format!(
                    "{id_prefix}-macos-permissions-reset"
                )))
                .small()
                .secondary()
                .label("撤销授权")
                .on_click(cx.listener(move |this, _, _, cx| on_reset(this, cx))),
            )
            .child(
                Button::new(SharedString::from(format!("{id_prefix}-macos-permissions-relaunch")))
                    .small()
                    .label("重启 Tuka 生效")
                    .when(highlight_restart, |button| button.primary())
                    .on_click(cx.listener(move |this, _, window, cx| on_relaunch(this, window, cx))),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        CodexUsage, DEEPSEEK_WEB_SEARCH_MODE_HOSTED, DEEPSEEK_WEB_SEARCH_MODE_NATIVE,
        DEFAULT_OFFICIAL_RELAY_URL, OpenCodeUsage, SettingsTab, UsageLevel, UsageRefresh,
        accept_remote_sensitive_response, build_relay_official_switch_payload,
        build_relay_v2_upgrade_payload, build_remote_access_payload, effective_saved_remote_urls,
        format_openai_plan_label, format_relay_env_kv, format_wrapped_mono_display,
        is_custom_relay_url, is_legacy_v1_tunnel, mask_remote_secret,
        move_deepseek_web_search_priority, normalize_deepseek_web_search_mode,
        normalize_deepseek_web_search_priority, resolve_remote_pairing_targets,
        tunnel_secret_sync_hint, usage_level,
    };
    use crate::api::client::OpenCodeUsageSnapshot;
    use crate::api::types::{
        CodexUsageSnapshot, CodexUsageWindow, OpenAiOAuthAccount, PublicSettings,
        RemoteTokenReveal, TunnelSettingsView,
    };
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    fn opencode_snapshot(percentages: [u8; 3]) -> OpenCodeUsageSnapshot {
        OpenCodeUsageSnapshot {
            percentages,
            resets_at: [None; 3],
        }
    }

    #[test]
    fn opencode_usage_throttles_reopens_and_deduplicates_manual_refresh() {
        let mut usage = OpenCodeUsage::default();
        let start = Instant::now();
        let after = |secs| start + Duration::from_secs(secs);
        assert!(usage.begin(UsageRefresh::PageOpen, start, 1));
        assert!(!usage.begin(UsageRefresh::Manual, start, 2));
        assert!(usage.finish(1, Ok(opencode_snapshot([7, 8, 9]))));
        assert!(!usage.begin(UsageRefresh::PageOpen, after(29), 2));
        assert!(usage.begin(UsageRefresh::PageOpen, after(30), 2));
        assert!(usage.finish(2, Ok(opencode_snapshot([10, 11, 12]))));
        assert!(usage.begin(UsageRefresh::Manual, after(31), 3));
        assert!(usage.finish(3, Err("网络异常".into())));
        let stale = usage.meters_at(0).unwrap();
        assert_eq!(stale.map(|m| m.percent), [10, 11, 12]);
        assert_eq!(usage.error.as_deref(), Some("网络异常"));
        assert!(!usage.begin(UsageRefresh::Automatic, after(330), 4));
        assert!(usage.begin(UsageRefresh::Automatic, after(331), 4));
        assert!(usage.finish(4, Ok(opencode_snapshot([13, 14, 15]))));
        let fresh = usage.meters_at(0).unwrap();
        assert_eq!(fresh.map(|m| m.percent), [13, 14, 15]);
        assert_eq!(usage.error, None);
    }

    #[test]
    fn opencode_usage_ignores_old_key_response_after_reset() {
        let mut usage = OpenCodeUsage::default();
        let now = Instant::now();
        assert!(usage.begin(UsageRefresh::Automatic, now, 1));
        usage = OpenCodeUsage::default();
        assert!(usage.begin(UsageRefresh::Automatic, now, 2));
        assert!(!usage.finish(1, Ok(opencode_snapshot([90, 80, 70]))));
        assert_eq!(usage.meters_at(0), None);
        assert_eq!(usage.error, None);
        assert!(usage.finish(2, Err("查询失败".into())));
        assert_eq!(usage.meters_at(0), None);
        assert_eq!(usage.error.as_deref(), Some("查询失败"));
    }

    #[test]
    fn opencode_usage_formats_meters_reset_times_and_severity() {
        let now = 1_800_000_000;
        let mut usage = OpenCodeUsage::default();
        assert!(usage.begin(UsageRefresh::Manual, Instant::now(), 1));
        assert!(usage.finish(
            1,
            Ok(OpenCodeUsageSnapshot {
                percentages: [10, 75, 95],
                resets_at: [
                    Some(now + 75 * 60),
                    Some(now + 2 * 86_400 + 3 * 3600),
                    None,
                ],
            }),
        ));
        let meters = usage.meters_at(now).unwrap();
        assert_eq!(meters[0].title, "5 小时");
        assert_eq!(meters[0].percent, 10);
        assert_eq!(meters[0].reset_text.as_deref(), Some("1 小时 15 分后重置"));
        assert_eq!(meters[1].title, "本周");
        assert_eq!(meters[1].percent, 75);
        assert_eq!(meters[1].reset_text.as_deref(), Some("2 天 3 小时后重置"));
        assert_eq!(meters[2].title, "本月");
        assert_eq!(meters[2].percent, 95);
        assert_eq!(meters[2].reset_text, None);
        assert_eq!(
            super::format_reset_countdown(now + 30, now),
            "即将重置"
        );
        assert_eq!(
            super::format_reset_countdown(now + 45 * 60, now),
            "45 分钟后重置"
        );
        assert_eq!(
            super::format_reset_countdown(now + 2 * 3600, now),
            "2 小时后重置"
        );
        assert_eq!(
            super::format_reset_countdown(now + 30 * 86_400, now),
            "30 天后重置"
        );
        assert_eq!(usage_level(0), UsageLevel::Normal);
        assert_eq!(usage_level(69), UsageLevel::Normal);
        assert_eq!(usage_level(70), UsageLevel::Warning);
        assert_eq!(usage_level(89), UsageLevel::Warning);
        assert_eq!(usage_level(90), UsageLevel::Danger);
        assert_eq!(usage_level(100), UsageLevel::Danger);
    }

    #[test]
    fn settings_tabs_have_unique_a11y_keys_and_labels() {
        let tabs = SettingsTab::all();
        let keys: HashSet<&str> = tabs.iter().map(|t| t.key()).collect();
        let labels: HashSet<&str> = tabs.iter().map(|t| t.label()).collect();
        assert_eq!(keys.len(), tabs.len());
        assert_eq!(labels.len(), tabs.len());
        assert!(keys.iter().all(|k| !k.is_empty()));
        assert!(labels.iter().all(|l| !l.is_empty()));
        assert!(tabs.contains(&SettingsTab::Browser));
        assert!(tabs.contains(&SettingsTab::Channels));
    }

    #[test]
    fn format_openai_plan_label_normalizes_known_tiers() {
        assert_eq!(format_openai_plan_label("pro"), "Pro");
        assert_eq!(format_openai_plan_label("prolite"), "Pro Lite");
        assert_eq!(format_openai_plan_label("plus"), "Plus");
        assert_eq!(format_openai_plan_label("go"), "Go");
        assert_eq!(format_openai_plan_label("business"), "Business");
        assert_eq!(format_openai_plan_label("custom"), "Custom");
        assert_eq!(format_openai_plan_label("  "), "");
    }

    #[test]
    fn codex_usage_matches_account_and_orders_5h_before_7d() {
        let mut usage = CodexUsage::default();
        let now = Instant::now();
        assert!(usage.begin(UsageRefresh::Manual, now, 1));
        assert!(usage.finish(
            1,
            Ok(CodexUsageSnapshot {
                available: true,
                source: "codex_auth_json".into(),
                email: "user@example.com".into(),
                name: "Demo".into(),
                plan_type: "plus".into(),
                allowed: true,
                windows: vec![
                    CodexUsageWindow {
                        id: "primary".into(),
                        used_percent: 25,
                        limit_window_seconds: 604_800,
                        reset_at: "2026-12-22T00:00:00Z".into(),
                    },
                    CodexUsageWindow {
                        id: "secondary".into(),
                        used_percent: 72,
                        limit_window_seconds: 18_000,
                        reset_at: "2026-12-16T05:30:00Z".into(),
                    },
                ],
                ..Default::default()
            })
        ));

        let accounts = vec![
            OpenAiOAuthAccount {
                id: "acct-1".into(),
                active: false,
                email: "other@example.com".into(),
                ..Default::default()
            },
            OpenAiOAuthAccount {
                id: "acct-2".into(),
                active: true,
                email: "User@Example.com".into(),
                ..Default::default()
            },
        ];
        assert_eq!(
            usage.matched_account_id(&accounts).as_deref(),
            Some("acct-2")
        );

        let now_unix = crate::ui::sidebar_model::parse_rfc3339_unix_secs("2026-12-16T03:00:00Z")
            .unwrap()
            .0;
        let meters = usage.meters_at(now_unix);
        assert_eq!(meters.len(), 2);
        assert_eq!(meters[0].title, "5 小时");
        assert_eq!(meters[0].percent, 72);
        assert_eq!(
            meters[0].reset_text.as_deref(),
            Some("2 小时 30 分后重置")
        );
        assert_eq!(meters[1].title, "7 天");
        assert_eq!(meters[1].percent, 25);
        assert_eq!(
            meters[1].reset_text.as_deref(),
            Some("5 天 21 小时后重置")
        );
    }

    #[test]
    fn deepseek_web_search_mode_and_priority_normalize_and_reorder() {
        assert_eq!(
            normalize_deepseek_web_search_mode(""),
            DEEPSEEK_WEB_SEARCH_MODE_NATIVE
        );
        assert_eq!(
            normalize_deepseek_web_search_mode("HOSTED_MODEL"),
            DEEPSEEK_WEB_SEARCH_MODE_HOSTED
        );
        assert_eq!(
            normalize_deepseek_web_search_mode("DEEPSEEK_NATIVE"),
            DEEPSEEK_WEB_SEARCH_MODE_NATIVE
        );
        assert_eq!(
            normalize_deepseek_web_search_priority(&[]),
            vec!["grok", "openai", "gemini"]
        );
        assert_eq!(
            normalize_deepseek_web_search_priority(&[
                "Gemini".into(),
                "invalid".into(),
                "gemini".into(),
            ]),
            vec!["gemini", "grok", "openai"]
        );
        let initial: Vec<String> = vec!["grok".into(), "openai".into(), "gemini".into()];
        assert_eq!(
            move_deepseek_web_search_priority(&initial, 2, -1),
            vec!["grok", "gemini", "openai"]
        );
        assert_eq!(
            move_deepseek_web_search_priority(&initial, 0, -1),
            vec!["grok", "openai", "gemini"]
        );
        assert_eq!(
            move_deepseek_web_search_priority(&initial, 0, 1),
            vec!["openai", "grok", "gemini"]
        );
    }

    #[test]
    fn tunnel_secret_hint_shows_configured_relay_or_generic_fallback() {
        for url in ["https://home.example.com", "wss://relay.example.com:8443"] {
            assert!(tunnel_secret_sync_hint(url).contains(url));
        }
        assert!(tunnel_secret_sync_hint("  ").contains("Relay 服务端"));
    }

    #[test]
    fn remote_payload_keeps_switches_independent_and_omits_empty_secret() {
        let origins = vec!["https://web.example.com".to_string()];
        let tunnel_only = build_remote_access_payload(
            false,
            " 127.0.0.1:18789 ",
            " https://home.example.com ",
            &origins,
            true,
            false,
            " wss://relay.example.com:8443 ",
            " home-pc ",
            "   ",
        );
        let remote = tunnel_only["remoteAccess"].as_object().unwrap();
        assert_eq!(remote["enabled"], serde_json::json!(false));
        assert_eq!(remote["addr"], serde_json::json!("127.0.0.1:18789"));
        assert_eq!(
            remote["publicBaseUrl"],
            serde_json::json!("https://home.example.com")
        );
        let tunnel = remote["tunnel"].as_object().unwrap();
        assert_eq!(tunnel["enabled"], serde_json::json!(true));
        assert_eq!(
            tunnel["relayUrl"],
            serde_json::json!("wss://relay.example.com:8443")
        );
        assert_eq!(tunnel["instanceId"], serde_json::json!("home-pc"));
        assert_eq!(tunnel["publicBaseUrl"], serde_json::json!(""));
        assert!(!tunnel.contains_key("secret"));
        assert!(!tunnel.contains_key("e2ee"));

        // Clearing instanceId in V1 mode must NOT implicitly trigger e2ee upgrade.
        let v1_empty_id = build_remote_access_payload(
            false,
            "127.0.0.1:18789",
            "",
            &origins,
            true,
            false,
            "https://relay.example.com",
            "   ",
            "   ",
        );
        let tunnel_v1_empty = v1_empty_id["remoteAccess"]["tunnel"].as_object().unwrap();
        assert!(!tunnel_v1_empty.contains_key("e2ee"));
        assert_eq!(tunnel_v1_empty["instanceId"], serde_json::json!(""));

        let imported = build_remote_access_payload(
            true,
            "0.0.0.0:18789",
            "http://192.168.1.10:18789",
            &origins,
            false,
            false,
            "wss://relay.example.com:8443",
            "home-pc",
            "  abcd  ",
        );
        let tunnel2 = imported["remoteAccess"]["tunnel"].as_object().unwrap();
        assert_eq!(tunnel2["enabled"], serde_json::json!(false));
        assert_eq!(tunnel2["publicBaseUrl"], serde_json::json!(""));
        assert_eq!(tunnel2["secret"], serde_json::json!("abcd"));
        assert_eq!(imported["remoteAccess"]["enabled"], serde_json::json!(true));

        let v2_payload = build_remote_access_payload(
            false,
            "127.0.0.1:18789",
            "",
            &origins,
            true,
            true,
            "https://relay.example.com",
            "ignored-id",
            "ignored-secret",
        );
        let tunnel_v2 = v2_payload["remoteAccess"]["tunnel"].as_object().unwrap();
        assert_eq!(tunnel_v2["e2ee"], serde_json::json!(true));
        assert_eq!(tunnel_v2["instanceId"], serde_json::json!(""));
        assert!(!tunnel_v2.contains_key("secret"));
    }

    #[test]
    fn relay_v2_upgrade_helpers_and_classification() {
        assert!(!is_legacy_v1_tunnel(&TunnelSettingsView::default()));
        assert!(is_legacy_v1_tunnel(&TunnelSettingsView {
            instance_id: "home-pc".into(),
            ..Default::default()
        }));
        assert!(is_legacy_v1_tunnel(&TunnelSettingsView {
            has_secret: true,
            ..Default::default()
        }));
        assert!(!is_legacy_v1_tunnel(&TunnelSettingsView {
            e2ee: true,
            instance_id: "a".repeat(64),
            ..Default::default()
        }));

        assert!(!is_custom_relay_url(""));
        assert!(!is_custom_relay_url("   "));
        assert!(!is_custom_relay_url(DEFAULT_OFFICIAL_RELAY_URL));
        assert!(!is_custom_relay_url("HTTPS://RELAY.ARLOOR.COM:443/"));
        assert!(!is_custom_relay_url("wss://relay.arloor.com"));
        assert!(is_custom_relay_url("https://relay.example.com"));
        assert!(is_custom_relay_url("https://relay.arloor.com:8443"));

        let upgrade = build_relay_v2_upgrade_payload(" https://relay.example.com ");
        let ra = upgrade["remoteAccess"].as_object().unwrap();
        assert_eq!(ra.len(), 1);
        assert_eq!(ra["tunnel"]["e2ee"], serde_json::json!(true));
        assert_eq!(ra["tunnel"]["enabled"], serde_json::json!(true));
        assert_eq!(
            ra["tunnel"]["relayUrl"],
            serde_json::json!("https://relay.example.com")
        );

        let switch_official = build_relay_official_switch_payload(true);
        let ra2 = switch_official["remoteAccess"].as_object().unwrap();
        assert_eq!(ra2.len(), 1);
        assert_eq!(ra2["tunnel"]["e2ee"], serde_json::json!(true));
        assert_eq!(ra2["tunnel"]["enabled"], serde_json::json!(true));
        assert_eq!(ra2["tunnel"]["relayUrl"], serde_json::json!(""));
    }

    #[test]
    fn effective_saved_remote_urls_separates_legacy_relay_url() {
        let mut legacy = PublicSettings::default();
        legacy.remote_access.enabled = false;
        legacy.remote_access.public_base_url = "https://relay.example.com/i/home-pc".into();
        legacy.remote_access.tunnel.relay_url = "https://relay.example.com".into();
        legacy.remote_access.tunnel.instance_id = "home-pc".into();
        let (tunnel_url, lan_url) = effective_saved_remote_urls(&legacy);
        assert_eq!(tunnel_url, "https://relay.example.com/i/home-pc");
        assert_eq!(lan_url, "");

        let mut split = PublicSettings::default();
        split.remote_access.enabled = true;
        split.remote_access.public_base_url = "http://192.168.1.10:18789".into();
        split.remote_access.tunnel.relay_url = "https://relay.example.com".into();
        split.remote_access.tunnel.public_base_url = "https://relay.example.com/i/home-pc".into();
        let (tunnel_url2, lan_url2) = effective_saved_remote_urls(&split);
        assert_eq!(tunnel_url2, "https://relay.example.com/i/home-pc");
        assert_eq!(lan_url2, "http://192.168.1.10:18789");
    }

    #[test]
    fn resolve_remote_pairing_targets_returns_independent_urls_and_env_entry() {
        let settings = PublicSettings::default();
        let reveal = RemoteTokenReveal {
            token: "shared-token".into(),
            relay_base_url: "https://relay.example.com/i/mac".into(),
            relay_connect_url: "tuka://connect?v=1&url=https%3A%2F%2Frelay.example.com%2Fi%2Fmac&token=shared-token".into(),
            lan_base_url: "http://192.168.1.20:18789".into(),
            lan_connect_url: "tuka://connect?v=1&url=http%3A%2F%2F192.168.1.20%3A18789&token=shared-token".into(),
            ..Default::default()
        };
        let ((r_base, r_uri), (l_base, l_uri)) =
            resolve_remote_pairing_targets(&reveal, &settings);
        assert_eq!(r_base, "https://relay.example.com/i/mac");
        assert!(r_uri.contains("shared-token"));
        assert_eq!(l_base, "http://192.168.1.20:18789");
        assert!(l_uri.contains("shared-token"));
        assert_ne!(r_uri, l_uri);
        assert_eq!(
            format_relay_env_kv(" mac-pro ", " abcd "),
            "TUKA_RELAY_INSTANCES=mac-pro=abcd"
        );
        assert_eq!(
            format_relay_env_kv("  ", " abcd "),
            "TUKA_RELAY_INSTANCES=home-pc=abcd"
        );
        assert_eq!(format_wrapped_mono_display("abcdef", 4), "abcd\nef");
        assert_eq!(format_wrapped_mono_display("abcd", 4), "abcd");
    }


    #[test]
    fn sensitive_responses_require_current_generation_sequence_and_page() {
        assert!(accept_remote_sensitive_response(3, 3, 7, 7, true));
        assert!(!accept_remote_sensitive_response(3, 2, 7, 7, true));
        assert!(!accept_remote_sensitive_response(3, 3, 6, 7, true));
        assert!(!accept_remote_sensitive_response(3, 3, 7, 7, false));
        assert_eq!(mask_remote_secret("0123456789abcdef"), "012••••cdef");
        assert_eq!(mask_remote_secret("short"), "••••••");
        assert_eq!(mask_remote_secret("  "), "");
    }

}
