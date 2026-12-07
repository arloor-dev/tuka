use crate::api::client::ApiClient;
use crate::markdown::incremental::{IncrementalMarkdownDoc, InlineSpan, MdBlock};
use crate::state::session_vm::{SessionViewModel, TurnSegment};
use crate::ui::a11y::{a11y_label, named_id};
use crate::ui::image_cache::TukaImageCache;
use crate::ui::markdown_view::workspace_file_url;
use gpui::{
    AnyElement, App, CursorStyle, Entity, FocusHandle, Hsla, ImageSource, InteractiveElement as _,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit,
    ParentElement as _, Pixels, Point, Role, ScrollDelta, ScrollEvent,
    StatefulInteractiveElement as _, Styled, StyledImage as _, Window, div, img, point, px, rgba,
};
use gpui_base::FocusTrapElement as _;
use gpui_base::GlobalState;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::spinner::Spinner;
use gpui_component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt, h_flex, v_flex};
use gpui_kit_assets::IconName;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 5.0;
const ZOOM_STEP_FACTOR: f32 = 1.25;

/// A single viewable image item inside the lightbox gallery.
#[derive(Clone)]
pub struct ImagePreviewItem {
    pub key: String,
    pub source: ImageSource,
    pub title: String,
    pub open_target: Option<String>,
}

/// Callback invoked when the user clicks an inline image or thumbnail to open the lightbox.
/// Receives `(clicked_key, fallback_single_item, cx)`.
pub type OnPreviewImage = Rc<dyn Fn(String, ImagePreviewItem, &mut App)>;

/// Which thumbnail cache owns the gallery items currently open in the lightbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ImageGallerySource {
    #[default]
    Session,
    Subagent,
}

/// Interactive state for the full-window image lightbox viewer.
#[derive(Clone)]
pub struct ImageViewerState {
    pub items: Vec<ImagePreviewItem>,
    pub current_index: usize,
    pub gallery_source: ImageGallerySource,
    pub zoom: f32,
    pub pan: Point<Pixels>,
    pub drag_origin: Option<(Point<Pixels>, Point<Pixels>)>,
    pub did_drag: bool,
}

impl ImageViewerState {
    pub fn open(items: Vec<ImagePreviewItem>, current_index: usize) -> Option<Self> {
        if items.is_empty() {
            return None;
        }
        let clamped = current_index.min(items.len() - 1);
        Some(Self {
            items,
            current_index: clamped,
            gallery_source: ImageGallerySource::Session,
            zoom: 1.0,
            pan: Point::default(),
            drag_origin: None,
            did_drag: false,
        })
    }

    pub fn with_gallery_source(mut self, source: ImageGallerySource) -> Self {
        self.gallery_source = source;
        self
    }

    pub fn current(&self) -> Option<&ImagePreviewItem> {
        self.items.get(self.current_index)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn has_prev(&self) -> bool {
        self.current_index > 0
    }

    pub fn has_next(&self) -> bool {
        self.current_index + 1 < self.items.len()
    }

    pub fn prev(&mut self) -> bool {
        if self.has_prev() {
            self.current_index -= 1;
            self.reset_transform();
            true
        } else {
            false
        }
    }

    pub fn next(&mut self) -> bool {
        if self.has_next() {
            self.current_index += 1;
            self.reset_transform();
            true
        } else {
            false
        }
    }

    pub fn select_index(&mut self, index: usize) -> bool {
        if index < self.items.len() && index != self.current_index {
            self.current_index = index;
            self.reset_transform();
            true
        } else {
            false
        }
    }

    pub fn zoom_in(&mut self) {
        self.set_zoom(self.zoom * ZOOM_STEP_FACTOR);
    }

    pub fn zoom_out(&mut self) {
        self.set_zoom(self.zoom / ZOOM_STEP_FACTOR);
    }

    pub fn zoom_by_wheel(&mut self, delta_y: f32) {
        if delta_y.abs() < f32::EPSILON {
            return;
        }
        self.zoom = (self.zoom * 1.15_f32.powf(delta_y.clamp(-8.0, 8.0))).clamp(MIN_ZOOM, MAX_ZOOM);
        if self.zoom <= 1.0 {
            self.pan = Point::default();
        }
    }

    pub fn toggle_zoom_fit(&mut self) {
        if (self.zoom - 1.0).abs() < 0.05 {
            self.set_zoom(2.0);
        } else {
            self.reset_transform();
        }
    }

    pub fn set_zoom(&mut self, next_zoom: f32) {
        let clamped = next_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        // Snap near 100% for crisp fit experience.
        self.zoom = if (clamped - 1.0).abs() < 0.03 {
            1.0
        } else {
            clamped
        };
        if self.zoom <= 1.0 {
            self.pan = Point::default();
        }
    }

    pub fn reset_transform(&mut self) {
        self.zoom = 1.0;
        self.pan = Point::default();
        self.drag_origin = None;
        self.did_drag = false;
    }

    pub fn zoom_percent(&self) -> u32 {
        (self.zoom * 100.0).round().clamp(25.0, 500.0) as u32
    }

    pub fn start_drag(&mut self, mouse_pos: Point<Pixels>) {
        self.drag_origin = Some((mouse_pos, self.pan));
        self.did_drag = false;
    }

    pub fn update_drag(&mut self, mouse_pos: Point<Pixels>, base_w: Pixels, base_h: Pixels) -> bool {
        let Some((start_mouse, start_pan)) = self.drag_origin else {
            return false;
        };
        let dx = mouse_pos.x - start_mouse.x;
        let dy = mouse_pos.y - start_mouse.y;
        if !self.did_drag && (dx.abs() > px(3.) || dy.abs() > px(3.)) {
            self.did_drag = true;
        }
        if !self.did_drag {
            return false;
        }
        let max_x = base_w * (self.zoom * 0.65).max(0.5);
        let max_y = base_h * (self.zoom * 0.65).max(0.5);
        let next_x = (start_pan.x + dx).max(-max_x).min(max_x);
        let next_y = (start_pan.y + dy).max(-max_y).min(max_y);
        self.pan = point(next_x, next_y);
        true
    }

    pub fn end_drag(&mut self) {
        self.drag_origin = None;
    }
}

fn percent_decode_path(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                decoded.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(decoded).unwrap_or_else(|_| raw.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn normalize_subagent_screenshot_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
        let rest = &trimmed[7..];
        let b = rest.as_bytes();
        // Strip leading slash before Windows drive letters like `/C:/...`.
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            &rest[1..]
        } else {
            rest
        }
    } else {
        trimmed
    };
    percent_decode_path(stripped)
}

