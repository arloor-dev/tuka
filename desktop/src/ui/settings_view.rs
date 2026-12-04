use crate::api::types::*;
use crate::ui::a11y::{a11y_alert, a11y_heading, a11y_label, a11y_status, named_id};
use gpui::{
    AnyElement, App, AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled,
    Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputContentType, InputState, Textarea, TextareaState};
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme, Sizable as _, StyledExt, h_flex, v_flex};
use gpui_kit_assets::IconName;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    Models,
    Feishu,
    Skills,
    Schedules,
    Memory,
    Workspace,
}

impl SettingsTab {
    pub fn all() -> &'static [SettingsTab] {
        &[
            SettingsTab::Models,
            SettingsTab::Feishu,
            SettingsTab::Skills,
            SettingsTab::Schedules,
            SettingsTab::Memory,
            SettingsTab::Workspace,
        ]
    }

    pub fn label(self) -> &'static str {
        match self {
            SettingsTab::Models => "模型与密钥",
            SettingsTab::Feishu => "飞书长连接",
            SettingsTab::Skills => "自定义技能",
            SettingsTab::Schedules => "定时任务",
            SettingsTab::Memory => "长期记忆",
            SettingsTab::Workspace => "工作区与存储",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            SettingsTab::Models => "models",
            SettingsTab::Feishu => "feishu",
            SettingsTab::Skills => "skills",
            SettingsTab::Schedules => "schedules",
            SettingsTab::Memory => "memory",
            SettingsTab::Workspace => "workspace",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            SettingsTab::Models => IconName::Cpu,
            SettingsTab::Feishu => IconName::MessageSquare,
            SettingsTab::Skills => IconName::SlidersHorizontal,
            SettingsTab::Schedules => IconName::Clock,
            SettingsTab::Memory => IconName::Brain,
            SettingsTab::Workspace => IconName::Folder,
        }
    }
}

pub struct SettingsInputs {
    pub deepseek_key: Entity<InputState>,
    pub deepseek_base: Entity<InputState>,
    pub deepseek_model: Entity<InputState>,
    pub openai_key: Entity<InputState>,
    pub openai_base: Entity<InputState>,
    pub openai_model: Entity<InputState>,
    pub grok_key: Entity<InputState>,
    pub grok_base: Entity<InputState>,
    pub grok_model: Entity<InputState>,
    pub gemini_key: Entity<InputState>,
    pub gemini_model: Entity<InputState>,
    pub gemini_project: Entity<InputState>,
    pub gemini_location: Entity<InputState>,
    pub gemini_credentials_file: Entity<InputState>,
    pub gemini_base: Entity<InputState>,

    pub feishu_app_id: Entity<InputState>,
    pub feishu_app_secret: Entity<InputState>,
    pub feishu_pairing_code: Entity<InputState>,
    pub feishu_allowed_groups: Entity<InputState>,

    pub sched_name: Entity<InputState>,
    pub sched_time: Entity<InputState>,
    pub sched_prompt: Entity<TextareaState>,

    pub memory_editor: Entity<TextareaState>,
}

