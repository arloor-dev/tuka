use crate::api::client::ApiClient;
use crate::state::session_vm::{DisplayTurn, SessionViewModel, ToolCallItem};
use crate::ui::a11y::{
    a11y_alert, a11y_heading, a11y_label, a11y_label_with, a11y_status, is_activation_key, named_id,
};
use crate::ui::markdown_view::{build_inline_diff_lines, render_diff_lines, render_markdown_doc};
use gpui::{
    AnyElement, App, ClipboardItem, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    SharedString, StatefulInteractiveElement as _, Styled, div, img, px,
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

    let total_turns = vm.turns.len();
    let mut list = v_flex()
        .id("chat-turns-list")
        .accessibility_id("tuka.chat.turns")
        .role(Role::List)
        .aria_label("任务消息记录")
        .w_full()
        .max_w(px(900.))
        .mx_auto()
        .gap_3()
        .px_6()
        .pt_5()
        .pb_8();

    let mut prev_was_assistant = false;
    for (turn_idx, turn) in vm.turns.iter().enumerate() {
        let show_assistant_header = !turn.is_user() && !prev_was_assistant;
        list = list.child(render_turn(
            turn_idx,
            total_turns,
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

    let mut pills = h_flex()
        .id("empty-context-pills")
        .role(Role::Group)
        .aria_label("当前工作区概况")
        .flex_wrap()
        .gap_2()
        .items_center();
    pills = pills.child(
        h_flex()
            .id("empty-pill-project")
            .role(Role::Status)
            .aria_label(format!("当前项目：{}", ctx.project_name))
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
        let git_spoken = if ctx.git_dirty_count > 0 {
            format!("Git 分支 {}，{} 处未提交改动", ctx.git_branch, ctx.git_dirty_count)
        } else {
            format!("Git 分支 {}，工作树干净", ctx.git_branch)
        };
        pills = pills.child(
            h_flex()
                .id("empty-pill-git")
                .role(Role::Status)
                .aria_label(git_spoken)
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

    let rules_text = format!("{} 规则 · {} Skills", ctx.rules_count, ctx.skills_count);
    pills = pills.child(
        h_flex()
            .id("empty-pill-rules")
            .role(Role::Status)
            .aria_label(format!(
                "已加载 {} 条规则，{} 个本地技能",
                ctx.rules_count, ctx.skills_count
            ))
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme.muted.opacity(0.45))
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(Icon::new(IconName::BookOpen).xsmall())
            .child(rules_text),
    );

    let root_text = if ctx.primary_root.is_empty() {
        "尚未绑定本地项目目录".to_string()
    } else {
        abbreviate_home(&ctx.primary_root)
    };

    let mut container = v_flex()
        .id("chat-empty-workbench")
        .accessibility_id("tuka.chat.empty")
        .role(Role::Region)
        .aria_label("Tuka Coding Agent 工作台")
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
                                .child(
                                    a11y_heading("empty-workbench-title", 2, "Tuka Coding Agent")
                                        .text_2xl()
                                        .font_semibold(),
                                )
                                .child(
                                    a11y_label("empty-workbench-root", root_text)
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .font_family(theme.mono_font_family.clone()),
                                ),
                        ),
                )
                .child(pills),
        );

    if !ctx.models_loading && !ctx.has_models {
        let on_settings = callbacks.on_open_settings.clone();
        container = container.child(
            h_flex()
                .id("empty-no-models-alert")
                .accessibility_id("tuka.chat.empty.no-models")
                .role(Role::Alert)
                .aria_label("尚未配置可用模型")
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
                                    a11y_label("empty-no-models-title", "尚未配置可用模型")
                                        .text_sm()
                                        .font_semibold(),
                                )
                                .child(
                                    a11y_label(
                                        "empty-no-models-desc",
                                        "配置 DeepSeek / OpenAI / Grok API Key 后即可直接分析与修改代码仓库。",
                                    )
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                                ),
                        ),
                )
                .child(
                    Button::new("empty-goto-settings")
                        .accessibility_id("tuka.chat.empty.goto-settings")
                        .accessibility_label("打开设置配置模型")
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
        let cb_click = callbacks.on_quick_prompt.clone();
        let cb_key = callbacks.on_quick_prompt.clone();
        let prompt_click = prompt.to_string();
        let prompt_key = prompt.to_string();
        let ring = theme.ring;
        let card = v_flex()
            .id(named_id(SharedString::from(id)))
            .accessibility_id(format!("tuka.chat.quick.{id}"))
            .role(Role::Button)
            .aria_label(title)
            .aria_description(subtitle)
            .focusable()
            .tab_stop(true)
            .flex_1()
            .min_w_0()
            .p_3p5()
            .gap_1p5()
            .rounded_lg()
            .bg(theme.sidebar)
            .border_1()
            .border_color(theme.border)
            .cursor_pointer()
            .focus_visible(move |s| s.border_color(ring))
            .hover(|s| {
                s.border_color(theme.primary.opacity(0.65))
                    .bg(theme.secondary.opacity(0.5))
            })
            .on_click(move |_, _, cx| cb_click(prompt_click.clone(), cx))
            .on_key_down(move |event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    cb_key(prompt_key.clone(), cx);
                }
            })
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
                .id("empty-quick-tasks")
                .role(Role::Group)
                .aria_label("快捷开发任务")
                .gap_2p5()
                .child(
                    a11y_heading("empty-quick-tasks-heading", 3, "快捷开发任务")
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground),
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
                    a11y_label(
                        "empty-shortcuts-hint",
                        "快捷键：⌘N 新任务 · ⌘B 侧栏 · ⌘I 检视器 · ⌘, 设置 · Esc 停止",
                    )
                    .text_xs()
                    .text_color(theme.muted_foreground),
                )
                .child(
                    Button::new("empty-manage-projects")
                        .accessibility_id("tuka.chat.empty.manage-projects")
                        .accessibility_label("添加或管理项目目录")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::FolderPlus).xsmall())
                        .label("添加项目目录")
                        .on_click(move |_, _, cx| on_projects(cx)),
                ),
        );

    container.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_turn(
    turn_idx: usize,
    total_turns: usize,
    turn: &DisplayTurn,
    show_assistant_header: bool,
    api: &ApiClient,
    expanded_thinking: &HashSet<String>,
    expanded_tools: &HashSet<String>,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let turn_id = format!("turn:{turn_idx}:{}", turn.key);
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
            let img_count = turn.images.len();
            let mut img_row = h_flex()
                .id(named_id(format!("{turn_id}:images")))
                .role(Role::List)
                .aria_label("图片附件")
                .flex_wrap()
                .gap_2();
            for (img_idx, img_att) in turn.images.iter().enumerate() {
                let img_label = if img_att.name.is_empty() {
                    format!("图片附件 {}", img_idx + 1)
                } else {
                    format!("图片附件：{}", img_att.name)
                };
                if !img_att.url.is_empty() {
                    let full_url = api.authenticated_media_url(&img_att.url);
                    img_row = img_row.child(
                        div()
                            .id(named_id(format!("{turn_id}:img:{img_idx}")))
                            .role(Role::Image)
                            .aria_label(img_label)
                            .aria_position_in_set(img_idx + 1)
                            .aria_size_of_set(img_count)
                            .rounded_md()
                            .overflow_hidden()
                            .border_1()
                            .border_color(theme.border)
                            .child(img(full_url).max_w(px(220.)).max_h(px(180.))),
                    );
                } else {
                    img_row = img_row.child(
                        h_flex()
                            .id(named_id(format!("{turn_id}:img:{img_idx}")))
                            .role(Role::Image)
                            .aria_label(img_label)
                            .aria_position_in_set(img_idx + 1)
                            .aria_size_of_set(img_count)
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
            let file_count = turn.files.len();
            let mut file_row = h_flex()
                .id(named_id(format!("{turn_id}:files")))
                .role(Role::List)
                .aria_label("文件附件")
                .flex_wrap()
                .gap_1p5();
            for (file_idx, file) in turn.files.iter().enumerate() {
                file_row = file_row.child(
                    h_flex()
                        .id(named_id(format!("{turn_id}:file:{file_idx}")))
                        .role(Role::ListItem)
                        .aria_label(format!("文件附件：{}", file.name))
                        .aria_position_in_set(file_idx + 1)
                        .aria_size_of_set(file_count)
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
                    .id(named_id(format!("{turn_id}:body")))
                    .role(Role::Paragraph)
                    .text_sm()
                    .line_height(px(22.))
                    .text_color(theme.foreground)
                    .child(a11y_label(
                        named_id(format!("{turn_id}:body:text")),
                        turn.markdown.raw_text().to_string(),
                    )),
            );
        }

        let mut header_row = h_flex().w_full().justify_between().items_center().child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(theme.primary))
                .child(
                    a11y_heading(named_id(format!("{turn_id}:heading")), 3, "任务指令")
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground),
                ),
        );

        if !turn.event_id.is_empty() {
            let eid = turn.event_id.clone();
            let cb = callbacks.on_rollback.clone();
            header_row = header_row.child(
                Button::new(named_id(SharedString::from(format!("rb:{turn_id}"))))
                    .accessibility_id(format!("tuka.chat.turn.{turn_idx}.rollback"))
                    .accessibility_label("回滚到此轮")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::RotateCcw).xsmall())
                    .label("回滚到此轮")
                    .on_click(move |_, _, cx| cb(eid.clone(), cx)),
            );
        }

        return v_flex()
            .id(named_id(turn_id))
            .accessibility_id(format!("tuka.chat.turn.{turn_idx}"))
            .role(Role::Article)
            .aria_label(format!("第 {} 条，任务指令", turn_idx + 1))
            .aria_position_in_set(turn_idx + 1)
            .aria_size_of_set(total_turns)
            .w_full()
            .pt_2()
            .gap_1p5()
            .child(header_row)
            .child(bubble)
            .into_any_element();
    }

    // Assistant turn: grouped cleanly without repeating "执行记录" headers on multi-step tool chains.
    let mut card = v_flex()
        .id(named_id(turn_id.clone()))
        .accessibility_id(format!("tuka.chat.turn.{turn_idx}"))
        .role(Role::Article)
        .aria_label(format!("第 {} 条，Tuka Agent 执行记录", turn_idx + 1))
        .aria_position_in_set(turn_idx + 1)
        .aria_size_of_set(total_turns)
        .w_full()
        .min_w_0()
        .gap_2();
    if show_assistant_header {
        card = card.child(
            h_flex()
                .items_center()
                .gap_1p5()
                .pt_1()
                .child(Icon::new(IconName::Bot).xsmall().text_color(theme.primary))
                .child(
                    a11y_heading(named_id(format!("{turn_id}:heading")), 3, "Tuka Agent")
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground),
                ),
        );
    }

    // 1. Hosted tool status pills (web_search / x_search / code_interpreter)
    if !turn.hosted_tools.is_empty() {
        let mut pills = h_flex()
            .id(named_id(format!("{turn_id}:hosted-tools")))
            .role(Role::Group)
            .aria_label("托管工具状态")
            .flex_wrap()
            .gap_1p5();
        for (ht_idx, ht) in turn.hosted_tools.iter().enumerate() {
            let in_progress = matches!(ht.status.as_str(), "searching" | "in_progress");
            let status_label = match ht.status.as_str() {
                "searching" | "in_progress" => "执行中…",
                "completed" => "已完成",
                other => other,
            };
            pills = pills.child(
                h_flex()
                    .id(named_id(format!("{turn_id}:ht:{ht_idx}")))
                    .role(Role::Status)
                    .aria_label(format!("{}，{status_label}", ht.name))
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
            .id(named_id(format!("{turn_id}:thinking")))
            .role(Role::Region)
            .aria_label("思考过程")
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
                    Button::new(named_id(SharedString::from(format!("btn:{turn_id}:think"))))
                        .accessibility_id(format!("tuka.chat.turn.{turn_idx}.thinking.toggle"))
                        .accessibility_label(label.clone())
                        .aria_expanded(is_open)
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
                a11y_label(
                    named_id(format!("{turn_id}:thinking:body")),
                    turn.thinking.clone(),
                )
                .pl_2p5()
                .pb_1p5()
                .border_l_2()
                .border_color(theme.border)
                .text_xs()
                .line_height(px(19.))
                .text_color(theme.muted_foreground),
            );
        }
        card = card.child(panel);
    }

    // 3. Semantic Coding Agent Tool Cards
    for (idx, tc) in turn.tool_calls.iter().enumerate() {
        let tool_key = format!("tool:{}:{}:{}", turn.key, tc.call_id, idx);
        let a11y_key = format!("{turn_id}:tool:{idx}");
        let is_open = expanded_tools.contains(&tool_key);
        card = card.child(render_semantic_tool_card(
            &tool_key, &a11y_key, tc, is_open, callbacks, cx,
        ));
    }

    // 4. Incremental Markdown formal output
    if !turn.markdown.raw_text().is_empty() {
        card = card.child(div().w_full().min_w_0().py_0p5().child(render_markdown_doc(
            &turn_id,
            &turn.markdown,
            cx,
        )));
    }

    // 5. Error banner
    if let Some(err) = &turn.error {
        let err_msg = format!("错误 [{}]: {}", err.code, err.message);
        card = card.child(
            h_flex()
                .id(named_id(format!("{turn_id}:error")))
                .role(Role::Alert)
                .aria_label(err_msg.clone())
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
                        .child(err_msg),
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
                Button::new(named_id(SharedString::from(format!("copy-turn:{turn_id}"))))
                    .accessibility_id(format!("tuka.chat.turn.{turn_idx}.copy"))
                    .accessibility_label("复制本轮回答")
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
                let usage_visible = format!(
                    "in {} · out {} · cache {} · total {}",
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cached_tokens,
                    usage.total_tokens
                );
                let usage_spoken = format!(
                    "Token 用量：输入 {}，输出 {}，缓存 {}，总计 {}",
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cached_tokens,
                    usage.total_tokens
                );
                footer = footer.child(
                    a11y_status(
                        named_id(format!("{turn_id}:usage")),
                        usage_spoken,
                        usage_visible,
                    )
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground),
                );
            }
        }
        card = card.child(footer);
    }

    card.into_any_element()
}

