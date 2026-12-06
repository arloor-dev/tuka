use crate::ui::preferences::{UiFontPreset, UiTextSmoothing};
use gpui::{App, FontFallbacks, Hsla, SharedString, TextRenderingMode, Window, rgb};
use gpui_component::{Theme, ThemeMode};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Antigravity-aligned typography scale (px), calibrated against side-by-side
/// Windows desktop rendering of Google Antigravity.
///
/// Keeps root `Theme::font_size` (`window.rem_size`) at `16px` so Tailwind-style
/// spacing utilities remain proportional while matching Antigravity's airy `16px`
/// prose, `14.5px` sidebar/header chrome, `14px` code/compact text, and `12.5px`
/// metadata.
pub mod typography {
    use gpui::{Pixels, Rems, px, rems};

    pub const REM_BASE_PX: f32 = 16.;
    pub const MONO_BASE_PX: f32 = 14.;

    pub fn scaled_rem_base(ui_scale_pct: u16) -> Pixels {
        let pct = crate::ui::preferences::normalize_ui_scale_pct(ui_scale_pct);
        px((REM_BASE_PX * (pct as f32 / 100.) * 2.).round() / 2.)
    }

    pub fn scaled_mono_base(ui_scale_pct: u16) -> Pixels {
        let pct = crate::ui::preferences::normalize_ui_scale_pct(ui_scale_pct);
        px((MONO_BASE_PX * (pct as f32 / 100.) * 2.).round() / 2.)
    }

    pub const WELCOME_TITLE: Rems = rems(26. / REM_BASE_PX);
    pub const PAGE_TITLE: Rems = rems(20. / REM_BASE_PX);
    pub const SECTION_TITLE: Rems = rems(16. / REM_BASE_PX);
    pub const CHAT_HEADER_TITLE: Rems = rems(14.5 / REM_BASE_PX);

    pub const BODY: Rems = rems(16. / REM_BASE_PX);
    pub const BODY_LINE_HEIGHT: Rems = rems(26. / REM_BASE_PX);
    pub const USER_BUBBLE: Rems = rems(16. / REM_BASE_PX);
    pub const USER_BUBBLE_LINE_HEIGHT: Rems = rems(25. / REM_BASE_PX);
    pub const COMPOSER: Rems = rems(15.5 / REM_BASE_PX);

    pub const HEADING_1: Rems = rems(22. / REM_BASE_PX);
    pub const HEADING_2: Rems = rems(19. / REM_BASE_PX);
    pub const HEADING_3: Rems = rems(17. / REM_BASE_PX);
    pub const HEADING_4: Rems = rems(16. / REM_BASE_PX);

    pub const COMPACT_BODY: Rems = rems(14. / REM_BASE_PX);
    pub const COMPACT_LINE_HEIGHT: Rems = rems(22. / REM_BASE_PX);
    pub const COMPACT_H1: Rems = rems(16.5 / REM_BASE_PX);
    pub const COMPACT_H2: Rems = rems(15. / REM_BASE_PX);
    pub const COMPACT_H3: Rems = rems(14. / REM_BASE_PX);

    pub const CODE: Rems = rems(14. / REM_BASE_PX);
    pub const CODE_LINE_HEIGHT: Rems = rems(21.5 / REM_BASE_PX);
    pub const TABLE_CELL: Rems = rems(14.5 / REM_BASE_PX);
    pub const TABLE_LINE_HEIGHT: Rems = rems(22. / REM_BASE_PX);
    pub const COMPACT_TABLE_CELL: Rems = rems(13. / REM_BASE_PX);
    pub const COMPACT_TABLE_LINE_HEIGHT: Rems = rems(19.5 / REM_BASE_PX);

    pub const SIDEBAR_ITEM: Rems = rems(14.5 / REM_BASE_PX);
    pub const SIDEBAR_SECTION: Rems = rems(13. / REM_BASE_PX);
    pub const CHROME_LABEL: Rems = rems(13.5 / REM_BASE_PX);
    pub const ACTIVITY_LABEL: Rems = rems(14. / REM_BASE_PX);
    pub const CARD_TITLE: Rems = rems(14.5 / REM_BASE_PX);
    pub const CARD_BODY: Rems = rems(13.5 / REM_BASE_PX);
    pub const CARD_BODY_LINE_HEIGHT: Rems = rems(21. / REM_BASE_PX);
    pub const ASSISTANT_NAME: Rems = rems(14. / REM_BASE_PX);
    pub const SETTINGS_TAB: Rems = rems(14. / REM_BASE_PX);
    pub const SETTINGS_LABEL: Rems = rems(13.5 / REM_BASE_PX);
    pub const META: Rems = rems(12.5 / REM_BASE_PX);
}

