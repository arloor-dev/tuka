use crate::api::client::ApiClient;
use crate::state::session_vm::{DisplayTurn, SessionViewModel, ToolCallItem};
use crate::ui::markdown_view::{build_inline_diff_lines, render_diff_lines, render_markdown_doc};
use gpui::{
    AnyElement, App, ClipboardItem, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled, div, img, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::spinner::Spinner;
use gpui_component::{ActiveTheme, Icon, Sizable as _, StyledExt, h_flex, v_flex};
use gpui_kit_assets::IconName;
use std::collections::HashSet;
use std::rc::Rc;

pub struct ChatEmptyStateContext {
    pub project_name: String,
    pub primary_root: String,
    pub git_branch: String,
    pub git_dirty_count: usize,
    pub rules_count: usize,
    pub skills_count: usize,
    pub has_models: bool,
    pub models_loading: bool,
}

pub struct ChatTimelineCallbacks {
    pub on_toggle_thinking: Rc<dyn Fn(String, &mut App)>,
    pub on_toggle_tool: Rc<dyn Fn(String, &mut App)>,
    pub on_rollback: Rc<dyn Fn(String, &mut App)>,
    pub on_quick_prompt: Rc<dyn Fn(String, &mut App)>,
    pub on_open_settings: Rc<dyn Fn(&mut App)>,
    pub on_open_projects: Rc<dyn Fn(&mut App)>,
    pub on_inspect_file: Rc<dyn Fn(String, &mut App)>,
}

pub fn render_chat_timeline(
    vm: &SessionViewModel,
    api: &ApiClient,
    empty_ctx: &ChatEmptyStateContext,
    expanded_thinking: &HashSet<String>,
    expanded_tools: &HashSet<String>,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    if vm.turns.is_empty() {
        return render_empty_workbench(empty_ctx, callbacks, cx);
    }

    let mut list = v_flex()
        .w_full()
        .max_w(px(900.))
        .mx_auto()
        .gap_3()
        .px_6()
        .pt_5()
        .pb_8();

    let mut prev_was_assistant = false;
    for turn in &vm.turns {
        let show_assistant_header = !turn.is_user() && !prev_was_assistant;
        list = list.child(render_turn(
            turn,
            show_assistant_header,
            api,
            expanded_thinking,
            expanded_tools,
            callbacks,
            cx,
        ));
        prev_was_assistant = !turn.is_user();
    }
    list.into_any_element()
}

fn render_empty_workbench(
    ctx: &ChatEmptyStateContext,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();

    let mut pills = h_flex().flex_wrap().gap_2().items_center();
    pills = pills.child(
        h_flex()
            .items_center()
            .gap_1p5()
            .px_2p5()
            .py_1()
            .rounded_md()
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .text_xs()
            .child(
                Icon::new(IconName::FolderOpen)
                    .xsmall()
                    .text_color(theme.primary),
            )
            .child(div().font_medium().child(ctx.project_name.clone())),
    );

    if !ctx.git_branch.is_empty() {
        let dirty_suffix = if ctx.git_dirty_count > 0 {
            format!(" · {} 改动", ctx.git_dirty_count)
        } else {
            " · clean".into()
        };
        pills = pills.child(
            h_flex()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(theme.secondary)
                .border_1()
                .border_color(theme.border)
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .child(Icon::new(IconName::GitBranch).xsmall().text_color(
                    if ctx.git_dirty_count > 0 {
                        theme.warning
                    } else {
                        theme.success
                    },
                ))
                .child(format!("{}{dirty_suffix}", ctx.git_branch)),
        );
    }

    pills = pills.child(
        h_flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme.muted.opacity(0.45))
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(Icon::new(IconName::BookOpen).xsmall())
            .child(format!(
                "{} 规则 · {} Skills",
                ctx.rules_count, ctx.skills_count
            )),
    );

    let mut container = v_flex()
        .w_full()
        .max_w(px(760.))
        .mx_auto()
        .px_8()
        .py_10()
        .gap_6()
        .child(
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(40.))
                                .h(px(40.))
                                .rounded_xl()
                                .bg(theme.primary.opacity(0.14))
                                .border_1()
                                .border_color(theme.primary.opacity(0.35))
                                .child(
                                    Icon::new(IconName::Terminal)
                                        .size(px(20.))
                                        .text_color(theme.primary),
                                ),
                        )
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(div().text_2xl().font_semibold().child("Tuka Coding Agent"))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .font_family(theme.mono_font_family.clone())
                                        .child(if ctx.primary_root.is_empty() {
                                            "尚未绑定本地项目目录".to_string()
                                        } else {
                                            abbreviate_home(&ctx.primary_root)
                                        }),
                                ),
                        ),
                )
                .child(pills),
        );

    if !ctx.models_loading && !ctx.has_models {
        let on_settings = callbacks.on_open_settings.clone();
        container = container.child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap_3()
                .p_4()
                .rounded_lg()
                .bg(theme.warning.opacity(0.10))
                .border_1()
                .border_color(theme.warning.opacity(0.45))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2p5()
                        .flex_1()
                        .child(
                            Icon::new(IconName::CircleAlert)
                                .small()
                                .text_color(theme.warning),
                        )
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_semibold()
                                        .child("尚未配置可用模型"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("配置 DeepSeek / OpenAI / Grok API Key 后即可直接分析与修改代码仓库。"),
                                ),
                        ),
                )
                .child(
                    Button::new("empty-goto-settings")
                        .primary()
                        .small()
                        .icon(Icon::new(IconName::Settings).xsmall())
                        .label("配置模型")
                        .on_click(move |_, _, cx| on_settings(cx)),
                ),
        );
    }

    let quick_tasks: [(&str, IconName, &str, &str, &str); 4] = [
        (
            "qt-arch",
            IconName::Compass,
            "梳理仓库架构",
            "扫描目录结构、核心入口与模块边界，生成架构速览",
            "请先检查当前工作区的目录结构、入口文件和关键模块，给我一份简明的架构说明和开发约定总结。",
        ),
        (
            "qt-review",
            IconName::FileDiff,
            "审查当前 Git 变更",
            "运行 git status / diff，检查潜在缺陷与边界情况",
            "请检查当前工作区的 git status 和 git diff，逐文件做一次严格的代码审查，指出潜在 bug、边界条件和改进建议。",
        ),
        (
            "qt-test",
            IconName::FlaskConical,
            "运行测试并定位失败",
            "执行仓库测试套件，分析报错并给出修复方案",
            "请识别当前项目的构建与测试命令并运行测试套件，如有失败请定位根因并修复验证。",
        ),
        (
            "qt-fix",
            IconName::Bug,
            "排查并修复问题",
            "预填调试指令，快速描述报错现象或需求目标",
            "请帮我排查并修复以下问题（先阅读相关代码并定位根因，再修改并运行验证）：\n",
        ),
    ];

    let mut row1 = h_flex().w_full().gap_3();
    let mut row2 = h_flex().w_full().gap_3();
    for (idx, (id, icon, title, subtitle, prompt)) in quick_tasks.into_iter().enumerate() {
        let cb = callbacks.on_quick_prompt.clone();
        let prompt_str = prompt.to_string();
        let card = v_flex()
            .id(ElementId::Name(SharedString::from(id)))
            .flex_1()
            .min_w_0()
            .p_3p5()
            .gap_1p5()
            .rounded_lg()
            .bg(theme.sidebar)
            .border_1()
            .border_color(theme.border)
            .cursor_pointer()
            .hover(|s| {
                s.border_color(theme.primary.opacity(0.65))
                    .bg(theme.secondary.opacity(0.5))
            })
            .on_click(move |_, _, cx| cb(prompt_str.clone(), cx))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(icon).small().text_color(theme.primary))
                    .child(div().text_sm().font_semibold().child(title)),
            )
            .child(
                div()
                    .text_xs()
                    .line_height(px(17.))
                    .text_color(theme.muted_foreground)
                    .child(subtitle),
            );
        if idx < 2 {
            row1 = row1.child(card);
        } else {
            row2 = row2.child(card);
        }
    }

    let on_projects = callbacks.on_open_projects.clone();
    container = container
        .child(
            v_flex()
                .gap_2p5()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child("快捷开发任务"),
                )
                .child(row1)
                .child(row2),
        )
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .pt_2()
                .border_t_1()
                .border_color(theme.border.opacity(0.6))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("快捷键：⌘N 新任务 · ⌘B 侧栏 · ⌘I 检视器 · ⌘, 设置 · Esc 停止"),
                )
                .child(
                    Button::new("empty-manage-projects")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::FolderPlus).xsmall())
                        .label("添加项目目录")
                        .on_click(move |_, _, cx| on_projects(cx)),
                ),
        );

    container.into_any_element()
}

