use super::*;
use crate::ui::model_icons::model_display_name;
use gpui::{Focusable, Render};
use gpui_component::{
    Side, WindowExt,
    input::InputEvent,
    menu::{DropdownMenu, PopupMenuItem},
};
use std::rc::Rc;
use std::sync::Arc;

struct SubagentModelSearch {
    query: Entity<InputState>,
    _change: gpui::Subscription,
    catalog: Arc<ProviderCatalog>,
    choose: Rc<dyn Fn(String, &mut Window, &mut App)>,
}

impl Render for SubagentModelSearch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.query.read(cx).value().trim().to_lowercase();
        let hover = cx.theme().secondary;
        let mut rows = v_flex()
            .id("subagent-model-results")
            .max_h(px(320.))
            .overflow_y_scroll()
            .gap_1();
        let mut count = 0;
        for (i, m) in self.catalog.models.iter().enumerate() {
            if !query.is_empty()
                && !m.id.to_lowercase().contains(&query)
                && !m.name.to_lowercase().contains(&query)
            {
                continue;
            }
            count += 1;
            if count > 60 {
                rows = rows.child("请缩小筛选范围查看更多模型");
                break;
            }
            let choose = self.choose.clone();
            let model_id = m.id.clone();
            let label = if m.name.is_empty() || m.name == m.id {
                m.id.clone()
            } else {
                format!("{} · {}", m.id, m.name)
            };
            rows = rows.child(
                div()
                    .id(("subagent-model-result", i))
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .truncate()
                    .hover(move |el| el.bg(hover))
                    .child(label)
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        choose(model_id.clone(), window, cx);
                    }),
            );
        }
        if count == 0 {
            rows = rows.child("没有匹配的模型");
        }
        v_flex()
            .gap_2()
            .text_sm()
            .child(Input::new(&self.query))
            .child(rows)
    }
}

#[derive(Clone)]
struct ProviderChoice {
    id: String,
    source: String,
    display_name: String,
    configured: bool,
    default_model: String,
    default_thinking: String,
    thinking_levels: Vec<String>,
    is_third_party: bool,
}

fn short_model_label(model: &str, max_chars: usize) -> String {
    if model.chars().count() > max_chars {
        format!(
            "{}…",
            model
                .chars()
                .take(max_chars.saturating_sub(1))
                .collect::<String>()
        )
    } else {
        model.to_owned()
    }
}

fn role_meta(role: SubagentRole) -> (&'static str, &'static str, &'static str, IconName) {
    match role {
        SubagentRole::Coding => ("coding", "编码", "coding_agent 异步编码任务", IconName::Terminal),
        SubagentRole::Browser => ("browser", "浏览器", "browser_agent 浏览器自动化任务", IconName::Globe),
        SubagentRole::Computer => ("computer", "桌面操控", "computer_agent 桌面界面操控任务", IconName::Laptop),
    }
}

fn spec_for_role(cfg: &SubagentModelsConfig, role: SubagentRole) -> &SubagentModelSpec {
    match role {
        SubagentRole::Coding => &cfg.coding,
        SubagentRole::Browser => &cfg.browser,
        SubagentRole::Computer => &cfg.computer,
    }
}

