use crate::ui::markdown_view::MarkdownLinkTarget;
use gpui::{
    AnyTooltip, App, AppContext as _, BorderStyle, Bounds, ContentMask, Corners, CursorStyle,
    DispatchPhase, Edges, Element, ElementId, GlobalElementId, HighlightStyle, Hitbox,
    HitboxBehavior, HitboxId, Hsla, InspectorElementId, LayoutId, ListOffset, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, SharedString, Size,
    StyledText, Subscription, TextAlign, TextLayout, Window, px, transparent_black,
};
use gpui_base::{
    TextSelection, TextSelectionCoverage, TextSelectionHandle, TextSelectionRegistration,
    TextSelectionRun,
};
use gpui_component::ActiveTheme as _;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

mod code_grid;
use code_grid::CodeGrid;

#[derive(Default)]
struct LinkState {
    pressed: RefCell<Option<(Point<Pixels>, String)>>,
    last_hitbox: Cell<Option<HitboxId>>,
}

const PENDING_CONTEXT_LINK_TTL: Duration = Duration::from_millis(250);

struct PendingContextLink {
    target: MarkdownLinkTarget,
    recorded_at: Instant,
}

thread_local! {
    static FRAME_SELECTION_ORDER: Cell<u64> = const { Cell::new(0) };
    static PENDING_CONTEXT_LINK: RefCell<Option<PendingContextLink>> = const { RefCell::new(None) };
}

