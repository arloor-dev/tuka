use gpui::{App, Bounds, Pixels, WindowBounds, point, px, size};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const DEFAULT_UI_SCALE_PCT: u16 = 100;
pub const MIN_UI_SCALE_PCT: u16 = 85;
pub const MAX_UI_SCALE_PCT: u16 = 130;
pub const UI_SCALE_PRESETS: &[u16] = &[95, 100, 105, 110, 115];

pub const DEFAULT_UI_FONT_PRESET: UiFontPreset = if cfg!(target_os = "windows") {
    UiFontPreset::Harmony
} else {
    UiFontPreset::Auto
};

pub const DEFAULT_UI_TEXT_SMOOTHING: UiTextSmoothing = if cfg!(target_os = "windows") {
    UiTextSmoothing::Grayscale
} else {
    UiTextSmoothing::Auto
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiFontPreset {
    Auto,
    MiSans,
    Harmony,
    Noto,
    System,
}

impl Default for UiFontPreset {
    fn default() -> Self {
        DEFAULT_UI_FONT_PRESET
    }
}

impl UiFontPreset {
    pub const ALL: &'static [Self] = &[
        Self::Auto,
        Self::MiSans,
        Self::Harmony,
        Self::Noto,
        Self::System,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动推荐",
            Self::MiSans => "MiSans",
            Self::Harmony => "鸿蒙黑体",
            Self::Noto => "思源黑体",
            Self::System => "系统默认",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::MiSans => "mi_sans",
            Self::Harmony => "harmony",
            Self::Noto => "noto",
            Self::System => "system",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiTextSmoothing {
    Auto,
    Grayscale,
    Subpixel,
}

impl Default for UiTextSmoothing {
    fn default() -> Self {
        DEFAULT_UI_TEXT_SMOOTHING
    }
}

impl UiTextSmoothing {
    pub const ALL: &'static [Self] = &[Self::Auto, Self::Grayscale, Self::Subpixel];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "跟随系统",
            Self::Grayscale => "灰度平滑",
            Self::Subpixel => "ClearType",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Grayscale => "grayscale",
            Self::Subpixel => "subpixel",
        }
    }
}

pub fn normalize_ui_scale_pct(pct: u16) -> u16 {
    if pct == 0 {
        DEFAULT_UI_SCALE_PCT
    } else {
        pct.clamp(MIN_UI_SCALE_PCT, MAX_UI_SCALE_PCT)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopPreferences {
    pub dark: bool,
    pub ui_scale_pct: u16,
    pub ui_font_preset: UiFontPreset,
    pub ui_text_smoothing: UiTextSmoothing,
    pub sidebar_visible: bool,
    pub inspector_visible: bool,
    pub tray_hint_shown: bool,
    pub browser_bridge_hint_dismissed: bool,
    window: Option<WindowGeometry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct WindowGeometry {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    maximized: bool,
}

impl Default for DesktopPreferences {
    fn default() -> Self {
        Self {
            dark: false,
            ui_scale_pct: DEFAULT_UI_SCALE_PCT,
            ui_font_preset: DEFAULT_UI_FONT_PRESET,
            ui_text_smoothing: DEFAULT_UI_TEXT_SMOOTHING,
            sidebar_visible: true,
            inspector_visible: false,
            tray_hint_shown: false,
            browser_bridge_hint_dismissed: false,
            window: None,
        }
    }
}

impl DesktopPreferences {
    pub fn load(path: &Path) -> Self {
        let mut prefs: Self = std::fs::read(path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        prefs.ui_scale_pct = normalize_ui_scale_pct(prefs.ui_scale_pct);
        prefs
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(temporary, path)?;
        Ok(())
    }

    pub fn capture_bounds(&mut self, bounds: WindowBounds) {
        let maximized = matches!(bounds, WindowBounds::Maximized(_));
        if matches!(bounds, WindowBounds::Fullscreen(_)) {
            return;
        }
        let bounds = bounds.get_bounds();
        self.window = Some(WindowGeometry {
            x: bounds.origin.x.into(),
            y: bounds.origin.y.into(),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
            maximized,
        });
    }

    pub fn window_bounds(&self, cx: &App) -> WindowBounds {
        let centered =
            |width, height| WindowBounds::centered(None, size(px(width), px(height)), cx);
        let Some(window) = self.window.as_ref().filter(|window| {
            [window.x, window.y, window.width, window.height]
                .iter()
                .all(|v| v.is_finite())
                && (980.0..=16384.0).contains(&window.width)
                && (640.0..=16384.0).contains(&window.height)
        }) else {
            return centered(1360.0, 860.0);
        };

        let mut bounds: Bounds<Pixels> = Bounds::new(
            point(px(window.x), px(window.y)),
            size(px(window.width), px(window.height)),
        );
        let title_area = Bounds::new(bounds.origin, size(px(160.), px(32.)));
        if !cx
            .displays()
            .iter()
            .any(|display| display.bounds().intersects(&title_area))
        {
            bounds = centered(window.width, window.height).get_bounds();
        }
        if window.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_and_bad_data_falls_back() {
        let dir = std::env::temp_dir().join(format!("tuka-ui-prefs-{}", std::process::id()));
        let path = dir.join("desktop-ui.json");
        let mut prefs = DesktopPreferences {
            dark: true,
            ui_scale_pct: 110,
            ui_font_preset: UiFontPreset::Harmony,
            ui_text_smoothing: UiTextSmoothing::Grayscale,
            inspector_visible: true,
            browser_bridge_hint_dismissed: true,
            ..Default::default()
        };
        prefs.capture_bounds(WindowBounds::Maximized(Bounds::new(
            point(px(-100.), px(20.)),
            size(px(1360.), px(860.)),
        )));
        prefs.save(&path).unwrap();
        assert_eq!(DesktopPreferences::load(&path), prefs);
        prefs.sidebar_visible = false;
        prefs.save(&path).unwrap();
        assert_eq!(DesktopPreferences::load(&path), prefs);
        std::fs::write(&path, b"{invalid").unwrap();
        assert_eq!(
            DesktopPreferences::load(&path),
            DesktopPreferences::default()
        );
        assert_eq!(normalize_ui_scale_pct(0), 100);
        assert_eq!(normalize_ui_scale_pct(50), MIN_UI_SCALE_PCT);
        assert_eq!(normalize_ui_scale_pct(200), MAX_UI_SCALE_PCT);
        assert_eq!(normalize_ui_scale_pct(105), 105);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
