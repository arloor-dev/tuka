use super::*;
use crate::{
    target_secrets,
    targets::{self, Profile, Transport},
    window_host,
};
use anyhow::{Result, ensure};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NoticeTone {
    Info,
    Success,
    Warning,
    Danger,
}

#[derive(Default)]
pub(super) struct Instances {
    pub visible: bool,
    profiles: Vec<Profile>,
    form: Option<Form>,
    notice: Option<(NoticeTone, String)>,
    task: Option<tokio::task::AbortHandle>,
    pub restart: bool,
    pub restarting: bool,
    pub refresh: bool,
    pub reload: bool,
    pub callback_pending: bool,
    pub awaiting_receipt: HashSet<u64>,
}

impl Drop for Instances {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort()
        }
    }
}

struct Form {
    prefilled: Option<String>,
    _changes: Vec<Subscription>,
    original: Option<Profile>,
    ssh: bool,
    plain: bool,
    save_token: bool,
    name: Entity<InputState>,
    address: Entity<InputState>,
    port: Entity<InputState>,
    service: Entity<InputState>,
    token: Entity<InputState>,
    pair: Entity<InputState>,
}

impl Form {
    fn needs_plain_http_warning(&self, cx: &App) -> bool {
        if self.ssh {
            return false;
        }
        let raw = self.address.read(cx).value();
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        lower.starts_with("http://") && !crate::http::is_loopback_uri(trimmed)
    }

