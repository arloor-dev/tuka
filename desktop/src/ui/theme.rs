use gpui::{App, Hsla, Window, rgb};
use gpui_component::{Theme, ThemeMode};

pub fn apply(mode: ThemeMode, window: &mut Window, cx: &mut App) {
    Theme::change(mode, Some(window), cx);
    Theme::update(cx, |theme| {
        let color = |light, dark| -> Hsla { rgb(if mode.is_dark() { dark } else { light }).into() };
        let c = &mut theme.colors;
        c.background = color(0xfafafa, 0x16171a);
        c.sidebar = color(0xf1f2f4, 0x111214);
        c.popover = color(0xfdfdfd, 0x1e2024);
        c.foreground = color(0x18191c, 0xe8eaee);
        c.popover_foreground = c.foreground;
        c.sidebar_foreground = c.foreground;
        c.muted_foreground = color(0x5e636e, 0x969ca8);
        c.border = color(0xe0e2e6, 0x2d3036);
        c.sidebar_border = c.border;
        c.input = color(0xc8ccd4, 0x454a54);
        c.primary = color(0x22252a, 0xe8eaee);
        c.primary_hover = color(0x343840, 0xf5f6f8);
        c.primary_active = color(0x141619, 0xd2d6de);
        c.primary_foreground = color(0xfafafa, 0x141518);
        c.ring = c.primary;
        c.secondary = color(0xe7e9ed, 0x25282e);
        c.secondary_foreground = c.foreground;
        c.secondary_hover = color(0xdcdfe5, 0x30343c);
        c.secondary_active = c.secondary_hover;
        c.accent = color(0xe4e6eb, 0x2a2e36);
        c.accent_foreground = color(0x18191c, 0xf0f2f5);
        c.button_primary = c.primary;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.button_primary_foreground = c.primary_foreground;
        c.button_secondary = c.secondary;
        c.button_secondary_hover = c.secondary_hover;
        c.button_secondary_active = c.secondary_active;
        c.button_secondary_foreground = c.secondary_foreground;
        c.muted = color(0xedeef1, 0x1f2126);
        c.list = c.background;
        c.list_hover = c.muted;
        c.list_active = c.accent;
        c.list_active_border = c.primary;
        c.selection = c.primary.opacity(0.18);
    });
}