fn render_turn(
    turn: &DisplayTurn,
    show_assistant_header: bool,
    api: &ApiClient,
    expanded_thinking: &HashSet<String>,
    expanded_tools: &HashSet<String>,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    if turn.is_user() {
        let mut bubble = v_flex()
            .w_full()
            .rounded_lg()
            .bg(theme.secondary.opacity(0.55))
            .border_1()
            .border_color(theme.border)
            .border_l_2()
            .border_color(theme.border)
            .px_4()
            .py_3()
            .gap_2();

        if !turn.images.is_empty() {
            let mut img_row = h_flex().flex_wrap().gap_2();
            for img_att in &turn.images {
                if !img_att.url.is_empty() {
                    let full_url = api.authenticated_media_url(&img_att.url);
                    img_row = img_row.child(
                        div()
                            .rounded_md()
                            .overflow_hidden()
                            .border_1()
                            .border_color(theme.border)
                            .child(img(full_url).max_w(px(220.)).max_h(px(180.))),
                    );
                } else {
                    img_row = img_row.child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(theme.muted)
                            .text_xs()
                            .child(Icon::new(IconName::File).xsmall())
                            .child(format!("图片: {}", img_att.name)),
                    );
                }
            }
            bubble = bubble.child(img_row);
        }

        if !turn.files.is_empty() {
            let mut file_row = h_flex().flex_wrap().gap_1p5();
            for file in &turn.files {
                file_row = file_row.child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .bg(theme.muted)
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(Icon::new(IconName::Paperclip).xsmall())
                        .child(file.name.clone()),
                );
            }
            bubble = bubble.child(file_row);
        }

        if !turn.markdown.raw_text().is_empty() {
            bubble = bubble.child(
                div()
                    .text_sm()
                    .line_height(px(22.))
                    .text_color(theme.foreground)
                    .child(turn.markdown.raw_text().to_string()),
            );
        }

        let mut header_row = h_flex().w_full().justify_between().items_center().child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(theme.primary))
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child("任务指令"),
                ),
        );

        if !turn.event_id.is_empty() {
            let eid = turn.event_id.clone();
            let cb = callbacks.on_rollback.clone();
            header_row = header_row.child(
                Button::new(ElementId::Name(SharedString::from(format!(
                    "rb:{}",
                    turn.key
                ))))
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::RotateCcw).xsmall())
                .label("回滚到此轮")
                .on_click(move |_, _, cx| cb(eid.clone(), cx)),
            );
        }

        return v_flex()
            .w_full()
            .pt_2()
            .gap_1p5()
            .child(header_row)
            .child(bubble)
            .into_any_element();
    }

    // Assistant turn: grouped cleanly without repeating "执行记录" headers on multi-step tool chains.
    let mut card = v_flex().w_full().min_w_0().gap_2();
    if show_assistant_header {
        card = card.child(
            h_flex()
                .items_center()
                .gap_1p5()
                .pt_1()
                .child(Icon::new(IconName::Bot).xsmall().text_color(theme.primary))
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child("Tuka Agent"),
                ),
        );
    }

    // 1. Hosted tool status pills (web_search / x_search / code_interpreter)
    if !turn.hosted_tools.is_empty() {
        let mut pills = h_flex().flex_wrap().gap_1p5();
        for ht in &turn.hosted_tools {
            let in_progress = matches!(ht.status.as_str(), "searching" | "in_progress");
            let status_label = match ht.status.as_str() {
                "searching" | "in_progress" => "执行中…",
                "completed" => "已完成",
                other => other,
            };
            pills = pills.child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_0p5()
                    .rounded_full()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if in_progress {
                        Spinner::new().xsmall().into_any_element()
                    } else {
                        Icon::new(IconName::Search).xsmall().into_any_element()
                    })
                    .child(format!("{} · {status_label}", ht.name)),
            );
        }
        card = card.child(pills);
    }

    // 2. Collapsible Thinking panel
    if !turn.thinking.is_empty() {
        let think_key = format!("think:{}", turn.key);
        let is_open = expanded_thinking.contains(&think_key);
        let toggle_key = think_key.clone();
        let cb = callbacks.on_toggle_thinking.clone();
        let char_count = turn.thinking.chars().count();
        let label = if turn.partial {
            "思考分析中…".to_string()
        } else {
            format!("思考过程 · {char_count} 字")
        };

        let mut panel = v_flex()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(theme.border.opacity(0.75))
            .bg(theme.muted.opacity(0.25))
            .px_2p5()
            .py_1()
            .gap_1p5()
            .child(
                h_flex().items_center().gap_1().child(
                    Button::new(ElementId::Name(SharedString::from(format!(
                        "btn:{think_key}"
                    ))))
                    .ghost()
                    .xsmall()
                    .icon(if turn.partial {
                        Icon::new(IconName::LoaderCircle).xsmall()
                    } else if is_open {
                        Icon::new(IconName::ChevronDown).xsmall()
                    } else {
                        Icon::new(IconName::ChevronRight).xsmall()
                    })
                    .label(label)
                    .on_click(move |_, _, cx| cb(toggle_key.clone(), cx)),
                ),
            );
        if is_open {
            panel = panel.child(
                div()
                    .pl_2p5()
                    .pb_1p5()
                    .border_l_2()
                    .border_color(theme.border)
                    .text_xs()
                    .line_height(px(19.))
                    .text_color(theme.muted_foreground)
                    .child(turn.thinking.clone()),
            );
        }
        card = card.child(panel);
    }

    // 3. Semantic Coding Agent Tool Cards
    for (idx, tc) in turn.tool_calls.iter().enumerate() {
        let tool_key = format!("tool:{}:{}:{}", turn.key, tc.call_id, idx);
        let is_open = expanded_tools.contains(&tool_key);
        card = card.child(render_semantic_tool_card(
            &tool_key, tc, is_open, callbacks, cx,
        ));
    }

    // 4. Incremental Markdown formal output
    if !turn.markdown.raw_text().is_empty() {
        card = card.child(div().w_full().min_w_0().py_0p5().child(render_markdown_doc(
            &turn.key,
            &turn.markdown,
            cx,
        )));
    }

    // 5. Error banner
    if let Some(err) = &turn.error {
        card = card.child(
            h_flex()
                .w_full()
                .items_start()
                .gap_2()
                .rounded_lg()
                .border_1()
                .border_color(theme.danger.opacity(0.6))
                .bg(theme.danger.opacity(0.1))
                .px_3()
                .py_2()
                .child(
                    Icon::new(IconName::CircleAlert)
                        .small()
                        .text_color(theme.danger),
                )
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(format!("错误 [{}]: {}", err.code, err.message)),
                ),
        );
    }

    // 6. Footer: copy response + token usage
    let has_text = !turn.markdown.raw_text().is_empty() && !turn.partial;
    let has_usage = turn.usage.as_ref().is_some_and(|u| u.total_tokens > 0);
    if has_text || has_usage {
        let mut footer = h_flex().w_full().justify_between().items_center().pt_0p5();
        if has_text {
            let copy_text = turn.markdown.raw_text().to_string();
            footer = footer.child(
                Button::new(ElementId::Name(SharedString::from(format!(
                    "copy-turn:{}",
                    turn.key
                ))))
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::Copy).xsmall())
                .label("复制回答")
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                }),
            );
        } else {
            footer = footer.child(div());
        }

        if let Some(usage) = &turn.usage {
            if usage.total_tokens > 0 {
                footer = footer.child(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .child(format!(
                            "in {} · out {} · cache {} · total {}",
                            usage.input_tokens,
                            usage.output_tokens,
                            usage.cached_tokens,
                            usage.total_tokens
                        )),
                );
            }
        }
        card = card.child(footer);
    }

    card.into_any_element()
}

