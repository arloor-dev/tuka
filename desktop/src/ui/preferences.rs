use gpui::{App, Bounds, Pixels, WindowBounds, point, px, size};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopPreferences {
    pub dark: bool,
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
        std::fs::read(path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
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
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