fn tool_status_spoken(tc: &ToolCallItem, is_error: bool) -> &'static str {
    if !tc.completed {
        "运行中"
    } else if is_error {
        "执行失败"
    } else {
        "已完成"
    }
}

fn render_semantic_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    match tc.name.as_str() {
        "Edit" => render_edit_tool_card(tool_key, a11y_key, tc, is_open, callbacks, cx),
        "Write" => render_write_tool_card(tool_key, a11y_key, tc, is_open, callbacks, cx),
        "Read" => render_read_tool_card(tool_key, a11y_key, tc, is_open, callbacks, cx),
        "Grep" | "Glob" => render_search_tool_card(tool_key, a11y_key, tc, is_open, callbacks, cx),
        "shell" | "bash" | "bash_session" => {
            render_shell_tool_card(tool_key, a11y_key, tc, is_open, callbacks, cx)
        }
        "browser_agent" => {
            render_browser_agent_tool_card(tool_key, a11y_key, tc, is_open, callbacks, cx)
        }
        _ => render_generic_tool_card(tool_key, a11y_key, tc, is_open, callbacks, cx),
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
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let path = arg_str(tc, "path");
    let display_path = if path.is_empty() { "file" } else { path };
    let old_s = arg_str(tc, "old_string");
    let new_s = arg_str(tc, "new_string");
    let (diff_lines, added, removed) = build_inline_diff_lines(old_s, new_s);
    let is_err = tool_result_has_error(tc);
    let status_word = tool_status_spoken(tc, is_err);
    let card_summary = format!("编辑 {display_path}，新增 {added} 行，删除 {removed} 行，{status_word}");
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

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
                .child(display_path.to_string()),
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
            Button::new(named_id(SharedString::from(format!("inspect:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.diff"))
                .accessibility_label(format!("在检视器中查看 {display_path} 的 Diff"))
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::FileDiff).xsmall())
                .label("Diff")
                .on_click(move |_, _, cx| on_inspect(inspect_path.clone(), cx)),
        );
    }

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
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
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.secondary.opacity(0.45))
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.75)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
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
                    SharedString::from(format!("diff:{a11y_key}")),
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
                a11y_alert(named_id(format!("err:{a11y_key}")), err_msg)
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(theme.danger.opacity(0.4))
                    .bg(theme.danger.opacity(0.08))
                    .text_xs()
                    .text_color(theme.danger),
            );
        }
    }

    card.into_any_element()
}

