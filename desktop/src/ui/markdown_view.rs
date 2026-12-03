use crate::api::client::ApiClient;
use crate::markdown::incremental::{CellAlign, IncrementalMarkdownDoc, InlineSpan, MdBlock};
use crate::ui::a11y::{a11y_label, a11y_label_with, a11y_status, is_activation_key, named_id};
use gpui::{
    AnyElement, App, ClipboardItem, InteractiveElement as _, IntoElement, Orientation,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled, div, px,
};
use gpui::{ImageSource, StyledImage as _, img};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme, Icon, Sizable as _, StyledExt, h_flex, v_flex};
use gpui_kit_assets::IconName;
use reqwest::Url;
use std::path::Path;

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

    let added_count = lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Added)
        .count();
    let removed_count = lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Removed)
        .count();
    let summary = format!(
        "代码差异，共 {} 行，新增 {} 行，删除 {} 行",
        lines.len(),
        added_count,
        removed_count
    );
    let shown_text = shown
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let mut body = v_flex()
        .id(named_id(id.clone()))
        .role(Role::Code)
        .aria_label(summary)
        .aria_value(shown_text)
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
        let hidden_text = format!("… 其余 {hidden} 行（点击展开查看完整 Diff）");
        body = body.child(
            a11y_status(
                named_id(format!("{id}:hidden")),
                format!("已折叠其余 {hidden} 行差异，点击展开查看完整 Diff"),
                hidden_text,
            )
            .w_full()
            .px_3()
            .py_1()
            .bg(theme.secondary.opacity(0.4))
            .text_color(theme.muted_foreground),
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
pub fn render_markdown_doc(
    turn_key: &str,
    doc: &IncrementalMarkdownDoc,
    workspace_root: &str,
    api: &ApiClient,
    cx: &App,
) -> AnyElement {
    let mut container = v_flex()
        .id(named_id(format!("{turn_key}:md")))
        .role(Role::Document)
        .aria_label("回复内容")
        .gap_2()
        .w_full()
        .min_w_0();
    for (idx, block) in doc.committed_blocks().iter().enumerate() {
        let block_id = SharedString::from(format!("{turn_key}:c:{idx}"));
        container = container.child(render_block(block_id, block, workspace_root, api, cx));
    }
    for (idx, block) in doc.tail_blocks().iter().enumerate() {
        let block_id = SharedString::from(format!("{turn_key}:t:{idx}"));
        container = container.child(render_block(block_id, block, workspace_root, api, cx));
    }
    container.into_any_element()
}

pub(crate) fn inline_spans_plain_text(spans: &[InlineSpan]) -> String {
    let mut out = String::new();
    for span in spans {
        match span {
            InlineSpan::Text(t)
            | InlineSpan::Strong(t)
            | InlineSpan::Emphasis(t)
            | InlineSpan::Strikethrough(t)
            | InlineSpan::Code(t) => out.push_str(t),
            InlineSpan::Link { label, url } => {
                if label.is_empty() {
                    out.push_str(url);
                } else {
                    out.push_str(label);
                }
            }
            InlineSpan::Image { alt, url } => {
                if alt.is_empty() {
                    out.push_str(url);
                } else {
                    out.push_str(alt);
                }
            }
            InlineSpan::LineBreak => out.push('\n'),
        }
    }
    out
}

fn render_block(
    id: SharedString,
    block: &MdBlock,
    workspace_root: &str,
    api: &ApiClient,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    match block {
        MdBlock::Heading { level, spans } => {
            let text_size = match level {
                1 => px(19.),
                2 => px(16.5),
                3 => px(15.),
                _ => px(14.),
            };
            let heading_label = inline_spans_plain_text(spans);
            let has_interactive_or_media = spans
                .iter()
                .any(|s| matches!(s, InlineSpan::Link { .. } | InlineSpan::Image { .. }));
            div()
                .id(named_id(id.clone()))
                .role(Role::Heading)
                .aria_level((*level).clamp(1, 6) as usize)
                .aria_label(heading_label)
                .text_size(text_size)
                .font_semibold()
                .text_color(theme.foreground)
                .pt_1p5()
                .child(render_inline_spans(
                    &id,
                    spans,
                    has_interactive_or_media,
                    workspace_root,
                    api,
                    cx,
                ))
                .into_any_element()
        }
        MdBlock::Paragraph { spans } => div()
            .id(named_id(id.clone()))
            .role(Role::Paragraph)
            .text_sm()
            .line_height(px(22.))
            .text_color(theme.foreground)
            .child(render_inline_spans(
                &id,
                spans,
                true,
                workspace_root,
                api,
                cx,
            ))
            .into_any_element(),
        MdBlock::BlockQuote { spans } => div()
            .id(named_id(id.clone()))
            .role(Role::Blockquote)
            .pl_3()
            .py_1()
            .border_l_2()
            .border_color(theme.primary.opacity(0.6))
            .bg(theme.secondary.opacity(0.25))
            .rounded_r_sm()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(render_inline_spans(
                &id,
                spans,
                true,
                workspace_root,
                api,
                cx,
            ))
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
            let copy_a11y_id = SharedString::from(format!("tuka.md.{id}.copy"));
            let body_id = SharedString::from(format!("{id}:body"));

            let code_body = if is_diff {
                render_unified_diff_view(body_id, code, None, cx)
            } else {
                a11y_label(named_id(body_id), code.clone())
                    .w_full()
                    .overflow_x_scroll()
                    .px_3()
                    .py_2p5()
                    .text_xs()
                    .line_height(px(19.))
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.foreground)
                    .into_any_element()
            };

            v_flex()
                .id(named_id(id.clone()))
                .role(Role::Code)
                .aria_label(format!("{lang_label} 代码块"))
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
                                    a11y_label_with(
                                        named_id(format!("{id}:lang")),
                                        format!("代码语言：{lang_label}"),
                                        lang_label.clone(),
                                    )
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.muted_foreground),
                                ),
                        )
                        .child(
                            Button::new(named_id(copy_id))
                                .accessibility_id(copy_a11y_id)
                                .accessibility_label(format!("复制 {lang_label} 代码"))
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
            let item_count = items.len();
            let mut list = v_flex()
                .id(named_id(id.clone()))
                .role(Role::List)
                .aria_label(if *ordered {
                    "有序列表"
                } else {
                    "无序列表"
                })
                .gap_1()
                .pl_2();
            for (i, item_spans) in items.iter().enumerate() {
                let bullet = if *ordered {
                    format!("{}.", i + 1)
                } else {
                    "•".to_string()
                };
                let item_id = format!("{id}:li:{i}");
                list = list.child(
                    h_flex()
                        .id(named_id(item_id.clone()))
                        .role(Role::ListItem)
                        .aria_position_in_set(i + 1)
                        .aria_size_of_set(item_count)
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
                        .child(div().flex_1().min_w_0().child(render_inline_spans(
                            &item_id,
                            item_spans,
                            true,
                            workspace_root,
                            api,
                            cx,
                        ))),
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
            .id(named_id(id))
            .role(Role::Splitter)
            .aria_orientation(Orientation::Horizontal)
            .aria_label("分隔线")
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
    let has_header = !headers.is_empty();
    let total_rows = rows.len() + usize::from(has_header);

    let mut table = v_flex()
        .id(named_id(id.clone()))
        .role(Role::Table)
        .aria_label("数据表格")
        .aria_row_count(total_rows)
        .aria_column_count(col_count)
        .w_full()
        .min_w(px(96. * col_count as f32))
        .rounded_lg()
        .border_1()
        .border_color(theme.border)
        .overflow_hidden();

    if has_header {
        let mut header_row = h_flex()
            .id(named_id(format!("{id}:thead")))
            .role(Role::Row)
            .aria_row_index(1)
            .w_full()
            .bg(theme.secondary)
            .border_b_1()
            .border_color(theme.border);
        for col in 0..col_count {
            let label = headers.get(col).cloned().unwrap_or_default();
            let cell = aligned_cell(alignments.get(col).copied().unwrap_or(CellAlign::Left))
                .id(named_id(format!("{id}:th:{col}")))
                .role(Role::ColumnHeader)
                .aria_row_index(1)
                .aria_column_index(col + 1)
                .aria_label(label.clone())
                .flex_1()
                .min_w_0()
                .px_2()
                .py_2()
                .line_height(px(18.))
                .text_xs()
                .font_semibold()
                .text_color(theme.foreground)
                .child(label);
            header_row = header_row.child(cell);
        }
        table = table.child(header_row);
    }

    for (row_idx, row) in rows.iter().enumerate() {
        let aria_row = row_idx + 1 + usize::from(has_header);
        let mut r = h_flex()
            .id(named_id(format!("{id}:tr:{row_idx}")))
            .role(Role::Row)
            .aria_row_index(aria_row)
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
            let (spoken_val, cell_child): (String, AnyElement) =
                if trimmed.len() >= 2 && trimmed.starts_with('`') && trimmed.ends_with('`') {
                    let inner = trimmed[1..trimmed.len() - 1].to_string();
                    (
                        inner.clone(),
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
                            .child(inner)
                            .into_any_element(),
                    )
                } else {
                    (val.clone(), div().child(val).into_any_element())
                };
            let cell = aligned_cell(alignments.get(col).copied().unwrap_or(CellAlign::Left))
                .id(named_id(format!("{id}:td:{row_idx}:{col}")))
                .role(Role::Cell)
                .aria_row_index(aria_row)
                .aria_column_index(col + 1)
                .aria_label(spoken_val)
                .flex_1()
                .min_w_0()
                .px_2()
                .py_2()
                .line_height(px(18.))
                .text_xs()
                .text_color(theme.foreground)
                .child(cell_child);
            r = r.child(cell);
        }
        table = table.child(r);
    }

    div()
        .id(named_id(format!("{id}:viewport")))
        .w_full()
        .min_w_0()
        .overflow_x_scroll()
        .child(table)
        .into_any_element()
}

fn aligned_cell(align: CellAlign) -> gpui::Div {
    match align {
        CellAlign::Center => div().text_center(),
        CellAlign::Right => div().text_right(),
        CellAlign::Left => div().text_left(),
    }
}

fn workspace_file_url(root: &str, reference: &str) -> Option<Url> {
    if root.is_empty() || reference.is_empty() || reference.starts_with(['#', '?']) {
        return None;
    }
    let base = Url::from_directory_path(root).ok()?;
    let url = if Path::new(reference).is_absolute() {
        Url::from_file_path(reference).ok()?
    } else {
        base.join(reference).ok()?
    };
    let path = url.to_file_path().ok()?;
    path.starts_with(root).then_some(url)
}

// Parentheses immediately surrounding a link share its flex item, so line
// wrapping can move the entire citation while the link stays independently focusable.
fn link_parentheses(spans: &[InlineSpan], index: usize) -> (&str, &str) {
    if !matches!(spans.get(index), Some(InlineSpan::Link { .. })) {
        return ("", "");
    }
    let before = index.checked_sub(1).and_then(|i| spans.get(i));
    let after = spans.get(index + 1);
    if let (Some(InlineSpan::Text(left)), Some(InlineSpan::Text(right))) = (before, after) {
        for (open, close) in [("(", ")"), ("（", "）")] {
            if left.ends_with(open) && right.starts_with(close) {
                return (open, close);
            }
        }
    }
    ("", "")
}

fn render_inline_spans(
    block_id: &str,
    spans: &[InlineSpan],
    expose_text_nodes: bool,
    workspace_root: &str,
    api: &ApiClient,
    cx: &App,
) -> AnyElement {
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
        if expose_text_nodes {
            return a11y_label(named_id(format!("{block_id}:text")), flat).into_any_element();
        }
        return div().child(flat).into_any_element();
    }

    let mut row = h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .items_baseline()
        .gap_0p5();
    // Flex wrapping moves whole spans. Bound each span as well so GPUI
    // measures its text with a definite width when it occupies a full line.
    let span_box = || div().min_w_0().max_w_full();
    for (idx, span) in spans.iter().enumerate() {
        match span {
            InlineSpan::Text(t)
            | InlineSpan::Strong(t)
            | InlineSpan::Emphasis(t)
            | InlineSpan::Strikethrough(t) => {
                let mut text = t.as_str();
                if matches!(span, InlineSpan::Text(_)) {
                    let (_, prefix) = idx
                        .checked_sub(1)
                        .map(|i| link_parentheses(spans, i))
                        .unwrap_or_default();
                    let (suffix, _) = link_parentheses(spans, idx + 1);
                    text = &text[prefix.len()..text.len() - suffix.len()];
                    if text.is_empty() {
                        continue;
                    }
                }
                let item = match span {
                    InlineSpan::Strong(_) => span_box().font_semibold(),
                    InlineSpan::Emphasis(_) => span_box().italic(),
                    InlineSpan::Strikethrough(_) => {
                        span_box().line_through().text_color(theme.muted_foreground)
                    }
                    _ => span_box(),
                };
                if expose_text_nodes {
                    row = row.child(
                        item.id(named_id(format!("{block_id}:span:{idx}")))
                            .role(Role::Label)
                            .aria_label(text.to_owned())
                            .child(text.to_owned()),
                    );
                } else {
                    row = row.child(item.child(text.to_owned()));
                }
            }
            InlineSpan::Code(code) => {
                if expose_text_nodes {
                    row = row.child(
                        span_box()
                            .id(named_id(format!("{block_id}:code:{idx}")))
                            .role(Role::Code)
                            .aria_label(code.clone())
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
                } else {
                    row = row.child(
                        span_box()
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
            }
            InlineSpan::Link { label, url } => {
                let target_click = workspace_file_url(workspace_root, url)
                    .map(String::from)
                    .unwrap_or_else(|| url.clone());
                let target_key = target_click.clone();
                let spoken_label = if label.is_empty() {
                    url.clone()
                } else {
                    label.clone()
                };
                let link = span_box()
                    .id(named_id(format!("{block_id}:link:{idx}")))
                    .role(Role::Link)
                    .aria_label(spoken_label)
                    .aria_description(url.clone())
                    .focusable()
                    .tab_stop(true)
                    .rounded_sm()
                    .focus_visible(|s| s.bg(theme.ring.opacity(0.15)))
                    .text_color(theme.link)
                    .underline()
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        cx.open_url(&target_click);
                    })
                    .on_key_down(move |event, _, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            cx.open_url(&target_key);
                        }
                    })
                    .child(label.clone());
                let (open, close) = link_parentheses(spans, idx);
                if open.is_empty() {
                    row = row.child(link);
                } else {
                    row = row.child(
                        h_flex()
                            .items_baseline()
                            .min_w_0()
                            .max_w_full()
                            .child(div().flex_none().child(open.to_owned()))
                            .child(link)
                            .child(div().flex_none().child(close.to_owned())),
                    );
                }
            }
            InlineSpan::Image { alt, url } => {
                let shown = if alt.is_empty() {
                    url.clone()
                } else {
                    alt.clone()
                };
                let source: Option<ImageSource> =
                    if url.starts_with("tuka-media://") || url.starts_with("/api/chat/media/") {
                        Some(api.authenticated_media_url(url).into())
                    } else if url.starts_with("http://") || url.starts_with("https://") {
                        Some(api.authenticated_image_proxy_url(url).into())
                    } else {
                        workspace_file_url(workspace_root, url)
                            .and_then(|url| url.to_file_path().ok())
                            .map(Into::into)
                    };
                let fallback = format!("图片加载失败：{shown}");
                let preview = match source {
                    Some(source) => img(source)
                        .max_w_full()
                        .max_h(px(400.))
                        .with_fallback(move || div().child(fallback.clone()).into_any_element())
                        .into_any_element(),
                    None => div().child(fallback).into_any_element(),
                };
                row = row.child(
                    div()
                        .id(named_id(format!("{block_id}:img:{idx}")))
                        .role(Role::Image)
                        .aria_label(shown)
                        .max_w_full()
                        .overflow_hidden()
                        .child(preview),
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
    fn parenthesized_citations_wrap_as_one_item() {
        for (open, domain, close) in [
            ("(", "statusgator.com", ")"),
            ("（", "discuss.ai.google.dev", "）"),
        ] {
            let markdown = format!("再试。{open}[{domain}](https://{domain}){close}后文");
            let doc = IncrementalMarkdownDoc::from_complete(&markdown);
            let Some(MdBlock::Paragraph { spans }) = doc
                .committed_blocks()
                .first()
                .or_else(|| doc.tail_blocks().first())
            else {
                panic!("expected paragraph")
            };
            assert_eq!(link_parentheses(spans, 1), (open, close));
            assert_eq!(link_parentheses(spans, 0), ("", ""));
        }
    }

    #[test]
    fn resolves_workspace_image_names_from_markdown() {
        let root = std::env::temp_dir();
        let root_text = root.to_str().unwrap();
        let image = workspace_file_url(root_text, "./satellite%20map.png").unwrap();
        assert_eq!(
            image.to_file_path().unwrap(),
            root.join("satellite map.png")
        );
        assert!(workspace_file_url(root_text, "../outside.png").is_none());
        assert!(workspace_file_url(root_text, "https://example.com/map.png").is_none());
    }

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

    #[test]
    fn inline_spans_plain_text_flattens_rich_spans() {
        let spans = vec![
            InlineSpan::Text("Hello ".into()),
            InlineSpan::Strong("Rust".into()),
            InlineSpan::Emphasis("!".into()),
            InlineSpan::Strikethrough("old".into()),
            InlineSpan::Link {
                label: "Docs".into(),
                url: "https://example.com".into(),
            },
            InlineSpan::Link {
                label: "".into(),
                url: "https://fallback.example".into(),
            },
            InlineSpan::Image {
                alt: "Diagram".into(),
                url: "https://img.example/a.png".into(),
            },
            InlineSpan::Image {
                alt: "".into(),
                url: "https://img.example/b.png".into(),
            },
            InlineSpan::Code("cargo test".into()),
            InlineSpan::LineBreak,
        ];
        assert_eq!(
            inline_spans_plain_text(&spans),
            "Hello Rust!oldDocshttps://fallback.exampleDiagramhttps://img.example/b.pngcargo test\n"
        );
    }
}
