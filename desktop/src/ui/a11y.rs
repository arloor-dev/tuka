use gpui::{
    Div, ElementId, InteractiveElement as _, KeyDownEvent, ParentElement as _, Role, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled, div,
};
use gpui_base::{ElementExt as _, SelectableText};

/// Returns a `Stateful<Div>` exposed as a static text node (`Role::Label`) with
/// a stable element ID so GPUI emits it into the AccessKit accessibility tree.
pub fn a11y_label(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Label)
        .aria_label(text.clone())
        .child(text)
}

/// Returns a `Stateful<Div>` exposed as a static text node where the spoken
/// label differs from the visible text (for example, stripping decorative
/// glyphs like `●` or `📎`).
pub fn a11y_label_with(
    id: impl Into<ElementId>,
    aria_label: impl Into<SharedString>,
    visible_text: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Label)
        .aria_label(aria_label)
        .child(visible_text.into())
}

/// Returns a `Stateful<Div>` exposed as a heading (`Role::Heading`) with an
/// ARIA level clamped to `1..=6`.
pub fn a11y_heading(
    id: impl Into<ElementId>,
    level: usize,
    text: impl Into<SharedString>,
) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(level.clamp(1, 6))
        .aria_label(text.clone())
        .child(text)
}

/// Returns a `Stateful<Div>` exposed as a heading whose spoken label differs
/// from the visual uppercase/decorated label (e.g. `PROJECTS` -> `项目`).
pub fn a11y_heading_with(
    id: impl Into<ElementId>,
    level: usize,
    aria_label: impl Into<SharedString>,
    visible_text: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(level.clamp(1, 6))
        .aria_label(aria_label)
        .child(visible_text.into())
}

/// Returns a `Stateful<Div>` exposed as a status region (`Role::Status`).
pub fn a11y_status(
    id: impl Into<ElementId>,
    aria_label: impl Into<SharedString>,
    visible_text: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(aria_label)
        .child(visible_text.into())
}

/// Returns a `Stateful<Div>` exposed as an alert (`Role::Alert`).
pub fn a11y_alert(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    selectable_value(id, Role::Alert, text)
}

/// Use the same selection primitive as Label::selectable without adding a
/// second AX node or overriding the parent alert/status color and line height.
pub fn selectable_value(
    id: impl Into<ElementId>,
    role: Role,
    text: impl Into<SharedString>,
) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(role)
        .aria_label(text.clone())
        .cursor_text()
        .child(
            div()
                .min_w_0()
                .child(SelectableText::new("value", text).in_paint_order())
                .contain_text_selection("value-selection"),
        )
}

/// Returns `true` when a key-down event is an unmodified Enter or Space press,
/// suitable for keyboard activation of custom interactive elements (tabs, links,
/// selectable rows).
pub fn is_activation_key(event: &KeyDownEvent) -> bool {
    let ks = &event.keystroke;
    !ks.modifiers.modified() && matches!(ks.key.as_str(), "enter" | "space")
}

/// Builds a named `ElementId` from a formatted string.
pub fn named_id(name: impl Into<SharedString>) -> ElementId {
    ElementId::Name(name.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Keystroke, Modifiers};

    #[test]
    fn activation_key_matches_unmodified_enter_and_space_only() {
        let make = |key: &str, modifiers: Modifiers| KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.to_string(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        };

        assert!(is_activation_key(&make("enter", Modifiers::default())));
        assert!(is_activation_key(&make("space", Modifiers::default())));
        assert!(!is_activation_key(&make("escape", Modifiers::default())));
        assert!(!is_activation_key(&make(
            "enter",
            Modifiers {
                shift: true,
                ..Modifiers::default()
            }
        )));
    }
}