fn build_provider_choices(
    settings: &PublicSettings,
    inputs: &SettingsInputs,
    sources: [&'static str; 5],
    configured_flags: [bool; 5],
    cx: &App,
) -> Vec<ProviderChoice> {
    let builtins = [
        ("openai", "OpenAI"),
        ("deepseek", "DeepSeek"),
        ("opencode-go", "OpenCode Go"),
        ("gemini", "Gemini"),
        ("grok", "Grok"),
    ];
    let mut out = Vec::with_capacity(5 + settings.third_party_responses.len());
    for (index, ((prov, name), source)) in builtins.into_iter().zip(sources).enumerate() {
        let view = match source {
            "openai" => &settings.openai,
            "openaiOAuth" => &settings.openai,
            "deepseek" => &settings.deepseek,
            "opencode-go" => &settings.opencode_go,
            "gemini" => &settings.gemini,
            "googleAiStudio" => &settings.google_ai_studio,
            "grok" => &settings.grok,
            _ => &settings.openai,
        };
        let default_model = inputs.effective_provider_model(source, settings, cx);
        let default_thinking = inputs.effective_provider_thinking(source, settings, cx);
        let thinking_levels = if source == "openaiOAuth" {
            view.oauth_thinking_levels.clone()
        } else {
            view.thinking_levels.clone()
        };
        out.push(ProviderChoice {
            id: prov.to_owned(),
            source: source.to_owned(),
            display_name: name.to_owned(),
            configured: configured_flags[index],
            default_model,
            default_thinking,
            thinking_levels,
            is_third_party: false,
        });
    }
    for c in &settings.third_party_responses {
        let draft = inputs.connections.draft(&c.id);
        let removed = draft.is_some_and(|d| d.remove);
        let cleared = draft.is_some_and(|d| d.clear);
        let configured = !removed && !cleared && (c.has_api_key || draft.is_some_and(|d| d.has_new_key(cx)));
        let display_name = draft
            .map(|d| d.display_name(cx))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| c.name.clone());
        let display_name = if display_name.is_empty() {
            "未命名连接".to_owned()
        } else {
            display_name
        };
        let default_model = draft
            .map(|d| d.current_model(cx))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| c.model.clone());
        let default_thinking = draft
            .map(|d| d.current_effort(cx))
            .unwrap_or_else(|| c.thinking_level.clone());
        out.push(ProviderChoice {
            id: c.id.clone(),
            source: c.id.clone(),
            display_name,
            configured,
            default_model,
            default_thinking,
            thinking_levels: Vec::new(),
            is_third_party: true,
        });
    }
    out
}

fn catalog_for_choice(
    choice: &ProviderChoice,
    inputs: &SettingsInputs,
    chat_catalogs: &std::collections::HashMap<String, Arc<ProviderCatalog>>,
) -> Option<Arc<ProviderCatalog>> {
    inputs
        .pickers
        .get(&choice.source)
        .and_then(|p| p.catalog.clone())
        .or_else(|| chat_catalogs.get(&choice.source).cloned())
}

fn resolve_levels_for_spec(
    choice: &ProviderChoice,
    spec: &SubagentModelSpec,
    catalog: Option<&ProviderCatalog>,
) -> Vec<String> {
    let target_model = if spec.model.is_empty() {
        choice.default_model.as_str()
    } else {
        spec.model.as_str()
    };
    if let Some(cat) = catalog
        && let Some(opt) = cat.model(target_model)
        && !opt.thinking_levels.is_empty()
    {
        return opt.thinking_levels.clone();
    }
    if !choice.thinking_levels.is_empty() {
        return choice.thinking_levels.clone();
    }
    match choice.id.as_str() {
        "deepseek" => vec!["low".into(), "high".into()],
        "gemini" => vec!["low".into(), "medium".into(), "high".into()],
        "grok" => vec!["low".into(), "high".into()],
        _ => vec![
            "minimal".into(),
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
        ],
    }
}

fn supports_images_warning(
    role: SubagentRole,
    choice: &ProviderChoice,
    spec: &SubagentModelSpec,
    catalog: Option<&ProviderCatalog>,
) -> bool {
    if role == SubagentRole::Coding || !choice.configured {
        return false;
    }
    let target_model = if spec.model.is_empty() {
        choice.default_model.as_str()
    } else {
        spec.model.as_str()
    };
    if let Some(cat) = catalog
        && let Some(opt) = cat.model(target_model)
    {
        return opt.supports_images == Some(false);
    }
    false
}

