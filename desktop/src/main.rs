#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod http;
mod instance;
mod markdown;
mod sidecar;
mod state;
mod tray;
mod ui;

use crate::api::client::ApiClient;
use crate::sidecar::SidecarManager;
use crate::tray::{TrayCommand, setup_tray};
use crate::ui::app_shell::{
    CancelRun, FocusTaskSearch, NavigateBack, NavigateForward, NewTask, OpenSettings,
    ToggleInspector, ToggleSidebar, TukaApp,
};
use gpui::{
    AppContext as _, AssetSource, Bounds, KeyBinding, Result, SharedString, TitlebarOptions,
    WindowBounds, WindowOptions, px, size,
};
use gpui_component::{Root, ThemeMode};
use std::borrow::Cow;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Minimal monochrome Tuka silhouette SVG for Antigravity-style chrome & empty emblem.
const TUKA_MARK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <path fill-rule="evenodd" d="M10 51c5-7 7-14 8-23 1-9 6-15 15-15h10c9 0 15 7 15 17v5c-4-4-8-6-14-6h-5v3c0 11-8 19-20 19h-9zm19-32.2a3.2 3.2 0 1 0 0 6.4 3.2 3.2 0 0 0 0-6.4z" fill="currentColor"/>
</svg>"#;

struct TukaAssets;

impl AssetSource for TukaAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match path {
            "tuka/mark.svg" => Ok(Some(Cow::Borrowed(TUKA_MARK_SVG))),
            "tuka/logo.svg" => Ok(Some(Cow::Borrowed(include_bytes!("../assets/tuka.svg")))),
            _ => gpui_kit_assets::AllAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path == "tuka" {
            return Ok(vec!["tuka/mark.svg".into(), "tuka/logo.svg".into()]);
        }
        gpui_kit_assets::AllAssets.list(path)
    }
}

#[cfg(target_os = "macos")]
mod mac_icon {
    use objc2::AnyThread;
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{MainThreadMarker, NSData};

    const APP_ICON_ICNS: &[u8] = include_bytes!("../assets/tuka.icns");

    pub fn load_app_icon() -> Option<objc2::rc::Retained<NSImage>> {
        let data = NSData::with_bytes(APP_ICON_ICNS);
        NSImage::initWithData(NSImage::alloc(), &data)
    }

    /// Explicitly sets the macOS Dock icon at runtime so both unbundled dev runs
    /// (`cargo run` / `scripts/dev.sh`) and `.app` bundles always render Tuka's icon.
    pub fn apply_dock_icon() {
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!("apply_dock_icon called off the macOS main thread");
            return;
        };
        let Some(image) = load_app_icon() else {
            tracing::warn!("failed to decode embedded tuka.icns for macOS Dock icon");
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        unsafe {
            app.setApplicationIconImage(Some(&image));
        }
        app.dockTile().display();
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn embedded_icns_decodes_as_nsimage() {
            let image = load_app_icon().expect("embedded tuka.icns should decode via NSImage");
            let size = image.size();
            assert!(size.width > 0.0 && size.height > 0.0);
        }
    }
}

#[cfg(target_os = "windows")]
mod win_window {
    use gpui::Window;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };

    pub static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

    pub fn record_hwnd(window: &Window) {
        if let Ok(handle) = HasWindowHandle::window_handle(window) {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                MAIN_HWND.store(win32.hwnd.get(), Ordering::SeqCst);
            }
        }
    }

    pub fn hide_main_window() {
        let raw = MAIN_HWND.load(Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                ShowWindow(raw as HWND, SW_HIDE);
            }
        }
    }

    pub fn show_main_window() {
        let raw = MAIN_HWND.load(Ordering::SeqCst);
        if raw != 0 {
            let hwnd = raw as HWND;
            unsafe {
                ShowWindow(hwnd, SW_SHOW);
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                SetForegroundWindow(hwnd);
            }
        }
    }
}

