use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    QuitApp,
}

pub struct TrayHandle {
    pub _tray: TrayIcon,
}

impl gpui::Global for TrayHandle {}

/// Creates the system tray icon (macOS menu bar / Windows notification area)
/// and forwards menu/click actions over `tx`.
pub fn setup_tray(tx: async_channel::Sender<TrayCommand>) -> Option<TrayHandle> {
    let menu = Menu::new();
    let show_item = MenuItem::with_id("tuka.show", "显示 Tuka 主窗口", true, None);
    let sep = PredefinedMenuItem::separator();
    let quit_item = MenuItem::with_id("tuka.quit", "完全退出 Tuka", true, None);
    let _ = menu.append(&show_item);
    let _ = menu.append(&sep);
    let _ = menu.append(&quit_item);

    let icon = build_monogram_icon()?;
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

    Some(TrayHandle { _tray: tray })
}

/// Generates a crisp monochrome "T" monogram RGBA icon for macOS template mode,
/// or a high-contrast 32×32 dark badge with crisp white "T" on Windows/Linux
/// so it remains clearly visible on both Light and Dark taskbars.
#[cfg(target_os = "macos")]
fn build_monogram_icon() -> Option<Icon> {
    let w = 22usize;
    let h = 22usize;
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let border = (x == 2 || x == w - 3) && y >= 2 && y <= h - 3
                || (y == 2 || y == h - 3) && x >= 2 && x <= w - 3;
            let top_bar = y >= 6 && y <= 8 && x >= 6 && x <= w - 7;
            let stem = x >= 10 && x <= 11 && y >= 8 && y <= h - 6;
            if border || top_bar || stem {
                let idx = (y * w + x) * 4;
                rgba[idx] = 255;
                rgba[idx + 1] = 255;
                rgba[idx + 2] = 255;
                rgba[idx + 3] = 255;
            }
        }
    }
    Icon::from_rgba(rgba, w as u32, h as u32).ok()
}

#[cfg(not(target_os = "macos"))]
fn build_monogram_icon() -> Option<Icon> {
    let w = 32usize;
    let h = 32usize;
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let in_box = x >= 2 && x <= w - 3 && y >= 2 && y <= h - 3;
            let is_corner = (x == 2 || x == w - 3) && (y == 2 || y == h - 3);
            if !in_box || is_corner {
                continue;
            }
            let idx = (y * w + x) * 4;
            let is_border = x == 2 || x == w - 3 || y == 2 || y == h - 3;
            let top_bar = y >= 8 && y <= 11 && x >= 8 && x <= w - 9;
            let stem = x >= 14 && x <= 17 && y >= 11 && y <= h - 8;
            if top_bar || stem {
                rgba[idx] = 250;
                rgba[idx + 1] = 250;
                rgba[idx + 2] = 252;
                rgba[idx + 3] = 255;
            } else if is_border {
                rgba[idx] = 99;
                rgba[idx + 1] = 102;
                rgba[idx + 2] = 241;
                rgba[idx + 3] = 255;
            } else {
                rgba[idx] = 24;
                rgba[idx + 1] = 24;
                rgba[idx + 2] = 32;
                rgba[idx + 3] = 255;
            }
        }
    }
    Icon::from_rgba(rgba, w as u32, h as u32).ok()
}
