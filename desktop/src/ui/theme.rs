use crate::ui::preferences::{UiFontPreset, UiTextSmoothing};
use gpui::{App, FontFallbacks, Hsla, SharedString, TextRenderingMode, Window, rgb};
use gpui_component::{Theme, ThemeMode};
#[cfg(target_os = "windows")]
use std::borrow::Cow;
use std::path::Path;
#[cfg(any(windows, target_os = "macos"))]
use std::path::PathBuf;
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
    pub fn prose_weight(cx: &gpui::App) -> Option<gpui::FontWeight> {
        super::uses_honor_fonts(cx).then_some(gpui::FontWeight::LIGHT)
    }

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

const WINDOWS_UI_FONT_CANDIDATES: &[&str] = &["Inter", "Segoe UI Variable Text", "Segoe UI"];
const HARMONY_CANDIDATES: &[&str] = &["HarmonyOS Sans SC", "HarmonyOS SansSC", "鸿蒙黑体"];
const WINDOWS_CJK_FALLBACK_CANDIDATES: &[&str] = &[
    "HarmonyOS Sans SC",
    "HarmonyOS SansSC",
    "鸿蒙黑体",
    "Microsoft YaHei UI",
];
const WINDOWS_SYSTEM_CJK_FALLBACK_CANDIDATES: &[&str] = &["Microsoft YaHei UI"];
const WINDOWS_MONO_FONT_CANDIDATES: &[&str] = &[
    "JetBrains Mono",
    "Cascadia Mono",
    "Cascadia Code",
    "Consolas",
];

const MACOS_MONO_FONT_CANDIDATES: &[&str] = &["SF Mono", "Menlo", "Monaco"];
const HONOR_CANDIDATES: &[&str] = &["HONOR Sans CN", "荣耀黑体"];

const LINUX_UI_FONT_CANDIDATES: &[&str] = &["Inter", "Noto Sans", "DejaVu Sans"];
const LINUX_CJK_FALLBACK_CANDIDATES: &[&str] = &[
    "Noto Sans CJK SC",
    "Noto Sans SC",
    "Source Han Sans SC",
    "WenQuanYi Micro Hei",
];
const LINUX_MONO_FONT_CANDIDATES: &[&str] =
    &["JetBrains Mono", "Noto Sans Mono", "DejaVu Sans Mono"];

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

static SYSTEM_FONT_NAMES: OnceLock<Vec<String>> = OnceLock::new();
#[cfg(not(target_os = "macos"))]
static ALL_FONT_NAMES: OnceLock<Vec<String>> = OnceLock::new();

#[cfg(target_os = "windows")]
fn candidate_bundled_font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            dirs.push(exe_dir.join("fonts"));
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

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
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

/// Check against the original system snapshot so registering Regular doesn't skip the other weights.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn should_load_bundled_font(path: &Path, system_fonts: &[String]) -> bool {
    if !is_supported_bundled_font(path) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    let family_candidates: Option<&[&str]> = if lower.starts_with("harmonyos") {
        Some(HARMONY_CANDIDATES)
    } else if lower.starts_with("inter") {
        Some(&["Inter"])
    } else if lower.starts_with("jetbrainsmono") || lower.starts_with("jetbrains_mono") {
        Some(&["JetBrains Mono"])
    } else {
        None
    };

    match family_candidates {
        Some(candidates) => pick_installed_font(candidates, system_fonts).is_none(),
        None => true,
    }
}

