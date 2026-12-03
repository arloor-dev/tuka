use crate::api::types::*;
use gpui::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, IntoElement, ParentElement as _,
    SharedString, Styled, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme, Sizable as _, StyledExt, h_flex, v_flex};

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

pub fn render_section_card(title: &str, subtitle: &str, cx: &App) -> gpui::Div {
    let theme = cx.theme();
    v_flex()
        .w_full()
        .rounded_xl()
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .p_5()
        .gap_4()
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .text_color(theme.foreground)
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(subtitle.to_string()),
                ),
        )
}

pub fn render_labeled_input(label: &str, state: &Entity<InputState>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .gap_1()
        .flex_1()
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(label.to_string()),
        )
        .child(Input::new(state))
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
    let mut default_bar = h_flex().gap_2().items_center();
    for prov in ["deepseek", "openai", "grok"] {
        let active = selected_default_model == prov;
        let prov_s = prov.to_string();
        let mut btn = Button::new(ElementId::Name(SharedString::from(format!("dm:{prov}"))))
            .small()
            .label(prov);
        btn = if active {
            btn.primary()
        } else {
            btn.secondary()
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

    v_flex()
        .w_full()
        .gap_4()
        .child(
            render_section_card(
                "默认对话模型",
                "决定桌面端新建会话、飞书新会话与定时任务的默认模型。",
                cx,
            )
            .child(default_bar),
        )
        .child(
            render_section_card("DeepSeek", &format!("状态：{ds_hint} · 密钥保存在本机"), cx)
                .child(
                    h_flex()
                        .gap_3()
                        .child(render_labeled_input("API Key", &inputs.deepseek_key, cx))
                        .child(render_labeled_input("模型名", &inputs.deepseek_model, cx)),
                )
                .child(render_labeled_input("Base URL", &inputs.deepseek_base, cx)),
        )
        .child(
            render_section_card("OpenAI (Responses API)", &format!("状态：{oa_hint}"), cx)
                .child(
                    h_flex()
                        .gap_3()
                        .child(render_labeled_input("API Key", &inputs.openai_key, cx))
                        .child(render_labeled_input("模型名", &inputs.openai_model, cx)),
                )
                .child(render_labeled_input("Base URL", &inputs.openai_base, cx)),
        )
        .child(
            render_section_card("Grok (Responses API)", &format!("状态：{gr_hint}"), cx)
                .child(
                    h_flex()
                        .gap_3()
                        .child(render_labeled_input("API Key", &inputs.grok_key, cx))
                        .child(render_labeled_input("模型名", &inputs.grok_model, cx)),
                )
                .child(render_labeled_input("Base URL", &inputs.grok_base, cx)),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("保存后自动应用配置，可能需要几秒钟"),
                )
                .child(
                    Button::new("save-models-btn")
                        .primary()
                        .label("保存并生效")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_save(this, window, cx);
                        })),
                ),
        )
        .into_any_element()
}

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
    let conn_label = match status.state.as_str() {
        "connected" => "● 长连接在线 (WebSocket)",
        "connecting" | "reconnecting" => "◐ 正在连接飞书长连接...",
        "error" => "✕ 连接异常",
        "disabled" | "" => "○ 未启用（请填写 AppID 与 AppSecret）",
        other => other,
    };

    let mut bind_card = render_section_card(
        "飞书账号安全配对（6 位配对码）",
        "为保护本机 Bash 与文件工具，未配对的飞书私聊默认拒绝执行。请在飞书私聊机器人发送 /bind 获取 6 位配对码后在此确认。",
        cx,
    );

    if bind.bound {
        bind_card = bind_card.child(
            h_flex()
                .justify_between()
                .items_center()
                .p_3()
                .rounded_md()
                .bg(theme.secondary)
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(div().text_sm().font_semibold().child("已绑定飞书账号"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("OpenID: {}", bind.open_id)),
                        ),
                )
                .child(
                    Button::new("feishu-unbind-btn")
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
                    div()
                        .flex_1()
                        .child(Input::new(&inputs.feishu_pairing_code)),
                )
                .child(
                    Button::new("feishu-confirm-code-btn")
                        .primary()
                        .label("确认配对")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let code = code_input.read(cx).value().to_string();
                            on_confirm_code(this, code, window, cx);
                        })),
                ),
        );

        if !bind.pending.is_empty() {
            let mut pending_list = v_flex().gap_1p5().pt_1();
            for (idx, p) in bind.pending.iter().enumerate() {
                let code_val = p.code.clone();
                pending_list = pending_list.child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .px_3()
                        .py_1p5()
                        .rounded_md()
                        .bg(theme.secondary)
                        .child(div().text_xs().child(format!(
                            "待确认请求：配对码 {} · OpenID {}",
                            p.code, p.open_id
                        )))
                        .child(
                            Button::new(ElementId::Name(SharedString::from(format!(
                                "approve:{idx}"
                            ))))
                            .primary()
                            .xsmall()
                            .label("一键批准")
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    on_confirm_code(this, code_val.clone(), window, cx);
                                },
                            )),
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

    v_flex()
        .w_full()
        .gap_4()
        .child(
            render_section_card("连接状态", conn_label, cx).child(
                div()
                    .text_xs()
                    .text_color(theme.danger)
                    .child(status.error.clone()),
            ),
        )
        .child(bind_card)
        .child(
            render_section_card("飞书应用凭据与安全策略", &secret_hint, cx)
                .child(
                    h_flex()
                        .gap_3()
                        .child(render_labeled_input("App ID", &inputs.feishu_app_id, cx))
                        .child(render_labeled_input(
                            "App Secret",
                            &inputs.feishu_app_secret,
                            cx,
                        )),
                )
                .child(render_labeled_input(
                    "允许的群聊 Chat ID 白名单",
                    &inputs.feishu_allowed_groups,
                    cx,
                ))
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("允许未配对飞书私聊直接访问（不推荐，默认关闭）"),
                        )
                        .child(
                            Switch::new("feishu-allow-unbound")
                                .checked(allow_unbound_dm)
                                .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                    on_toggle_unbound(this, *checked, window, cx);
                                })),
                        ),
                )
                .child(
                    h_flex().justify_end().child(
                        Button::new("save-feishu-btn")
                            .primary()
                            .label("保存飞书配置并重连")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_save_creds(this, window, cx)
                            })),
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
    let user_skills_root = format!("{data_dir}/skills/user");
    let root_for_open = user_skills_root.clone();

    let mut card = render_section_card(
        "本地自定义技能（目录直存）",
        &format!("无需 MySQL 与对象存储，所有技能直接存储在 {user_skills_root}，按名称排序保证 Prompt 缓存稳定。"),
        cx,
    )
    .child(
        h_flex()
            .gap_2()
            .child(
                Button::new("skill-import-dir")
                    .primary()
                    .small()
                    .label("从本地文件夹导入 Skill")
                    .on_click(cx.listener(move |this, _, window, cx| on_import_dir(this, window, cx))),
            )
            .child(
                Button::new("skill-open-root")
                    .secondary()
                    .small()
                    .label("在 Finder 中打开技能目录")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_open_dir(this, root_for_open.clone(), window, cx);
                    })),
            ),
    );

    if skills.is_empty() {
        card = card.child(
            div()
                .py_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("尚未安装自定义技能（内置技能 agent-browser 已自动加载）。"),
        );
    } else {
        for (idx, skill) in skills.iter().enumerate() {
            let dir = skill.directory.clone();
            let name_del = skill.name.clone();
            card =
                card.child(
                    h_flex()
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
                                .child(div().text_sm().font_semibold().child(format!(
                                    "{}（{} 个资源文件）",
                                    skill.name, skill.resource_count
                                )))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(skill.description.clone()),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    Button::new(ElementId::Name(SharedString::from(format!(
                                        "sk-open:{idx}"
                                    ))))
                                    .ghost()
                                    .xsmall()
                                    .label("打开目录")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_open_dir(this, dir.clone(), window, cx);
                                    })),
                                )
                                .child(
                                    Button::new(ElementId::Name(SharedString::from(format!(
                                        "sk-del:{idx}"
                                    ))))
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
    }

    v_flex().w_full().gap_4().child(card).into_any_element()
}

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
    let mut kind_bar = h_flex().gap_2();
    for (k, label) in [
        ("daily", "每天"),
        ("weekdays", "工作日"),
        ("weekly", "每周一"),
    ] {
        let ks = k.to_string();
        let mut btn = Button::new(ElementId::Name(SharedString::from(format!("skind:{k}"))))
            .xsmall()
            .label(label);
        btn = if draft_kind == k {
            btn.primary()
        } else {
            btn.secondary()
        };
        kind_bar = kind_bar.child(btn.on_click(cx.listener(move |this, _, window, cx| {
            on_pick_kind(this, ks.clone(), window, cx);
        })));
    }

    let create_card = render_section_card(
        "新建定时任务",
        "到点后自动执行并写入本地会话列表；若已绑定飞书，将同时通过流式卡片推送到飞书私聊。",
        cx,
    )
    .child(
        h_flex()
            .gap_3()
            .child(render_labeled_input("任务名称", &inputs.sched_name, cx))
            .child(render_labeled_input(
                "执行时间 · UTC+8 (HH:MM)",
                &inputs.sched_time,
                cx,
            )),
    )
    .child(kind_bar)
    .child(Textarea::new(&inputs.sched_prompt).h(px(80.)))
    .child(
        h_flex().justify_end().child(
            Button::new("create-sched-btn")
                .primary()
                .small()
                .label("创建定时任务")
                .on_click(cx.listener(move |this, _, window, cx| on_create(this, window, cx))),
        ),
    );

    let mut list_card = render_section_card(
        "已有定时任务",
        &format!("共 {} 个任务", schedules.len()),
        cx,
    );
    for task in schedules {
        let tid = task.id;
        let last_sid = task.last_session_id.clone();
        let mut actions = h_flex().gap_1p5().child(
            Button::new(ElementId::Name(SharedString::from(format!(
                "sched-run:{tid}"
            ))))
            .secondary()
            .xsmall()
            .label("立即执行")
            .on_click(cx.listener(move |this, _, window, cx| on_run_now(this, tid, window, cx))),
        );
        if !last_sid.is_empty() {
            let sid_open = last_sid.clone();
            actions = actions.child(
                Button::new(ElementId::Name(SharedString::from(format!(
                    "sched-open:{tid}"
                ))))
                .ghost()
                .xsmall()
                .label("查看结果")
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_open_session(this, sid_open.clone(), window, cx);
                })),
            );
        }
        actions = actions.child(
            Button::new(ElementId::Name(SharedString::from(format!(
                "sched-del:{tid}"
            ))))
            .danger()
            .xsmall()
            .label("删除")
            .on_click(cx.listener(move |this, _, window, cx| on_delete(this, tid, window, cx))),
        );

        list_card =
            list_card.child(
                h_flex()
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
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .child(format!("{} · {}", task.name, task.schedule_label)),
                            )
                            .child(div().text_xs().text_color(theme.muted_foreground).child(
                                format!(
                                    "状态: {} {}",
                                    if task.last_status.is_empty() {
                                        "待运行"
                                    } else {
                                        &task.last_status
                                    },
                                    task.last_error
                                ),
                            )),
                    )
                    .child(actions),
            );
    }

    v_flex()
        .w_full()
        .gap_4()
        .child(create_card)
        .child(list_card)
        .into_any_element()
}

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
        "本地长期记忆（Markdown notes/）",
        "记忆以纯本地 Markdown 文件存储于受保护的 memory/ 目录，桌面端与已绑定飞书私聊跨通道共享。",
        cx,
    )
    .child(
        h_flex()
            .justify_between()
            .items_center()
            .child(div().text_sm().child("启用长期记忆与后台提炼"))
            .child(
                Switch::new("memory-enabled-switch")
                    .checked(memory_enabled)
                    .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                        on_toggle_enabled(this, *checked, window, cx);
                    })),
            ),
    );

    let mut files_col = v_flex().w(px(220.)).gap_1();
    if entries.is_empty() {
        files_col = files_col.child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("暂无记忆文件"),
        );
    } else {
        for (idx, entry) in entries.iter().enumerate() {
            let p = entry.path.clone();
            let active = selected_path == entry.path;
            let mut btn = Button::new(ElementId::Name(SharedString::from(format!("mem:{idx}"))))
                .xsmall()
                .label(if entry.title.is_empty() {
                    entry.path.clone()
                } else {
                    entry.title.clone()
                });
            btn = if active { btn.secondary() } else { btn.ghost() };
            files_col = files_col.child(btn.on_click(cx.listener(move |this, _, window, cx| {
                on_select_entry(this, p.clone(), window, cx);
            })));
        }
    }

    let editor_card = render_section_card(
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
                .child(Textarea::new(&inputs.memory_editor).h(px(260.)))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("mem-del-btn")
                                .danger()
                                .small()
                                .label("删除该记忆")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_delete_entry(this, window, cx)
                                })),
                        )
                        .child(
                            Button::new("mem-save-btn")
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
                "Agent 工作区目录",
                "bash、Read、Write、Edit、Grep、Glob 的默认工作目录，与本地数据目录严格隔离。",
                cx,
            )
            .child(
                div()
                    .p_2p5()
                    .rounded_md()
                    .bg(theme.secondary)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .child(ws.clone()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("ws-pick-btn")
                            .primary()
                            .small()
                            .label("选择工作区目录")
                            .on_click(cx.listener(move |this, _, window, cx| on_pick_workspace(this, window, cx))),
                    )
                    .child(
                        Button::new("ws-open-btn")
                            .secondary()
                            .small()
                            .label("在 Finder 中打开")
                            .on_click(cx.listener(move |this, _, window, cx| on_open_dir(this, ws.clone(), window, cx))),
                    ),
            ),
        )
        .child(
            render_section_card(
                "本地数据存储目录（零 MySQL / 零对象存储）",
                "包含 tuka.db（SQLite WAL）、media/blobs/、skills/user/、memory/ 与 0600 权限的 config.json。",
                cx,
            )
            .child(
                div()
                    .p_2p5()
                    .rounded_md()
                    .bg(theme.secondary)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .child(dd.clone()),
            )
            .child(
                h_flex().gap_2().child(
                    Button::new("data-open-btn")
                        .secondary()
                        .small()
                        .label("在 Finder 中打开数据目录")
                        .on_click(cx.listener(move |this, _, window, cx| on_open_dir(this, dd.clone(), window, cx))),
                ),
            ),
        )
        .into_any_element()
}
