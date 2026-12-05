use gpui::{
    AnyTooltip, App, AppContext as _, BorderStyle, Bounds, Corners, CursorStyle, Edges, Element,
    ElementId, GlobalElementId, HighlightStyle, Hitbox, HitboxBehavior, Hsla, InspectorElementId,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point,
    SharedString, StyledText, Subscription, TextLayout, Window, px, transparent_black,
};
use gpui_base::{
    TextSelection, TextSelectionCoverage, TextSelectionHandle, TextSelectionRegistration,
    TextSelectionRun,
};
use gpui_component::ActiveTheme as _;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

thread_local! {
    static FRAME_SELECTION_ORDER: Cell<u64> = const { Cell::new(0) };
}

/// Resets the per-frame reading-order counter used to order cross-element text selection.
/// Call once at the start of the root view's `render`.
pub fn begin_render_frame() {
    FRAME_SELECTION_ORDER.with(|counter| counter.set(0));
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

    fn paint_selection(
        layout: &TextLayout,
        range: Range<usize>,
        color: Hsla,
        window: &mut Window,
    ) {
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
    handle: TextSelectionHandle,
    last_text: SharedString,
    projected_copy: Rc<RefCell<String>>,
    full_clean_text: Rc<RefCell<String>>,
    pressed_link: Rc<RefCell<Option<(Point<Pixels>, String)>>>,
    _refresh: Subscription,
}

pub struct SelectableRichLayoutState {
    handle: TextSelectionHandle,
    projected_copy: Rc<RefCell<String>>,
    pressed_link: Rc<RefCell<Option<(Point<Pixels>, String)>>>,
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
        let state = window.with_element_state(
            global_id.expect("SelectableRichText must have a stable element id"),
            |retained: Option<OwnedRichSelection>, window| {
                let mut retained = retained.unwrap_or_else(|| {
                    let clean = clean_copy_text(&self.text);
                    let handle = TextSelectionHandle::new(clean.clone(), cx);
                    let refresh = handle.refresh_window_on_change(window, cx);
                    let projected_copy = Rc::new(RefCell::new(String::new()));
                    let full_clean_text = Rc::new(RefCell::new(clean));
                    let handle_for_copy = handle.clone();
                    let projected_for_copy = projected_copy.clone();
                    let full_for_copy = full_clean_text.clone();
                    handle.copy_with(
                        move |cx| {
                            if handle_for_copy.has_local_selection(cx) {
                                return full_for_copy.borrow().clone();
                            }
                            if let Some(snapshot) = handle_for_copy.snapshot(cx) {
                                if snapshot.coverage() == TextSelectionCoverage::Full {
                                    return full_for_copy.borrow().clone();
                                }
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
                    handle: retained.handle.clone(),
                    projected_copy: retained.projected_copy.clone(),
                    pressed_link: retained.pressed_link.clone(),
                };
                (layout_state, retained)
            },
        );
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

        let color = self
            .selection_color
            .unwrap_or_else(|| cx.theme().selection);
        // Keep inline code backgrounds beneath the selection and glyphs above it.
        layout
            .paint_background(window, cx)
            .expect("text layout has been prepainted");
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
        if let Some(url) = &hovered_url {
            let target = crate::ui::markdown_view::safe_markdown_url(&self.workspace_root, url)
                .map_or_else(|| url.clone(), |url| url.to_string());
            let view = cx.new(|_| gpui_component::tooltip::Tooltip::new(target));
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
            if hovered_url.is_some() {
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
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, _| {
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
                    && let Some(url) =
                        crate::ui::markdown_view::safe_markdown_url(&workspace_root, &press_url)
                {
                    cx.open_url(url.as_str());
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
}