const UI_FONT_CANDIDATES: &[&str] = if cfg!(target_os = "windows") {
    &["Google Sans", "Inter", "Segoe UI Variable Text", "Segoe UI"]
} else if cfg!(target_os = "macos") {
    &["Google Sans"]
} else {
    &["Google Sans", "Inter", "Noto Sans"]
};

const SYSTEM_UI_FONT_CANDIDATES: &[&str] = if cfg!(target_os = "windows") {
    &["Segoe UI Variable Text", "Segoe UI"]
} else if cfg!(target_os = "macos") {
    &[]
} else {
    &["Noto Sans", "DejaVu Sans"]
};

const CJK_FONT_FALLBACK_CANDIDATES: &[&str] = if cfg!(target_os = "windows") {
    &[
        "HarmonyOS Sans SC",
        "HarmonyOS SansSC",
        "鸿蒙黑体",
        "PingFang SC",
        "MiSans",
        "Noto Sans SC",
        "Source Han Sans SC",
        "Microsoft YaHei UI",
    ]
} else if cfg!(target_os = "macos") {
    &[]
} else {
    &[
        "Noto Sans CJK SC",
        "Noto Sans SC",
        "Source Han Sans SC",
        "WenQuanYi Micro Hei",
    ]
};

const MISANS_CANDIDATES: &[&str] = &["MiSans"];
const HARMONY_CANDIDATES: &[&str] = &["HarmonyOS Sans SC", "HarmonyOS SansSC", "鸿蒙黑体"];
const NOTO_SC_CANDIDATES: &[&str] = &["Noto Sans SC", "Noto Sans CJK SC", "Source Han Sans SC"];
const SYSTEM_CJK_FALLBACK_CANDIDATES: &[&str] = if cfg!(target_os = "windows") {
    &["Microsoft YaHei UI"]
} else {
    &[]
};

const MONO_FONT_CANDIDATES: &[&str] = if cfg!(target_os = "windows") {
    &[
        "Google Sans Code",
        "JetBrains Mono",
        "Cascadia Mono",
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

fn pick_installed_fallbacks(candidates: &[&str], installed: &[String]) -> Option<FontFallbacks> {
    let matched: Vec<String> = candidates
        .iter()
        .filter(|candidate| installed.iter().any(|name| name == **candidate))
        .map(|name| (*name).to_string())
        .collect();
    if matched.is_empty() {
        None
    } else {
        Some(FontFallbacks::from_fonts(matched))
    }
}

const WINDOWS_DEFAULT_UI_CANDIDATES: &[&str] =
    &["Inter", "HarmonyOS Sans SC", "HarmonyOS SansSC", "鸿蒙黑体"];
const WINDOWS_DEFAULT_MONO_CANDIDATES: &[&str] = &[
    "JetBrains Mono",
    "Cascadia Mono",
    "SF Mono",
    "Menlo",
    "Consolas",
];

static SYSTEM_FONT_NAMES: OnceLock<Vec<String>> = OnceLock::new();
static ALL_FONT_NAMES: OnceLock<Vec<String>> = OnceLock::new();

fn candidate_bundled_font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            dirs.push(exe_dir.join("fonts"));
            #[cfg(target_os = "macos")]
            dirs.push(exe_dir.join("../Resources/fonts"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("target").join("bundle-tools").join("fonts"));
        dirs.push(
            cwd.join("desktop")
                .join("target")
                .join("bundle-tools")
                .join("fonts"),
        );
    }
    dirs
}

fn is_supported_bundled_font(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    if !matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc") {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    // Exclude ultra-light Inter weights so DirectWrite never maps regular UI digits to thin strokes.
    let lower = name.to_ascii_lowercase();
    !(lower.starts_with("inter-thin")
        || lower.starts_with("inter-extralight")
        || lower.starts_with("inter-light")
        || lower.starts_with("inter_18pt-thin")
        || lower.starts_with("inter_18pt-extralight")
        || lower.starts_with("inter_18pt-light"))
}

/// Load bundled UI fonts (`Inter`, `HarmonyOS Sans SC`, `JetBrains Mono`) from the packaged
/// `fonts/` directory (`<exe_dir>/fonts` on Windows, `Contents/Resources/fonts` on macOS) before
/// caching font lists. Windows uses them by default; macOS keeps native system typography by
/// default while allowing one-click comparison with the Windows default font stack.
pub fn init_bundled_fonts(cx: &App) {
    let system_fonts = cx.text_system().all_font_names();
    let _ = SYSTEM_FONT_NAMES.set(system_fonts.clone());

    for dir in candidate_bundled_font_dirs() {
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && is_supported_bundled_font(p))
            .collect();
        paths.sort();
        if paths.is_empty() {
            continue;
        }
        let mut blobs: Vec<Cow<'static, [u8]>> = Vec::with_capacity(paths.len());
        for path in paths {
            match std::fs::read(&path) {
                Ok(bytes) if !bytes.is_empty() => blobs.push(Cow::Owned(bytes)),
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "failed to read bundled font");
                }
            }
        }
        let count = blobs.len();
        if count > 0 {
            if let Err(err) = cx.text_system().add_fonts(blobs) {
                tracing::warn!(dir = %dir.display(), error = %err, "failed to register bundled fonts");
            } else {
                tracing::info!(dir = %dir.display(), count, "loaded bundled UI fonts");
                let _ = ALL_FONT_NAMES.set(cx.text_system().all_font_names());
                return;
            }
        }
    }

    let _ = ALL_FONT_NAMES.set(system_fonts);
}