fn render_semantic_tool_card(
    tool_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    match tc.name.as_str() {
        "Edit" => render_edit_tool_card(tool_key, tc, is_open, callbacks, cx),
        "Write" => render_write_tool_card(tool_key, tc, is_open, callbacks, cx),
        "Read" => render_read_tool_card(tool_key, tc, is_open, callbacks, cx),
        "Grep" | "Glob" => render_search_tool_card(tool_key, tc, is_open, callbacks, cx),
        "bash" | "bash_session" => render_bash_tool_card(tool_key, tc, is_open, callbacks, cx),
        _ => render_generic_tool_card(tool_key, tc, is_open, callbacks, cx),
    }
}

fn render_tool_status_badge(tc: &ToolCallItem, is_error: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    if !tc.completed {
        return h_flex()
            .items_center()
            .gap_1()
            .text_xs()
            .text_color(theme.primary)
            .child(Spinner::new().xsmall().color(theme.primary))
            .child("运行中")
            .into_any_element();
    }
    if is_error {
        return Icon::new(IconName::CircleAlert)
            .xsmall()
            .text_color(theme.danger)
            .into_any_element();
    }
    Icon::new(IconName::CircleCheck)
        .xsmall()
        .text_color(theme.success)
        .into_any_element()
}

fn tool_result_has_error(tc: &ToolCallItem) -> bool {
    let Some(res) = &tc.result else {
        return false;
    };
    if res.get("error").is_some() {
        return true;
    }
    if let Some(code) = res.get("exit_code").and_then(|v| v.as_i64()) {
        if code != 0 {
            return true;
        }
    }
    if res.get("timed_out").and_then(|v| v.as_bool()) == Some(true) {
        return true;
    }
    false
}