/// Load bundled UI fonts (`Inter`, `HarmonyOS Sans SC`, `JetBrains Mono`) from the packaged
/// `<exe_dir>/fonts` directory on Windows, skipping any font family already installed in the
/// system font collection so DirectWrite does not duplicate ~25+ MB of TTF blobs in private RAM.
#[cfg(target_os = "windows")]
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
        let mut all_supported = 0usize;
        let mut paths: Vec<PathBuf> = Vec::new();
        for path in entries.filter_map(|e| e.ok().map(|e| e.path())) {
            if !path.is_file() || !is_supported_bundled_font(&path) {
                continue;
            }
            all_supported += 1;
            if should_load_bundled_font(&path, &system_fonts) {
                paths.push(path);
            }
        }
        if all_supported == 0 {
            continue;
        }
        if paths.is_empty() {
            tracing::info!(
                dir = %dir.display(),
                "all bundled font families already installed in system fonts; skipping in-memory font load"
            );
            let _ = ALL_FONT_NAMES.set(system_fonts);
            return;
        }
        paths.sort();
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
                tracing::info!(dir = %dir.display(), count, "loaded missing bundled UI fonts");
                let _ = ALL_FONT_NAMES.set(cx.text_system().all_font_names());
                return;
            }
        }
    }

    let _ = ALL_FONT_NAMES.set(system_fonts);
}

#[cfg(not(target_os = "windows"))]
pub fn init_bundled_fonts(cx: &App) {
    system_font_names(cx);
}

#[cfg(target_os = "macos")]
fn macos_font_dir(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    if dir.ends_with("MacOS") {
        Some(dir.parent()?.join("Resources/fonts"))
    } else {
        // cargo run: desktop/target/{debug,release}/tuka
        Some(dir.parent()?.join("bundle-tools/fonts"))
    }
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct RegisteredMacFonts {
    presets: Vec<UiFontPreset>,
    names: Vec<String>,
}

#[cfg(target_os = "macos")]
impl gpui::Global for RegisteredMacFonts {}

/// Register file URLs for this process only. CoreText resolves individual faces, so an
/// installed Regular must not prevent us from supplying the other weights in that family.
#[cfg(target_os = "macos")]
fn register_macos_fonts(cx: &mut App, preset: UiFontPreset) {
    use objc2_core_foundation::CFURL;
    use objc2_core_text::{CTFontManagerRegisterFontsForURL, CTFontManagerScope};

    let cjk_prefix = match preset {
        UiFontPreset::System => return,
        UiFontPreset::Harmony => "HarmonyOS_SansSC_",
        UiFontPreset::Honor => "HONORSansCN-",
    };
    let previous = cx.try_global::<RegisteredMacFonts>();
    if previous.is_some_and(|fonts| fonts.presets.contains(&preset)) {
        return;
    }
    system_font_names(cx);
    let mut presets = previous
        .map(|fonts| fonts.presets.clone())
        .unwrap_or_default();
    let dir = std::env::current_exe()
        .ok()
        .and_then(|exe| macos_font_dir(&exe));
    if let Some(entries) = dir.as_ref().and_then(|dir| std::fs::read_dir(dir).ok()) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            // GPUI caches family members on first use. Include Inter Light even if
            // Harmony is selected first, otherwise switching to Honor can clamp 300 to 400.
            let shared = presets.is_empty()
                && (name.starts_with("Inter-") || name.starts_with("JetBrainsMono-"));
            if !name.ends_with(".ttf")
                || !(shared || name.starts_with(cjk_prefix))
                || !path.is_file()
            {
                continue;
            }
            let Some(url) = CFURL::from_file_path(&path) else {
                continue;
            };
            // SAFETY: the URL lives through the call and the optional error pointer is null.
            if !unsafe {
                CTFontManagerRegisterFontsForURL(
                    &url,
                    CTFontManagerScope::Process,
                    std::ptr::null_mut(),
                )
            } {
                tracing::debug!(path = %path.display(), "font already installed or registration failed");
            }
        }
    } else {
        tracing::warn!(?dir, "bundled UI fonts not found; using installed fonts");
    }
    presets.push(preset);
    cx.set_global(RegisteredMacFonts {
        presets,
        names: cx.text_system().all_font_names(),
    });
}

fn system_font_names(cx: &App) -> &'static [String] {
    SYSTEM_FONT_NAMES
        .get_or_init(|| cx.text_system().all_font_names())
        .as_slice()
}

