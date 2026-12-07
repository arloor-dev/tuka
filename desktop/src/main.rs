#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod autostart;
mod http;
mod instance;
mod markdown;
mod sidecar;
mod state;
mod tray;
mod ui;

use crate::api::client::ApiClient;
use crate::sidecar::SidecarManager;
use crate::tray::{TrayCommand, TrayHandle, setup_tray};
#[cfg(target_os = "macos")]
use crate::ui::app_shell::WindowReopenState;
use crate::ui::app_shell::{
    CancelRun, CloseInspector, FocusTaskSearch, NavigateBack, NavigateForward, NewTask,
    OpenSettings, ToggleInspector, ToggleSidebar, TukaApp,
};
use gpui::{
    AppContext as _, AssetSource, BorrowAppContext as _, Entity, KeyBinding, Result, SharedString,
    TitlebarOptions, WindowOptions, px, size,
};
use gpui_component::{Root, ThemeMode};
use std::borrow::Cow;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "macos")]
gpui::actions!(tuka, [HideToTray, CloseToTray, QuitTuka]);

struct TukaAssets;

impl AssetSource for TukaAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = crate::ui::model_icons::load_model_asset(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        match path {
            "tuka/logo.svg" => Ok(Some(Cow::Borrowed(include_bytes!("../assets/tuka.svg")))),
            _ => gpui_kit_assets::AllAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path == "tuka" {
            return Ok(vec!["tuka/logo.svg".into()]);
        }
        if path == "tuka/models" {
            return Ok(crate::ui::model_icons::list_model_assets());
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

    /// Explicitly unhides the macOS application before activating its main window
    /// (pairing cleanly with `cx.hide()` / `NSApplication::hide`).
    pub fn unhide_app() {
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).unhide(None);
        }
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
    use windows_sys::Win32::System::Memory::SetProcessWorkingSetSize;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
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

    /// Gently asks Windows to move cold working-set pages to the standby list once the app is
    /// parked in the system tray, without losing any application state.
    pub fn trim_working_set() {
        unsafe {
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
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

struct MainWindowHost {
    rt: tokio::runtime::Handle,
    sidecar: SidecarManager,
    api: ApiClient,
    preferences_path: PathBuf,
    has_tray: bool,
    main_window: Option<gpui::WindowHandle<Root>>,
    app_entity: Option<Entity<TukaApp>>,
    #[cfg(target_os = "macos")]
    reopen_state: Option<WindowReopenState>,
}

impl gpui::Global for MainWindowHost {}

enum WindowCloseDisposition {
    Cancel,
    Hide { show_hint: bool },
    Quit,
}

fn prepare_close_or_hide_window(
    window: &mut gpui::Window,
    app_view: &Entity<TukaApp>,
    has_tray: bool,
    cx: &mut gpui::App,
) -> WindowCloseDisposition {
    if !has_tray && app_view.update(cx, |app, cx| app.confirm_close(cx)) {
        return WindowCloseDisposition::Cancel;
    }
    let show_hint = app_view.update(cx, |app, _| app.save_window_preferences(window, has_tray));
    if !has_tray {
        WindowCloseDisposition::Quit
    } else {
        WindowCloseDisposition::Hide { show_hint }
    }
}

fn spawn_tray_hint_dialog(cx: &mut gpui::App) {
    cx.spawn(async move |_| {
        let description = if cfg!(target_os = "macos") {
            "点击顶部菜单栏或程序坞中的 Tuka 图标可重新打开窗口，或在托盘菜单中按 ⌘Q 完全退出。"
        } else {
            "点击系统托盘中的 Tuka 图标可重新打开窗口。"
        };
        rfd::AsyncMessageDialog::new()
            .set_title("Tuka 已最小化到托盘")
            .set_description(description)
            .show()
            .await;
    })
    .detach();
}

/// Handles hiding or destroying the main window when the user dismisses it to the tray/menu bar.
///
/// - **macOS**: captures lightweight session/draft state, clears caches, and returns `true` so
///   GPUI destroys the `MacWindow`, `CAMetalLayer`, and ~84–96 MB of `IOSurface` framebuffers
///   while keeping `tukad` and the menu bar icon running.
/// - **Windows / Linux**: clears decoded image caches, hides the HWND, gently trims the Windows
///   working set, and returns `false` to keep the hidden window ready for instant restore.
fn finish_hide_to_tray(
    window: &mut gpui::Window,
    app_view: Option<&Entity<TukaApp>>,
    show_hint: bool,
    cx: &mut gpui::App,
) -> bool {
    #[cfg(target_os = "macos")]
    {
        let reopen_state = app_view.map(|view| view.read(cx).capture_reopen_state(cx));
        if let Some(view) = app_view {
            view.update(cx, |app, cx| app.release_background_caches(window, cx));
        }
        if cx.has_global::<MainWindowHost>() {
            cx.update_global::<MainWindowHost, _>(|host, _| {
                host.reopen_state = reopen_state;
                host.main_window = None;
                host.app_entity = None;
            });
        }
        if show_hint {
            spawn_tray_hint_dialog(cx);
        } else {
            cx.defer(|cx| {
                if cx.windows().is_empty() {
                    cx.hide();
                }
            });
        }
        true
    }

    #[cfg(not(target_os = "macos"))]
    {
        if let Some(view) = app_view {
            view.update(cx, |app, cx| app.release_background_caches(window, cx));
        }
        #[cfg(target_os = "windows")]
        {
            win_window::hide_main_window();
            win_window::trim_working_set();
        }
        #[cfg(not(target_os = "windows"))]
        cx.hide();
        if show_hint {
            spawn_tray_hint_dialog(cx);
        }
        false
    }
}

fn open_main_window(start_hidden: bool, cx: &mut gpui::App) {
    let Some((rt, sidecar, api, preferences_path, has_tray, reopen_state)) =
        cx.try_global::<MainWindowHost>().map(|host| {
            (
                host.rt.clone(),
                host.sidecar.clone(),
                host.api.clone(),
                host.preferences_path.clone(),
                host.has_tray,
                {
                    #[cfg(target_os = "macos")]
                    {
                        host.reopen_state.clone()
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        ()
                    }
                },
            )
        })
    else {
        return;
    };

    #[cfg(target_os = "macos")]
    cx.update_global::<MainWindowHost, _>(|host, _| {
        host.reopen_state = None;
    });

    let preferences = ui::preferences::DesktopPreferences::load(&preferences_path);
    let bounds = preferences.window_bounds(cx);
    let window_opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(size(px(980.), px(640.))),
        show: !start_hidden,
        focus: !start_hidden,
        titlebar: Some(TitlebarOptions {
            title: Some("Tuka".into()),
            appears_transparent: cfg!(target_os = "windows"),
            traffic_light_position: None,
        }),
        ..Default::default()
    };

    let mut app_entity: Option<Entity<TukaApp>> = None;
    let main_window = cx
        .open_window(window_opts, |window, cx| {
            #[cfg(target_os = "windows")]
            win_window::record_hwnd(window);

            ui::theme::apply(
                if preferences.dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                },
                preferences.ui_scale_pct,
                preferences.ui_text_smoothing,
                window,
                cx,
            );

            let view = cx.new(|cx| {
                TukaApp::new(
                    rt.clone(),
                    sidecar.clone(),
                    api.clone(),
                    preferences.clone(),
                    preferences_path.clone(),
                    window,
                    cx,
                )
            });

            #[cfg(target_os = "macos")]
            if let Some(state) = reopen_state {
                view.update(cx, |app, cx| app.restore_reopen_state(state, window, cx));
            }
            #[cfg(not(target_os = "macos"))]
            let _ = reopen_state;

            let app_for_close = view.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                let upgraded = app_for_close.upgrade();
                let disposition = if let Some(app_view) = &upgraded {
                    prepare_close_or_hide_window(window, app_view, has_tray, cx)
                } else if has_tray {
                    WindowCloseDisposition::Hide { show_hint: false }
                } else {
                    WindowCloseDisposition::Quit
                };
                match disposition {
                    WindowCloseDisposition::Cancel => false,
                    WindowCloseDisposition::Quit => {
                        cx.quit();
                        true
                    }
                    WindowCloseDisposition::Hide { show_hint } => {
                        finish_hide_to_tray(window, upgraded.as_ref(), show_hint, cx)
                    }
                }
            });
            app_entity = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        })
        .ok();

    if cx.has_global::<MainWindowHost>() {
        cx.update_global::<MainWindowHost, _>(|host, _| {
            host.main_window = main_window;
            host.app_entity = app_entity;
        });
    }
}