    fn profile(&self, cx: &App) -> Result<(Profile, String)> {
        let get = |e: &Entity<InputState>| e.read(cx).value().trim().to_owned();
        let name = get(&self.name);
        ensure!(
            !name.is_empty() && name.chars().count() <= 50,
            "请填写实例名称（1–50 字）"
        );
        let address = get(&self.address);
        let token = get(&self.token);
        let transport = if self.ssh {
            let port = get(&self.port);
            Transport::Ssh {
                host: address,
                port: if port.is_empty() {
                    None
                } else {
                    Some(
                        port.parse()
                            .map_err(|_| anyhow::anyhow!("SSH 端口必须为 1–65535 的整数"))?,
                    )
                },
                service: get(&self.service)
                    .parse()
                    .map_err(|_| anyhow::anyhow!("远端服务端口必须为 1–65535 的整数"))?,
            }
        } else {
            let url = targets::normalize(&address)?;
            ensure!(
                self.plain || url.starts_with("https://") || crate::http::is_loopback_uri(&url),
                "非回环 HTTP 会明文发送 Token 和配置，请先勾选下方风险确认，或改用 HTTPS / SSH"
            );
            Transport::Direct(url)
        };
        let mut p = Profile {
            id: targets::id(),
            name,
            transport,
            expected: String::new(),
        };
        if let Some(old) = &self.original {
            ensure!(
                !old.expected.is_empty() || old.transport == p.transport,
                "旧实例无法校验身份，更换地址请添加为新实例"
            );
            p.id = old.id.clone();
            p.expected = old.expected.clone();
            ensure!(
                old.transport == p.transport || !token.is_empty(),
                "更改连接地址或端口后必须重新输入 Token"
            )
        } else {
            ensure!(!token.is_empty(), "请填写实例 Token")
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
        Transport::Direct(url) => url.clone(),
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

fn transport_badge_label(transport: &Transport) -> &'static str {
    match transport {
        Transport::Ssh { .. } => "SSH",
        Transport::Direct(url) if crate::relay_transport::pin(url).is_ok() => "Relay",
        Transport::Direct(_) => "直连",
    }
}

fn transport_icon(transport: &Transport) -> IconName {
    match transport {
        Transport::Ssh { .. } => IconName::Terminal,
        Transport::Direct(_) => IconName::Globe,
    }
}

fn rewrite_form_error(raw: String) -> String {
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
    }

    pub fn defer_unsafe_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.busy_for_close() {
            self.set_banner("请等待保存、上传、重启或消息提交确认完成后再关闭", true, cx);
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

    pub fn show_instances(&mut self, message: Option<String>, cx: &mut Context<Self>) {
        if let Some(t) = self.instances.task.take() {
            t.abort()
        }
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
        cx.notify()
    }

    pub fn close_instances_after_connect(&mut self, cx: &mut Context<Self>) {
        self.banner_message = None;
        if self.instances.visible && self.instances.form.is_none() {
            self.close_instances(cx);
        } else {
            cx.notify();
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
        cx.notify()
    }

    fn return_to_instances_list(&mut self, cx: &mut Context<Self>) {
        if let Some(t) = self.instances.task.take() {
            t.abort()
        }
        self.instances.form = None;
        self.instances.notice = None;
        if let Ok(v) = targets::read() {
            self.instances.profiles = v;
        }
        cx.notify();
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
        ssh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_edit = p.is_some();
        let (mut host, mut port, mut service) = (String::new(), String::new(), "18789".to_owned());
        let mut name = String::new();
        let mut plain = false;
        if let Some(p) = &p {
            name = p.name.clone();
            match &p.transport {
                Transport::Direct(url) => {
                    host = url.clone();
                    plain = host.starts_with("http://") && !crate::http::is_loopback_uri(&host);
                }
                Transport::Ssh {
                    host: h,
                    port: p,
                    service: s,
                } => {
                    host = h.clone();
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
        let mut form = Form {
            prefilled: None,
            _changes: vec![],
            ssh,
            plain,
            save_token: true,
            name: input("例如：上海生产节点、开发机", name, false),
            address: input(
                if ssh {
                    "SSH Host 或 user@host"
                } else {
                    "https://host 或 Relay 完整地址"
                },
                host,
                false,
            ),
            port: input("留空使用 SSH 默认配置", port, false),
            service: input("默认 18789", service, false),
            token: input(token_placeholder, String::new(), true),
            pair: input("粘贴 tuka://connect?... 配对链接", String::new(), false),
            original: p,
        };
        for watched in [&form.address, &form.port, &form.service] {
            form._changes.push(cx.subscribe_in(
                watched,
                window,
                |a, _, event: &InputEvent, w, cx| match event {
                    InputEvent::Change => {
                        if let Some(f) = &mut a.instances.form {
                            if f.prefilled.take().as_deref()
                                == Some(f.address.read(cx).value().as_ref())
                            {
                                cx.notify();
                                return;
                            }
                            if !f.needs_plain_http_warning(cx) {
                                f.plain = false;
                            }
                            if f.original.is_some() {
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
                    InputEvent::Change => cx.notify(),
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
            |a, _, event: &InputEvent, w, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    a.import_pair(w, cx);
                }
            },
        ));
        self.instances.form = Some(form);
        self.instances.notice = None;
        cx.notify()
    }

    fn import_pair(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(f) = &mut self.instances.form else {
            return;
        };
        let raw = f.pair.read(cx).value().to_string();
        if raw.trim().is_empty() {
            self.instances.notice = Some((NoticeTone::Warning, "请先粘贴配对链接".into()));
            cx.notify();
            return;
        }
        match targets::pairing(&raw) {
            Ok((name, url, token)) => {
                f.plain = false;
                f.prefilled = Some(url.clone());
                for (e, v) in [
                    (&f.name, name),
                    (&f.address, url),
                    (&f.token, token),
                    (&f.pair, String::new()),
                ] {
                    e.update(cx, |s, cx| s.set_value(v, w, cx))
                }
                self.instances.notice = Some((
                    NoticeTone::Success,
                    "已从配对链接预填，请核对目标地址后测试连接或保存".into(),
                ));
            }
            Err(_) => {
                self.instances.notice = Some((
                    NoticeTone::Danger,
                    "配对链接格式无效，请检查是否完整复制了 tuka://connect 链接".into(),
                ));
            }
        }
        cx.notify()
    }

    fn submit_instance(&mut self, save: bool, cx: &mut Context<Self>) {
        let Some(f) = &self.instances.form else {
            return;
        };
        let (mut p, token) = match f.profile(cx) {
            Ok(v) => v,
            Err(e) => {
                self.instances.notice = Some((NoticeTone::Danger, e.to_string()));
                return cx.notify();
            }
        };
        if window_host::is_open(&p.id, cx) {
            self.instances.notice =
                Some((NoticeTone::Warning, "请先关闭对应窗口，再修改连接配置".into()));
            return cx.notify();
        }
        let old = f.original.clone();
        let remember = f.save_token;
        let supplied = !token.is_empty();
        if save
            && old
                .as_ref()
                .is_some_and(|o| o.transport == p.transport && o.name != p.name)
            && !supplied
        {
            self.persist_profile(p, cx);
            return;
        }
        let profile = p.clone();
        let job = self.rt.spawn(async move { profile.connect(token).await });
        let task_id = job.id();
        self.instances.task = Some(job.abort_handle());
        self.instances.notice = Some((NoticeTone::Info, "正在验证连接与目标实例能力…".into()));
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
                            if !this.persist_profile(p, cx) {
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
                                if !stored && replace {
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
                                                "凭据仅本次有效，下次连接需重新输入 Token".into(),
                                            ));
                                            cx.notify()
                                        }
                                        window_host::open(api, cx)
                                    });
                                }
                            })
                            .detach()
                        } else {
                            this.instances.notice = Some((NoticeTone::Success, summary));
                        }
                    }
                    Ok(Err(e)) => {
                        this.instances.notice =
                            Some((NoticeTone::Danger, rewrite_form_error(e.to_string())));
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

    fn persist_profile(&mut self, p: Profile, cx: &mut Context<Self>) -> bool {
        let original = self
            .instances
            .form
            .as_ref()
            .and_then(|f| f.original.clone());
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
            window_host::disconnect(&original.id, cx);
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
        let entity = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let entity = entity.clone();
            let profile = p.clone();
            alert
                .title(format!("删除实例「{name}」？"))
                .description(
                    "将永久移除该实例在本机保存的凭据、窗口偏好、草稿与暂停队列，不会删除远端服务器上的任何数据。",
                )
                .confirm()
                .ok_text("删除实例")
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
        let result = targets::read().and_then(|mut all| {
            ensure!(all.iter().any(|current| current == p), "连接已变更");
            all.retain(|q| q.id != p.id);
            target_secrets::remove(&p.credential_key())?;
            if p.prefs().exists() {
                std::fs::remove_file(p.prefs())?
            }
            targets::save(&all)
        });
        if result.is_ok() {
            window_host::forget(&p.id, cx);
            window_host::refresh_tray(cx);
            self.show_instances(None, cx);
            self.instances.notice = Some((
                NoticeTone::Success,
                format!("已移除实例「{}」的本机配置", p.name),
            ));
            cx.notify();
        } else {
            self.instances.notice = Some((
                NoticeTone::Danger,
                "无法删除，请检查系统凭据库和文件权限".into(),
            ));
            cx.notify()
        }
    }

    pub(super) fn request_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label = self.api.label();
        let entity = cx.weak_entity();
        window.open_alert_dialog(cx, move |a, _, _| {
            let entity = entity.clone();
            a.title(format!("重启「{label}」引擎？"))
                .description("将短暂断开该实例所有客户端。运行中或等待答复时不会强制重启。")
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
                if f.ssh {
                    "编辑 SSH 实例"
                } else {
                    "编辑 HTTP(S) / Relay 实例"
                },
                true,
            ),
            Some(f) => (
                if f.ssh {
                    "添加 SSH 实例"
                } else {
                    "添加 HTTP(S) / Relay 实例"
                },
                true,
            ),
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
            let show_plain_warning = f.needs_plain_http_warning(cx) || f.plain;
            let mut form_body = v_flex().w_full().gap_3().child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if f.ssh {
                        "通过系统 OpenSSH 建立本地加密转发，自动复用已有密钥、SSH Agent 与已验证主机。"
                    } else {
                        "直连局域网 / HTTPS 实例或通过 tuka-relay 访问，请核对目标地址再保存。"
                    }),
            );

            if !f.ssh && f.original.is_none() {
                form_body = form_body.child(
                    v_flex()
                        .gap_1()
                        .p_3()
                        .rounded_lg()
                        .border_1()
                        .border_color(card_border)
                        .bg(theme.sidebar)
                        .child(render_field_label("快速导入配对链接（可选）", cx))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().min_w_0().child(Input::new(&f.pair)))
                                .child(
                                    Button::new("import-pair")
                                        .accessibility_id("tuka.instances.form.import-pair")
                                        .accessibility_label("从配对链接预填表单")
                                        .secondary()
                                        .label("预填")
                                        .on_click(cx.listener(|a, _, w, cx| a.import_pair(w, cx))),
                                ),
                        ),
                );
            }

