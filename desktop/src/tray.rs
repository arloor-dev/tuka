use tray_icon::menu::accelerator::Accelerator;
#[cfg(target_os = "macos")]
use tray_icon::menu::accelerator::{Code, Modifiers};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
#[cfg(not(target_os = "macos"))]
use tray_icon::{MouseButton, MouseButtonState};

#[cfg(target_os = "macos")]
mod macos;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    Local,
    Instance(String),
    #[cfg(target_os = "macos")]
    ReopenIfParked,
    #[cfg(target_os = "macos")]
    ManageInstances,
    ToggleAutostart,
    CheckUpdates,
    QuitApp,
}

pub struct TrayHandle {
    #[cfg(target_os = "macos")]
    _menu_space: Option<macos::MenuSpace>,
    pub _tray: TrayIcon,
    autostart_item: CheckMenuItem,
    update_item: MenuItem,
    instances: InstanceMenu,
    last_update_label: std::sync::Mutex<String>,
}

#[cfg(target_os = "macos")]
type InstanceMenu = Menu;
#[cfg(not(target_os = "macos"))]
type InstanceMenu = tray_icon::menu::Submenu;

fn fill_instances(menu: &InstanceMenu, open_keys: &std::collections::HashSet<String>) {
    // On macOS the instance rows share the root menu with unrelated commands.
    let items = menu.items();
    let start = items
        .iter()
        .position(|item| matches!(item.id().0.as_str(), "tuka.local" | "tuka.manage"))
        .unwrap_or(items.len());
    for item in &items[start..] {
        if item.id().0 != "tuka.local" && !item.id().0.starts_with("instance:") {
            break;
        }
        menu.remove_at(start);
    }
    let local = (
        "tuka.local".to_owned(),
        "local".to_owned(),
        "本机".to_owned(),
    );
    let profiles = crate::targets::read()
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            let label = p.label();
            (format!("instance:{}", p.id), p.id, label)
        });
    for (i, (id, key, mut label)) in std::iter::once(local).chain(profiles).enumerate() {
        if open_keys.contains(&key) {
            label.push_str("（已打开）");
        }
        let _ = menu.insert(&MenuItem::with_id(id, label, true, None), start + i);
    }
}
impl TrayHandle {
    pub fn refresh_instances_with_open(&self, open_keys: &std::collections::HashSet<String>) {
        fill_instances(&self.instances, open_keys)
    }
    pub fn set_autostart_checked(&self, checked: bool) {
        self.autostart_item.set_checked(checked);
    }

    pub fn set_update_label(&self, label: &str) {
        let mut last = self.last_update_label.lock().unwrap();
        if last.as_str() == label {
            return;
        }
        self.update_item.set_text(label);
        *last = label.to_string();
    }
}

impl gpui::Global for TrayHandle {}

