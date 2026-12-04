use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    ToggleAutostart,
    QuitApp,
}

pub struct TrayHandle {
    pub _tray: TrayIcon,
    autostart_item: CheckMenuItem,
}

impl TrayHandle {
    pub fn set_autostart_checked(&self, checked: bool) {
        self.autostart_item.set_checked(checked);
    }
}

impl gpui::Global for TrayHandle {}

/// Creates the system tray icon (macOS menu bar / Windows notification area)
/// and forwards menu/click actions over `tx`.
pub fn setup_tray(
    tx: async_channel::Sender<TrayCommand>,
    autostart_supported: bool,
    autostart_enabled: bool,
) -> Option<TrayHandle> {
    let menu = Menu::new();
    let show_item = MenuItem::with_id("tuka.show", "显示 Tuka 主窗口", true, None);
    let autostart_item = CheckMenuItem::with_id(
        "tuka.autostart",
        "开机自启动",
        autostart_supported,
        autostart_enabled,
        None,
    );
    let sep = PredefinedMenuItem::separator();
    let quit_item = MenuItem::with_id("tuka.quit", "完全退出 Tuka", true, None);
    let _ = menu.append(&show_item);
    let _ = menu.append(&autostart_item);
    let _ = menu.append(&sep);
    let _ = menu.append(&quit_item);

    #[cfg(target_os = "macos")]
    let (pixels, size) = (
        include_bytes!("../assets/tray-template.rgba").as_slice(),
        22,
    );
    #[cfg(not(target_os = "macos"))]
    let (pixels, size) = (include_bytes!("../assets/tray.rgba").as_slice(), 32);
    let icon = Icon::from_rgba(pixels.to_vec(), size, size).ok()?;
    let builder = TrayIconBuilder::new()
        .with_id("com.arloor.tuka.tray")
        .with_tooltip("Tuka Desktop · 本地 Agent & 飞书通道运行中")
        .with_menu(Box::new(menu));

    #[cfg(target_os = "macos")]
    let builder = builder.with_icon_templated(icon);

    #[cfg(not(target_os = "macos"))]
    let builder = builder.with_icon(icon).with_menu_on_left_click(false);

    let tray = builder.build().ok()?;

    let tx_menu = tx.clone();
    std::thread::spawn(move || {
        let menu_rx = MenuEvent::receiver();
        let tray_rx = TrayIconEvent::receiver();
        loop {
            while let Ok(ev) = menu_rx.try_recv() {
                match ev.id.0.as_str() {
                    "tuka.show" => {
                        let _ = tx_menu.send_blocking(TrayCommand::ShowWindow);
                    }
                    "tuka.autostart" => {
                        let _ = tx_menu.send_blocking(TrayCommand::ToggleAutostart);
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
        _tray: tray,
        autostart_item,
    })
}