fn system_font_names(cx: &App) -> &'static [String] {
    SYSTEM_FONT_NAMES
        .get_or_init(|| cx.text_system().all_font_names())
        .as_slice()
}

fn installed_font_names(cx: &App) -> &'static [String] {
    ALL_FONT_NAMES
        .get_or_init(|| cx.text_system().all_font_names())
        .as_slice()
}

fn resolve_preset_fonts(
    preset: UiFontPreset,
    system_fonts: &[String],
    all_fonts: &[String],
    is_windows: bool,
) -> (Option<SharedString>, Option<SharedString>, Option<FontFallbacks>) {
    let mono = pick_installed_font(MONO_FONT_CANDIDATES, all_fonts);

    // On Windows, GPUI DirectWrite looks up `FontFallbacks` only inside `system_font_collection`,
    // whereas primary `font_family` searches `custom_font_collection` (from `add_fonts`) first.
    // When HarmonyOS Sans SC is only present via our bundled `fonts/` (not installed in Windows),
    // use it directly as `font_family` so both Latin and CJK render cleanly without falling back
    // to Microsoft YaHei.
    if is_windows && matches!(preset, UiFontPreset::Auto | UiFontPreset::Harmony) {
        let system_has_harmony = pick_installed_font(HARMONY_CANDIDATES, system_fonts).is_some();
        if !system_has_harmony {
            if let Some(bundled_harmony) = pick_installed_font(HARMONY_CANDIDATES, all_fonts) {
                return (
                    Some(bundled_harmony),
                    mono,
                    pick_installed_fallbacks(SYSTEM_CJK_FALLBACK_CANDIDATES, system_fonts),
                );
            }
        }
    }

    let fallback_pool = if is_windows { system_fonts } else { all_fonts };
    match preset {
        UiFontPreset::Auto => (
            pick_installed_font(UI_FONT_CANDIDATES, all_fonts),
            mono,
            pick_installed_fallbacks(CJK_FONT_FALLBACK_CANDIDATES, fallback_pool),
        ),
        UiFontPreset::MiSans => (
            pick_installed_font(UI_FONT_CANDIDATES, all_fonts),
            mono,
            pick_installed_fallbacks(
                &[
                    "MiSans",
                    "PingFang SC",
                    "HarmonyOS Sans SC",
                    "HarmonyOS SansSC",
                    "鸿蒙黑体",
                    "Noto Sans SC",
                    "Microsoft YaHei UI",
                ],
                fallback_pool,
            ),
        ),
        UiFontPreset::Harmony => {
            if !is_windows {
                // On macOS / Linux, selecting Harmony mirrors the Windows default font stack
                // (`Inter` + `HarmonyOS Sans SC` + `JetBrains Mono`) for direct side-by-side comparison.
                return (
                    pick_installed_font(WINDOWS_DEFAULT_UI_CANDIDATES, all_fonts),
                    pick_installed_font(WINDOWS_DEFAULT_MONO_CANDIDATES, all_fonts),
                    pick_installed_fallbacks(
                        &[
                            "HarmonyOS Sans SC",
                            "HarmonyOS SansSC",
                            "鸿蒙黑体",
                            "PingFang SC",
                        ],
                        all_fonts,
                    ),
                );
            }
            (
                pick_installed_font(UI_FONT_CANDIDATES, all_fonts),
                mono,
                pick_installed_fallbacks(
                    &[
                        "HarmonyOS Sans SC",
                        "HarmonyOS SansSC",
                        "鸿蒙黑体",
                        "MiSans",
                        "PingFang SC",
                        "Noto Sans SC",
                        "Microsoft YaHei UI",
                    ],
                    fallback_pool,
                ),
            )
        }
        UiFontPreset::Noto => (
            pick_installed_font(UI_FONT_CANDIDATES, all_fonts),
            mono,
            pick_installed_fallbacks(
                &[
                    "Noto Sans SC",
                    "Noto Sans CJK SC",
                    "Source Han Sans SC",
                    "Microsoft YaHei UI",
                ],
                fallback_pool,
            ),
        ),
        UiFontPreset::System => (
            pick_installed_font(SYSTEM_UI_FONT_CANDIDATES, all_fonts),
            mono,
            pick_installed_fallbacks(SYSTEM_CJK_FALLBACK_CANDIDATES, fallback_pool),
        ),
    }
}

