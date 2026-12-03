mod api;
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
    CancelRun, NewTask, OpenSettings, ToggleInspector, ToggleSidebar, TukaApp,
};
use gpui::{
    AppContext as _, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use gpui_component::{Root, Theme, ThemeMode};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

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
                        "Tuka 已在运行（PID {pid}，锁文件 {}），已激活现有窗口；如需重新启动请先从菜单栏托盘选择「完全退出 Tuka」。",
                        lock_path.display()
                    ),
                    Some(pid) => eprintln!(
                        "Tuka 已在运行（PID {pid}，锁文件 {}）；请切换到现有窗口，或先从菜单栏托盘选择「完全退出 Tuka」。",
                        lock_path.display()
                    ),
                    None => eprintln!(
                        "Tuka 已在运行（锁文件 {}）；请切换到现有窗口，或先从菜单栏托盘选择「完全退出 Tuka」。",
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
        eprintln!("无法启动本地 tukad 引擎：{err}");
        std::process::exit(1);
    });
    let api = ApiClient::new(sidecar.endpoint());

    let quitting = Arc::new(AtomicBool::new(false));
    let (tray_tx, tray_rx) = async_channel::unbounded::<TrayCommand>();

    let app = gpui_platform::application().with_assets(gpui_kit_assets::AllAssets);
    let sidecar_for_run = sidecar.clone();
    let quitting_for_run = quitting.clone();

    app.on_reopen(|cx| {
        cx.activate(true);
    });

    app.run(move |cx| {
        gpui_component::init(cx);
        cx.bind_keys([
            KeyBinding::new("cmd-n", NewTask, None),
            KeyBinding::new("cmd-b", ToggleSidebar, None),
            KeyBinding::new("cmd-i", ToggleInspector, None),
            KeyBinding::new("cmd-,", OpenSettings, None),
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

        let _ = cx.open_window(window_opts, |window, cx| {
            Theme::change(ThemeMode::Dark, Some(window), cx);
            // Closing the main window minimizes Tuka to the macOS menu bar tray,
            // keeping tukad, Feishu WebSocket long-connection, and scheduled tasks alive.
            window.on_window_should_close(cx, move |_window, cx| {
                if quitting_close.load(Ordering::SeqCst) {
                    true
                } else {
                    cx.hide();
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
        });

        let sidecar_quit = sidecar_for_run.clone();
        let quitting_tray = quitting_for_run.clone();
        cx.spawn(async move |cx| {
            while let Ok(cmd) = tray_rx.recv().await {
                match cmd {
                    TrayCommand::ShowWindow => {
                        let _ = cx.update(|cx| cx.activate(true));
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
