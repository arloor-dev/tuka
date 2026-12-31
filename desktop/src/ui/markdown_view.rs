use crate::api::client::ApiClient;
pub use crate::markdown::diff::{DiffLine, DiffLineKind};
use crate::markdown::incremental::{
    CellAlign, CodeText, CodeTokenKind, IncrementalMarkdownDoc, InlineSpan, InlineStyle, MdBlock,
};
use crate::ui::a11y::{a11y_label_with, a11y_status, is_activation_key, named_id};
use crate::ui::app_shell::copy_button_lazy;
use crate::ui::image_cache::{fit_inline_box, lookup_image_dimensions};
use crate::ui::image_viewer::{ImagePreviewItem, OnPreviewImage, resolve_markdown_image_source};
use crate::ui::mermaid;
use crate::ui::selectable_text::{CellSurface, SelectableRichText, TableClicks, selectable_text};
use crate::ui::theme::typography;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClipboardItem, Context, FontStyle, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, MouseButton, Orientation, ParentElement as _, Pixels,
    RenderOnce, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    StrikethroughStyle, Styled, UnderlineStyle, Window, div, px,
};
use gpui::{StyledImage as _, img};
use gpui_base::GlobalState;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme, Icon, Sizable as _, StyledExt, h_flex, v_flex};
use gpui_kit_assets::IconName;
use reqwest::Url;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn expand_tabs(s: &str) -> String {
    if s.contains('\t') {
        s.replace('\t', "    ")
    } else {
        s.to_string()
    }
}

/// Patch bodies have no unified-diff file headers: even `+++ ` is added text.
pub fn patch_diff_lines(body: &str, limit: usize) -> Vec<DiffLine> {
    body.lines()
        .filter(|line| line.trim_end() != "*** End of File")
        .take(limit)
        .map(|line| {
            let (kind, text) = if let Some(s) = line.strip_prefix('+') {
                (DiffLineKind::Added, format!("+ {s}"))
            } else if let Some(s) = line.strip_prefix('-') {
                (DiffLineKind::Removed, format!("- {s}"))
            } else if line.starts_with("@@") {
                (DiffLineKind::Hunk, line.to_string())
            } else {
                (DiffLineKind::Context, format!(" {line}"))
            };
            let text = if text.contains('\t') {
                expand_tabs(&text)
            } else {
                text
            };
            DiffLine { kind, text }
        })
        .collect()
}