            form_body = form_body
                .child(
                    v_flex()
                        .gap_1()
                        .child(render_field_label("实例名称", cx))
                        .child(Input::new(&f.name)),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(render_field_label(
                            if f.ssh {
                                "SSH 主机（Host 或 user@host）"
                            } else {
                                "连接地址（HTTP/HTTPS 或 Relay URL）"
                            },
                            cx,
                        ))
                        .child(Input::new(&f.address)),
                );

            if f.ssh {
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
                                .child(Input::new(&f.port)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .child(render_field_label("远端 tukad 端口", cx))
                                .child(Input::new(&f.service)),
                        ),
                );
            } else if show_plain_warning {
                form_body = form_body.child(render_checkbox_row(
                    "plain-http",
                    f.plain,
                    "确认使用非回环 HTTP 明文传输（不推荐）",
                    Some("该地址非本机回环且未加密，Token、消息与配置将以明文经过网络。建议优先使用 HTTPS 或 SSH。"),
                    true,
                    |a: &mut Self, _, cx| {
                        if let Some(f) = &mut a.instances.form {
                            f.plain = !f.plain;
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
                        )),
                )
                .child(render_checkbox_row(
                    "remember",
                    f.save_token,
                    if f.save_token {
                        "保存 Token 到系统凭据库"
                    } else {
                        "仅本次会话使用（不写入系统凭据库）"
                    },
                    Some("普通 Token 持有人可管理整个实例（含模型设置与重启），如曾外借请及时轮换。"),
                    false,
                    |a: &mut Self, _, cx| {
                        if let Some(f) = &mut a.instances.form {
                            f.save_token = !f.save_token;
                        }
                        cx.notify();
                    },
                    cx,
                ));

            if let Some((tone, msg)) = &panel.notice {
                form_body = form_body.child(render_notice_bar(*tone, msg, cx));
            }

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
                        .child(
                            Button::new("test-profile")
                                .accessibility_id("tuka.instances.form.test")
                                .accessibility_label("测试实例连接")
                                .secondary()
                                .disabled(busy)
                                .label("测试连接")
                                .on_click(cx.listener(|a, _, _, cx| a.submit_instance(false, cx))),
                        )
                        .child(
                            Button::new("save-profile")
                                .accessibility_id("tuka.instances.form.save")
                                .accessibility_label("保存实例并打开窗口")
                                .primary()
                                .disabled(busy)
                                .label(if busy { "验证中…" } else { "保存并打开" })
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

                let mut summary_card = v_flex()
                    .w_full()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(if !online {
                        theme.danger.opacity(0.32)
                    } else if panel.restart {
                        theme.warning.opacity(0.35)
                    } else {
                        theme.primary.opacity(0.28)
                    })
                    .bg(if !online {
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
                                    .gap_2()
                                    .child(
                                        div()
                                            .size(px(8.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(if !online {
                                                theme.danger
                                            } else if panel.restart || panel.restarting {
                                                theme.warning
                                            } else {
                                                theme.success
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_semibold()
                                            .text_color(theme.foreground)
                                            .truncate()
                                            .child(r.profile.name.clone()),
                                    )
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
                                    ),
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
            let local_current = self.api.remote.is_none();
            let local_open = window_host::is_window_open("local", cx);
            list_body = list_body.child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(render_field_label("本机实例", cx))
                    .child(
                        h_flex()
                            .id("local-instance-row")
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .px_3()
                            .py_2p5()
                            .rounded_lg()
                            .border_1()
                            .border_color(if local_current {
                                theme.primary.opacity(0.32)
                            } else {
                                card_border
                            })
                            .bg(if local_current {
                                theme.primary.opacity(0.05)
                            } else {
                                theme.sidebar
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
                                            .text_color(if local_current {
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
                                                div()
                                                    .text_sm()
                                                    .font_medium()
                                                    .text_color(theme.foreground)
                                                    .child("本机"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child("本地内置引擎 · 自动托管"),
                                            ),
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
                                Button::new("local-instance")
                                    .accessibility_id("tuka.instances.local.open")
                                    .accessibility_label(if local_open {
                                        "切换到本机窗口"
                                    } else {
                                        "打开本机窗口"
                                    })
                                    .small()
                                    .secondary()
                                    .label(if local_open { "切换窗口" } else { "打开本机" })
                                    .on_click(cx.listener(|a, _, _, cx| {
                                        a.close_instances(cx);
                                        window_host::local(cx)
                                    }))
                                    .into_any_element()
                            }),
                    ),
            );

            // 3. Remote instances list
            let mut remote_section = v_flex().w_full().gap_1p5().child(render_field_label(
                if panel.profiles.is_empty() {
                    "远端实例"
                } else {
                    "已保存的远端实例"
                },
                cx,
            ));

            if panel.profiles.is_empty() {
                remote_section = remote_section.child(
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
                                .child("尚未添加远端实例，点击右下角添加 HTTP(S) / Relay 或 SSH 连接。"),
                        ),
                );
            } else {
                let mut rows = v_flex()
                    .id("remote-instances-list")
                    .role(Role::List)
                    .aria_label("已保存的远端实例列表")
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.sidebar)
                    .overflow_hidden();

                let total = panel.profiles.len();
                for (i, p) in panel.profiles.iter().enumerate() {
                    let q = p.clone();
                    let edit = p.clone();
                    let del = p.clone();
                    let is_current = self.api.remote_id() == p.id;
                    let is_window_open = window_host::is_window_open(&p.id, cx);
                    let is_dialing = window_host::is_dialing(&p.id, cx);
                    let open_or_dialing = window_host::is_open(&p.id, cx);
                    let addr = format_transport_address(&p.transport);
                    let badge = transport_badge_label(&p.transport);
                    let icon = transport_icon(&p.transport);

                    let action_btn = if is_current {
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
                    } else if is_dialing {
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
                            .into_any_element()
                    } else {
                        Button::new(("open-instance", i))
                            .accessibility_id(format!("tuka.instances.item.{i}.open"))
                            .accessibility_label(if is_window_open {
                                format!("切换到 {} 窗口", p.name)
                            } else {
                                format!("连接 {}", p.name)
                            })
                            .small()
                            .secondary()
                            .label(if is_window_open { "切换窗口" } else { "连接" })
                            .on_click(cx.listener(move |a, _, _, cx| {
                                if is_window_open {
                                    a.close_instances(cx);
                                }
                                let profile = q.clone();
                                // The connection updates this view, so wait for the listener to release it.
                                cx.defer(move |cx| window_host::connect(profile, cx));
                            }))
                            .into_any_element()
                    };

                    let row = h_flex()
                        .id(("instance-row", i))
                        .role(Role::ListItem)
                        .aria_position_in_set(i + 1)
                        .aria_size_of_set(total)
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_3()
                        .py_2p5()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(theme.border.opacity(0.65))
                        })
                        .when(is_current, |r| r.bg(theme.primary.opacity(0.05)))
                        .when(!is_current, |r| {
                            r.hover(|s| s.bg(theme.secondary.opacity(0.45)))
                        })
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_2p5()
                                .child(Icon::new(icon).small().text_color(if is_current {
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
                                                        .bg(theme.secondary)
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child(badge),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_color(theme.muted_foreground)
                                                .truncate()
                                                .child(addr),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .child(action_btn)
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
                                            a.edit_instance(
                                                Some(edit.clone()),
                                                matches!(edit.transport, Transport::Ssh { .. }),
                                                w,
                                                cx,
                                            )
                                        })),
                                )
                                .child(
                                    Button::new(("delete-instance", i))
                                        .accessibility_id(format!("tuka.instances.item.{i}.delete"))
                                        .accessibility_label(format!("删除 {}", p.name))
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
                                            "删除本机配置"
                                        })
                                        .on_click(cx.listener(move |a, _, w, cx| {
                                            a.confirm_delete_instance(del.clone(), w, cx)
                                        })),
                                ),
                        );
                    rows = rows.child(row);
                }
                remote_section = remote_section.child(rows);
            }

            list_body = list_body.child(remote_section);
            if let Some((tone, msg)) = &panel.notice {
                list_body = list_body.child(render_notice_bar(*tone, msg, cx));
            }

            let list_footer = h_flex()
                .w_full()
                .items_center()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("add-ssh")
                        .accessibility_id("tuka.instances.add-ssh")
                        .accessibility_label("添加 SSH 远端实例")
                        .secondary()
                        .icon(Icon::new(IconName::Plus).xsmall())
                        .label("添加 SSH")
                        .on_click(cx.listener(|a, _, w, cx| a.edit_instance(None, true, w, cx))),
                )
                .child(
                    Button::new("add-direct")
                        .accessibility_id("tuka.instances.add-direct")
                        .accessibility_label("添加 HTTP(S) 或 Relay 远端实例")
                        .primary()
                        .icon(Icon::new(IconName::Plus).xsmall())
                        .label("添加 HTTP(S) / Relay")
                        .on_click(cx.listener(|a, _, w, cx| a.edit_instance(None, false, w, cx))),
                );

            (list_body.into_any_element(), list_footer.into_any_element())
        };

        overlay_dialog(
            "instance-overlay",
            "tuka.instances.dialog",
            header_title,
            &self.instances_focus,
            560.,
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