fn render_write_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let path = arg_str(tc, "path");
    let display_path = if path.is_empty() { "file" } else { path };
    let content = arg_str(tc, "content");
    let line_count = content.lines().count();
    let bytes = tc
        .result
        .as_ref()
        .and_then(|r| r.get("bytes_written"))
        .and_then(|v| v.as_u64())
        .unwrap_or(content.len() as u64);
    let is_err = tool_result_has_error(tc);
    let status_word = tool_status_spoken(tc, is_err);
    let card_summary = format!("写入 {display_path}，共 {line_count} 行，{bytes} 字节，{status_word}");
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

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
            Button::new(named_id(SharedString::from(format!("inspect:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.diff"))
                .accessibility_label(format!("在检视器中查看 {display_path} 的 Diff"))
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::FileDiff).xsmall())
                .label("Diff")
                .on_click(move |_, _, cx| on_inspect(inspect_path.clone(), cx)),
        );
    }

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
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
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.secondary.opacity(0.45))
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.75)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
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
                                .child(display_path.to_string()),
                        ),
                )
                .child(header_right),
        );

    if is_open && !content.is_empty() {
        let preview = truncate_text(content, 4000);
        card = card.child(
            div()
                .id(named_id(SharedString::from(format!("wbody:{a11y_key}"))))
                .role(Role::Code)
                .aria_label(format!("写入 {display_path} 的文件内容"))
                .aria_value(preview.clone())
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
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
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
    let status_word = tool_status_spoken(tc, is_err);
    let card_summary = if range_meta.is_empty() {
        format!("读取 {path}，{status_word}")
    } else {
        format!("读取 {path}，{range_meta}，{status_word}")
    };
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(theme.border.opacity(0.8))
        .bg(theme.secondary.opacity(0.28))
        .overflow_hidden()
        .child(
            h_flex()
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1()
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.6)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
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
                .id(named_id(SharedString::from(format!("rbody:{a11y_key}"))))
                .role(Role::Code)
                .aria_label(format!("读取 {path} 的文件内容"))
                .aria_value(shown.clone())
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
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let is_glob = tc.name == "Glob";
    let pattern = arg_str(tc, "pattern");
    let path = arg_str(tc, "path");
    let is_err = tool_result_has_error(tc);
    let status_word = tool_status_spoken(tc, is_err);
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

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

    let verb = if is_glob { "查找" } else { "搜索" };
    let card_summary = {
        let mut s = format!("{verb} {pattern}");
        if !path.is_empty() {
            s.push_str(&format!("，路径 {path}"));
        }
        if !count_meta.is_empty() {
            s.push_str(&format!("，{count_meta}"));
        }
        s.push_str(&format!("，{status_word}"));
        s
    };

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(theme.border.opacity(0.8))
        .bg(theme.secondary.opacity(0.28))
        .overflow_hidden()
        .child(
            h_flex()
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1()
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.6)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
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
                                .child(verb),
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
                .id(named_id(SharedString::from(format!("sbody:{a11y_key}"))))
                .role(Role::Code)
                .aria_label(format!("{verb}结果"))
                .aria_value(shown.clone())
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

fn render_shell_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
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

    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();
    let cmd_for_copy = cmd.to_string();

    let exit_spoken = if !tc.completed {
        "运行中".to_string()
    } else if timed_out {
        "执行超时".to_string()
    } else if let Some(code) = exit_code {
        format!("退出码 {code}")
    } else {
        tool_status_spoken(tc, is_err).to_string()
    };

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
    let card_summary = format!("终端命令 {}，{exit_spoken}", cmd_display.trim_start_matches("$ "));

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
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
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.secondary.opacity(0.55))
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.8)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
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
                            Button::new(named_id(SharedString::from(format!(
                                "cp-cmd:{a11y_key}"
                            ))))
                            .accessibility_id(format!("tuka.tool.{a11y_key}.copy-cmd"))
                            .accessibility_label("复制终端命令")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Copy).xsmall())
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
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
                    .id(named_id(format!("cmd:{a11y_key}")))
                    .role(Role::Code)
                    .aria_label("完整终端命令")
                    .aria_value(cmd.to_string())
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
            let out_text = truncate_text(stdout, max_chars);
            card = card.child(
                div()
                    .id(named_id(SharedString::from(format!("out:{a11y_key}"))))
                    .role(Role::Code)
                    .aria_label("标准输出")
                    .aria_value(out_text.clone())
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
                    .child(out_text),
            );
        }
        if !stderr.trim().is_empty() {
            let max_chars = if is_open { 3500 } else { 1200 };
            let err_text = truncate_text(stderr, max_chars);
            card = card.child(
                div()
                    .id(named_id(SharedString::from(format!("err:{a11y_key}"))))
                    .role(Role::Alert)
                    .aria_label("标准错误输出")
                    .aria_value(err_text.clone())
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
                    .child(err_text),
            );
        }
        if stdout.trim().is_empty() && stderr.trim().is_empty() && is_open {
            card = card.child(
                a11y_label_with(
                    named_id(format!("empty-out:{a11y_key}")),
                    "命令已执行，无标准输出",
                    "（命令已执行，无标准输出）",
                )
                .px_3()
                .py_1p5()
                .border_t_1()
                .border_color(theme.border.opacity(0.6))
                .text_xs()
                .text_color(theme.muted_foreground),
            );
        }
    }

    card.into_any_element()
}

