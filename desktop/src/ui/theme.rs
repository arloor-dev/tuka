use gpui::{App, Hsla, SharedString, Window, rgb};
use gpui_component::{Theme, ThemeMode};
use std::sync::OnceLock;

/// Antigravity-aligned typography scale (px), calibrated against side-by-side
/// Windows desktop rendering of Google Antigravity.
///
/// Keeps root `Theme::font_size` (`window.rem_size`) at `16px` so Tailwind-style
/// spacing utilities remain proportional while matching Antigravity's airy `16px`
/// prose, `14.5px` sidebar/header chrome, `14px` code/compact text, and `12.5px`
/// metadata.
pub mod typography {
    use gpui::{Pixels, px};

    pub const REM_BASE: Pixels = px(16.);
    pub const MONO_BASE: Pixels = px(14.);

    pub const WELCOME_TITLE: Pixels = px(26.);
    pub const PAGE_TITLE: Pixels = px(20.);
    pub const SECTION_TITLE: Pixels = px(16.);
    pub const CHAT_HEADER_TITLE: Pixels = px(14.5);

    pub const BODY: Pixels = px(16.);
    pub const BODY_LINE_HEIGHT: Pixels = px(26.);
    pub const USER_BUBBLE: Pixels = px(16.);
    pub const USER_BUBBLE_LINE_HEIGHT: Pixels = px(25.);
    pub const COMPOSER: Pixels = px(15.5);

    pub const HEADING_1: Pixels = px(22.);
    pub const HEADING_2: Pixels = px(19.);
    pub const HEADING_3: Pixels = px(17.);
    pub const HEADING_4: Pixels = px(16.);

    pub const COMPACT_BODY: Pixels = px(14.);
    pub const COMPACT_LINE_HEIGHT: Pixels = px(22.);
    pub const COMPACT_H1: Pixels = px(16.5);
    pub const COMPACT_H2: Pixels = px(15.);
    pub const COMPACT_H3: Pixels = px(14.);

    pub const CODE: Pixels = px(14.);
    pub const CODE_LINE_HEIGHT: Pixels = px(21.5);
    pub const TABLE_CELL: Pixels = px(14.5);
    pub const TABLE_LINE_HEIGHT: Pixels = px(22.);
    pub const COMPACT_TABLE_CELL: Pixels = px(13.);
    pub const COMPACT_TABLE_LINE_HEIGHT: Pixels = px(19.5);

    pub const SIDEBAR_ITEM: Pixels = px(14.5);
    pub const SIDEBAR_SECTION: Pixels = px(13.);
    pub const CHROME_LABEL: Pixels = px(13.5);
    pub const ACTIVITY_LABEL: Pixels = px(14.);
    pub const CARD_TITLE: Pixels = px(14.5);
    pub const CARD_BODY: Pixels = px(13.5);
    pub const CARD_BODY_LINE_HEIGHT: Pixels = px(21.);
    pub const ASSISTANT_NAME: Pixels = px(14.);
    pub const SETTINGS_TAB: Pixels = px(14.);
    pub const SETTINGS_LABEL: Pixels = px(13.5);
    pub const META: Pixels = px(12.5);
}

const UI_FONT_CANDIDATES: &[&str] = if cfg!(target_os = "windows") {
    &["Google Sans", "Inter", "Segoe UI"]
} else if cfg!(target_os = "macos") {
    &["Google Sans"]
} else {
    &["Google Sans", "Inter", "Noto Sans"]
};

const MONO_FONT_CANDIDATES: &[&str] = if cfg!(target_os = "windows") {
    &[
        "Google Sans Code",
        "Cascadia Mono",
        "JetBrains Mono",
        "Cascadia Code",
        "Consolas",
    ]
} else if cfg!(target_os = "macos") {
    &["Google Sans Code", "SF Mono", "Menlo", "Monaco"]
} else {
    &[
        "Google Sans Code",
        "JetBrains Mono",
        "Noto Sans Mono",
        "DejaVu Sans Mono",
    ]
};

fn pick_installed_font(candidates: &[&str], installed: &[String]) -> Option<SharedString> {
    candidates
        .iter()
        .find(|candidate| installed.iter().any(|name| name == *candidate))
        .map(|name| SharedString::from(*name))
}

fn resolved_font_families(cx: &App) -> (Option<SharedString>, Option<SharedString>) {
    static RESOLVED: OnceLock<(Option<SharedString>, Option<SharedString>)> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            let installed = cx.text_system().all_font_names();
            (
                pick_installed_font(UI_FONT_CANDIDATES, &installed),
                pick_installed_font(MONO_FONT_CANDIDATES, &installed),
            )
        })
        .clone()
}

pub fn apply(mode: ThemeMode, window: &mut Window, cx: &mut App) {
    let (ui_font, mono_font) = resolved_font_families(cx);
    Theme::change(mode, Some(window), cx);
    Theme::update(cx, |theme| {
        if let Some(family) = ui_font {
            theme.font_family = family;
        }
        if let Some(family) = mono_font {
            theme.mono_font_family = family;
        }
        theme.font_size = typography::REM_BASE;
        theme.mono_font_size = typography::MONO_BASE;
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    #[test]
    fn pick_installed_font_respects_priority_and_falls_back_cleanly() {
        let installed = vec![
            "Segoe UI".to_string(),
            "Consolas".to_string(),
            "Cascadia Mono".to_string(),
        ];
        assert_eq!(
            pick_installed_font(&["Google Sans", "Inter", "Segoe UI"], &installed),
            Some(SharedString::from("Segoe UI"))
        );
        assert_eq!(
            pick_installed_font(&["Google Sans Code", "Cascadia Mono", "Consolas"], &installed),
            Some(SharedString::from("Cascadia Mono"))
        );
        assert_eq!(pick_installed_font(&["Missing Font"], &installed), None);
    }

    #[test]
    fn typography_scale_matches_antigravity_hierarchy() {
        assert_eq!(typography::REM_BASE, px(16.));
        assert_eq!(typography::BODY, px(16.));
        assert_eq!(typography::USER_BUBBLE, typography::BODY);
        assert!(typography::COMPOSER >= px(15.));
        assert!(typography::META >= px(12.));
        assert!(typography::HEADING_1 > typography::HEADING_2);
        assert!(typography::HEADING_2 > typography::HEADING_3);
        assert!(typography::HEADING_3 > typography::BODY);
        assert!(typography::BODY > typography::SIDEBAR_ITEM);
        assert!(typography::SIDEBAR_ITEM >= typography::COMPACT_BODY);
        assert!(typography::COMPACT_BODY > typography::META);
        assert!(typography::CODE > typography::META);
    }
}