/// Parses standard unified diff text (`git diff` or ```diff blocks) into styled diff lines.
pub fn parse_unified_diff_lines(diff_text: &str) -> Vec<DiffLine> {
    diff_text
        .lines()
        .map(|line| {
            let kind = if line.starts_with("@@") {
                DiffLineKind::Hunk
            } else if line.starts_with("diff --git")
                || line.starts_with("Submodule ")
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
    shown: &[DiffLine],
    total: usize,
    added_count: usize,
    removed_count: usize,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let hidden = total.saturating_sub(shown.len());
    let summary =
        format!("代码差异，共 {total} 行，新增 {added_count} 行，删除 {removed_count} 行");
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

    for (line_idx, line) in shown.iter().enumerate() {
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
                .child(selectable_text(
                    named_id(format!("{id}:line:{line_idx}")),
                    display,
                )),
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
    let shown = &lines[..lines.len().min(max_lines.unwrap_or(usize::MAX))];
    let added = lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Added)
        .count();
    let removed = lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Removed)
        .count();
    render_diff_lines(id, shown, lines.len(), added, removed, cx)
}

/// Renders an `IncrementalMarkdownDoc` block-by-block.
/// Committed blocks are keyed stably by index so streaming appends to the tail
/// do not invalidate earlier rendered blocks.
pub fn render_markdown_doc(
    turn_key: &str,
    doc: &IncrementalMarkdownDoc,
    workspace_root: &str,
    api: &ApiClient,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    render_markdown_doc_styled(
        None,
        turn_key,
        doc,
        workspace_root,
        None,
        api,
        false,
        on_preview_image,
        cx,
    )
}

/// Renders an `IncrementalMarkdownDoc` with an optional document directory used to
/// resolve relative Markdown links (such as `./sibling.md` or `../README.md`)
/// before falling back to `workspace_root`.
pub fn render_markdown_doc_with_base(
    turn_key: &str,
    doc: &IncrementalMarkdownDoc,
    workspace_root: &str,
    base_dir: Option<&str>,
    api: &ApiClient,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    render_markdown_doc_styled(
        None,
        turn_key,
        doc,
        workspace_root,
        base_dir,
        api,
        false,
        on_preview_image,
        cx,
    )
}

pub(super) fn render_reply_doc(
    stage: Option<super::terminal::Reply<'_>>,
    turn_key: &str,
    doc: &IncrementalMarkdownDoc,
    workspace_root: &str,
    api: &ApiClient,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    render_markdown_doc_styled(
        stage,
        turn_key,
        doc,
        workspace_root,
        None,
        api,
        false,
        on_preview_image,
        cx,
    )
}

/// Renders a compact Markdown document (smaller typography & tighter spacing)
/// suitable for thinking panels and subagent detail drawers.
pub fn render_compact_markdown_doc(
    turn_key: &str,
    doc: &IncrementalMarkdownDoc,
    workspace_root: &str,
    api: &ApiClient,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    render_markdown_doc_styled(
        None,
        turn_key,
        doc,
        workspace_root,
        None,
        api,
        true,
        on_preview_image,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_markdown_doc_styled(
    stage: Option<super::terminal::Reply<'_>>,
    turn_key: &str,
    doc: &IncrementalMarkdownDoc,
    workspace_root: &str,
    base_dir: Option<&str>,
    api: &ApiClient,
    compact: bool,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    let workspace_root = if api.remote.is_some() {
        "\0remote"
    } else {
        workspace_root
    };
    let mut container = v_flex()
        .id(named_id(format!("{turn_key}:md")))
        .role(Role::Document)
        .aria_label("回复内容")
        .gap(if compact { px(6.5) } else { px(10.5) })
        .w_full()
        .min_w_0();
    let context = BlockContext {
        stage,
        workspace_root,
        base_dir,
        api,
        compact,
        on_preview_image,
    };
    for (idx, block) in doc.committed_blocks().iter().enumerate() {
        let block_id = SharedString::from(format!("{turn_key}:c:{idx}"));
        container = container.child(render_block(block_id, block, context, false, cx));
    }
    let tail = doc.tail_blocks();
    let open_fence = doc.has_open_fence();
    for (idx, block) in tail.iter().enumerate() {
        let block_id = SharedString::from(format!("{turn_key}:t:{idx}"));
        container = container.child(render_block(
            block_id,
            block,
            context,
            open_fence && idx + 1 == tail.len(),
            cx,
        ));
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
            InlineSpan::Link { label, url, .. } => {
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

#[derive(Clone, Copy)]
struct BlockContext<'a> {
    stage: Option<super::terminal::Reply<'a>>,
    workspace_root: &'a str,
    base_dir: Option<&'a str>,
    api: &'a ApiClient,
    compact: bool,
    on_preview_image: Option<&'a OnPreviewImage>,
}

#[derive(Clone)]
pub(crate) struct BlockSlice {
    pub index: usize,
    pub code_range: Option<Range<usize>>,
    pub scroll: ScrollHandle,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_document_block(
    stage: Option<super::terminal::Reply<'_>>,
    turn: &str,
    doc: &IncrementalMarkdownDoc,
    index: usize,
    slice: Option<BlockSlice>,
    workspace_root: &str,
    api: &ApiClient,
    preview: &OnPreviewImage,
    cx: &App,
) -> AnyElement {
    let workspace_root = if api.remote.is_some() {
        "\0remote"
    } else {
        workspace_root
    };
    let (block, id, open) = if let Some(block) = doc.committed_blocks().get(index) {
        (block, format!("{turn}:c:{index}"), false)
    } else {
        let i = index - doc.committed_blocks().len();
        (
            &doc.tail_blocks()[i],
            format!("{turn}:t:{i}"),
            doc.has_open_fence() && i + 1 == doc.tail_blocks().len(),
        )
    };
    render_piece(
        id.into(),
        block,
        BlockContext {
            stage,
            workspace_root,
            base_dir: None,
            api,
            compact: false,
            on_preview_image: Some(preview),
        },
        open,
        slice,
        cx,
    )
}

fn render_block(
    id: SharedString,
    block: &MdBlock,
    context: BlockContext<'_>,
    open_fence: bool,
    cx: &App,
) -> AnyElement {
    render_piece(id, block, context, open_fence, None, cx)
}
fn render_piece(
    id: SharedString,
    block: &MdBlock,
    context: BlockContext<'_>,
    open_fence: bool,
    slice: Option<BlockSlice>,
    cx: &App,
) -> AnyElement {
    #[cfg(feature = "timeline-bench")]
    {
        use super::chat_view::bench::BLOCKS;
        BLOCKS.set(BLOCKS.get() + 1);
    }
    let BlockContext {
        stage,
        workspace_root,
        base_dir,
        api,
        compact,
        on_preview_image,
    } = context;
    let theme = cx.theme();
    let body_size = if compact {
        typography::COMPACT_BODY
    } else {
        typography::BODY
    };
    let body_line_height = if compact {
        typography::COMPACT_LINE_HEIGHT
    } else {
        typography::BODY_LINE_HEIGHT
    };
    match block {
        MdBlock::Heading { level, spans } => {
            let text_size = if compact {
                match level {
                    1 => typography::COMPACT_H1,
                    2 => typography::COMPACT_H2,
                    _ => typography::COMPACT_H3,
                }
            } else {
                match level {
                    1 => typography::HEADING_1,
                    2 => typography::HEADING_2,
                    3 => typography::HEADING_3,
                    _ => typography::HEADING_4,
                }
            };
            let top_pad = if compact {
                px(3.5)
            } else if *level <= 2 {
                px(8.)
            } else {
                px(5.)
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
                .pt(top_pad)
                .child(render_inline_spans(
                    &id,
                    spans,
                    InlineRole::Header {
                        expose_text_nodes: has_interactive_or_media,
                    },
                    None,
                    workspace_root,
                    base_dir,
                    api,
                    on_preview_image,
                    cx,
                ))
                .into_any_element()
        }
        MdBlock::Paragraph { spans } => div()
            .id(named_id(id.clone()))
            .role(Role::Paragraph)
            .w_full()
            .min_w_0()
            .text_size(body_size)
            .when_some(typography::prose_weight(cx), |el, weight| {
                el.font_weight(weight)
            })
            .line_height(body_line_height)
            .text_color(theme.foreground)
            .child(render_inline_spans(
                &id,
                spans,
                InlineRole::Body,
                None,
                workspace_root,
                base_dir,
                api,
                on_preview_image,
                cx,
            ))
            .into_any_element(),
        MdBlock::BlockQuote { blocks } => v_flex()
            .id(named_id(id.clone()))
            .role(Role::Blockquote)
            .w_full()
            .min_w_0()
            .pl_3()
            .py_1()
            .border_l_2()
            .border_color(theme.primary.opacity(0.6))
            .bg(theme.secondary.opacity(0.25))
            .rounded_r_sm()
            .text_size(body_size)
            .line_height(body_line_height)
            .text_color(theme.muted_foreground)
            .children(blocks.iter().enumerate().map(|(index, block)| {
                render_block(
                    format!("{id}:quote:{index}").into(),
                    block,
                    context,
                    open_fence && index + 1 == blocks.len(),
                    cx,
                )
            }))
            .into_any_element(),
        MdBlock::CodeBlock {
            language,
            code,
            line_count,
            tokens,
            source_hash,
            closed,
        } => CodeBlockCard {
            stage: stage
                .filter(|_| {
                    *closed
                        && !open_fence
                        && matches!(
                            language.to_ascii_lowercase().as_str(),
                            "sh" | "bash" | "shell" | "zsh" | "pwsh" | "powershell"
                        )
                        && slice.as_ref().is_none_or(|s| s.index == 0)
                })
                .map(|r| r.payload(language, code)),
            order: crate::ui::selectable_text::DeferredOrder::reserve(),
            slice,
            id,
            language: language.clone(),
            code: code.clone(),
            line_count: *line_count,
            tokens: tokens.clone(),
            source_hash: source_hash.clone(),
            open_fence,
            on_preview_image: on_preview_image.cloned(),
        }
        .into_any_element(),
        MdBlock::List { start, items } => {
            let item_count = items.len();
            let mut list = v_flex()
                .id(named_id(id.clone()))
                .role(Role::List)
                .aria_label(if start.is_some() {
                    "有序列表"
                } else {
                    "无序列表"
                })
                .gap_1p5()
                .pl_1();
            for (i, item) in items.iter().enumerate() {
                let bullet = if let Some(start) = start {
                    format!("{}.", start.saturating_add(i as u64))
                } else {
                    "•".to_string()
                };
                let item_id = format!("{id}:li:{i}");
                list = list.child(
                    h_flex()
                        .id(named_id(item_id.clone()))
                        .role(Role::ListItem)
                        .aria_position_in_set(i)
                        .aria_size_of_set(item_count)
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .gap_1p5()
                        .text_size(body_size)
                        .line_height(body_line_height)
                        .child(
                            div()
                                .flex_shrink_0()
                                .when_some(typography::prose_weight(cx), |el, weight| {
                                    el.font_weight(weight)
                                })
                                .text_color(theme.muted_foreground)
                                .min_w(if start.is_some() { px(18.) } else { px(12.) })
                                .child(bullet),
                        )
                        .child(v_flex().flex_1().min_w_0().gap_1().children(
                            item.iter().enumerate().map(|(index, block)| {
                                render_block(
                                    format!("{item_id}:{index}").into(),
                                    block,
                                    context,
                                    open_fence && i + 1 == items.len() && index + 1 == item.len(),
                                    cx,
                                )
                            }),
                        )),
                );
            }
            list.into_any_element()
        }
        MdBlock::Table {
            headers,
            alignments,
            rows,
            col_weights,
        } => render_native_table(
            slice,
            id,
            headers,
            alignments,
            rows,
            col_weights,
            workspace_root,
            base_dir,
            api,
            compact,
            on_preview_image,
            cx,
        ),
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

fn escape_table_cell_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '|' => out.push_str("\\|"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("<br>");
            }
            '\n' => out.push_str("<br>"),
            '\t' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

fn longest_backtick_run(text: &str) -> usize {
    let mut max_run = 0usize;
    let mut current = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            current += 1;
            max_run = max_run.max(current);
        } else {
            current = 0;
        }
    }
    max_run
}

fn inline_spans_to_markdown_cell(spans: &[InlineSpan]) -> String {
    let mut out = String::new();
    let mut marker = "";
    for span in spans {
        // Keep one delimiter pair around a styled run split by autolinking.
        let next = match span {
            InlineSpan::Strong(_)
            | InlineSpan::Link {
                style: InlineStyle::Strong,
                ..
            } => "**",
            InlineSpan::Emphasis(_)
            | InlineSpan::Link {
                style: InlineStyle::Emphasis,
                ..
            } => "*",
            InlineSpan::Strikethrough(_)
            | InlineSpan::Link {
                style: InlineStyle::Strikethrough,
                ..
            } => "~~",
            _ => "",
        };
        if marker != next {
            out.push_str(marker);
            out.push_str(next);
            marker = next;
        }
        match span {
            InlineSpan::Text(t)
            | InlineSpan::Strong(t)
            | InlineSpan::Emphasis(t)
            | InlineSpan::Strikethrough(t) => out.push_str(&escape_table_cell_text(t)),
            InlineSpan::Code(t) => {
                let escaped = escape_table_cell_text(t);
                let fence = "`".repeat(longest_backtick_run(&escaped) + 1);
                let needs_pad = escaped.starts_with('`')
                    || escaped.ends_with('`')
                    || (escaped.starts_with(' ')
                        && escaped.ends_with(' ')
                        && !escaped.trim().is_empty());
                out.push_str(&fence);
                if needs_pad {
                    out.push(' ');
                }
                out.push_str(&escaped);
                if needs_pad {
                    out.push(' ');
                }
                out.push_str(&fence);
            }
            InlineSpan::Link { label, url, .. } => {
                let raw_label = if label.is_empty() { url } else { label };
                let safe_label = escape_table_cell_text(raw_label).replace(']', "\\]");
                let safe_url = escape_table_cell_text(url);
                out.push('[');
                out.push_str(&safe_label);
                out.push_str("](");
                out.push_str(&safe_url);
                out.push(')');
            }
            InlineSpan::Image { alt, url } => {
                let safe_alt = escape_table_cell_text(alt).replace(']', "\\]");
                let safe_url = escape_table_cell_text(url);
                out.push_str("![");
                out.push_str(&safe_alt);
                out.push_str("](");
                out.push_str(&safe_url);
                out.push(')');
            }
            InlineSpan::LineBreak => out.push_str("<br>"),
        }
    }
    out.push_str(marker);
    out.trim().to_string()
}

pub(crate) fn format_table_as_markdown(
    headers: &[Vec<InlineSpan>],
    alignments: &[CellAlign],
    rows: &[Vec<Vec<InlineSpan>>],
) -> String {
    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if col_count == 0 {
        return String::new();
    }

    let format_row = |cells: &[Vec<InlineSpan>]| -> String {
        let mut line = String::from("| ");
        for col in 0..col_count {
            if col > 0 {
                line.push_str(" | ");
            }
            let spans = cells.get(col).map(Vec::as_slice).unwrap_or_default();
            line.push_str(&inline_spans_to_markdown_cell(spans));
        }
        line.push_str(" |");
        line
    };

    let mut lines = Vec::with_capacity(rows.len() + 2);
    lines.push(format_row(headers));

    let mut delimiter = String::from("| ");
    for col in 0..col_count {
        if col > 0 {
            delimiter.push_str(" | ");
        }
        let marker = match alignments.get(col).copied().unwrap_or(CellAlign::Left) {
            CellAlign::Left => "---",
            CellAlign::Center => ":---:",
            CellAlign::Right => "---:",
        };
        delimiter.push_str(marker);
    }
    delimiter.push_str(" |");
    lines.push(delimiter);

    for row in rows {
        lines.push(format_row(row));
    }

    lines.join("\n")
}

/// Renders a standard GFM pipe table as a native GPUI grid table component.
#[allow(clippy::too_many_arguments)]
fn render_native_table(
    slice: Option<BlockSlice>,
    id: SharedString,
    headers: &Arc<[Vec<InlineSpan>]>,
    alignments: &Arc<[CellAlign]>,
    rows: &Arc<[Vec<Vec<InlineSpan>>]>,
    col_weights: &Arc<[f32]>,
    workspace_root: &str,
    base_dir: Option<&str>,
    api: &ApiClient,
    compact: bool,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    // The parser already computed the widest row for the whole table.
    let col_count = col_weights.len();
    let has_header = !headers.is_empty();
    let total_rows = rows.len() + usize::from(has_header);
    let has_copy = has_header || !rows.is_empty();
    let copy_id = SharedString::from(format!("{id}:copy"));
    let copy_inset = if compact { px(4.) } else { px(6.) };
    let copy_reserved_right = if compact { px(34.) } else { px(40.) };

    // In compact panels (e.g. right-side subagent drawer), let up to 4 columns fit the
    // viewport naturally without clipping the trailing column, and only force horizontal
    // scroll when there are truly many columns.
    let min_table_width = if compact {
        if col_count <= 4 {
            px(0.)
        } else {
            px(76. * col_count as f32)
        }
    } else if col_count <= 4 {
        px(0.)
    } else {
        px(96. * col_count as f32)
    };
    let cell_px = if compact { px(7.) } else { px(11.) };
    let cell_py = if compact { px(6.5) } else { px(8.5) };
    let cell_text_size = if compact {
        typography::COMPACT_TABLE_CELL
    } else {
        typography::TABLE_CELL
    };
    let cell_line_h = if compact {
        typography::COMPACT_TABLE_LINE_HEIGHT
    } else {
        typography::TABLE_LINE_HEIGHT
    };

    let mut table = v_flex()
        .id(named_id(id.clone()))
        .role(Role::Table)
        .aria_label("数据表格")
        .aria_row_count(total_rows)
        .aria_column_count(col_count)
        .w_full()
        .min_w(min_table_width);

    let clicks = TableClicks::default();
    let start = slice.as_ref().map_or(0, |s| s.index * 20);
    if has_header && start == 0 {
        let mut header_row = h_flex()
            .items_stretch()
            .id(named_id(format!("{id}:thead")))
            .role(Role::Row)
            .aria_row_index(1)
            .w_full()
            .bg(theme.sidebar)
            .border_b_1()
            .border_color(theme.border);
        for col in 0..col_count {
            let spans = headers.get(col).map(Vec::as_slice).unwrap_or_default();
            let cell_id = format!("{id}:th:{col}");
            let weight = col_weights[col];
            let is_last_col = col + 1 == col_count;
            let reserve_copy_space = is_last_col && has_copy;
            let min_col_w = if reserve_copy_space {
                px(if compact { 68. } else { 88. })
            } else {
                px(if compact { 44. } else { 64. })
            };
            let col_align = alignments.get(col).copied().unwrap_or(CellAlign::Left);
            let cell = aligned_cell(col_align)
                .id(named_id(format!("{id}:th:{col}")))
                .role(Role::ColumnHeader)
                .aria_row_index(1)
                .aria_column_index(col + 1)
                .flex_basis(px(0.))
                .flex_grow(weight)
                .flex_shrink(1.0)
                .min_w(min_col_w)
                .pl(cell_px)
                .pr(if reserve_copy_space {
                    copy_reserved_right
                } else {
                    cell_px
                })
                .py(cell_py)
                .line_height(cell_line_h)
                .text_size(cell_text_size)
                .font_semibold()
                .text_color(theme.muted_foreground)
                .overflow_hidden()
                .child(render_inline_spans(
                    &cell_id,
                    spans,
                    InlineRole::Header {
                        expose_text_nodes: true,
                    },
                    Some((col_align, &clicks)),
                    workspace_root,
                    base_dir,
                    api,
                    on_preview_image,
                    cx,
                ));
            header_row = header_row.child(cell);
        }
        table = table.child(header_row);
    }

    let row_count = rows.len();
    for (row_idx, row) in rows
        .iter()
        .enumerate()
        .skip(start)
        .take(if slice.is_some() { 20 } else { row_count })
    {
        let aria_row = row_idx + 1 + usize::from(has_header);
        let is_last = row_idx + 1 == row_count;
        let mut r = h_flex()
            .items_stretch()
            .id(named_id(format!("{id}:tr:{row_idx}")))
            .role(Role::Row)
            .aria_row_index(aria_row)
            .w_full()
            .bg(if row_idx % 2 == 1 {
                theme.muted.opacity(0.45)
            } else {
                theme.background
            });
        if !is_last {
            r = r.border_b_1().border_color(theme.border.opacity(0.75));
        }
        for col in 0..col_count {
            let spans = row.get(col).map(Vec::as_slice).unwrap_or_default();
            let weight = col_weights[col];
            let cell_id = format!("{id}:td:{row_idx}:{col}");
            let is_last_col = col + 1 == col_count;
            let reserve_copy_space = !has_header && row_idx == 0 && is_last_col && has_copy;
            let min_col_w = if is_last_col && has_copy {
                px(if compact { 68. } else { 88. })
            } else {
                px(if compact { 44. } else { 64. })
            };
            let col_align = alignments.get(col).copied().unwrap_or(CellAlign::Left);
            let cell = aligned_cell(col_align)
                .id(named_id(format!("{id}:td:{row_idx}:{col}")))
                .role(Role::Cell)
                .aria_row_index(aria_row)
                .aria_column_index(col + 1)
                .flex_basis(px(0.))
                .flex_grow(weight)
                .flex_shrink(1.0)
                .min_w(min_col_w)
                .pl(cell_px)
                .pr(if reserve_copy_space {
                    copy_reserved_right
                } else {
                    cell_px
                })
                .py(cell_py)
                .line_height(cell_line_h)
                .text_size(cell_text_size)
                .when_some(typography::prose_weight(cx), |el, weight| {
                    el.font_weight(weight)
                })
                .text_color(theme.foreground)
                .overflow_hidden()
                .child(render_inline_spans(
                    &cell_id,
                    spans,
                    InlineRole::Body,
                    Some((col_align, &clicks)),
                    workspace_root,
                    base_dir,
                    api,
                    on_preview_image,
                    cx,
                ));
            r = r.child(cell);
        }
        table = table.child(r);
    }

    let mut wrapper = div()
        .id(named_id(format!("{id}:wrap")))
        .relative()
        .w_full()
        .min_w_0()
        .rounded(px(10.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .overflow_hidden()
        .child(HorizontalViewport {
            shared: slice.map(|s| s.scroll),
            id: id.clone(),
            content: table.into_any_element(),
        });

    if has_copy && start == 0 {
        let headers_for_copy = headers.clone();
        let alignments_for_copy = alignments.clone();
        let rows_for_copy = rows.clone();
        wrapper = wrapper.child(
            div()
                .id(named_id(format!("{id}:copy-wrap")))
                .absolute()
                .top(copy_inset)
                .right(copy_inset)
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border.opacity(0.8))
                .bg(theme.sidebar.opacity(0.92))
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    GlobalState::suppress_text_selection(cx);
                    cx.stop_propagation();
                })
                .child(
                    copy_button_lazy(
                        copy_id,
                        move || {
                            format_table_as_markdown(
                                &headers_for_copy,
                                &alignments_for_copy,
                                &rows_for_copy,
                            )
                        },
                        "复制表格",
                        None,
                        cx,
                    )
                    .accessibility_id(format!("tuka.md.{id}.copy")),
                ),
        );
    }

    wrapper.into_any_element()
}

#[derive(IntoElement)]
struct CodeBlockCard {
    stage: Option<(super::terminal::StageCallback, super::terminal::Stage)>,
    order: crate::ui::selectable_text::DeferredOrder,
    slice: Option<BlockSlice>,
    id: SharedString,
    language: String,
    code: CodeText,
    line_count: usize,
    tokens: Arc<Vec<(Range<usize>, CodeTokenKind)>>,
    source_hash: Option<SharedString>,
    open_fence: bool,
    on_preview_image: Option<OnPreviewImage>,
}

impl RenderOnce for CodeBlockCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            language,
            code,
            line_count,
            tokens,
            source_hash,
            ..
        } = self;
        #[cfg(feature = "code-highlighting")]
        let syntax = (!self.open_fence)
            .then(|| {
                super::code_highlight::request(
                    &id,
                    &language,
                    &code,
                    line_count,
                    self.slice.as_ref().and_then(|s| s.code_range.clone()),
                    window,
                    cx,
                )
            })
            .flatten();
        let full_code = code.clone();
        let continued = self.slice.as_ref().is_some_and(|s| s.index > 0);
        let (code, tokens) =
            if let Some(range) = self.slice.as_ref().and_then(|s| s.code_range.as_ref()) {
                let (start, end) = (range.start, range.end);
                let lo = tokens.partition_point(|(range, _)| range.end <= start);
                let highlights = tokens[lo..]
                    .iter()
                    .take_while(|(range, _)| range.start < end)
                    .map(|(r, k)| (r.start.saturating_sub(start)..r.end.min(end) - start, *k))
                    .collect::<Vec<_>>();
                (SharedString::new(&code[start..end]), Arc::new(highlights))
            } else {
                (code.shared(), tokens)
            };
        let lang_lower = language.trim().to_ascii_lowercase();
        let lang_label = if lang_lower == "mermaid" {
            "mermaid".to_owned()
        } else if lang_lower.is_empty() {
            "code".to_string()
        } else {
            language.clone()
        };
        let is_mermaid = lang_lower == "mermaid";
        let streaming = is_mermaid && self.open_fence;
        let mode = (is_mermaid && !streaming).then(|| {
            window.use_keyed_state(named_id(format!("{id}:mermaid-mode")), cx, |_, _| false)
        });
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let diagram = (is_mermaid && !streaming).then(|| match source_hash.as_deref() {
            Some(hash) => mermaid::register_mermaid_diagram_with_hash(&code, hash, theme),
            None => mermaid::register_mermaid_diagram(&code, theme),
        });
        let compile_error = diagram
            .as_ref()
            .and_then(|diagram| diagram.compile_error.clone());
        let show_source = mode.as_ref().is_some_and(|mode| *mode.read(cx));
        let show_diagram = diagram.is_some() && !show_source && compile_error.is_none();
        let preview_item = diagram
            .filter(|_| show_diagram)
            .map(|preview| ImagePreviewItem {
                key: format!("{id}:mermaid"),
                source: gpui::ImageSource::Resource(preview.resource),
                title: "Mermaid 图表".into(),
                open_target: None,
            });
        let mut actions = h_flex().items_center().gap_1();
        if let Some((cb, payload)) = self.stage {
            actions = actions.child(super::terminal::stage_button(&id, cb, payload));
        }
        if let Some(mode) = mode.filter(|_| compile_error.is_none()) {
            actions = actions.child(
                div()
                    .id(named_id(format!("{id}:mermaid-toggle-wrap")))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        GlobalState::suppress_text_selection(cx);
                    })
                    .child(
                        Button::new(named_id(format!("{id}:mermaid-toggle")))
                            .xsmall()
                            .ghost()
                            .label(if show_source { "图表" } else { "源码" })
                            .on_click(move |_, _, cx| {
                                mode.update(cx, |show_source, cx| {
                                    *show_source = !*show_source;
                                    cx.notify();
                                });
                            }),
                    ),
            );
        }
        if let (Some(item), Some(cb)) = (preview_item.as_ref(), self.on_preview_image.as_ref()) {
            let cb_down = cb.clone();
            let source_down = item.source.clone();
            let cb_click = cb.clone();
            let key_click = item.key.clone();
            let item_click = item.clone();
            actions = actions.child(
                div()
                    .id(named_id(format!("{id}:mermaid-zoom-wrap")))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        GlobalState::suppress_text_selection(cx);
                        cb_down.prewarm(source_down.clone(), cx);
                    })
                    .child(
                        Button::new(named_id(format!("{id}:mermaid-zoom")))
                            .xsmall()
                            .ghost()
                            .label("放大")
                            .tooltip("查看大图")
                            .accessibility_label("放大查看 Mermaid 图表")
                            .on_click(move |_, _, cx| {
                                cb_click.open(key_click.clone(), item_click.clone(), cx);
                            }),
                    ),
            );
        }
        let is_diff = matches!(lang_lower.as_str(), "diff" | "patch");
        let is_shell = matches!(
            lang_lower.as_str(),
            "sh" | "bash" | "zsh" | "shell" | "console"
        );
        let icon_name = if is_mermaid {
            IconName::Network
        } else if is_diff {
            IconName::FileDiff
        } else if is_shell {
            IconName::Terminal
        } else {
            IconName::Code
        };
        let copy_id = SharedString::from(format!("{id}:copy"));
        let body_id = SharedString::from(format!("{id}:body"));

        let code_sel_id = format!("{body_id}:sel");
        let code_body = self.order.render(|| {
            if let Some(item) = preview_item {
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .p_3()
                    .bg(theme.background)
                    .child(render_image_frame(
                        item,
                        "Mermaid 图表".into(),
                        "Mermaid 图表加载失败".into(),
                        px(560.),
                        false,
                        self.on_preview_image.as_ref(),
                        cx,
                    ))
                    .into_any_element()
            } else if is_diff {
                render_unified_diff_view(body_id, code.as_ref(), None, cx)
            } else {
                let highlights = tokens.iter().map(|(range, kind)| {
                    let color = match kind {
                        CodeTokenKind::Comment => theme.muted_foreground,
                        CodeTokenKind::String => theme.success,
                        CodeTokenKind::Keyword => theme.link,
                        CodeTokenKind::Number => theme.warning,
                    };
                    (
                        range.clone(),
                        HighlightStyle {
                            color: Some(color),
                            ..Default::default()
                        },
                    )
                });
                #[cfg(feature = "code-highlighting")]
                let highlights = syntax.unwrap_or_else(|| highlights.collect());
                HorizontalViewport {
                    shared: self.slice.map(|s| s.scroll),
                    id: body_id.clone(),
                    content: div()
                        .id(named_id(body_id))
                        .role(Role::Label)
                        .aria_label(code.clone())
                        .px_3p5()
                        .py_2p5()
                        .text_size(typography::CODE)
                        .line_height(typography::CODE_LINE_HEIGHT)
                        .font_family(theme.mono_font_family.clone())
                        .font_features(gpui::FontFeatures::disable_ligatures())
                        .text_color(theme.foreground)
                        .whitespace_nowrap()
                        .child(
                            SelectableRichText::new(named_id(code_sel_id), code.clone())
                                .with_code_highlights(highlights),
                        )
                        .into_any_element(),
                }
                .into_any_element()
            }
        });

        let code_header_text = if line_count > 1 {
            format!("{lang_label} · {line_count} 行")
        } else {
            lang_label.clone()
        };
        let card_border = crate::ui::theme::subtle_card_border(is_dark);

        v_flex()
            .id(named_id(id.clone()))
            .role(Role::Code)
            .aria_label(format!("{lang_label} 代码块"))
            .w_full()
            .rounded(px(10.))
            .border_1()
            .border_color(card_border)
            .bg(theme.muted.opacity(0.75))
            .overflow_hidden()
            .children((!continued).then(|| {
                h_flex()
                    .justify_between()
                    .items_center()
                    .px_3()
                    .py_1p5()
                    .bg(theme.sidebar)
                    .border_b_1()
                    .border_color(card_border)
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
                                    code_header_text,
                                )
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground),
                            )
                            .when(streaming, |header| {
                                header.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("生成中…"),
                                )
                            }),
                    )
                    .child(
                        actions.child(
                            copy_button_lazy(
                                copy_id,
                                move || full_code.to_string(),
                                &format!("复制 {lang_label} 代码"),
                                Some("复制"),
                                cx,
                            )
                            .accessibility_id(format!("tuka.md.{id}.copy")),
                        ),
                    )
            }))
            .children(compile_error.map(|error| {
                div()
                    .id(named_id(format!("{id}:mermaid-error")))
                    .role(Role::Status)
                    .px_3()
                    .py_1p5()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .bg(theme.warning.opacity(0.08))
                    .child(format!("Mermaid 图表渲染失败，已显示源码 · {error}"))
            }))
            .child(code_body)
    }
}

