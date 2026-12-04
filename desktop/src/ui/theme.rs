use gpui::{App, Hsla, Window, rgb};
use gpui_component::{Theme, ThemeMode};

pub fn apply(mode: ThemeMode, window: &mut Window, cx: &mut App) {
    Theme::change(mode, Some(window), cx);
    Theme::update(cx, |theme| {
        theme.font_size = gpui::px(16.);
        theme.mono_font_size = gpui::px(13.5);
        let color = |light, dark| -> Hsla { rgb(if mode.is_dark() { dark } else { light }).into() };
        let c = &mut theme.colors;
        // Warm light-first layered studio surface system:
        // - `sidebar` is a soft warm light-gray / off-white outer chrome (#f4f3ef light / #111215 dark)
        // - `background` is a crisp luminous white main canvas (#ffffff light / #17181c dark)
        // - `popover` is pure elevated cards, active pills, and composer (#ffffff light / #1e2026 dark)
        // - `secondary` / `muted` use gentle warm alabaster tones so surfaces stay distinct and calm
        c.background = color(0xffffff, 0x17181c);
        c.sidebar = color(0xf3f2ee, 0x111215);
        c.popover = color(0xffffff, 0x1e2026);
        c.foreground = color(0x1b1a17, 0xeeeff3);
        c.popover_foreground = c.foreground;
        c.sidebar_foreground = c.foreground;
        c.muted_foreground = color(0x6b6860, 0x9095a3);
        c.border = color(0xe6e4dd, 0x282a33);
        c.sidebar_border = c.border;
        c.input = color(0xdcd9d0, 0x343742);
        c.primary = color(0x1d1c19, 0xf2f3f5);
        c.primary_hover = color(0x33312c, 0xffffff);
        c.primary_active = color(0x11110f, 0xd9dce2);
        c.primary_foreground = color(0xffffff, 0x111214);
        c.ring = color(0x3b82f6, 0x60a5fa);
        c.secondary = color(0xf5f4f0, 0x22242c);
        c.secondary_foreground = c.foreground;
        c.secondary_hover = color(0xebe9e2, 0x2b2e38);
        c.secondary_active = c.secondary_hover;
        c.accent = color(0xeceae2, 0x262933);
        c.accent_foreground = color(0x161512, 0xf6f7f9);
        c.button_primary = c.primary;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.button_primary_foreground = c.primary_foreground;
        c.button_secondary = c.secondary;
        c.button_secondary_hover = c.secondary_hover;
        c.button_secondary_active = c.secondary_active;
        c.button_secondary_foreground = c.secondary_foreground;
        c.muted = color(0xf7f6f2, 0x1d1f26);
        c.list = c.background;
        c.list_hover = c.secondary;
        c.list_active = c.accent;
        c.list_active_border = c.primary;
        c.selection = color(0x2563eb, 0x60a5fa).opacity(0.20);
    });
}

/// Soft warm off-white canvas for settings & secondary views so white cards pop cleanly.
pub fn warm_canvas_bg(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x141519 } else { 0xf8f7f4 }).into()
}

/// Subtle warm strip background inside the unified composer & card headers.
pub fn composer_shell_bg(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x1b1d24 } else { 0xf7f6f2 }).into()
}

/// Pure inner input card background for the unified floating composer.
pub fn composer_card_bg(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x17181d } else { 0xffffff }).into()
}

/// Subtle warm hairline border for floating cards, active sidebar pills, and composer surfaces.
pub fn subtle_card_border(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x2c2f3a } else { 0xe5e3dc }).into()
}

/// Slightly stronger border for hovered or focused floating surfaces.
pub fn focused_card_border(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x454a5c } else { 0xc9c6bc }).into()
}

/// Warm subtle tint for user message bubbles on the white chat canvas.
pub fn user_bubble_bg(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x22242c } else { 0xf5f4ef }).into()
}

/// Quiet tertiary text color (e.g., compact timestamps like `1m`, `9h`).
pub fn quiet_text(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x989eae } else { 0x666259 }).into()
}

/// Soft warm inline-code pill fill that stays legible inside prose without feeling harsh.
pub fn inline_code_bg(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x262934 } else { 0xf1efe9 }).into()
}

/// Subtle elevated badge fill for micro tags and metadata chips inside cards.
pub fn subtle_pill_bg(is_dark: bool) -> Hsla {
    rgb(if is_dark { 0x242731 } else { 0xf4f2ec }).into()
}