fn arg_str<'a>(tc: &'a ToolCallItem, key: &str) -> &'a str {
    tc.args
        .as_ref()
        .and_then(|a| a.get(key))
        .and_then(|v| v.as_str())
        .unwrap_or("")
}

fn res_str<'a>(tc: &'a ToolCallItem, key: &str) -> &'a str {
    tc.result
        .as_ref()
        .and_then(|r| r.get(key))
        .and_then(|v| v.as_str())
        .unwrap_or("")
}

fn render_edit_tool_card(
    tool_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let path = arg_str(tc, "path");
    let old_s = arg_str(tc, "old_string");
    let new_s = arg_str(tc, "new_string");
    let (diff_lines, added, removed) = build_inline_diff_lines(old_s, new_s);
    let is_err = tool_result_has_error(tc);
    let toggle_key = tool_key.to_string();
    let cb = callbacks.on_toggle_tool.clone();

    let mut header_left = h_flex()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w_0()
        .child(
            Icon::new(if is_open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .xsmall()
            .text_color(theme.muted_foreground),
        )
        .child(
            Icon::new(IconName::FilePen)
                .xsmall()
                .text_color(theme.warning),
        )
        .child(div().text_xs().font_semibold().child("编辑"))
        .child(
            div()
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .text_color(theme.foreground)
                .truncate()
                .child(if path.is_empty() { "file" } else { path }.to_string()),
        );

    if added > 0 {
        header_left = header_left.child(
            div()
                .px_1p5()
                .py_px()
                .rounded_sm()
                .bg(theme.success.opacity(0.15))
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(theme.success)
                .child(format!("+{added}")),
        );
    }
    if removed > 0 {
        header_left = header_left.child(
            div()
                .px_1p5()
                .py_px()
                .rounded_sm()
                .bg(theme.danger.opacity(0.15))
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(theme.danger)
                .child(format!("-{removed}")),
        );
    }

    let mut header_right = h_flex()
        .items_center()
        .gap_1p5()
        .child(render_tool_status_badge(tc, is_err, cx));

    if !path.is_empty() {
        let inspect_path = path.to_string();
        let on_inspect = callbacks.on_inspect_file.clone();
        header_right = header_right.child(
            Button::new(ElementId::Name(SharedString::from(format!(
                "inspect:{tool_key}"
            ))))
            .ghost()
            .xsmall()
            .icon(Icon::new(IconName::FileDiff).xsmall())
            .label("Diff")
            .on_click(move |_, _, cx| on_inspect(inspect_path.clone(), cx)),
        );
    }

    let mut card = v_flex()
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(if is_err {
            theme.danger.opacity(0.55)
        } else {
            theme.border
        })
        .bg(theme.sidebar)
        .overflow_hidden()
        .child(
            h_flex()
                .id(ElementId::Name(SharedString::from(format!(
                    "hdr:{tool_key}"
                ))))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.secondary.opacity(0.45))
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.75)))
                .on_click(move |_, _, cx| cb(toggle_key.clone(), cx))
                .child(header_left)
                .child(header_right),
        );

    // Show compact inline diff immediately (up to 12 lines), or full diff when expanded!
    if !diff_lines.is_empty() {
        let max_lines = if is_open { None } else { Some(12) };
        card = card.child(
            div()
                .border_t_1()
                .border_color(theme.border.opacity(0.7))
                .py_1()
                .child(render_diff_lines(
                    SharedString::from(format!("diff:{tool_key}")),
                    &diff_lines,
                    max_lines,
                    cx,
                )),
        );
    }

    if is_err {
        if let Some(res) = &tc.result {
            let err_msg = extract_error_message(res);
            card = card.child(
                div()
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(theme.danger.opacity(0.4))
                    .bg(theme.danger.opacity(0.08))
                    .text_xs()
                    .text_color(theme.danger)
                    .child(err_msg),
            );
        }
    }

    card.into_any_element()
}