fn render_browser_agent_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let is_err = tool_result_has_error(tc);
    let status_word = tool_status_spoken(tc, is_err);
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

    let task = arg_str(tc, "task");
    let start_url = arg_str(tc, "url");
    let browser = res_str(tc, "browser");
    let profile = res_str(tc, "profile");
    let current_url = res_str(tc, "current_url");
    let summary = res_str(tc, "summary");
    let err_msg = res_str(tc, "error");
    let steps = tc
        .result
        .as_ref()
        .and_then(|r| r.get("steps"))
        .and_then(|v| v.as_u64());

    let title_preview = if !task.is_empty() {
        task.lines().next().unwrap_or(task)
    } else if !start_url.is_empty() {
        start_url
    } else {
        "浏览器任务"
    };
    let card_summary = format!(
        "浏览器子代理 {}，{status_word}",
        title_preview.chars().take(80).collect::<String>()
    );

    let mut meta_parts: Vec<String> = Vec::new();
    if !browser.is_empty() {
        if !profile.is_empty() {
            meta_parts.push(format!("{browser} · {profile}"));
        } else {
            meta_parts.push(browser.to_string());
        }
    }
    if let Some(n) = steps {
        meta_parts.push(format!("{n} 步"));
    }
    let meta_badge = meta_parts.join(" · ");

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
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
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.65)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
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
                            Icon::new(IconName::Compass)
                                .xsmall()
                                .text_color(theme.primary),
                        )
                        .child(div().text_xs().font_medium().child("浏览器子代理"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(title_preview.chars().take(100).collect::<String>()),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_shrink_0()
                        .child(if meta_badge.is_empty() {
                            div()
                        } else {
                            div()
                                .px_1p5()
                                .py_px()
                                .rounded_sm()
                                .bg(theme.secondary.opacity(0.75))
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(meta_badge)
                        })
                        .child(render_tool_status_badge(tc, is_err, cx)),
                ),
        );

    let show_body = is_open || is_err;
    if show_body && tc.completed {
        if !current_url.is_empty() && is_open {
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
                    .truncate()
                    .child(format!("URL: {current_url}")),
            );
        }
        if !err_msg.is_empty() {
            card = card.child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.danger.opacity(0.35))
                    .bg(theme.danger.opacity(0.08))
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(theme.danger)
                    .child(truncate_text(err_msg, 2000)),
            );
        } else if !summary.is_empty() && is_open {
            card = card.child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(theme.foreground)
                    .child(truncate_text(summary, 4000)),
            );
        }
    }

    card.into_any_element()
}

