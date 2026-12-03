use crate::markdown::incremental::{CellAlign, IncrementalMarkdownDoc, InlineSpan, MdBlock};
use gpui::{
    AnyElement, App, ClipboardItem, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme, Icon, Sizable as _, StyledExt, h_flex, v_flex};
use gpui_kit_assets::IconName;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
    Hunk,
    Meta,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

/// Computes a clean inline diff between `old_str` and `new_str` by trimming
/// shared prefix and suffix lines while keeping up to 2 context lines around edits.
/// Returns `(lines, added_count, removed_count)`.
pub fn build_inline_diff_lines(old_str: &str, new_str: &str) -> (Vec<DiffLine>, usize, usize) {
    let old_lines: Vec<&str> = old_str.lines().collect();
    let new_lines: Vec<&str> = new_str.lines().collect();

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix + prefix < old_lines.len()
        && suffix + prefix < new_lines.len()
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    let removed = old_mid.len();
    let added = new_mid.len();

    let mut out = Vec::new();
    let ctx_before_start = prefix.saturating_sub(2);
    for line in &old_lines[ctx_before_start..prefix] {
        out.push(DiffLine {
            kind: DiffLineKind::Context,
            text: format!("  {}", expand_tabs(line)),
        });
    }
    for line in old_mid {
        out.push(DiffLine {
            kind: DiffLineKind::Removed,
            text: format!("- {}", expand_tabs(line)),
        });
    }
    for line in new_mid {
        out.push(DiffLine {
            kind: DiffLineKind::Added,
            text: format!("+ {}", expand_tabs(line)),
        });
    }
    let ctx_after_end = (old_lines.len() - suffix + 2).min(old_lines.len());
    for line in &old_lines[old_lines.len() - suffix..ctx_after_end] {
        out.push(DiffLine {
            kind: DiffLineKind::Context,
            text: format!("  {}", expand_tabs(line)),
        });
    }
    (out, added, removed)
}

fn expand_tabs(s: &str) -> String {
    if s.contains('\t') {
        s.replace('\t', "    ")
    } else {
        s.to_string()
    }
}

/// Parses standard unified diff text (`git diff` or ```diff blocks) into styled diff lines.
pub fn parse_unified_diff_lines(diff_text: &str) -> Vec<DiffLine> {
    diff_text
        .lines()
        .map(|line| {
            let kind = if line.starts_with("@@") {
                DiffLineKind::Hunk
            } else if line.starts_with("diff --git")
                || line.starts_with("index ")
                || line.starts_with("--- ")
                || line.starts_with("+++ ")
            {
                DiffLineKind::Meta
            } else if line.starts_with('+') {
                DiffLineKind::Added
            } else if line.starts_with('-') {
                DiffLineKind::Removed
            } else {
                DiffLineKind::Context
            };
            DiffLine {
                kind,
                text: expand_tabs(line),
            }
        })
        .collect()
}

/// Renders a list of classified `DiffLine` rows with high-contrast green/red/hunk highlights.
pub fn render_diff_lines(
    id: SharedString,
    lines: &[DiffLine],
    max_lines: Option<usize>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let limit = max_lines.unwrap_or(lines.len());
    let shown = &lines[..lines.len().min(limit)];
    let hidden = lines.len().saturating_sub(shown.len());

    let mut body = v_flex()
        .id(ElementId::Name(id))
        .w_full()
        .overflow_x_scroll()
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .line_height(px(18.));

    for line in shown {
        let (bg, fg) = match line.kind {
            DiffLineKind::Added => (theme.success.opacity(0.14), theme.success),
            DiffLineKind::Removed => (theme.danger.opacity(0.14), theme.danger),
            DiffLineKind::Hunk => (theme.info.opacity(0.12), theme.info),
            DiffLineKind::Meta => (theme.secondary.opacity(0.6), theme.muted_foreground),
            DiffLineKind::Context => (theme.transparent, theme.foreground.opacity(0.85)),
        };
        let display = if line.text.is_empty() {
            " ".to_string()
        } else {
            line.text.clone()
        };
        body = body.child(
            div()
                .w_full()
                .px_3()
                .py_px()
                .bg(bg)
                .text_color(fg)
                .whitespace_nowrap()
                .child(display),
        );
    }

    if hidden > 0 {
        body = body.child(
            div()
                .w_full()
                .px_3()
                .py_1()
                .bg(theme.secondary.opacity(0.4))
                .text_color(theme.muted_foreground)
                .child(format!("… 其余 {hidden} 行（点击展开查看完整 Diff）")),
        );
    }

    body.into_any_element()
}