fn is_subagent_screenshot_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let normalized = normalize_subagent_screenshot_path(trimmed).replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 5 {
        return false;
    }
    let file = parts[parts.len() - 1];
    let screenshots = parts[parts.len() - 2];
    let run_dir = parts[parts.len() - 5];
    let lower_file = file.to_ascii_lowercase();
    let valid_ext = lower_file.ends_with(".png")
        || lower_file.ends_with(".jpg")
        || lower_file.ends_with(".jpeg")
        || lower_file.ends_with(".webp")
        || lower_file.ends_with(".gif");
    valid_ext
        && (lower_file.starts_with("shot-") || lower_file.starts_with("crop-"))
        && screenshots.eq_ignore_ascii_case("screenshots")
        && (run_dir.eq_ignore_ascii_case("browser-runs")
            || run_dir.eq_ignore_ascii_case("computer-runs"))
}

/// Resolves a Markdown image URL (tuka-media, /api/chat/media, http(s), workspace file,
/// or durable subagent screenshot) into a GPUI [`ImageSource`] and an optional external-open target.
pub fn resolve_markdown_image_source(
    url: &str,
    workspace_root: &str,
    api: &ApiClient,
) -> Option<(ImageSource, Option<String>)> {
    if url.starts_with("tuka-media://") || url.starts_with("/api/chat/media/") {
        let auth = api.authenticated_media_url(url);
        Some((auth.into(), None))
    } else if url.starts_with("http://") || url.starts_with("https://") {
        Some((
            api.authenticated_image_proxy_url(url).into(),
            Some(url.to_string()),
        ))
    } else if let Some(path) =
        workspace_file_url(workspace_root, url).and_then(|u| u.to_file_path().ok())
    {
        let target = path.to_string_lossy().into_owned();
        Some((path.into(), Some(target)))
    } else if is_subagent_screenshot_path(url) {
        let normalized = normalize_subagent_screenshot_path(url);
        let auth = api.authenticated_workspace_file_url(&normalized);
        Some((auth.into(), Some(normalized)))
    } else {
        None
    }
}

/// Collects all viewable images from a Markdown document in exact rendering order.
pub fn collect_markdown_images(
    turn_key: &str,
    doc: &IncrementalMarkdownDoc,
    workspace_root: &str,
    api: &ApiClient,
) -> Vec<ImagePreviewItem> {
    let mut out = Vec::new();
    for (idx, block) in doc.committed_blocks().iter().enumerate() {
        let block_id = format!("{turn_key}:c:{idx}");
        collect_block_images(&block_id, block, workspace_root, api, &mut out);
    }
    for (idx, block) in doc.tail_blocks().iter().enumerate() {
        let block_id = format!("{turn_key}:t:{idx}");
        collect_block_images(&block_id, block, workspace_root, api, &mut out);
    }
    out
}

fn collect_block_images(
    block_id: &str,
    block: &MdBlock,
    workspace_root: &str,
    api: &ApiClient,
    out: &mut Vec<ImagePreviewItem>,
) {
    match block {
        MdBlock::Heading { spans, .. } | MdBlock::Paragraph { spans } => {
            collect_inline_images(block_id, spans, workspace_root, api, out);
        }
        MdBlock::BlockQuote { blocks } => {
            for (i, block) in blocks.iter().enumerate() {
                collect_block_images(
                    &format!("{block_id}:quote:{i}"),
                    block,
                    workspace_root,
                    api,
                    out,
                );
            }
        }
        MdBlock::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (j, block) in item.iter().enumerate() {
                    collect_block_images(
                        &format!("{block_id}:li:{i}:{j}"),
                        block,
                        workspace_root,
                        api,
                        out,
                    );
                }
            }
        }
        MdBlock::Table { headers, rows, .. } => {
            for (col, spans) in headers.iter().enumerate() {
                collect_inline_images(
                    &format!("{block_id}:th:{col}"),
                    spans,
                    workspace_root,
                    api,
                    out,
                );
            }
            for (row, cells) in rows.iter().enumerate() {
                for (col, spans) in cells.iter().enumerate() {
                    collect_inline_images(
                        &format!("{block_id}:td:{row}:{col}"),
                        spans,
                        workspace_root,
                        api,
                        out,
                    );
                }
            }
        }
        MdBlock::CodeBlock { .. } | MdBlock::ThematicBreak => {}
    }
}