pub fn ui_font_preset_available(preset: UiFontPreset, cx: &App) -> bool {
    let installed = installed_font_names(cx);
    match preset {
        UiFontPreset::Auto | UiFontPreset::System => true,
        UiFontPreset::MiSans => pick_installed_font(MISANS_CANDIDATES, installed).is_some(),
        UiFontPreset::Harmony => pick_installed_font(HARMONY_CANDIDATES, installed).is_some(),
        UiFontPreset::Noto => pick_installed_font(NOTO_SC_CANDIDATES, installed).is_some(),
    }
}

pub fn ui_font_fallbacks(preset: UiFontPreset, cx: &App) -> Option<FontFallbacks> {
    resolve_preset_fonts(
        preset,
        system_font_names(cx),
        installed_font_names(cx),
        cfg!(target_os = "windows"),
    )
    .2
}

pub fn to_gpui_text_rendering_mode(smoothing: UiTextSmoothing) -> TextRenderingMode {
    match smoothing {
        UiTextSmoothing::Auto => TextRenderingMode::PlatformDefault,
        UiTextSmoothing::Grayscale => TextRenderingMode::Grayscale,
        UiTextSmoothing::Subpixel => TextRenderingMode::Subpixel,
    }
}

pub fn apply(
    mode: ThemeMode,
    ui_scale_pct: u16,
    ui_font_preset: UiFontPreset,
    ui_text_smoothing: UiTextSmoothing,
    window: &mut Window,
    cx: &mut App,
) {
    let (ui_font, mono_font, _) = resolve_preset_fonts(
        ui_font_preset,
        system_font_names(cx),
        installed_font_names(cx),
        cfg!(target_os = "windows"),
    );
    let rem_size = typography::scaled_rem_base(ui_scale_pct);
    let mono_size = typography::scaled_mono_base(ui_scale_pct);
    cx.set_text_rendering_mode(to_gpui_text_rendering_mode(ui_text_smoothing));
    Theme::change(mode, Some(window), cx);
    window.set_rem_size(rem_size);
    window.refresh();
    Theme::update(cx, |theme| {
        theme.font_family = ui_font.unwrap_or_else(|| SharedString::from(".SystemUIFont"));
        if let Some(family) = mono_font {
            theme.mono_font_family = family;
        }
        theme.font_size = rem_size;
        theme.mono_font_size = mono_size;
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
        c.muted_foreground = color(0x5c5952, 0x9095a3);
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
    rgb(if is_dark { 0x989eae } else { 0x59554d }).into()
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
    use gpui::{px, rems};

    #[test]
    fn pick_installed_font_respects_priority_and_falls_back_cleanly() {
        let installed = vec![
            "Segoe UI".to_string(),
            "Consolas".to_string(),
            "Cascadia Mono".to_string(),
        ];
        assert_eq!(
            pick_installed_font(
                &["Google Sans", "Inter", "Segoe UI Variable Text", "Segoe UI"],
                &installed
            ),
            Some(SharedString::from("Segoe UI"))
        );
        let with_win11 = vec![
            "Segoe UI".to_string(),
            "Segoe UI Variable Text".to_string(),
            "Noto Sans SC".to_string(),
        ];
        assert_eq!(
            pick_installed_font(
                &["Google Sans", "Inter", "Segoe UI Variable Text", "Segoe UI"],
                &with_win11
            ),
            Some(SharedString::from("Segoe UI Variable Text"))
        );
        assert_eq!(
            pick_installed_fallbacks(
                &["PingFang SC", "MiSans", "Noto Sans SC", "Microsoft YaHei UI"],
                &with_win11
            ),
            Some(FontFallbacks::from_fonts(vec!["Noto Sans SC".to_string()]))
        );
        assert_eq!(
            pick_installed_fallbacks(&["PingFang SC", "MiSans"], &installed),
            None
        );
        assert_eq!(
            pick_installed_font(&["Google Sans Code", "JetBrains Mono", "Cascadia Mono", "Consolas"], &installed),
            Some(SharedString::from("Cascadia Mono"))
        );
        let with_harmony = vec![
            "Inter".to_string(),
            "JetBrains Mono".to_string(),
            "MiSans".to_string(),
            "鸿蒙黑体".to_string(),
            "Noto Sans SC".to_string(),
        ];
        let (ui, mono, fallbacks) =
            resolve_preset_fonts(UiFontPreset::Harmony, &with_harmony, &with_harmony, true);
        assert_eq!(ui, Some(SharedString::from("Inter")));
        assert_eq!(mono, Some(SharedString::from("JetBrains Mono")));
        assert_eq!(
            fallbacks,
            Some(FontFallbacks::from_fonts(vec![
                "鸿蒙黑体".to_string(),
                "MiSans".to_string(),
                "Noto Sans SC".to_string(),
            ]))
        );
        // Clean Windows OS without system HarmonyOS: bundled HarmonyOS becomes primary UI font
        // so CJK never degrades to Microsoft YaHei.
        let clean_win_sys = vec![
            "Segoe UI".to_string(),
            "Microsoft YaHei UI".to_string(),
            "Consolas".to_string(),
        ];
        let clean_win_all = vec![
            "Segoe UI".to_string(),
            "Microsoft YaHei UI".to_string(),
            "Consolas".to_string(),
            "Inter".to_string(),
            "HarmonyOS Sans SC".to_string(),
            "JetBrains Mono".to_string(),
        ];
        let (ui_clean, mono_clean, fb_clean) =
            resolve_preset_fonts(UiFontPreset::Harmony, &clean_win_sys, &clean_win_all, true);
        assert_eq!(ui_clean, Some(SharedString::from("HarmonyOS Sans SC")));
        assert_eq!(mono_clean, Some(SharedString::from("JetBrains Mono")));
        assert_eq!(
            fb_clean,
            Some(FontFallbacks::from_fonts(vec![
                "Microsoft YaHei UI".to_string()
            ]))
        );
        // macOS comparison toggle: Harmony switches to Windows default (`Inter` + `HarmonyOS Sans SC` + `JetBrains Mono`)
        // while Auto keeps native `.SystemUIFont` (`None`) + `SF Mono`.
        let mac_fonts = vec![
            "PingFang SC".to_string(),
            "SF Mono".to_string(),
            "Inter".to_string(),
            "HarmonyOS Sans SC".to_string(),
            "JetBrains Mono".to_string(),
        ];
        let (mac_win_ui, mac_win_mono, mac_win_fb) =
            resolve_preset_fonts(UiFontPreset::Harmony, &mac_fonts, &mac_fonts, false);
        assert_eq!(mac_win_ui, Some(SharedString::from("Inter")));
        assert_eq!(mac_win_mono, Some(SharedString::from("JetBrains Mono")));
        assert_eq!(
            mac_win_fb,
            Some(FontFallbacks::from_fonts(vec![
                "HarmonyOS Sans SC".to_string(),
                "PingFang SC".to_string(),
            ]))
        );
        assert_eq!(pick_installed_font(&["Missing Font"], &installed), None);
    }

    #[test]
    fn typography_scale_matches_antigravity_hierarchy() {
        assert_eq!(typography::scaled_rem_base(100), px(16.));
        assert_eq!(typography::scaled_rem_base(110), px(17.5));
        assert_eq!(typography::scaled_mono_base(100), px(14.));
        assert_eq!(typography::BODY, rems(1.));
        assert_eq!(typography::USER_BUBBLE, typography::BODY);
        assert!(typography::COMPOSER.0 >= 15. / 16.);
        assert!(typography::META.0 >= 12. / 16.);
        assert!(typography::HEADING_1.0 > typography::HEADING_2.0);
        assert!(typography::HEADING_2.0 > typography::HEADING_3.0);
        assert!(typography::HEADING_3.0 > typography::BODY.0);
        assert!(typography::BODY.0 > typography::SIDEBAR_ITEM.0);
        assert!(typography::SIDEBAR_ITEM.0 >= typography::COMPACT_BODY.0);
        assert!(typography::COMPACT_BODY.0 > typography::META.0);
        assert!(typography::CODE.0 > typography::META.0);
    }
}