/// Renders raw unified diff text with syntax-aware line colors.
pub fn render_unified_diff_view(
    id: SharedString,
    diff_text: &str,
    max_lines: Option<usize>,
    cx: &App,
) -> AnyElement {
    let lines = parse_unified_diff_lines(diff_text);
    render_diff_lines(id, &lines, max_lines, cx)
}

/// Renders an `IncrementalMarkdownDoc` block-by-block.
/// Committed blocks are keyed stably by index so streaming appends to the tail
/// do not invalidate earlier rendered blocks.
pub fn render_markdown_doc(turn_key: &str, doc: &IncrementalMarkdownDoc, cx: &App) -> AnyElement {
    let mut container = v_flex().gap_2().w_full().min_w_0();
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
                1 => px(19.),
                2 => px(16.5),
                3 => px(15.),
                _ => px(14.),
            };
            div()
                .id(ElementId::Name(id))
                .text_size(text_size)
                .font_semibold()
                .text_color(theme.foreground)
                .pt_1p5()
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
            .border_color(theme.primary.opacity(0.6))
            .bg(theme.secondary.opacity(0.25))
            .rounded_r_sm()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(render_inline_spans(spans, cx))
            .into_any_element(),
        MdBlock::CodeBlock { language, code } => {
            let lang_lower = language.trim().to_ascii_lowercase();
            let lang_label = if lang_lower.is_empty() {
                "code".to_string()
            } else {
                language.clone()
            };
            let is_diff = matches!(lang_lower.as_str(), "diff" | "patch");
            let is_shell = matches!(
                lang_lower.as_str(),
                "sh" | "bash" | "zsh" | "shell" | "console"
            );
            let icon_name = if is_diff {
                IconName::FileDiff
            } else if is_shell {
                IconName::Terminal
            } else {
                IconName::Code
            };
            let code_for_copy = code.clone();
            let copy_id = SharedString::from(format!("{id}:copy"));
            let body_id = SharedString::from(format!("{id}:body"));

            let code_body = if is_diff {
                render_unified_diff_view(body_id, code, None, cx)
            } else {
                div()
                    .id(ElementId::Name(body_id))
                    .w_full()
                    .overflow_x_scroll()
                    .px_3()
                    .py_2p5()
                    .text_xs()
                    .line_height(px(19.))
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.foreground)
                    .child(code.clone())
                    .into_any_element()
            };

            v_flex()
                .id(ElementId::Name(id))
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.sidebar)
                .overflow_hidden()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .px_3()
                        .py_1p5()
                        .bg(theme.secondary.opacity(0.6))
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Icon::new(icon_name)
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_color(theme.muted_foreground)
                                        .child(lang_label),
                                ),
                        )
                        .child(
                            Button::new(ElementId::Name(copy_id))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Copy).xsmall())
                                .label("复制")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        code_for_copy.clone(),
                                    ));
                                }),
                        ),
                )
                .child(code_body)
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
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(render_inline_spans(item_spans, cx)),
                        ),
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
        .rounded_lg()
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
                .min_w_0()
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
            let trimmed = val.trim();
            let cell_child: AnyElement =
                if trimmed.len() >= 2 && trimmed.starts_with('`') && trimmed.ends_with('`') {
                    div()
                        .px_1p5()
                        .py_px()
                        .rounded_sm()
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border.opacity(0.65))
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(trimmed[1..trimmed.len() - 1].to_string())
                        .into_any_element()
                } else {
                    div().child(val).into_any_element()
                };
            let cell = aligned_cell(alignments.get(col).copied().unwrap_or(CellAlign::Left))
                .flex_1()
                .min_w_0()
                .px_3()
                .py_1p5()
                .text_xs()
                .text_color(theme.foreground)
                .child(cell_child);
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
                        .px_1p5()
                        .py_px()
                        .rounded_sm()
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border.opacity(0.7))
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .text_color(theme.foreground)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_inline_diff_with_context_and_counts() {
        let old = "line1\nline2\nold_a\nold_b\nline5\nline6";
        let new = "line1\nline2\nnew_a\nline5\nline6";
        let (lines, added, removed) = build_inline_diff_lines(old, new);
        assert_eq!(added, 1);
        assert_eq!(removed, 2);
        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Removed && l.text == "- old_a")
        );
        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Added && l.text == "+ new_a")
        );
        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Context && l.text == "  line2")
        );
    }

    #[test]
    fn parses_unified_diff_line_kinds() {
        let diff = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,2 @@\n keep\n-old\n+new\n";
        let lines = parse_unified_diff_lines(diff);
        assert_eq!(lines[0].kind, DiffLineKind::Meta);
        assert_eq!(lines[3].kind, DiffLineKind::Hunk);
        assert_eq!(lines[4].kind, DiffLineKind::Context);
        assert_eq!(lines[5].kind, DiffLineKind::Removed);
        assert_eq!(lines[6].kind, DiffLineKind::Added);
    }
}