impl SettingsInputs {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            deepseek_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("留空保持现有密钥")
            }),
            deepseek_base: cx
                .new(|cx| InputState::new(window, cx).placeholder("https://api.deepseek.com")),
            deepseek_model: cx
                .new(|cx| InputState::new(window, cx).placeholder("deepseek-v4-flash")),
            openai_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("留空保持现有密钥")
            }),
            openai_base: cx
                .new(|cx| InputState::new(window, cx).placeholder("https://api.openai.com/v1")),
            openai_model: cx.new(|cx| InputState::new(window, cx).placeholder("gpt-5.6-terra")),
            grok_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("留空保持现有密钥")
            }),
            grok_base: cx.new(|cx| InputState::new(window, cx).placeholder("https://api.x.ai/v1")),
            grok_model: cx.new(|cx| InputState::new(window, cx).placeholder("grok-4.6")),
            gemini_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Vertex AI API Key（留空保持现有密钥或走 GCP 项目凭证）")
            }),
            gemini_model: cx
                .new(|cx| InputState::new(window, cx).placeholder("gemini-4-hydrogen")),
            gemini_project: cx
                .new(|cx| InputState::new(window, cx).placeholder("GCP Project ID（使用 ADC/服务账号时填写）")),
            gemini_location: cx
                .new(|cx| InputState::new(window, cx).placeholder("global")),
            gemini_credentials_file: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("服务账号 JSON 路径（留空自动使用本机 gcloud ADC）")
            }),
            gemini_base: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("可选：自定义 Vertex AI Base URL（留空按 Location 自动推导）")
            }),

            feishu_app_id: cx.new(|cx| InputState::new(window, cx).placeholder("cli_xxxxxxxx")),
            feishu_app_secret: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("留空保持现有 Secret")
            }),
            feishu_pairing_code: cx.new(|cx| {
                InputState::new(window, cx).placeholder("输入飞书 /bind 返回的 6 位配对码")
            }),
            feishu_allowed_groups: cx.new(|cx| {
                InputState::new(window, cx).placeholder("逗号分隔群 chat_id（留空默认禁用群聊）")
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
                    .placeholder("输入定时任务指令...")
            }),

            memory_editor: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(10, 20)
                    .placeholder("选择左侧记忆文件进行编辑...")
            }),
        }
    }

    pub fn hydrate_from(&self, settings: &PublicSettings, window: &mut Window, cx: &mut App) {
        self.deepseek_base.update(cx, |s, cx| {
            s.set_value(settings.deepseek.base_url.clone(), window, cx)
        });
        self.deepseek_model.update(cx, |s, cx| {
            s.set_value(settings.deepseek.model.clone(), window, cx)
        });
        self.openai_base.update(cx, |s, cx| {
            s.set_value(settings.openai.base_url.clone(), window, cx)
        });
        self.openai_model.update(cx, |s, cx| {
            s.set_value(settings.openai.model.clone(), window, cx)
        });
        self.grok_base.update(cx, |s, cx| {
            s.set_value(settings.grok.base_url.clone(), window, cx)
        });
        self.grok_model.update(cx, |s, cx| {
            s.set_value(settings.grok.model.clone(), window, cx)
        });
        self.gemini_model.update(cx, |s, cx| {
            s.set_value(settings.gemini.model.clone(), window, cx)
        });
        self.gemini_project.update(cx, |s, cx| {
            s.set_value(settings.gemini.project.clone(), window, cx)
        });
        self.gemini_location.update(cx, |s, cx| {
            s.set_value(settings.gemini.location.clone(), window, cx)
        });
        self.gemini_credentials_file.update(cx, |s, cx| {
            s.set_value(settings.gemini.credentials_file.clone(), window, cx)
        });
        self.gemini_base.update(cx, |s, cx| {
            s.set_value(settings.gemini.base_url.clone(), window, cx)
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
}

pub fn render_section_card(id: &str, title: &str, subtitle: &str, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    v_flex()
        .id(named_id(format!("settings-card:{id}")))
        .accessibility_id(format!("tuka.settings.{id}"))
        .role(Role::Region)
        .aria_label(title.to_string())
        .aria_description(subtitle.to_string())
        .w_full()
        .rounded(px(14.))
        .border_1()
        .border_color(crate::ui::theme::subtle_card_border(is_dark))
        .bg(theme.popover)
        .shadow_xs()
        .p_5()
        .gap_4()
        .child(
            v_flex()
                .pb_3()
                .border_b_1()
                .border_color(theme.border.opacity(0.7))
                .gap_1()
                .child(
                    a11y_heading(
                        named_id(format!("settings-card:{id}:title")),
                        2,
                        title.to_string(),
                    )
                    .text_base()
                    .font_semibold()
                    .text_color(theme.foreground),
                )
                .child(
                    a11y_label(
                        named_id(format!("settings-card:{id}:subtitle")),
                        subtitle.to_string(),
                    )
                    .text_size(px(13.5))
                    .text_color(theme.muted_foreground),
                ),
        )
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
        input = input.content_type(ct);
    }
    v_flex()
        .gap_1()
        .flex_1()
        .child(
            a11y_label(
                named_id(format!("settings-field:{id}:label")),
                label.to_string(),
            )
            .text_size(px(13.))
            .font_medium()
            .text_color(theme.muted_foreground),
        )
        .child(input)
        .into_any_element()
}

pub fn render_models_panel<T: 'static>(
    settings: &PublicSettings,
    inputs: &SettingsInputs,
    selected_default_model: &str,
    cx: &mut Context<T>,
    on_select_default: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
    on_save: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let mut default_bar = h_flex()
        .id("default-model-group")
        .accessibility_id("tuka.settings.models.default-group")
        .role(Role::Group)
        .aria_label("默认对话模型选择")
        .p_1()
        .gap_1()
        .rounded(px(10.))
        .bg(theme.muted)
        .border_1()
        .border_color(crate::ui::theme::subtle_card_border(is_dark))
        .items_center();
    for prov in ["deepseek", "openai", "grok", "gemini"] {
        let active = selected_default_model == prov;
        let prov_s = prov.to_string();
        let mut btn = Button::new(named_id(SharedString::from(format!("dm:{prov}"))))
            .accessibility_id(format!("tuka.settings.models.default.{prov}"))
            .accessibility_label(format!("默认模型 {prov}"))
            .toggled(active)
            .small()
            .rounded_md()
            .label(prov);
        btn = if active {
            btn.primary()
        } else {
            btn.ghost()
        };
        default_bar = default_bar.child(btn.on_click(cx.listener(move |this, _, window, cx| {
            on_select_default(this, prov_s.clone(), window, cx);
        })));
    }

    let ds_hint = if settings.deepseek.has_api_key {
        format!("已配置 ({})", settings.deepseek.api_key_masked)
    } else {
        "未配置".into()
    };
    let oa_hint = if settings.openai.has_api_key {
        format!("已配置 ({})", settings.openai.api_key_masked)
    } else {
        "未配置".into()
    };
    let gr_hint = if settings.grok.has_api_key {
        format!("已配置 ({})", settings.grok.api_key_masked)
    } else {
        "未配置".into()
    };
    let gm_hint = if settings.gemini.has_api_key {
        format!("已配置 API Key ({})", settings.gemini.api_key_masked)
    } else if !settings.gemini.project.trim().is_empty() {
        let loc = if settings.gemini.location.trim().is_empty() {
            "global"
        } else {
            settings.gemini.location.trim()
        };
        format!("已配置 GCP 项目 ({} · {})", settings.gemini.project.trim(), loc)
    } else if !settings.gemini.credentials_file.trim().is_empty() {
        "已配置服务账号 JSON".into()
    } else if !settings.gemini.base_url.trim().is_empty() {
        "已配置自定义端点".into()
    } else {
        "未配置".into()
    };

    v_flex()
        .w_full()
        .gap_4()
        .child(
            render_section_card(
                "models.default",
                "默认对话模型",
                "决定桌面端新建会话、飞书新会话与定时任务的默认模型。",
                cx,
            )
            .child(default_bar),
        )
        .child(
            render_section_card(
                "models.deepseek",
                "DeepSeek",
                &format!("状态：{ds_hint} · 密钥保存在本机"),
                cx,
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(render_labeled_input(
                        "models.deepseek.key",
                        "API Key",
                        "DeepSeek API Key",
                        &inputs.deepseek_key,
                        Some(InputContentType::Password),
                        cx,
                    ))
                    .child(render_labeled_input(
                        "models.deepseek.model",
                        "模型名",
                        "DeepSeek 模型名",
                        &inputs.deepseek_model,
                        None,
                        cx,
                    )),
            )
            .child(render_labeled_input(
                "models.deepseek.base",
                "Base URL",
                "DeepSeek Base URL",
                &inputs.deepseek_base,
                Some(InputContentType::Url),
                cx,
            )),
        )
        .child(
            render_section_card(
                "models.openai",
                "OpenAI (Responses API)",
                &format!("状态：{oa_hint}"),
                cx,
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(render_labeled_input(
                        "models.openai.key",
                        "API Key",
                        "OpenAI API Key",
                        &inputs.openai_key,
                        Some(InputContentType::Password),
                        cx,
                    ))
                    .child(render_labeled_input(
                        "models.openai.model",
                        "模型名",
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
            )),
        )
        .child(
            render_section_card(
                "models.grok",
                "Grok (Responses API)",
                &format!("状态：{gr_hint}"),
                cx,
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(render_labeled_input(
                        "models.grok.key",
                        "API Key",
                        "Grok API Key",
                        &inputs.grok_key,
                        Some(InputContentType::Password),
                        cx,
                    ))
                    .child(render_labeled_input(
                        "models.grok.model",
                        "模型名",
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
            )),
        )
        .child(
            render_section_card(
                "models.gemini",
                "Gemini (GCP Vertex AI)",
                &format!("状态：{gm_hint} · 填写 Vertex AI API Key，或填写 GCP Project ID 配合本机 gcloud ADC / 服务账号 JSON"),
                cx,
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(render_labeled_input(
                        "models.gemini.key",
                        "Vertex AI API Key（可选）",
                        "Gemini Vertex AI API Key",
                        &inputs.gemini_key,
                        Some(InputContentType::Password),
                        cx,
                    ))
                    .child(render_labeled_input(
                        "models.gemini.model",
                        "模型名",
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
                    .child(render_labeled_input(
                        "models.gemini.credentials-file",
                        "服务账号 / ADC JSON 路径（可选）",
                        "GCP Credentials JSON 文件路径",
                        &inputs.gemini_credentials_file,
                        None,
                        cx,
                    ))
                    .child(render_labeled_input(
                        "models.gemini.base",
                        "Base URL（可选）",
                        "Gemini Vertex AI Base URL",
                        &inputs.gemini_base,
                        Some(InputContentType::Url),
                        cx,
                    )),
            ),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    a11y_label("models-save-hint", "保存后自动应用配置，可能需要几秒钟")
                        .text_xs()
                        .text_color(theme.muted_foreground),
                )
                .child(
                    Button::new("save-models-btn")
                        .accessibility_id("tuka.settings.models.save")
                        .accessibility_label("保存模型配置并生效")
                        .primary()
                        .label("保存并生效")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_save(this, window, cx);
                        })),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_feishu_panel<T: 'static>(
    settings: &PublicSettings,
    status: &FeishuRuntimeStatus,
    bind: &FeishuBindStatus,
    inputs: &SettingsInputs,
    allow_unbound_dm: bool,
    cx: &mut Context<T>,
    on_toggle_unbound: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_save_creds: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_confirm_code: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
    on_unbind: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let (conn_label, conn_spoken) = match status.state.as_str() {
        "connected" => ("● 长连接在线 (WebSocket)", "长连接在线，WebSocket 已连接"),
        "connecting" | "reconnecting" => ("◐ 正在连接飞书长连接...", "正在连接飞书长连接"),
        "error" => ("✕ 连接异常", "飞书长连接异常"),
        "disabled" | "" => (
            "○ 未启用（请填写 AppID 与 AppSecret）",
            "飞书长连接未启用，请填写 App ID 与 App Secret",
        ),
        other => (other, other),
    };

    let mut bind_card = render_section_card(
        "feishu.pairing",
        "飞书账号安全配对（6 位配对码）",
        "为保护本机 Shell 与文件工具，未配对的飞书私聊默认拒绝执行。请在飞书私聊机器人发送 /bind 获取 6 位配对码后在此确认。",
        cx,
    );

    if bind.bound {
        bind_card = bind_card.child(
            h_flex()
                .id("feishu-bound-status")
                .accessibility_id("tuka.settings.feishu.bound")
                .role(Role::Status)
                .aria_label(format!("已绑定飞书账号，OpenID {}", bind.open_id))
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
                            a11y_label("feishu-bound-openid", format!("OpenID: {}", bind.open_id))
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
                            cx.listener(move |this, _, window, cx| on_unbind(this, window, cx)),
                        ),
                ),
        );
    } else {
        let code_input = inputs.feishu_pairing_code.clone();
        bind_card = bind_card.child(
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
                        .label("确认配对")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let code = code_input.read(cx).value().to_string();
                            on_confirm_code(this, code, window, cx);
                        })),
                ),
        );

        if !bind.pending.is_empty() {
            let pending_count = bind.pending.len();
            let mut pending_list = v_flex()
                .id("feishu-pending-list")
                .accessibility_id("tuka.settings.feishu.pending-list")
                .role(Role::List)
                .aria_label("待确认飞书配对请求")
                .gap_1p5()
                .pt_1();
            for (idx, p) in bind.pending.iter().enumerate() {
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
                                    on_confirm_code(this, code_val.clone(), window, cx);
                                })),
                        ),
                );
            }
            bind_card = bind_card.child(pending_list);
        }
    }

    let secret_hint = if settings.feishu.has_app_secret {
        format!("AppSecret 已配置 ({})", settings.feishu.app_secret_masked)
    } else {
        "AppSecret 未配置".into()
    };

    let mut status_card = v_flex()
        .id("settings-card:feishu.status")
        .accessibility_id("tuka.settings.feishu.status")
        .role(Role::Region)
        .aria_label("连接状态")
        .w_full()
        .rounded_xl()
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .p_5()
        .gap_4()
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    a11y_heading("settings-card:feishu.status:title", 2, "连接状态")
                        .text_sm()
                        .font_semibold()
                        .text_color(theme.foreground),
                )
                .child(
                    a11y_status("feishu-conn-status", conn_spoken, conn_label)
                        .accessibility_id("tuka.settings.feishu.conn-status")
                        .text_xs()
                        .text_color(theme.muted_foreground),
                ),
        );
    if !status.error.is_empty() {
        status_card = status_card.child(
            a11y_alert("feishu-conn-error", status.error.clone())
                .accessibility_id("tuka.settings.feishu.error")
                .text_xs()
                .text_color(theme.danger),
        );
    }

    v_flex()
        .w_full()
        .gap_4()
        .child(status_card)
        .child(bind_card)
        .child(
            render_section_card(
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
                            "允许未配对飞书私聊直接访问（不推荐，默认关闭）",
                        )
                        .text_xs()
                        .text_color(theme.muted_foreground),
                    )
                    .child(
                        Switch::new("feishu-allow-unbound")
                            .accessibility_label("允许未配对飞书私聊直接访问（不推荐，默认关闭）")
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
                        .on_click(
                            cx.listener(move |this, _, window, cx| on_save_creds(this, window, cx)),
                        ),
                ),
            ),
        )
        .into_any_element()
}