fn render_write_tool_card(
    tool_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let path = arg_str(tc, "path");
    let content = arg_str(tc, "content");
    let line_count = content.lines().count();
    let bytes = tc
        .result
        .as_ref()
        .and_then(|r| r.get("bytes_written"))
        .and_then(|v| v.as_u64())
        .unwrap_or(content.len() as u64);
    let is_err = tool_result_has_error(tc);
    let toggle_key = tool_key.to_string();
    let cb = callbacks.on_toggle_tool.clone();

    let mut header_right = h_flex()
        .items_center()
        .gap_1p5()
        .child(
            div()
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .text_color(theme.success)
                .child(format!("+{line_count} 行 · {bytes} B")),
        )
        .child(render_tool_status_badge(tc, is_err, cx));

    if !path.is_empty() {
        let inspect_path = path.to_string();
        let on_inspect = callbacks.on_inspect_file.clone();
        header_right = header_right.child(
            Button::new(ElementId::Name(SharedString::from(format!(
                "inspect:{tool_key}"
            ))))
            .ghost()
            .xsmall()
            .icon(Icon::new(IconName::FileDiff).xsmall())
            .label("Diff")
            .on_click(move |_, _, cx| on_inspect(inspect_path.clone(), cx)),
        );
    }

    let mut card = v_flex()
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(if is_err {
            theme.danger.opacity(0.55)
        } else {
            theme.border
        })
        .bg(theme.sidebar)
        .overflow_hidden()
        .child(
            h_flex()
                .id(ElementId::Name(SharedString::from(format!(
                    "hdr:{tool_key}"
                ))))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.secondary.opacity(0.45))
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.75)))
                .on_click(move |_, _, cx| cb(toggle_key.clone(), cx))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            Icon::new(IconName::FilePlus)
                                .xsmall()
                                .text_color(theme.success),
                        )
                        .child(div().text_xs().font_semibold().child("写入"))
                        .child(
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .truncate()
                                .child(if path.is_empty() { "file" } else { path }.to_string()),
                        ),
                )
                .child(header_right),
        );

    if is_open && !content.is_empty() {
        let preview = truncate_text(content, 4000);
        card = card.child(
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "wbody:{tool_key}"
                ))))
                .w_full()
                .overflow_x_scroll()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(theme.border.opacity(0.7))
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .line_height(px(18.))
                .text_color(theme.foreground)
                .child(preview),
        );
    }

    card.into_any_element()
}