pub(super) fn installed_font_names(cx: &App) -> &[String] {
    #[cfg(target_os = "macos")]
    let names = cx
        .try_global::<RegisteredMacFonts>()
        .map(|fonts| &fonts.names);
    #[cfg(not(target_os = "macos"))]
    let names = ALL_FONT_NAMES.get();
    names
        .map(Vec::as_slice)
        .unwrap_or_else(|| system_font_names(cx))
}

fn resolve_default_fonts(
    system_fonts: &[String],
    all_fonts: &[String],
    is_windows: bool,
    macos_preset: Option<UiFontPreset>,
) -> (
    Option<SharedString>,
    Option<SharedString>,
    Option<FontFallbacks>,
) {
    if let Some(preset) = macos_preset {
        let mono = pick_installed_font(MACOS_MONO_FONT_CANDIDATES, system_fonts);
        let cjk = match preset {
            UiFontPreset::System => return (None, mono, None),
            UiFontPreset::Harmony => HARMONY_CANDIDATES,
            UiFontPreset::Honor => HONOR_CANDIDATES,
        };
        return (
            pick_installed_font(&["Inter"], all_fonts),
            pick_installed_font(&["JetBrains Mono"], all_fonts).or(mono),
            pick_installed_fallbacks(cjk, all_fonts),
        );
    }

    if is_windows {
        let mono = pick_installed_font(WINDOWS_MONO_FONT_CANDIDATES, all_fonts);
        // On Windows, GPUI DirectWrite looks up `FontFallbacks` only inside `system_font_collection`,
        // whereas primary `font_family` searches `custom_font_collection` (from `add_fonts`) first.
        // When HarmonyOS Sans SC is only present via our bundled `fonts/` (not installed in Windows),
        // use it directly as `font_family` so both Latin and CJK render cleanly without falling back
        // to Microsoft YaHei.
        let system_has_harmony = pick_installed_font(HARMONY_CANDIDATES, system_fonts).is_some();
        if !system_has_harmony
            && let Some(bundled_harmony) = pick_installed_font(HARMONY_CANDIDATES, all_fonts)
        {
            return (
                Some(bundled_harmony),
                mono,
                pick_installed_fallbacks(WINDOWS_SYSTEM_CJK_FALLBACK_CANDIDATES, system_fonts),
            );
        }
        return (
            pick_installed_font(WINDOWS_UI_FONT_CANDIDATES, all_fonts),
            mono,
            pick_installed_fallbacks(WINDOWS_CJK_FALLBACK_CANDIDATES, system_fonts),
        );
    }

    (
        pick_installed_font(LINUX_UI_FONT_CANDIDATES, all_fonts),
        pick_installed_font(LINUX_MONO_FONT_CANDIDATES, all_fonts),
        pick_installed_fallbacks(LINUX_CJK_FALLBACK_CANDIDATES, all_fonts),
    )
}

struct UiFonts {
    fallbacks: Option<FontFallbacks>,
    honor: bool,
}
impl gpui::Global for UiFonts {}

pub fn ui_font_fallbacks(cx: &App) -> Option<FontFallbacks> {
    cx.try_global::<UiFonts>()
        .and_then(|fonts| fonts.fallbacks.clone())
}

pub(super) fn uses_honor_fonts(cx: &App) -> bool {
    cx.try_global::<UiFonts>().is_some_and(|fonts| fonts.honor)
}

pub fn to_gpui_text_rendering_mode(smoothing: UiTextSmoothing) -> TextRenderingMode {
    match smoothing {
        UiTextSmoothing::Auto => TextRenderingMode::PlatformDefault,
        UiTextSmoothing::Grayscale => TextRenderingMode::Grayscale,
        UiTextSmoothing::Subpixel => TextRenderingMode::Subpixel,
    }
}

// Brand violet link palette, tuned per mode so links stay clearly interactive
// against both the warm off-white canvas and the near-black dark canvas.
const LINK_LIGHT: u32 = 0x5b49ce;
const LINK_LIGHT_HOVER: u32 = 0x4536b3;
const LINK_LIGHT_ACTIVE: u32 = 0x3b2d9e;
const LINK_DARK: u32 = 0xbcaeff;
const LINK_DARK_HOVER: u32 = 0xd3cbff;
const LINK_DARK_ACTIVE: u32 = 0xa898ff;

