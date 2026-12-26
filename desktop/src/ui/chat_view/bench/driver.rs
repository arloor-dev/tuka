//! Separate from the profiler and production window host. No daemon or account bootstrap.
use super::*;

pub(crate) fn run() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    gpui_platform::application()
        .with_assets(crate::TukaAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            ui::theme::init_bundled_fonts(cx);
            COPY_SINK.set(Some(Vec::new()));
            for title in ["Fixture-A", "Fixture-B"] {
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(860.), px(800.)),
                        cx,
                    ))),
                    ..Default::default()
                };
                let task = gpui_kit::open_window(options, cx, move |w, cx| {
                    w.set_window_title(title);
                    ui::theme::apply(ThemeMode::Light, 100, Default::default(), Default::default(), w, cx);
                    cx.new(|cx| {
                        let mut app = ui::app_shell::TukaApp::replay_workspace(
                            fixture("S6"),
                            ScrollHandle::new(),
                            w,
                            cx,
                        );
                        app.prepare_driver(title, w, cx);
                        app
                    })
                });
                cx.spawn(async move |_| {
                    task.await.expect("offline window");
                })
                .detach();
            }
        });
}
