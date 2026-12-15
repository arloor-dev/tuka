use crate::ui::markdown_view::MarkdownLinkTarget;
use gpui::{
    AnyTooltip, App, AppContext as _, BorderStyle, Bounds, Corners, CursorStyle, DispatchPhase,
    Edges, Element, ElementId, GlobalElementId, HighlightStyle, Hitbox, HitboxBehavior, Hsla,
    InspectorElementId, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PaintQuad, Pixels, Point, SharedString, StyledText, Subscription, TextLayout, Window, px,
    transparent_black,
};
use gpui_base::{
    TextSelection, TextSelectionCoverage, TextSelectionHandle, TextSelectionRegistration,
    TextSelectionRun,
};
use gpui_component::ActiveTheme as _;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

type PressedLink = Rc<RefCell<Option<(Point<Pixels>, String)>>>;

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
}
thread_local! {
    static CURRENT:RefCell<Option<TimelineSelection>>=const{RefCell::new(None)};
}

fn register_hidden(handle: &TextSelectionHandle, order: u64, window: &mut Window, cx: &mut App) {
    let bounds = Bounds::default();
    let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
    // A cached list can replay without running finish(). Keep off-screen
    // endpoints and gap text registered for the lifetime of that frame.
    handle.register(
        TextSelectionRegistration::new(hitbox, bounds)
            .with_document_order(order)
            .with_rendered_element(handle, window, cx),
        window,
        cx,
    );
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
            let Some(snapshot) = run.handle.snapshot(cx) else {
                continue;
            };
            if snapshot.is_selecting() {
                return None;
            }
            let metrics = run.metrics.get();
            if metrics.has_non_whitespace
                || (snapshot.coverage() == TextSelectionCoverage::Full
                    && !run.full_clean_text.borrow().trim().is_empty())
            {
                has_non_whitespace = true;
            }
            let id = Some(run.handle.entity_id());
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
                None => (cursor_pt.y - line_height * 0.5, cursor_pt.y + line_height * 0.5),
            }
        } else {
            match metrics.last_line_bottom {
                Some(bottom) => (bottom - line_height, bottom),
                None => (cursor_pt.y - line_height * 0.5, cursor_pt.y + line_height * 0.5),
            }
        };
        Some(QuoteAnchor {
            x: cursor_pt.x,
            line_top,
            line_bottom,
            prefer_above,
        })
    }

    pub fn can_quote(&self, cx: &App) -> bool {
        self.0
            .borrow()
            .all
            .as_ref()
            .is_some_and(|h| h.has_local_selection(cx))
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
        window: &mut Window,
        cx: &mut App,
        text: &Rc<dyn Fn(Range<usize>, &App) -> String>,
    ) {
        let mut state = self.0.borrow_mut();
        let SelectionState {
            runs,
            painted,
            gaps,
            all,
        } = &mut *state;
        if let Some(handle) = all.as_ref() {
            if handle.has_local_selection(cx) {
                register_hidden(handle, 0, window, cx);
            } else {
                *all = None;
            }
        }
        let mut previous = None;
        let mut count = 0;
        let endpoint_rows = runs
            .iter()
            .filter_map(|(order, run)| {
                run.handle
                    .snapshot(cx)
                    .filter(|s| s.coverage() != TextSelectionCoverage::Full)
                    .map(|_| order >> 32)
            })
            .collect::<Vec<_>>();
        runs.retain(|&order, run| {
            if !painted.contains(&order) {
                if run.handle.snapshot(cx).is_none_or(|s| {
                    s.coverage() == TextSelectionCoverage::Full
                        && !endpoint_rows.contains(&(order >> 32))
                }) {
                    return false;
                }
                register_hidden(&run.handle, order, window, cx);
            }
            if run.handle.snapshot(cx).is_some() {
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
                    register_hidden(&gaps[count].1, ((prev + 2) as u64) << 32, window, cx);
                    count += 1;
                }
                previous = Some(index);
            }
            true
        });
        painted.clear();
        gaps.truncate(count);
    }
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
    links: Vec<(Range<usize>, String)>,
    workspace_root: String,
    document_order: u64,
    timeline: Option<TimelineSelection>,
    selection_color: Option<Hsla>,
}