// Semantic warning (warm amber) and info (sky) palettes calibrated to maintain
// WCAG AA contrast (>= 4.5:1) on both light (#ffffff / #f3f2ee) and dark
// (#17181c / #1e2026 / #111215) surfaces, replacing gpui-component's low-contrast
// default light yellow-500 (#eab308) and cyan-500 (#06b6d4).
const WARNING_LIGHT: u32 = 0xad4e08;
const WARNING_LIGHT_HOVER: u32 = 0x92400e;
const WARNING_LIGHT_ACTIVE: u32 = 0x78350f;
const WARNING_DARK: u32 = 0xfbbf24;
const WARNING_DARK_HOVER: u32 = 0xfcd34d;
const WARNING_DARK_ACTIVE: u32 = 0xf59e0b;

const INFO_LIGHT: u32 = 0x0369a1;
const INFO_LIGHT_HOVER: u32 = 0x075985;
const INFO_LIGHT_ACTIVE: u32 = 0x0c4a6e;
const INFO_DARK: u32 = 0x38bdf8;
const INFO_DARK_HOVER: u32 = 0x7dd3fc;
const INFO_DARK_ACTIVE: u32 = 0x0ea5e9;

// Dedicated sidebar source-badge palettes (scheduled task & Feishu) with crisp
// borders and strong foreground contrast against both active card and sidebar fills.
const SCHEDULE_BADGE_LIGHT_BG: u32 = 0xfdebc4;
const SCHEDULE_BADGE_LIGHT_BORDER: u32 = 0xd99b38;
const SCHEDULE_BADGE_LIGHT_FG: u32 = 0x8f3f09;
const SCHEDULE_BADGE_DARK_BG: u32 = 0x3b2a10;
const SCHEDULE_BADGE_DARK_BORDER: u32 = 0x8c6320;
const SCHEDULE_BADGE_DARK_FG: u32 = 0xfcd34d;

const FEISHU_BADGE_LIGHT_BG: u32 = 0xe0f2fe;
const FEISHU_BADGE_LIGHT_BORDER: u32 = 0x6dbce6;
const FEISHU_BADGE_LIGHT_FG: u32 = 0x0369a1;
const FEISHU_BADGE_DARK_BG: u32 = 0x122d42;
const FEISHU_BADGE_DARK_BORDER: u32 = 0x2a6691;
const FEISHU_BADGE_DARK_FG: u32 = 0x7dd3fc;

const WEIXIN_BADGE_LIGHT_BG: u32 = 0xdcfce7;
const WEIXIN_BADGE_LIGHT_BORDER: u32 = 0x22c55e;
const WEIXIN_BADGE_LIGHT_FG: u32 = 0x166534;
const WEIXIN_BADGE_DARK_BG: u32 = 0x112b1b;
const WEIXIN_BADGE_DARK_BORDER: u32 = 0x1e6b3a;
const WEIXIN_BADGE_DARK_FG: u32 = 0x86efac;

