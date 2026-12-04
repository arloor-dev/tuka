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
    CancelRun, FocusTaskSearch, NewTask, OpenSettings, ToggleInspector, ToggleSidebar, TukaApp,
};
use gpui::{
    AppContext as _, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use gpui_component::{Root, ThemeMode};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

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
        .with_assets(gpui_kit_assets::AllAssets)
        .with_http_client(gpui_http);
    let sidecar_for_run = sidecar.clone();
    let quitting_for_run = quitting.clone();

    app.on_reopen(|cx| {
        #[cfg(target_os = "windows")]
        win_window::show_main_window();
        cx.activate(true);
    });

    app.run(move |cx| {
        gpui_component::init(cx);
        #[cfg(target_os = "macos")]
        cx.bind_keys([
            KeyBinding::new("cmd-n", NewTask, None),
            KeyBinding::new("cmd-b", ToggleSidebar, None),
            KeyBinding::new("cmd-k", FocusTaskSearch, None),
            KeyBinding::new("cmd-i", ToggleInspector, None),
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("escape", CancelRun, None),
        ]);
        #[cfg(not(target_os = "macos"))]
        cx.bind_keys([
            KeyBinding::new("ctrl-n", NewTask, None),
            KeyBinding::new("ctrl-b", ToggleSidebar, None),
            KeyBinding::new("ctrl-k", FocusTaskSearch, None),
            KeyBinding::new("ctrl-i", ToggleInspector, None),
            KeyBinding::new("ctrl-,", OpenSettings, None),
            KeyBinding::new("escape", CancelRun, None),
        ]);

        if let Some(tray_handle) = setup_tray(tray_tx) {
            cx.set_global(tray_handle);
        }

        let bounds = Bounds::centered(None, size(px(1340.), px(860.)), cx);
        let quitting_close = quitting_for_run.clone();
        let window_opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(980.), px(640.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Tuka — Coding Agent".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        };

        let main_window = cx
            .open_window(window_opts, |window, cx| {
                #[cfg(target_os = "windows")]
                win_window::record_hwnd(window);

                ui::theme::apply(ThemeMode::from(window.appearance()), window, cx);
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