fn clear_pending_context_link() {
    PENDING_CONTEXT_LINK.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

fn set_pending_context_link(target: MarkdownLinkTarget) {
    PENDING_CONTEXT_LINK.with(|slot| {
        *slot.borrow_mut() = Some(PendingContextLink {
            target,
            recorded_at: Instant::now(),
        });
    });
}

/// Takes the Markdown link hit by the most recent right-click, if it occurred
/// within the active event dispatch window.
pub(crate) fn take_pending_context_link() -> Option<MarkdownLinkTarget> {
    PENDING_CONTEXT_LINK.with(|slot| {
        let pending = slot.borrow_mut().take()?;
        (pending.recorded_at.elapsed() <= PENDING_CONTEXT_LINK_TTL).then_some(pending.target)
    })
}

/// Resets the per-frame reading-order counter used to order cross-element text selection.
/// Call once at the start of the root view's `render`.
pub fn begin_render_frame() {
    FRAME_SELECTION_ORDER.with(|counter| counter.set(0));
}

// List measurement can request rows in reverse order or more than once.
/// Selection ownership outlives GPUI list elements, but only for selected runs.
/// The high word identifies a row, the low word its run in reading order.
#[derive(Default, Clone)]
pub struct TimelineSelection(Rc<RefCell<SelectionState>>);
#[derive(Default)]
struct SelectionState {
    runs: std::collections::BTreeMap<u64, OwnedRichSelection>,
    painted: std::collections::HashSet<u64>,
    gaps: Vec<(Range<usize>, TextSelectionHandle)>,
    all: Option<TextSelectionHandle>,
    edges: [Option<TextSelectionHandle>; 2],
}
thread_local! {
    static CURRENT:RefCell<Option<TimelineSelection>>=const{RefCell::new(None)};
}

const HIDDEN_ENDPOINT_DISTANCE: f32 = 65_536.0;
const HIDDEN_GAP_Y: f32 = 1_000_000.0;
const HIDDEN_RUN_STEP: f32 = 4.0;
const HIDDEN_SCROLL_WRAP: f32 = 4_096.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HiddenPlacement {
    Above,
    Below,
}

fn hidden_scroll_tag(scroll_top: ListOffset) -> Pixels {
    // Quantized to 0.25 px so `far_y ± tag` and `∓ tag` cancel bit-exactly in f32:
    // SelectionEndpoint::resolve stays constant (avoiding spurious SelectionChanged
    // refreshes), while (bounds, scroll_offset) still advances on every scroll frame
    // so gpui-base's 3-tick auto_scroll_stall only fires at real list ends.
    let raw = scroll_top.item_ix as f32 * 32.0 + f32::from(scroll_top.offset_in_item);
    let wrapped = raw.rem_euclid(HIDDEN_SCROLL_WRAP);
    px((wrapped * 4.0).round() * 0.25)
}

fn hidden_endpoint_geometry(
    viewport: Bounds<Pixels>,
    placement: HiddenPlacement,
    slot_offset: usize,
    scroll_tag: Pixels,
) -> (Bounds<Pixels>, Point<Pixels>) {
    let step = px(slot_offset as f32 * HIDDEN_RUN_STEP);
    let (far_y, signed_tag) = match placement {
        HiddenPlacement::Above => (
            px(f32::from(viewport.top()).round() - HIDDEN_ENDPOINT_DISTANCE) - step,
            -scroll_tag,
        ),
        HiddenPlacement::Below => (
            px(f32::from(viewport.bottom()).round() + HIDDEN_ENDPOINT_DISTANCE) + step,
            scroll_tag,
        ),
    };
    let bounds = Bounds::new(
        Point::new(viewport.left(), far_y + signed_tag),
        Size::default(),
    );
    let scroll_offset = Point::new(px(0.), -signed_tag);
    (bounds, scroll_offset)
}

#[allow(clippy::too_many_arguments)]
fn register_hidden_endpoint(
    handle: &TextSelectionHandle,
    order: u64,
    viewport: Bounds<Pixels>,
    placement: HiddenPlacement,
    slot_offset: usize,
    scroll_tag: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    let (bounds, scroll_offset) =
        hidden_endpoint_geometry(viewport, placement, slot_offset, scroll_tag);
    let mask = (viewport.size.width > px(0.) && viewport.size.height > px(0.))
        .then_some(ContentMask { bounds: viewport });
    let hitbox = if mask.is_some() {
        window.with_content_mask(mask, |window| {
            window.insert_hitbox(bounds, HitboxBehavior::Normal)
        })
    } else {
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    };
    // A cached list can replay without running finish(). Keep off-screen
    // endpoints registered on the correct side of the viewport so upward and
    // downward cross-screen selections preserve highlights, copy order, and auto-scroll.
    SelectionRun {
        handle: handle.clone(),
        hitbox,
        bounds,
        scroll: scroll_offset,
        order,
        visible: false,
    }
    .register(window, cx);
}

fn register_hidden_gap(
    handle: &TextSelectionHandle,
    order: u64,
    window: &mut Window,
    cx: &mut App,
) {
    // Keep synthetic gap / select-all placeholders far below the viewport inside an
    // empty content mask so gpui-base's endpoint() predecessor/first fallback and
    // auto_scroll_viewport() ignore them while copy_items() still includes them by order.
    let bounds = Bounds::new(Point::new(px(0.), px(HIDDEN_GAP_Y)), Size::default());
    let hitbox = window.with_content_mask(
        Some(ContentMask {
            bounds: Bounds::default(),
        }),
        |window| window.insert_hitbox(bounds, HitboxBehavior::Normal),
    );
    SelectionRun {
        handle: handle.clone(),
        hitbox,
        bounds,
        scroll: Point::default(),
        order,
        visible: false,
    }
    .register(window, cx);
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuoteAnchor {
    pub x: Pixels,
    pub line_top: Pixels,
    pub line_bottom: Pixels,
    pub prefer_above: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct SelectionMetrics {
    has_non_whitespace: bool,
    first_line_top: Option<Pixels>,
    last_line_bottom: Option<Pixels>,
    last_line_right: Pixels,
    line_height: Pixels,
}

impl TimelineSelection {
    /// Only quote a finished non-whitespace selection with both ends in this
    /// timeline. The window selection is also shared by the inspector and other
    /// surfaces.
    pub fn quote_anchor(&self, cx: &App) -> Option<QuoteAnchor> {
        let state = self.0.borrow();
        let mut anchor_order = None;
        let mut anchor_pt = None;
        let mut cursor_order = None;
        let mut cursor_pt = None;
        let mut cursor_metrics = None;
        let mut has_non_whitespace = !state.gaps.is_empty();
        for (&order, run) in &state.runs {
            if run.state.handle.has_local_selection(cx) {
                let metrics = run.state.metrics.get();
                let bottom = metrics.last_line_bottom?;
                return metrics.has_non_whitespace.then_some(QuoteAnchor {
                    x: metrics.last_line_right,
                    line_top: bottom - metrics.line_height,
                    line_bottom: bottom,
                    prefer_above: false,
                });
            }
            let Some(snapshot) = run.state.handle.snapshot(cx) else {
                continue;
            };
            if snapshot.is_selecting() {
                return None;
            }
            let metrics = run.state.metrics.get();
            if metrics.has_non_whitespace
                || (snapshot.coverage() == TextSelectionCoverage::Full
                    && !run.state.full_clean_text.borrow().trim().is_empty())
            {
                has_non_whitespace = true;
            }
            let id = Some(run.state.handle.entity_id());
            if snapshot.anchor().entity_id() == id {
                anchor_order = Some(order);
                anchor_pt = snapshot.window_points().map(|p| p.anchor());
            }
            if snapshot.cursor().entity_id() == id {
                cursor_order = Some(order);
                cursor_pt = snapshot.window_points().map(|p| p.cursor());
                cursor_metrics = Some(metrics);
            }
        }
        let (anchor_order, cursor_order, cursor_pt, metrics) =
            (anchor_order?, cursor_order?, cursor_pt?, cursor_metrics?);
        if !has_non_whitespace {
            return None;
        }
        let line_height = if metrics.line_height > px(0.) {
            metrics.line_height
        } else {
            px(20.)
        };
        let prefer_above = cursor_order < anchor_order
            || (cursor_order == anchor_order
                && anchor_pt.is_some_and(|a| cursor_pt.y + line_height * 0.5 < a.y));
        let (line_top, line_bottom) = if prefer_above {
            match metrics.first_line_top {
                Some(top) => (top, top + line_height),
                None => (
                    cursor_pt.y - line_height * 0.5,
                    cursor_pt.y + line_height * 0.5,
                ),
            }
        } else {
            match metrics.last_line_bottom {
                Some(bottom) => (bottom - line_height, bottom),
                None => (
                    cursor_pt.y - line_height * 0.5,
                    cursor_pt.y + line_height * 0.5,
                ),
            }
        };
        Some(QuoteAnchor {
            x: cursor_pt.x,
            line_top,
            line_bottom,
            prefer_above,
        })
    }

    // A drag can already own endpoints before it is eligible for quoting.
    pub fn has_selection(&self, cx: &App) -> bool {
        let state = self.0.borrow();
        state.all.is_some()
            || !state.gaps.is_empty()
            || state
                .edges
                .iter()
                .flatten()
                .any(|edge| edge.snapshot(cx).is_some())
            || state.runs.values().any(|run| {
                run.state.handle.has_local_selection(cx) || run.state.handle.snapshot(cx).is_some()
            })
    }

    pub fn can_quote(&self, cx: &App) -> bool {
        let state = self.0.borrow();
        state
            .all
            .as_ref()
            .is_some_and(|h| h.has_local_selection(cx))
            || state.runs.values().any(|run| {
                run.state.handle.has_local_selection(cx)
                    && run.state.metrics.get().has_non_whitespace
            })
            || self.quote_anchor(cx).is_some()
    }

    // Remap the unchanged suffix when disclosures insert or remove rows.
    // Never reuse an endpoint handle for unrelated content at the same index.
    pub fn splice(&self, removed: Range<usize>, inserted: usize) {
        let mut state = self.0.borrow_mut();
        let mut suffix = state.runs.split_off(&(((removed.start + 1) as u64) << 32));
        for (order, run) in suffix.split_off(&(((removed.end + 1) as u64) << 32)) {
            let shifted = order - ((removed.len() as u64) << 32) + ((inserted as u64) << 32);
            state.runs.insert(shifted, run);
        }
        state.gaps.clear();
        state.all = None;
    }

    pub fn select_all(&self, text: String, window: &mut Window, cx: &mut App) {
        TextSelection::clear(window, cx);
        let all = TextSelectionHandle::new(text, cx);
        all.set_local_selection(true, cx);
        self.0.borrow_mut().all = Some(all);
        window.refresh();
    }

    // Called after list prepaint. Keep the endpoints alive with empty hitboxes.
    // A fast scroll may skip entire rows. Fill those gaps from the model,
    // without constructing elements, accessibility nodes or text layouts.
    pub fn finish(
        &self,
        list: &gpui::ListState,
        window: &mut Window,
        cx: &mut App,
        text: &Rc<dyn Fn(Range<usize>, &App) -> String>,
    ) {
        let viewport = list.viewport_bounds();
        let scroll_top = list.logical_scroll_top();
        let mut state = self.0.borrow_mut();
        let SelectionState {
            runs,
            painted,
            gaps,
            all,
            edges,
        } = &mut *state;
        // gpui-base starts drag scrolling only where a clip hides text. A
        // virtual list can have thousands of unmounted rows but no partially
        // clipped glyphs. Report the scrollable sides even on the idle frame
        // so a single move followed by a stationary hold starts the timer.
        let offset = -list.scroll_px_offset_for_scrollbar().y;
        let max = list.max_offset_for_scrollbar().y;
        for (slot, available, side, order) in [
            (0, offset > px(0.), HiddenPlacement::Above, 0),
            (1, offset < max, HiddenPlacement::Below, u64::MAX),
        ] {
            if available {
                let edge =
                    edges[slot].get_or_insert_with(|| TextSelectionHandle::new(String::new(), cx));
                register_hidden_endpoint(edge, order, viewport, side, 0, px(0.), window, cx);
            } else if let Some(edge) = &edges[slot]
                && edge.snapshot(cx).is_some()
            {
                // A drag in the margin can use the upper marker as its
                // predecessor. Retiring a live endpoint clears the selection.
                register_hidden_gap(edge, order, window, cx);
            }
        }
        if let Some(handle) = all.as_ref() {
            if handle.has_local_selection(cx) {
                register_hidden_gap(handle, 0, window, cx);
            } else {
                *all = None;
            }
        }
        // Prune old rows in the same pass that discovers selections. A local
        // multi-click has no window snapshot, but still needs a hidden handle.
        let mut endpoint_rows = smallvec::SmallVec::<[u64; 2]>::new();
        let mut selected = false;
        let mut has_hidden = false;
        runs.retain(|&order, run| {
            let visible = painted.contains(&order);
            if let Some(snapshot) = run.state.handle.snapshot(cx) {
                selected = true;
                if snapshot.coverage() != TextSelectionCoverage::Full {
                    endpoint_rows.push(order >> 32);
                }
            } else if !visible && !run.state.handle.has_local_selection(cx) {
                return false;
            }
            has_hidden |= !visible;
            true
        });
        if !selected && !has_hidden {
            #[cfg(feature = "timeline-bench")]
            crate::ui::chat_view::bench::FAST_FINISHES.update(|n| n + 1);
            painted.clear();
            gaps.clear();
            return;
        }
        let painted_range = if has_hidden {
            painted
                .iter()
                .map(|&order| (order, order))
                .reduce(|(min, max), (order, _)| (min.min(order), max.max(order)))
        } else {
            None
        };
        let classify_hidden = |order: u64| -> HiddenPlacement {
            if let Some((min, max)) = painted_range {
                if order < min {
                    return HiddenPlacement::Above;
                }
                if order > max {
                    return HiddenPlacement::Below;
                }
            }
            let row_ix = ((order >> 32) as usize).saturating_sub(1);
            if row_ix < scroll_top.item_ix {
                HiddenPlacement::Above
            } else {
                HiddenPlacement::Below
            }
        };
        let keep_hidden = |order: u64, run: &OwnedRichSelection, cx: &App| {
            run.state.handle.has_local_selection(cx)
                || run.state.handle.snapshot(cx).is_some_and(|s| {
                    s.coverage() != TextSelectionCoverage::Full
                        || endpoint_rows.contains(&(order >> 32))
                })
        };
        let above_total = if has_hidden {
            runs.iter()
                .filter(|&(&order, run)| {
                    !painted.contains(&order)
                        && keep_hidden(order, run, cx)
                        && classify_hidden(order) == HiddenPlacement::Above
                })
                .count()
        } else {
            0
        };
        let mut previous = None;
        let mut count = 0;
        let scroll_tag = hidden_scroll_tag(scroll_top);
        let mut above_seen = 0usize;
        let mut below_seen = 0usize;
        runs.retain(|&order, run| {
            if !painted.contains(&order) {
                if !keep_hidden(order, run, cx) {
                    return false;
                }
                // Clear stale on-screen line bounds while off-screen so quote_anchor
                // falls back to the off-screen endpoint Y and hides the floating bar.
                let mut metrics = run.state.metrics.get();
                metrics.first_line_top = None;
                metrics.last_line_bottom = None;
                run.state.metrics.set(metrics);

                let placement = classify_hidden(order);
                let slot_offset = match placement {
                    HiddenPlacement::Above => {
                        let offset = above_total.saturating_sub(above_seen);
                        above_seen += 1;
                        offset
                    }
                    HiddenPlacement::Below => {
                        let offset = below_seen;
                        below_seen += 1;
                        offset
                    }
                };
                register_hidden_endpoint(
                    &run.state.handle,
                    order,
                    viewport,
                    placement,
                    slot_offset,
                    scroll_tag,
                    window,
                    cx,
                );
            }
            if run.state.handle.snapshot(cx).is_some() {
                let index = (order >> 32) as usize - 1;
                if let Some(prev) = previous
                    && prev + 1 < index
                {
                    let range = prev + 1..index;
                    if gaps.get(count).is_none_or(|(r, _)| r != &range) {
                        gaps.truncate(count);
                        let gap = TextSelectionHandle::new(String::new(), cx);
                        let model = text.clone();
                        let rows = range.clone();
                        gap.copy_with(move |cx| model(rows.clone(), cx), cx);
                        gaps.push((range, gap));
                    }
                    register_hidden_gap(&gaps[count].1, ((prev + 2) as u64) << 32, window, cx);
                    count += 1;
                }
                previous = Some(index);
            }
            true
        });
        painted.clear();
        gaps.truncate(count);
    }

    /// Prunes selection runs that were not painted in this frame for non-virtualized surfaces.
    pub fn finish_surface(&self) {
        let mut state = self.0.borrow_mut();
        let SelectionState { runs, painted, .. } = &mut *state;
        runs.retain(|order, _| painted.contains(order));
        painted.clear();
    }
}

const SURFACE_SELECTION_ORDER_BASE: u64 = 1u64 << 60;

/// Associates selectable text runs constructed inside `render` with a non-virtualized
/// surface selection tracker using deterministic reading order.
pub fn with_surface_selection<R>(
    selection: &TimelineSelection,
    render: impl FnOnce() -> R,
) -> R {
    let old = FRAME_SELECTION_ORDER.replace(SURFACE_SELECTION_ORDER_BASE);
    let previous = CURRENT.replace(Some(selection.clone()));
    let result = render();
    CURRENT.replace(previous);
    FRAME_SELECTION_ORDER.set(old);
    result
}

// RenderOnce elements (code cards and unified diffs) construct their text
// during layout. Reserve their run positions when building the parent row.
pub struct DeferredOrder(u64, Option<TimelineSelection>);
impl DeferredOrder {
    pub fn reserve() -> Self {
        let start = FRAME_SELECTION_ORDER.get();
        FRAME_SELECTION_ORDER.set(start + (1 << 20));
        Self(start, CURRENT.with_borrow(Clone::clone))
    }
    pub fn render<R>(self, f: impl FnOnce() -> R) -> R {
        let old = FRAME_SELECTION_ORDER.replace(self.0);
        let previous = CURRENT.replace(self.1);
        let result = f();
        CURRENT.replace(previous);
        FRAME_SELECTION_ORDER.set(old);
        result
    }
}

pub fn with_row_order<R>(
    index: usize,
    selection: &TimelineSelection,
    render: impl FnOnce() -> R,
) -> R {
    let old = FRAME_SELECTION_ORDER.replace(((index as u64) + 1) << 32);
    let previous = CURRENT.replace(Some(selection.clone()));
    let result = render();
    CURRENT.replace(previous);
    FRAME_SELECTION_ORDER.set(old);
    result
}
/// Allocates the next monotonic reading-order index for a selectable text run in this frame.
pub fn next_document_order() -> u64 {
    FRAME_SELECTION_ORDER.with(|counter| {
        let next = counter.get().saturating_add(1);
        counter.set(next);
        next
    })
}

/// Strips internal inline-code thin-space padding (`U+2009`) when copying selected text.
pub fn clean_copy_text(text: &str) -> String {
    if text.contains('\u{2009}') {
        text.replace('\u{2009}', "")
    } else {
        text.to_string()
    }
}

struct SelectionRun {
    handle: TextSelectionHandle,
    hitbox: Hitbox,
    bounds: Bounds<Pixels>,
    scroll: Point<Pixels>,
    order: u64,
    visible: bool,
}

impl SelectionRun {
    fn register(self, window: &mut Window, cx: &mut App) {
        let mut registration = TextSelectionRegistration::new(self.hitbox, self.bounds)
            .with_scroll_offset(self.scroll)
            .with_document_order(self.order)
            .with_rendered_element(&self.handle, window, cx);
        if self.visible {
            registration = registration.with_text_bounds(vec![self.bounds]);
        }
        self.handle.register(registration, window, cx);
    }
}

/// Convenience constructor for a plain selectable text element with automatic reading order.
pub fn selectable_text(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
) -> SelectableRichText {
    SelectableRichText::new(id, text)
}

/// Rich text element that participates in GPUI Base's window-wide [`TextSelection`]
/// (supporting partial drag selection, cross-block selection, double/triple click, and Ctrl/Cmd+C)
/// while also supporting styled highlights and clickable inline links.
pub struct SelectableRichText {
    id: ElementId,
    text: SharedString,
    styled_text: StyledText,
    code_highlights: Option<Vec<(Range<usize>, HighlightStyle)>>,
    grid: Option<Rc<CodeGrid>>,
    links: Vec<(Range<usize>, String)>,
    workspace_root: String,
    link_base_dir: Option<String>,
    document_order: u64,
    timeline: Option<TimelineSelection>,
    selection_color: Option<Hsla>,
    cell: Option<(CellSurface, TableClicks)>,
}

#[derive(Clone, Copy)]
pub(super) enum CellSurface {
    Whole,
    TextSegment,
}

impl SelectableRichText {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        Self {
            id: id.into(),
            styled_text: StyledText::new(text.clone()),
            code_highlights: None,
            grid: None,
            text,
            links: Vec::new(),
            workspace_root: String::new(),
            link_base_dir: None,
            document_order: next_document_order(),
            timeline: CURRENT.with_borrow(Clone::clone),
            selection_color: None,
            cell: None,
        }
    }

    pub(super) fn in_table_cell(mut self, surface: CellSurface, clicks: &TableClicks) -> Self {
        self.cell = Some((surface, clicks.clone()));
        self
    }

    pub fn with_highlights(
        mut self,
        highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    ) -> Self {
        self.styled_text = self.styled_text.with_highlights(highlights);
        self
    }

    pub(super) fn with_code_highlights(
        mut self,
        highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    ) -> Self {
        // Ordinary ASCII already fits the mono face. Keep GPUI's native fast path.
        if self.text.is_ascii() && !self.text.contains('\t') {
            return self.with_highlights(highlights);
        }
        self.code_highlights = Some(highlights.into_iter().collect());
        self
    }

    #[allow(dead_code)]
    pub fn with_links(
        mut self,
        links: Vec<(Range<usize>, String)>,
        workspace_root: String,
    ) -> Self {
        self.links = links;
        self.workspace_root = workspace_root;
        self.link_base_dir = None;
        self
    }

    pub fn with_links_in_dir(
        mut self,
        links: Vec<(Range<usize>, String)>,
        workspace_root: String,
        link_base_dir: Option<String>,
    ) -> Self {
        self.links = links;
        self.workspace_root = workspace_root;
        self.link_base_dir = link_base_dir;
        self
    }

    #[allow(dead_code)]
    pub fn document_order(mut self, order: u64) -> Self {
        self.document_order = order;
        self
    }

    #[allow(dead_code)]
    pub fn selection_color(mut self, color: Hsla) -> Self {
        self.selection_color = Some(color);
        self
    }

    fn paint_selection(quads: &[Bounds<Pixels>], color: Hsla, window: &mut Window) {
        for &bounds in quads {
            window.paint_quad(PaintQuad {
                bounds,
                background: color.into(),
                corner_radii: Corners::default(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::default(),
            });
        }
    }
}

struct OwnedRichSelection {
    last_text: SharedString,
    state: Rc<SelectableRichLayoutState>,
    _refresh: Subscription,
}

// Layout, copy and pointer callbacks share one allocation per retained run.
// The handle's own copy callback holds only a Weak reference back to it.
pub struct SelectableRichLayoutState {
    handle: TextSelectionHandle,
    projected_copy: RefCell<String>,
    full_clean_text: RefCell<String>,
    metrics: Cell<SelectionMetrics>,
    local: Cell<Option<LocalSelection>>,
    link_state: LinkState,
}

#[derive(Clone, Copy)]
struct LocalSelection {
    start: usize,
    end: usize,
}

// Scoped to a single rendered table slice. Cached frames replay the listener
// with the same hitbox IDs; a new render builds a fresh list, not a global map.
#[derive(Clone, Default)]
pub(super) struct TableClicks(Rc<RefCell<Vec<AlignedTarget>>>);

struct AlignedTarget {
    hitbox: HitboxId,
    layout: ClickLayout,
    text: SharedString,
    state: Rc<SelectableRichLayoutState>,
}

enum ClickLayout {
    Text(TextLayout, TextAlign),
    Grid(Rc<CodeGrid>, Bounds<Pixels>),
}

impl TableClicks {
    fn register(&self, target: AlignedTarget, window: &mut Window) {
        let mut targets = self.0.borrow_mut();
        targets.push(target);
        if targets.len() != 1 {
            return;
        }
        #[cfg(feature = "timeline-bench")]
        crate::ui::chat_view::bench::CLICK_LISTENERS.update(|n| n + 1);
        let targets = self.0.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if !phase.bubble()
                || event.button != MouseButton::Left
                || event.click_count < 2
                || gpui_base::GlobalState::is_text_selection_suppressed(cx)
            {
                return;
            }
            let targets = targets.borrow();
            let Some(target) = targets.iter().rev().find(|t| t.hitbox.is_hovered(window)) else {
                return;
            };
            if !TextSelection::is_selectable_at(event.position, window, cx) {
                return;
            }
            gpui_base::GlobalState::suppress_text_selection(cx);
            let lines = match &target.layout {
                ClickLayout::Text(layout, align) => layout_lines(layout, *align),
                ClickLayout::Grid(grid, bounds) => grid.visual_lines(*bounds),
            };
            if let Some(range) =
                click_range(&target.text, &lines, event.position, event.click_count)
                && let Some(slice) = target.text.get(range.clone())
                && !slice.is_empty()
            {
                target.state.local.set(Some(LocalSelection {
                    start: range.start,
                    end: range.end,
                }));
                *target.state.projected_copy.borrow_mut() = clean_copy_text(slice);
                target.state.handle.set_local_selection(true, cx);
                window.refresh();
            }
        });
    }
}

// A wrap boundary is both the previous row's end and the next row's start.
// Keep its byte index and both visual positions instead of asking TextLayout
// for a single, ambiguous position_for_index at that boundary.
struct VisualLine {
    layout: Arc<gpui::LineLayout>,
    base: usize,
    bytes: Range<usize>,
    start_x: Pixels,
    bounds: Bounds<Pixels>,
}

type VisualLines = smallvec::SmallVec<[VisualLine; 1]>;

fn layout_lines(layout: &TextLayout, align: TextAlign) -> VisualLines {
    #[cfg(feature = "timeline-bench")]
    crate::ui::chat_view::bench::LINE_MAPS.update(|n| n + 1);
    visual_lines(
        &layout.line_layouts(),
        layout.bounds(),
        layout.line_height(),
        align,
    )
}

fn visual_lines(
    layouts: &[Arc<gpui::WrappedLineLayout>],
    bounds: Bounds<Pixels>,
    height: Pixels,
    align: TextAlign,
) -> VisualLines {
    let mut lines = VisualLines::new();
    let mut base = 0;
    let mut top = bounds.top();
    for wrapped in layouts {
        let layout = &wrapped.unwrapped_layout;
        let mut start = 0;
        let mut start_x = px(0.);
        let ends = wrapped
            .wrap_boundaries
            .iter()
            .map(|boundary| {
                let glyph = &layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix];
                (glyph.index, glyph.position.x)
            })
            .chain([(layout.len, layout.width)]);
        for (end, end_x) in ends {
            let width = (end_x - start_x).max(px(0.));
            let left = match align {
                TextAlign::Left => bounds.left(),
                TextAlign::Center => bounds.center().x - width * 0.5,
                TextAlign::Right => bounds.right() - width,
            };
            lines.push(VisualLine {
                layout: layout.clone(),
                base,
                bytes: base + start..base + end,
                start_x,
                bounds: Bounds::new(Point::new(left, top), Size::new(width, height)),
            });
            top += height;
            start = end;
            start_x = end_x;
        }
        base += layout.len + 1; // Only hard breaks consume a newline byte.
    }
    lines
}