pub fn apply(
    mode: ThemeMode,
    ui_scale_pct: u16,
    ui_font_preset: UiFontPreset,
    ui_text_smoothing: UiTextSmoothing,
    window: &mut Window,
    cx: &mut App,
) {
    #[cfg(target_os = "macos")]
    register_macos_fonts(cx, ui_font_preset);
    let (ui_font, mono_font, fallbacks) = resolve_default_fonts(
        system_font_names(cx),
        installed_font_names(cx),
        cfg!(target_os = "windows"),
        cfg!(target_os = "macos").then_some(ui_font_preset),
    );
    cx.set_global(UiFonts {
        honor: cfg!(target_os = "macos")
            && ui_font_preset == UiFontPreset::Honor
            && fallbacks.is_some(),
        fallbacks,
    });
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
        // gpui-component falls back to `primary` (near-black/white) when `link` is
        // unset, which made prose links indistinguishable from body text.
        c.link = color(LINK_LIGHT, LINK_DARK);
        c.link_hover = color(LINK_LIGHT_HOVER, LINK_DARK_HOVER);
        c.link_active = color(LINK_LIGHT_ACTIVE, LINK_DARK_ACTIVE);
        c.warning = color(WARNING_LIGHT, WARNING_DARK);
        c.warning_hover = color(WARNING_LIGHT_HOVER, WARNING_DARK_HOVER);
        c.warning_active = color(WARNING_LIGHT_ACTIVE, WARNING_DARK_ACTIVE);
        c.warning_foreground = color(0xffffff, 0x111214);
        c.info = color(INFO_LIGHT, INFO_DARK);
        c.info_hover = color(INFO_LIGHT_HOVER, INFO_DARK_HOVER);
        c.info_active = color(INFO_LIGHT_ACTIVE, INFO_DARK_ACTIVE);
        c.info_foreground = color(0xffffff, 0x111214);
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

/// High-contrast surface, border, and foreground colors for compact icon badges.
#[derive(Clone, Copy, Debug)]
pub struct BadgeColors {
    pub bg: Hsla,
    pub border: Hsla,
    pub fg: Hsla,
}

/// Sidebar badge palette for scheduled-task sessions (`source == "schedule"`).
pub fn schedule_badge_colors(is_dark: bool) -> BadgeColors {
    if is_dark {
        BadgeColors {
            bg: rgb(SCHEDULE_BADGE_DARK_BG).into(),
            border: rgb(SCHEDULE_BADGE_DARK_BORDER).into(),
            fg: rgb(SCHEDULE_BADGE_DARK_FG).into(),
        }
    } else {
        BadgeColors {
            bg: rgb(SCHEDULE_BADGE_LIGHT_BG).into(),
            border: rgb(SCHEDULE_BADGE_LIGHT_BORDER).into(),
            fg: rgb(SCHEDULE_BADGE_LIGHT_FG).into(),
        }
    }
}

/// Sidebar badge palette for Feishu-origin sessions (`source == "feishu"`).
pub fn feishu_badge_colors(is_dark: bool) -> BadgeColors {
    if is_dark {
        BadgeColors {
            bg: rgb(FEISHU_BADGE_DARK_BG).into(),
            border: rgb(FEISHU_BADGE_DARK_BORDER).into(),
            fg: rgb(FEISHU_BADGE_DARK_FG).into(),
        }
    } else {
        BadgeColors {
            bg: rgb(FEISHU_BADGE_LIGHT_BG).into(),
            border: rgb(FEISHU_BADGE_LIGHT_BORDER).into(),
            fg: rgb(FEISHU_BADGE_LIGHT_FG).into(),
        }
    }
}

/// Sidebar badge palette for Weixin-origin sessions (`source == "weixin"`).
pub fn weixin_badge_colors(is_dark: bool) -> BadgeColors {
    if is_dark {
        BadgeColors {
            bg: rgb(WEIXIN_BADGE_DARK_BG).into(),
            border: rgb(WEIXIN_BADGE_DARK_BORDER).into(),
            fg: rgb(WEIXIN_BADGE_DARK_FG).into(),
        }
    } else {
        BadgeColors {
            bg: rgb(WEIXIN_BADGE_LIGHT_BG).into(),
            border: rgb(WEIXIN_BADGE_LIGHT_BORDER).into(),
            fg: rgb(WEIXIN_BADGE_LIGHT_FG).into(),
        }
    }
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
            "Microsoft YaHei UI".to_string(),
        ];
        assert_eq!(
            pick_installed_font(
                &["Inter", "Segoe UI Variable Text", "Segoe UI"],
                &with_win11
            ),
            Some(SharedString::from("Segoe UI Variable Text"))
        );
        assert_eq!(
            pick_installed_fallbacks(&["HarmonyOS Sans SC", "Microsoft YaHei UI"], &with_win11),
            Some(FontFallbacks::from_fonts(vec![
                "Microsoft YaHei UI".to_string()
            ]))
        );
        assert_eq!(
            pick_installed_fallbacks(&["HarmonyOS Sans SC"], &installed),
            None
        );
        assert_eq!(
            pick_installed_font(&["JetBrains Mono", "Cascadia Mono", "Consolas"], &installed),
            Some(SharedString::from("Cascadia Mono"))
        );
        let with_harmony = vec![
            "Inter".to_string(),
            "JetBrains Mono".to_string(),
            "鸿蒙黑体".to_string(),
            "Microsoft YaHei UI".to_string(),
        ];
        let (ui, mono, fallbacks) = resolve_default_fonts(&with_harmony, &with_harmony, true, None);
        assert_eq!(ui, Some(SharedString::from("Inter")));
        assert_eq!(mono, Some(SharedString::from("JetBrains Mono")));
        assert_eq!(
            fallbacks,
            Some(FontFallbacks::from_fonts(vec![
                "鸿蒙黑体".to_string(),
                "Microsoft YaHei UI".to_string(),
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
            resolve_default_fonts(&clean_win_sys, &clean_win_all, true, None);
        assert_eq!(ui_clean, Some(SharedString::from("HarmonyOS Sans SC")));
        assert_eq!(mono_clean, Some(SharedString::from("JetBrains Mono")));
        assert_eq!(
            fb_clean,
            Some(FontFallbacks::from_fonts(vec![
                "Microsoft YaHei UI".to_string()
            ]))
        );
        // Switching back to System must ignore even previously registered fonts.
        let mac_fonts = vec![
            "PingFang SC".to_string(),
            "SF Mono".to_string(),
            "Inter".to_string(),
            "HarmonyOS Sans SC".to_string(),
            "JetBrains Mono".to_string(),
            "HONOR Sans CN".to_string(),
        ];
        let (mac_ui, mac_mono, mac_fb) = resolve_default_fonts(
            &mac_fonts[..2],
            &mac_fonts,
            false,
            Some(UiFontPreset::System),
        );
        assert_eq!(mac_ui, None);
        assert_eq!(mac_mono, Some(SharedString::from("SF Mono")));
        assert_eq!(mac_fb, None);
        let harmony = Some(UiFontPreset::Harmony);
        let (ui, mono, fb) = resolve_default_fonts(&mac_fonts[..2], &mac_fonts, false, harmony);
        assert_eq!(ui.as_deref(), Some("Inter"));
        assert_eq!(mono.as_deref(), Some("JetBrains Mono"));
        assert_eq!(
            fb,
            Some(FontFallbacks::from_fonts(vec!["HarmonyOS Sans SC".into()]))
        );
        let honor = Some(UiFontPreset::Honor);
        let (ui, mono, fb) = resolve_default_fonts(&mac_fonts[..2], &mac_fonts, false, honor);
        assert_eq!(ui.as_deref(), Some("Inter"));
        assert_eq!(mono.as_deref(), Some("JetBrains Mono"));
        assert_eq!(
            fb,
            Some(FontFallbacks::from_fonts(vec!["HONOR Sans CN".into()]))
        );
        assert_eq!(
            resolve_default_fonts(&mac_fonts[..2], &mac_fonts[..5], false, honor).2,
            None
        );
        assert_eq!(
            resolve_default_fonts(&mac_fonts[..2], &mac_fonts[..2], false, harmony),
            (mac_ui, mac_mono, mac_fb)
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
        const {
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

    #[test]
    fn bundled_fonts_skip_families_already_installed_on_windows() {
        let clean_sys = vec![
            "Segoe UI".to_string(),
            "Microsoft YaHei UI".to_string(),
            "Consolas".to_string(),
        ];
        assert!(should_load_bundled_font(
            Path::new("Inter-Regular.ttf"),
            &clean_sys
        ));
        assert!(!should_load_bundled_font(
            Path::new("Inter-Light.ttf"),
            &clean_sys
        ));
        assert!(should_load_bundled_font(
            Path::new("HarmonyOS_SansSC_Regular.ttf"),
            &clean_sys
        ));
        assert!(should_load_bundled_font(
            Path::new("JetBrainsMono-Regular.ttf"),
            &clean_sys
        ));

        // If HarmonyOS is installed in system fonts (under Chinese or English name), skip all
        // bundled HarmonyOS TTFs (~25 MB) while still loading missing Inter & JetBrains Mono.
        let with_harmony = vec![
            "Segoe UI".to_string(),
            "鸿蒙黑体".to_string(),
            "Consolas".to_string(),
        ];
        assert!(!should_load_bundled_font(
            Path::new("HarmonyOS_SansSC_Regular.ttf"),
            &with_harmony
        ));
        assert!(!should_load_bundled_font(
            Path::new("HarmonyOS_SansSC_Bold.ttf"),
            &with_harmony
        ));
        assert!(should_load_bundled_font(
            Path::new("Inter-Regular.ttf"),
            &with_harmony
        ));
        assert!(should_load_bundled_font(
            Path::new("JetBrainsMono-Regular.ttf"),
            &with_harmony
        ));

        // When all three families are already installed, skip every bundled TTF.
        let all_installed = vec![
            "Inter".to_string(),
            "HarmonyOS Sans SC".to_string(),
            "JetBrains Mono".to_string(),
        ];
        assert!(!should_load_bundled_font(
            Path::new("Inter-Regular.ttf"),
            &all_installed
        ));
        assert!(!should_load_bundled_font(
            Path::new("HarmonyOS_SansSC_Medium.ttf"),
            &all_installed
        ));
        assert!(!should_load_bundled_font(
            Path::new("JetBrainsMono-Bold.ttf"),
            &all_installed
        ));
    }

    #[test]
    fn link_palette_is_readable_and_distinct_in_both_modes() {
        fn contrast_ratio(a: u32, b: u32) -> f32 {
            fn channel(value: u32) -> f32 {
                let srgb = value as f32 / 255.0;
                if srgb <= 0.04045 {
                    srgb / 12.92
                } else {
                    ((srgb + 0.055) / 1.055).powf(2.4)
                }
            }
            let luminance = |color: u32| {
                0.2126 * channel((color >> 16) & 0xff)
                    + 0.7152 * channel((color >> 8) & 0xff)
                    + 0.0722 * channel(color & 0xff)
            };
            let (l1, l2) = (luminance(a), luminance(b));
            let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
            (hi + 0.05) / (lo + 0.05)
        }

        // Link/hover/active must stay at WCAG AA text contrast on each canvas.
        for (fg, bg, label) in [
            (LINK_LIGHT, 0xffffff, "light link"),
            (LINK_LIGHT_HOVER, 0xffffff, "light link hover"),
            (LINK_LIGHT_ACTIVE, 0xffffff, "light link active"),
            (LINK_DARK, 0x17181c, "dark link"),
            (LINK_DARK_HOVER, 0x17181c, "dark link hover"),
            (LINK_DARK_ACTIVE, 0x17181c, "dark link active"),
        ] {
            assert!(
                contrast_ratio(fg, bg) >= 4.5,
                "{label} has insufficient contrast against its canvas"
            );
        }

        // Regression guard: `link` used to inherit `primary`, making links look
        // like plain body text. Keep a visible difference from the prose color.
        assert!(contrast_ratio(LINK_LIGHT, 0x1b1a17) >= 1.5);
        assert!(contrast_ratio(LINK_DARK, 0xeeeff3) >= 1.5);
    }

    #[test]
    fn semantic_and_source_badge_palettes_meet_contrast_in_both_modes() {
        fn contrast_ratio(a: u32, b: u32) -> f32 {
            fn channel(value: u32) -> f32 {
                let srgb = value as f32 / 255.0;
                if srgb <= 0.04045 {
                    srgb / 12.92
                } else {
                    ((srgb + 0.055) / 1.055).powf(2.4)
                }
            }
            let luminance = |color: u32| {
                0.2126 * channel((color >> 16) & 0xff)
                    + 0.7152 * channel((color >> 8) & 0xff)
                    + 0.0722 * channel(color & 0xff)
            };
            let (l1, l2) = (luminance(a), luminance(b));
            let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
            (hi + 0.05) / (lo + 0.05)
        }

        // Semantic warning/info tokens must meet WCAG AA text contrast on both
        // active card (`popover`) and `sidebar` surfaces in light and dark mode.
        for (fg, bg, label) in [
            (WARNING_LIGHT, 0xffffff, "light warning on popover"),
            (WARNING_LIGHT, 0xf3f2ee, "light warning on sidebar"),
            (WARNING_DARK, 0x1e2026, "dark warning on popover"),
            (WARNING_DARK, 0x111215, "dark warning on sidebar"),
            (INFO_LIGHT, 0xffffff, "light info on popover"),
            (INFO_LIGHT, 0xf3f2ee, "light info on sidebar"),
            (INFO_DARK, 0x1e2026, "dark info on popover"),
            (INFO_DARK, 0x111215, "dark info on sidebar"),
        ] {
            assert!(
                contrast_ratio(fg, bg) >= 4.5,
                "{label} contrast too low: {:.2}",
                contrast_ratio(fg, bg)
            );
        }

        // Source badges (scheduled task & Feishu) must keep crisp icon readability
        // on their badge fills and clear border separation on active/inactive rows.
        for (fg, bg, min_ratio, label) in [
            (
                SCHEDULE_BADGE_LIGHT_FG,
                SCHEDULE_BADGE_LIGHT_BG,
                5.5,
                "light schedule badge icon",
            ),
            (
                SCHEDULE_BADGE_DARK_FG,
                SCHEDULE_BADGE_DARK_BG,
                7.0,
                "dark schedule badge icon",
            ),
            (
                FEISHU_BADGE_LIGHT_FG,
                FEISHU_BADGE_LIGHT_BG,
                4.5,
                "light feishu badge icon",
            ),
            (
                FEISHU_BADGE_DARK_FG,
                FEISHU_BADGE_DARK_BG,
                7.0,
                "dark feishu badge icon",
            ),
            (
                WEIXIN_BADGE_LIGHT_FG,
                WEIXIN_BADGE_LIGHT_BG,
                4.5,
                "light weixin badge icon",
            ),
            (
                WEIXIN_BADGE_DARK_FG,
                WEIXIN_BADGE_DARK_BG,
                7.0,
                "dark weixin badge icon",
            ),
        ] {
            assert!(
                contrast_ratio(fg, bg) >= min_ratio,
                "{label} contrast too low: {:.2}",
                contrast_ratio(fg, bg)
            );
        }

        for (border, surface, min_ratio, label) in [
            (
                SCHEDULE_BADGE_LIGHT_BORDER,
                0xffffff,
                2.0,
                "light schedule border vs white card",
            ),
            (
                SCHEDULE_BADGE_LIGHT_BORDER,
                0xf3f2ee,
                2.0,
                "light schedule border vs sidebar",
            ),
            (
                SCHEDULE_BADGE_DARK_BORDER,
                0x1e2026,
                2.5,
                "dark schedule border vs dark card",
            ),
            (
                SCHEDULE_BADGE_DARK_BORDER,
                0x111215,
                3.0,
                "dark schedule border vs dark sidebar",
            ),
            (
                FEISHU_BADGE_LIGHT_BORDER,
                0xffffff,
                1.8,
                "light feishu border vs white card",
            ),
            (
                FEISHU_BADGE_DARK_BORDER,
                0x1e2026,
                2.2,
                "dark feishu border vs dark card",
            ),
            (
                WEIXIN_BADGE_LIGHT_BORDER,
                0xffffff,
                1.8,
                "light weixin border vs white card",
            ),
            (
                WEIXIN_BADGE_DARK_BORDER,
                0x1e2026,
                2.2,
                "dark weixin border vs dark card",
            ),
        ] {
            assert!(
                contrast_ratio(border, surface) >= min_ratio,
                "{label} contrast too low: {:.2}",
                contrast_ratio(border, surface)
            );
        }
    }
}
