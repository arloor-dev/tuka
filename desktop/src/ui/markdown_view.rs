use crate::markdown::incremental::{CellAlign, IncrementalMarkdownDoc, InlineSpan, MdBlock};
use gpui::{
    AnyElement, App, ClipboardItem, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme, Sizable as _, StyledExt, h_flex, v_flex};

/// Renders an `IncrementalMarkdownDoc` block-by-block.
/// Committed blocks are keyed stably by index so streaming appends to the tail
/// do not invalidate earlier rendered blocks.
pub fn render_markdown_doc(turn_key: &str, doc: &IncrementalMarkdownDoc, cx: &App) -> AnyElement {
    let mut container = v_flex().gap_2().w_full();
    for (idx, block) in doc.committed_blocks().iter().enumerate() {
        let block_id = SharedString::from(format!("{turn_key}:c:{idx}"));
        container = container.child(render_block(block_id, block, cx));
    }
    for (idx, block) in doc.tail_blocks().iter().enumerate() {
        let block_id = SharedString::from(format!("{turn_key}:t:{idx}"));
        container = container.child(render_block(block_id, block, cx));
    }
    container.into_any_element()
}

fn render_block(id: SharedString, block: &MdBlock, cx: &App) -> AnyElement {
    let theme = cx.theme();
    match block {
        MdBlock::Heading { level, spans } => {
            let text_size = match level {
                1 => px(20.),
                2 => px(17.),
                3 => px(15.),
                _ => px(14.),
            };
            div()
                .id(ElementId::Name(id))
                .text_size(text_size)
                .font_semibold()
                .text_color(theme.foreground)
                .pt_1()
                .child(render_inline_spans(spans, cx))
                .into_any_element()
        }
        MdBlock::Paragraph { spans } => div()
            .id(ElementId::Name(id))
            .text_sm()
            .line_height(px(22.))
            .text_color(theme.foreground)
            .child(render_inline_spans(spans, cx))
            .into_any_element(),
        MdBlock::BlockQuote { spans } => div()
            .id(ElementId::Name(id))
            .pl_3()
            .py_1()
            .border_l_2()
            .border_color(theme.border)
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(render_inline_spans(spans, cx))
            .into_any_element(),
        MdBlock::CodeBlock { language, code } => {
            let lang_label = if language.is_empty() {
                "code".to_string()
            } else {
                language.clone()
            };
            let code_for_copy = code.clone();
            let copy_id = SharedString::from(format!("{id}:copy"));
            v_flex()
                .id(ElementId::Name(id))
                .w_full()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .overflow_hidden()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .px_3()
                        .py_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(lang_label),
                        )
                        .child(
                            Button::new(ElementId::Name(copy_id))
                                .ghost()
                                .xsmall()
                                .label("复制")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        code_for_copy.clone(),
                                    ));
                                }),
                        ),
                )
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .text_xs()
                        .line_height(px(18.))
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.foreground)
                        .child(code.clone()),
                )
                .into_any_element()
        }
        MdBlock::List { ordered, items } => {
            let mut list = v_flex().id(ElementId::Name(id)).gap_1().pl_2();
            for (i, item_spans) in items.iter().enumerate() {
                let bullet = if *ordered {
                    format!("{}.", i + 1)
                } else {
                    "•".to_string()
                };
                list = list.child(
                    h_flex()
                        .items_start()
                        .gap_2()
                        .text_sm()
                        .line_height(px(21.))
                        .child(
                            div()
                                .text_color(theme.muted_foreground)
                                .min_w(px(18.))
                                .child(bullet),
                        )
                        .child(div().flex_1().child(render_inline_spans(item_spans, cx))),
                );
            }
            list.into_any_element()
        }
        MdBlock::Table {
            headers,
            alignments,
            rows,
        } => render_native_table(id, headers, alignments, rows, cx),
        MdBlock::ThematicBreak => div()
            .id(ElementId::Name(id))
            .w_full()
            .h(px(1.))
            .my_2()
            .bg(theme.border)
            .into_any_element(),
    }
}