impl SelectableRichText {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        Self {
            id: id.into(),
            styled_text: StyledText::new(text.clone()),
            text,
            links: Vec::new(),
            workspace_root: String::new(),
            document_order: next_document_order(),
            timeline: CURRENT.with_borrow(Clone::clone),
            selection_color: None,
        }
    }

    pub fn with_highlights(
        mut self,
        highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    ) -> Self {
        self.styled_text = self.styled_text.with_highlights(highlights);
        self
    }

    pub fn with_links(
        mut self,
        links: Vec<(Range<usize>, String)>,
        workspace_root: String,
    ) -> Self {
        self.links = links;
        self.workspace_root = workspace_root;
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

    fn paint_selection(layout: &TextLayout, range: Range<usize>, color: Hsla, window: &mut Window) {
        if range.is_empty() {
            return;
        }
        let (Some(start), Some(end)) = (
            layout.position_for_index(range.start),
            layout.position_for_index(range.end),
        ) else {
            return;
        };
        for bounds in selection_quad_bounds(start, end, layout.bounds(), layout.line_height()) {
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
    handle: Rc<TextSelectionHandle>,
    last_text: SharedString,
    projected_copy: Rc<RefCell<String>>,
    full_clean_text: Rc<RefCell<String>>,
    metrics: Rc<Cell<SelectionMetrics>>,
    pressed_link: PressedLink,
    _refresh: Subscription,
}

pub struct SelectableRichLayoutState {
    handle: TextSelectionHandle,
    projected_copy: Rc<RefCell<String>>,
    metrics: Rc<Cell<SelectionMetrics>>,
    pressed_link: PressedLink,
}

fn compute_selection_metrics(
    text: &str,
    layout: &TextLayout,
    ranges: &[Option<Range<usize>>],
) -> SelectionMetrics {
    let line_height = layout.line_height();
    let mut metrics = SelectionMetrics {
        line_height,
        ..Default::default()
    };
    for range in ranges.iter().flatten() {
        if range.is_empty() {
            continue;
        }
        if let Some(slice) = text.get(range.clone())
            && !clean_copy_text(slice).trim().is_empty()
        {
            metrics.has_non_whitespace = true;
        }
        let (Some(start), Some(end)) = (
            layout.position_for_index(range.start),
            layout.position_for_index(range.end),
        ) else {
            continue;
        };
        for quad in selection_quad_bounds(start, end, layout.bounds(), line_height) {
            if quad.size.width <= px(0.) || quad.size.height <= px(0.) {
                continue;
            }
            metrics.first_line_top = Some(match metrics.first_line_top {
                Some(prev) => prev.min(quad.top()),
                None => quad.top(),
            });
            metrics.last_line_bottom = Some(match metrics.last_line_bottom {
                Some(prev) => prev.max(quad.bottom()),
                None => quad.bottom(),
            });
        }
    }
    metrics
}

fn selection_quad_bounds(
    start: Point<Pixels>,
    end: Point<Pixels>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
) -> Vec<Bounds<Pixels>> {
    if start.y == end.y {
        return vec![Bounds::from_corners(
            start,
            Point::new(end.x, end.y + line_height),
        )];
    }

    let mut quads = vec![Bounds::from_corners(
        start,
        Point::new(bounds.right(), start.y + line_height),
    )];
    if end.y > start.y + line_height {
        quads.push(Bounds::from_corners(
            Point::new(bounds.left(), start.y + line_height),
            Point::new(bounds.right(), end.y),
        ));
    }
    quads.push(Bounds::from_corners(
        Point::new(bounds.left(), end.y),
        Point::new(end.x, end.y + line_height),
    ));
    quads
}

fn link_at_position(
    layout: &TextLayout,
    links: &[(Range<usize>, String)],
    position: Point<Pixels>,
) -> Option<String> {
    if links.is_empty() {
        return None;
    }
    let idx = layout.index_for_position(position).ok()?;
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

impl Element for SelectableRichText {
    type RequestLayoutState = SelectableRichLayoutState;
    type PrepaintState = Hitbox;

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
                let handle = Rc::new(TextSelectionHandle::new(clean.clone(), cx));
                let refresh = handle.refresh_window_on_change(window, cx);
                let projected_copy = Rc::new(RefCell::new(String::new()));
                let full_clean_text = Rc::new(RefCell::new(clean));
                let handle_for_copy = Rc::downgrade(&handle);
                let projected_for_copy = projected_copy.clone();
                let full_for_copy = full_clean_text.clone();
                handle.copy_with(
                    move |cx| {
                        let Some(handle_for_copy) = handle_for_copy.upgrade() else {
                            return String::new();
                        };
                        if handle_for_copy.has_local_selection(cx) {
                            return full_for_copy.borrow().clone();
                        }
                        if let Some(snapshot) = handle_for_copy.snapshot(cx)
                            && snapshot.coverage() == TextSelectionCoverage::Full
                        {
                            return full_for_copy.borrow().clone();
                        }
                        projected_for_copy.borrow().clone()
                    },
                    cx,
                );
                OwnedRichSelection {
                    handle,
                    last_text: self.text.clone(),
                    projected_copy,
                    full_clean_text,
                    metrics: Rc::new(Cell::new(SelectionMetrics::default())),
                    pressed_link: Rc::new(RefCell::new(None)),
                    _refresh: refresh,
                }
            });
            if retained.last_text != self.text {
                retained.last_text = self.text.clone();
                let clean = clean_copy_text(&self.text);
                *retained.full_clean_text.borrow_mut() = clean.clone();
                retained.handle.set_fallback_copy_text(clean, cx);
            }
            let layout_state = SelectableRichLayoutState {
                handle: (*retained.handle).clone(),
                projected_copy: retained.projected_copy.clone(),
                metrics: retained.metrics.clone(),
                pressed_link: retained.pressed_link.clone(),
            };
            (layout_state, retained)
        };
        let state = if let Some(selection) = &self.timeline {
            let mut runs = selection.0.borrow_mut();
            let (state, retained) = build(runs.runs.remove(&self.document_order), window);
            runs.runs.insert(self.document_order, retained);
            state
        } else {
            window.with_element_state(global_id.expect("stable text id"), build)
        };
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
        self.styled_text
            .prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let registration = TextSelectionRegistration::new(hitbox.clone(), bounds)
            .with_document_order(self.document_order)
            .with_text_bounds(vec![bounds])
            .with_rendered_element(&state.handle, window, cx);
        state.handle.register(registration, window, cx);
        if let Some(selection) = &self.timeline {
            selection.0.borrow_mut().painted.insert(self.document_order);
        }
        let layout = self.styled_text.layout().clone();
        if state.handle.snapshot(cx).is_some() {
            let projection = state.handle.update_runs(
                &[
                    TextSelectionRun::new(self.text.clone(), layout.clone(), bounds)
                        .with_document_order(self.document_order),
                ],
                cx,
            );
            state.metrics.set(compute_selection_metrics(
                &self.text,
                &layout,
                projection.ranges(),
            ));
        } else {
            state.metrics.set(SelectionMetrics {
                line_height: layout.line_height(),
                ..Default::default()
            });
        }
        hitbox
    }

    fn paint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled_text.layout().clone();
        let projection = state.handle.update_runs(
            &[
                TextSelectionRun::new(self.text.clone(), layout.clone(), bounds)
                    .with_document_order(self.document_order),
            ],
            cx,
        );

        let mut selected = String::new();
        for range in projection.ranges().iter().flatten() {
            if let Some(slice) = self.text.get(range.clone()) {
                selected.push_str(&clean_copy_text(slice));
            }
        }
        *state.projected_copy.borrow_mut() = selected;
        state.metrics.set(compute_selection_metrics(
            &self.text,
            &layout,
            projection.ranges(),
        ));

        let color = self.selection_color.unwrap_or_else(|| cx.theme().selection);
        // Keep inline code backgrounds beneath the selection and glyphs above it.
        layout
            .paint_background(window, cx)
            .expect("text layout has been prepainted");
        if self.timeline.as_ref().is_some_and(|sel| {
            sel.0
                .borrow()
                .all
                .as_ref()
                .is_some_and(|h| h.has_local_selection(cx))
        }) {
            Self::paint_selection(&layout, 0..self.text.len(), color, window);
        }
        for range in projection.ranges().iter().flatten().cloned() {
            Self::paint_selection(&layout, range, color, window);
        }
        layout
            .paint_foreground(window, cx)
            .expect("text layout has been prepainted");

        let hovered_url = hitbox
            .is_hovered(window)
            .then(|| link_at_position(&layout, &self.links, window.mouse_position()))
            .flatten();
        let hovered_target = hovered_url
            .as_deref()
            .and_then(|url| crate::ui::markdown_view::resolve_markdown_link(&self.workspace_root, url));
        if let (Some(url), Some(target)) = (&hovered_url, &hovered_target) {
            let view = cx.new(|_| gpui_component::tooltip::Tooltip::new(target.copy_text.clone()));
            let hitbox = hitbox.clone();
            let layout = layout.clone();
            let links = self.links.clone();
            let url = url.clone();
            window.set_tooltip(AnyTooltip {
                view: view.into(),
                mouse_position: window.mouse_position(),
                check_visible_and_update: Rc::new(move |_, window, _| {
                    hitbox.is_hovered(window)
                        && link_at_position(&layout, &links, window.mouse_position()).as_ref()
                            == Some(&url)
                }),
            });
        }
        window.set_cursor_style(
            if hovered_target.as_ref().is_some_and(|t| t.open_url.is_some()) {
                CursorStyle::PointingHand
            } else {
                CursorStyle::IBeam
            },
            hitbox,
        );

        if !self.links.is_empty() {
            let hover_hitbox = hitbox.clone();
            let hover_layout = layout.clone();
            let hover_links = self.links.clone();
            let last_hover = Rc::new(RefCell::new(hovered_url));
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                if phase.bubble() {
                    let next = hover_hitbox
                        .is_hovered(window)
                        .then(|| link_at_position(&hover_layout, &hover_links, event.position))
                        .flatten();
                    if *last_hover.borrow() != next {
                        *last_hover.borrow_mut() = next;
                        window.refresh();
                    }
                }
            });
            let down_hitbox = hitbox.clone();
            let down_layout = layout.clone();
            let down_links = self.links.clone();
            let down_pressed = state.pressed_link.clone();
            let down_workspace_root = self.workspace_root.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, _| {
                if event.button == MouseButton::Right {
                    if phase == DispatchPhase::Capture {
                        clear_pending_context_link();
                    } else if phase == DispatchPhase::Bubble
                        && down_hitbox.is_hovered(window)
                        && let Some(raw) =
                            link_at_position(&down_layout, &down_links, event.position)
                        && let Some(target) =
                            crate::ui::markdown_view::resolve_markdown_link_for_menu(
                                &down_workspace_root,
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
                    let target = link_at_position(&down_layout, &down_links, event.position);
                    *down_pressed.borrow_mut() = target.map(|url| (event.position, url));
                } else {
                    *down_pressed.borrow_mut() = None;
                }
            });

            let up_hitbox = hitbox.clone();
            let up_layout = layout;
            let up_links = self.links.clone();
            let up_pressed = state.pressed_link.clone();
            let workspace_root = self.workspace_root.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if !phase.bubble() || event.button != MouseButton::Left {
                    return;
                }
                let Some((press_pos, press_url)) = up_pressed.borrow_mut().take() else {
                    return;
                };
                if !is_small_click_delta(press_pos, event.position)
                    || !up_hitbox.is_hovered(window)
                    || !TextSelection::selected_text(window, cx).is_empty()
                {
                    return;
                }
                if link_at_position(&up_layout, &up_links, event.position).as_deref()
                    == Some(press_url.as_str())
                    && let Some(target) =
                        crate::ui::markdown_view::resolve_markdown_link(&workspace_root, &press_url)
                    && let Some(open_url) = target.open_url
                {
                    cx.open_url(&open_url);
                }
            });
        }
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

    #[test]
    fn selection_quads_cover_single_and_multiline_ranges() {
        let bounds = Bounds::new(point(px(10.), px(20.)), size(px(200.), px(60.)));
        let single = selection_quad_bounds(point(px(20.), px(20.)), point(px(80.), px(20.)), bounds, px(20.));
        assert_eq!(single.len(), 1);
        assert_eq!(
            single[0],
            Bounds::from_corners(point(px(20.), px(20.)), point(px(80.), px(40.)))
        );

        let multi = selection_quad_bounds(point(px(50.), px(20.)), point(px(40.), px(60.)), bounds, px(20.));
        assert_eq!(multi.len(), 3);
        assert_eq!(
            multi[0],
            Bounds::from_corners(point(px(50.), px(20.)), point(px(210.), px(40.)))
        );
        assert_eq!(
            multi[1],
            Bounds::from_corners(point(px(10.), px(40.)), point(px(210.), px(60.)))
        );
        assert_eq!(
            multi[2],
            Bounds::from_corners(point(px(10.), px(60.)), point(px(40.), px(80.)))
        );
    }

    #[test]
    fn small_click_delta_distinguishes_click_from_drag() {
        assert!(is_small_click_delta(point(px(10.), px(10.)), point(px(12.), px(13.))));
        assert!(!is_small_click_delta(point(px(10.), px(10.)), point(px(20.), px(10.))));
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
        };
        set_pending_context_link(target.clone());
        assert_eq!(take_pending_context_link(), Some(target.clone()));
        assert!(take_pending_context_link().is_none());

        set_pending_context_link(target);
        clear_pending_context_link();
        assert!(take_pending_context_link().is_none());
    }
}
