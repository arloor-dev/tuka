use super::*;
use crate::{
    target_secrets,
    targets::{
        self, BackgroundPolicy, COLD_RELAY_PROBE_TIMEOUT, DEFAULT_PROBE_TIMEOUT, Profile, TargetHealth,
        TargetHealthStatus, Transport, local_health_key,
    },
    window_host,
};
use anyhow::{Result, ensure};
use gpui::{BorrowAppContext, Hsla};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NoticeTone {
    Info,
    Success,
    Warning,
    Danger,
}

fn visible_remote_profiles<'a>(
    profiles: &'a [Profile],
    current_remote_id: Option<&str>,
) -> Vec<&'a Profile> {
    profiles
        .iter()
        .filter(|p| current_remote_id != Some(p.id.as_str()))
        .collect()
}

#[derive(Default)]
pub(super) struct Instances {
    pub visible: bool,
    profiles: Vec<Profile>,
    form: Option<Form>,
    notice: Option<(NoticeTone, String)>,
    task: Option<tokio::task::AbortHandle>,
    probe_epoch: u64,
    probe_tasks: HashMap<String, (u64, tokio::task::AbortHandle)>,
    health: HashMap<String, TargetHealth>,
    pub restart: bool,
    pub restarting: bool,
    pub refresh: bool,
    pub reload: bool,
    pub callback_pending: bool,
    pub awaiting_receipt: HashSet<u64>,
}

impl Instances {
    fn health_for(&self, id: &str, target_key: &str) -> Option<&TargetHealth> {
        self.health
            .get(id)
            .filter(|entry| entry.target_key == target_key)
    }

    fn is_probing(&self) -> bool {
        !self.probe_tasks.is_empty()
    }

    fn cancel_probes(&mut self) {
        self.probe_epoch = self.probe_epoch.wrapping_add(1);
        for (_, (_, handle)) in self.probe_tasks.drain() {
            handle.abort();
        }
        self.health
            .retain(|_, entry| entry.status != TargetHealthStatus::Checking);
    }
}

