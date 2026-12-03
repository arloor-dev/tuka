use crate::api::client::ApiClient;
use crate::state::session_vm::{DisplayTurn, SessionViewModel};
use crate::ui::markdown_view::render_markdown_doc;
use gpui::{
    AnyElement, App, ElementId, IntoElement, ParentElement as _, SharedString, Styled, div, img, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme, Sizable as _, StyledExt, h_flex, v_flex};
use std::collections::HashSet;
use std::rc::Rc;

pub struct ChatTimelineCallbacks {
    pub on_toggle_thinking: Rc<dyn Fn(String, &mut App)>,
    pub on_toggle_tool: Rc<dyn Fn(String, &mut App)>,
    pub on_rollback: Rc<dyn Fn(String, &mut App)>,
}

pub fn render_chat_timeline(
    vm: &SessionViewModel,
    api: &ApiClient,
    expanded_thinking: &HashSet<String>,
    expanded_tools: &HashSet<String>,
    callbacks: &ChatTimelineCallbacks,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();

    if vm.turns.is_empty() {
        return v_flex()
            .size_full()
            .items_start()
            .gap_3()
            .p_8()
            .child(div().text_3xl().font_semibold().child("开始开发任务"))
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("选择 Project，描述目标；Tuka 将检查代码、执行修改并验证结果。"),
            )
            .into_any_element();
    }

    let mut list = v_flex().w_full().gap_4().p_5();
    for turn in &vm.turns {
        list = list.child(render_turn(
            turn,
            api,
            expanded_thinking,
            expanded_tools,
            callbacks,
            cx,
        ));
    }
    list.into_any_element()
}

fn render_turn(
    turn: &DisplayTurn,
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
            .bg(theme.secondary)
            .border_1()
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
                        div()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(theme.muted)
                            .text_xs()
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
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .bg(theme.muted)
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("📎 {}", file.name)),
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

        let mut footer = h_flex().justify_end().items_center().gap_2();
        if !turn.event_id.is_empty() {
            let eid = turn.event_id.clone();
            let cb = callbacks.on_rollback.clone();
            footer = footer.child(
                Button::new(ElementId::Name(SharedString::from(format!(
                    "rb:{}",
                    turn.key
                ))))
                .ghost()
                .xsmall()
                .label("回滚到此轮")
                .on_click(move |_, _, cx| cb(eid.clone(), cx)),
            );
        }

        return v_flex()
            .w_full()
            .items_start()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child("任务指令"),
            )
            .child(bubble)
            .child(footer)
            .into_any_element();
    }

    // Assistant turn: separate components for hosted tools, thinking, tool calls, markdown body, usage, error.
    let mut card = v_flex().w_full().gap_2().child(
        div()
            .text_xs()
            .font_semibold()
            .text_color(theme.muted_foreground)
            .child("执行记录"),
    );

    // 1. Hosted tool status pills (web_search / x_search / code_interpreter)
    if !turn.hosted_tools.is_empty() {
        let mut pills = h_flex().flex_wrap().gap_1p5();
        for ht in &turn.hosted_tools {
            let status_label = match ht.status.as_str() {
                "searching" | "in_progress" => "执行中...",
                "completed" => "已完成",
                other => other,
            };
            pills = pills.child(
                div()
                    .px_2()
                    .py_0p5()
                    .rounded_full()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("🔍 {} · {}", ht.name, status_label)),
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
        let header_label = if turn.partial {
            if is_open {
                "▾ 思考过程（进行中）"
            } else {
                "▸ 思考过程（进行中）"
            }
        } else if is_open {
            "▾ 思考过程"
        } else {
            "▸ 思考过程"
        };
        let mut panel = v_flex()
            .w_full()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted.opacity(0.35))
            .px_3()
            .py_1p5()
            .gap_1p5()
            .child(
                Button::new(ElementId::Name(SharedString::from(format!(
                    "btn:{think_key}"
                ))))
                .ghost()
                .xsmall()
                .label(header_label)
                .on_click(move |_, _, cx| cb(toggle_key.clone(), cx)),
            );
        if is_open {
            panel = panel.child(
                div()
                    .text_xs()
                    .line_height(px(19.))
                    .text_color(theme.muted_foreground)
                    .child(turn.thinking.clone()),
            );
        }
        card = card.child(panel);
    }

    // 3. Structured Tool Call / Result cards
    for (idx, tc) in turn.tool_calls.iter().enumerate() {
        let tool_key = format!("tool:{}:{}:{}", turn.key, tc.call_id, idx);
        let is_open = expanded_tools.contains(&tool_key);
        let toggle_key = tool_key.clone();
        let cb = callbacks.on_toggle_tool.clone();
        let status_dot = if tc.completed { "✓" } else { "⋯" };
        let mut box_el = v_flex()
            .w_full()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.6))
            .px_3()
            .py_1p5()
            .gap_1p5()
            .child(
                h_flex().justify_between().items_center().child(
                    Button::new(ElementId::Name(SharedString::from(format!(
                        "btn:{tool_key}"
                    ))))
                    .ghost()
                    .xsmall()
                    .label(format!(
                        "{} 工具 {} ({})",
                        if is_open { "▾" } else { "▸" },
                        tc.name,
                        status_dot
                    ))
                    .on_click(move |_, _, cx| cb(toggle_key.clone(), cx)),
                ),
            );
        if let Some(args) = &tc.args {
            let summary = args
                .get("command")
                .or_else(|| args.get("path"))
                .or_else(|| args.get("pattern"))
                .and_then(|value| value.as_str())
                .unwrap_or("");
            if !summary.is_empty() {
                box_el = box_el.child(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .child(summary.chars().take(180).collect::<String>()),
                );
            }
        }
        if is_open {
            if let Some(args) = &tc.args {
                let pretty = serde_json::to_string_pretty(args).unwrap_or_default();
                box_el = box_el.child(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .child(format!("参数:\n{pretty}")),
                );
            }
            if let Some(res) = &tc.result {
                let mut pretty = serde_json::to_string_pretty(res).unwrap_or_default();
                if pretty.len() > 2000 {
                    let mut boundary = 2000;
                    while !pretty.is_char_boundary(boundary) {
                        boundary -= 1;
                    }
                    pretty.truncate(boundary);
                    pretty.push_str("\n…(已截断)");
                }
                box_el = box_el.child(
                    div()
                        .pt_1()
                        .border_t_1()
                        .border_color(theme.border)
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.foreground)
                        .child(format!("结果:\n{pretty}")),
                );
            }
        }
        card = card.child(box_el);
    }

    // 4. Incremental Markdown formal output
    if !turn.markdown.raw_text().is_empty() {
        card = card.child(render_markdown_doc(&turn.key, &turn.markdown, cx));
    }

    // 5. Error banner
    if let Some(err) = &turn.error {
        card = card.child(
            div()
                .w_full()
                .rounded_md()
                .border_1()
                .border_color(theme.danger)
                .bg(theme.danger.opacity(0.1))
                .px_3()
                .py_2()
                .text_xs()
                .text_color(theme.danger)
                .child(format!("错误 [{}]: {}", err.code, err.message)),
        );
    }

    // 6. Token usage footer
    if let Some(usage) = &turn.usage {
        if usage.total_tokens > 0 {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "Tokens: 输入 {} · 输出 {} · 缓存 {} · 总计 {}",
                        usage.input_tokens,
                        usage.output_tokens,
                        usage.cached_tokens,
                        usage.total_tokens
                    )),
            );
        }
    }

    card.into_any_element()
}