fn open_or_activate_main_window(cx: &mut gpui::App) {
    #[cfg(target_os = "macos")]
    mac_icon::unhide_app();

    let existing = cx
        .try_global::<MainWindowHost>()
        .and_then(|host| host.main_window);
    if let Some(win) = existing
        && win
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        #[cfg(target_os = "windows")]
        win_window::show_main_window();
        cx.activate(true);
        return;
    }

    open_main_window(false, cx);
    #[cfg(target_os = "windows")]
    win_window::show_main_window();
    cx.activate(true);
}

#[cfg(target_os = "macos")]
fn hide_or_quit_main_window(cx: &mut gpui::App) {
    let Some((main_window, app_view, has_tray)) = cx
        .try_global::<MainWindowHost>()
        .map(|host| (host.main_window, host.app_entity.clone(), host.has_tray))
    else {
        cx.quit();
        return;
    };

    if let (Some(win), Some(view)) = (main_window, app_view) {
        let outcome = win.update(cx, |_, window, cx| {
            let disposition = prepare_close_or_hide_window(window, &view, has_tray, cx);
            match disposition {
                WindowCloseDisposition::Cancel => {}
                WindowCloseDisposition::Quit => cx.quit(),
                WindowCloseDisposition::Hide { show_hint } => {
                    if finish_hide_to_tray(window, Some(&view), show_hint, cx) {
                        window.remove_window();
                    }
                }
            }
        });
        if let Err(err) = outcome {
            tracing::warn!(error = %err, "main window unavailable during hide/quit");
            if has_tray {
                cx.update_global::<MainWindowHost, _>(|host, _| {
                    host.main_window = None;
                    host.app_entity = None;
                });
                cx.hide();
            } else {
                cx.quit();
            }
        }
    } else if has_tray {
        cx.hide();
    } else {
        cx.quit();
    }
}