fn render_read_tool_card(
    tool_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let path = arg_str(tc, "path");
    let line_offset = tc
        .args
        .as_ref()
        .and_then(|a| a.get("line_offset"))
        .and_then(|v| v.as_i64());
    let line_count = tc
        .result
        .as_ref()
        .and_then(|r| r.get("line_count"))
        .and_then(|v| v.as_i64());
    let total_lines = tc
        .result
        .as_ref()
        .and_then(|r| r.get("total_lines"))
        .and_then(|v| v.as_i64());

    let range_meta = match (line_offset, line_count, total_lines) {
        (Some(start), Some(cnt), Some(tot)) if start > 0 => {
            format!("L{}–L{} / {} 行", start, start + cnt - 1, tot)
        }
        (_, Some(cnt), Some(tot)) => format!("{cnt} / {tot} 行"),
        _ => String::new(),
    };

    let is_err = tool_result_has_error(tc);
    let toggle_key = tool_key.to_string();
    let cb = callbacks.on_toggle_tool.clone();

    let mut card = v_flex()
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(theme.border.opacity(0.8))
        .bg(theme.secondary.opacity(0.28))
        .overflow_hidden()
        .child(
            h_flex()
                .id(ElementId::Name(SharedString::from(format!(
                    "hdr:{tool_key}"
                ))))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1()
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.6)))
                .on_click(move |_, _, cx| cb(toggle_key.clone(), cx))
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            Icon::new(IconName::FileText)
                                .xsmall()
                                .text_color(theme.info),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("读取"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.foreground)
                                .truncate()
                                .child(path.to_string()),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(range_meta),
                        )
                        .child(render_tool_status_badge(tc, is_err, cx)),
                ),
        );

    if is_open {
        let content = res_str(tc, "content");
        let shown = if !content.is_empty() {
            truncate_text(content, 4000)
        } else if let Some(res) = &tc.result {
            truncate_text(&serde_json::to_string_pretty(res).unwrap_or_default(), 2000)
        } else {
            "等待读取结果…".into()
        };
        card = card.child(
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "rbody:{tool_key}"
                ))))
                .w_full()
                .overflow_x_scroll()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(theme.border.opacity(0.7))
                .bg(theme.sidebar)
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .line_height(px(18.))
                .text_color(theme.foreground)
                .child(shown),
        );
    }

    card.into_any_element()
}