pub(super) fn render_subagent_models_card<T: 'static>(
    settings: &PublicSettings,
    inputs: &SettingsInputs,
    chat_catalogs: &std::collections::HashMap<String, Arc<ProviderCatalog>>,
    sources: [&'static str; 5],
    configured_flags: [bool; 5],
    on_connection: impl Fn(&mut T, ConnectionAction, &mut Window, &mut Context<T>) + Copy + 'static,
    cx: &Context<T>,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let quiet = crate::ui::theme::quiet_text(is_dark);

    let effective_cfg = inputs
        .connections
        .subagent_models
        .as_ref()
        .unwrap_or(&settings.subagent_models);
    let is_dirty = inputs.connections.subagent_models.is_some();
    let configured_count = effective_cfg.configured_count();
    let badge_text = if is_dirty {
        if configured_count > 0 {
            format!("已指定 {configured_count}/3 · 待保存")
        } else {
            "跟随对话 · 待保存".to_owned()
        }
    } else if configured_count > 0 {
        format!("已指定 {configured_count}/3")
    } else {
        "全部跟随对话".to_owned()
    };

    let choices = build_provider_choices(settings, inputs, sources, configured_flags, cx);
    let leading_icon = h_flex()
        .size(px(28.))
        .flex_shrink_0()
        .justify_center()
        .items_center()
        .rounded(px(8.))
        .bg(theme.muted)
        .border_1()
        .border_color(card_border)
        .child(
            Icon::new(IconName::Bot)
                .size(px(15.))
                .text_color(theme.foreground),
        )
        .into_any_element();

    let mut card = render_section_card_with_header(
        "models.subagents",
        "子代理模型",
        "为编码、浏览器与桌面操控子代理单独指定模型；未指定时沿用当前对话模型，连接不可用时自动回退。",
        Some(leading_icon),
        Some(render_config_badge(configured_count > 0, &badge_text, cx)),
        cx,
    );

    let mut rows = v_flex().w_full().gap_2();
    for role in [
        SubagentRole::Coding,
        SubagentRole::Browser,
        SubagentRole::Computer,
    ] {
        let (role_key, role_label, role_tooltip, role_icon) = role_meta(role);
        let spec = spec_for_role(effective_cfg, role).clone();
        let selected_choice = (!spec.provider.is_empty())
            .then(|| choices.iter().find(|c| c.id == spec.provider).cloned())
            .flatten();
        let provider_missing = !spec.provider.is_empty()
            && selected_choice
                .as_ref()
                .is_none_or(|c| !c.configured);

        let catalog = selected_choice
            .as_ref()
            .and_then(|c| catalog_for_choice(c, inputs, chat_catalogs));
        let vision_warn = selected_choice
            .as_ref()
            .is_some_and(|c| supports_images_warning(role, c, &spec, catalog.as_deref()));

        let provider_btn_label = if spec.provider.is_empty() {
            "跟随当前对话".to_owned()
        } else if let Some(c) = &selected_choice {
            c.display_name.clone()
        } else if spec.provider.starts_with("responses-") {
            "已删除连接".to_owned()
        } else {
            model_display_name(&spec.provider)
        };

        let choices_for_menu = choices.clone();
        let current_provider = spec.provider.clone();
        let entity = cx.weak_entity();
        let provider_btn = Button::new(named_id(format!("subagent:{role_key}:provider")))
            .accessibility_id(format!("tuka.settings.models.subagent.{role_key}.provider"))
            .accessibility_label(format!("{role_label}子代理连接：{provider_btn_label}"))
            .secondary()
            .small()
            .when(!spec.provider.is_empty(), |b| {
                b.icon(model_logo_icon(&spec.provider, cx))
            })
            .label(short_model_label(&provider_btn_label, 20))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                let entity_follow = entity.clone();
                menu = menu
                    .check_side(Side::Right)
                    .scrollable(true)
                    .max_h(px(320.))
                    .label(format!("{role_label}子代理连接"))
                    .item(
                        PopupMenuItem::new("跟随当前对话")
                            .checked(current_provider.is_empty())
                            .on_click(move |_, window, cx| {
                                let _ = entity_follow.update(cx, |this, cx| {
                                    on_connection(
                                        this,
                                        ConnectionAction::SubagentModel(
                                            role,
                                            SubagentModelSpec::default(),
                                        ),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    )
                    .separator();
                for c in &choices_for_menu {
                    let cid = c.id.clone();
                    let checked = current_provider == c.id;
                    let item_label = if c.configured {
                        if c.is_third_party {
                            format!("{} · 三方", c.display_name)
                        } else {
                            c.display_name.clone()
                        }
                    } else {
                        format!("{}（未配置）", c.display_name)
                    };
                    if c.configured {
                        let entity_pick = entity.clone();
                        menu = menu.item(
                            PopupMenuItem::new(item_label)
                                .checked(checked)
                                .on_click(move |_, window, cx| {
                                    let _ = entity_pick.update(cx, |this, cx| {
                                        on_connection(
                                            this,
                                            ConnectionAction::SubagentModel(
                                                role,
                                                SubagentModelSpec {
                                                    provider: cid.clone(),
                                                    model: String::new(),
                                                    thinking_level: String::new(),
                                                },
                                            ),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    } else {
                        menu = menu.item(PopupMenuItem::new(item_label).disabled(true));
                    }
                }
                menu
            });

        let mut controls = h_flex().flex_1().min_w_0().flex_wrap().items_center().gap_2().child(provider_btn);

        if spec.provider.is_empty() {
            controls = controls.child(
                div()
                    .text_xs()
                    .text_color(quiet)
                    .child("沿用当前会话模型与连接"),
            );
        } else if let Some(choice) = &selected_choice {
            // Model selector (skipped for DeepSeek which always uses Flash).
            if choice.id != "deepseek" {
                let model_btn_label = if spec.model.is_empty() {
                    if choice.default_model.is_empty() {
                        "跟随连接默认".to_owned()
                    } else {
                        format!("连接默认 · {}", short_model_label(&choice.default_model, 22))
                    }
                } else {
                    short_model_label(&spec.model, 26)
                };
                let default_model_hint = if choice.default_model.is_empty() {
                    "跟随该连接默认".to_owned()
                } else {
                    format!("跟随该连接默认（{}）", choice.default_model)
                };
                let catalog_for_menu = catalog.clone();
                let spec_for_model = spec.clone();
                let is_third_party = choice.is_third_party;
                let entity_m = cx.weak_entity();
                let model_btn = Button::new(named_id(format!("subagent:{role_key}:model")))
                    .accessibility_id(format!("tuka.settings.models.subagent.{role_key}.model"))
                    .accessibility_label(format!("{role_label}子代理模型：{model_btn_label}"))
                    .secondary()
                    .small()
                    .label(model_btn_label)
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        let entity_default = entity_m.clone();
                        let provider_id = spec_for_model.provider.clone();
                        menu = menu
                            .check_side(Side::Right)
                            .scrollable(true)
                            .max_h(px(320.))
                            .label("具体模型")
                            .item(
                                PopupMenuItem::new(default_model_hint.clone())
                                    .checked(spec_for_model.model.is_empty())
                                    .on_click(move |_, window, cx| {
                                        let _ = entity_default.update(cx, |this, cx| {
                                            on_connection(
                                                this,
                                                ConnectionAction::SubagentModel(
                                                    role,
                                                    SubagentModelSpec {
                                                        provider: provider_id.clone(),
                                                        model: String::new(),
                                                        thinking_level: String::new(),
                                                    },
                                                ),
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        if let Some(cat) = &catalog_for_menu {
                            menu = menu.separator();
                            if (is_third_party || cat.models.len() > 24) && cat.models.len() > 20 {
                                let cat_dialog = cat.clone();
                                let entity_dialog = entity_m.clone();
                                let prov_dialog = spec_for_model.provider.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(format!(
                                        "搜索全部 {} 个模型…",
                                        cat.models.len()
                                    ))
                                    .on_click(move |_, window, cx| {
                                        let query = cx.new(|cx| {
                                            InputState::new(window, cx)
                                                .placeholder("按模型 ID 或名称筛选")
                                        });
                                        let entity_pick = entity_dialog.clone();
                                        let prov_pick = prov_dialog.clone();
                                        let choose: Rc<dyn Fn(String, &mut Window, &mut App)> =
                                            Rc::new(move |model_id, window, cx| {
                                                let _ = entity_pick.update(cx, |this, cx| {
                                                    on_connection(
                                                        this,
                                                        ConnectionAction::SubagentModel(
                                                            role,
                                                            SubagentModelSpec {
                                                                provider: prov_pick.clone(),
                                                                model: model_id.clone(),
                                                                thinking_level: String::new(),
                                                            },
                                                        ),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            });
                                        let view = cx.new(|cx| SubagentModelSearch {
                                            _change: cx.subscribe(
                                                &query,
                                                |_, _, event: &InputEvent, cx| {
                                                    if matches!(event, InputEvent::Change) {
                                                        cx.notify()
                                                    }
                                                },
                                            ),
                                            query: query.clone(),
                                            catalog: cat_dialog.clone(),
                                            choose,
                                        });
                                        window.open_dialog(cx, move |dialog, _, _| {
                                            dialog
                                                .title(format!("选择{role_label}子代理模型"))
                                                .w(px(520.))
                                                .child(view.clone())
                                        });
                                        query.focus_handle(cx).focus(window, cx);
                                    }),
                                );
                            }
                            let limit = if is_third_party { 20 } else { 40 };
                            for opt in cat.models.iter().take(limit) {
                                let entity_opt = entity_m.clone();
                                let prov_opt = spec_for_model.provider.clone();
                                let mid = opt.id.clone();
                                let label = opt.context_label().map_or_else(
                                    || opt.id.clone(),
                                    |ctx_label| format!("{} · {ctx_label}", opt.id),
                                );
                                menu = menu.item(
                                    PopupMenuItem::new(label)
                                        .checked(spec_for_model.model == opt.id)
                                        .on_click(move |_, window, cx| {
                                            let _ = entity_opt.update(cx, |this, cx| {
                                                on_connection(
                                                    this,
                                                    ConnectionAction::SubagentModel(
                                                        role,
                                                        SubagentModelSpec {
                                                            provider: prov_opt.clone(),
                                                            model: mid.clone(),
                                                            thinking_level: String::new(),
                                                        },
                                                    ),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                            }
                        } else {
                            menu = menu
                                .separator()
                                .label("提示：可在下方对应连接点击「拉取模型」后选择更多模型");
                        }
                        menu
                    });
                controls = controls.child(model_btn);
            }

            // Thinking level selector
            let levels = resolve_levels_for_spec(choice, &spec, catalog.as_deref());
            let fixed = choice.id == "deepseek";
            let default_effort_label = if role == SubagentRole::Coding {
                if choice.default_thinking.is_empty() {
                    "默认".to_owned()
                } else {
                    format!("默认 · {}", thinking_level_label(&choice.default_thinking))
                }
            } else {
                "默认 · 低/自动".to_owned()
            };
            let thinking_btn_label = if spec.thinking_level.is_empty() {
                format!("思考 · {default_effort_label}")
            } else {
                format!("思考 · {}", thinking_level_label(&spec.thinking_level))
            };
            let spec_for_think = spec.clone();
            let entity_t = cx.weak_entity();
            let thinking_btn = Button::new(named_id(format!("subagent:{role_key}:thinking")))
                .accessibility_id(format!("tuka.settings.models.subagent.{role_key}.thinking"))
                .accessibility_label(format!("{role_label}子代理{thinking_btn_label}"))
                .secondary()
                .small()
                .label(thinking_btn_label)
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    let entity_def = entity_t.clone();
                    let mut reset_spec = spec_for_think.clone();
                    reset_spec.thinking_level.clear();
                    menu = menu
                        .check_side(Side::Right)
                        .label("思考强度")
                        .item(
                            PopupMenuItem::new(default_effort_label.clone())
                                .checked(spec_for_think.thinking_level.is_empty())
                                .on_click(move |_, window, cx| {
                                    let _ = entity_def.update(cx, |this, cx| {
                                        on_connection(
                                            this,
                                            ConnectionAction::SubagentModel(
                                                role,
                                                reset_spec.clone(),
                                            ),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        )
                        .separator();
                    for level in levels
                        .iter()
                        .map(String::as_str)
                        .chain((!fixed).then_some("auto"))
                    {
                        let entity_lvl = entity_t.clone();
                        let mut next_spec = spec_for_think.clone();
                        next_spec.thinking_level = level.to_owned();
                        let lbl = if level == "auto" {
                            "自动（服务端默认）".to_owned()
                        } else {
                            format!("{} · {level}", thinking_level_label(level))
                        };
                        menu = menu.item(
                            PopupMenuItem::new(lbl)
                                .checked(spec_for_think.thinking_level == level)
                                .on_click(move |_, window, cx| {
                                    let _ = entity_lvl.update(cx, |this, cx| {
                                        on_connection(
                                            this,
                                            ConnectionAction::SubagentModel(
                                                role,
                                                next_spec.clone(),
                                            ),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    menu
                });
            controls = controls.child(thinking_btn);
        }

        let mut row_box = v_flex()
            .w_full()
            .gap_1p5()
            .px_3()
            .py_2()
            .rounded(px(9.))
            .bg(theme.muted.opacity(if is_dark { 0.32 } else { 0.48 }))
            .border_1()
            .border_color(if provider_missing || vision_warn {
                theme.warning.opacity(0.45)
            } else {
                card_border
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_3()
                    .child(
                        h_flex()
                            .id(named_id(format!("subagent-role-label:{role_key}")))
                            .w(px(96.))
                            .flex_shrink_0()
                            .items_center()
                            .gap_2()
                            .tooltip(move |window, cx| Tooltip::new(role_tooltip).build(window, cx))
                            .child(
                                Icon::new(role_icon)
                                    .size(px(14.))
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .child(role_label),
                            ),
                    )
                    .child(controls),
            );

        if provider_missing {
            let entity_reset = cx.weak_entity();
            row_box = row_box.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pl(px(108.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .text_color(theme.warning)
                            .child(Icon::new(IconName::TriangleAlert).xsmall())
                            .child("原绑定连接未配置或已移除，运行时将自动回退至当前对话模型"),
                    )
                    .child(
                        Button::new(named_id(format!("subagent:{role_key}:reset")))
                            .ghost()
                            .xsmall()
                            .label("重置为跟随")
                            .on_click(move |_, window, cx| {
                                let _ = entity_reset.update(cx, |this, cx| {
                                    on_connection(
                                        this,
                                        ConnectionAction::SubagentModel(
                                            role,
                                            SubagentModelSpec::default(),
                                        ),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    ),
            );
        } else if vision_warn {
            row_box = row_box.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_1p5()
                    .pl(px(108.))
                    .text_xs()
                    .text_color(theme.warning)
                    .child(Icon::new(IconName::TriangleAlert).xsmall())
                    .child("当前所选模型不支持图片输入，可能影响页面或屏幕识别"),
            );
        }

        rows = rows.child(row_box);
    }

    card = card.child(rows);
    card.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_choice(id: &str, default_model: &str) -> ProviderChoice {
        ProviderChoice {
            id: id.into(),
            source: id.into(),
            display_name: id.into(),
            configured: true,
            default_model: default_model.into(),
            default_thinking: "high".into(),
            thinking_levels: vec!["low".into(), "high".into()],
            is_third_party: false,
        }
    }

    #[test]
    fn vision_warning_only_triggers_for_non_coding_text_only_models() {
        let choice = sample_choice("openai", "gpt-vision");
        let catalog: ProviderCatalog = serde_json::from_value(serde_json::json!({
            "defaultModel": "gpt-vision",
            "models": [
                {"id": "text-only-model", "defaultThinking": "auto", "inferred": false, "supportsImages": false},
                {"id": "gpt-vision", "defaultThinking": "high", "inferred": false, "supportsImages": true}
            ]
        }))
        .unwrap();
        let text_spec = SubagentModelSpec {
            provider: "openai".into(),
            model: "text-only-model".into(),
            thinking_level: String::new(),
        };
        assert!(!supports_images_warning(
            SubagentRole::Coding,
            &choice,
            &text_spec,
            Some(&catalog)
        ));
        assert!(supports_images_warning(
            SubagentRole::Browser,
            &choice,
            &text_spec,
            Some(&catalog)
        ));
        assert!(supports_images_warning(
            SubagentRole::Computer,
            &choice,
            &text_spec,
            Some(&catalog)
        ));

        let vision_spec = SubagentModelSpec {
            provider: "openai".into(),
            model: "gpt-vision".into(),
            thinking_level: String::new(),
        };
        assert!(!supports_images_warning(
            SubagentRole::Browser,
            &choice,
            &vision_spec,
            Some(&catalog)
        ));
    }

    #[test]
    fn subagent_config_counts_explicit_overrides() {
        let mut cfg = SubagentModelsConfig::default();
        assert_eq!(cfg.configured_count(), 0);
        cfg.coding.provider = "openai".into();
        cfg.browser.provider = "gemini".into();
        assert_eq!(cfg.configured_count(), 2);
    }
}