impl VisualLine {
    fn x(&self, index: usize) -> Pixels {
        if index <= self.bytes.start {
            return self.bounds.left();
        }
        if index >= self.bytes.end {
            return self.bounds.right();
        }
        self.bounds.left() + (self.layout.x_for_index(index - self.base) - self.start_x)
    }

    fn glyph(&self, x: Pixels) -> Option<usize> {
        if x < self.bounds.left() || x >= self.bounds.right() {
            return None;
        }
        let index = self.base
            + self
                .layout
                .index_for_x(self.start_x + (x - self.bounds.left()))?;
        self.bytes.contains(&index).then_some(index)
    }

    fn caret(&self, x: Pixels) -> usize {
        if x <= self.bounds.left() {
            return self.bytes.start;
        }
        let Some(index) = self.glyph(x) else {
            return self.bytes.end;
        };
        // Snap at the midpoint of the shaped glyph, not the UTF-8 byte or
        // scalar. Several scalars (e.g. an emoji sequence) can share a glyph.
        let next = self
            .layout
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .find(|g| g.index > index - self.base)
            .map_or(self.bytes.end, |g| {
                (self.base + g.index).min(self.bytes.end)
            });
        if x < (self.x(index) + self.x(next)) * 0.5 {
            index
        } else {
            next
        }
    }
}