fn render_search_tool_card(
    tool_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let is_glob = tc.name == "Glob";
    let pattern = arg_str(tc, "pattern");
    let path = arg_str(tc, "path");
    let is_err = tool_result_has_error(tc);
    let toggle_key = tool_key.to_string();
    let cb = callbacks.on_toggle_tool.clone();

    let count_meta = if is_glob {
        tc.result
            .as_ref()
            .and_then(|r| r.get("total_found"))
            .and_then(|v| v.as_i64())
            .map(|n| format!("{n} 个文件"))
            .unwrap_or_default()
    } else {
        let nf = tc
            .result
            .as_ref()
            .and_then(|r| r.get("num_files"))
            .and_then(|v| v.as_i64());
        let nm = tc
            .result
            .as_ref()
            .and_then(|r| r.get("num_matches"))
            .and_then(|v| v.as_i64());
        match (nf, nm) {
            (Some(f), Some(m)) if m > 0 => format!("{f} 文件 · {m} 匹配"),
            (Some(f), _) => format!("{f} 文件"),
            _ => String::new(),
        }
    };

    let mut card = v_flex()
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(theme.border.opacity(0.8))
        .bg(theme.secondary.opacity(0.28))
        .overflow_hidden()
        .child(
            h_flex()
                .id(ElementId::Name(SharedString::from(format!(
                    "hdr:{tool_key}"
                ))))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1()
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.6)))
                .on_click(move |_, _, cx| cb(toggle_key.clone(), cx))
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            Icon::new(if is_glob {
                                IconName::FolderOpen
                            } else {
                                IconName::Search
                            })
                            .xsmall()
                            .text_color(theme.info),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(if is_glob { "查找" } else { "搜索" }),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py_px()
                                .rounded_sm()
                                .bg(theme.secondary)
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .truncate()
                                .child(pattern.to_string()),
                        )
                        .child(if path.is_empty() {
                            div()
                        } else {
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(format!("in {path}"))
                        }),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(count_meta),
                        )
                        .child(render_tool_status_badge(tc, is_err, cx)),
                ),
        );

    if is_open {
        let body_text = if is_glob {
            tc.result
                .as_ref()
                .and_then(|r| r.get("files"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        } else {
            res_str(tc, "content").to_string()
        };
        let shown = if body_text.trim().is_empty() {
            "（无匹配结果）".to_string()
        } else {
            truncate_text(&body_text, 3500)
        };
        card = card.child(
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "sbody:{tool_key}"
                ))))
                .w_full()
                .overflow_x_scroll()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(theme.border.opacity(0.7))
                .bg(theme.sidebar)
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .line_height(px(18.))
                .text_color(theme.foreground)
                .child(shown),
        );
    }

    card.into_any_element()
}

fn render_bash_tool_card(
    tool_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let cmd = arg_str(tc, "command");
    let cwd = arg_str(tc, "working_directory");
    let stdout = res_str(tc, "stdout");
    let stderr = res_str(tc, "stderr");
    let exit_code = tc
        .result
        .as_ref()
        .and_then(|r| r.get("exit_code"))
        .and_then(|v| v.as_i64());
    let timed_out = tc
        .result
        .as_ref()
        .and_then(|r| r.get("timed_out"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let is_err = tool_result_has_error(tc);

    let toggle_key = tool_key.to_string();
    let cb = callbacks.on_toggle_tool.clone();
    let cmd_for_copy = cmd.to_string();

    let exit_pill = if !tc.completed {
        h_flex()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.primary.opacity(0.15))
            .text_xs()
            .text_color(theme.primary)
            .child(Spinner::new().xsmall().color(theme.primary))
            .child("运行中")
            .into_any_element()
    } else if timed_out {
        div()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(theme.warning.opacity(0.18))
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .text_color(theme.warning)
            .child("timeout")
            .into_any_element()
    } else if let Some(code) = exit_code {
        let ok = code == 0;
        div()
            .px_1p5()
            .py_px()
            .rounded_sm()
            .bg(if ok {
                theme.success.opacity(0.15)
            } else {
                theme.danger.opacity(0.16)
            })
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .text_color(if ok { theme.success } else { theme.danger })
            .child(format!("exit {code}"))
            .into_any_element()
    } else {
        render_tool_status_badge(tc, is_err, cx)
    };

    let cmd_display = if cmd.is_empty() {
        tc.name.clone()
    } else {
        let first_line = cmd.lines().next().unwrap_or(cmd);
        let suffix = if cmd.lines().count() > 1 { " …" } else { "" };
        format!(
            "$ {}{suffix}",
            first_line.chars().take(120).collect::<String>()
        )
    };

    let mut card = v_flex()
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(if is_err {
            theme.danger.opacity(0.55)
        } else {
            theme.border
        })
        .bg(theme.sidebar)
        .overflow_hidden()
        .child(
            h_flex()
                .id(ElementId::Name(SharedString::from(format!(
                    "hdr:{tool_key}"
                ))))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.secondary.opacity(0.55))
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.8)))
                .on_click(move |_, _, cx| cb(toggle_key.clone(), cx))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            Icon::new(IconName::Terminal)
                                .xsmall()
                                .text_color(theme.primary),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.foreground)
                                .truncate()
                                .child(cmd_display),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(if cwd.is_empty() {
                            div()
                        } else {
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(abbreviate_home(cwd))
                        })
                        .child(exit_pill)
                        .child(
                            Button::new(ElementId::Name(SharedString::from(format!(
                                "cp-cmd:{tool_key}"
                            ))))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Copy).xsmall())
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    cmd_for_copy.clone(),
                                ));
                            }),
                        ),
                ),
        );

    // Auto-show output when expanded OR when command failed so developers immediately see errors.
    let show_output = is_open || is_err;
    if show_output && tc.completed {
        if is_open && cmd.lines().count() > 1 {
            card = card.child(
                div()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .bg(theme.secondary.opacity(0.25))
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(cmd.to_string()),
            );
        }
        if !stdout.trim().is_empty() {
            let max_chars = if is_open { 4500 } else { 1000 };
            card = card.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "out:{tool_key}"
                    ))))
                    .w_full()
                    .overflow_x_scroll()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(theme.foreground)
                    .child(truncate_text(stdout, max_chars)),
            );
        }
        if !stderr.trim().is_empty() {
            let max_chars = if is_open { 3500 } else { 1200 };
            card = card.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "err:{tool_key}"
                    ))))
                    .w_full()
                    .overflow_x_scroll()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.danger.opacity(0.35))
                    .bg(theme.danger.opacity(0.08))
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(theme.danger)
                    .child(truncate_text(stderr, max_chars)),
            );
        }
        if stdout.trim().is_empty() && stderr.trim().is_empty() && is_open {
            card = card.child(
                div()
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("（命令已执行，无标准输出）"),
            );
        }
    }

    card.into_any_element()
}