fn collect_inline_images(
    block_id: &str,
    spans: &[InlineSpan],
    workspace_root: &str,
    api: &ApiClient,
    out: &mut Vec<ImagePreviewItem>,
) {
    for (idx, span) in spans.iter().enumerate() {
        if let InlineSpan::Image { alt, url } = span {
            if let Some((source, open_target)) =
                resolve_markdown_image_source(url, workspace_root, api)
            {
                let title = if alt.trim().is_empty() {
                    url.rsplit('/').next().unwrap_or(url).to_string()
                } else {
                    alt.clone()
                };
                out.push(ImagePreviewItem {
                    key: format!("{block_id}:img:{idx}"),
                    source,
                    title,
                    open_target,
                });
            }
        }
    }
}

/// Collects all viewable images across the entire conversation timeline in chronological order.
pub fn collect_conversation_images(
    vm: &SessionViewModel,
    workspace_root: &str,
    api: &ApiClient,
    expanded_thinking: &HashSet<String>,
) -> Vec<ImagePreviewItem> {
    let mut out = Vec::new();
    for (turn_idx, turn) in vm.turns.iter().enumerate() {
        let turn_id = format!("turn:{turn_idx}:{}", turn.key);
        if turn.is_user() {
            for (img_idx, img_att) in turn.images.iter().enumerate() {
                if !img_att.url.is_empty() {
                    let full_url = api.authenticated_media_url(&img_att.url);
                    let title = if img_att.name.trim().is_empty() {
                        format!("图片附件 {}", img_idx + 1)
                    } else {
                        img_att.name.clone()
                    };
                    out.push(ImagePreviewItem {
                        key: format!("{turn_id}:img:{img_idx}"),
                        source: full_url.clone().into(),
                        title,
                        open_target: None,
                    });
                }
            }
            continue;
        }

        for (seg_idx, seg) in turn.segments.iter().enumerate() {
            let seg_id = turn.segment_element_id(turn_idx, seg_idx);
            match seg {
                TurnSegment::Thinking(doc) => {
                    if !doc.raw_text().is_empty()
                        && expanded_thinking
                            .contains(&turn.segment_thinking_key(turn_idx, seg_idx))
                    {
                        out.extend(collect_markdown_images(
                            &format!("{seg_id}:thinkmd"),
                            doc,
                            workspace_root,
                            api,
                        ));
                    }
                }
                TurnSegment::Text(doc) => {
                    if !doc.raw_text().is_empty() {
                        out.extend(collect_markdown_images(&seg_id, doc, workspace_root, api));
                    }
                }
                TurnSegment::HostedTools(_) | TurnSegment::ToolCalls(_) => {}
            }
        }
    }
    out
}

/// Stable gallery key for a subagent step's inline screenshot.
pub fn subagent_step_shot_key(prefix: &str, step: u64) -> String {
    format!("{prefix}:step-shot:{step}")
}

/// Builds gallery items for a subagent's inline step screenshots, summary markdown
/// images, and remaining bottom screenshot paths in visual order.
pub fn collect_subagent_images_with_steps(
    prefix: &str,
    step_screenshots: &[(u64, String, PathBuf)],
    summary_doc: Option<&IncrementalMarkdownDoc>,
    screenshots: &[PathBuf],
    workspace_root: &str,
    api: &ApiClient,
) -> Vec<ImagePreviewItem> {
    let mut out = Vec::new();
    for (step, action, path) in step_screenshots {
        let open_target = Some(path.to_string_lossy().into_owned());
        let label = if action.trim().is_empty() {
            "screenshot"
        } else {
            action.trim()
        };
        out.push(ImagePreviewItem {
            key: subagent_step_shot_key(prefix, *step),
            source: path.clone().into(),
            title: format!("第 {step:02} 步 · {label}"),
            open_target,
        });
    }
    if let Some(doc) = summary_doc {
        out.extend(collect_markdown_images(prefix, doc, workspace_root, api));
    }
    for (idx, path) in screenshots.iter().enumerate() {
        let title = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("页面截图 {}", idx + 1));
        let open_target = Some(path.to_string_lossy().into_owned());
        out.push(ImagePreviewItem {
            key: format!("{prefix}:shot:{idx}"),
            source: path.clone().into(),
            title,
            open_target,
        });
    }
    out
}

/// Builds gallery items for a subagent's summary markdown images and screenshot paths.
pub fn collect_subagent_images(
    prefix: &str,
    summary_doc: Option<&IncrementalMarkdownDoc>,
    screenshots: &[PathBuf],
    workspace_root: &str,
    api: &ApiClient,
) -> Vec<ImagePreviewItem> {
    collect_subagent_images_with_steps(prefix, &[], summary_doc, screenshots, workspace_root, api)
}

