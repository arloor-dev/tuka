use gpui::{App, Hsla, Window, rgb};
use gpui_component::{Theme, ThemeMode};

pub fn apply(mode: ThemeMode, window: &mut Window, cx: &mut App) {
    Theme::change(mode, Some(window), cx);
    Theme::update(cx, |theme| {
        let color = |light, dark| -> Hsla { rgb(if mode.is_dark() { dark } else { light }).into() };
        let c = &mut theme.colors;
        // Antigravity-inspired layered surface system:
        // - `sidebar` is the soft neutral outer chrome (#f7f7f8 light / #101114 dark)
        // - `background` is the crisp elevated main sheet (#ffffff light / #16171b dark)
        // - `popover` is pure elevated cards, menus, and inner composer (#ffffff / #1b1d22)
        c.background = color(0xffffff, 0x16171b);
        c.sidebar = color(0xf7f7f8, 0x101114);
        c.popover = color(0xffffff, 0x1b1d22);
        c.foreground = color(0x18191b, 0xeceef2);
        c.popover_foreground = c.foreground;
        c.sidebar_foreground = c.foreground;
        c.muted_foreground = color(0x6c707a, 0x8d93a1);
        c.border = color(0xe7e8ec, 0x262830);
        c.sidebar_border = c.border;
        c.input = color(0xe2e4ea, 0x323540);
        c.primary = color(0x111214, 0xf2f3f5);
        c.primary_hover = color(0x26282e, 0xffffff);
        c.primary_active = color(0x090a0b, 0xd9dce2);
        c.primary_foreground = color(0xffffff, 0x111214);
        c.ring = color(0x111214, 0xe2e5ec);
        c.secondary = color(0xf1f2f5, 0x21232a);
        c.secondary_foreground = c.foreground;
        c.secondary_hover = color(0xe6e8ed, 0x2a2d36);
        c.secondary_active = c.secondary_hover;
        c.accent = color(0xebecf0, 0x252831);
        c.accent_foreground = color(0x111214, 0xf5f6f8);
        c.button_primary = c.primary;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.button_primary_foreground = c.primary_foreground;
        c.button_secondary = c.secondary;
        c.button_secondary_hover = c.secondary_hover;
        c.button_secondary_active = c.secondary_active;
        c.button_secondary_foreground = c.secondary_foreground;
        c.muted = color(0xf3f4f6, 0x1d1f25);
        c.list = c.background;
        c.list_hover = c.secondary;
        c.list_active = c.accent;
        c.list_active_border = c.primary;
        c.selection = color(0x2563eb, 0x60a5fa).opacity(0.24);
    });
}

/// Outer capsule background for the Antigravity-style dual-layer composer.
pub fn composer_shell_bg(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x1e2027 } else { 0xf4f4f6 }).into()
}

/// Pure inner input card background inside the dual-layer composer.
pub fn composer_card_bg(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x141519 } else { 0xffffff }).into()
}

/// Subtle hairline border for floating cards and composer surfaces.
pub fn subtle_card_border(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x2b2e38 } else { 0xe5e6eb }).into()
}

/// Quiet tertiary text color (e.g., compact timestamps like `1m`, `9h`).
pub fn quiet_text(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x6b7180 } else { 0x989da8 }).into()
}