#[derive(IntoElement)]
struct HorizontalViewport {
    shared: Option<ScrollHandle>,
    id: SharedString,
    content: AnyElement,
}

impl RenderOnce for HorizontalViewport {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = named_id(format!("{}:viewport", self.id));
        let scroll = self.shared.unwrap_or_else(|| {
            window
                .use_keyed_state(id.clone(), cx, |_, _| ScrollHandle::new())
                .read(cx)
                .clone()
        });

        // The component's overflow_x_scrollbar also maps vertical wheel input to X.
        div()
            .id(id)
            .relative()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .id("horizontal-scroll-area")
                    .w_full()
                    .track_scroll(&scroll)
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .child(self.content),
            )
            .horizontal_scrollbar(&scroll)
    }
}

fn aligned_cell(align: CellAlign) -> gpui::Div {
    match align {
        CellAlign::Center => v_flex().justify_center().text_center(),
        CellAlign::Right => v_flex().justify_center().text_right(),
        CellAlign::Left => v_flex().justify_center().text_left(),
    }
}

const LOCAL_URL_CACHE_MAX: usize = 512;
const LOCAL_URL_MISS_TTL: Duration = Duration::from_secs(3);

type LocalFileUrlCache = HashMap<(String, Option<String>, String, bool), (Option<Url>, Instant)>;