pub fn render_skills_panel<T: 'static>(
    skills: &[SkillMetadataView],
    data_dir: &str,
    cx: &mut Context<T>,
    on_import_dir: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_open_dir: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
    on_delete_skill: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let user_skills_root = std::path::PathBuf::from(data_dir)
        .join("skills")
        .join("user")
        .to_string_lossy()
        .to_string();
    let root_for_open = user_skills_root.clone();
    let fm_name = if cfg!(target_os = "windows") {
        "资源管理器"
    } else if cfg!(target_os = "macos") {
        "Finder"
    } else {
        "文件管理器"
    };

    let mut card = render_section_card(
        "skills.local",
        "本地自定义技能（目录直存）",
        &format!("无需 MySQL 与对象存储，所有技能直接存储在 {user_skills_root}，按名称排序保证 Prompt 缓存稳定。"),
        cx,
    )
    .child(
        h_flex()
            .gap_2()
            .child(
                Button::new("skill-import-dir")
                    .accessibility_id("tuka.settings.skills.import")
                    .accessibility_label("从本地文件夹导入技能")
                    .primary()
                    .small()
                    .label("从本地文件夹导入 Skill")
                    .on_click(cx.listener(move |this, _, window, cx| on_import_dir(this, window, cx))),
            )
            .child(
                Button::new("skill-open-root")
                    .accessibility_id("tuka.settings.skills.open-root")
                    .accessibility_label(format!("在 {fm_name} 中打开技能目录"))
                    .secondary()
                    .small()
                    .label(format!("在 {fm_name} 中打开技能目录"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_open_dir(this, root_for_open.clone(), window, cx);
                    })),
            ),
    );

    if skills.is_empty() {
        let empty_msg = "尚未安装自定义技能（内置技能 agent-browser 已自动加载）。";
        card = card.child(
            a11y_status("skills-empty", empty_msg, empty_msg)
                .py_4()
                .text_xs()
                .text_color(theme.muted_foreground),
        );
    } else {
        let skill_count = skills.len();
        let mut skills_list = v_flex()
            .id("skills-list")
            .accessibility_id("tuka.settings.skills.list")
            .role(Role::List)
            .aria_label("已安装的自定义技能列表")
            .gap_2();
        for (idx, skill) in skills.iter().enumerate() {
            let dir = skill.directory.clone();
            let name_del = skill.name.clone();
            let skill_title = format!("{}（{} 个资源文件）", skill.name, skill.resource_count);
            skills_list = skills_list.child(
                h_flex()
                    .id(named_id(format!("skill-item:{idx}")))
                    .role(Role::ListItem)
                    .aria_position_in_set(idx + 1)
                    .aria_size_of_set(skill_count)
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
                                    named_id(format!("skill-item:{idx}:title")),
                                    skill_title,
                                )
                                .text_sm()
                                .font_semibold(),
                            )
                            .child(
                                a11y_label(
                                    named_id(format!("skill-item:{idx}:desc")),
                                    skill.description.clone(),
                                )
                                .text_xs()
                                .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new(named_id(SharedString::from(format!("sk-open:{idx}"))))
                                    .accessibility_id(format!("tuka.settings.skills.{idx}.open"))
                                    .accessibility_label(format!("打开技能 {} 的目录", skill.name))
                                    .ghost()
                                    .xsmall()
                                    .label("打开目录")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_open_dir(this, dir.clone(), window, cx);
                                    })),
                            )
                            .child(
                                Button::new(named_id(SharedString::from(format!("sk-del:{idx}"))))
                                    .accessibility_id(format!("tuka.settings.skills.{idx}.delete"))
                                    .accessibility_label(format!("删除技能 {}", skill.name))
                                    .danger()
                                    .xsmall()
                                    .label("删除")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_delete_skill(this, name_del.clone(), window, cx);
                                    })),
                            ),
                    ),
            );
        }
        card = card.child(skills_list);
    }

    v_flex().w_full().gap_4().child(card).into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_schedules_panel<T: 'static>(
    schedules: &[ScheduleView],
    inputs: &SettingsInputs,
    draft_kind: &str,
    cx: &mut Context<T>,
    on_pick_kind: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
    on_create: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_run_now: impl Fn(&mut T, i64, &mut Window, &mut Context<T>) + Copy + 'static,
    on_open_session: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
    on_delete: impl Fn(&mut T, i64, &mut Window, &mut Context<T>) + Copy + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let mut kind_bar = h_flex()
        .id("schedule-kind-group")
        .accessibility_id("tuka.settings.schedules.kind-group")
        .role(Role::Group)
        .aria_label("定时执行频率")
        .p_1()
        .gap_1()
        .rounded(px(10.))
        .bg(theme.muted)
        .border_1()
        .border_color(crate::ui::theme::subtle_card_border(is_dark))
        .items_center();
    for (k, label) in [
        ("daily", "每天"),
        ("weekdays", "工作日"),
        ("weekly", "每周一"),
    ] {
        let ks = k.to_string();
        let active = draft_kind == k;
        let mut btn = Button::new(named_id(SharedString::from(format!("skind:{k}"))))
            .accessibility_id(format!("tuka.settings.schedules.kind.{k}"))
            .accessibility_label(format!("执行频率：{label}"))
            .toggled(active)
            .xsmall()
            .rounded_md()
            .label(label);
        btn = if active {
            btn.primary()
        } else {
            btn.ghost()
        };
        kind_bar = kind_bar.child(btn.on_click(cx.listener(move |this, _, window, cx| {
            on_pick_kind(this, ks.clone(), window, cx);
        })));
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
pub fn render_memory_panel<T: 'static>(
    memory_enabled: bool,
    entries: &[MemoryEntryView],
    selected_path: &str,
    inputs: &SettingsInputs,
    cx: &mut Context<T>,
    on_toggle_enabled: impl Fn(&mut T, bool, &mut Window, &mut Context<T>) + 'static,
    on_select_entry: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
    on_save_entry: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_delete_entry: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let toggle_card = render_section_card(
        "memory.toggle",
        "本地长期记忆（Markdown notes/）",
        "记忆以纯本地 Markdown 文件存储于受保护的 memory/ 目录，桌面端与已绑定飞书私聊跨通道共享。",
        cx,
    )
    .child(
        h_flex()
            .justify_between()
            .items_center()
            .child(a11y_label("memory-enabled-label", "启用长期记忆与后台提炼").text_sm())
            .child(
                Switch::new("memory-enabled-switch")
                    .accessibility_label("启用长期记忆与后台提炼")
                    .checked(memory_enabled)
                    .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                        on_toggle_enabled(this, *checked, window, cx);
                    })),
            ),
    );

    let mut files_col = v_flex()
        .id("memory-files-list")
        .accessibility_id("tuka.settings.memory.list")
        .role(Role::List)
        .aria_label("记忆文件列表")
        .w(px(220.))
        .gap_1();
    if entries.is_empty() {
        files_col = files_col.child(
            a11y_status("memory-files-empty", "暂无记忆文件", "暂无记忆文件")
                .text_xs()
                .text_color(theme.muted_foreground),
        );
    } else {
        let entry_count = entries.len();
        for (idx, entry) in entries.iter().enumerate() {
            let p = entry.path.clone();
            let active = selected_path == entry.path;
            let label = if entry.title.is_empty() {
                entry.path.clone()
            } else {
                entry.title.clone()
            };
            let mut btn = Button::new(named_id(SharedString::from(format!("mem:{idx}"))))
                .accessibility_id(format!("tuka.settings.memory.entry.{idx}"))
                .accessibility_label(format!("记忆文件 {label}"))
                .toggled(active)
                .xsmall()
                .label(label);
            btn = if active { btn.secondary() } else { btn.ghost() };
            files_col = files_col.child(
                div()
                    .id(named_id(format!("mem-item:{idx}")))
                    .role(Role::ListItem)
                    .aria_position_in_set(idx + 1)
                    .aria_size_of_set(entry_count)
                    .child(btn.on_click(cx.listener(move |this, _, window, cx| {
                        on_select_entry(this, p.clone(), window, cx);
                    }))),
            );
        }
    }

    let editor_aria_label = if selected_path.is_empty() {
        "记忆文件内容编辑器".to_string()
    } else {
        format!("记忆文件 {selected_path} 内容编辑器")
    };

    let editor_card = render_section_card(
        "memory.editor",
        "记忆文件编辑器",
        if selected_path.is_empty() {
            "选择左侧文件查看或编辑"
        } else {
            selected_path
        },
        cx,
    )
    .child(
        h_flex().gap_3().items_start().child(files_col).child(
            v_flex()
                .flex_1()
                .gap_2()
                .child(
                    Textarea::new(&inputs.memory_editor)
                        .accessibility_id("tuka.settings.memory.editor")
                        .aria_label(editor_aria_label)
                        .h(px(260.)),
                )
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("mem-del-btn")
                                .accessibility_id("tuka.settings.memory.delete")
                                .accessibility_label("删除当前选中的记忆文件")
                                .danger()
                                .small()
                                .label("删除该记忆")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_delete_entry(this, window, cx)
                                })),
                        )
                        .child(
                            Button::new("mem-save-btn")
                                .accessibility_id("tuka.settings.memory.save")
                                .accessibility_label("保存当前记忆文件修改")
                                .primary()
                                .small()
                                .label("保存修改")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_save_entry(this, window, cx)
                                })),
                        ),
                ),
        ),
    );

    v_flex()
        .w_full()
        .gap_4()
        .child(toggle_card)
        .child(editor_card)
        .into_any_element()
}