fn show_window_accelerator() -> Option<Accelerator> {
    #[cfg(target_os = "macos")]
    {
        Some(Accelerator::new(Modifiers::META, Code::KeyM))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

fn quit_app_accelerator() -> Option<Accelerator> {
    #[cfg(target_os = "macos")]
    {
        Some(Accelerator::new(Modifiers::META, Code::KeyQ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Creates the system tray icon (macOS menu bar / Windows notification area)
/// and forwards menu/click actions over `tx`.
pub fn setup_tray(
    tx: async_channel::Sender<TrayCommand>,
    autostart_supported: bool,
    autostart_enabled: bool,
) -> Option<TrayHandle> {
    let menu = Menu::new();
    let show_item = MenuItem::with_id(
        "tuka.show",
        "显示 Tuka 主窗口",
        true,
        show_window_accelerator(),
    );
    let autostart_item = CheckMenuItem::with_id(
        "tuka.autostart",
        "开机自启动",
        autostart_supported,
        autostart_enabled,
        None,
    );
    let initial_update_label = "检查更新…";
    let update_item = MenuItem::with_id("tuka.check_updates", initial_update_label, true, None);
    let sep = PredefinedMenuItem::separator();
    let quit_item = MenuItem::with_id("tuka.quit", "完全退出 Tuka", true, quit_app_accelerator());
    let _ = menu.append(&show_item);
    #[cfg(target_os = "macos")]
    let instances = {
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&MenuItem::with_id("tuka.manage", "管理实例…", true, None));
        let _ = menu.append(&PredefinedMenuItem::separator());
        menu.clone()
    };
    #[cfg(not(target_os = "macos"))]
    let instances = {
        let submenu = tray_icon::menu::Submenu::new("打开实例", true);
        let _ = menu.append(&submenu);
        submenu
    };
    fill_instances(&instances, &std::collections::HashSet::new());
    let _ = menu.append(&autostart_item);
    let _ = menu.append(&update_item);
    let _ = menu.append(&sep);
    let _ = menu.append(&quit_item);

    let pixels = include_bytes!("../assets/tray.rgba");
    // 32x32 RGBA at 2x scale draws as a crisp 16x16pt full-color Retina icon in
    // the macOS menu bar; Windows/Linux ignore scale_factor and use 32x32 pixels.
    let icon = Icon::from_rgba_with_scale(pixels.to_vec(), 32, 32, 2.0).ok()?;
    #[cfg(target_os = "macos")]
    let menu_space = macos::MenuSpace::observe(&menu);
    let builder = TrayIconBuilder::new()
        .with_id("com.arloor.tuka.tray")
        .with_tooltip("Tuka Desktop · 本地 Agent & 飞书通道运行中")
        .with_menu(Box::new(menu))
        .with_icon(icon);

    #[cfg(not(target_os = "macos"))]
    let builder = builder.with_menu_on_left_click(false);

    let tray = builder.build().ok()?;

    let tx_menu = tx.clone();
    std::thread::spawn(move || {
        let menu_rx = MenuEvent::receiver();
        let tray_rx = TrayIconEvent::receiver();
        loop {
            while let Ok(ev) = menu_rx.try_recv() {
                match ev.id.0.as_str() {
                    #[cfg(target_os = "macos")]
                    "tuka.manage" => {
                        let _ = tx_menu.send_blocking(TrayCommand::ManageInstances);
                    }
                    "tuka.local" => {
                        let _ = tx_menu.send_blocking(TrayCommand::Local);
                    }
                    id if id.starts_with("instance:") => {
                        let _ = tx_menu.send_blocking(TrayCommand::Instance(id[9..].to_owned()));
                    }
                    "tuka.show" => {
                        let _ = tx_menu.send_blocking(TrayCommand::ShowWindow);
                    }
                    "tuka.autostart" => {
                        let _ = tx_menu.send_blocking(TrayCommand::ToggleAutostart);
                    }
                    "tuka.check_updates" => {
                        let _ = tx_menu.send_blocking(TrayCommand::CheckUpdates);
                    }
                    "tuka.quit" => {
                        let _ = tx_menu.send_blocking(TrayCommand::QuitApp);
                    }
                    _ => {}
                }
            }
            while let Ok(ev) = tray_rx.try_recv() {
                match ev {
                    TrayIconEvent::DoubleClick { .. } => {
                        let _ = tx_menu.send_blocking(TrayCommand::ShowWindow);
                    }
                    #[cfg(not(target_os = "macos"))]
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } => {
                        let _ = tx_menu.send_blocking(TrayCommand::ShowWindow);
                    }
                    _ => {}
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
    });

    Some(TrayHandle {
        #[cfg(target_os = "macos")]
        _menu_space: menu_space,
        _tray: tray,
        instances,
        autostart_item,
        update_item,
        last_update_label: std::sync::Mutex::new(initial_update_label.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_menu_accelerators_match_platform() {
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                show_window_accelerator(),
                Some(Accelerator::new(Modifiers::META, Code::KeyM))
            );
            assert_eq!(
                quit_app_accelerator(),
                Some(Accelerator::new(Modifiers::META, Code::KeyQ))
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(show_window_accelerator(), None);
            assert_eq!(quit_app_accelerator(), None);
        }
    }
}