fn line_at(lines: &[VisualLine], y: Pixels) -> Option<&VisualLine> {
    let line = lines.get(lines.partition_point(|line| line.bounds.bottom() <= y))?;
    (y >= line.bounds.top()).then_some(line)
}

fn caret_at(lines: &[VisualLine], p: Point<Pixels>) -> usize {
    if let Some(line) = line_at(lines, p.y) {
        return line.caret(p.x);
    }
    lines
        .last()
        .filter(|line| p.y >= line.bounds.bottom())
        .map_or(0, |line| line.bytes.end)
}

fn selection_range(
    lines: &[VisualLine],
    text_len: usize,
    coverage: TextSelectionCoverage,
    anchor: Point<Pixels>,
    cursor: Point<Pixels>,
    owns_anchor: bool,
) -> Option<Range<usize>> {
    let endpoint = || caret_at(lines, if owns_anchor { anchor } else { cursor });
    let range = match coverage {
        TextSelectionCoverage::Full => 0..text_len,
        TextSelectionCoverage::FromStart => 0..endpoint(),
        TextSelectionCoverage::ToEnd => endpoint()..text_len,
        TextSelectionCoverage::Bounded => {
            let a = caret_at(lines, anchor);
            let b = caret_at(lines, cursor);
            a.min(b)..a.max(b)
        }
    };
    (!range.is_empty()).then_some(range)
}