fn render_generic_tool_card(
    tool_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let is_err = tool_result_has_error(tc);
    let toggle_key = tool_key.to_string();
    let cb = callbacks.on_toggle_tool.clone();

    let summary = tc
        .args
        .as_ref()
        .and_then(|a| {
            a.get("query")
                .or_else(|| a.get("url"))
                .or_else(|| a.get("path"))
                .or_else(|| a.get("name"))
                .or_else(|| a.get("command"))
                .and_then(|v| v.as_str())
        })
        .unwrap_or("");

    let mut card = v_flex()
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(theme.border.opacity(0.85))
        .bg(theme.secondary.opacity(0.35))
        .overflow_hidden()
        .child(
            h_flex()
                .id(ElementId::Name(SharedString::from(format!(
                    "hdr:{tool_key}"
                ))))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.65)))
                .on_click(move |_, _, cx| cb(toggle_key.clone(), cx))
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            Icon::new(IconName::Wrench)
                                .xsmall()
                                .text_color(theme.muted_foreground),
                        )
                        .child(div().text_xs().font_medium().child(tc.name.clone()))
                        .child(if summary.is_empty() {
                            div()
                        } else {
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(summary.chars().take(100).collect::<String>())
                        }),
                )
                .child(render_tool_status_badge(tc, is_err, cx)),
        );

    if is_open {
        if let Some(args) = &tc.args {
            let pretty = serde_json::to_string_pretty(args).unwrap_or_default();
            card = card.child(
                div()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .bg(theme.sidebar)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("参数:\n{}", truncate_text(&pretty, 2000))),
            );
        }
        if let Some(res) = &tc.result {
            let pretty = serde_json::to_string_pretty(res).unwrap_or_default();
            card = card.child(
                div()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .bg(theme.sidebar)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(format!("结果:\n{}", truncate_text(&pretty, 2500))),
            );
        }
    }

    card.into_any_element()
}

fn extract_error_message(res: &serde_json::Value) -> String {
    if let Some(msg) = res.get("error").and_then(|v| v.as_str()) {
        return msg.to_string();
    }
    if let Some(msg) = res
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(|v| v.as_str())
    {
        return msg.to_string();
    }
    if let Some(msg) = res.get("message").and_then(|v| v.as_str()) {
        return msg.to_string();
    }
    truncate_text(&serde_json::to_string_pretty(res).unwrap_or_default(), 600)
}

pub fn abbreviate_home(path: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let home_str = home.to_string_lossy();
        if let Some(rest) = path.strip_prefix(home_str.as_ref()) {
            if rest.is_empty() {
                return "~".to_string();
            }
            if rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
}

/// Splits a relative or absolute file path into `(filename, parent_dir)`.
pub fn split_filename_dir(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some((dir, file)) if !file.is_empty() => (file, dir),
        _ => (path, ""),
    }
}

fn truncate_text(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut boundary = max_bytes;
    while boundary > 0 && !s.is_char_boundary(boundary) {
        boundary -= 1;
    }
    format!("{}\n…(已截断)", &s[..boundary])
}
