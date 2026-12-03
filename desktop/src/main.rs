mod api;
mod markdown;
mod sidecar;
mod state;
mod tray;
mod ui;

use crate::api::client::ApiClient;
use crate::sidecar::SidecarManager;
use crate::tray::{TrayCommand, setup_tray};
use crate::ui::app_shell::TukaApp;
use gpui::{AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_component::Root;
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

    let app = gpui_platform::application().with_assets(gpui_kit_assets::Assets);
    let sidecar_for_run = sidecar.clone();
    let quitting_for_run = quitting.clone();

    app.on_reopen(|cx| {
        cx.activate(true);
    });

    app.run(move |cx| {
        gpui_component::init(cx);

        if let Some(tray_handle) = setup_tray(tray_tx) {
            cx.set_global(tray_handle);
        }

        let bounds = Bounds::centered(None, size(px(1220.), px(820.)), cx);
        let quitting_close = quitting_for_run.clone();
        let window_opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(960.), px(640.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Tuka".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        };

        let _ = cx.open_window(window_opts, |window, cx| {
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