thread_local! {
    static LOCAL_FILE_URL_CACHE: RefCell<LocalFileUrlCache> =
        RefCell::new(HashMap::new());
}

fn has_sensitive_path_segment(path: &Path) -> bool {
    path.components().any(|c| {
        let Some(seg) = c.as_os_str().to_str() else {
            return false;
        };
        let lower = seg.to_ascii_lowercase();
        let name = lower.trim_end_matches([' ', '.']);
        name.starts_with(".env.")
            || matches!(
                name,
                ".env"
                    | ".netrc"
                    | ".npmrc"
                    | ".git"
                    | "credentials"
                    | "id_rsa"
                    | "id_ed25519"
                    | "id_ecdsa"
                    | ".ssh"
                    | ".gnupg"
                    | ".aws"
                    | ".azure"
                    | ".kube"
                    | ".docker"
                    | ".password-store"
                    | "keychains"
                    | ".pki"
                    | ".gcloud"
            )
    })
}

// Outside the workspace, allow regular local documents, not credentials or launchers.
// Validate both the displayed name and the symlink target before caching a URL.
fn ordinary_local_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    !has_sensitive_path_segment(path)
        && !matches!(
            ext.to_ascii_lowercase().as_str(),
            "exe"
                | "com"
                | "bat"
                | "cmd"
                | "ps1"
                | "lnk"
                | "url"
                | "command"
                | "app"
                | "desktop"
                | "webloc"
                | "p12"
                | "pfx"
                | "key"
                | "pem"
        )
}

pub(crate) fn local_file_url(
    root: &str,
    base_dir: Option<&str>,
    reference: &str,
    inline_image: bool,
) -> Option<Url> {
    if root == "\0remote" || reference.is_empty() || reference.starts_with(['#', '?']) {
        return None;
    }
    let normalized_base = base_dir
        .map(str::trim)
        .filter(|d| !d.is_empty() && *d != root);
    let now = Instant::now();
    let cache_key = (
        root.to_string(),
        normalized_base.map(str::to_owned),
        reference.to_string(),
        inline_image,
    );
    let cached = LOCAL_FILE_URL_CACHE.with(|cache| {
        let map = cache.borrow();
        map.get(&cache_key).and_then(|(url, ts)| {
            if url.is_some() || now.duration_since(*ts) < LOCAL_URL_MISS_TTL {
                Some(url.clone())
            } else {
                None
            }
        })
    });
    if let Some(hit) = cached {
        return hit;
    }

    let resolved = resolve_local_file_url(root, normalized_base, reference, inline_image);
    LOCAL_FILE_URL_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if map.len() >= LOCAL_URL_CACHE_MAX {
            map.clear();
        }
        map.insert(cache_key, (resolved.clone(), now));
    });
    resolved
}

// Markdown destinations are URL references, not already-decoded OS paths.
// Parse before converting to a path so `%20`, `%23` and `#L10` work alike for
// relative paths, POSIX absolute paths, Windows drive paths and file: URLs.
fn markdown_file_url(root: &str, reference: &str) -> Option<Url> {
    if reference.is_empty()
        || reference.starts_with(['#', '?'])
        || is_unc_or_protocol_relative(reference)
    {
        return None;
    }
    let url = if Path::new(reference).is_absolute() {
        Url::parse(&format!("file:///{}", reference.trim_start_matches('/'))).ok()?
    } else {
        let base = Url::from_directory_path(root).ok();
        Url::options()
            .base_url(base.as_ref())
            .parse(reference)
            .ok()?
    };
    (url.scheme() == "file" && url.host_str().is_none() && url.query().is_none()).then_some(url)
}

fn resolve_local_file_url(
    root: &str,
    base_dir: Option<&str>,
    reference: &str,
    inline_image: bool,
) -> Option<Url> {
    // The workspace supplies a base for relative links, not a sandbox for local previews.
    let canonical_root = std::fs::canonicalize(root).ok();
    let try_dir = |dir: &str| -> Option<Url> {
        let url = markdown_file_url(dir, reference)?;
        let path = url.to_file_path().ok()?;
        if !path.is_absolute() || is_unc_or_protocol_relative(&path.to_string_lossy()) {
            return None;
        }
        let target = std::fs::canonicalize(&path).ok()?;
        if !target.is_file() {
            return None;
        }
        if canonical_root
            .as_ref()
            .is_some_and(|root| target.starts_with(root))
        {
            return Some(url);
        }
        if !ordinary_local_file(&path)
            || !ordinary_local_file(&target)
            || (is_markdown_file_path(&path) && !is_markdown_file_path(&target))
        {
            return None;
        }
        // Inline images are read without a click. Do not auto-load arbitrary files as images.
        if inline_image
            && image::ImageFormat::from_path(&target).is_err()
            && !target
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("svg") || ext.eq_ignore_ascii_case("svgz")
                })
        {
            return None;
        }
        Some(url)
    };
    let is_abs_or_file_url = Path::new(reference).is_absolute()
        || Url::parse(reference).is_ok_and(|u| u.scheme() == "file");
    if is_abs_or_file_url {
        return try_dir(root);
    }
    if let Some(dir) = base_dir
        && let Some(url) = try_dir(dir)
    {
        return Some(url);
    }
    try_dir(root)
}

fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_windows_drive_prefix(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn normalize_lexical_path(raw: &str) -> String {
    let normalized = raw.replace('\\', "/");
    let (prefix, rest, absolute) = if is_windows_drive_prefix(&normalized) {
        let drive = &normalized[..2];
        let after = &normalized[2..];
        let abs = after.starts_with('/');
        (drive, after.trim_start_matches('/'), abs)
    } else if let Some(after) = normalized.strip_prefix('/') {
        ("", after, true)
    } else {
        ("", normalized.as_str(), false)
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(last) = parts.last()
                    && *last != ".."
                {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if !prefix.is_empty() {
        if absolute {
            format!("{prefix}/{joined}")
        } else {
            format!("{prefix}{joined}")
        }
    } else if absolute {
        format!("/{joined}")
    } else {
        joined
    }
}

pub(crate) fn resolve_remote_markdown_path(base_dir: Option<&str>, reference: &str) -> String {
    let stripped = reference
        .split('#')
        .next()
        .unwrap_or(reference)
        .split('?')
        .next()
        .unwrap_or(reference)
        .trim();
    if let Ok(url) = Url::parse(reference)
        && url.scheme() == "file"
    {
        let mut p = percent_decode_path(url.path());
        if p.starts_with('/') && is_windows_drive_prefix(&p[1..]) {
            p.remove(0);
        }
        return normalize_lexical_path(&p);
    }
    let decoded = percent_decode_path(stripped);
    let is_abs = decoded.starts_with('/')
        || decoded.starts_with('\\')
        || is_windows_drive_prefix(&decoded);
    if is_abs {
        return normalize_lexical_path(&decoded);
    }
    if let Some(dir) = base_dir.map(str::trim).filter(|d| !d.is_empty()) {
        let dir_clean = dir.replace('\\', "/");
        let combined = format!("{}/{}", dir_clean.trim_end_matches('/'), decoded);
        return normalize_lexical_path(&combined);
    }
    normalize_lexical_path(&decoded)
}

pub(crate) fn safe_markdown_url(root: &str, reference: &str) -> Option<Url> {
    safe_markdown_url_with_base(root, None, reference)
}

pub(crate) fn safe_markdown_url_with_base(
    root: &str,
    base_dir: Option<&str>,
    reference: &str,
) -> Option<Url> {
    if reference.trim() != reference || reference.chars().any(char::is_control) {
        return None;
    }
    match Url::parse(reference) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.has_host() => Some(url),
        Ok(url) if url.scheme() == "mailto" && !url.path().is_empty() => Some(url),
        Ok(url) if url.scheme() == "file" => local_file_url(root, base_dir, reference, false),
        Ok(_) if !Path::new(reference).is_absolute() => None,
        _ => local_file_url(root, base_dir, reference, false),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkdownLinkKind {
    Url,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownLinkTarget {
    pub kind: MarkdownLinkKind,
    /// Human-readable URL or decoded OS file path to copy to clipboard and show in tooltips.
    pub copy_text: String,
    /// Verified URL safe to open via `cx.open_url(...)`.
    pub open_url: Option<String>,
    /// Verified existing local path safe to reveal via `cx.reveal_path(...)`.
    pub reveal_path: Option<PathBuf>,
    /// Whether this target can be opened directly in the right-sidebar Markdown preview.
    pub can_preview_markdown: bool,
    /// Optional workspace-root-relative fallback path for remote Markdown links when
    /// document-relative resolution misses on the daemon.
    pub fallback_preview_path: Option<String>,
}

fn is_unc_or_protocol_relative(reference: &str) -> bool {
    reference.starts_with("//") || reference.starts_with("\\\\")
}

/// Cheap, filesystem-free check determining whether a Markdown link destination
/// should be tracked for hover tooltips, left-click opening, or right-click copying.
pub(crate) fn is_supported_markdown_link(reference: &str) -> bool {
    if reference.is_empty()
        || reference.trim() != reference
        || reference.chars().any(char::is_control)
        || reference.starts_with(['#', '?'])
        || is_unc_or_protocol_relative(reference)
    {
        return false;
    }
    match Url::parse(reference) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.has_host() => true,
        Ok(url) if url.scheme() == "mailto" && !url.path().is_empty() => true,
        Ok(url) if url.scheme() == "file" && url.host_str().is_none() && url.query().is_none() => {
            url.to_file_path().is_ok()
        }
        Ok(_) => Path::new(reference).is_absolute(),
        Err(_) => true,
    }
}

fn workspace_reveal_path(root: &str, path: &Path) -> Option<PathBuf> {
    if root.is_empty() {
        return None;
    }
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let canonical_target = std::fs::canonicalize(path).ok()?;
    canonical_target
        .starts_with(&canonical_root)
        .then_some(canonical_target)
}

pub(crate) fn is_markdown_file_path(path: impl AsRef<Path>) -> bool {
    // URL parsing already removed fragments and queries. A resolved path can
    // contain a literal '#' or the Windows verbatim prefix \\?\.
    path.as_ref()
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("md")
                || ext.eq_ignore_ascii_case("markdown")
                || ext.eq_ignore_ascii_case("mdx")
        })
}

type MarkdownPreviewHandler =
    std::rc::Rc<dyn Fn(String, Option<String>, &mut gpui::Window, &mut gpui::App)>;

#[derive(Default)]
pub(crate) struct MarkdownLinkHandlers {
    handlers: std::collections::HashMap<gpui::WindowId, MarkdownPreviewHandler>,
}

impl gpui::Global for MarkdownLinkHandlers {}

impl MarkdownLinkHandlers {
    pub(crate) fn register(
        window_id: gpui::WindowId,
        handler: MarkdownPreviewHandler,
        cx: &mut gpui::App,
    ) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
        }
        cx.global_mut::<Self>().handlers.insert(window_id, handler);
    }

    #[allow(dead_code)]
    pub(crate) fn unregister(window_id: gpui::WindowId, cx: &mut gpui::App) {
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>().handlers.remove(&window_id);
        }
    }

    pub(crate) fn dispatch(
        path: String,
        fallback_path: Option<String>,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        let handler = cx.try_global::<Self>().and_then(|g| {
            g.handlers
                .get(&window.window_handle().window_id())
                .cloned()
        });
        if let Some(handler) = handler {
            handler(path, fallback_path, window, cx);
            true
        } else {
            false
        }
    }
}

/// Resolves a Markdown link for hover tooltips and left-click activation without
/// extra uncached filesystem I/O.
#[allow(dead_code)]
pub(crate) fn resolve_markdown_link(root: &str, reference: &str) -> Option<MarkdownLinkTarget> {
    resolve_markdown_link_with_base(root, None, reference)
}

pub(crate) fn resolve_markdown_link_with_base(
    root: &str,
    base_dir: Option<&str>,
    reference: &str,
) -> Option<MarkdownLinkTarget> {
    if !is_supported_markdown_link(reference) {
        return None;
    }
    if root == "\0remote"
        && !Url::parse(reference)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https" | "mailto"))
    {
        let resolved_path = resolve_remote_markdown_path(base_dir, reference);
        let can_preview_markdown = is_markdown_file_path(&resolved_path);
        let fallback_preview_path = if can_preview_markdown
            && base_dir.map(str::trim).is_some_and(|d| !d.is_empty())
        {
            let root_candidate = resolve_remote_markdown_path(None, reference);
            let is_relative_root_candidate = !root_candidate.is_empty()
                && root_candidate != resolved_path
                && !root_candidate.starts_with('/')
                && !root_candidate.starts_with('\\')
                && !is_windows_drive_prefix(&root_candidate)
                && !root_candidate.starts_with("..")
                && is_markdown_file_path(&root_candidate);
            is_relative_root_candidate.then_some(root_candidate)
        } else {
            None
        };
        return Some(MarkdownLinkTarget {
            kind: MarkdownLinkKind::File,
            copy_text: resolved_path,
            open_url: None,
            reveal_path: None,
            can_preview_markdown,
            fallback_preview_path,
        });
    }
    if let Some(url) = safe_markdown_url_with_base(root, base_dir, reference) {
        if url.scheme() == "file" {
            let path = url.to_file_path().ok()?;
            let copy_text = path.to_string_lossy().into_owned();
            let can_preview_markdown = is_markdown_file_path(&path);
            return Some(MarkdownLinkTarget {
                kind: MarkdownLinkKind::File,
                copy_text,
                open_url: Some(url.to_string()),
                reveal_path: Some(path),
                can_preview_markdown,
                fallback_preview_path: None,
            });
        }
        return Some(MarkdownLinkTarget {
            kind: MarkdownLinkKind::Url,
            copy_text: url.to_string(),
            open_url: Some(url.to_string()),
            reveal_path: None,
            can_preview_markdown: false,
            fallback_preview_path: None,
        });
    }
    let resolve_root = base_dir.filter(|d| !d.is_empty()).unwrap_or(root);
    let path = if resolve_root.is_empty()
        && !Path::new(reference).is_absolute()
        && Url::parse(reference).is_err()
    {
        // No workspace or document directory to resolve a relative path against: allow copying only.
        PathBuf::from(reference)
    } else {
        markdown_file_url(resolve_root, reference)?
            .to_file_path()
            .ok()?
    };
    // Unresolved or protected local paths are copy-only.
    Some(MarkdownLinkTarget {
        kind: MarkdownLinkKind::File,
        copy_text: path.to_string_lossy().into_owned(),
        open_url: None,
        reveal_path: None,
        can_preview_markdown: false,
        fallback_preview_path: None,
    })
}

/// Resolves a Markdown link for right-click context menus, additionally checking
/// whether a non-file workspace path (such as a directory) can be revealed.
#[allow(dead_code)]
pub(crate) fn resolve_markdown_link_for_menu(
    root: &str,
    reference: &str,
) -> Option<MarkdownLinkTarget> {
    resolve_markdown_link_for_menu_with_base(root, None, reference)
}

pub(crate) fn resolve_markdown_link_for_menu_with_base(
    root: &str,
    base_dir: Option<&str>,
    reference: &str,
) -> Option<MarkdownLinkTarget> {
    let mut target = resolve_markdown_link_with_base(root, base_dir, reference)?;
    if root != "\0remote" && target.kind == MarkdownLinkKind::File && target.reveal_path.is_none() {
        target.reveal_path = workspace_reveal_path(root, Path::new(&target.copy_text));
    }
    Some(target)
}

fn reveal_in_file_manager_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "在访达中显示"
    }
    #[cfg(target_os = "windows")]
    {
        "在资源管理器中打开"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "打开所在目录"
    }
}

pub(crate) type OnLinkCopied = Arc<dyn Fn(&'static str, &mut App)>;

/// Prepends link-specific actions (copy path/URL, open, reveal in file manager)
/// to a right-click `PopupMenu`.
pub(crate) fn prepend_link_context_menu_items(
    mut menu: PopupMenu,
    target: MarkdownLinkTarget,
    on_copied: Option<OnLinkCopied>,
    add_separator_after: bool,
) -> PopupMenu {
    let (copy_label, copied_notice, open_label) = match target.kind {
        MarkdownLinkKind::Url => ("复制链接", "已复制链接", "打开链接"),
        MarkdownLinkKind::File => ("复制路径", "已复制文件路径", "打开文件"),
    };
    let copy_text = target.copy_text;
    let preview_path = target.can_preview_markdown.then(|| copy_text.clone());
    let fallback_preview_path = target.fallback_preview_path;
    if let Some(md_path) = preview_path {
        menu = menu.item(
            PopupMenuItem::new("预览 Markdown")
                .icon(IconName::FileText)
                .on_click(move |_, window, cx| {
                    MarkdownLinkHandlers::dispatch(
                        md_path.clone(),
                        fallback_preview_path.clone(),
                        window,
                        cx,
                    );
                }),
        );
    }
    menu = menu.item(
        PopupMenuItem::new(copy_label)
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                if let Some(cb) = &on_copied {
                    cb(copied_notice, cx);
                }
            }),
    );
    if let Some(open_url) = target.open_url {
        menu = menu.item(
            PopupMenuItem::new(open_label)
                .icon(IconName::ExternalLink)
                .on_click(move |_, _, cx| {
                    cx.open_url(&open_url);
                }),
        );
    }
    if let Some(reveal_path) = target.reveal_path {
        menu = menu.item(
            PopupMenuItem::new(reveal_in_file_manager_label())
                .icon(IconName::FolderOpen)
                .on_click(move |_, _, cx| {
                    cx.reveal_path(&reveal_path);
                }),
        );
    }
    if add_separator_after {
        menu = menu.separator();
    }
    menu
}