fn render_generic_tool_card(
    tool_key: &str,
    a11y_key: &str,
    tc: &ToolCallItem,
    is_open: bool,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let is_err = tool_result_has_error(tc);
    let status_word = tool_status_spoken(tc, is_err);
    let toggle_click = tool_key.to_string();
    let toggle_key = tool_key.to_string();
    let cb_click = callbacks.on_toggle_tool.clone();
    let cb_key = callbacks.on_toggle_tool.clone();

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
    let card_summary = if summary.is_empty() {
        format!("工具 {}，{status_word}", tc.name)
    } else {
        format!(
            "工具 {}，{}，{status_word}",
            tc.name,
            summary.chars().take(80).collect::<String>()
        )
    };

    let mut card = v_flex()
        .id(named_id(format!("card:{a11y_key}")))
        .role(Role::Region)
        .aria_label(card_summary.clone())
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(theme.border.opacity(0.85))
        .bg(theme.secondary.opacity(0.35))
        .overflow_hidden()
        .child(
            h_flex()
                .id(named_id(SharedString::from(format!("hdr:{a11y_key}"))))
                .accessibility_id(format!("tuka.tool.{a11y_key}.toggle"))
                .role(Role::Button)
                .aria_label(card_summary)
                .aria_expanded(is_open)
                .focusable()
                .tab_stop(true)
                .border_b_1()
                .border_color(theme.transparent)
                .focus_visible(move |s| s.border_color(ring))
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.65)))
                .on_click(move |_, _, cx| cb_click(toggle_click.clone(), cx))
                .on_key_down(move |event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        cb_key(toggle_key.clone(), cx);
                    }
                })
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
            let args_text = format!("参数:\n{}", truncate_text(&pretty, 2000));
            card = card.child(
                div()
                    .id(named_id(format!("gargs:{a11y_key}")))
                    .role(Role::Code)
                    .aria_label("工具参数")
                    .aria_value(args_text.clone())
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .bg(theme.sidebar)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(args_text),
            );
        }
        if let Some(res) = &tc.result {
            let pretty = serde_json::to_string_pretty(res).unwrap_or_default();
            let res_text = format!("结果:\n{}", truncate_text(&pretty, 2500));
            card = card.child(
                div()
                    .id(named_id(format!("gres:{a11y_key}")))
                    .role(Role::Code)
                    .aria_label("工具结果")
                    .aria_value(res_text.clone())
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .bg(theme.sidebar)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(res_text),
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