pub fn render_workspace_panel<T: 'static>(
    settings: &PublicSettings,
    cx: &mut Context<T>,
    on_pick_workspace: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_open_dir: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + Copy + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let ws = settings.workspace_dir.clone();
    let dd = settings.data_dir.clone();
    v_flex()
        .w_full()
        .gap_4()
        .child(
            render_section_card(
                "workspace.agent-dir",
                "Agent 工作区目录",
                "shell、Read、Write、Edit、Grep、Glob 的默认工作目录，与本地数据目录严格隔离。",
                cx,
            )
            .child(
                a11y_label("workspace-dir-path", ws.clone())
                    .accessibility_id("tuka.settings.workspace.path")
                    .p_2p5()
                    .rounded_md()
                    .bg(theme.secondary)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs(),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("ws-pick-btn")
                            .accessibility_id("tuka.settings.workspace.pick")
                            .accessibility_label("选择 Agent 工作区目录")
                            .primary()
                            .small()
                            .label("选择工作区目录")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_pick_workspace(this, window, cx)
                            })),
                    )
                    .child(
                        Button::new("ws-open-btn")
                            .accessibility_id("tuka.settings.workspace.open")
                            .accessibility_label(if cfg!(target_os = "windows") {
                                "在资源管理器中打开工作区目录"
                            } else {
                                "在 Finder 中打开工作区目录"
                            })
                            .secondary()
                            .small()
                            .label(if cfg!(target_os = "windows") {
                                "在资源管理器中打开"
                            } else {
                                "在 Finder 中打开"
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_open_dir(this, ws.clone(), window, cx)
                            })),
                    ),
            ),
        )
        .child(
            render_section_card(
                "workspace.data-dir",
                "本地数据存储目录（零 MySQL / 零对象存储）",
                "包含 tuka.db（SQLite WAL）、media/blobs/、skills/user/、memory/、browser-extension/ 与 config.json。",
                cx,
            )
            .child(
                a11y_label("data-dir-path", dd.clone())
                    .accessibility_id("tuka.settings.workspace.data-dir")
                    .p_2p5()
                    .rounded_md()
                    .bg(theme.secondary)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs(),
            )
            .child({
                let ext_dir = std::path::PathBuf::from(&dd)
                    .join("browser-extension")
                    .to_string_lossy()
                    .to_string();
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("data-open-btn")
                            .accessibility_id("tuka.settings.workspace.open-data-dir")
                            .accessibility_label(if cfg!(target_os = "windows") {
                                "在资源管理器中打开本地数据存储目录"
                            } else {
                                "在 Finder 中打开本地数据存储目录"
                            })
                            .secondary()
                            .small()
                            .label(if cfg!(target_os = "windows") {
                                "在资源管理器中打开数据目录"
                            } else {
                                "在 Finder 中打开数据目录"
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
                            .small()
                            .label("打开 Browser Bridge 扩展目录")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_open_dir(this, ext_dir.clone(), window, cx)
                            })),
                    )
            }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::SettingsTab;
    use std::collections::HashSet;

    #[test]
    fn settings_tabs_have_unique_a11y_keys_and_labels() {
        let tabs = SettingsTab::all();
        let keys: HashSet<&str> = tabs.iter().map(|t| t.key()).collect();
        let labels: HashSet<&str> = tabs.iter().map(|t| t.label()).collect();
        assert_eq!(keys.len(), tabs.len());
        assert_eq!(labels.len(), tabs.len());
        assert!(keys.iter().all(|k| !k.is_empty()));
        assert!(labels.iter().all(|l| !l.is_empty()));
    }
}
