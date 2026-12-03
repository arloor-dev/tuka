use gpui::{App, Hsla, Window, rgb};
use gpui_component::{Theme, ThemeMode};

pub fn apply(mode: ThemeMode, window: &mut Window, cx: &mut App) {
    Theme::change(mode, Some(window), cx);
    Theme::update(cx, |theme| {
        let color = |light, dark| -> Hsla { rgb(if mode.is_dark() { dark } else { light }).into() };
        let c = &mut theme.colors;
        c.background = color(0xffffff, 0x202020);
        c.sidebar = color(0xf7f7f7, 0x181818);
        c.popover = color(0xffffff, 0x292929);
        c.foreground = color(0x202020, 0xededed);
        c.muted_foreground = color(0x656565, 0xababab);
        c.border = color(0xdfdfdf, 0x424242);
        c.input = c.border;
        c.primary = color(0x242424, 0xebebeb);
        c.primary_hover = color(0x393939, 0xffffff);
        c.primary_active = color(0x141414, 0xd2d2d2);
        c.primary_foreground = color(0xffffff, 0x181818);
        c.ring = c.primary;
        c.secondary = color(0xececec, 0x343434);
        c.secondary_foreground = c.foreground;
        c.secondary_hover = color(0xe3e3e3, 0x404040);
        c.secondary_active = c.secondary_hover;
        c.button_primary = c.primary;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.button_primary_foreground = c.primary_foreground;
        c.button_secondary = c.secondary;
        c.button_secondary_hover = c.secondary_hover;
        c.button_secondary_active = c.secondary_active;
        c.button_secondary_foreground = c.secondary_foreground;
        c.muted = color(0xf4f4f4, 0x2d2d2d);
    });
}
