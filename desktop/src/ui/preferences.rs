use gpui::{App, Bounds, Pixels, WindowBounds, point, px, size};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

pub const DEFAULT_UI_SCALE_PCT: u16 = 100;
pub const MIN_UI_SCALE_PCT: u16 = 85;
pub const MAX_UI_SCALE_PCT: u16 = 130;
pub const UI_SCALE_PRESETS: &[u16] = &[95, 100, 105, 110, 115];

#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationPreferences {
    pub run_finished: bool,
    pub question: bool,
    pub suppress_visible_completion: bool,
    pub sound: bool,
    pub preview: bool,
}

#[cfg(windows)]
impl Default for NotificationPreferences {
    fn default() -> Self {
        Self {
            run_finished: true,
            question: true,
            suppress_visible_completion: true,
            sound: true,
            preview: true,
        }
    }
}

#[cfg(windows)]
impl NotificationPreferences {
    pub fn enabled(self) -> bool {
        self.run_finished || self.question
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiFontPreset {
    Honor,
    // Older releases also wrote "harmony", "auto", "mi_sans" and "noto".
    #[default]
    #[serde(other)]
    System,
}

pub const DEFAULT_UI_TEXT_SMOOTHING: UiTextSmoothing = if cfg!(target_os = "windows") {
    UiTextSmoothing::Grayscale
} else {
    UiTextSmoothing::Auto
};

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
    pub const ALL: &'static [Self] = &[Self::Grayscale, Self::Auto, Self::Subpixel];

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationStepsMode {
    #[default]
    Default,
    Verbose,
}

impl ConversationStepsMode {
    pub const ALL: &'static [Self] = &[Self::Default, Self::Verbose];

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "简约",
            Self::Verbose => "详细",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Verbose => "verbose",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarGroupBy {
    #[default]
    Project,
    #[serde(alias = "time", alias = "status")]
    Flat,
}

fn default_right_workbench_ratio() -> f32 {
    0.48
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopPreferences {
    #[cfg(windows)]
    pub notifications: NotificationPreferences,
    pub dark: bool,
    pub terminal_height_ratio: f32,
    #[serde(default = "default_right_workbench_ratio")]
    pub right_workbench_ratio: f32,
    pub ui_scale_pct: u16,
    #[cfg_attr(not(target_os = "macos"), serde(skip))]
    pub ui_font_preset: UiFontPreset,
    pub ui_text_smoothing: UiTextSmoothing,
    pub conversation_steps_mode: ConversationStepsMode,
    pub tray_hint_shown: bool,
    pub auto_check_updates: bool,
    pub auto_download_updates: bool,
    pub update_channel: Option<crate::updater::UpdateChannel>,
    pub update_download_source: crate::updater::DownloadSource,
    pub skipped_update_version: Option<String>,
    pub sidebar_group_by: SidebarGroupBy,
    pub sidebar_collapsed_projects: BTreeSet<String>,
    pub sidebar_collapsed_sections: BTreeSet<String>,
    pub sidebar_pinned_projects: BTreeSet<String>,
    #[serde(default)]
    pub last_project_id: String,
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
            #[cfg(windows)]
            notifications: Default::default(),
            dark: false,
            terminal_height_ratio: 1. / 3.,
            right_workbench_ratio: default_right_workbench_ratio(),
            ui_scale_pct: DEFAULT_UI_SCALE_PCT,
            ui_font_preset: UiFontPreset::default(),
            ui_text_smoothing: DEFAULT_UI_TEXT_SMOOTHING,
            conversation_steps_mode: ConversationStepsMode::default(),
            tray_hint_shown: false,
            auto_check_updates: true,
            auto_download_updates: true,
            update_channel: None,
            update_download_source: Default::default(),
            skipped_update_version: None,
            sidebar_group_by: SidebarGroupBy::default(),
            sidebar_collapsed_projects: BTreeSet::new(),
            sidebar_collapsed_sections: BTreeSet::new(),
            sidebar_pinned_projects: BTreeSet::new(),
            last_project_id: String::new(),
            window: None,
        }
    }
}

impl DesktopPreferences {
    /// Copy only process-wide controls; never propagate navigation or bounds.
    pub(crate) fn merge_global(&mut self, other: &Self) -> bool {
        #[cfg(windows)]
        let notifications_changed = self.notifications != other.notifications;
        #[cfg(not(windows))]
        let notifications_changed = false;
        if self.dark == other.dark
            && !notifications_changed
            && self.ui_scale_pct == other.ui_scale_pct
            && self.ui_font_preset == other.ui_font_preset
            && self.ui_text_smoothing == other.ui_text_smoothing
            && self.auto_check_updates == other.auto_check_updates
            && self.auto_download_updates == other.auto_download_updates
            && self.update_channel == other.update_channel
            && self.update_download_source == other.update_download_source
            && self.skipped_update_version == other.skipped_update_version
            && self.tray_hint_shown == other.tray_hint_shown
        {
            return false;
        }
        self.dark = other.dark;
        self.ui_scale_pct = other.ui_scale_pct;
        self.ui_font_preset = other.ui_font_preset;
        self.ui_text_smoothing = other.ui_text_smoothing;
        self.auto_check_updates = other.auto_check_updates;
        self.auto_download_updates = other.auto_download_updates;
        self.update_channel = other.update_channel;
        self.update_download_source = other.update_download_source;
        self.skipped_update_version = other.skipped_update_version.clone();
        self.tray_hint_shown = other.tray_hint_shown;
        #[cfg(windows)]
        {
            self.notifications = other.notifications;
        }
        true
    }

    pub fn load(path: &Path) -> Self {
        let mut prefs: Self = std::fs::read(path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        if !(0.1..=0.9).contains(&prefs.terminal_height_ratio) {
            prefs.terminal_height_ratio = 1. / 3.;
        }
        if !(0.30..=0.72).contains(&prefs.right_workbench_ratio) {
            prefs.right_workbench_ratio = default_right_workbench_ratio();
        }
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

    pub fn has_saved_window(&self) -> bool {
        self.window.is_some()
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

    #[cfg(windows)]
    #[test]
    fn notification_preferences_are_global_and_compatible_with_existing_files() {
        let mut local: DesktopPreferences = serde_json::from_str("{}").unwrap();
        let mut remote: DesktopPreferences = serde_json::from_str(
            r#"{"notifications":{"preview":false},"last_project_id":"remote"}"#,
        )
        .unwrap();
        assert_eq!(local.notifications, NotificationPreferences::default());
        assert!(remote.notifications.sound && remote.notifications.enabled());
        assert!(local.merge_global(&remote));
        assert!(!local.notifications.preview);
        assert!(local.last_project_id.is_empty());
        remote.notifications.run_finished = false;
        assert!(remote.notifications.enabled());
        remote.notifications.question = false;
        assert!(local.merge_global(&remote));
        let json = serde_json::to_string(&local).unwrap();
        let loaded: DesktopPreferences = serde_json::from_str(&json).unwrap();
        assert!(!loaded.notifications.enabled());
        assert!(!local.merge_global(&loaded));
    }

    #[test]
    fn global_sync_preserves_navigation() {
        let mut a = DesktopPreferences::default();
        let mut b = a.clone();
        a.last_project_id = "local".into();
        b.last_project_id = "remote".into();
        b.dark = !a.dark;
        b.terminal_height_ratio = 0.75;
        b.tray_hint_shown = true;
        assert!(a.merge_global(&b));
        assert_eq!(a.last_project_id, "local");
        assert_eq!(a.dark, b.dark);
        assert_eq!(a.terminal_height_ratio, 1. / 3.);
        assert!(!a.merge_global(&b));
    }

    #[test]
    fn remote_sidebar_survives_reopen_and_global_updates_per_profile() {
        let dir = std::env::temp_dir().join(format!("tuka-sidebar-{}", crate::targets::id()));
        let local = dir.join("desktop-ui.json");
        let first = dir.join("instances/first/ui.json");
        let second = dir.join("instances/second/ui.json");
        let mut shared = DesktopPreferences::default();
        shared.sidebar_group_by = SidebarGroupBy::Flat;
        shared.save(&local).unwrap();

        let mut remote = DesktopPreferences::load(&first);
        remote.merge_global(&shared);
        assert_eq!(remote.sidebar_group_by, SidebarGroupBy::Project);
        remote.sidebar_group_by = SidebarGroupBy::Flat;
        remote.save(&first).unwrap();
        let mut other = DesktopPreferences::load(&second);
        other.sidebar_group_by = SidebarGroupBy::Project;
        other.save(&second).unwrap();

        shared.dark = true;
        let mut reopened = DesktopPreferences::load(&first);
        assert!(reopened.merge_global(&shared));
        remote.dark = true;
        assert_eq!(reopened, remote);
        assert_eq!(DesktopPreferences::load(&second), other);
        assert_eq!(
            DesktopPreferences::load(&local).sidebar_group_by,
            SidebarGroupBy::Flat
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_font_preset_is_shared_and_legacy_values_preserve_other_settings() {
        let mut local = DesktopPreferences::default();
        assert_eq!(local.ui_font_preset, UiFontPreset::System);
        for (name, preset) in [
            ("honor", UiFontPreset::Honor),
            ("system", UiFontPreset::System),
        ] {
            let shared: DesktopPreferences =
                serde_json::from_value(serde_json::json!({"ui_font_preset": name})).unwrap();
            assert!(local.merge_global(&shared));
            assert_eq!(local.ui_font_preset, preset);
            assert_eq!(
                serde_json::to_value(&local).unwrap()["ui_font_preset"],
                name
            );
            assert!(!local.merge_global(&shared));
        }
        for preset in ["harmony", "auto", "mi_sans", "noto", "system"] {
            let prefs: DesktopPreferences =
                serde_json::from_value(serde_json::json!({"dark":true,"ui_font_preset":preset}))
                    .unwrap();
            assert!(prefs.dark);
            assert_eq!(prefs.ui_font_preset, UiFontPreset::System);
        }
    }

    #[test]
    fn preferences_round_trip_and_bad_data_falls_back() {
        let dir = std::env::temp_dir().join(format!("tuka-ui-prefs-{}", std::process::id()));
        let path = dir.join("desktop-ui.json");
        let mut prefs = DesktopPreferences {
            dark: true,
            ui_scale_pct: 110,
            ui_text_smoothing: UiTextSmoothing::Grayscale,
            conversation_steps_mode: ConversationStepsMode::Verbose,
            auto_check_updates: false,
            auto_download_updates: false,
            update_channel: Some(crate::updater::UpdateChannel::Alpha),
            update_download_source: crate::updater::DownloadSource::Direct,
            skipped_update_version: Some("0.1.9".to_string()),
            sidebar_group_by: SidebarGroupBy::Flat,
            sidebar_collapsed_projects: ["project-a".to_string()].into(),
            sidebar_collapsed_sections: ["section:pinned".to_string()].into(),
            sidebar_pinned_projects: ["project-b".to_string()].into(),
            last_project_id: "project-a".to_string(),
            ..Default::default()
        };
        prefs.capture_bounds(WindowBounds::Maximized(Bounds::new(
            point(px(-100.), px(20.)),
            size(px(1360.), px(860.)),
        )));
        prefs.save(&path).unwrap();
        assert_eq!(DesktopPreferences::load(&path), prefs);
        std::fs::write(&path, br#"{"auto_download_updates":false}"#).unwrap();
        let legacy = DesktopPreferences::load(&path);
        assert!(!legacy.auto_download_updates);
        assert_eq!(legacy.update_channel, None);
        let mut other = legacy.clone();
        assert!(other.merge_global(&prefs));
        assert_eq!(other.update_channel, prefs.update_channel);
        assert_eq!(legacy.terminal_height_ratio, 1. / 3.);
        std::fs::write(&path, br#"{"terminal_height_ratio":-1}"#).unwrap();
        assert_eq!(
            DesktopPreferences::load(&path).terminal_height_ratio,
            1. / 3.
        );
        prefs.terminal_height_ratio = 0.6;
        assert_eq!(
            legacy.update_download_source,
            crate::updater::DownloadSource::Auto
        );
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

        std::fs::write(
            &path,
            br#"{"dark":true,"sidebar_visible":false,"inspector_visible":true,"ui_scale_pct":100,"sidebar_group_by":"status","sidebar_project_sort":"name_asc","sidebar_show_pinned_section":false}"#,
        )
        .unwrap();
        let upgraded = DesktopPreferences::load(&path);
        assert!(upgraded.dark);
        let saved = serde_json::to_value(&upgraded).unwrap();
        assert!(saved.get("sidebar_visible").is_none());
        assert!(saved.get("inspector_visible").is_none());
        assert!(saved.get("sidebar_project_sort").is_none());
        assert!(saved.get("sidebar_show_pinned_section").is_none());
        assert_eq!(upgraded.sidebar_group_by, SidebarGroupBy::Flat);
        std::fs::write(&path, br#"{"sidebar_group_by":"time"}"#).unwrap();
        assert_eq!(
            DesktopPreferences::load(&path).sidebar_group_by,
            SidebarGroupBy::Flat
        );
        assert_eq!(
            upgraded.conversation_steps_mode,
            ConversationStepsMode::Default
        );
        assert!(upgraded.last_project_id.is_empty());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
