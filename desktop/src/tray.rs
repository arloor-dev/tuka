use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    QuitApp,
}

pub struct TrayHandle {
    pub _tray: TrayIcon,
}

impl gpui::Global for TrayHandle {}

/// Creates the macOS menu bar tray icon and forwards menu/click actions over `tx`.
pub fn setup_tray(tx: async_channel::Sender<TrayCommand>) -> Option<TrayHandle> {
    let menu = Menu::new();
    let show_item = MenuItem::with_id("tuka.show", "显示 Tuka 主窗口", true, None);
    let sep = PredefinedMenuItem::separator();
    let quit_item = MenuItem::with_id("tuka.quit", "完全退出 Tuka", true, None);
    let _ = menu.append(&show_item);
    let _ = menu.append(&sep);
    let _ = menu.append(&quit_item);

    let icon = build_monogram_icon()?;
    let tray = TrayIconBuilder::new()
        .with_tooltip("Tuka Desktop · 本地 Agent & 飞书通道运行中")
        .with_menu(Box::new(menu))
        .with_icon_templated(icon)
        .build()
        .ok()?;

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
                if matches!(ev, TrayIconEvent::DoubleClick { .. }) {
                    let _ = tx_menu.send_blocking(TrayCommand::ShowWindow);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
    });

    Some(TrayHandle { _tray: tray })
}

/// Generates a crisp 22×22 monochrome "T" monogram RGBA icon for the macOS menu bar.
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