/// Populates a standard Markdown context menu containing link actions (when a link
/// was right-clicked) followed by text selection copy/clear items when text is selected.
pub(crate) fn populate_markdown_context_menu(
    mut menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    on_copied: Option<OnLinkCopied>,
) -> PopupMenu {
    let selected = gpui_base::TextSelection::selected_text(window, cx);
    let has_selection = !selected.is_empty();
    if let Some(target) = crate::ui::selectable_text::take_pending_context_link() {
        menu = prepend_link_context_menu_items(menu, target, on_copied, has_selection);
    }
    if has_selection {
        menu = menu
            .item(
                PopupMenuItem::new("复制选中内容")
                    .icon(IconName::Copy)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(selected.clone()));
                    }),
            )
            .item(
                PopupMenuItem::new("清除选区")
                    .icon(IconName::X)
                    .on_click(|_, window, cx| {
                        gpui_base::TextSelection::clear(window, cx);
                    }),
            );
    }
    menu
}

#[cfg(test)]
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

struct RichInlineRun {
    text: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    links: Vec<(Range<usize>, String)>,
}

#[derive(Clone, Copy)]
enum InlineRole {
    Body,
    Header { expose_text_nodes: bool },
}

impl InlineRole {
    fn highlight_weight(self, style: InlineStyle, honor: bool) -> Option<FontWeight> {
        match (style, honor, self) {
            (InlineStyle::Strong, false, _) => Some(FontWeight::SEMIBOLD),
            (InlineStyle::Strong | InlineStyle::Emphasis, true, Self::Body) => {
                Some(FontWeight::MEDIUM)
            }
            (InlineStyle::Strong, true, Self::Header { .. }) => Some(FontWeight::BOLD),
            _ => None,
        }
    }
}

fn build_rich_inline_run(spans: &[InlineSpan], role: InlineRole, cx: &App) -> RichInlineRun {
    let theme = cx.theme();
    let honor = crate::ui::theme::uses_honor_fonts(cx);
    let mut text = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut links: Vec<(Range<usize>, String)> = Vec::new();

    for span in spans {
        match span {
            InlineSpan::Text(t) => text.push_str(t),
            InlineSpan::Strong(t) => {
                if !t.is_empty() {
                    let start = text.len();
                    text.push_str(t);
                    highlights.push((
                        start..text.len(),
                        HighlightStyle {
                            font_weight: role.highlight_weight(InlineStyle::Strong, honor),
                            ..Default::default()
                        },
                    ));
                }
            }
            InlineSpan::Emphasis(t) => {
                if !t.is_empty() {
                    let start = text.len();
                    text.push_str(t);
                    highlights.push((
                        start..text.len(),
                        HighlightStyle {
                            font_weight: role.highlight_weight(InlineStyle::Emphasis, honor),
                            font_style: Some(FontStyle::Italic),
                            ..Default::default()
                        },
                    ));
                }
            }
            InlineSpan::Strikethrough(t) => {
                if !t.is_empty() {
                    let start = text.len();
                    text.push_str(t);
                    highlights.push((
                        start..text.len(),
                        HighlightStyle {
                            color: Some(theme.muted_foreground),
                            strikethrough: Some(StrikethroughStyle {
                                thickness: px(1.),
                                color: Some(theme.muted_foreground),
                            }),
                            ..Default::default()
                        },
                    ));
                }
            }
            InlineSpan::Code(code) => {
                if !code.is_empty() {
                    let start = text.len();
                    text.push('\u{2009}');
                    text.push_str(code);
                    text.push('\u{2009}');
                    highlights.push((
                        start..text.len(),
                        HighlightStyle {
                            font_weight: (honor && matches!(role, InlineRole::Body))
                                .then_some(FontWeight::NORMAL),
                            color: Some(theme.accent_foreground),
                            background_color: Some(crate::ui::theme::inline_code_bg(
                                theme.mode.is_dark(),
                            )),
                            ..Default::default()
                        },
                    ));
                }
            }
            InlineSpan::Link { label, url, style } => {
                let shown = if label.is_empty() { url } else { label };
                if !shown.is_empty() {
                    let start = text.len();
                    text.push_str(shown);
                    let range = start..text.len();
                    highlights.push((
                        range.clone(),
                        HighlightStyle {
                            color: Some(theme.link),
                            font_weight: role.highlight_weight(*style, honor),
                            font_style: (*style == InlineStyle::Emphasis)
                                .then_some(FontStyle::Italic),
                            strikethrough: (*style == InlineStyle::Strikethrough).then_some(
                                StrikethroughStyle {
                                    thickness: px(1.),
                                    color: Some(theme.link),
                                },
                            ),
                            underline: Some(UnderlineStyle {
                                thickness: px(1.),
                                color: Some(theme.link),
                                wavy: false,
                            }),
                            ..Default::default()
                        },
                    ));
                    if is_supported_markdown_link(url) {
                        links.push((range, url.clone()));
                    }
                }
            }
            InlineSpan::LineBreak => text.push('\n'),
            InlineSpan::Image { .. } => {}
        }
    }

    RichInlineRun {
        text,
        highlights,
        links,
    }
}

fn render_inline_text_segment(
    seg_id: &str,
    spans: &[InlineSpan],
    role: InlineRole,
    cell: Option<(CellSurface, &TableClicks)>,
    workspace_root: &str,
    base_dir: Option<&str>,
    cx: &App,
) -> AnyElement {
    let run = build_rich_inline_run(spans, role, cx);
    let spoken = run.text.replace('\u{2009}', "");
    let mut selectable = SelectableRichText::new(named_id(format!("{seg_id}:sel")), run.text);
    if let Some((surface, clicks)) = cell {
        selectable = selectable.in_table_cell(surface, clicks);
    }
    if !run.highlights.is_empty() {
        selectable = selectable.with_highlights(run.highlights);
    }
    if !run.links.is_empty() {
        selectable = selectable.with_links_in_dir(
            run.links,
            workspace_root.to_owned(),
            base_dir.map(str::to_owned),
        );
    }
    let content = selectable.into_any_element();
    // Keep the selection surface full width even when the glyphs are centered or right-aligned.
    let container = div().w_full().min_w_0();
    if !matches!(
        role,
        InlineRole::Header {
            expose_text_nodes: false
        }
    ) {
        container
            .id(named_id(format!("{seg_id}:text")))
            .role(Role::Label)
            .aria_label(spoken)
            .child(content)
            .into_any_element()
    } else {
        container.child(content).into_any_element()
    }
}

fn render_inline_image(
    img_key: String,
    alt: &str,
    url: &str,
    workspace_root: &str,
    base_dir: Option<&str>,
    api: &ApiClient,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    let shown = if alt.is_empty() { url } else { alt }.to_string();
    let resolved = resolve_markdown_image_source(url, workspace_root, base_dir, api);
    let fallback = format!("图片加载失败：{shown}");

    match resolved {
        Some((source, open_target)) => render_image_frame(
            ImagePreviewItem {
                key: img_key,
                source,
                title: if alt.trim().is_empty() {
                    url.rsplit('/').next().unwrap_or(url).to_string()
                } else {
                    alt.to_string()
                },
                open_target,
            },
            shown,
            fallback,
            px(400.),
            true,
            on_preview_image,
            cx,
        ),
        None => div()
            .id(named_id(img_key))
            .role(Role::Image)
            .aria_label(shown)
            .max_w_full()
            .rounded_md()
            .overflow_hidden()
            .child(fallback)
            .into_any_element(),
    }
}