fn show_fatal_startup_error(msg: &str) {
    eprintln!("{msg}");
    #[cfg(target_os = "windows")]
    {
        rfd::MessageDialog::new()
            .set_title("Tuka 启动失败")
            .set_description(msg)
            .set_level(rfd::MessageLevel::Error)
            .show();
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let _instance_guard = if instance::should_enforce_single_instance() {
        let data_dir = instance::resolve_data_dir();
        match instance::acquire_for_data_dir(&data_dir) {
            Ok(instance::InstanceLockOutcome::Acquired(guard)) => Some(guard),
            Ok(instance::InstanceLockOutcome::AlreadyRunning {
                existing_pid,
                lock_path,
            }) => {
                let activated = existing_pid
                    .map(instance::activate_existing_instance)
                    .unwrap_or(false);
                match existing_pid {
                    Some(pid) if activated => eprintln!(
                        "Tuka 已在运行（PID {pid}，锁文件 {}），已激活现有窗口；如需重新启动请先从托盘选择「完全退出 Tuka」。",
                        lock_path.display()
                    ),
                    Some(pid) => eprintln!(
                        "Tuka 已在运行（PID {pid}，锁文件 {}）；请切换到现有窗口，或先从托盘选择「完全退出 Tuka」。",
                        lock_path.display()
                    ),
                    None => eprintln!(
                        "Tuka 已在运行（锁文件 {}）；请切换到现有窗口，或先从托盘选择「完全退出 Tuka」。",
                        lock_path.display()
                    ),
                }
                return;
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to acquire single-instance lock; continuing startup"
                );
                None
            }
        }
    } else {
        None
    };

    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("start tokio runtime");
    let rt_handle = tokio_rt.handle().clone();

    let sidecar = SidecarManager::start_or_connect().unwrap_or_else(|err| {
        show_fatal_startup_error(&format!("无法启动本地 tukad 引擎：{err}"));
        std::process::exit(1);
    });
    let api = ApiClient::new(sidecar.endpoint());

    let quitting = Arc::new(AtomicBool::new(false));
    let (tray_tx, tray_rx) = async_channel::unbounded::<TrayCommand>();

    let gpui_http = Arc::new(crate::http::ReqwestHttpClient::new(rt_handle.clone()));
    let app = gpui_platform::application()
        .with_assets(TukaAssets)
        .with_http_client(gpui_http);
    let sidecar_for_run = sidecar.clone();
    let quitting_for_run = quitting.clone();

    app.on_reopen(|cx| {
        #[cfg(target_os = "windows")]
        win_window::show_main_window();
        cx.activate(true);
    });

    app.run(move |cx| {
        #[cfg(target_os = "macos")]
        mac_icon::apply_dock_icon();

        gpui_component::init(cx);
        #[cfg(target_os = "macos")]
        cx.bind_keys([
            KeyBinding::new("cmd-n", NewTask, None),
            KeyBinding::new("cmd-b", ToggleSidebar, None),
            KeyBinding::new("cmd-k", FocusTaskSearch, None),
            KeyBinding::new("cmd-i", ToggleInspector, None),
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("cmd-[", NavigateBack, None),
            KeyBinding::new("cmd-]", NavigateForward, None),
            KeyBinding::new("escape", CancelRun, None),
        ]);
        #[cfg(not(target_os = "macos"))]
        cx.bind_keys([
            KeyBinding::new("ctrl-n", NewTask, None),
            KeyBinding::new("ctrl-b", ToggleSidebar, None),
            KeyBinding::new("ctrl-k", FocusTaskSearch, None),
            KeyBinding::new("ctrl-i", ToggleInspector, None),
            KeyBinding::new("ctrl-,", OpenSettings, None),
            KeyBinding::new("alt-left", NavigateBack, None),
            KeyBinding::new("alt-right", NavigateForward, None),
            KeyBinding::new("escape", CancelRun, None),
        ]);

        if let Some(tray_handle) = setup_tray(tray_tx) {
            cx.set_global(tray_handle);
        }

        let bounds = Bounds::centered(None, size(px(1360.), px(860.)), cx);
        let quitting_close = quitting_for_run.clone();
        let window_opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(980.), px(640.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Tuka".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        };

        let main_window = cx
            .open_window(window_opts, |window, cx| {
                #[cfg(target_os = "windows")]
                win_window::record_hwnd(window);

                // Default to Tuka's warm light palette (soft warm gray + crisp white);
                // users can still switch to dark mode anytime from the sidebar or menu.
                ui::theme::apply(ThemeMode::Light, window, cx);
                // Closing the main window minimizes Tuka to the system tray,
                // keeping tukad, Feishu WebSocket long-connection, and scheduled tasks alive.
                window.on_window_should_close(cx, move |_window, _cx| {
                    if quitting_close.load(Ordering::SeqCst) {
                        true
                    } else {
                        #[cfg(target_os = "windows")]
                        win_window::hide_main_window();
                        #[cfg(not(target_os = "windows"))]
                        _cx.hide();
                        false
                    }
                });

                let view = cx.new(|cx| {
                    TukaApp::new(
                        rt_handle.clone(),
                        sidecar_for_run.clone(),
                        api.clone(),
                        window,
                        cx,
                    )
                });
                cx.new(|cx| Root::new(view, window, cx))
            })
            .ok();

        let sidecar_quit = sidecar_for_run.clone();
        let quitting_tray = quitting_for_run.clone();
        cx.spawn(async move |cx| {
            while let Ok(cmd) = tray_rx.recv().await {
                match cmd {
                    TrayCommand::ShowWindow => {
                        #[cfg(target_os = "windows")]
                        win_window::show_main_window();
                        let _ = cx.update(|cx| {
                            if let Some(win) = main_window {
                                let _ = win.update(cx, |_, window, _| window.activate_window());
                            }
                            cx.activate(true);
                        });
                    }
                    TrayCommand::QuitApp => {
                        quitting_tray.store(true, Ordering::SeqCst);
                        sidecar_quit.shutdown();
                        let _ = cx.update(|cx| cx.quit());
                        break;
                    }
                }
            }
        })
        .detach();

        cx.activate(true);
    });

    sidecar.shutdown();
    drop(tokio_rt);
}