#[cfg(target_os = "macos")]
fn defer_hide_or_quit_main_window(cx: &mut gpui::App) {
    // Global actions triggered via shortcuts or menu items can fire while GPUI is
    // actively updating the focused window; defer until the window handle is returned.
    cx.defer(|cx| {
        hide_or_quit_main_window(cx);
    });
}

fn show_fatal_startup_error(msg: &str) {
    eprintln!("{msg}");
    #[cfg(any(target_os = "windows", target_os = "macos"))]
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
    let tokio_rt = Rc::new(Cell::new(Some(tokio_rt)));
    #[cfg(target_os = "macos")]
    let tokio_for_native_quit = tokio_rt.clone();

    let sidecar = SidecarManager::start_or_connect().unwrap_or_else(|err| {
        show_fatal_startup_error(&format!("无法启动本地 tukad 引擎：{err}"));
        std::process::exit(1);
    });
    let endpoint = sidecar.endpoint();
    let preferences_path = std::path::Path::new(&endpoint.data_dir).join("desktop-ui.json");
    let api = ApiClient::new(endpoint);

    let (tray_tx, tray_rx) = async_channel::unbounded::<TrayCommand>();

    let start_hidden = autostart::is_autostart_launch();
    let autostart_status = autostart::status();

    let gpui_http = Arc::new(crate::http::ReqwestHttpClient::new(rt_handle.clone()));
    let app = gpui_platform::application()
        .with_assets(TukaAssets)
        .with_http_client(gpui_http);
    let sidecar_for_run = sidecar.clone();

    app.on_reopen(|cx| {
        open_or_activate_main_window(cx);
    });

    app.run(move |cx| {
        #[cfg(target_os = "macos")]
        mac_icon::apply_dock_icon();

        gpui_component::init(cx);
        ui::theme::init_bundled_fonts(cx);
        cx.bind_keys(app_key_bindings());

        #[cfg(target_os = "macos")]
        {
            use gpui::{Menu, MenuItem};
            cx.set_menus([
                Menu::new("Tuka").items([
                    MenuItem::action("设置…", OpenSettings),
                    MenuItem::separator(),
                    MenuItem::action("收起到菜单栏", HideToTray),
                    MenuItem::action("完全退出 Tuka", QuitTuka),
                ]),
                Menu::new("文件").items([
                    MenuItem::action("新建对话", NewTask),
                    MenuItem::action("关闭窗口", CloseToTray),
                ]),
                Menu::new("视图").items([
                    MenuItem::action("切换侧栏", ToggleSidebar),
                    MenuItem::action("切换检视器", ToggleInspector),
                ]),
            ]);
        }

        if let Some(tray_handle) = setup_tray(
            tray_tx,
            autostart_status.supported,
            autostart_status.enabled,
        ) {
            cx.set_global(tray_handle);
        }

        // AppKit can terminate the process without returning from app.run().
        #[cfg(target_os = "macos")]
        {
            let sidecar = sidecar_for_run.clone();
            cx.on_app_quit(move |_| {
                let runtime = tokio_for_native_quit.take();
                let sidecar = sidecar.clone();
                let (done_tx, done_rx) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    if let Some(runtime) = runtime {
                        runtime.shutdown_background();
                    }
                    sidecar.shutdown();
                    let _ = done_tx.try_send(());
                });
                async move {
                    let _ = done_rx.recv().await;
                }
            })
            .detach();
        }

        let has_tray = cx.try_global::<TrayHandle>().is_some();
        let start_hidden = start_hidden && has_tray;
        cx.set_global(MainWindowHost {
            rt: rt_handle.clone(),
            sidecar: sidecar_for_run.clone(),
            api: api.clone(),
            preferences_path: preferences_path.clone(),
            has_tray,
            main_window: None,
            app_entity: None,
            #[cfg(target_os = "macos")]
            reopen_state: None,
        });

        // On macOS autostart (`--autostart`), defer window creation until the user clicks the
        // menu bar or Dock icon so zero window `IOSurface`/Metal buffers are allocated while idle.
        if !(cfg!(target_os = "macos") && start_hidden) {
            open_main_window(start_hidden, cx);
        }

        #[cfg(target_os = "macos")]
        {
            cx.on_action(|_: &HideToTray, cx| {
                defer_hide_or_quit_main_window(cx);
            });

            cx.on_action(|_: &CloseToTray, cx| {
                defer_hide_or_quit_main_window(cx);
            });

            cx.on_action(|_: &QuitTuka, cx| {
                cx.defer(|cx| {
                    let existing = cx
                        .try_global::<MainWindowHost>()
                        .map(|host| (host.main_window, host.app_entity.clone()));
                    if let Some((Some(win), Some(view))) = existing {
                        if let Err(err) = win.update(cx, |_, window, cx| {
                            view.update(cx, |app, cx| app.request_quit(window, cx))
                        }) {
                            tracing::warn!(error = %err, "main window unavailable during quit");
                            if !view.update(cx, |app, cx| app.confirm_close(cx)) {
                                cx.quit();
                            }
                        }
                    } else {
                        cx.quit();
                    }
                });
            });
        }
        cx.spawn(async move |cx| {
            while let Ok(cmd) = tray_rx.recv().await {
                match cmd {
                    TrayCommand::ShowWindow => {
                        let _ = cx.update(|cx| {
                            open_or_activate_main_window(cx);
                        });
                    }
                    TrayCommand::ToggleAutostart => {
                        let _ = cx.update(|cx| {
                            let target_enabled = !autostart::is_enabled();
                            let app_entity = cx
                                .try_global::<MainWindowHost>()
                                .and_then(|host| host.app_entity.clone());
                            if let Some(app_view) = app_entity {
                                app_view.update(cx, |this, cx| {
                                    this.toggle_autostart(target_enabled, cx);
                                });
                            } else {
                                let actual_enabled = match autostart::set_enabled(target_enabled) {
                                    Ok(status) => status.enabled,
                                    Err(err) => {
                                        tracing::warn!(error = %err, "toggle autostart from tray failed");
                                        autostart::is_enabled()
                                    }
                                };
                                if let Some(tray) = cx.try_global::<TrayHandle>() {
                                    tray.set_autostart_checked(actual_enabled);
                                }
                            }
                        });
                    }
                    TrayCommand::QuitApp => {
                        let _ = cx.update(|cx| {
                            let existing = cx
                                .try_global::<MainWindowHost>()
                                .map(|host| (host.main_window, host.app_entity.clone()));
                            if let Some((Some(win), Some(view))) = existing {
                                #[cfg(target_os = "windows")]
                                win_window::show_main_window();
                                cx.activate(true);
                                if win
                                    .update(cx, |_, window, cx| {
                                        view.update(cx, |app, cx| app.request_quit(window, cx))
                                    })
                                    .is_err()
                                {
                                    cx.quit();
                                }
                            } else {
                                cx.quit();
                            }
                        });
                    }
                }
            }
        })
        .detach();

        if !start_hidden {
            cx.activate(true);
        }
    });

    if let Some(runtime) = tokio_rt.take() {
        runtime.shutdown_timeout(Duration::from_millis(200));
    }
    sidecar.shutdown();
}