fn render_image_frame(
    item: ImagePreviewItem,
    shown: String,
    fallback: String,
    max_height: Pixels,
    show_border: bool,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    let img_key = &item.key;
    let source = &item.source;
    let theme = cx.theme();
    let ring = theme.ring;
    let known_dims = lookup_image_dimensions(source);
    let skeleton_bg = theme.muted.opacity(0.35);
    let mut frame = div()
        .id(named_id(img_key.clone()))
        .role(Role::Image)
        .aria_label(if on_preview_image.is_some() {
            format!("{shown}，点击查看大图")
        } else {
            shown
        })
        .max_w_full()
        .rounded_md()
        .overflow_hidden()
        .border_1()
        .border_color(if show_border {
            theme.border.opacity(0.55)
        } else {
            theme.transparent
        });

    let preview_el = if let Some(dims) = known_dims {
        let target = fit_inline_box(dims, px(960.), max_height);
        frame = frame.w(target.width).max_h(max_height);
        frame.style().aspect_ratio =
            Some(f32::from(target.width) / f32::from(target.height).max(1.0));
        img(source.clone())
            .id(named_id(format!("{img_key}:img")))
            .size_full()
            .object_fit(gpui::ObjectFit::Contain)
            .with_loading(move || div().size_full().bg(skeleton_bg).into_any_element())
            .with_fallback(move || div().child(fallback.clone()).into_any_element())
            .into_any_element()
    } else {
        img(source.clone())
            .id(named_id(format!("{img_key}:img")))
            .max_w_full()
            .max_h(max_height)
            .object_fit(gpui::ObjectFit::Contain)
            .with_loading(move || {
                div()
                    .w(px(360.))
                    .h(px(200.))
                    .max_w_full()
                    .bg(skeleton_bg)
                    .into_any_element()
            })
            .with_fallback(move || div().child(fallback.clone()).into_any_element())
            .into_any_element()
    };

    if let Some(cb) = on_preview_image {
        let cb_down = cb.clone();
        let source_down = item.source.clone();
        let cb_click = cb.clone();
        let key_click = img_key.clone();
        let item_click = item.clone();
        let cb_key = cb.clone();
        let key_key = img_key.clone();
        let item_key = item;
        let hover_border = theme.primary.opacity(0.65);

        frame = frame
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .focus_visible(move |s| s.border_color(ring))
            .hover(move |s| s.border_color(hover_border))
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                GlobalState::suppress_text_selection(cx);
                cb_down.prewarm(source_down.clone(), cx);
            })
            .on_click(move |_, _, cx| {
                cb_click.open(key_click.clone(), item_click.clone(), cx);
            })
            .on_key_down(move |event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    cb_key.open(key_key.clone(), item_key.clone(), cx);
                }
            });
    }

    frame.child(preview_el).into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_inline_spans(
    block_id: &str,
    spans: &[InlineSpan],
    role: InlineRole,
    cell: Option<(CellAlign, &TableClicks)>,
    workspace_root: &str,
    base_dir: Option<&str>,
    api: &ApiClient,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    let workspace_root = if api.remote.is_some() {
        "\0remote"
    } else {
        workspace_root
    };
    // Render contiguous non-image spans as a single selectable GPUI rich text element
    // so bold, italic, code, and links wrap continuously without breaking Chinese punctuation.
    if !spans.iter().any(|s| matches!(s, InlineSpan::Image { .. })) {
        return render_inline_text_segment(
            block_id,
            spans,
            role,
            cell.map(|(_, clicks)| (CellSurface::Whole, clicks)),
            workspace_root,
            base_dir,
            cx,
        );
    }

    let mut stack = match cell.map_or(CellAlign::Left, |(align, _)| align) {
        CellAlign::Left => v_flex().w_full().min_w_0().gap_2(),
        CellAlign::Center => v_flex().w_full().min_w_0().items_center().gap_2(),
        CellAlign::Right => v_flex().w_full().min_w_0().items_end().gap_2(),
    };
    let mut seg_start = 0usize;
    let mut seg_idx = 0usize;
    for (idx, span) in spans.iter().enumerate() {
        if let InlineSpan::Image { alt, url } = span {
            if seg_start < idx {
                let seg_id = format!("{block_id}:seg:{seg_idx}");
                seg_idx += 1;
                stack = stack.child(render_inline_text_segment(
                    &seg_id,
                    &spans[seg_start..idx],
                    role,
                    cell.map(|(_, clicks)| (CellSurface::TextSegment, clicks)),
                    workspace_root,
                    base_dir,
                    cx,
                ));
            }
            stack = stack.child(render_inline_image(
                format!("{block_id}:img:{idx}"),
                alt,
                url,
                workspace_root,
                base_dir,
                api,
                on_preview_image,
                cx,
            ));
            seg_start = idx + 1;
        }
    }
    if seg_start < spans.len() {
        let seg_id = format!("{block_id}:seg:{seg_idx}");
        stack = stack.child(render_inline_text_segment(
            &seg_id,
            &spans[seg_start..],
            role,
            cell.map(|(_, clicks)| (CellSurface::TextSegment, clicks)),
            workspace_root,
            base_dir,
            cx,
        ));
    }
    stack.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn honor_emphasis_is_medium_in_prose_and_bold_in_headers() {
        let body = InlineRole::Body;
        let header = InlineRole::Header {
            expose_text_nodes: false,
        };
        for style in [InlineStyle::Strong, InlineStyle::Emphasis] {
            assert_eq!(body.highlight_weight(style, true), Some(FontWeight(500.)));
        }
        assert_eq!(
            header.highlight_weight(InlineStyle::Strong, true),
            Some(FontWeight(700.))
        );
        assert_eq!(header.highlight_weight(InlineStyle::Emphasis, true), None);
        for role in [body, header] {
            assert_eq!(role.highlight_weight(InlineStyle::Plain, true), None);
            assert_eq!(
                role.highlight_weight(InlineStyle::Strong, false),
                Some(FontWeight(600.))
            );
            assert_eq!(role.highlight_weight(InlineStyle::Emphasis, false), None);
        }
    }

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
        let root = std::env::temp_dir().join(format!("tuka-markdown-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("satellite map.png"), []).unwrap();
        let root_text = root.to_str().unwrap();
        let image = local_file_url(root_text, None, "./satellite%20map.png", true).unwrap();
        assert_eq!(
            image.to_file_path().unwrap(),
            root.join("satellite map.png")
        );
        assert!(local_file_url(root_text, None, "../outside.png", true).is_none());
        assert!(local_file_url(root_text, None, "https://example.com/map.png", true).is_none());
        assert!(safe_markdown_url(root_text, image.as_str()).is_some());
        std::fs::remove_file(root.join("satellite map.png")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn only_allows_safe_link_protocols() {
        for url in [
            "https://example.org",
            "http://localhost:8080",
            "mailto:user@example.org",
        ] {
            assert!(safe_markdown_url("", url).is_some(), "{url}");
        }
        for url in [
            "javascript:alert(1)",
            "ms-msdt:blocked",
            "smb://host/path",
            "data:text/html,test",
            "file:///outside",
            "https://example.org\n",
            "../outside.exe",
            "//host/path",
        ] {
            assert!(safe_markdown_url("", url).is_none(), "{url:?}");
        }
    }

    #[test]
    fn builds_inline_diff_with_context_and_counts() {
        let old = "line1\nline2\nold_a\nold_b\nline5\nline6";
        let new = "line1\nline2\nnew_a\nline5\nline6";
        let diff = crate::markdown::diff::InlineDiff::build(old, new, usize::MAX);
        let (lines, added, removed) = (diff.lines, diff.added, diff.removed);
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
                style: InlineStyle::Plain,
                label: "Docs".into(),
                url: "https://example.com".into(),
            },
            InlineSpan::Link {
                style: InlineStyle::Plain,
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

    #[test]
    fn styled_links_round_trip_in_markdown_cells() {
        let input = "**前 https://e.org/a 后** 和 ~~https://e.org/b~~ 及 *https://e.org/c*";
        let blocks = crate::markdown::incremental::parse_blocks(input);
        let MdBlock::Paragraph { spans } = &blocks[0] else {
            panic!("expected paragraph");
        };
        let cell = inline_spans_to_markdown_cell(spans);
        assert_eq!(crate::markdown::incremental::parse_blocks(&cell), blocks);
    }

    #[test]
    fn formats_markdown_table_with_alignments_rich_inline_and_escaping() {
        let md = "\
| 名称 | 涨幅 | 备注 |
| :--- | ---: | :---: |
| 平安银行 | `1.2%` | **关注** [详情](https://example.com) |
| A | a \\| b | `x\\|y` |";
        let doc = IncrementalMarkdownDoc::from_complete(md);
        let Some(MdBlock::Table {
            headers,
            alignments,
            rows,
            ..
        }) = doc
            .committed_blocks()
            .first()
            .or_else(|| doc.tail_blocks().first())
        else {
            panic!("expected table");
        };

        let formatted = format_table_as_markdown(headers, alignments, rows);
        assert_eq!(
            formatted,
            "\
| 名称 | 涨幅 | 备注 |
| --- | ---: | :---: |
| 平安银行 | `1.2%` | **关注** [详情](https://example.com) |
| A | a \\| b | `x\\|y` |"
        );

        // Round-trip through the markdown parser must yield an identical table block.
        let reparsed = IncrementalMarkdownDoc::from_complete(&formatted);
        let Some(MdBlock::Table {
            headers: h2,
            alignments: a2,
            rows: r2,
            ..
        }) = reparsed
            .committed_blocks()
            .first()
            .or_else(|| reparsed.tail_blocks().first())
        else {
            panic!("expected round-trip table");
        };
        assert_eq!(headers, h2);
        assert_eq!(alignments, a2);
        assert_eq!(rows, r2);
    }

    #[test]
    fn formats_markdown_table_handles_backticks_linebreaks_and_empty() {
        assert_eq!(format_table_as_markdown(&[], &[], &[]), "");

        let headers = vec![
            vec![InlineSpan::Text("Col 1".into())],
            vec![InlineSpan::Text("Col 2".into())],
        ];
        let alignments = vec![CellAlign::Left, CellAlign::Right];
        let rows = vec![vec![
            vec![
                InlineSpan::Text("line1".into()),
                InlineSpan::LineBreak,
                InlineSpan::Text("line2".into()),
            ],
            vec![InlineSpan::Code("a`b".into())],
        ]];
        assert_eq!(
            format_table_as_markdown(&headers, &alignments, &rows),
            "| Col 1 | Col 2 |\n| --- | ---: |\n| line1<br>line2 | ``a`b`` |"
        );
    }

    #[test]
    fn resolves_web_and_workspace_file_links_for_copy_open_and_reveal() {
        let root = std::env::temp_dir().join(format!("tuka-link-resolve-{}", std::process::id()));
        let sub_dir = root.join("dist").join("monterey-arm64");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let dmg_path = sub_dir.join("Tuka macOS12.dmg");
        std::fs::write(&dmg_path, []).unwrap();
        let root_text = root.to_str().unwrap();

        let web = resolve_markdown_link_for_menu(root_text, "https://example.org/docs?a=1")
            .expect("web url");
        assert_eq!(web.kind, MarkdownLinkKind::Url);
        assert_eq!(web.copy_text, "https://example.org/docs?a=1");
        assert_eq!(web.open_url.as_deref(), Some("https://example.org/docs?a=1"));
        assert!(web.reveal_path.is_none());

        let mail = resolve_markdown_link_for_menu(root_text, "mailto:dev@example.org")
            .expect("mailto url");
        assert_eq!(mail.kind, MarkdownLinkKind::Url);
        assert_eq!(mail.copy_text, "mailto:dev@example.org");
        assert_eq!(mail.open_url.as_deref(), Some("mailto:dev@example.org"));

        let rel_file = resolve_markdown_link_for_menu(
            root_text,
            "./dist/monterey-arm64/Tuka%20macOS12.dmg#L10",
        )
        .expect("relative file");
        assert_eq!(rel_file.kind, MarkdownLinkKind::File);
        assert_eq!(PathBuf::from(&rel_file.copy_text), dmg_path);
        assert!(rel_file.open_url.is_some());
        assert_eq!(rel_file.reveal_path.as_deref(), Some(dmg_path.as_path()));

        let absolute = sub_dir.join("Tuka%20macOS12.dmg#L10");
        let absolute = absolute.to_str().unwrap();
        assert_eq!(
            resolve_markdown_link_for_menu(root_text, absolute).unwrap(),
            rel_file
        );
        let absolute_copy = resolve_markdown_link_for_menu("", absolute).unwrap();
        assert_eq!(absolute_copy, rel_file);

        let hash_path = sub_dir.join("report#1.md");
        std::fs::write(&hash_path, []).unwrap();
        let encoded = sub_dir.join("report%231.md#L3");
        let hash_target = resolve_markdown_link_for_menu(root_text, encoded.to_str().unwrap())
            .expect("encoded hash in filename");
        assert!(hash_target.can_preview_markdown);
        assert_eq!(hash_target.reveal_path.as_ref(), Some(&hash_path));
        assert_eq!(PathBuf::from(hash_target.copy_text), hash_path);
        assert!(hash_target.open_url.unwrap().ends_with("report%231.md#L3"));

        let file_url = Url::from_file_path(&dmg_path).unwrap();
        let abs_file =
            resolve_markdown_link_for_menu(root_text, file_url.as_str()).expect("file url");
        assert_eq!(abs_file.kind, MarkdownLinkKind::File);
        assert_eq!(PathBuf::from(&abs_file.copy_text), dmg_path);
        assert!(abs_file.open_url.is_some());
        assert_eq!(abs_file.reveal_path.as_deref(), Some(dmg_path.as_path()));

        // Workspace directory is copyable and revealable even though left-click open_url is None.
        let dir_target =
            resolve_markdown_link_for_menu(root_text, "dist/monterey-arm64").expect("workspace dir");
        assert_eq!(dir_target.kind, MarkdownLinkKind::File);
        assert_eq!(PathBuf::from(&dir_target.copy_text), sub_dir);
        assert!(dir_target.open_url.is_none());
        assert_eq!(
            dir_target.reveal_path,
            Some(std::fs::canonicalize(&sub_dir).unwrap())
        );

        // Missing files remain copyable, but cannot be opened or revealed.
        let outside_path = root.parent().unwrap().join("outside").join("archive.dmg");
        let outside_url = Url::from_file_path(&outside_path).unwrap();
        let outside =
            resolve_markdown_link_for_menu(root_text, outside_url.as_str()).expect("outside file");
        assert_eq!(outside.kind, MarkdownLinkKind::File);
        assert_eq!(Path::new(&outside.copy_text), outside_path);
        assert!(!outside.copy_text.starts_with("file://"));
        assert!(outside.open_url.is_none());
        assert!(outside.reveal_path.is_none());
        let parent = resolve_markdown_link_for_menu(root_text, "../#L2").unwrap();
        assert!(parent.open_url.is_none());
        assert!(parent.reveal_path.is_none());

        // Unsafe or anchor-only destinations are rejected completely.
        for bad in [
            "javascript:alert(1)",
            "data:text/html,hi",
            "smb://host/share/file",
            "file://remote-host/share/file",
            "//evil.example/a",
            "\\\\evil\\share\\a",
            "#section-1",
            "?query=1",
            "https://example.org\n",
        ] {
            assert!(
                resolve_markdown_link_for_menu(root_text, bad).is_none(),
                "{bad:?} should be rejected"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn markdown_preview_checks_the_resolved_file_extension() {
        assert!(is_markdown_file_path(r"\\?\C:\docs\guide.MD"));
        assert!(is_markdown_file_path(r"\\?\C:\docs\report#1.Markdown"));
        assert!(is_markdown_file_path("docs/issue#123.MdX"));
        assert!(!is_markdown_file_path("docs/report.md#1.txt"));
        assert!(!is_markdown_file_path("docs/report.md?1.txt"));
    }

    #[test]
    fn resolves_nested_document_relative_and_remote_markdown_links() {
        let root = std::env::temp_dir().join(format!(
            "tuka-md-relative-links-{}",
            std::process::id()
        ));
        let docs_dir = root.join("docs");
        let refs_dir = root.join("desktop").join("references");
        std::fs::create_dir_all(&docs_dir).unwrap();
        std::fs::create_dir_all(&refs_dir).unwrap();
        let readme = root.join("README.md");
        let guide = docs_dir.join("local-development.md");
        let perf = docs_dir.join("perf guide.md");
        let asset = docs_dir.join("diagram.png");
        let outside = root.parent().unwrap().join(format!(
            "tuka-outside-{}.md",
            std::process::id()
        ));
        std::fs::write(&readme, "# README").unwrap();
        std::fs::write(&guide, "# Guide").unwrap();
        std::fs::write(&perf, "# Perf").unwrap();
        std::fs::write(&asset, []).unwrap();
        std::fs::write(&outside, "# Outside").unwrap();

        let root_str = root.to_str().unwrap();
        let docs_str = docs_dir.to_str().unwrap();
        let refs_str = refs_dir.to_str().unwrap();

        // Sibling relative link with fragment resolves against document directory.
        let sibling = resolve_markdown_link_with_base(
            root_str,
            Some(docs_str),
            "local-development.md#mcp-setup",
        )
        .expect("sibling markdown");
        assert_eq!(sibling.kind, MarkdownLinkKind::File);
        assert_eq!(PathBuf::from(&sibling.copy_text), guide);
        assert!(sibling.open_url.is_some());
        assert!(sibling.can_preview_markdown);

        // Parent traversal stays inside workspace root.
        let parent_readme = resolve_markdown_link_with_base(
            root_str,
            Some(docs_str),
            "../README.md",
        )
        .expect("parent readme");
        assert_eq!(PathBuf::from(&parent_readme.copy_text), readme);
        assert!(parent_readme.can_preview_markdown);

        // Multi-level parent traversal with URL-encoded space.
        let cross_dir = resolve_markdown_link_with_base(
            root_str,
            Some(refs_str),
            "../../docs/perf%20guide.md#L12",
        )
        .expect("cross-dir markdown");
        assert_eq!(PathBuf::from(&cross_dir.copy_text), perf);
        assert!(cross_dir.can_preview_markdown);

        // Workspace-root-relative link inside nested document falls back to workspace root.
        let root_rel = resolve_markdown_link_with_base(
            root_str,
            Some(docs_str),
            "docs/local-development.md",
        )
        .expect("root-relative fallback");
        assert_eq!(PathBuf::from(&root_rel.copy_text), guide);
        assert!(root_rel.can_preview_markdown);

        // Non-markdown workspace file is openable, but not marked as markdown preview.
        let png = resolve_markdown_link_with_base(root_str, Some(docs_str), "./diagram.png")
            .expect("sibling png");
        assert!(png.open_url.is_some());
        assert!(!png.can_preview_markdown);

        // Ordinary local files can also be opened and revealed outside the workspace.
        let escaped_ref = format!("../../tuka-outside-{}.md", std::process::id());
        let escaped = resolve_markdown_link_with_base(root_str, Some(docs_str), &escaped_ref)
            .expect("outside markdown target");
        assert_eq!(Path::new(&escaped.copy_text), outside);
        assert!(escaped.open_url.is_some());
        assert_eq!(escaped.reveal_path.as_ref(), Some(&outside));
        assert!(escaped.can_preview_markdown);

        let outside_abs = resolve_markdown_link_with_base(root_str, None, outside.to_str().unwrap())
            .expect("absolute outside markdown");
        assert_eq!(PathBuf::from(&outside_abs.copy_text), outside);
        assert!(outside_abs.open_url.is_some());
        assert_eq!(outside_abs.reveal_path.as_ref(), Some(&outside));
        assert!(outside_abs.can_preview_markdown);

        let outside_file_url = Url::from_file_path(&outside).unwrap();
        let outside_from_url =
            resolve_markdown_link_with_base(root_str, None, outside_file_url.as_str())
                .expect("file url outside markdown");
        assert!(outside_from_url.open_url.is_some());
        assert!(outside_from_url.can_preview_markdown);

        // Relative links inside an outside-workspace Markdown document resolve against its dir,
        // even when workspace root is empty or points elsewhere.
        let outside_dir = root
            .parent()
            .unwrap()
            .join(format!("tuka-outside-dir-{}", std::process::id()));
        std::fs::create_dir_all(&outside_dir).unwrap();
        let outside_sibling = outside_dir.join("architecture.md");
        let outside_txt = outside_dir.join("notes.txt");
        let outside_ssh_dir = outside_dir.join(".ssh");
        std::fs::create_dir_all(&outside_ssh_dir).unwrap();
        let outside_ssh_md = outside_ssh_dir.join("secret.md");
        std::fs::write(&outside_sibling, "# Arch").unwrap();
        std::fs::write(&outside_txt, "plain").unwrap();
        std::fs::write(&outside_ssh_md, "# Secret").unwrap();

        let outside_rel = resolve_markdown_link_with_base(
            "",
            outside_dir.to_str(),
            "./architecture.md#overview",
        )
        .expect("relative link inside outside markdown");
        assert_eq!(PathBuf::from(&outside_rel.copy_text), outside_sibling);
        assert!(outside_rel.open_url.is_some());
        assert!(outside_rel.can_preview_markdown);

        let outside_missing = resolve_markdown_link_with_base(
            root_str,
            outside_dir.to_str(),
            "./missing.md",
        )
        .expect("missing outside markdown");
        assert!(!outside_missing.can_preview_markdown);

        let outside_non_md =
            resolve_markdown_link_with_base(root_str, outside_dir.to_str(), "./notes.txt")
                .expect("outside non-markdown");
        assert!(outside_non_md.open_url.is_some());
        assert_eq!(outside_non_md.reveal_path.as_ref(), Some(&outside_txt));
        assert!(!outside_non_md.can_preview_markdown);

        let outside_sensitive =
            resolve_markdown_link_with_base(root_str, None, outside_ssh_md.to_str().unwrap())
                .expect("sensitive outside markdown");
        assert!(outside_sensitive.open_url.is_none());
        assert!(!outside_sensitive.can_preview_markdown);
        for name in [".env", "secret.pem", "start.command", "open.lnk"] {
            let protected = outside_dir.join(name);
            std::fs::write(&protected, []).unwrap();
            let link = resolve_markdown_link_for_menu(root_str, protected.to_str().unwrap()).unwrap();
            assert!(link.open_url.is_none() && link.reveal_path.is_none(), "{name}");
        }

        #[cfg(unix)]
        {
            let symlink_md = outside_dir.join("evil.md");
            std::os::unix::fs::symlink(&outside_txt, &symlink_md).unwrap();
            let symlink_target = resolve_markdown_link_with_base(
                root_str,
                None,
                symlink_md.to_str().unwrap(),
            )
            .expect("symlink to non-markdown");
            assert!(!symlink_target.can_preview_markdown);
        }

        // Remote mode resolves relative paths lexically against document directory,
        // while keeping a workspace-root-relative fallback for non-escaping relative links.
        let remote_sibling = resolve_markdown_link_with_base(
            "\0remote",
            Some("/srv/tuka/docs"),
            "./local-development.md#section",
        )
        .expect("remote sibling");
        assert_eq!(remote_sibling.copy_text, "/srv/tuka/docs/local-development.md");
        assert!(remote_sibling.can_preview_markdown);
        assert_eq!(
            remote_sibling.fallback_preview_path.as_deref(),
            Some("local-development.md")
        );

        let remote_root_rel = resolve_markdown_link_with_base(
            "\0remote",
            Some("/srv/tuka/docs"),
            "docs/guide.md",
        )
        .expect("remote root-relative candidate");
        assert_eq!(remote_root_rel.copy_text, "/srv/tuka/docs/docs/guide.md");
        assert_eq!(
            remote_root_rel.fallback_preview_path.as_deref(),
            Some("docs/guide.md")
        );

        let remote_parent = resolve_markdown_link_with_base(
            "\0remote",
            Some("/srv/tuka/desktop/references"),
            "../../docs/perf%20guide.md",
        )
        .expect("remote parent");
        assert_eq!(remote_parent.copy_text, "/srv/tuka/docs/perf guide.md");
        assert!(remote_parent.can_preview_markdown);
        assert_eq!(remote_parent.fallback_preview_path, None);

        let remote_win = resolve_markdown_link_with_base(
            "\0remote",
            Some(r"C:\repo\docs"),
            "../README.md",
        )
        .expect("remote windows");
        assert_eq!(remote_win.copy_text, "C:/repo/README.md");
        assert!(remote_win.can_preview_markdown);
        assert_eq!(remote_win.fallback_preview_path, None);

        let remote_web = resolve_markdown_link_with_base(
            "\0remote",
            Some("/srv/tuka/docs"),
            "https://example.org/README.md",
        )
        .expect("remote web url");
        assert_eq!(remote_web.kind, MarkdownLinkKind::Url);
        assert!(!remote_web.can_preview_markdown);

        let _ = std::fs::remove_dir_all(&outside_dir);
        let _ = std::fs::remove_file(outside);
        let _ = std::fs::remove_dir_all(&root);
    }
}
