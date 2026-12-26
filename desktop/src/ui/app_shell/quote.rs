use super::*;
use crate::ui::selectable_text::QuoteAnchor;
use gpui::{
    AvailableSpace, Bounds, KeyDownEvent, Modifiers, Pixels, Point, Size, WeakEntity, point, size,
};

const QUOTE_TOOLBAR_GAP: Pixels = px(8.);

fn quote_icon() -> Icon {
    Icon::empty()
        .path(gpui_kit_assets::IconName::TextQuote.path())
        .xsmall()
}

pub(super) fn quote_menu_icon() -> Icon {
    quote_icon()
}

pub(super) fn quote_shortcut_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘L"
    } else {
        "Ctrl+L"
    }
}

pub(super) fn side_chat_shortcut_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘⌥S"
    } else {
        "Ctrl+Alt+S"
    }
}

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

    pub(super) fn quote_enabled(&self) -> bool {
        self.active_page == ActivePage::Chat
            && !self.session_loading
            && !self.search_visible
            && !self.diff_fullscreen
            && self.image_viewer.is_none()
            && !self.work_reader_open()
            && !self
                .pending_questions
                .contains_key(&self.current_vm.session_id)
            && self.composer_session == self.current_composer_key()
    }

    pub(super) fn can_quote_selection(&self, cx: &App) -> bool {
        self.quote_enabled() && self.timeline_plan_cache.rows.selection.can_quote(cx)
    }

    pub(super) fn can_quote_workbench_selection(&self, cx: &App) -> bool {
        self.quote_enabled()
            && self.right_wb.workbench_open
            && self.active_workbench_supports_quote()
            && self.right_wb.selection.can_quote(cx)
    }

    pub(super) fn can_quote_any_selection(&self, cx: &App) -> bool {
        self.can_quote_selection(cx) || self.can_quote_workbench_selection(cx)
    }

    // Gap copy callbacks in the virtual list read the app entity. Do not hold
    // an update lease on it while resolving the selected text.
    pub(super) fn quote_selection(owner: &WeakEntity<Self>, window: &mut Window, cx: &mut App) {
        let Some(owner) = owner.upgrade() else { return };
        let (from_workbench, input) = {
            let app = owner.read(cx);
            if app.terminal_focused(window, cx) || !app.can_quote_any_selection(cx) {
                return;
            }
            (
                app.can_quote_workbench_selection(cx),
                app.composer_input.clone(),
            )
        };
        if window.has_active_dialog(cx) {
            return;
        }
        let selected = TextSelection::selected_text(window, cx);
        if selected.trim().is_empty() {
            return;
        }
        if from_workbench {
            owner.update(cx, |this, cx| {
                if this.right_wb.workbench_expanded {
                    this.right_wb.workbench_expanded = false;
                    cx.notify();
                }
            });
        }
        Self::append_quote(input, &selected, true, window, cx);
    }
    pub(super) fn quote_workbench_text(
        owner: &WeakEntity<Self>,
        selected: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        if selected.trim().is_empty() || window.has_active_dialog(cx) {
            return;
        }
        let Some(owner) = owner.upgrade() else { return };
        let input = {
            let app = owner.read(cx);
            if app.terminal_focused(window, cx) || !app.quote_enabled() {
                return;
            }
            app.composer_input.clone()
        };
        owner.update(cx, |this, cx| {
            if this.right_wb.workbench_expanded {
                this.right_wb.workbench_expanded = false;
                cx.notify();
            }
        });
        Self::append_quote(input, selected, true, window, cx);
    }

    pub(super) fn append_quote(
        input: Entity<TextareaState>,
        selected: &str,
        timeline: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let draft = input.read(cx).value();
        let Some(block) = quote_block(&draft, selected) else {
            return;
        };
        if timeline {
            TextSelection::clear(window, cx);
        }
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
        self.render_quote_overlay_for(
            self.timeline_plan_cache.rows.selection.clone(),
            self.timeline_context_menu_open.clone(),
            false,
            "chat",
            "引用",
            "侧边会话",
            false,
            cx,
        )
    }

    pub(super) fn workbench_quote_overlay(&self, cx: &Context<Self>) -> gpui::AnyElement {
        if !self.quote_enabled() || !self.active_workbench_supports_quote() {
            return div().into_any_element();
        }
        self.render_quote_overlay_for(
            self.right_wb.selection.clone(),
            self.right_wb.context_menu_open.clone(),
            true,
            "workbench",
            "引用到主对话",
            "开启侧边对话",
            true,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_quote_overlay_for(
        &self,
        selection: crate::ui::selectable_text::TimelineSelection,
        menu_open: Rc<std::cell::Cell<bool>>,
        finish_surface: bool,
        scope: &'static str,
        quote_label: &'static str,
        side_label: &'static str,
        always_new_side_chat: bool,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let owner = cx.weak_entity();
        // After list/surface prepaint the selection points reflect this frame's scroll
        // offset. Do not materialize a long selection just to display the bar.
        gpui::canvas(
            move |bounds, window, cx| {
                if finish_surface {
                    selection.finish_surface();
                }
                if menu_open.get() || window.has_active_dialog(cx) {
                    return None;
                }
                let anchor = selection.quote_anchor(cx)?;
                if anchor.line_bottom < bounds.top() || anchor.line_top > bounds.bottom() {
                    return None;
                }
                let shortcut = quote_shortcut_label();
                let side_shortcut = side_chat_shortcut_label();
                let theme = cx.theme();
                let is_dark = theme.mode.is_dark();
                let border = crate::ui::theme::subtle_card_border(is_dark);
                let quote_owner = owner.clone();
                let side_quote_owner = owner.clone();
                let quote_btn_id: SharedString = if scope == "chat" {
                    "quote-selection".into()
                } else {
                    format!("{scope}-quote-selection").into()
                };
                let quote_a11y_id = if scope == "chat" {
                    "tuka.chat.quote-selection".to_string()
                } else {
                    format!("tuka.{scope}.quote-selection")
                };
                let side_btn_id: SharedString = if scope == "chat" {
                    "quote-to-side-chat".into()
                } else {
                    format!("{scope}-quote-to-side-chat").into()
                };
                let side_a11y_id = if scope == "chat" {
                    "tuka.chat.quote-side-chat".to_string()
                } else {
                    format!("tuka.{scope}.quote-side-chat")
                };
                let mut bar = h_flex()
                    .occlude()
                    .items_center()
                    .gap_0p5()
                    .p_0p5()
                    .rounded_full()
                    .bg(theme.popover)
                    .border_1()
                    .border_color(border)
                    .shadow_lg()
                    .keep_text_selection(format!("{scope}-quote-selection-region"))
                    .child(
                        Button::new(quote_btn_id)
                            .accessibility_id(quote_a11y_id)
                            .accessibility_label(format!(
                                "引用选中内容到主对话输入框，快捷键 {shortcut}"
                            ))
                            .ghost()
                            .small()
                            .rounded_full()
                            .icon(quote_icon())
                            .label(quote_label)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .px_1()
                                    .rounded(px(4.))
                                    .bg(theme.muted.opacity(if is_dark { 0.8 } else { 0.9 }))
                                    .child(shortcut),
                            )
                            .on_click(move |_, window, cx| {
                                Self::quote_selection(&quote_owner, window, cx)
                            }),
                    )
                    .child(div().h(px(14.)).w(px(1.)).bg(border))
                    .child(
                        Button::new(side_btn_id)
                            .accessibility_id(side_a11y_id)
                            .accessibility_label(format!(
                                "{side_label}并引用选中内容，快捷键 {side_shortcut}"
                            ))
                            .ghost()
                            .small()
                            .rounded_full()
                            .icon(Icon::new(IconName::MessageSquare).xsmall())
                            .label(side_label)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .px_1()
                                    .rounded(px(4.))
                                    .bg(theme.muted.opacity(if is_dark { 0.8 } else { 0.9 }))
                                    .child(side_shortcut),
                            )
                            .on_click(move |_, window, cx| {
                                let selected = TextSelection::selected_text(window, cx);
                                if let Some(entity) = side_quote_owner.upgrade() {
                                    entity.update(cx, |this, cx| {
                                        if always_new_side_chat {
                                            this.start_side_chat_with_selection(
                                                selected, window, cx,
                                            );
                                        } else {
                                            this.quote_selection_to_side_chat(selected, window, cx);
                                        }
                                    });
                                }
                            }),
                    )
                    .into_any_element();
                let measured = bar.layout_as_root(
                    size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                    window,
                    cx,
                );
                let origin = quote_origin(bounds, anchor, measured, QUOTE_TOOLBAR_GAP);
                bar.prepaint_at(origin, window, cx);
                #[cfg(feature = "timeline-bench")]
                if scope == "chat" {
                    // The first action is on the left of the measured two-button bar.
                    crate::ui::chat_view::bench::QUOTE_POINT.set(Some(point(
                        origin.x + px(16.),
                        origin.y + measured.height * 0.5,
                    )));
                }
                Some(bar)
            },
            |_, bar, window, cx| {
                if let Some(mut bar) = bar {
                    bar.paint(window, cx);
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full()
        .into_any_element()
    }

    pub(super) fn populate_workbench_context_menu(
        owner: &WeakEntity<Self>,
        menu_open: Rc<std::cell::Cell<bool>>,
        include_links: bool,
        mut menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        menu_open.set(true);
        let close_on_dismiss = menu_open.clone();
        cx.subscribe_self(move |_, _: &gpui::DismissEvent, _| {
            close_on_dismiss.set(false);
        })
        .detach();
        let close_on_release = menu_open;
        cx.on_release(move |_, _| {
            close_on_release.set(false);
        })
        .detach();

        let selected = TextSelection::selected_text(window, cx);
        let has_selection = !selected.is_empty();
        if include_links
            && let Some(target) = crate::ui::selectable_text::take_pending_context_link()
        {
            let banner_owner = owner.clone();
            menu = crate::ui::markdown_view::prepend_link_context_menu_items(
                menu,
                target,
                Some(Arc::new(move |msg, cx| {
                    let _ = banner_owner.update(cx, |this, cx| {
                        this.set_banner(msg, false, cx);
                    });
                })),
                has_selection,
            );
        }
        if has_selection {
            let copy_text = selected.clone();
            menu = menu.item(
                PopupMenuItem::new("复制选中内容")
                    .icon(IconName::Copy)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                    }),
            );
            let can_quote = !selected.trim().is_empty()
                && owner
                    .upgrade()
                    .is_some_and(|e| e.read(cx).can_quote_workbench_selection(cx));
            if can_quote {
                let quote_owner = owner.clone();
                let quote_selected = selected.clone();
                let side_owner = owner.clone();
                let side_selected = selected.clone();
                let shortcut = quote_shortcut_label();
                let side_shortcut = side_chat_shortcut_label();
                menu = menu
                    .item(
                        PopupMenuItem::new(format!("引用到主对话 ({shortcut})"))
                            .icon(quote_menu_icon())
                            .on_click(move |_, window, cx| {
                                Self::quote_workbench_text(
                                    &quote_owner,
                                    &quote_selected,
                                    window,
                                    cx,
                                );
                            }),
                    )
                    .item(
                        PopupMenuItem::new(format!("开启侧边对话 ({side_shortcut})"))
                            .icon(IconName::MessageSquare)
                            .on_click(move |_, window, cx| {
                                if let Some(entity) = side_owner.upgrade() {
                                    let text = side_selected.clone();
                                    entity.update(cx, |this, cx| {
                                        this.start_side_chat_with_selection(text, window, cx);
                                    });
                                }
                            }),
                    );
            }
            menu = menu.item(PopupMenuItem::new("清除选区").icon(IconName::X).on_click(
                |_, window, cx| {
                    TextSelection::clear(window, cx);
                },
            ));
        }
        menu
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
    anchor: QuoteAnchor,
    button: Size<Pixels>,
    gap: Pixels,
) -> Point<Pixels> {
    let left = bounds.left() + px(6.);
    let top = bounds.top() + px(6.);
    let right = (bounds.right() - button.width - px(6.)).max(left);
    let bottom = (bounds.bottom() - button.height - px(6.)).max(top);
    let above = anchor.line_top - gap - button.height;
    let below = anchor.line_bottom + gap;
    let y = if anchor.prefer_above {
        if above >= top { above } else { below }
    } else if below <= bottom {
        below
    } else {
        above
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
    fn bubble_clears_selected_line_and_flips_for_upward_or_edge_selections() {
        let bounds = Bounds::new(point(px(100.), px(70.)), size(px(400.), px(300.)));
        let button = size(px(140.), px(30.));
        let place = |x, line_top, line_bottom, prefer_above| {
            quote_origin(
                bounds,
                QuoteAnchor {
                    x: px(x),
                    line_top: px(line_top),
                    line_bottom: px(line_bottom),
                    prefer_above,
                },
                button,
                px(8.),
            )
        };
        // Forward selection: sits cleanly below line_bottom + gap.
        assert_eq!(place(250., 100., 122., false), point(px(180.), px(130.)));
        // Upward selection: sits cleanly above line_top - gap - height, not over selected text.
        assert_eq!(place(250., 160., 182., true), point(px(180.), px(122.)));
        // Upward selection near top edge flips below line_bottom.
        assert_eq!(place(250., 75., 97., true), point(px(180.), px(105.)));
        // Forward selection near bottom edge flips above line_top.
        assert_eq!(place(499., 340., 362., false), point(px(354.), px(302.)));
        // Pointer released slightly outside left/right edge clamps inside timeline bounds.
        assert_eq!(place(80., 100., 122., false).x, px(106.));
        assert_eq!(place(540., 100., 122., false).x, px(354.));
    }
}