fn click_range(
    text: &str,
    lines: &[VisualLine],
    pos: Point<Pixels>,
    clicks: usize,
) -> Option<Range<usize>> {
    let line = line_at(lines, pos.y)?;
    if clicks >= 3 {
        return Some(line.base..line.base + line.layout.len);
    }
    let index = line.glyph(pos.x)?;
    let logical = text.get(line.base..line.base + line.layout.len)?;
    logical
        .split_word_bound_indices()
        .find_map(|(start, word)| {
            let start = start + line.base;
            let range = start..start + word.len();
            range.contains(&index).then_some(range)
        })
}

fn selection_quads(lines: &[VisualLine], range: Range<usize>) -> Vec<Bounds<Pixels>> {
    lines
        .iter()
        .filter_map(|line| {
            let start = line.bytes.start.max(range.start);
            let end = line.bytes.end.min(range.end);
            if start >= end {
                return None;
            }
            let left = line.x(start);
            let right = line.x(end);
            (right > left).then(|| {
                Bounds::from_corners(
                    Point::new(left, line.bounds.top()),
                    Point::new(right, line.bounds.bottom()),
                )
            })
        })
        .collect()
}

fn link_at_position(
    lines: &[VisualLine],
    links: &[(Range<usize>, String)],
    position: Point<Pixels>,
) -> Option<String> {
    let idx = line_at(lines, position.y)?.glyph(position.x)?;
    links
        .iter()
        .find(|(range, _)| range.contains(&idx))
        .map(|(_, url)| url.clone())
}

fn is_small_click_delta(a: Point<Pixels>, b: Point<Pixels>) -> bool {
    let dx = (a.x - b.x).abs();
    let dy = (a.y - b.y).abs();
    dx <= px(4.) && dy <= px(4.)
}

pub struct RichPrepaint {
    hitbox: Hitbox,
    lines: VisualLines,
    hovered_link: Option<(String, bool)>,
    quads: Vec<Bounds<Pixels>>,
}

