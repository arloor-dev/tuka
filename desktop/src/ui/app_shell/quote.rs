use super::*;
use gpui::{
    AvailableSpace, Bounds, KeyDownEvent, Modifiers, Pixels, Point, Size, WeakEntity, point, size,
};
use gpui_base::ElementExt as _;

fn quote_block(draft: &str, selected: &str) -> Option<String> {
    if selected.trim().is_empty() {
        return None;
    }
    let mut block = String::new();
    if !draft.is_empty() && !draft.ends_with("\n\n") {
        if !draft.ends_with('\n') {
            block.push('\n');
        }
        block.push('\n');
    }
    for line in selected.trim_matches(['\r', '\n']).lines() {
        block.push('>');
        if !line.is_empty() {
            block.push(' ');
            block.push_str(line);
        }
        block.push('\n');
    }
    block.push('\n');
    Some(block)
}

impl TukaApp {
    #[cfg(feature = "timeline-bench")]
    pub(crate) fn replay_draft(&self, cx: &App) -> (SharedString, usize) {
        let input = self.composer_input.read(cx);
        (input.value(), input.cursor())
    }

    fn quote_enabled(&self) -> bool {
        self.active_page == ActivePage::Chat
            && !self.session_loading
            && !self.search_visible
            && !self.diff_fullscreen
            && self.image_viewer.is_none()
            && !self.work_reader_open()
            && !self
                .pending_questions
                .contains_key(&self.current_vm.session_id)
            && self.composer_session == self.current_vm.session_id
    }

    // Gap copy callbacks in the virtual list read the app entity. Do not hold
    // an update lease on it while resolving the selected text.
    fn quote_selection(owner: &WeakEntity<Self>, window: &mut Window, cx: &mut App) {
        let Some(owner) = owner.upgrade() else { return };
        let app = owner.read(cx);
        if !app.quote_enabled() || !app.timeline_plan_cache.rows.selection.can_quote(cx) {
            return;
        }
        let input = app.composer_input.clone();
        if window.has_active_dialog(cx) {
            return;
        }
        let selected = TextSelection::selected_text(window, cx);
        let draft = input.read(cx).value();
        let Some(block) = quote_block(&draft, &selected) else {
            return;
        };
        TextSelection::clear(window, cx);
        input.update(cx, |state, cx| {
            state.set_selected_range(draft.len()..draft.len(), cx);
            state.insert(block, window, cx);
        });
        input.focus_handle(cx).focus(window, cx);
        cx.stop_propagation();
    }

    pub(super) fn quote_overlay(&self, cx: &Context<Self>) -> gpui::AnyElement {
        if !self.quote_enabled() {
            return div().into_any_element();
        }
        let selection = self.timeline_plan_cache.rows.selection.clone();
        let owner = cx.weak_entity();
        // After list prepaint the selection points reflect this frame's scroll
        // offset. Do not materialize a long selection just to display the button.
        gpui::canvas(
            move |bounds, window, cx| {
                let anchor = selection.quote_anchor(cx)?;
                if !bounds.contains(&anchor) || window.has_active_dialog(cx) {
                    return None;
                }
                let shortcut = if cfg!(target_os = "macos") {
                    "⌘L"
                } else {
                    "Ctrl+L"
                };
                let mut button = div()
                    .occlude()
                    .rounded_full()
                    .bg(cx.theme().background)
                    .border_1()
                    .border_color(cx.theme().border)
                    .shadow_md()
                    .keep_text_selection("quote-selection-region")
                    .child(
                        Button::new("quote-selection")
                            .accessibility_id("tuka.chat.quote-selection")
                            .accessibility_label(format!("引用选中内容到输入框，快捷键 {shortcut}"))
                            .ghost()
                            .small()
                            .rounded_full()
                            .label("引用")
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(shortcut),
                            )
                            .on_click(move |_, window, cx| {
                                Self::quote_selection(&owner, window, cx)
                            }),
                    )
                    .into_any_element();
                let measured = button.layout_as_root(
                    size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                    window,
                    cx,
                );
                button.prepaint_at(
                    quote_origin(bounds, anchor, measured, window.rem_size()),
                    window,
                    cx,
                );
                Some(button)
            },
            |_, button, window, cx| {
                if let Some(mut button) = button {
                    button.paint(window, cx);
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full()
        .into_any_element()
    }
}

pub(super) fn shortcut(
    owner: WeakEntity<TukaApp>,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) {
    move |event, window, cx| {
        if event.keystroke.key.eq_ignore_ascii_case("l")
            && event.keystroke.modifiers == Modifiers::secondary_key(cx)
        {
            TukaApp::quote_selection(&owner, window, cx);
        }
    }
}

fn quote_origin(
    bounds: Bounds<Pixels>,
    anchor: Point<Pixels>,
    button: Size<Pixels>,
    gap: Pixels,
) -> Point<Pixels> {
    let left = bounds.left() + px(6.);
    let top = bounds.top() + px(6.);
    let right = (bounds.right() - button.width - px(6.)).max(left);
    let bottom = (bounds.bottom() - button.height - px(6.)).max(top);
    let below = anchor.y + gap;
    let y = if below <= bottom {
        below
    } else {
        anchor.y - gap - button.height
    };
    point(
        (anchor.x - button.width * 0.5).clamp(left, right),
        y.clamp(top, bottom),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_each_line_and_leaves_a_fresh_paragraph() {
        assert_eq!(quote_block("", " \n\t"), None);
        assert_eq!(
            quote_block("", "建议 🦀\r\n\r\n    code()\r\n").as_deref(),
            Some("> 建议 🦀\n>\n>     code()\n\n")
        );
        for draft in ["草稿", "草稿\n", "草稿\n\n"] {
            let extra = quote_block(draft, "原文").unwrap();
            assert_eq!(format!("{draft}{extra}"), "草稿\n\n> 原文\n\n");
        }
    }

    #[test]
    fn bubble_stays_in_timeline_and_flips_at_bottom() {
        let bounds = Bounds::new(point(px(100.), px(70.)), size(px(400.), px(300.)));
        let button = size(px(80.), px(30.));
        let place = |x, y| quote_origin(bounds, point(px(x), px(y)), button, px(16.));
        assert_eq!(place(250., 110.), point(px(210.), px(126.)));
        assert_eq!(place(100., 110.).x, px(106.));
        assert_eq!(place(499., 360.), point(px(414.), px(314.)));
    }
}