#[cfg(target_os = "macos")]
fn app_key_bindings() -> Vec<KeyBinding> {
    macos_key_bindings()
}

#[cfg(not(target_os = "macos"))]
fn app_key_bindings() -> Vec<KeyBinding> {
    non_macos_key_bindings()
}

#[allow(dead_code)]
fn macos_key_bindings() -> Vec<KeyBinding> {
    vec![
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-q", HideToTray, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-w", CloseToTray, None),
        KeyBinding::new("cmd-n", NewTask, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new("cmd-k", FocusTaskSearch, None),
        KeyBinding::new("cmd-alt-b", ToggleInspector, None),
        KeyBinding::new("cmd-shift-b", CloseInspector, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-[", NavigateBack, None),
        KeyBinding::new("cmd-]", NavigateForward, None),
        KeyBinding::new("escape", CancelRun, None),
    ]
}

#[allow(dead_code)]
fn non_macos_key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("ctrl-n", NewTask, None),
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-k", FocusTaskSearch, None),
        KeyBinding::new("ctrl-alt-b", ToggleInspector, None),
        KeyBinding::new("ctrl-shift-b", CloseInspector, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("alt-left", NavigateBack, None),
        KeyBinding::new("alt-right", NavigateForward, None),
        KeyBinding::new("escape", CancelRun, None),
    ]
}

#[cfg(test)]
mod keybinding_tests {
    use super::*;

    #[test]
    fn macos_and_non_macos_key_bindings_parse_cleanly_including_right_sidebar_shortcuts() {
        let mac = macos_key_bindings();
        let win = non_macos_key_bindings();
        assert_eq!(mac.len(), if cfg!(target_os = "macos") { 11 } else { 9 });
        assert_eq!(win.len(), 9);
        #[cfg(target_os = "macos")]
        {
            use gpui::Action as _;
            assert!(mac.iter().any(|b| {
                b.action().name() == HideToTray.name()
                    && b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == "q"
                    && b.keystrokes()[0].modifiers().platform
            }));
            assert!(mac.iter().any(|b| {
                b.action().name() == CloseToTray.name()
                    && b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == "w"
                    && b.keystrokes()[0].modifiers().platform
            }));
            assert!(!mac.iter().any(|b| b.action().name() == QuitTuka.name()));
        }
    }

    #[test]
    fn tuka_assets_serves_all_model_logos() {
        let assets = TukaAssets;
        let listed = assets.list("tuka/models").unwrap();
        assert_eq!(listed.len(), 4);
        for path in listed {
            let data = assets
                .load(path.as_ref())
                .unwrap()
                .unwrap_or_else(|| panic!("asset {path} should load from TukaAssets"));
            assert!(!data.is_empty(), "asset {path} should not be empty");
        }
    }
}