impl Element for SelectableRichText {
    type RequestLayoutState = Rc<SelectableRichLayoutState>;
    type PrepaintState = RichPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut build = |retained: Option<OwnedRichSelection>, window: &mut Window| {
            let mut retained = retained.unwrap_or_else(|| {
                let clean = clean_copy_text(&self.text);
                let handle = TextSelectionHandle::new(clean.clone(), cx);
                let refresh = handle.refresh_window_on_change(window, cx);
                let state = Rc::new(SelectableRichLayoutState {
                    handle,
                    projected_copy: RefCell::default(),
                    full_clean_text: RefCell::new(clean),
                    metrics: Cell::default(),
                    local: Cell::default(),
                    link_state: LinkState::default(),
                });
                let weak = Rc::downgrade(&state);
                state.handle.copy_with(
                    move |cx| {
                        let Some(state) = weak.upgrade() else {
                            return String::new();
                        };
                        if let Some(snapshot) = state.handle.snapshot(cx)
                            && snapshot.coverage() == TextSelectionCoverage::Full
                        {
                            return state.full_clean_text.borrow().clone();
                        }
                        state.projected_copy.borrow().clone()
                    },
                    cx,
                );
                OwnedRichSelection {
                    last_text: self.text.clone(),
                    state,
                    _refresh: refresh,
                }
            });
            if retained.last_text != self.text {
                if retained.state.handle.has_local_selection(cx)
                    && !self.text.starts_with(retained.last_text.as_ref())
                {
                    retained.state.handle.set_local_selection(false, cx);
                    retained.state.local.set(None);
                }
                retained.last_text = self.text.clone();
                let clean = clean_copy_text(&self.text);
                *retained.state.full_clean_text.borrow_mut() = clean.clone();
                retained.state.handle.set_fallback_copy_text(clean, cx);
            }
            (retained.state.clone(), retained)
        };
        let state = if let Some(selection) = &self.timeline {
            let mut runs = selection.0.borrow_mut();
            let (state, retained) = build(runs.runs.remove(&self.document_order), window);
            runs.runs.insert(self.document_order, retained);
            state
        } else {
            window.with_element_state(global_id.expect("stable text id"), build)
        };
        if let Some(highlights) = self.code_highlights.take() {
            let grid = CodeGrid::layout(
                global_id.expect("stable code id"),
                &self.text,
                highlights,
                window,
            );
            let size = grid.size;
            self.grid = Some(grid);
            return (
                window.request_keyed_measured_layout(
                    Default::default(),
                    size,
                    move |_, _, _, _| size,
                ),
                state,
            );
        }
        let (layout_id, ()) = self
            .styled_text
            .request_layout(global_id, inspector_id, window, cx);
        (layout_id, state)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if self.grid.is_none() {
            self.styled_text
                .prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        }
        let layout = self.styled_text.layout();
        let align = window.text_style().text_align;
        // The table cell's overflow mask includes its padding and is clipped by
        // the horizontal viewport. Do not cover images between text segments.
        let mut surface = bounds;
        if let Some((cell, _)) = &self.cell {
            let mask = window.content_mask().bounds;
            surface = match cell {
                CellSurface::Whole => mask,
                CellSurface::TextSegment => Bounds::new(
                    Point::new(mask.left(), bounds.top()),
                    Size::new(mask.size.width, bounds.size.height),
                ),
            };
        }
        let hitbox = window.insert_hitbox(surface, HitboxBehavior::Normal);
        // Keep the origin relative to the text, not the clipped part of the cell.
        SelectionRun {
            handle: state.handle.clone(),
            hitbox: hitbox.clone(),
            bounds,
            scroll: Point::default(),
            order: self.document_order,
            visible: true,
        }
        .register(window, cx);
        let select_all = self.timeline.as_ref().is_some_and(|selection| {
            let mut state = selection.0.borrow_mut();
            state.painted.insert(self.document_order);
            state
                .all
                .as_ref()
                .is_some_and(|h| h.has_local_selection(cx))
        });
        let snapshot = state.handle.snapshot(cx);
        let local = state
            .handle
            .has_local_selection(cx)
            .then(|| state.local.get())
            .flatten();
        let height = self
            .grid
            .as_ref()
            .map_or_else(|| layout.line_height(), |grid| grid.height);
        // Selection needs geometry immediately. Pointer-only interactions use
        // the same shaped layout lazily, not a visual row array on every draw.
        let mut lines = if snapshot.is_some() || select_all || local.is_some() {
            self.grid.as_ref().map_or_else(
                || layout_lines(layout, align),
                |grid| grid.visual_lines(bounds),
            )
        } else {
            VisualLines::new()
        };
        // GPUI collects tooltips during prepaint, before it updates the hit
        // test for this frame. Check the last painted ID and the new bounds.
        let mut hovered_link = None;
        if !self.links.is_empty()
            && let Some(previous) = state.link_state.last_hitbox.get()
            && previous.is_hovered(window)
            && bounds.contains(&window.mouse_position())
            && hitbox
                .content_mask
                .bounds
                .contains(&window.mouse_position())
        {
            if lines.is_empty() {
                lines = layout_lines(layout, align);
            }
            let mouse_position = window.mouse_position();
            if let Some(url) = link_at_position(&lines, &self.links, mouse_position)
                && let Some(target) = crate::ui::markdown_view::resolve_markdown_link_with_base(
                    &self.workspace_root,
                    self.link_base_dir.as_deref(),
                    &url,
                )
            {
                let clickable = target.open_url.is_some() || target.can_preview_markdown;
                hovered_link = Some((url, clickable));
                let view = cx.new(|_| gpui_component::tooltip::Tooltip::new(target.copy_text));
                let current = hitbox.id;
                window.set_tooltip(AnyTooltip {
                    view: view.into(),
                    mouse_position,
                    check_visible_and_update: Rc::new(move |_, window, _| {
                        previous.is_hovered(window) || current.is_hovered(window)
                    }),
                });
            }
        }
        #[cfg(feature = "timeline-bench")]
        if self.cell.is_some() {
            crate::ui::chat_view::bench::TABLE_CELLS.with_borrow_mut(|cells| {
                if let Some(cells) = cells {
                    cells.push(crate::ui::chat_view::bench::TableCellSample {
                        surface,
                        layout: layout.clone(),
                        align,
                        text: self.text.clone(),
                    });
                }
            });
        }
        // GPUI Base uses these runs for native multi-click gestures. Its hit
        // testing assumes left alignment; other alignments are handled below.
        if align == TextAlign::Left && self.grid.is_none() {
            state.handle.update_runs(
                &[
                    TextSelectionRun::new(self.text.clone(), layout.clone(), bounds)
                        .with_document_order(self.document_order),
                ],
                cx,
            );
        }
        let range = if select_all {
            Some(0..self.text.len())
        } else if let Some(local) = local {
            Some(local.start..local.end)
        } else if let Some(snapshot) = snapshot
            && let Some(points) = snapshot.window_points()
            && (self.grid.is_some() || layout.len() == self.text.len())
        {
            selection_range(
                &lines,
                self.text.len(),
                snapshot.coverage(),
                points.anchor(),
                points.cursor(),
                snapshot.anchor().entity_id() == Some(state.handle.entity_id()),
            )
        } else {
            None
        };
        let selected = range
            .as_ref()
            .and_then(|r| self.text.get(r.clone()))
            .unwrap_or_default();
        let quads = range.map_or_else(Vec::new, |r| selection_quads(&lines, r));
        state.metrics.set(SelectionMetrics {
            has_non_whitespace: !selected.trim().is_empty(),
            first_line_top: quads.first().map(|q| q.top()),
            last_line_bottom: quads.last().map(|q| q.bottom()),
            last_line_right: quads.last().map_or(px(0.), |q| q.right()),
            line_height: height,
        });
        if !select_all && !snapshot.is_some_and(|s| s.coverage() == TextSelectionCoverage::Full) {
            *state.projected_copy.borrow_mut() = clean_copy_text(selected);
        }
        RichPrepaint {
            hitbox,
            lines,
            hovered_link,
            quads,
        }
    }

    fn paint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled_text.layout();
        let color = self.selection_color.unwrap_or_else(|| cx.theme().selection);
        let hitbox = &prepaint.hitbox;
        if let Some(grid) = &self.grid {
            Self::paint_selection(&prepaint.quads, color, window);
            grid.paint(bounds, window, cx);
            TableClicks::default().register(
                AlignedTarget {
                    hitbox: hitbox.id,
                    layout: ClickLayout::Grid(grid.clone(), bounds),
                    text: self.text.clone(),
                    state: state.clone(),
                },
                window,
            );
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
            return;
        }
        // Keep inline code backgrounds beneath the selection and glyphs above it.
        layout
            .paint_background(window, cx)
            .expect("text layout has been prepainted");
        Self::paint_selection(&prepaint.quads, color, window);
        layout
            .paint_foreground(window, cx)
            .expect("text layout has been prepainted");

        let align = window.text_style().text_align;
        if align != TextAlign::Left && self.text.len() == layout.len() {
            let target = AlignedTarget {
                hitbox: hitbox.id,
                layout: ClickLayout::Text(layout.clone(), align),
                text: self.text.clone(),
                state: state.clone(),
            };
            if let Some((_, clicks)) = &self.cell {
                clicks.register(target, window);
            } else {
                TableClicks::default().register(target, window);
            }
        }
        if self.links.is_empty() {
            state.link_state.last_hitbox.set(None);
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
            return;
        }
        state.link_state.last_hitbox.set(Some(hitbox.id));
        // Share the link metadata and build the row map at most once, on
        // the first hover/click. A selected run already has the map.
        let layout = layout.clone();
        let lines = std::mem::take(&mut prepaint.lines);
        let lines = std::cell::LazyCell::new(move || {
            if lines.is_empty() {
                layout_lines(&layout, align)
            } else {
                lines
            }
        });
        let links = std::mem::take(&mut self.links);
        let link_at = Rc::new(move |position| link_at_position(&lines, &links, position));
        let (hovered_url, can_open) = if !hitbox.is_hovered(window) {
            (None, false)
        } else if let Some((url, can_open)) = prepaint.hovered_link.take() {
            (Some(url), can_open)
        } else {
            let url = link_at(window.mouse_position());
            let can_open = url.as_deref().is_some_and(|url| {
                crate::ui::markdown_view::resolve_markdown_link_with_base(
                    &self.workspace_root,
                    self.link_base_dir.as_deref(),
                    url,
                )
                .is_some_and(|target| target.open_url.is_some() || target.can_preview_markdown)
            });
            (url, can_open)
        };
        window.set_cursor_style(
            if can_open {
                CursorStyle::PointingHand
            } else {
                CursorStyle::IBeam
            },
            hitbox,
        );

        let hover_hitbox = hitbox.clone();
        let hover_link = link_at.clone();
        let mut last_hover = hovered_url;
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
            if phase.bubble() {
                let next = hover_hitbox
                    .is_hovered(window)
                    .then(|| hover_link(event.position))
                    .flatten();
                if last_hover != next {
                    last_hover = next;
                    window.refresh();
                }
            }
        });
        let down_hitbox = hitbox.clone();
        let down_link = link_at.clone();
        let down_state = state.clone();
        let down_workspace_root = self.workspace_root.clone();
        let down_link_base_dir = self.link_base_dir.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, _| {
            if event.button == MouseButton::Right {
                if phase == DispatchPhase::Capture {
                    clear_pending_context_link();
                } else if phase == DispatchPhase::Bubble
                    && down_hitbox.is_hovered(window)
                    && let Some(raw) = down_link(event.position)
                    && let Some(target) =
                        crate::ui::markdown_view::resolve_markdown_link_for_menu_with_base(
                            &down_workspace_root,
                            down_link_base_dir.as_deref(),
                            &raw,
                        )
                {
                    set_pending_context_link(target);
                }
                return;
            }
            if !phase.bubble() || event.button != MouseButton::Left || event.click_count != 1 {
                return;
            }
            if down_hitbox.is_hovered(window) {
                let target = down_link(event.position);
                *down_state.link_state.pressed.borrow_mut() =
                    target.map(|url| (event.position, url));
            } else {
                *down_state.link_state.pressed.borrow_mut() = None;
            }
        });

        let up_hitbox = hitbox.clone();
        let up_link = link_at;
        let up_state = state.clone();
        let workspace_root = self.workspace_root.clone();
        let up_link_base_dir = self.link_base_dir.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if !phase.bubble() || event.button != MouseButton::Left {
                return;
            }
            let Some((press_pos, press_url)) = up_state.link_state.pressed.borrow_mut().take()
            else {
                return;
            };
            if !is_small_click_delta(press_pos, event.position)
                || !up_hitbox.is_hovered(window)
                || !TextSelection::selected_text(window, cx).is_empty()
            {
                return;
            }
            if up_link(event.position).as_deref() == Some(press_url.as_str())
                && let Some(target) = crate::ui::markdown_view::resolve_markdown_link_with_base(
                    &workspace_root,
                    up_link_base_dir.as_deref(),
                    &press_url,
                )
            {
                if target.can_preview_markdown
                    && crate::ui::markdown_view::MarkdownLinkHandlers::dispatch(
                        target.copy_text.clone(),
                        target.fallback_preview_path.clone(),
                        window,
                        cx,
                    )
                {
                    return;
                }
                if let Some(open_url) = target.open_url {
                    cx.open_url(&open_url);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn clean_copy_text_strips_inline_code_thin_spaces() {
        assert_eq!(clean_copy_text("plain text"), "plain text");
        assert_eq!(
            clean_copy_text("run \u{2009}cargo test\u{2009} now"),
            "run cargo test now"
        );
    }

    #[test]
    fn frame_document_order_increments_and_resets() {
        begin_render_frame();
        assert_eq!(next_document_order(), 1);
        assert_eq!(next_document_order(), 2);
        assert_eq!(next_document_order(), 3);
        begin_render_frame();
        assert_eq!(next_document_order(), 1);
    }

    fn wrapped(text: &str, wrap: usize) -> Arc<gpui::WrappedLineLayout> {
        let glyphs = text
            .char_indices()
            .enumerate()
            .map(|(i, (index, _))| gpui::ShapedGlyph {
                id: gpui::GlyphId(0),
                position: point(px(i as f32 * 10.), px(0.)),
                index,
                is_emoji: false,
            })
            .collect();
        let mut line = gpui::WrappedLineLayout {
            unwrapped_layout: Arc::new(gpui::LineLayout {
                len: text.len(),
                width: px(text.chars().count() as f32 * 10.),
                runs: vec![gpui::ShapedRun {
                    font_id: gpui::FontId(0),
                    glyphs,
                }],
                ..Default::default()
            }),
            wrap_width: Some(px(wrap as f32 * 10.)),
            ..Default::default()
        };
        for glyph_ix in (wrap..text.chars().count()).step_by(wrap) {
            line.wrap_boundaries.push(gpui::WrapBoundary {
                run_ix: 0,
                glyph_ix,
            });
        }
        Arc::new(line)
    }

    #[test]
    fn code_grid_keeps_borders_and_selection_on_display_columns() {
        let cell = px(8.25);
        for row in [
            "┌────────────┐",
            "│宿舍（8床） │",
            "│公共厕所    │",
            "│A\t餐厅     │",
            "│e\u{301} 👨‍💻        │",
            "│↑ 向上探索  │",
        ] {
            let source = wrapped(row, 100);
            let snapped = code_grid::snap_line(row, &source.unwrapped_layout, cell);
            assert_eq!(snapped.width, cell * 14., "{row}");
            assert_eq!(snapped.x_for_index(row.len() - 3), cell * 13., "{row}");
            assert_eq!(
                source.unwrapped_layout.width,
                px(row.chars().count() as f32 * 10.)
            );
            let lines = visual_lines(
                &[Arc::new(gpui::WrappedLineLayout {
                    unwrapped_layout: snapped,
                    ..Default::default()
                })],
                Bounds::default(),
                px(20.),
                TextAlign::Left,
            );
            let range = click_range(row, &lines, point(cell * 13.5, px(10.)), 2).unwrap();
            assert_eq!(&row[range], &row[row.len() - 3..]);
        }
    }

    #[test]
    fn wrap_boundary_has_two_carets_and_drag_includes_first_glyph() {
        let bounds = Bounds::new(point(px(100.), px(20.)), size(px(50.), px(40.)));
        for (align, x) in [
            (TextAlign::Left, 100.),
            (TextAlign::Center, 115.),
            (TextAlign::Right, 130.),
        ] {
            let lines = visual_lines(&[wrapped("ABCDEfg", 5)], bounds, px(20.), align);
            let start = point(px(x), px(40.));
            let end = point(px(x + 20.), px(50.));
            for (a, b) in [(start, end), (end, start)] {
                assert_eq!(
                    selection_range(&lines, 7, TextSelectionCoverage::Bounded, a, b, true),
                    Some(5..7)
                );
            }
            assert_eq!(
                selection_quads(&lines, 5..7),
                vec![Bounds::new(start, size(px(20.), px(20.)))]
            );
            assert_eq!(selection_quads(&lines, 0..5), vec![lines[0].bounds]);
            assert_eq!(
                selection_quads(&lines, 3..6),
                vec![
                    Bounds::new(point(px(130.), px(20.)), size(px(20.), px(20.))),
                    Bounds::new(start, size(px(10.), px(20.)))
                ]
            );
        }
    }

    #[test]
    fn multi_click_and_links_share_aligned_glyphs_and_ignore_padding() {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(50.), px(60.)));
        let text = "前\nABCD 你文";
        let lines = visual_lines(
            &[wrapped("前", 5), wrapped("ABCD 你文", 5)],
            bounds,
            px(20.),
            TextAlign::Right,
        );
        let glyph = point(px(32.), px(50.));
        let blank = point(px(25.), px(50.));
        let links = [(9..12, "link".to_string())];
        assert_eq!(
            link_at_position(&lines, &links, glyph).as_deref(),
            Some("link")
        );
        assert_eq!(link_at_position(&lines, &links, blank), None);
        assert_eq!(click_range(text, &lines, blank, 2), None);
        assert_eq!(&text[click_range(text, &lines, glyph, 2).unwrap()], "你");
        assert_eq!(
            &text[click_range(text, &lines, glyph, 3).unwrap()],
            "ABCD 你文"
        );
        assert_eq!(selection_quads(&lines, 0..text.len()).len(), 3);
        let lines = visual_lines(&[wrapped("ABCDEfg", 5)], bounds, px(20.), TextAlign::Center);
        assert_eq!(
            click_range("ABCDEfg", &lines, point(px(30.), px(30.)), 2),
            Some(0..7)
        );
    }

    #[test]
    fn cross_screen_endpoints_use_document_order_not_the_other_endpoints_y() {
        let bounds = Bounds::new(point(px(100.), px(200.)), size(px(100.), px(20.)));
        let lines = visual_lines(&[wrapped("abcde", 5)], bounds, px(20.), TextAlign::Right);
        let hidden = point(px(100.), px(66000.));
        let cursor = point(px(170.), px(204.));
        assert_eq!(
            selection_range(
                &lines,
                5,
                TextSelectionCoverage::ToEnd,
                hidden,
                cursor,
                false
            ),
            Some(2..5)
        );
        assert_eq!(
            selection_range(
                &lines,
                5,
                TextSelectionCoverage::FromStart,
                cursor,
                hidden,
                true
            ),
            Some(0..2)
        );
        assert_eq!(
            selection_range(
                &lines,
                5,
                TextSelectionCoverage::Full,
                hidden,
                cursor,
                false
            ),
            Some(0..5)
        );
    }

    #[test]
    fn small_click_delta_distinguishes_click_from_drag() {
        assert!(is_small_click_delta(
            point(px(10.), px(10.)),
            point(px(12.), px(13.))
        ));
        assert!(!is_small_click_delta(
            point(px(10.), px(10.)),
            point(px(20.), px(10.))
        ));
    }

    #[test]
    fn pending_context_link_is_consumed_once_and_can_be_cleared() {
        use crate::ui::markdown_view::MarkdownLinkKind;

        clear_pending_context_link();
        assert!(take_pending_context_link().is_none());

        let target = MarkdownLinkTarget {
            kind: MarkdownLinkKind::File,
            copy_text: "/tmp/Tuka.dmg".into(),
            open_url: None,
            reveal_path: None,
            can_preview_markdown: false,
            fallback_preview_path: None,
        };
        set_pending_context_link(target.clone());
        assert_eq!(take_pending_context_link(), Some(target.clone()));
        assert!(take_pending_context_link().is_none());

        set_pending_context_link(target);
        clear_pending_context_link();
        assert!(take_pending_context_link().is_none());
    }

    #[test]
    fn hidden_endpoint_geometry_preserves_side_order_and_resolve_invariance() {
        let viewport = Bounds::new(point(px(260.), px(52.)), size(px(900.), px(768.)));
        let scroll_a = ListOffset {
            item_ix: 120,
            offset_in_item: px(12.5),
        };
        let scroll_b = ListOffset {
            item_ix: 118,
            offset_in_item: px(3.25),
        };
        let tag_a = hidden_scroll_tag(scroll_a);
        let tag_b = hidden_scroll_tag(scroll_b);
        assert_ne!(tag_a, tag_b);
        assert_eq!(tag_a, hidden_scroll_tag(scroll_a));

        // Off-screen bottom anchor resolves far below the viewport, and resolve() stays
        // bit-exact constant across scroll ticks while (bounds, scroll_offset) advances.
        let (below_a_bounds, below_a_off) =
            hidden_endpoint_geometry(viewport, HiddenPlacement::Below, 0, tag_a);
        let (below_b_bounds, below_b_off) =
            hidden_endpoint_geometry(viewport, HiddenPlacement::Below, 0, tag_b);
        assert!(below_a_bounds.top() > viewport.bottom() + px(10_000.));
        assert_ne!((below_a_bounds, below_a_off), (below_b_bounds, below_b_off));
        assert_eq!(
            below_a_bounds.origin + below_a_off,
            below_b_bounds.origin + below_b_off
        );

        // Multiple off-screen runs preserve strictly monotonic Y order on both sides.
        let (below_next_bounds, below_next_off) =
            hidden_endpoint_geometry(viewport, HiddenPlacement::Below, 1, tag_a);
        assert!(
            (below_a_bounds.origin + below_a_off).y < (below_next_bounds.origin + below_next_off).y
        );

        let (above_first_bounds, above_first_off) =
            hidden_endpoint_geometry(viewport, HiddenPlacement::Above, 2, tag_a);
        let (above_second_bounds, above_second_off) =
            hidden_endpoint_geometry(viewport, HiddenPlacement::Above, 1, tag_a);
        assert!(above_first_bounds.bottom() < viewport.top() - px(10_000.));
        assert!(above_second_bounds.bottom() < viewport.top() - px(10_000.));
        assert!(
            (above_first_bounds.origin + above_first_off).y
                < (above_second_bounds.origin + above_second_off).y
        );
    }

    #[test]
    fn surface_selection_uses_deterministic_high_orders_and_restores_frame_counter() {
        begin_render_frame();
        assert_eq!(next_document_order(), 1);
        let selection = TimelineSelection::default();
        let (a, b) = with_surface_selection(&selection, || {
            (next_document_order(), next_document_order())
        });
        let (a2, b2) = with_surface_selection(&selection, || {
            (next_document_order(), next_document_order())
        });
        assert_eq!((a, b), (a2, b2));
        assert!(a > SURFACE_SELECTION_ORDER_BASE);
        assert_eq!(b, a + 1);
        assert_eq!(next_document_order(), 2);
    }
}