/// Callbacks wired from the root app to drive lightbox interactions.
pub struct ImageViewerCallbacks {
    pub on_transfer: Rc<dyn Fn(ImagePreviewItem, bool, &mut App)>,
    pub on_close: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_prev: Rc<dyn Fn(&mut App)>,
    pub on_next: Rc<dyn Fn(&mut App)>,
    pub on_select: Rc<dyn Fn(usize, &mut App)>,
    pub on_zoom_in: Rc<dyn Fn(&mut App)>,
    pub on_zoom_out: Rc<dyn Fn(&mut App)>,
    pub on_reset: Rc<dyn Fn(&mut App)>,
    pub on_toggle_zoom: Rc<dyn Fn(&mut App)>,
    pub on_wheel_zoom: Rc<dyn Fn(f32, &mut App)>,
    pub on_drag_start: Rc<dyn Fn(Point<Pixels>, &mut App)>,
    pub on_drag_move: Rc<dyn Fn(Point<Pixels>, Pixels, Pixels, &mut App)>,
    pub on_drag_end: Rc<dyn Fn(&mut App)>,
    pub on_open_external: Rc<dyn Fn(String, &mut App)>,
}

/// Renders the full-window image lightbox overlay with zoom, drag-to-pan,
/// previous/next navigation, keyboard shortcuts, and bottom thumbnail strip.
pub fn render_image_viewer_overlay(
    viewer: &ImageViewerState,
    focus_handle: &FocusHandle,
    feedback: Option<&str>,
    viewer_cache: &Entity<TukaImageCache>,
    thumb_cache: &Entity<TukaImageCache>,
    callbacks: ImageViewerCallbacks,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let Some(current) = viewer.current() else {
        return div().into_any_element();
    };

    let theme = cx.theme();
    let multi = viewer.len() > 1;
    let vp = window.viewport_size();
    let base_w = (vp.width - px(148.)).max(px(320.));
    let base_h = (vp.height - px(if multi { 176. } else { 108. })).max(px(240.));
    let display_w = base_w * viewer.zoom;
    let display_h = base_h * viewer.zoom;

    let overlay_bg = rgba(0x090b10e6);
    let chrome_bg = rgba(0x161922dd);
    let chrome_border = rgba(0xffffff24);
    let fg_bright = rgba(0xf4f6faff);
    let fg_muted = rgba(0xc2c8d6ff);

    // Keyboard navigation & zoom shortcuts on the focused lightbox overlay.
    let key_close = callbacks.on_close.clone();
    let key_prev = callbacks.on_prev.clone();
    let key_next = callbacks.on_next.clone();
    let key_zoom_in = callbacks.on_zoom_in.clone();
    let key_zoom_out = callbacks.on_zoom_out.clone();
    let key_reset = callbacks.on_reset.clone();

    // Top control bar
    let title = if current.title.trim().is_empty() {
        "图片预览".to_string()
    } else {
        current.title.clone()
    };
    let counter_label = format!("{} / {}", viewer.current_index + 1, viewer.len());
    let zoom_label = format!("{}%", viewer.zoom_percent());

    let zoom_out_cb = callbacks.on_zoom_out.clone();
    let zoom_in_cb = callbacks.on_zoom_in.clone();
    let reset_cb = callbacks.on_reset.clone();
    let reset_btn_cb = callbacks.on_reset.clone();
    let close_btn_cb = callbacks.on_close.clone();

    let mut top_actions = h_flex()
        .items_center()
        .gap_1()
        .child(
            Button::new("img-viewer-zoom-out")
                .accessibility_label("缩小图片")
                .tooltip("缩小 (-)")
                .ghost()
                .xsmall()
                .disabled(viewer.zoom <= MIN_ZOOM + 0.01)
                .icon(Icon::new(IconName::Minus).xsmall().text_color(fg_bright))
                .on_click(move |_, _, cx| zoom_out_cb(cx)),
        )
        .child(
            Button::new("img-viewer-zoom-pct")
                .accessibility_label(format!("当前缩放 {zoom_label}，点击重置"))
                .tooltip("重置为适应窗口 (0)")
                .ghost()
                .xsmall()
                .label(zoom_label)
                .text_color(fg_bright)
                .on_click(move |_, _, cx| reset_cb(cx)),
        )
        .child(
            Button::new("img-viewer-zoom-in")
                .accessibility_label("放大图片")
                .tooltip("放大 (+)")
                .ghost()
                .xsmall()
                .disabled(viewer.zoom >= MAX_ZOOM - 0.01)
                .icon(Icon::new(IconName::Plus).xsmall().text_color(fg_bright))
                .on_click(move |_, _, cx| zoom_in_cb(cx)),
        )
        .child(
            Button::new("img-viewer-reset")
                .accessibility_label("重置缩放与位置")
                .tooltip("适应窗口 (0)")
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::RotateCcw).xsmall().text_color(fg_bright))
                .on_click(move |_, _, cx| reset_btn_cb(cx)),
        );

    for (id, label, icon, save) in [
        ("copy-viewer-image", "复制图片", IconName::Copy, false),
        ("save-viewer-image", "另存为", IconName::Download, true),
    ] {
        let item = current.clone();
        let transfer = callbacks.on_transfer.clone();
        top_actions = top_actions.child(
            Button::new(id)
                .ghost()
                .xsmall()
                .tooltip(label)
                .accessibility_label(label)
                .icon(Icon::new(icon).xsmall().text_color(fg_bright))
                .on_click(move |_, _, cx| transfer(item.clone(), save, cx)),
        );
    }
    if let Some(feedback) = feedback {
        top_actions = top_actions.child(
            div()
                .id("viewer-image-feedback")
                .role(Role::Status)
                .text_xs()
                .text_color(fg_bright)
                .child(feedback.to_owned()),
        );
    }
    if let Some(target) = current.open_target.clone() {
        let open_cb = callbacks.on_open_external.clone();
        top_actions = top_actions.child(
            Button::new("img-viewer-open-ext")
                .accessibility_label("使用外部应用打开图片")
                .tooltip("外部打开")
                .ghost()
                .xsmall()
                .icon(
                    Icon::new(IconName::ExternalLink)
                        .xsmall()
                        .text_color(fg_bright),
                )
                .on_click(move |_, _, cx| open_cb(target.clone(), cx)),
        );
    }

    top_actions = top_actions.child(
        Button::new("img-viewer-close")
            .accessibility_id("tuka.image-viewer.close")
            .accessibility_label("关闭图片预览")
            .tooltip("关闭 (Esc)")
            .ghost()
            .xsmall()
            .icon(Icon::new(IconName::X).small().text_color(fg_bright))
            .on_click(move |_, window, cx| close_btn_cb(window, cx)),
    );

    let top_bar = h_flex()
        .id("img-viewer-topbar")
        .w_full()
        .h(px(52.))
        .flex_shrink_0()
        .px_4()
        .items_center()
        .justify_between()
        .gap_3()
        .bg(chrome_bg)
        .border_b_1()
        .border_color(chrome_border)
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            GlobalState::suppress_text_selection(cx);
            cx.stop_propagation();
        })
        .child(
            h_flex()
                .items_center()
                .gap_2p5()
                .flex_1()
                .min_w_0()
                .child(
                    a11y_label("img-viewer-title", title)
                        .truncate()
                        .text_sm()
                        .font_medium()
                        .text_color(fg_bright),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .bg(rgba(0xffffff1a))
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(fg_muted)
                        .child(counter_label),
                ),
        )
        .child(top_actions);

    // Center image canvas with wheel zoom, double-click zoom toggle, drag-to-pan, and side nav buttons.
    let wheel_cb = callbacks.on_wheel_zoom.clone();
    let drag_start_cb = callbacks.on_drag_start.clone();
    let toggle_zoom_cb = callbacks.on_toggle_zoom.clone();
    let drag_move_cb = callbacks.on_drag_move.clone();
    let drag_end_cb = callbacks.on_drag_end.clone();
    let drag_out_cb = callbacks.on_drag_end.clone();
    let drag_released_cb = callbacks.on_drag_end.clone();
    let backdrop_close_cb = callbacks.on_close.clone();

    let is_zoomed = viewer.zoom > 1.01;
    let is_dragging = viewer.drag_origin.is_some();
    let img_cursor = if is_dragging {
        CursorStyle::ClosedHand
    } else if is_zoomed {
        CursorStyle::OpenHand
    } else {
        CursorStyle::PointingHand
    };

    let fallback_text = format!("图片加载失败：{}", current.title);
    let cached_thumb = match &current.source {
        ImageSource::Resource(resource) => thumb_cache.read(cx).peek_loaded(resource),
        _ => None,
    };
    let viewer_ready = match &current.source {
        ImageSource::Resource(resource) => {
            matches!(viewer_cache.read(cx).peek_result(resource), Some(Ok(_)))
        }
        _ => true,
    };
    let has_thumb_placeholder = cached_thumb.is_some();

    let mut image_surface = div()
        .id(named_id(format!(
            "img-viewer-canvas:{}:{}",
            viewer.current_index, current.key
        )))
        .relative()
        .left(viewer.pan.x)
        .top(viewer.pan.y)
        .flex_shrink_0()
        .cursor(img_cursor)
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
            GlobalState::suppress_text_selection(cx);
            cx.stop_propagation();
            if event.click_count >= 2 {
                toggle_zoom_cb(cx);
            } else if is_zoomed {
                drag_start_cb(event.position, cx);
            }
        });

    if !viewer_ready
        && let Some(thumb) = cached_thumb
    {
        image_surface = image_surface.child(
            div().absolute().inset_0().child(
                img(ImageSource::Render(thumb))
                    .w(display_w)
                    .h(display_h)
                    .object_fit(ObjectFit::Contain),
            ),
        );
    }

    let image_surface = image_surface.child(
        img(current.source.clone())
            .image_cache(viewer_cache)
            .w(display_w)
            .h(display_h)
            .object_fit(ObjectFit::Contain)
            .with_loading(move || {
                if has_thumb_placeholder {
                    div()
                        .w(display_w)
                        .h(display_h)
                        .flex()
                        .items_end()
                        .justify_end()
                        .p_3()
                        .child(
                            div()
                                .rounded_full()
                                .bg(chrome_bg)
                                .border_1()
                                .border_color(chrome_border)
                                .p_1p5()
                                .child(Spinner::new().xsmall().color(fg_bright.into())),
                        )
                        .into_any_element()
                } else {
                    div()
                        .w(display_w)
                        .h(display_h)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Spinner::new().small().color(fg_bright.into()))
                        .into_any_element()
                }
            })
            .with_fallback(move || {
                if has_thumb_placeholder {
                    div().w(display_w).h(display_h).into_any_element()
                } else {
                    div()
                        .px_4()
                        .py_3()
                        .rounded_lg()
                        .bg(chrome_bg)
                        .border_1()
                        .border_color(chrome_border)
                        .text_sm()
                        .text_color(fg_muted)
                        .child(fallback_text.clone())
                        .into_any_element()
                }
            }),
    );

    let mut stage = div()
        .id("img-viewer-stage")
        .flex_1()
        .w_full()
        .min_h_0()
        .relative()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .on_scroll(move |event: &ScrollEvent, _, cx| {
            cx.stop_propagation();
            let delta_y = match event.delta {
                ScrollDelta::Lines(d) => d.y,
                ScrollDelta::Pixels(d) => d.y / px(16.),
            };
            wheel_cb(delta_y, cx);
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            GlobalState::suppress_text_selection(cx);
            cx.stop_propagation();
            backdrop_close_cb(window, cx);
        })
        .on_mouse_move(move |event: &MouseMoveEvent, _, cx| {
            if is_dragging {
                cx.stop_propagation();
                if event.pressed_button == Some(MouseButton::Left) {
                    drag_move_cb(event.position, base_w, base_h, cx);
                } else {
                    drag_released_cb(cx);
                }
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, _, cx| {
            if is_dragging {
                cx.stop_propagation();
                drag_end_cb(cx);
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
            if is_dragging {
                drag_out_cb(cx);
            }
        })
        .child(image_surface);

    if multi {
        let prev_cb = callbacks.on_prev.clone();
        let next_cb = callbacks.on_next.clone();
        let has_prev = viewer.has_prev();
        let has_next = viewer.has_next();

        stage = stage
            .child(
                div()
                    .absolute()
                    .left(px(16.))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        GlobalState::suppress_text_selection(cx);
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .rounded_full()
                            .bg(chrome_bg)
                            .border_1()
                            .border_color(chrome_border)
                            .p_1()
                            .opacity(if has_prev { 1.0 } else { 0.35 })
                            .child(
                                Button::new("img-viewer-prev")
                                    .accessibility_id("tuka.image-viewer.prev")
                                    .accessibility_label("上一张图片")
                                    .tooltip("上一张 (←)")
                                    .ghost()
                                    .small()
                                    .disabled(!has_prev)
                                    .icon(
                                        Icon::new(IconName::ChevronLeft)
                                            .small()
                                            .text_color(fg_bright),
                                    )
                                    .on_click(move |_, _, cx| prev_cb(cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .right(px(16.))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        GlobalState::suppress_text_selection(cx);
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .rounded_full()
                            .bg(chrome_bg)
                            .border_1()
                            .border_color(chrome_border)
                            .p_1()
                            .opacity(if has_next { 1.0 } else { 0.35 })
                            .child(
                                Button::new("img-viewer-next")
                                    .accessibility_id("tuka.image-viewer.next")
                                    .accessibility_label("下一张图片")
                                    .tooltip("下一张 (→)")
                                    .ghost()
                                    .small()
                                    .disabled(!has_next)
                                    .icon(
                                        Icon::new(IconName::ChevronRight)
                                            .small()
                                            .text_color(fg_bright),
                                    )
                                    .on_click(move |_, _, cx| next_cb(cx)),
                            ),
                    ),
            );
    }

    let mut overlay = v_flex()
        .id("img-viewer-overlay")
        .accessibility_id("tuka.image-viewer")
        .role(Role::Dialog)
        .aria_label(format!("图片预览：{}", current.title))
        .track_focus(focus_handle)
        .absolute()
        .inset_0()
        .size_full()
        .bg(overlay_bg)
        .occlude()
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            let key = event.keystroke.key.as_str();
            let key_char = event.keystroke.key_char.as_deref();
            match key {
                "escape" => {
                    cx.stop_propagation();
                    key_close(window, cx);
                }
                "left" => {
                    cx.stop_propagation();
                    key_prev(cx);
                }
                "right" => {
                    cx.stop_propagation();
                    key_next(cx);
                }
                "=" | "+" => {
                    cx.stop_propagation();
                    key_zoom_in(cx);
                }
                "-" | "_" => {
                    cx.stop_propagation();
                    key_zoom_out(cx);
                }
                "0" => {
                    cx.stop_propagation();
                    key_reset(cx);
                }
                _ => match key_char {
                    Some("+") | Some("=") => {
                        cx.stop_propagation();
                        key_zoom_in(cx);
                    }
                    Some("-") => {
                        cx.stop_propagation();
                        key_zoom_out(cx);
                    }
                    Some("0") => {
                        cx.stop_propagation();
                        key_reset(cx);
                    }
                    _ => {}
                },
            }
        })
        .child(top_bar)
        .child(stage);

    // Bottom thumbnail strip for quick switching across multi-image galleries.
    if multi {
        let mut strip = h_flex()
            .id("img-viewer-thumbs")
            .w_full()
            .h(px(68.))
            .flex_shrink_0()
            .px_4()
            .py_2()
            .items_center()
            .justify_center()
            .gap_2()
            .overflow_x_scroll()
            .bg(chrome_bg)
            .border_t_1()
            .border_color(chrome_border)
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                GlobalState::suppress_text_selection(cx);
                cx.stop_propagation();
            });

        for (idx, item) in viewer.items.iter().enumerate() {
            let active = idx == viewer.current_index;
            let select_cb = callbacks.on_select.clone();
            strip = strip.child(
                div()
                    .id(named_id(format!("img-viewer-thumb:{idx}")))
                    .role(Role::Button)
                    .aria_label(format!("查看第 {} 张图片：{}", idx + 1, item.title))
                    .flex_shrink_0()
                    .size(px(48.))
                    .rounded_md()
                    .overflow_hidden()
                    .border_2()
                    .border_color(if active {
                        theme.primary
                    } else {
                        Hsla::from(rgba(0xffffff26))
                    })
                    .opacity(if active { 1.0 } else { 0.65 })
                    .hover(|s| s.opacity(1.0))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        GlobalState::suppress_text_selection(cx);
                        cx.stop_propagation();
                    })
                    .on_click(move |_, _, cx| select_cb(idx, cx))
                    .child(
                        img(item.source.clone())
                            .image_cache(thumb_cache)
                            .size_full()
                            .object_fit(ObjectFit::Cover),
                    ),
            );
        }

        overlay = overlay.child(strip);
    }

    overlay
        .focus_trap("image-viewer-trap", focus_handle)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::client::ApiClient;
    use crate::api::types::{EventPart, EventView};
    use crate::sidecar::DaemonEndpoint;

    fn sample_items(n: usize) -> Vec<ImagePreviewItem> {
        (0..n)
            .map(|i| ImagePreviewItem {
                key: format!("img:{i}"),
                source: format!("https://example.com/{i}.png").into(),
                title: format!("Image {i}"),
                open_target: Some(format!("https://example.com/{i}.png")),
            })
            .collect()
    }

    fn make_part(part_type: &str) -> EventPart {
        EventPart {
            part_type: part_type.into(),
            text: String::new(),
            name: String::new(),
            call_id: String::new(),
            status: String::new(),
            args: None,
            result: None,
            data: String::new(),
            url: String::new(),
            mime_type: String::new(),
        }
    }

    #[test]
    fn viewer_navigation_and_zoom_clamp_cleanly() {
        assert!(ImageViewerState::open(vec![], 0).is_none());

        let mut viewer = ImageViewerState::open(sample_items(3), 1).unwrap();
        assert_eq!(viewer.current_index, 1);
        assert!(viewer.has_prev());
        assert!(viewer.has_next());

        viewer.zoom_in();
        assert!(viewer.zoom > 1.0);
        viewer.pan = point(px(40.), px(-20.));

        assert!(viewer.next());
        assert_eq!(viewer.current_index, 2);
        assert!(!viewer.has_next());
        assert_eq!(viewer.zoom, 1.0);
        assert_eq!(viewer.pan, Point::default());
        assert!(!viewer.next());

        assert!(viewer.prev());
        assert_eq!(viewer.current_index, 1);

        for _ in 0..20 {
            viewer.zoom_in();
        }
        assert!((viewer.zoom - MAX_ZOOM).abs() < 0.001);

        for _ in 0..30 {
            viewer.zoom_out();
        }
        assert!((viewer.zoom - MIN_ZOOM).abs() < 0.001);

        viewer.toggle_zoom_fit();
        assert_eq!(viewer.zoom, 1.0);
        viewer.toggle_zoom_fit();
        assert_eq!(viewer.zoom, 2.0);
    }

    #[test]
    fn collects_images_across_user_attachments_and_assistant_markdown() {
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:18080".into(),
            token: "tok".into(),
            data_dir: String::new(),
            managed: false,
        });
        let mut user_text = make_part("text");
        user_text.text = "look at this".into();
        let mut user_img = make_part("image");
        user_img.name = "shot.png".into();
        user_img.url = "/api/chat/media/abc".into();
        user_img.mime_type = "image/png".into();

        let mut assistant_text = make_part("text");
        assistant_text.text =
            "Here are two:\n\n![Chart](https://example.com/a.png)\n\n- ![Item](https://example.com/b.png)"
                .into();

        let events = vec![
            EventView {
                id: "e1".into(),
                response_id: String::new(),
                invocation_id: "inv1".into(),
                author: "user".into(),
                partial: false,
                reset: false,
                timestamp: String::new(),
                parts: vec![user_text, user_img],
                usage: None,
                error: None,
            },
            EventView {
                id: "e2".into(),
                response_id: String::new(),
                invocation_id: "inv1".into(),
                author: "assistant".into(),
                partial: false,
                reset: false,
                timestamp: String::new(),
                parts: vec![assistant_text],
                usage: None,
                error: None,
            },
        ];
        let vm = SessionViewModel::from_replay(
            "s1".into(),
            "demo".into(),
            "m1".into(),
            "desktop".into(),
            false,
            &events,
        );
        let items = collect_conversation_images(&vm, "", &api, &HashSet::new());
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].title, "shot.png");
        assert_eq!(items[1].title, "Chart");
        assert_eq!(items[2].title, "Item");
    }

    #[test]
    fn collects_subagent_summary_images_and_screenshots_in_order() {
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:18080".into(),
            token: "tok".into(),
            data_dir: String::new(),
            managed: false,
        });
        let doc = IncrementalMarkdownDoc::from_complete("![SummaryShot](https://example.com/s.png)");
        let shots = vec![PathBuf::from("step1.png"), PathBuf::from("step2.png")];
        let items = collect_subagent_images("agent:inv1:call1", Some(&doc), &shots, "", &api);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].title, "SummaryShot");
        assert_eq!(items[1].title, "step1.png");
        assert_eq!(items[2].title, "step2.png");
    }

    #[test]
    fn collects_step_screenshots_before_summary_and_bottom_gallery() {
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:18080".into(),
            token: "tok".into(),
            data_dir: String::new(),
            managed: false,
        });
        let doc = IncrementalMarkdownDoc::from_complete("![SummaryShot](https://example.com/s.png)");
        let step_shots = vec![(2, "screenshot".to_owned(), PathBuf::from("shot-2.png"))];
        let shots = vec![PathBuf::from("crop-2.png")];
        let items = collect_subagent_images_with_steps(
            "agent:inv1:call1",
            &step_shots,
            Some(&doc),
            &shots,
            "",
            &api,
        );
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].key, subagent_step_shot_key("agent:inv1:call1", 2));
        assert_eq!(items[0].title, "第 02 步 · screenshot");
        assert_eq!(items[1].title, "SummaryShot");
        assert_eq!(items[2].title, "crop-2.png");
    }

    #[test]
    fn resolves_macos_subagent_screenshot_paths_with_spaces_without_double_encoding() {
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:18080".into(),
            token: "tok".into(),
            data_dir: String::new(),
            managed: false,
        });
        let raw_path = "/Users/bytedance/Library/Application Support/tuka/computer-runs/ef0f/db3b/screenshots/shot-3.png";
        let encoded_path = "/Users/bytedance/Library/Application%20Support/tuka/computer-runs/ef0f/db3b/screenshots/shot-3.png";
        let file_uri = "file:///Users/bytedance/Library/Application%20Support/tuka/computer-runs/ef0f/db3b/screenshots/shot-3.png";

        for candidate in [raw_path, encoded_path, file_uri] {
            let (source, open_target) =
                resolve_markdown_image_source(candidate, "", &api).expect("should resolve");
            assert_eq!(open_target.as_deref(), Some(raw_path));
            let rendered_uri = match source {
                ImageSource::Resource(gpui::Resource::Uri(uri)) => uri.to_string(),
                _ => panic!("expected uri resource"),
            };
            assert!(
                rendered_uri.contains("Application%20Support"),
                "expected single percent-encoded space in {rendered_uri}"
            );
            assert!(
                !rendered_uri.contains("Application%2520Support"),
                "must not double-encode spaces in {rendered_uri}"
            );
        }

        let doc = IncrementalMarkdownDoc::from_complete(&format!(
            "滚动前：\n\n![滚动前的会话列表]({raw_path})\n\n滚动后：\n\n![滚动后的会话列表]({encoded_path})"
        ));
        let items = collect_markdown_images("turn:1", &doc, "", &api);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "滚动前的会话列表");
        assert_eq!(items[0].open_target.as_deref(), Some(raw_path));
        assert_eq!(items[1].title, "滚动后的会话列表");
        assert_eq!(items[1].open_target.as_deref(), Some(raw_path));
    }

    #[test]
    fn conversation_gallery_keys_match_segmented_assistant_rendering() {
        use serde_json::json;
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:18080".into(),
            token: "tok".into(),
            data_dir: String::new(),
            managed: false,
        });
        let events = serde_json::from_value::<Vec<crate::api::types::EventView>>(json!([
            {"id":"a1","invocationId":"run","author":"assistant","parts":[
                {"type":"thinking","text":"先看第一张图 ![Think1](https://example.com/t1.png)"},
                {"type":"text","text":"![Body1](https://example.com/b1.png)"},
                {"type":"tool_call","callId":"c1","name":"Read"},
                {"type":"thinking","text":"再看第二张图 ![Think2](https://example.com/t2.png)"},
                {"type":"text","text":"![Body2](https://example.com/b2.png)"}
            ]}
        ]))
        .unwrap();
        let vm = SessionViewModel::from_replay(
            "gallery-seg".into(),
            String::new(),
            String::new(),
            String::new(),
            false,
            &events,
        );
        let turn = &vm.turns[0];
        let mut expanded = HashSet::new();
        expanded.insert(turn.segment_thinking_key(0, 0));
        expanded.insert(turn.segment_thinking_key(0, 3));

        let items = collect_conversation_images(&vm, "", &api, &expanded);
        assert_eq!(items.len(), 4);
        assert!(items[0].key.starts_with(&format!(
            "{}:thinkmd:",
            turn.segment_element_id(0, 0)
        )));
        assert!(items[1].key.starts_with(&format!(
            "{}:",
            turn.segment_element_id(0, 1)
        )));
        assert!(items[2].key.starts_with(&format!(
            "{}:thinkmd:",
            turn.segment_element_id(0, 3)
        )));
        assert!(items[3].key.starts_with(&format!(
            "{}:",
            turn.segment_element_id(0, 4)
        )));
    }
}