impl Drop for Instances {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort()
        }
        for (_, (_, handle)) in self.probe_tasks.drain() {
            handle.abort();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormMode {
    Pair,
    Direct,
    Ssh,
}

#[derive(Clone)]
struct ParsedPair {
    raw: String,
    base_url: String,
    relay_host: String,
    fingerprint: String,
    token: String,
}

#[derive(Clone, Copy, PartialEq)]
enum InvalidField {
    Name,
    Endpoint,
    Port,
    Service,
    Token,
    Pair,
    General,
}

struct Form {
    invalid: Option<(InvalidField, &'static str)>,
    mode: FormMode,
    parsed_pair: Option<ParsedPair>,
    pair_error: Option<String>,
    auto_filled_name: Option<String>,
    _changes: Vec<Subscription>,
    original: Option<Profile>,
    background: BackgroundPolicy,
    plain: bool,
    save_token: bool,
    name: Entity<InputState>,
    address: Entity<InputState>,
    ssh_host: Entity<InputState>,
    port: Entity<InputState>,
    service: Entity<InputState>,
    token: Entity<InputState>,
    pair: Entity<InputState>,
}

impl Form {
    fn is_relay_edit(&self) -> bool {
        self.original
            .as_ref()
            .is_some_and(|p| p.transport.is_relay())
    }

    fn original_relay_info(&self) -> Option<(String, String)> {
        let Transport::Direct(url) = &self.original.as_ref()?.transport else {
            return None;
        };
        crate::relay_transport::endpoint_info(url)
    }

    fn needs_plain_http_warning(&self, cx: &App) -> bool {
        if self.mode != FormMode::Direct {
            return false;
        }
        let raw = self.address.read(cx).value();
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        lower.starts_with("http://") && !crate::http::is_loopback_uri(trimmed)
    }

    fn field_error(&self, field: InvalidField, cx: &App) -> Option<impl IntoElement> {
        let (_, message) = self.invalid.filter(|(f, _)| *f == field)?;
        Some(
            crate::ui::a11y::a11y_alert("instance-validation", message)
                .text_xs()
                .text_color(cx.theme().danger),
        )
    }
    fn revalidate(&mut self, cx: &App) {
        if let Some((field, _)) = self.invalid {
            self.invalid = self.profile(cx).err().filter(|(f, _)| *f == field);
        }
    }
    fn profile(&self, cx: &App) -> Result<(Profile, String), (InvalidField, &'static str)> {
        let get = |e: &Entity<InputState>| e.read(cx).value().trim().to_owned();
        let name = get(&self.name);
        if name.is_empty() || name.chars().count() > 50 {
            return Err((InvalidField::Name, "请填写实例名称（1–50 字）"));
        };

        if self.mode == FormMode::Pair {
            if let Some(old) = &self.original {
                let mut p = old.clone();
                p.name = name;
                p.background = self.background;
                if let Some(parsed) = &self.parsed_pair {
                    p.transport = Transport::Direct(parsed.base_url.clone());
                    return Ok((p, parsed.token.clone()));
                }
                return Ok((p, String::new()));
            }
            let parsed = self
                .parsed_pair
                .as_ref()
                .ok_or((InvalidField::Pair, "请先粘贴有效的公网中继配对链接"))?;
            let p = Profile {
                id: targets::id(),
                name,
                transport: Transport::Direct(parsed.base_url.clone()),
                background: self.background,
                expected: String::new(),
            };
            return Ok((p, parsed.token.clone()));
        }

        let token = get(&self.token);
        let transport = if self.mode == FormMode::Ssh {
            let host = get(&self.ssh_host);
            if host.is_empty() {
                return Err((InvalidField::Endpoint, "请填写 SSH 主机"));
            };
            let port = get(&self.port);
            Transport::Ssh {
                host,
                port: if port.is_empty() {
                    None
                } else {
                    Some(
                        port.parse::<u16>()
                            .ok()
                            .filter(|p| *p != 0)
                            .ok_or((InvalidField::Port, "SSH 端口必须为 1–65535 的整数"))?,
                    )
                },
                service: get(&self.service)
                    .parse::<u16>()
                    .ok()
                    .filter(|p| *p != 0)
                    .ok_or((InvalidField::Service, "远端服务端口必须为 1–65535 的整数"))?,
            }
        } else {
            let address = get(&self.address);
            let url = targets::normalize(&address).map_err(|_| {
                (
                    InvalidField::Endpoint,
                    "请填写有效的 HTTP 或 HTTPS 实例地址",
                )
            })?;
            if crate::relay_transport::pin(&url).is_ok() {
                return Err((
                    InvalidField::Endpoint,
                    "公网中继地址需通过配对链接添加，请切换到「配对连接」标签页",
                ));
            };
            if !(self.plain || url.starts_with("https://") || crate::http::is_loopback_uri(&url)) {
                return Err((
                    InvalidField::Endpoint,
                    "非回环 HTTP 会明文发送 Token 和配置，请先勾选下方风险确认，或改用 HTTPS / SSH",
                ));
            };
            Transport::Direct(url)
        };
        let mut p = Profile {
            id: targets::id(),
            name,
            transport,
            background: self.background,
            expected: String::new(),
        };
        if let Some(old) = &self.original {
            if old.expected.is_empty() && old.transport != p.transport {
                return Err((
                    InvalidField::General,
                    "旧实例无法校验身份，更换地址请添加为新实例",
                ));
            };
            p.id = old.id.clone();
            p.expected = old.expected.clone();
            if old.transport != p.transport && token.is_empty() {
                return Err((
                    InvalidField::Token,
                    "更改连接地址或端口后必须重新输入 Token",
                ));
            }
        } else {
            if token.is_empty() {
                return Err((InvalidField::Token, "请填写实例 Token"));
            }
        };
        Ok((p, token))
    }
}

fn format_platform(platform: &str) -> &str {
    match platform {
        "darwin" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other if !other.is_empty() => other,
        _ => "未知系统",
    }
}

fn format_mode(mode: &str) -> &str {
    match mode {
        "headless" => "无头服务",
        "desktop" => "桌面托管",
        other if !other.is_empty() => other,
        _ => "未知模式",
    }
}

fn format_version(version: &str) -> String {
    let v = version.trim();
    if v.is_empty() {
        String::new()
    } else if v.starts_with('v') || v.starts_with('V') {
        v.to_string()
    } else {
        format!("v{v}")
    }
}

fn format_transport_address(transport: &Transport) -> String {
    match transport {
        Transport::Direct(url) => {
            crate::relay_transport::format_endpoint_summary(url).unwrap_or_else(|| url.clone())
        }
        Transport::Ssh {
            host,
            port,
            service,
        } => match port {
            Some(p) => format!("{host}:{p} → :{service}"),
            None => format!("{host} → :{service}"),
        },
    }
}

fn format_fingerprint_two_lines(fingerprint: &str) -> String {
    if fingerprint.len() == 64 {
        format!("{}\n{}", &fingerprint[..32], &fingerprint[32..])
    } else {
        fingerprint.to_owned()
    }
}

fn transport_badge_label(transport: &Transport) -> &'static str {
    match transport {
        Transport::Ssh { .. } => "SSH",
        t if t.is_relay() => "端到端加密",
        Transport::Direct(_) => "直连",
    }
}

fn transport_icon(transport: &Transport) -> IconName {
    match transport {
        Transport::Ssh { .. } => IconName::Terminal,
        t if t.is_relay() => IconName::Shield,
        Transport::Direct(_) => IconName::Globe,
    }
}

fn format_health_badge_label(
    health: Option<&TargetHealth>,
    is_ssh: bool,
) -> String {
    match health.map(|h| h.status) {
        Some(TargetHealthStatus::Checking) => "检测中…".into(),
        Some(TargetHealthStatus::Online) => match health.and_then(|h| h.latency_ms) {
            Some(ms) => format!("在线 · {ms}ms"),
            None => "在线".into(),
        },
        Some(TargetHealthStatus::Offline) => "离线".into(),
        Some(TargetHealthStatus::AuthError) => "鉴权失败".into(),
        Some(TargetHealthStatus::NeedsAuth) => "需凭据".into(),
        Some(TargetHealthStatus::Disconnected) => "未连接".into(),
        None if is_ssh => "未连接".into(),
        None => "未检测".into(),
    }
}

fn format_health_tooltip(health: Option<&TargetHealth>, is_ssh: bool) -> String {
    match health {
        Some(h) => match h.status {
            TargetHealthStatus::Checking => "正在检测连接状态与延时".into(),
            TargetHealthStatus::Online => match h.latency_ms {
                Some(ms) => format!("连接正常（响应耗时 {ms}ms），点击重新检测"),
                None => "连接正常，点击重新检测".into(),
            },
            TargetHealthStatus::Offline => match h.error.as_deref() {
                Some(err) if !err.is_empty() => format!("{err}\n点击重新检测"),
                _ => "当前无法连接，点击重新检测".into(),
            },
            TargetHealthStatus::AuthError => match h.error.as_deref() {
                Some(err) if !err.is_empty() => format!("{err}\n点击重新检测"),
                _ => "凭据无效或已撤销，点击重新检测".into(),
            },
            TargetHealthStatus::NeedsAuth => match h.error.as_deref() {
                Some(err) if !err.is_empty() => format!("{err}\n点击重新检测"),
                _ => "未保存凭据，请编辑实例填写 Token 或重新配对".into(),
            },
            TargetHealthStatus::Disconnected => {
                "SSH 隧道未建立，点击可临时建连检测状态与延时".into()
            }
        },
        None if is_ssh => "SSH 隧道未建立，点击可临时建连检测状态与延时".into(),
        None => "点击检测连接状态与延时".into(),
    }
}

fn health_badge_colors(
    status: Option<TargetHealthStatus>,
    is_dark: bool,
    theme: &gpui_component::Theme,
) -> (Hsla, Hsla, Hsla, Hsla) {
    // Returns (dot_color, text_color, bg_color, border_color)
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let bg_alpha = if is_dark { 0.14 } else { 0.10 };
    let border_alpha = if is_dark { 0.32 } else { 0.26 };
    match status {
        Some(TargetHealthStatus::Online) => {
            if is_dark {
                let text: Hsla = gpui::rgb(0x4ade80).into();
                let accent: Hsla = gpui::rgb(0x22c55e).into();
                (
                    text,
                    text,
                    accent.opacity(bg_alpha),
                    accent.opacity(border_alpha),
                )
            } else {
                let dot: Hsla = gpui::rgb(0x16a34a).into();
                let text: Hsla = gpui::rgb(0x15803d).into();
                (
                    dot,
                    text,
                    dot.opacity(bg_alpha),
                    dot.opacity(border_alpha),
                )
            }
        }
        Some(TargetHealthStatus::Checking | TargetHealthStatus::NeedsAuth) => (
            theme.warning,
            theme.warning,
            theme.warning.opacity(bg_alpha),
            theme.warning.opacity(border_alpha),
        ),
        Some(TargetHealthStatus::Offline | TargetHealthStatus::AuthError) => (
            theme.danger,
            theme.danger,
            theme.danger.opacity(bg_alpha),
            theme.danger.opacity(border_alpha),
        ),
        Some(TargetHealthStatus::Disconnected) | None => (
            theme.muted_foreground.opacity(0.65),
            theme.muted_foreground,
            theme.secondary,
            card_border,
        ),
    }
}

fn rewrite_form_error(raw: String, is_relay: bool, is_pairing: bool) -> String {
    if is_relay && raw.contains("401") {
        return if is_pairing {
            "401：配对码已过期、已被使用或无效，请在目标端重新生成配对码".into()
        } else {
            "401：设备授权已被目标端撤销，请编辑实例并粘贴新配对码重新配对".into()
        };
    }
    if raw.contains("401") && raw.contains("请编辑实例") {
        return "401：Token 无效或已过期，请核对后重试".into();
    }
    if raw.contains("请编辑实例，重新填写 Token") {
        return "未找到已保存的 Token，请在上方填写实例 Token".into();
    }
    raw
}

fn render_notice_bar(tone: NoticeTone, text: &str, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let (accent, icon) = match tone {
        NoticeTone::Info => (theme.primary, IconName::Info),
        NoticeTone::Success => (theme.success, IconName::CircleCheck),
        NoticeTone::Warning => (theme.warning, IconName::TriangleAlert),
        NoticeTone::Danger => (theme.danger, IconName::CircleAlert),
    };
    h_flex()
        .id("instance-notice-bar")
        .w_full()
        .items_start()
        .gap_2()
        .px_3()
        .py_2()
        .rounded_lg()
        .border_1()
        .border_color(accent.opacity(0.32))
        .bg(accent.opacity(0.08))
        .child(
            div()
                .pt(px(2.))
                .flex_shrink_0()
                .child(Icon::new(icon).xsmall().text_color(accent)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .line_height(gpui::relative(1.45))
                .text_color(theme.foreground)
                .child(text.to_owned()),
        )
}

fn render_field_label(text: &'static str, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .font_medium()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

fn render_checkbox_row<T: 'static>(
    id: &'static str,
    checked: bool,
    label: &'static str,
    hint: Option<&'static str>,
    accent_warning: bool,
    on_toggle: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    cx: &Context<T>,
) -> impl IntoElement {
    let theme = cx.theme();
    let box_bg = if checked {
        if accent_warning {
            theme.warning
        } else {
            theme.primary
        }
    } else {
        theme.background
    };
    let box_border = if checked {
        box_bg
    } else if accent_warning {
        theme.warning.opacity(0.55)
    } else {
        theme.border
    };
    let check_fg = if accent_warning {
        theme.background
    } else {
        theme.primary_foreground
    };

    h_flex()
        .id(id)
        .role(Role::CheckBox)
        .aria_label(label)
        .aria_selected(checked)
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .w_full()
        .items_start()
        .gap_2p5()
        .px_2p5()
        .py_2()
        .rounded_lg()
        .when(accent_warning, |el| {
            el.border_1()
                .border_color(theme.warning.opacity(0.38))
                .bg(theme.warning.opacity(0.08))
        })
        .when(!accent_warning, |el| {
            el.hover(|s| s.bg(theme.secondary.opacity(0.55)))
        })
        .on_click(cx.listener(move |this, _, window, cx| on_toggle(this, window, cx)))
        .child(
            div()
                .mt(px(2.))
                .size(px(16.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .border_color(box_border)
                .bg(box_bg)
                .when(checked, |b| {
                    b.child(Icon::new(IconName::Check).xsmall().text_color(check_fg))
                }),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(theme.foreground)
                        .child(label),
                )
                .when_some(hint, |col, h| {
                    col.child(
                        div()
                            .text_xs()
                            .line_height(gpui::relative(1.4))
                            .text_color(theme.muted_foreground)
                            .child(h),
                    )
                }),
        )
}

impl TukaApp {
    pub(super) fn busy_for_close(&self) -> bool {
        self.settings_saving
            || self.memory_workspace.saving
            || self.uploading_attachments > 0
            || self.instances.restarting
            || !self.instances.awaiting_receipt.is_empty()
            || self
                .right_wb
                .side_chat_tabs
                .values()
                .any(|st| st.rolling_back() || st.uploading_attachments > 0)
    }

    pub fn defer_unsafe_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.busy_for_close() {
            self.set_banner(
                "请等待保存、上传、回滚、重启或消息提交确认完成后再关闭",
                true,
                cx,
            );
            return true;
        }
        self.confirm_discard(
            |_, window, cx| {
                let handle = window.window_handle();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        let view = cx
                            .global::<crate::MainWindowHost>()
                            .windows
                            .slots
                            .iter()
                            .find(|s| s.window.window_id() == window.window_handle().window_id())
                            .map(|s| s.view.clone());
                        if let Some(view) = view {
                            let multi =
                                cx.global::<crate::MainWindowHost>().windows.slots.len() > 1;
                            let hint = view
                                .update(cx, |a, cx| a.save_window_preferences(window, !multi, cx));
                            if crate::finish_hide_to_tray(window, Some(&view), hint, cx) {
                                window.remove_window()
                            }
                        }
                    });
                });
            },
            cx,
        )
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn instance_manager_visible(&self) -> bool {
        self.instances.visible
    }

    pub fn show_instances(&mut self, message: Option<String>, cx: &mut Context<Self>) {
        if let Some(t) = self.instances.task.take() {
            t.abort()
        }
        self.instances.cancel_probes();
        self.instances.visible = true;
        self.instances.notice = message
            .filter(|m| !m.trim().is_empty())
            .map(|m| (NoticeTone::Danger, m));
        self.instances.form = None;
        match targets::read() {
            Ok(v) => self.instances.profiles = v,
            Err(_) => {
                self.instances.notice = Some((NoticeTone::Danger, "无法读取实例配置文件".into()))
            }
        };
        self.probe_all_instances(cx);
    }

    pub fn finish_instance_connection(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        // The user may have dismissed the picker or started editing while dialing.
        if !self.instances.visible || self.instances.form.is_some() {
            return;
        }
        if let Some(message) = error {
            self.instances.notice = Some((NoticeTone::Danger, message));
            cx.notify();
        } else {
            self.close_instances(cx);
        }
    }

    pub(super) fn pending_restart(&mut self, cx: &mut Context<Self>) {
        self.instances.restart = true;
        let msg = if self.api.caps().can("restartEngine") {
            "配置已保存，点击顶栏实例胶囊可重启目标引擎使其生效"
        } else {
            "配置已保存，请在目标机器的服务管理器中重启引擎使其生效"
        };
        self.set_banner(msg, false, cx);
    }

    pub(super) fn close_instances(&mut self, cx: &mut Context<Self>) {
        self.instances.visible = false;
        self.instances.form = None;
        self.instances.notice = None;
        if let Some(t) = self.instances.task.take() {
            t.abort()
        }
        self.instances.cancel_probes();
        cx.notify()
    }

    fn return_to_instances_list(&mut self, cx: &mut Context<Self>) {
        if let Some(t) = self.instances.task.take() {
            t.abort()
        }
        self.instances.cancel_probes();
        self.instances.form = None;
        self.instances.notice = None;
        if let Ok(v) = targets::read() {
            self.instances.profiles = v;
        }
        self.probe_all_instances(cx);
    }

    fn local_api_client(&self, cx: &App) -> Option<ApiClient> {
        if self.api.remote.is_none() {
            Some(self.api.clone())
        } else {
            cx.try_global::<crate::MainWindowHost>()
                .map(|h| h.api.clone())
        }
    }

    fn connected_remote_api(&self, id: &str, cx: &App) -> Option<ApiClient> {
        if self.api.remote_id() == id {
            Some(self.api.clone())
        } else {
            cx.try_global::<crate::MainWindowHost>()
                .and_then(|h| h.windows.connected.get(id).map(|c| c.api.clone()))
        }
    }

    fn probe_all_instances(&mut self, cx: &mut Context<Self>) {
        if !self.instances.visible || self.instances.form.is_some() {
            return;
        }
        self.instances.cancel_probes();
        let valid_keys: HashMap<String, String> = self
            .instances
            .profiles
            .iter()
            .map(|p| (p.id.clone(), p.health_key()))
            .collect();
        let local_key = self
            .local_api_client(cx)
            .map(|api| local_health_key(&api.endpoint().base_url));
        self.instances.health.retain(|id, entry| {
            if id == "local" {
                local_key.as_deref() == Some(entry.target_key.as_str())
            } else {
                valid_keys.get(id).map(String::as_str) == Some(entry.target_key.as_str())
            }
        });

        self.start_local_probe(cx);
        let profiles = self.instances.profiles.clone();
        for profile in profiles {
            self.start_profile_probe(profile, false, cx);
        }
        cx.notify();
    }

    fn probe_single_instance(
        &mut self,
        target_id: String,
        allow_ssh_dial: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.instances.visible || self.instances.form.is_some() {
            return;
        }
        if target_id == "local" {
            self.start_local_probe(cx);
            cx.notify();
            return;
        }
        if let Some(profile) = self
            .instances
            .profiles
            .iter()
            .find(|p| p.id == target_id)
            .cloned()
        {
            self.start_profile_probe(profile, allow_ssh_dial, cx);
            cx.notify();
        }
    }

    fn start_local_probe(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.local_api_client(cx) else {
            return;
        };
        let target_id = "local".to_string();
        let target_key = local_health_key(&api.endpoint().base_url);
        self.spawn_health_probe(target_id, target_key.clone(), cx, move || {
            async move { api.probe_health(target_key, Duration::from_secs(4)).await }
        });
    }

    fn start_profile_probe(
        &mut self,
        profile: Profile,
        allow_ssh_dial: bool,
        cx: &mut Context<Self>,
    ) {
        let target_id = profile.id.clone();
        let target_key = profile.health_key();
        if let Some(api) = self.connected_remote_api(&profile.id, cx) {
            self.spawn_health_probe(target_id, target_key.clone(), cx, move || async move {
                api.probe_health(target_key, DEFAULT_PROBE_TIMEOUT).await
            });
            return;
        }
        if matches!(profile.transport, Transport::Ssh { .. }) && !allow_ssh_dial {
            if let Some((_, old)) = self.instances.probe_tasks.remove(&target_id) {
                old.abort();
            }
            let keep_existing = self
                .instances
                .health
                .get(&target_id)
                .is_some_and(|h| {
                    h.target_key == target_key && h.status != TargetHealthStatus::Checking
                });
            if !keep_existing {
                self.instances.health.insert(
                    target_id,
                    TargetHealth {
                        target_key,
                        status: TargetHealthStatus::Disconnected,
                        latency_ms: None,
                        error: None,
                    },
                );
            }
            return;
        }
        let timeout = if profile.transport.is_relay() {
            COLD_RELAY_PROBE_TIMEOUT
        } else {
            DEFAULT_PROBE_TIMEOUT
        };
        self.spawn_health_probe(target_id, target_key, cx, move || async move {
            profile.probe_health(timeout, allow_ssh_dial).await
        });
    }

    fn spawn_health_probe<F, Fut>(
        &mut self,
        target_id: String,
        target_key: String,
        cx: &mut Context<Self>,
        make_future: F,
    ) where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = TargetHealth> + Send + 'static,
    {
        if let Some((_, old)) = self.instances.probe_tasks.remove(&target_id) {
            old.abort();
        }
        self.instances.probe_epoch = self.instances.probe_epoch.wrapping_add(1);
        let epoch = self.instances.probe_epoch;
        let prev_latency = self
            .instances
            .health_for(&target_id, &target_key)
            .and_then(|h| h.latency_ms);
        self.instances.health.insert(
            target_id.clone(),
            TargetHealth {
                target_key: target_key.clone(),
                status: TargetHealthStatus::Checking,
                latency_ms: prev_latency,
                error: None,
            },
        );
        // Dispatch immediately on Tokio runtime before scheduling the UI completion task.
        let job = self.rt.spawn(make_future());
        self.instances
            .probe_tasks
            .insert(target_id.clone(), (epoch, job.abort_handle()));
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                let is_current_probe = this
                    .instances
                    .probe_tasks
                    .get(&target_id)
                    .is_some_and(|(ep, _)| *ep == epoch);
                if !is_current_probe {
                    return;
                }
                this.instances.probe_tasks.remove(&target_id);
                if !this.instances.visible || this.instances.form.is_some() {
                    return;
                }
                let still_matches = if target_id == "local" {
                    this.local_api_client(cx)
                        .map(|api| local_health_key(&api.endpoint().base_url))
                        .as_deref()
                        == Some(target_key.as_str())
                } else {
                    this.instances
                        .profiles
                        .iter()
                        .find(|p| p.id == target_id)
                        .is_some_and(|p| p.health_key() == target_key)
                };
                if !still_matches {
                    return;
                }
                if let Ok(entry) = result {
                    let changed = this.instances.health.get(&target_id) != Some(&entry);
                    this.instances.health.insert(target_id, entry);
                    if changed || !this.instances.is_probing() {
                        cx.notify();
                    }
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn handle_instances_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.instances.visible {
            return false;
        }
        if self.instances.form.is_some() {
            self.return_to_instances_list(cx);
        } else {
            self.close_instances(cx);
        }
        true
    }

    fn edit_instance(
        &mut self,
        p: Option<Profile>,
        initial_mode: FormMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_edit = p.is_some();
        let mode = match &p {
            Some(profile) => match &profile.transport {
                Transport::Ssh { .. } => FormMode::Ssh,
                t if t.is_relay() => FormMode::Pair,
                Transport::Direct(_) => FormMode::Direct,
            },
            None => initial_mode,
        };
        let (mut direct_url, mut ssh_host, mut port, mut service) = (
            String::new(),
            String::new(),
            String::new(),
            "18789".to_owned(),
        );
        let mut name = String::new();
        let mut plain = false;
        if let Some(p) = &p {
            name = p.name.clone();
            match &p.transport {
                Transport::Direct(url) => {
                    direct_url = url.clone();
                    plain = direct_url.starts_with("http://")
                        && !crate::http::is_loopback_uri(&direct_url);
                }
                Transport::Ssh {
                    host: h,
                    port: p,
                    service: s,
                } => {
                    ssh_host = h.clone();
                    port = p.map(|n| n.to_string()).unwrap_or_default();
                    service = s.to_string()
                }
            }
        }
        let mut input = |placeholder: &'static str, value: String, secret: bool| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
                    .masked(secret)
            })
        };
        let token_placeholder = if is_edit {
            "留空继续使用已保存凭据（更换地址需重填）"
        } else {
            "输入远端实例 Token"
        };
        let pair_placeholder = if is_edit {
            "粘贴新的 tuka://connect?v=2... 配对链接"
        } else {
            "粘贴 tuka://connect?v=2... 配对链接"
        };
        let mut form = Form {
            mode,
            parsed_pair: None,
            pair_error: None,
            invalid: None,
            auto_filled_name: None,
            _changes: vec![],
            plain,
            save_token: true,
            name: input("例如：上海生产节点、开发机", name, false),
            address: input("https://host 或 http://192.168.x.x:18789", direct_url, false),
            ssh_host: input("SSH Host 或 user@host", ssh_host, false),
            port: input("留空使用 SSH 默认配置", port, false),
            service: input("默认 18789", service, false),
            token: input(token_placeholder, String::new(), true),
            pair: input(pair_placeholder, String::new(), false),
            background: p.as_ref().map(|p| p.background).unwrap_or_default(),
            original: p,
        };
        for watched in [&form.address, &form.ssh_host, &form.port, &form.service] {
            form._changes.push(cx.subscribe_in(
                watched,
                window,
                |a, _, event: &InputEvent, w, cx| match event {
                    InputEvent::Change => {
                        if let Some(f) = &mut a.instances.form {
                            f.revalidate(cx);
                            if !f.needs_plain_http_warning(cx) {
                                f.plain = false;
                            }
                            if f.original.is_some() && f.mode != FormMode::Pair {
                                f.token.update(cx, |s, cx| s.set_value("", w, cx));
                            }
                            cx.notify();
                        }
                    }
                    InputEvent::PressEnter { .. } => {
                        if a.instances.task.is_none() {
                            a.submit_instance(true, cx);
                        }
                    }
                    _ => {}
                },
            ));
        }
        for submit_input in [&form.name, &form.token] {
            form._changes.push(cx.subscribe_in(
                submit_input,
                window,
                |a, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        if let Some(f) = &mut a.instances.form {
                            f.revalidate(cx);
                        }
                        cx.notify()
                    }
                    InputEvent::PressEnter { .. } if a.instances.task.is_none() => {
                        a.submit_instance(true, cx);
                    }
                    _ => {}
                },
            ));
        }
        form._changes.push(cx.subscribe_in(
            &form.pair,
            window,
            |a, _, event: &InputEvent, w, cx| match event {
                InputEvent::Change => a.sync_pair_input(w, cx),
                InputEvent::PressEnter { .. } if a.instances.task.is_none() => {
                    a.sync_pair_input(w, cx);
                    if a.instances
                        .form
                        .as_ref()
                        .is_some_and(|f| f.parsed_pair.is_some())
                    {
                        a.submit_instance(true, cx);
                    }
                }
                _ => {}
            },
        ));
        self.instances.cancel_probes();
        self.instances.form = Some(form);
        self.instances.notice = None;
        cx.notify()
    }

    fn sync_pair_input(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(f) = &mut self.instances.form else {
            return;
        };
        let raw = f.pair.read(cx).value().trim().to_string();
        if raw.is_empty() {
            f.parsed_pair = None;
            f.pair_error = None;
            cx.notify();
            return;
        }
        if f.parsed_pair.as_ref().is_some_and(|p| p.raw == raw) {
            return;
        }
        match targets::pairing(&raw) {
            Ok((name, url, token)) => {
                if token.starts_with("t2.") {
                    let Some((relay_host, fingerprint)) =
                        crate::relay_transport::endpoint_info(&url)
                    else {
                        f.parsed_pair = None;
                        f.pair_error = Some("配对链接中的中继地址无效".into());
                        cx.notify();
                        return;
                    };
                    if let Some((_, old_pin)) = f.original_relay_info()
                        && old_pin != fingerprint
                    {
                        f.parsed_pair = None;
                        f.pair_error = Some(
                            "该配对链接属于另一台设备（设备指纹不匹配），如需连接新设备请返回添加新实例"
                                .into(),
                        );
                        cx.notify();
                        return;
                    }
                    let suggested = if name.trim().is_empty() {
                        relay_host.clone()
                    } else {
                        name.trim().to_string()
                    };
                    if f.original.is_none() {
                        let current_name = f.name.read(cx).value().trim().to_string();
                        let should_autofill = current_name.is_empty()
                            || f.auto_filled_name.as_deref() == Some(current_name.as_str());
                        if should_autofill {
                            f.auto_filled_name = Some(suggested.clone());
                            let name_input = f.name.clone();
                            name_input.update(cx, |s, cx| s.set_value(suggested.clone(), w, cx));
                        }
                    }
                    f.parsed_pair = Some(ParsedPair {
                        raw,
                        base_url: url,
                        relay_host,
                        fingerprint,
                        token,
                    });
                    f.pair_error = None;
                    self.instances.notice = None;
                } else if f.original.is_none() {
                    // Legacy v=1 direct/LAN link pasted into Pair tab -> smoothly switch to Direct tab.
                    f.mode = FormMode::Direct;
                    f.parsed_pair = None;
                    f.pair_error = None;
                    f.plain = false;
                    for (e, v) in [
                        (&f.name, name),
                        (&f.address, url),
                        (&f.token, token),
                        (&f.pair, String::new()),
                    ] {
                        e.update(cx, |s, cx| s.set_value(v, w, cx));
                    }
                    self.instances.notice = Some((
                        NoticeTone::Info,
                        "已识别局域网 / HTTP(S) 直连链接，已自动切换到「HTTP(S) 直连」并预填"
                            .into(),
                    ));
                } else {
                    f.parsed_pair = None;
                    f.pair_error =
                        Some("当前为端到端加密中继实例，请粘贴公网中继（v=2）配对链接".into());
                }
            }
            Err(_) => {
                f.parsed_pair = None;
                f.pair_error = Some("配对链接格式无效，请完整复制 tuka://connect 链接".into());
            }
        }
        cx.notify();
    }

    fn clear_pair_input(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(f) = &mut self.instances.form else {
            return;
        };
        f.parsed_pair = None;
        f.pair_error = None;
        let pair_input = f.pair.clone();
        pair_input.update(cx, |s, cx| s.set_value("", w, cx));
        self.instances.notice = None;
        cx.notify();
    }

    fn submit_instance(&mut self, save: bool, cx: &mut Context<Self>) {
        let Some(f) = &mut self.instances.form else {
            return;
        };
        let is_pair_mode = f.mode == FormMode::Pair;
        let is_relay_target = is_pair_mode || f.is_relay_edit();
        if is_pair_mode && !save {
            return;
        }
        let (mut p, token) = match f.profile(cx) {
            Ok(v) => v,
            Err((field, message)) => {
                self.instances.notice = None;
                match field {
                    InvalidField::General => {
                        self.instances.notice = Some((NoticeTone::Danger, message.to_owned()))
                    }
                    InvalidField::Pair => {
                        f.pair_error.get_or_insert_with(|| message.to_owned());
                    }
                    _ => f.invalid = Some((field, message)),
                }
                return cx.notify();
            }
        };
        f.invalid = None;
        if window_host::is_open(&p.id, cx) {
            self.instances.notice =
                Some((NoticeTone::Warning, "请先关闭对应窗口，再修改连接配置".into()));
            return cx.notify();
        }
        let old = f.original.clone();
        let remember = if is_pair_mode { true } else { f.save_token };
        let supplied = !token.is_empty();
        if save
            && old.as_ref().is_some_and(|o| o.transport == p.transport)
            && !supplied
        {
            if old.as_ref() != Some(&p) {
                let mode_only = old.as_ref().is_some_and(|o| o.name == p.name);
                self.persist_profile(p, mode_only, cx);
            } else {
                self.return_to_instances_list(cx);
            }
            return;
        }
        let is_v2_pairing = token.starts_with("t2.");
        let profile = p.clone();
        let job = self.rt.spawn(async move { profile.connect(token).await });
        let task_id = job.id();
        self.instances.task = Some(job.abort_handle());
        self.instances.notice = Some((
            NoticeTone::Info,
            if is_v2_pairing {
                "正在与目标设备完成端到端加密配对…".into()
            } else {
                "正在验证连接与目标实例能力…".into()
            },
        ));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .instances
                    .task
                    .as_ref()
                    .is_none_or(|h| h.id() != task_id)
                    || !this.instances.visible
                {
                    return;
                }
                this.instances.task = None;
                match result {
                    Ok(Ok(api)) => {
                        let c = api.caps();
                        let ver = format_version(&c.version);
                        let summary = format!(
                            "连接成功：{} · {} · {} · {}",
                            format_platform(&c.platform),
                            format_mode(&c.mode),
                            if ver.is_empty() { "未知版本" } else { &ver },
                            if c.can("editSettings") {
                                "支持完整实例管理"
                            } else {
                                "仅对话（管理不可用）"
                            }
                        );
                        if save {
                            p.expected = c.instance_id;
                            let key = p.credential_key();
                            let replace = old.as_ref().is_some_and(|o| o.credential_key() == key);
                            let prev = old.map(|o| o.credential_key()).filter(|o| o != &key);
                            if !this.persist_profile(p, false, cx) {
                                return;
                            }
                            let job = this.rt.spawn_blocking(move || {
                                if let Some(old) = prev {
                                    let _ = target_secrets::remove(&old);
                                }
                                let stored = if !supplied {
                                    true
                                } else if remember {
                                    target_secrets::store(&key, &api.endpoint().token).is_ok()
                                } else {
                                    false
                                };
                                if supplied && !remember && replace {
                                    let _ = target_secrets::remove(&key);
                                }
                                if let Some(r) = &api.remote {
                                    r.remembered
                                        .store(stored, std::sync::atomic::Ordering::Release);
                                }
                                (api, stored)
                            });
                            cx.spawn(async move |this, cx| {
                                if let Ok((api, stored)) = job.await {
                                    let _ = this.update(cx, |this, cx| {
                                        if stored {
                                            this.close_instances(cx)
                                        } else {
                                            this.instances.notice = Some((
                                                NoticeTone::Warning,
                                                if is_v2_pairing {
                                                    "无法写入系统凭据库，本次连接关闭后需重新配对"
                                                        .into()
                                                } else {
                                                    "凭据仅本次有效，下次连接需重新输入 Token"
                                                        .into()
                                                },
                                            ));
                                            cx.notify()
                                        }
                                        window_host::open(api, None, cx)
                                    });
                                }
                            })
                            .detach()
                        } else {
                            this.instances.notice = Some((NoticeTone::Success, summary));
                        }
                    }
                    Ok(Err(e)) => {
                        this.instances.notice = Some((
                            NoticeTone::Danger,
                            rewrite_form_error(e.to_string(), is_relay_target, is_v2_pairing),
                        ));
                    }
                    Err(_) => {
                        this.instances.notice =
                            Some((NoticeTone::Danger, "连接验证未完成，请重试".into()));
                    }
                };
                cx.notify()
            });
        })
        .detach()
    }

    fn persist_profile(&mut self, p: Profile, mode_only: bool, cx: &mut Context<Self>) -> bool {
        let original = self
            .instances
            .form
            .as_ref()
            .and_then(|f| f.original.clone());
        let background = p.background;
        let result = targets::read().and_then(|mut profiles| {
            ensure!(
                profiles.iter().find(|q| q.id == p.id) == original.as_ref()
                    && !window_host::is_open(&p.id, cx),
                "连接已变更"
            );
            if let Some(slot) = profiles.iter_mut().find(|q| q.id == p.id) {
                *slot = p;
            } else {
                profiles.push(p);
            }
            targets::save(&profiles)
        });
        if result.is_err() {
            self.instances.notice = Some((
                NoticeTone::Danger,
                "保存失败，请检查配置目录或刷新已变更的连接".into(),
            ));
            cx.notify();
            return false;
        }
        if let Some(original) = original {
            if mode_only {
                cx.update_global::<crate::MainWindowHost, _>(|host, cx| {
                    host.change_background(&original.id, background, cx);
                });
            } else {
                window_host::disconnect(&original.id, cx);
            }
        }
        self.show_instances(None, cx);
        window_host::refresh_tray(cx);
        true
    }

    fn confirm_delete_instance(&mut self, p: Profile, window: &mut Window, cx: &mut Context<Self>) {
        if window_host::is_open(&p.id, cx) {
            self.instances.notice =
                Some((NoticeTone::Warning, "请先关闭该实例窗口后再删除".into()));
            return cx.notify();
        }
        let name = p.name.clone();
        let is_relay = p.transport.is_relay();
        let desc = if is_relay {
            "将移除该远端实例在本机保存的设备凭据、窗口偏好与草稿。如需彻底吊销授权，请在目标端「已配对设备」中撤销。"
        } else {
            "将永久移除该远端实例在本机保存的凭据、窗口偏好、草稿与暂停队列，不会删除远端服务器上的任何数据。"
        };
        let entity = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let entity = entity.clone();
            let profile = p.clone();
            alert
                .title(format!("移除实例「{name}」？"))
                .description(desc)
                .confirm()
                .ok_text("移除实例")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("取消")
                .on_ok(move |_, _, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.execute_delete_instance(&profile, cx);
                    });
                    true
                })
        });
    }

    fn execute_delete_instance(&mut self, p: &Profile, cx: &mut Context<Self>) {
        if window_host::is_open(&p.id, cx) {
            self.instances.notice =
                Some((NoticeTone::Warning, "请先关闭该实例窗口后再删除".into()));
            return cx.notify();
        }
        // Keychain authorization can outlive this picker. Reserve the profile
        // across windows, but don't block GPUI or hold an old registry snapshot.
        if !targets::read().is_ok_and(|profiles| profiles.contains(p)) {
            self.show_instances(Some("实例配置已变更，请重试".into()), cx);
            return;
        }
        let p = p.clone();
        cx.update_global::<crate::MainWindowHost, _>(|host, _| {
            host.windows.removing.insert(p.id.clone());
        });
        cx.notify();
        let key = p.credential_key();
        let job = self.rt.spawn_blocking(move || target_secrets::remove(&key));
        cx.spawn(async move |this, cx| {
            let result = job.await;
            cx.update(|cx| {
                cx.update_global::<crate::MainWindowHost, _>(|host, _| {
                    host.windows.removing.remove(&p.id);
                });
                let removed = matches!(result, Ok(Ok(())))
                    && targets::read()
                        .and_then(|mut all| {
                            ensure!(all.contains(&p), "连接已变更");
                            all.retain(|q| q.id != p.id);
                            if p.prefs().exists() {
                                std::fs::remove_file(p.prefs())?
                            }
                            targets::save(&all)
                        })
                        .is_ok();
                if removed {
                    window_host::forget(&p.id, cx);
                }
                window_host::notify_all_views(cx);
                let _ = this.update(cx, |this, cx| {
                    if !this.instances.visible || this.instances.form.is_some() {
                        return;
                    }
                    if removed {
                        this.show_instances(None, cx);
                        this.instances.notice = Some((
                            NoticeTone::Success,
                            format!("已移除实例「{}」的本机配置", p.name),
                        ));
                    } else {
                        this.instances.notice = Some((
                            NoticeTone::Danger,
                            "无法删除，请检查系统凭据库和文件权限".into(),
                        ));
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn request_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label = self.api.label();
        let description = if self.api.caps().mode == "headless" {
            "无头服务将退出，所有客户端会断开。请确认外部服务管理器会在正常退出后自动拉起，否则需在目标机器手动启动。运行中或等待答复时不会强制重启。"
        } else {
            "将短暂断开该实例所有客户端。运行中或等待答复时不会强制重启。"
        };
        let entity = cx.weak_entity();
        window.open_alert_dialog(cx, move |a, _, _| {
            let entity = entity.clone();
            a.title(format!("重启「{label}」引擎？"))
                .description(description)
                .confirm()
                .ok_text("重启引擎")
                .cancel_text("取消")
                .on_ok(move |_, w, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        if this.instances.restarting {
                            return;
                        }
                        this.instances.restarting = true;
                        cx.notify();
                        let api = this.api.clone();
                        let job = this.rt.spawn(async move { api.restart_engine().await });
                        cx.spawn_in(w, async move |this, cx| {
                            let result = job.await;
                            let _ = this.update_in(cx, |this, w, cx| {
                                this.instances.restarting = false;
                                match result {
                                    Ok(Ok(())) => {
                                        this.instances.restart = false;
                                        this.bootstrap_data(w, cx);
                                        this.set_banner("目标引擎已重启并验证", false, cx)
                                    }
                                    Ok(Err(e)) => this.set_banner(e.to_string(), true, cx),
                                    _ => this.set_banner("重启结果未确认", true, cx),
                                }
                            });
                        })
                        .detach()
                    });
                    true
                })
        });
    }

    pub(super) fn instance_short_name(&self) -> String {
        match &self.api.remote {
            Some(r) => r.profile.name.clone(),
            None => "本机".into(),
        }
    }

    pub(super) fn instance_icon(&self) -> IconName {
        match &self.api.remote {
            Some(r) => transport_icon(&r.profile.transport),
            None => IconName::Laptop,
        }
    }

    fn render_health_pill(
        &self,
        element_id: impl Into<gpui::ElementId>,
        a11y_id: impl Into<SharedString>,
        target_id: String,
        health: Option<&TargetHealth>,
        is_ssh: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = self.is_dark;
        let status = health.map(|h| h.status);
        let label = format_health_badge_label(health, is_ssh);
        let tooltip_text = format_health_tooltip(health, is_ssh);
        let (dot_color, text_color, bg_color, border_color) =
            health_badge_colors(status, is_dark, theme);
        let clickable = status != Some(TargetHealthStatus::Checking);
        let (hover_bg, hover_border) = match status {
            Some(TargetHealthStatus::Online) => (
                theme.success.opacity(if is_dark { 0.22 } else { 0.16 }),
                theme.success.opacity(if is_dark { 0.48 } else { 0.38 }),
            ),
            Some(TargetHealthStatus::Checking | TargetHealthStatus::NeedsAuth) => (
                theme.warning.opacity(if is_dark { 0.22 } else { 0.16 }),
                theme.warning.opacity(if is_dark { 0.48 } else { 0.38 }),
            ),
            Some(TargetHealthStatus::Offline | TargetHealthStatus::AuthError) => (
                theme.danger.opacity(if is_dark { 0.22 } else { 0.16 }),
                theme.danger.opacity(if is_dark { 0.48 } else { 0.38 }),
            ),
            Some(TargetHealthStatus::Disconnected) | None => (
                theme.popover,
                crate::ui::theme::focused_card_border(is_dark),
            ),
        };
        let aria_label = if clickable {
            format!("连接状态：{label}，点击重新检测")
        } else {
            format!("连接状态：{label}")
        };
        let target_click = target_id.clone();
        let target_key = target_id;
        let ring = theme.ring;

        div()
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .id(element_id)
                    .accessibility_id(a11y_id)
                    .role(if clickable {
                        Role::Button
                    } else {
                        Role::Status
                    })
                    .aria_label(aria_label)
                    .tooltip(move |window, cx| {
                        Tooltip::new(tooltip_text.clone()).build(window, cx)
                    })
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py(px(1.))
                    .rounded_full()
                    .border_1()
                    .border_color(border_color)
                    .bg(bg_color)
                    .when(clickable, |el| {
                        el.focusable()
                            .tab_stop(true)
                            .cursor_pointer()
                            .focus_visible(move |s| s.border_color(ring))
                            .hover(move |s| s.bg(hover_bg).border_color(hover_border))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.probe_single_instance(target_click.clone(), true, cx);
                            }))
                            .on_key_down(cx.listener(
                                move |this, event: &gpui::KeyDownEvent, _, cx| {
                                    if is_activation_key(event) {
                                        cx.stop_propagation();
                                        this.probe_single_instance(target_key.clone(), true, cx);
                                    }
                                },
                            ))
                    })
                    .child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(dot_color))
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(text_color)
                            .child(label),
                    ),
            )
    }

    pub(super) fn render_instance_pill(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = self.is_dark;
        let is_remote = self.api.remote.is_some();
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let hover_border = crate::ui::theme::focused_card_border(is_dark);
        let ring = theme.ring;

        let offline = !self.api.online() || self.global_reconnecting;
        let restarting = self.instances.restarting;
        let pending_restart = self.instances.restart;

        let (dot_color, status_tag, status_text) = if restarting {
            (theme.warning, Some("重启中"), "重启中")
        } else if offline {
            (theme.danger, Some("离线"), "离线")
        } else if pending_restart {
            (theme.warning, Some("待重启"), "待重启")
        } else {
            (theme.success, None, "在线")
        };

        let short_name = self.instance_short_name();
        let tooltip_text = match &self.api.remote {
            Some(r) => format!(
                "{}（{}）· {}\n{} · 点击切换或管理实例",
                r.profile.name,
                transport_badge_label(&r.profile.transport),
                status_text,
                format_transport_address(&r.profile.transport)
            ),
            None => format!("本机实例 · {status_text} · 点击切换或管理实例"),
        };
        let aria_label = format!("当前实例：{}（{}），点击打开实例管理", short_name, status_text);

        let (pill_bg, pill_border, pill_hover_bg, pill_hover_border) = if offline {
            (
                theme.danger.opacity(0.08),
                theme.danger.opacity(0.32),
                theme.danger.opacity(0.14),
                theme.danger.opacity(0.45),
            )
        } else if pending_restart || restarting {
            (
                theme.warning.opacity(0.08),
                theme.warning.opacity(0.34),
                theme.warning.opacity(0.14),
                theme.warning.opacity(0.48),
            )
        } else if is_remote {
            (
                theme.primary.opacity(0.08),
                theme.primary.opacity(0.28),
                theme.primary.opacity(0.13),
                theme.primary.opacity(0.42),
            )
        } else {
            (
                theme.popover.opacity(0.72),
                card_border,
                theme.popover,
                hover_border,
            )
        };

        let icon_color = if is_remote {
            theme.primary
        } else {
            theme.muted_foreground
        };

        h_flex()
            .id("top-instance-pill")
            .accessibility_id("tuka.top.instance")
            .role(Role::Button)
            .aria_label(aria_label)
            .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
            .focusable()
            .tab_stop(true)
            .h(px(28.))
            .ml_1()
            .px_2p5()
            .gap_1p5()
            .items_center()
            .rounded_full()
            .bg(pill_bg)
            .border_1()
            .border_color(pill_border)
            .focus_visible(move |s| s.border_color(ring))
            .hover(move |s| s.bg(pill_hover_bg).border_color(pill_hover_border))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| this.show_instances(None, cx)))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    this.show_instances(None, cx);
                }
            }))
            .child(if restarting {
                Spinner::new().xsmall().into_any_element()
            } else {
                div()
                    .size(px(7.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(dot_color)
                    .into_any_element()
            })
            .child(Icon::new(self.instance_icon()).xsmall().text_color(icon_color))
            .child(
                div()
                    .max_w(px(150.))
                    .truncate()
                    .text_size(typography::CHROME_LABEL)
                    .font_medium()
                    .text_color(theme.foreground)
                    .child(short_name),
            )
            .when_some(status_tag, |pill, tag| {
                pill.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_medium()
                        .text_color(dot_color)
                        .child(format!("· {tag}")),
                )
            })
            .child(
                Icon::new(IconName::ChevronDown)
                    .xsmall()
                    .text_color(theme.muted_foreground),
            )
    }

    pub(super) fn render_instances(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if !window.has_active_dialog(cx) && !self.instances_focus.contains_focused(window, cx) {
            self.instances_focus.focus(window, cx);
        }
        let panel = &self.instances;
        let theme = cx.theme();
        let is_dark = self.is_dark;
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let busy = panel.task.is_some();

        let (header_title, is_form) = match &panel.form {
            Some(f) if f.original.is_some() => (
                match f.mode {
                    FormMode::Pair => "编辑加密中继实例",
                    FormMode::Direct => "编辑 HTTP(S) 实例",
                    FormMode::Ssh => "编辑 SSH 实例",
                },
                true,
            ),
            Some(_) => ("添加远端实例", true),
            None => ("实例管理", false),
        };

        let header = h_flex()
            .w_full()
            .px_4()
            .py_3()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(theme.border.opacity(0.75))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .when(is_form, |h| {
                        h.child(
                            Button::new("instances-back")
                                .accessibility_id("tuka.instances.back")
                                .accessibility_label("返回实例列表")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::ArrowLeft).xsmall())
                                .tooltip("返回列表 (Esc)")
                                .on_click(cx.listener(|a, _, _, cx| a.return_to_instances_list(cx))),
                        )
                    })
                    .when(!is_form, |h| {
                        h.child(
                            Icon::new(self.instance_icon())
                                .small()
                                .text_color(theme.primary),
                        )
                    })
                    .child(
                        div()
                            .text_size(typography::SECTION_TITLE)
                            .font_semibold()
                            .text_color(theme.foreground)
                            .truncate()
                            .child(header_title),
                    ),
            )
            .child(
                Button::new("dismiss-instances")
                    .accessibility_id("tuka.instances.close")
                    .accessibility_label("关闭实例管理")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::X).small())
                    .tooltip("关闭 (Esc)")
                    .on_click(cx.listener(|this, _, _, cx| this.close_instances(cx))),
            );

        let (body, footer) = if let Some(f) = &panel.form {
            let is_edit = f.original.is_some();
            let mut form_body = v_flex().w_full().gap_3();

            // Mode segmented control (only when adding a new instance)
            if !is_edit {
                let active_mode = f.mode;
                let mut tabs = h_flex()
                    .w_full()
                    .p_1()
                    .gap_1()
                    .rounded_lg()
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.sidebar);
                for (mode, id, label, icon) in [
                    (FormMode::Pair, "mode-pair", "配对连接", IconName::Shield),
                    (FormMode::Direct, "mode-direct", "HTTP(S) 直连", IconName::Globe),
                    (FormMode::Ssh, "mode-ssh", "SSH 隧道", IconName::Terminal),
                ] {
                    let active = active_mode == mode;
                    tabs = tabs.child(
                        h_flex()
                            .id(id)
                            .role(Role::Tab)
                            .aria_label(label)
                            .aria_selected(active)
                            .focusable()
                            .tab_stop(true)
                            .cursor_pointer()
                            .flex_1()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .px_2()
                            .py_1p5()
                            .rounded_md()
                            .when(active, |el| {
                                el.bg(theme.popover)
                                    .border_1()
                                    .border_color(card_border)
                                    .text_color(theme.foreground)
                            })
                            .when(!active, |el| {
                                el.text_color(theme.muted_foreground)
                                    .hover(|s| s.bg(theme.secondary.opacity(0.6)))
                            })
                            .on_click(cx.listener(move |a, _, _, cx| {
                                if let Some(f) = &mut a.instances.form {
                                    f.mode = mode;
                                    f.invalid = None;
                                    a.instances.notice = None;
                                }
                                cx.notify();
                            }))
                            .child(Icon::new(icon).xsmall().text_color(if active {
                                theme.primary
                            } else {
                                theme.muted_foreground
                            }))
                            .child(div().text_xs().font_medium().child(label)),
                    );
                }
                form_body = form_body.child(tabs);
            }

            if f.mode == FormMode::Pair {
                let has_pair_text = !f.pair.read(cx).value().trim().is_empty();
                if is_edit {
                    form_body = form_body.child(
                        v_flex()
                            .gap_1()
                            .child(render_field_label("实例名称", cx))
                            .child(Input::new(&f.name))
                            .children(f.field_error(InvalidField::Name, cx)),
                    );

                    if let Some((relay_host, fingerprint)) = f.original_relay_info() {
                        form_body = form_body.child(
                            v_flex()
                                .w_full()
                                .gap_2()
                                .p_3()
                                .rounded_lg()
                                .border_1()
                                .border_color(card_border)
                                .bg(theme.sidebar)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Icon::new(IconName::Shield)
                                                .xsmall()
                                                .text_color(theme.primary),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_medium()
                                                .text_color(theme.foreground)
                                                .child("端到端加密 · 公网中继"),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child("中继节点"),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_family(theme.mono_font_family.clone())
                                                        .text_color(theme.foreground)
                                                        .child(relay_host),
                                                ),
                                        )
                                        .child(
                                            v_flex()
                                                .gap_0p5()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child("目标设备指纹"),
                                                )
                                                .child(
                                                    div()
                                                        .w_full()
                                                        .px_2p5()
                                                        .py_1p5()
                                                        .rounded_md()
                                                        .bg(theme.secondary.opacity(if is_dark {
                                                            0.45
                                                        } else {
                                                            0.65
                                                        }))
                                                        .border_1()
                                                        .border_color(card_border)
                                                        .font_family(theme.mono_font_family.clone())
                                                        .text_xs()
                                                        .text_color(theme.foreground)
                                                        .child(format_fingerprint_two_lines(
                                                            &fingerprint,
                                                        )),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .line_height(gpui::relative(1.4))
                                        .text_color(theme.muted_foreground)
                                        .child(
                                            "独立设备凭据已保存在系统凭据库，仅含远程对话与工作区访问权限。",
                                        ),
                                ),
                        );
                    }

                    let mut repair_box = v_flex()
                        .w_full()
                        .gap_1p5()
                        .p_3()
                        .rounded_lg()
                        .border_1()
                        .border_color(card_border)
                        .bg(theme.sidebar)
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(render_field_label("重新配对（可选）", cx))
                                .when(has_pair_text, |row| {
                                    row.child(
                                        Button::new("clear-pair")
                                            .ghost()
                                            .xsmall()
                                            .label("清空")
                                            .on_click(cx.listener(|a, _, w, cx| {
                                                a.clear_pair_input(w, cx)
                                            })),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .line_height(gpui::relative(1.4))
                                .text_color(theme.muted_foreground)
                                .child(
                                    "当目标端撤销本设备授权或重置密钥后，粘贴新配对链接即可原地更新凭据。",
                                ),
                        )
                        .child(Input::new(&f.pair));

                    if let Some(err) = &f.pair_error {
                        repair_box = repair_box.child(
                            crate::ui::a11y::a11y_alert("repair-pair-error", err.clone())
                                .text_xs()
                                .text_color(theme.danger),
                        );
                    } else if let Some(parsed) = &f.parsed_pair {
                        repair_box = repair_box.child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Icon::new(IconName::CircleCheck)
                                        .xsmall()
                                        .text_color(theme.success),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.success)
                                        .child(format!(
                                            "已识别同一设备的新配对码（{}），点击下方按钮立即完成重新配对",
                                            parsed.relay_host
                                        )),
                                ),
                        );
                    }
                    form_body = form_body.child(repair_box);
                } else {
                    form_body = form_body
                        .child(
                            div()
                                .text_xs()
                                .line_height(gpui::relative(1.45))
                                .text_color(theme.muted_foreground)
                                .child(
                                    "在目标桌面的「设置 → 远程访问」生成链接，或在无头服务上用 tukad relay enable --url <中继地址> 启用后运行 tukad pair。将一次性链接粘贴到下方。",
                                ),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(render_field_label("配对链接", cx))
                                        .when(has_pair_text, |row| {
                                            row.child(
                                                Button::new("clear-pair")
                                                    .ghost()
                                                    .xsmall()
                                                    .label("清空")
                                                    .on_click(cx.listener(|a, _, w, cx| {
                                                        a.clear_pair_input(w, cx)
                                                    })),
                                            )
                                        }),
                                )
                                .child(Input::new(&f.pair))
                                .when_some(f.pair_error.clone(), |col, err| {
                                    col.child(
                                        crate::ui::a11y::a11y_alert("pair-error",err).text_xs().text_color(theme.danger),
                                    )
                                }),
                        );

                    if let Some(parsed) = &f.parsed_pair {
                        form_body = form_body
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_2()
                                    .p_3()
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(theme.primary.opacity(0.32))
                                    .bg(theme.primary.opacity(if is_dark { 0.10 } else { 0.05 }))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                Icon::new(IconName::Shield)
                                                    .xsmall()
                                                    .text_color(theme.primary),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_medium()
                                                    .text_color(theme.foreground)
                                                    .child("已识别端到端加密中继"),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(theme.muted_foreground)
                                                            .child("中继节点"),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_family(
                                                                theme.mono_font_family.clone(),
                                                            )
                                                            .text_color(theme.foreground)
                                                            .child(parsed.relay_host.clone()),
                                                    ),
                                            )
                                            .child(
                                                v_flex()
                                                    .gap_0p5()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(theme.muted_foreground)
                                                            .child("目标设备指纹（供核对）"),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .px_2p5()
                                                            .py_1p5()
                                                            .rounded_md()
                                                            .bg(theme.popover.opacity(0.8))
                                                            .border_1()
                                                            .border_color(card_border)
                                                            .font_family(
                                                                theme.mono_font_family.clone(),
                                                            )
                                                            .text_xs()
                                                            .text_color(theme.foreground)
                                                            .child(format_fingerprint_two_lines(
                                                                &parsed.fingerprint,
                                                            )),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .line_height(gpui::relative(1.4))
                                            .text_color(theme.muted_foreground)
                                            .child(
                                                "一次性配对码认证后自动保存独立设备凭据到系统凭据库（不含远端管理权限），可在目标端「已配对设备」中随时撤销。",
                                            ),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(render_field_label("实例名称", cx))
                                    .child(Input::new(&f.name))
                                    .children(f.field_error(InvalidField::Name, cx)),
                            );
                    }
                }
            } else {
                let is_ssh = f.mode == FormMode::Ssh;
                let show_plain_warning = f.needs_plain_http_warning(cx) || f.plain;
                form_body = form_body
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(if is_ssh {
                                "通过系统 OpenSSH 建立本地加密转发，自动复用已有密钥、SSH Agent 与已验证主机。"
                            } else {
                                "手动直连局域网或自建 HTTPS 实例，请核对目标地址与访问 Token。"
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(render_field_label("实例名称", cx))
                            .child(Input::new(&f.name))
                            .children(f.field_error(InvalidField::Name, cx)),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(render_field_label(
                                if is_ssh {
                                    "SSH 主机（Host 或 user@host）"
                                } else {
                                    "服务地址（HTTP / HTTPS）"
                                },
                                cx,
                            ))
                            .child(Input::new(if is_ssh { &f.ssh_host } else { &f.address }))
                            .children(f.field_error(InvalidField::Endpoint, cx)),
                    );

                if is_ssh {
                    form_body = form_body.child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap_3()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(render_field_label("SSH 端口（可选）", cx))
                                    .child(Input::new(&f.port))
                                    .children(f.field_error(InvalidField::Port, cx)),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(render_field_label("远端 tukad 端口", cx))
                                    .child(Input::new(&f.service))
                                    .children(f.field_error(InvalidField::Service, cx)),
                            ),
                    );
                } else if show_plain_warning {
                    form_body = form_body.child(render_checkbox_row(
                        "plain-http",
                        f.plain,
                        "确认使用非回环 HTTP 明文传输（不推荐）",
                        Some(
                            "该地址非本机回环且未加密，Token、消息与配置将以明文经过网络。建议优先使用公网中继或 SSH。",
                        ),
                        true,
                        |a: &mut Self, _, cx| {
                            if let Some(f) = &mut a.instances.form {
                                f.plain = !f.plain;
                                f.revalidate(cx);
                            }
                            cx.notify();
                        },
                        cx,
                    ));
                }

                form_body = form_body
                    .child(
                        v_flex()
                            .gap_1()
                            .child(render_field_label("实例 Token", cx))
                            .child(crate::ui::settings_view::with_secret_mask_toggle(
                                Input::new(&f.token),
                                &f.token,
                                cx,
                            ))
                            .children(f.field_error(InvalidField::Token, cx)),
                    )
                    .child(render_checkbox_row(
                        "remember",
                        f.save_token,
                        if f.save_token {
                            "保存 Token 到系统凭据库"
                        } else {
                            "仅本次会话使用（不写入系统凭据库）"
                        },
                        Some(
                            "直连/SSH 管理员 Token 持有人可管理整个实例（含模型设置与重启），如曾外借请及时轮换。",
                        ),
                        false,
                        |a: &mut Self, _, cx| {
                            if let Some(f) = &mut a.instances.form {
                                f.save_token = !f.save_token;
                            }
                            cx.notify();
                        },
                        cx,
                    ));
            }

            let mut modes = h_flex().items_center().gap_1p5().child(render_field_label("关窗后", cx));
            for (mode, id, label) in [
                (BackgroundPolicy::Disconnect, "disconnect", "立即断开"),
                (BackgroundPolicy::Smart, "smart", "智能保持"),
                (BackgroundPolicy::Always, "always", "始终保持"),
            ] {
                modes = modes.child(
                    Button::new(id)
                        .accessibility_id(format!("tuka.instances.background.{id}"))
                        .small()
                        .label(label)
                        .disabled(busy)
                        .when(f.background == mode, |b| b.primary())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(form) = &mut this.instances.form {
                                form.background = mode;
                                cx.notify();
                            }
                        })),
                );
            }
            form_body = form_body.child(v_flex().gap_1().child(modes).child(
                div().text_xs().text_color(theme.muted_foreground).child(match f.background {
                    BackgroundPolicy::Disconnect => "关窗即断开，不取消远端任务，也不再接收该实例的通知。",
                    BackgroundPolicy::Smart => "空闲时关窗即断开。有任务在运行或等待回复时，全部结束 60 秒后断开。",
                    BackgroundPolicy::Always => "关窗后继续联网并自动重连，直到手动断开或退出 Tuka。",
                }),
            ));

            if let Some((tone, msg)) = &panel.notice {
                form_body = form_body.child(render_notice_bar(*tone, msg, cx));
            }

            let is_pair = f.mode == FormMode::Pair;
            let pair_ready = f.parsed_pair.is_some();
            let save_disabled = busy || (is_pair && !is_edit && !pair_ready);
            let save_label = if is_pair {
                if busy {
                    "配对中…"
                } else if is_edit {
                    if pair_ready {
                        "重新配对并打开"
                    } else {
                        "保存修改"
                    }
                } else {
                    "配对并打开"
                }
            } else if busy {
                "验证中…"
            } else if is_edit && f.token.read(cx).value().trim().is_empty() {
                "保存修改"
            } else {
                "保存并打开"
            };

            let form_footer = h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    Button::new("cancel-profile")
                        .accessibility_id("tuka.instances.form.cancel")
                        .accessibility_label("取消并返回列表")
                        .ghost()
                        .label("取消")
                        .on_click(cx.listener(|a, _, _, cx| a.return_to_instances_list(cx))),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .when(busy, |row| row.child(Spinner::new().xsmall()))
                        .when(!is_pair, |row| {
                            row.child(
                                Button::new("test-profile")
                                    .accessibility_id("tuka.instances.form.test")
                                    .accessibility_label("测试实例连接")
                                    .secondary()
                                    .disabled(busy)
                                    .label("测试连接")
                                    .on_click(cx.listener(|a, _, _, cx| {
                                        a.submit_instance(false, cx)
                                    })),
                            )
                        })
                        .child(
                            Button::new("save-profile")
                                .accessibility_id("tuka.instances.form.save")
                                .primary()
                                .disabled(save_disabled)
                                .label(save_label)
                                .on_click(cx.listener(|a, _, _, cx| a.submit_instance(true, cx))),
                        ),
                );

            (form_body.into_any_element(), form_footer.into_any_element())
        } else {
            let mut list_body = v_flex().w_full().gap_3();

            // 1. Current remote instance status summary card
            if let Some(r) = &self.api.remote {
                let c = self.api.caps();
                let online = self.api.online() && !self.global_reconnecting;
                let current_health = panel.health_for(&r.profile.id, &r.profile.health_key());
                let current_is_ssh = matches!(r.profile.transport, Transport::Ssh { .. });
                let current_unhealthy = !online
                    || current_health.is_some_and(|h| {
                        matches!(
                            h.status,
                            TargetHealthStatus::Offline | TargetHealthStatus::AuthError
                        )
                    });
                let ver = format_version(&c.version);
                let cap_badge = if c.instance_id.is_empty() {
                    ("旧版兼容", theme.warning)
                } else if !c.can("editSettings") {
                    ("仅对话", theme.warning)
                } else {
                    ("可管理", theme.success)
                };
                let mut meta_parts = vec![
                    format_platform(&c.platform).to_string(),
                    format_mode(&c.mode).to_string(),
                ];
                if !ver.is_empty() {
                    meta_parts.push(ver);
                }
                meta_parts.push(format_transport_address(&r.profile.transport));

                let summary_status_pill = if panel.restarting {
                    h_flex()
                        .id("current-instance-health")
                        .accessibility_id("tuka.instances.current.status")
                        .role(Role::Status)
                        .aria_label("连接状态：重启中")
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py(px(1.))
                        .rounded_full()
                        .border_1()
                        .border_color(theme.warning.opacity(if is_dark { 0.32 } else { 0.24 }))
                        .bg(theme.warning.opacity(if is_dark { 0.14 } else { 0.10 }))
                        .child(Spinner::new().xsmall().color(theme.warning))
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(theme.warning)
                                .child("重启中…"),
                        )
                        .into_any_element()
                } else if !online
                    && current_health.is_some_and(|h| h.status == TargetHealthStatus::Online)
                {
                    let ms = current_health.and_then(|h| h.latency_ms);
                    let label = match ms {
                        Some(ms) => format!("重连中 · {ms}ms"),
                        None => "重连中".into(),
                    };
                    let target_click = r.profile.id.clone();
                    let warn = theme.warning;
                    h_flex()
                        .id("current-instance-health")
                        .accessibility_id("tuka.instances.current.status")
                        .role(Role::Button)
                        .aria_label(format!("连接状态：{label}，点击重新检测"))
                        .tooltip(|window, cx| {
                            Tooltip::new("服务已可访问，正在恢复实时事件连接；点击重新检测")
                                .build(window, cx)
                        })
                        .cursor_pointer()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py(px(1.))
                        .rounded_full()
                        .border_1()
                        .border_color(warn.opacity(if is_dark { 0.32 } else { 0.24 }))
                        .bg(warn.opacity(if is_dark { 0.14 } else { 0.10 }))
                        .hover(move |s| {
                            s.bg(warn.opacity(if is_dark { 0.22 } else { 0.16 }))
                                .border_color(warn.opacity(if is_dark { 0.48 } else { 0.38 }))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.probe_single_instance(target_click.clone(), true, cx);
                        }))
                        .child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(warn))
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(warn)
                                .child(label),
                        )
                        .into_any_element()
                } else {
                    self.render_health_pill(
                        "current-instance-health",
                        "tuka.instances.current.status",
                        r.profile.id.clone(),
                        current_health,
                        current_is_ssh,
                        cx,
                    )
                    .into_any_element()
                };

                let mut summary_card = v_flex()
                    .w_full()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(if current_unhealthy {
                        theme.danger.opacity(0.32)
                    } else if panel.restart {
                        theme.warning.opacity(0.35)
                    } else {
                        theme.primary.opacity(0.28)
                    })
                    .bg(if current_unhealthy {
                        theme.danger.opacity(0.06)
                    } else if panel.restart {
                        theme.warning.opacity(0.06)
                    } else {
                        theme.primary.opacity(0.05)
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Icon::new(transport_icon(&r.profile.transport))
                                            .small()
                                            .text_color(if current_unhealthy {
                                                theme.danger
                                            } else if panel.restart || panel.restarting {
                                                theme.warning
                                            } else {
                                                theme.primary
                                            }),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_sm()
                                            .font_semibold()
                                            .text_color(theme.foreground)
                                            .truncate()
                                            .child(r.profile.name.clone()),
                                    )
                                    .when(r.profile.transport.is_relay(), |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(theme.primary.opacity(0.10))
                                                .text_xs()
                                                .font_medium()
                                                .text_color(theme.primary)
                                                .child("端到端加密"),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(cap_badge.1.opacity(0.12))
                                            .text_xs()
                                            .font_medium()
                                            .text_color(cap_badge.1)
                                            .child(cap_badge.0),
                                    )
                                    .child(summary_status_pill),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1p5()
                                    .when(!online, |row| {
                                        row.child(
                                            Button::new("redial")
                                                .accessibility_id("tuka.instances.current.redial")
                                                .accessibility_label("重试连接当前远端实例")
                                                .small()
                                                .secondary()
                                                .icon(Icon::new(IconName::RefreshCw).xsmall())
                                                .label("重试连接")
                                                .on_click(cx.listener(|a, _, _, cx| {
                                                    if let Some(r) = &a.api.remote {
                                                        r.retry.notify_one()
                                                    }
                                                    a.close_instances(cx)
                                                })),
                                        )
                                    })
                                    .when(c.can("restartEngine") && online, |row| {
                                        row.child(
                                            Button::new("restart-engine")
                                                .accessibility_id("tuka.instances.current.restart")
                                                .accessibility_label("重启当前远端实例引擎")
                                                .small()
                                                .when(panel.restart, |b| b.primary())
                                                .when(!panel.restart, |b| b.secondary())
                                                .disabled(panel.restarting)
                                                .icon(Icon::new(IconName::RefreshCw).xsmall())
                                                .label(if panel.restarting {
                                                    "重启中…"
                                                } else if panel.restart {
                                                    "立即重启引擎"
                                                } else {
                                                    "重启引擎…"
                                                })
                                                .on_click(cx.listener(|a, _, w, cx| {
                                                    a.close_instances(cx);
                                                    a.request_restart(w, cx)
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(meta_parts.join(" · ")),
                    );

                if let Some(err) = current_health
                    .filter(|h| {
                        matches!(
                            h.status,
                            TargetHealthStatus::Offline | TargetHealthStatus::AuthError
                        )
                    })
                    .and_then(|h| h.error.as_deref())
                    .filter(|s| !s.is_empty())
                {
                    summary_card = summary_card.child(
                        div()
                            .text_xs()
                            .text_color(theme.danger)
                            .truncate()
                            .child(err.to_owned()),
                    );
                }

                if panel.restart && !c.can("restartEngine") {
                    summary_card = summary_card.child(
                        div()
                            .text_xs()
                            .text_color(theme.warning)
                            .child("设置已保存，请在目标机器的服务管理器中手动重启引擎。"),
                    );
                }
                list_body = list_body.child(summary_card);
            }

            // 2. Local instance card (unified row layout)
            let hover_border = crate::ui::theme::focused_card_border(is_dark);
            let ring = theme.ring;
            let local_current = self.api.remote.is_none();
            let local_open = window_host::is_window_open("local", cx);
            let local_key = self
                .local_api_client(cx)
                .map(|api| local_health_key(&api.endpoint().base_url))
                .unwrap_or_else(|| local_health_key(""));
            let local_health = panel.health_for("local", &local_key);
            let local_unhealthy = local_health.is_some_and(|h| {
                matches!(
                    h.status,
                    TargetHealthStatus::Offline | TargetHealthStatus::AuthError
                )
            });
            let local_error = local_health
                .filter(|h| {
                    matches!(
                        h.status,
                        TargetHealthStatus::Offline | TargetHealthStatus::AuthError
                    )
                })
                .and_then(|h| h.error.clone())
                .filter(|s| !s.is_empty());
            let local_row = h_flex()
                .id("local-instance-row")
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .px_3()
                .py_2p5()
                .rounded_lg()
                .border_1()
                .border_color(if local_current && local_unhealthy {
                    theme.danger.opacity(0.38)
                } else if local_current {
                    theme.primary.opacity(0.32)
                } else {
                    card_border
                })
                .bg(if local_current && local_unhealthy {
                    theme.danger.opacity(0.06)
                } else if local_current {
                    theme.primary.opacity(0.05)
                } else {
                    theme.sidebar
                })
                .when(!local_current, |r| {
                    r.accessibility_id("tuka.instances.local.open")
                        .role(Role::Button)
                        .aria_label(if local_open {
                            "切换到本机窗口"
                        } else {
                            "打开本机窗口"
                        })
                        .focusable()
                        .tab_stop(true)
                        .cursor_pointer()
                        .focus_visible(move |s| s.border_color(ring))
                        .hover(move |s| {
                            s.bg(theme.secondary.opacity(0.45))
                                .border_color(hover_border)
                        })
                        .on_click(cx.listener(|a, _, _, cx| {
                            a.close_instances(cx);
                            window_host::local(cx)
                        }))
                        .on_key_down(cx.listener(|a, event: &gpui::KeyDownEvent, _, cx| {
                            if is_activation_key(event) {
                                cx.stop_propagation();
                                a.close_instances(cx);
                                window_host::local(cx);
                            }
                        }))
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2p5()
                        .child(
                            Icon::new(IconName::Laptop)
                                .small()
                                .text_color(if local_unhealthy {
                                    theme.danger
                                } else if local_current {
                                    theme.primary
                                } else {
                                    theme.muted_foreground
                                }),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_medium()
                                                .text_color(theme.foreground)
                                                .child("本机"),
                                        )
                                        .child(self.render_health_pill(
                                            "local-instance-health",
                                            "tuka.instances.local.status",
                                            "local".to_string(),
                                            local_health,
                                            false,
                                            cx,
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("本地内置引擎 · 自动托管"),
                                )
                                .when_some(local_error, |col, err| {
                                    col.child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.danger)
                                            .truncate()
                                            .child(err),
                                    )
                                }),
                        ),
                )
                .child(if local_current {
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .bg(theme.primary.opacity(0.12))
                        .text_xs()
                        .font_medium()
                        .text_color(theme.primary)
                        .child("当前窗口")
                        .into_any_element()
                } else {
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .font_medium()
                        .text_color(theme.muted_foreground)
                        .child(if local_open { "切换窗口" } else { "打开本机" })
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .xsmall()
                                .text_color(theme.muted_foreground),
                        )
                        .into_any_element()
                });
            list_body = list_body.child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(render_field_label("本机实例", cx))
                    .child(local_row),
            );

            // 3. Remote instances list (exclude currently connected remote instance)
            let current_remote_id = self.api.remote.as_ref().map(|r| r.profile.id.as_str());
            let visible_profiles = visible_remote_profiles(&panel.profiles, current_remote_id);

            if current_remote_id.is_none() && visible_profiles.is_empty() {
                let remote_section = v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(render_field_label("远端实例", cx))
                    .child(
                        v_flex()
                            .w_full()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .py_6()
                            .px_4()
                            .rounded_lg()
                            .border_1()
                            .border_color(card_border)
                            .bg(theme.sidebar.opacity(0.6))
                            .child(
                                Icon::new(IconName::Globe)
                                    .small()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(
                                        "尚未添加远端实例，可通过公网中继配对、HTTP(S) 直连或 SSH 接入。",
                                    ),
                            ),
                    );
                list_body = list_body.child(remote_section);
            } else if !visible_profiles.is_empty() {
                let section_title = if current_remote_id.is_some() {
                    "其他远端实例"
                } else {
                    "已保存的远端实例"
                };
                let mut rows = v_flex()
                    .id("remote-instances-list")
                    .role(Role::List)
                    .aria_label(if current_remote_id.is_some() {
                        "其他远端实例列表"
                    } else {
                        "已保存的远端实例列表"
                    })
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.sidebar)
                    .overflow_hidden();

                let total = visible_profiles.len();
                for (i, p) in visible_profiles.into_iter().enumerate() {
                    let q_click = p.clone();
                    let q_key = p.clone();
                    let edit = p.clone();
                    let del = p.clone();
                    let is_window_open = window_host::is_window_open(&p.id, cx);
                    let is_dialing = window_host::is_dialing(&p.id, cx);
                    let removing = cx
                        .try_global::<crate::MainWindowHost>()
                        .is_some_and(|host| host.windows.removing.contains(&p.id));
                    let open_or_dialing = window_host::is_open(&p.id, cx);
                    let row_clickable = !is_dialing && !removing;
                    let is_relay = p.transport.is_relay();
                    let is_ssh = matches!(p.transport, Transport::Ssh { .. });
                    let health_key = p.health_key();
                    let health = panel.health_for(&p.id, &health_key);
                    let is_unhealthy = health.is_some_and(|h| {
                        matches!(
                            h.status,
                            TargetHealthStatus::Offline | TargetHealthStatus::AuthError
                        )
                    });
                    let error_hint = health
                        .filter(|h| {
                            matches!(
                                h.status,
                                TargetHealthStatus::Offline
                                    | TargetHealthStatus::AuthError
                                    | TargetHealthStatus::NeedsAuth
                            )
                        })
                        .and_then(|h| {
                            h.error
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .map(|s| (h.status == TargetHealthStatus::NeedsAuth, s.to_owned()))
                        });
                    let addr = format_transport_address(&p.transport);
                    let badge = transport_badge_label(&p.transport);
                    let icon = transport_icon(&p.transport);
                    let background = if open_or_dialing {
                        None
                    } else {
                        cx.try_global::<crate::MainWindowHost>()
                            .and_then(|h| h.windows.connected.get(&p.id))
                            .map(|connection| {
                                let api = &connection.api;
                                let remembered = api.remote.as_ref().is_some_and(|r| {
                                    r.remembered.load(std::sync::atomic::Ordering::Acquire)
                                });
                                let status = if api.online() {
                                    "后台连接"
                                } else {
                                    "后台离线"
                                };
                                let hint = if remembered {
                                    "断开后台连接，不删除配置或草稿"
                                } else {
                                    "后台连接仍在使用本次凭据，断开后需要重新输入或配对"
                                };
                                let key = p.id.clone();
                                Button::new(("disconnect-instance", i))
                                    .accessibility_id(format!("tuka.instances.item.{i}.disconnect"))
                                    .accessibility_label(format!("断开 {} 的后台连接", p.name))
                                    .small()
                                    .ghost()
                                    .label(format!("{status} · 断开"))
                                    .tooltip(hint)
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        if !window_host::is_open(&key, cx) {
                                            window_host::disconnect(&key, cx);
                                            window_host::notify_all_views(cx);
                                        }
                                    })
                            })
                    };

                    let status_hint = if removing {
                        Some(div().text_xs().child("移除中…").into_any_element())
                    } else if is_dialing {
                        Some(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(theme.secondary)
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(Spinner::new().xsmall())
                                .child("连接中…")
                                .into_any_element(),
                        )
                    } else if is_window_open {
                        Some(
                            div()
                                .flex_shrink_0()
                                .px_2()
                                .py_0p5()
                                .rounded_full()
                                .bg(theme.primary.opacity(0.10))
                                .text_xs()
                                .font_medium()
                                .text_color(theme.primary)
                                .child("已打开")
                                .into_any_element(),
                        )
                    } else {
                        None
                    };

                    let secondary_actions = h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_key_down(|event: &gpui::KeyDownEvent, _, cx| {
                            if is_activation_key(event) {
                                cx.stop_propagation();
                            }
                        })
                        .children(background)
                        .child(
                            Button::new(("edit-instance", i))
                                .accessibility_id(format!("tuka.instances.item.{i}.edit"))
                                .accessibility_label(format!("编辑 {}", p.name))
                                .ghost()
                                .xsmall()
                                .disabled(open_or_dialing)
                                .icon(Icon::new(IconName::Pencil).xsmall())
                                .tooltip(if open_or_dialing {
                                    "请先关闭对应窗口"
                                } else {
                                    "编辑连接配置"
                                })
                                .on_click(cx.listener(move |a, _, w, cx| {
                                    cx.stop_propagation();
                                    let mode = match &edit.transport {
                                        Transport::Ssh { .. } => FormMode::Ssh,
                                        t if t.is_relay() => FormMode::Pair,
                                        Transport::Direct(_) => FormMode::Direct,
                                    };
                                    a.edit_instance(Some(edit.clone()), mode, w, cx)
                                })),
                        )
                        .child(
                            Button::new(("delete-instance", i))
                                .accessibility_id(format!("tuka.instances.item.{i}.delete"))
                                .accessibility_label(format!("移除 {}", p.name))
                                .ghost()
                                .xsmall()
                                .disabled(open_or_dialing)
                                .icon(
                                    Icon::new(IconName::Trash).xsmall().text_color(
                                        if open_or_dialing {
                                            theme.muted_foreground
                                        } else {
                                            theme.danger
                                        },
                                    ),
                                )
                                .tooltip(if open_or_dialing {
                                    "请先关闭对应窗口"
                                } else {
                                    "移除此远端实例"
                                })
                                .on_click(cx.listener(move |a, _, w, cx| {
                                    cx.stop_propagation();
                                    a.confirm_delete_instance(del.clone(), w, cx)
                                })),
                        );

                    let row = h_flex()
                        .id(("instance-row", i))
                        .role(Role::ListItem)
                        .aria_position_in_set(i)
                        .aria_size_of_set(total)
                        .aria_label(if removing {
                            format!("正在移除 {}", p.name)
                        } else if is_dialing {
                            format!("正在连接 {}", p.name)
                        } else if is_window_open {
                            format!("切换到 {} 窗口", p.name)
                        } else {
                            format!("连接 {}", p.name)
                        })
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_3()
                        .py_2p5()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(theme.border.opacity(0.65))
                        })
                        .when(row_clickable, |r| {
                            r.accessibility_id(format!("tuka.instances.item.{i}.open"))
                                .focusable()
                                .tab_stop(true)
                                .cursor_pointer()
                                .focus_visible(move |s| s.border_color(ring))
                                .hover(|s| s.bg(theme.secondary.opacity(0.45)))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    let picker = cx.weak_entity();
                                    let profile = q_click.clone();
                                    // The connection updates this view, so wait for the listener to release it.
                                    cx.defer(move |cx| {
                                        window_host::connect(profile, Some(picker), cx)
                                    });
                                }))
                                .on_key_down(cx.listener(
                                    move |_, event: &gpui::KeyDownEvent, _, cx| {
                                        if is_activation_key(event) {
                                            cx.stop_propagation();
                                            let picker = cx.weak_entity();
                                            let profile = q_key.clone();
                                            cx.defer(move |cx| {
                                                window_host::connect(profile, Some(picker), cx)
                                            });
                                        }
                                    },
                                ))
                        })
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_2p5()
                                .child(Icon::new(icon).small().text_color(if is_unhealthy {
                                    theme.danger
                                } else if is_relay {
                                    theme.primary
                                } else {
                                    theme.muted_foreground
                                }))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .text_sm()
                                                        .font_medium()
                                                        .text_color(theme.foreground)
                                                        .truncate()
                                                        .child(p.name.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_1p5()
                                                        .py(px(1.))
                                                        .rounded(px(4.))
                                                        .bg(if is_relay {
                                                            theme.primary.opacity(0.10)
                                                        } else {
                                                            theme.secondary
                                                        })
                                                        .text_xs()
                                                        .font_medium()
                                                        .text_color(if is_relay {
                                                            theme.primary
                                                        } else {
                                                            theme.muted_foreground
                                                        })
                                                        .child(badge),
                                                )
                                                .child(self.render_health_pill(
                                                    ("instance-health", i),
                                                    format!("tuka.instances.item.{i}.status"),
                                                    p.id.clone(),
                                                    health,
                                                    is_ssh,
                                                    cx,
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_color(theme.muted_foreground)
                                                .truncate()
                                                .child(addr),
                                        )
                                        .when_some(error_hint, |col, (is_warn, err)| {
                                            col.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(if is_warn {
                                                        theme.warning
                                                    } else {
                                                        theme.danger
                                                    })
                                                    .truncate()
                                                    .child(err),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .children(status_hint)
                                .child(secondary_actions),
                        );
                    rows = rows.child(row);
                }
                let remote_section = v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(render_field_label(section_title, cx))
                    .child(rows);
                list_body = list_body.child(remote_section);
            }
            if let Some((tone, msg)) = &panel.notice {
                list_body = list_body.child(render_notice_bar(*tone, msg, cx));
            }

            let any_probing = panel.is_probing();
            let mut refresh_btn = Button::new("refresh-instances-health")
                .accessibility_id("tuka.instances.refresh")
                .accessibility_label("刷新实例连接状态与延时")
                .secondary()
                .disabled(any_probing)
                .tooltip("重新检测本机与远端实例的连通性与延时")
                .on_click(cx.listener(|a, _, _, cx| a.probe_all_instances(cx)));
            if any_probing {
                refresh_btn = refresh_btn
                    .child(Spinner::new().xsmall())
                    .label("检测中…");
            } else {
                refresh_btn = refresh_btn
                    .icon(Icon::new(IconName::RefreshCw).xsmall())
                    .label("刷新状态");
            }

            let list_footer = h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(refresh_btn)
                .child(
                    Button::new("add-direct")
                        .accessibility_id("tuka.instances.add-direct")
                        .primary()
                        .icon(Icon::new(IconName::Plus).xsmall())
                        .label("添加远端实例")
                        .on_click(cx.listener(|a, _, w, cx| {
                            a.edit_instance(None, FormMode::Pair, w, cx)
                        })),
                );

            (list_body.into_any_element(), list_footer.into_any_element())
        };

        overlay_dialog(
            "instance-overlay",
            "tuka.instances.dialog",
            header_title,
            &self.instances_focus,
            620.,
            header,
            body,
            footer,
            cx.listener(|this, _, _, cx| {
                if this.instances.form.is_none() {
                    this.close_instances(cx);
                }
            }),
            cx,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn overlay_dialog(
    id: &'static str,
    a11y_id: &'static str,
    aria_label: &'static str,
    focus: &FocusHandle,
    max_width: f32,
    header: impl IntoElement,
    body: impl IntoElement,
    footer: impl IntoElement,
    on_backdrop_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .id(id)
        .accessibility_id(a11y_id)
        .role(Role::Dialog)
        .aria_label(aria_label)
        .track_focus(focus)
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .child(
            div()
                .absolute()
                .inset_0()
                .bg(gpui::black().opacity(0.52))
                .on_mouse_down(MouseButton::Left, on_backdrop_click),
        )
        .child(
            v_flex()
                .id(named_id(format!("{id}-card")))
                .occlude()
                .w_full()
                .max_w(px(max_width))
                .max_h(px(640.))
                .rounded_xl()
                .border_1()
                .border_color(theme.border)
                .shadow_lg()
                .bg(theme.popover)
                .overflow_hidden()
                .child(header)
                .child(
                    div()
                        .id(named_id(format!("{id}-scroll")))
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scrollbar()
                        .child(div().p_4().child(body)),
                )
                .child(
                    div()
                        .w_full()
                        .px_4()
                        .py_3()
                        .border_t_1()
                        .border_color(theme.border.opacity(0.75))
                        .bg(theme.sidebar.opacity(0.55))
                        .child(footer),
                ),
        )
}

#[cfg(test)]
mod health_ui_tests {
    use super::*;

    #[test]
    fn health_badge_labels_and_tooltips_cover_all_states() {
        let mk = |status, latency_ms, error: Option<&str>| TargetHealth {
            target_key: "k".into(),
            status,
            latency_ms,
            error: error.map(str::to_owned),
        };
        assert_eq!(
            format_health_badge_label(Some(&mk(TargetHealthStatus::Checking, None, None)), false),
            "检测中…"
        );
        assert_eq!(
            format_health_badge_label(Some(&mk(TargetHealthStatus::Online, Some(42), None)), false),
            "在线 · 42ms"
        );
        assert_eq!(
            format_health_badge_label(Some(&mk(TargetHealthStatus::Online, None, None)), false),
            "在线"
        );
        assert_eq!(
            format_health_badge_label(
                Some(&mk(TargetHealthStatus::Offline, None, Some("连接超时"))),
                false
            ),
            "离线"
        );
        assert_eq!(
            format_health_badge_label(
                Some(&mk(TargetHealthStatus::AuthError, Some(12), Some("401"))),
                false
            ),
            "鉴权失败"
        );
        assert_eq!(
            format_health_badge_label(
                Some(&mk(TargetHealthStatus::NeedsAuth, None, Some("缺凭据"))),
                false
            ),
            "需凭据"
        );
        assert_eq!(
            format_health_badge_label(
                Some(&mk(TargetHealthStatus::Disconnected, None, None)),
                true
            ),
            "未连接"
        );
        assert_eq!(format_health_badge_label(None, true), "未连接");
        assert_eq!(format_health_badge_label(None, false), "未检测");

        let online_tip =
            format_health_tooltip(Some(&mk(TargetHealthStatus::Online, Some(19), None)), false);
        assert!(online_tip.contains("19ms"));
        let offline_tip = format_health_tooltip(
            Some(&mk(TargetHealthStatus::Offline, None, Some("实例响应超时"))),
            false,
        );
        assert!(offline_tip.contains("实例响应超时"));
        let ssh_tip = format_health_tooltip(None, true);
        assert!(ssh_tip.contains("SSH"));
    }

    #[test]
    fn instances_health_cache_invalidates_key_mismatch_and_clears_checking_on_cancel() {
        let mut instances = Instances::default();
        instances.health.insert(
            "a".into(),
            TargetHealth {
                target_key: "key-v1".into(),
                status: TargetHealthStatus::Online,
                latency_ms: Some(15),
                error: None,
            },
        );
        instances.health.insert(
            "b".into(),
            TargetHealth {
                target_key: "key-b".into(),
                status: TargetHealthStatus::Checking,
                latency_ms: None,
                error: None,
            },
        );
        assert!(instances.health_for("a", "key-v1").is_some());
        assert!(instances.health_for("a", "key-v2").is_none());

        instances.cancel_probes();
        assert!(instances.health_for("a", "key-v1").is_some());
        assert!(instances.health_for("b", "key-b").is_none());
    }

    #[test]
    fn visible_remote_profiles_excludes_currently_connected_remote() {
        let mk = |id: &str, name: &str| Profile {
            id: id.into(),
            name: name.into(),
            transport: Transport::Direct(format!("https://{id}.example.com")),
            background: Default::default(),
            expected: String::new(),
        };
        let profiles = vec![mk("macmini", "MacMini"), mk("macbook", "MacBook")];

        let local_view: Vec<&str> = visible_remote_profiles(&profiles, None)
            .into_iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(local_view, vec!["macmini", "macbook"]);

        let remote_view: Vec<&str> = visible_remote_profiles(&profiles, Some("macmini"))
            .into_iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(remote_view, vec!["macbook"]);

        let only_current = vec![mk("macmini", "MacMini")];
        assert!(visible_remote_profiles(&only_current, Some("macmini")).is_empty());
    }
}