/// Renders a standard GFM pipe table as a native GPUI grid table component.
fn render_native_table(
    id: SharedString,
    headers: &[String],
    alignments: &[CellAlign],
    rows: &[Vec<String>],
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let col_count = headers
        .len()
        .max(rows.iter().map(|r| r.len()).max().unwrap_or(0))
        .max(1);

    let mut table = v_flex()
        .id(ElementId::Name(id))
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .overflow_hidden();

    if !headers.is_empty() {
        let mut header_row = h_flex()
            .w_full()
            .bg(theme.secondary)
            .border_b_1()
            .border_color(theme.border);
        for col in 0..col_count {
            let label = headers.get(col).cloned().unwrap_or_default();
            let cell = aligned_cell(alignments.get(col).copied().unwrap_or(CellAlign::Left))
                .flex_1()
                .px_3()
                .py_1p5()
                .text_xs()
                .font_semibold()
                .text_color(theme.foreground)
                .child(label);
            header_row = header_row.child(cell);
        }
        table = table.child(header_row);
    }

    for (row_idx, row) in rows.iter().enumerate() {
        let mut r = h_flex()
            .w_full()
            .border_b_1()
            .border_color(theme.border)
            .bg(if row_idx % 2 == 1 {
                theme.muted.opacity(0.35)
            } else {
                theme.background
            });
        for col in 0..col_count {
            let val = row.get(col).cloned().unwrap_or_default();
            let cell = aligned_cell(alignments.get(col).copied().unwrap_or(CellAlign::Left))
                .flex_1()
                .px_3()
                .py_1p5()
                .text_xs()
                .text_color(theme.foreground)
                .child(val);
            r = r.child(cell);
        }
        table = table.child(r);
    }

    table.into_any_element()
}

fn aligned_cell(align: CellAlign) -> gpui::Div {
    match align {
        CellAlign::Center => h_flex().justify_center(),
        CellAlign::Right => h_flex().justify_end(),
        CellAlign::Left => h_flex().justify_start(),
    }
}

fn render_inline_spans(spans: &[InlineSpan], cx: &App) -> AnyElement {
    let theme = cx.theme();
    // Fast path for plain text paragraphs so line wrapping stays completely native.
    if spans
        .iter()
        .all(|s| matches!(s, InlineSpan::Text(_) | InlineSpan::LineBreak))
    {
        let mut flat = String::new();
        for s in spans {
            match s {
                InlineSpan::Text(t) => flat.push_str(t),
                InlineSpan::LineBreak => flat.push('\n'),
                _ => {}
            }
        }
        return div().child(flat).into_any_element();
    }

    let mut row = h_flex().flex_wrap().items_baseline().gap_0p5();
    for (idx, span) in spans.iter().enumerate() {
        match span {
            InlineSpan::Text(t) => {
                row = row.child(div().child(t.clone()));
            }
            InlineSpan::Strong(t) => {
                row = row.child(div().font_semibold().child(t.clone()));
            }
            InlineSpan::Emphasis(t) => {
                row = row.child(div().italic().child(t.clone()));
            }
            InlineSpan::Strikethrough(t) => {
                row = row.child(
                    div()
                        .line_through()
                        .text_color(theme.muted_foreground)
                        .child(t.clone()),
                );
            }
            InlineSpan::Code(code) => {
                row = row.child(
                    div()
                        .px_1()
                        .rounded_sm()
                        .bg(theme.secondary)
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .child(code.clone()),
                );
            }
            InlineSpan::Link { label, url } => {
                let target = url.clone();
                row = row.child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "link:{idx}:{url}"
                        ))))
                        .text_color(theme.link)
                        .underline()
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            cx.open_url(&target);
                        })
                        .child(label.clone()),
                );
            }
            InlineSpan::Image { alt, url } => {
                let shown = if alt.is_empty() {
                    url.clone()
                } else {
                    alt.clone()
                };
                row = row.child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(theme.secondary)
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("[图片: {shown}]")),
                );
            }
            InlineSpan::LineBreak => {
                row = row.child(div().w_full().h(px(2.)));
            }
        }
    }
    row.into_any_element()
}
