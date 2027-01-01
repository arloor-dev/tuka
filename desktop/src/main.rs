#![cfg_attr(
    not(any(test, debug_assertions, feature = "timeline-bench")),
    windows_subsystem = "windows"
)]

mod api;
mod autostart;
mod http;
mod instance;
mod macos_permissions;
mod markdown;
#[cfg(any(target_os = "macos", windows))]
mod notifications;
mod relay_transport;
mod sidecar;
mod ssh_tunnel;
mod state;
mod system_proxy;
mod target_secrets;
mod database;
mod targets;
mod terminal;
#[cfg(all(target_os = "macos", feature = "timeline-bench"))]
mod terminal_lab;
mod tray;
mod ui;
mod updater;
mod window_host;

use crate::api::client::ApiClient;
use crate::sidecar::SidecarManager;
use crate::tray::{TrayCommand, TrayHandle, setup_tray};
use crate::ui::app_shell::{
    CancelRun, CloseInspector, CloseWorkbenchTab, FocusTaskSearch, NavigateBack, NavigateForward,
    NewSideChat, NewTask, NewWorkbenchTab, OpenSettings, SaveDocument, ToggleInspector,
    ToggleOverview, ToggleSidebar, TukaApp, WindowReopenState,
};
use crate::updater::{UpdateManager, UpdatePhase, UpdateSettings};
use gpui::{
    AppContext as _, AssetSource, BorrowAppContext as _, Entity, KeyBinding, QuitMode, Result,
    SharedString, TitlebarOptions, WindowOptions, point, px, size,
};
use gpui_component::{Root, ThemeMode};
use std::borrow::Cow;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// Platforms where closing/hiding to the tray destroys the GPUI window (releasing GPU
/// framebuffers / swapchains and UI entities) and `--autostart` defers initial window creation.
const DESTROY_WINDOW_ON_HIDE: bool = cfg!(any(target_os = "macos", target_os = "windows"));

const SIDECAR_WATCHDOG_BASE_INTERVAL: Duration = Duration::from_secs(5);
const SIDECAR_WATCHDOG_MAX_BACKOFF: Duration = Duration::from_secs(30);

#[cfg(target_os = "macos")]
gpui::actions!(
    tuka,
    [
        ManageInstances,
        MinimizeCurrentWindow,
        HideToTray,
        CloseToTray,
        QuitTuka,
        CheckForUpdates,
        ToggleFullscreen
    ]
);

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
    use crate::tray::TrayCommand;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject};
    use objc2::{AnyThread, DeclaredClass, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSApplication, NSApplicationDidBecomeActiveNotification,
        NSApplicationDidUnhideNotification, NSImage,
    };
    use objc2_foundation::{MainThreadMarker, NSData, NSNotification, NSNotificationCenter};

    const APP_ICON_ICNS: &[u8] = include_bytes!("../assets/tuka.icns");

    struct ActivationObserverIvars {
        tx: async_channel::Sender<TrayCommand>,
    }

    define_class!(
        // SAFETY: `NSObject` has no subclassing requirements and
        // `TukaMacActivationObserver` does not implement `Drop`.
        #[unsafe(super(NSObject))]
        #[name = "TukaMacActivationObserver"]
        #[ivars = ActivationObserverIvars]
        struct TukaMacActivationObserver;

        impl TukaMacActivationObserver {
            #[unsafe(method(handleAppActivated:))]
            fn handle_app_activated(&self, _notification: Option<&NSNotification>) {
                let _ = self.ivars().tx.send_blocking(TrayCommand::ReopenIfParked);
            }
        }
    );

    impl TukaMacActivationObserver {
        fn new(tx: async_channel::Sender<TrayCommand>) -> Retained<Self> {
            let this = Self::alloc().set_ivars(ActivationObserverIvars { tx });
            unsafe { msg_send![super(this), init] }
        }
    }

    /// Observes macOS application activation / unhide notifications so clicking the Dock icon,
    /// `Cmd+Tab` switching, or secondary-instance activation reopens the main window even when
    /// `NSApplication::hide` parked the app with zero windows and AppKit skipped
    /// `applicationShouldHandleReopen:hasVisibleWindows:`.
    pub struct MacActivationObserver {
        observer: Retained<TukaMacActivationObserver>,
    }

    impl gpui::Global for MacActivationObserver {}

    impl MacActivationObserver {
        pub fn install(tx: async_channel::Sender<TrayCommand>) -> Option<Self> {
            let Some(mtm) = MainThreadMarker::new() else {
                tracing::warn!("MacActivationObserver::install called off the macOS main thread");
                return None;
            };
            let app = NSApplication::sharedApplication(mtm);
            Some(Self::install_for_object(tx, Some(app.as_ref())))
        }

        fn install_for_object(
            tx: async_channel::Sender<TrayCommand>,
            object: Option<&AnyObject>,
        ) -> Self {
            let observer = TukaMacActivationObserver::new(tx);
            let center = NSNotificationCenter::defaultCenter();
            unsafe {
                center.addObserver_selector_name_object(
                    observer.as_ref(),
                    sel!(handleAppActivated:),
                    Some(NSApplicationDidBecomeActiveNotification),
                    object,
                );
                center.addObserver_selector_name_object(
                    observer.as_ref(),
                    sel!(handleAppActivated:),
                    Some(NSApplicationDidUnhideNotification),
                    object,
                );
            }
            Self { observer }
        }
    }

    impl Drop for MacActivationObserver {
        fn drop(&mut self) {
            let center = NSNotificationCenter::defaultCenter();
            unsafe {
                center.removeObserver(self.observer.as_ref());
            }
        }
    }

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

    pub fn install_window_menu() {
        use objc2_foundation::NSString;

        let mtm = MainThreadMarker::new().expect("menus run on the main thread");
        let app = NSApplication::sharedApplication(mtm);
        let main = app.mainMenu().expect("GPUI installed the main menu");
        let windows = main
            .itemWithTitle(&NSString::from_str("窗口"))
            .and_then(|item| item.submenu())
            .expect("窗口 submenu");
        // GPUI 0.3 only registers the literal English title "Window". Let AppKit
        // own the live window list and both directions of system window cycling.
        // SAFETY: standard AppKit one-sender actions, resolved via the responder chain.
        unsafe {
            for (index, (label, action)) in [
                ("缩放", sel!(performZoom:)),
                ("将所有窗口移到前面", sel!(arrangeInFront:)),
            ]
            .into_iter()
            .enumerate()
            {
                windows.insertItemWithTitle_action_keyEquivalent_atIndex(
                    &NSString::from_str(label),
                    Some(action),
                    &NSString::from_str(""),
                    (index + 1) as _,
                );
            }
            if let Some(menu) = main.itemAtIndex(0).and_then(|item| item.submenu()) {
                menu.insertItemWithTitle_action_keyEquivalent_atIndex(
                    &NSString::from_str("隐藏 Tuka"),
                    Some(sel!(hide:)),
                    &NSString::from_str("h"),
                    3,
                );
            }
        }
        app.setWindowsMenu(Some(&windows));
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
        use objc2_foundation::NSString;

        #[test]
        fn embedded_icns_decodes_as_nsimage() {
            let image = load_app_icon().expect("embedded tuka.icns should decode via NSImage");
            let size = image.size();
            assert!(size.width > 0.0 && size.height > 0.0);
        }

        #[test]
        fn activation_observer_forwards_active_and_unhide_notifications_until_dropped() {
            let (tx, rx) = async_channel::unbounded();
            let sender = NSString::from_str("tuka-test-activation-sender");
            let observer = MacActivationObserver::install_for_object(tx, Some(sender.as_ref()));
            let center = NSNotificationCenter::defaultCenter();

            unsafe {
                center.postNotificationName_object(
                    NSApplicationDidUnhideNotification,
                    Some(sender.as_ref()),
                );
                center.postNotificationName_object(
                    NSApplicationDidBecomeActiveNotification,
                    Some(sender.as_ref()),
                );
            }
            assert_eq!(rx.try_recv().ok(), Some(TrayCommand::ReopenIfParked));
            assert_eq!(rx.try_recv().ok(), Some(TrayCommand::ReopenIfParked));
            assert!(rx.try_recv().is_err());

            drop(observer);

            unsafe {
                center.postNotificationName_object(
                    NSApplicationDidBecomeActiveNotification,
                    Some(sender.as_ref()),
                );
            }
            assert!(
                rx.try_recv().is_err(),
                "dropped observer should unregister from NSNotificationCenter"
            );
        }
    }
}

#[cfg(target_os = "windows")]
mod win_window {
    use gpui::Window;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };

    /// Gently asks Windows to move cold working-set pages to the standby list once the app is
    /// parked in the system tray, without losing any application state.
    pub fn trim_working_set() {
        unsafe {
            // windows-sys 0.61 dropped SetProcessWorkingSetSize; flags=0 matches the old call.
            let _ = SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
        }
    }

    pub fn show(window: &Window) {
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Win32(w) = handle.as_raw() else {
            return;
        };
        let raw = w.hwnd.get();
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
    terminals: Rc<std::cell::RefCell<terminal::Manager>>,
    terminal_quit_pending: bool,
    rt: tokio::runtime::Handle,
    sidecar: SidecarManager,
    api: ApiClient,
    updater: UpdateManager,
    preferences_path: PathBuf,
    has_tray: bool,
    opening_window: bool,
    hiding_to_tray: bool,
    showing_tray_hint: bool,
    quitting: bool,
    pending_open_updates: bool,
    #[cfg(any(target_os = "macos", windows))]
    pending_notification_sessions:
        std::collections::HashMap<String, notifications::NotificationTarget>,
    #[cfg(any(target_os = "macos", windows))]
    notifications: notifications::NotificationSender,
    #[cfg(windows)]
    notification_watcher: Option<tokio::task::AbortHandle>,
    #[cfg(windows)]
    notification_policy: notifications::windows::Policy,
    main_window: Option<gpui::WindowHandle<Root>>,
    app_entity: Option<Entity<TukaApp>>,
    windows: window_host::Windows,
}

impl gpui::Global for MainWindowHost {}

#[cfg(any(target_os = "macos", windows))]
impl MainWindowHost {
    fn take_notification_session(&mut self, key: &str, instance: &str) -> Option<String> {
        let target = self.pending_notification_sessions.remove(key)?;
        target
            .instance
            .as_deref()
            .is_none_or(|expected| expected == instance)
            .then_some(target.session)
    }
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn should_reopen_on_os_activation(
    has_main_window: bool,
    opening_window: bool,
    hiding_to_tray: bool,
    showing_tray_hint: bool,
    quitting: bool,
) -> bool {
    !has_main_window && !opening_window && !hiding_to_tray && !showing_tray_hint && !quitting
}

// Keep sweeping when all windows have been parked in the tray.
fn sweep_idle_terminals(cx: &mut gpui::App) {
    let host = cx.global::<MainWindowHost>();
    if host.quitting || host.terminals.borrow().tabs.is_empty() {
        return;
    }
    let visible: Vec<_> = host.windows.slots.iter()
        .filter_map(|slot| slot.view.read(cx).visible_terminal_id())
        .collect();
    if host.terminals.borrow_mut().close_idle(&visible) {
        let views: Vec<_> = host.windows.slots.iter().map(|s| s.view.clone()).collect();
        for view in views {
            view.update(cx, |app, cx| app.prune_closed_terminals(cx));
        }
    }
}

fn quit_with_terminals(cx: &mut gpui::App, confirmed: bool) {
    let Some(host) = cx.try_global::<MainWindowHost>() else {
        cx.quit();
        return;
    };
    if host.terminal_quit_pending {
        return;
    }
    let terminals = host.terminals.clone();
    if !terminals.borrow().live() {
        mark_host_quitting(cx);
        cx.quit();
        return;
    }
    let (local, remote) = terminals.borrow().live_counts();
    let detail =
        format!("将结束 {local} 个本机终端与 {remote} 个远程终端会话，以及其中运行的程序。");
    cx.update_global::<MainWindowHost, _>(|h, _| h.terminal_quit_pending = true);
    cx.spawn(async move |cx| {
        if !confirmed && local + remote > 0 && !terminal::confirm("完全退出 Tuka？", &detail).await
        {
            cx.update(|cx| {
                cx.update_global::<MainWindowHost, _>(|h, _| h.terminal_quit_pending = false)
            });
            return;
        }
        let start = std::time::Instant::now();
        let sessions = terminals.borrow_mut().shutdown();
        while sessions.iter().any(|s| !s.finished_closing())
            && start.elapsed() < Duration::from_millis(1500)
        {
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
        }
        if sessions.iter().any(|s| !s.finished_closing()) {
            tracing::warn!("terminal shutdown deadline exceeded");
        }
        #[cfg(all(target_os = "macos", feature = "timeline-bench"))]
        if terminal_lab::active() {
            assert!(sessions.iter().all(|s| s.finished_closing()), "terminal shutdown deadline exceeded");
            println!("PASS: PTY reaped");
        }
        cx.update(|cx| {
            mark_host_quitting(cx);
            cx.quit()
        });
    })
    .detach();
}

fn mark_host_quitting(cx: &mut gpui::App) {
    if cx.has_global::<MainWindowHost>() {
        cx.update_global::<MainWindowHost, _>(|host, _| {
            host.quitting = true;
            #[cfg(windows)]
            if let Some(watcher) = host.notification_watcher.take() {
                watcher.abort();
            }
            for connection in host.windows.connected.values() {
                connection.api.close_remote();
            }
            host.hiding_to_tray = false;
        });
    }
}

#[cfg(target_os = "macos")]
fn schedule_macos_hide_after_window_close(cx: &mut gpui::App) {
    // Defer past `win.update()` so `MacWindow::drop()` enqueues `[window close]` on the
    // foreground executor first, then spawn our hide pass strictly after `[window close]`.
    // On the red close button (`windowShouldClose:`), AppKit finishes closing the window
    // right after the delegate returns `YES`, so poll briefly if GPUI hasn't dropped the
    // window from `cx.windows()` on the very first turn yet.
    cx.defer(|cx| {
        cx.spawn(async move |cx| {
            for attempt in 0..4 {
                let done = cx
                    .update(|cx| {
                        let should_hide = cx.try_global::<MainWindowHost>().is_some_and(|host| {
                            host.hiding_to_tray
                                && host.main_window.is_none()
                                && !host.opening_window
                                && !host.showing_tray_hint
                                && !host.quitting
                        });
                        if !should_hide {
                            if cx.has_global::<MainWindowHost>() {
                                cx.update_global::<MainWindowHost, _>(|host, _| {
                                    host.hiding_to_tray = false;
                                });
                            }
                            return true;
                        }
                        if cx.windows().is_empty() {
                            cx.hide();
                            if cx.has_global::<MainWindowHost>() {
                                cx.update_global::<MainWindowHost, _>(|host, _| {
                                    host.hiding_to_tray = false;
                                });
                            }
                            return true;
                        }
                        if attempt == 3 {
                            if cx.has_global::<MainWindowHost>() {
                                cx.update_global::<MainWindowHost, _>(|host, _| {
                                    host.hiding_to_tray = false;
                                });
                            }
                            return true;
                        }
                        false
                    });
                if done {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
            }
        })
        .detach();
    });
}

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
    let multiple = cx.global::<MainWindowHost>().windows.slots.len() > 1;
    if (has_tray || multiple) && app_view.update(cx, |app, cx| app.defer_unsafe_close(cx)) {
        return WindowCloseDisposition::Cancel;
    }
    if !has_tray && !multiple && app_view.update(cx, |app, cx| app.confirm_close(cx)) {
        return WindowCloseDisposition::Cancel;
    }
    let show_hint = app_view.update(cx, |app, cx| {
        app.save_window_preferences(window, has_tray && !multiple, cx)
    });
    if !has_tray && !multiple {
        WindowCloseDisposition::Quit
    } else {
        WindowCloseDisposition::Hide { show_hint }
    }
}

fn spawn_tray_hint_dialog(cx: &mut gpui::App) {
    cx.spawn(async move |cx| {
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
        cx.update(|cx| {
            if cx.has_global::<MainWindowHost>() {
                cx.update_global::<MainWindowHost, _>(|host, _| {
                    host.showing_tray_hint = false;
                });
            }
            #[cfg(target_os = "macos")]
            schedule_macos_hide_after_window_close(cx);
            #[cfg(not(target_os = "macos"))]
            if cx.has_global::<MainWindowHost>() {
                cx.update_global::<MainWindowHost, _>(|host, _| {
                    host.hiding_to_tray = false;
                });
            }
        });
    })
    .detach();
}

/// Handles hiding or destroying the main window when the user dismisses it to the tray/menu bar.
///
/// - **macOS / Windows**: captures lightweight session/draft state, clears caches, and returns
///   `true` so GPUI destroys the native window (`MacWindow` / `WindowsWindow`), its GPU
///   framebuffer/swapchain (`IOSurface` / `IDXGISwapChain1`), and all UI entities while keeping
///   `tukad` and the tray/menu bar icon running. On Windows, a short deferred pass also trims the
///   process working set once destruction completes.
/// - **Linux**: clears decoded image caches, hides the app, and returns `false` to keep the
///   hidden window ready for restore.
fn finish_hide_to_tray(
    window: &mut gpui::Window,
    app_view: Option<&Entity<TukaApp>>,
    show_hint: bool,
    cx: &mut gpui::App,
) -> bool {
    if DESTROY_WINDOW_ON_HIDE || cx.global::<MainWindowHost>().windows.slots.len() > 1 {
        let reopen_state = app_view.map(|view| view.read(cx).capture_reopen_state(cx));
        if let Some(view) = app_view {
            view.update(cx, |app, cx| app.release_background_caches(window, cx));
        }
        if cx.has_global::<MainWindowHost>() {
            cx.update_global::<MainWindowHost, _>(|host, _cx| {
                if let Some(i) = host
                    .windows
                    .slots
                    .iter()
                    .position(|s| Some(&s.view) == app_view)
                {
                    let slot = host.windows.slots.remove(i);
                    host.park_remote(&slot.key, slot.view.read(_cx).active_remote_sessions(), _cx);
                    host.windows.last = slot.key.clone();
                    if let Some(state) = reopen_state {
                        host.windows.parked.insert(slot.key, state);
                    }
                }
                host.recent();
                if host.main_window.is_some() {
                    return;
                }
                host.opening_window = false;
                host.hiding_to_tray = cfg!(target_os = "macos") || show_hint;
                host.showing_tray_hint = show_hint;
            });
            window_host::notify_all_views(cx);
        }
        if cx.global::<MainWindowHost>().main_window.is_some() {
            return true;
        }

        if show_hint {
            spawn_tray_hint_dialog(cx);
        } else {
            #[cfg(target_os = "macos")]
            schedule_macos_hide_after_window_close(cx);
        }

        #[cfg(target_os = "windows")]
        cx.spawn(async move |cx| {
            // Wait briefly for DestroyWindow + Window::remove_window + DirectXRenderer::drop
            // to release swapchain and UI allocations before trimming cold pages.
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let _ = cx.update(|cx| {
                if cx.windows().is_empty() {
                    win_window::trim_working_set();
                }
            });
        })
        .detach();

        true
    } else {
        if let Some(view) = app_view {
            view.update(cx, |app, cx| app.release_background_caches(window, cx));
        }
        cx.hide();
        if show_hint {
            spawn_tray_hint_dialog(cx);
        }
        false
    }
}

fn open_main_window(start_hidden: bool, activate_after_open: bool, cx: &mut gpui::App) {
    open_target_window(start_hidden, activate_after_open, None, None, cx)
}

fn open_target_window(
    start_hidden: bool,
    activate_after_open: bool,
    target: Option<ApiClient>,
    picker: Option<gpui::WeakEntity<TukaApp>>,
    cx: &mut gpui::App,
) {
    let Some(host) = cx.try_global::<MainWindowHost>() else {
        return;
    };
    let api = target.unwrap_or_else(|| host.api.clone());
    if api.is_managed_local() && host.sidecar.needs_unlock() {
        if start_hidden {
            return;
        }
        let sidecar = host.sidecar.clone();
        let rt = host.rt.clone();
        cx.spawn(async move |cx| {
            let result = rt.spawn_blocking(move || sidecar.unlock()).await;
            #[cfg(target_os = "macos")]
            if !matches!(result, Ok(Ok(Some(_)))) {
                cx.update(|cx| {
                    cx.global_mut::<MainWindowHost>()
                        .windows
                        .manage_on_local_open = false
                });
            }
            match result {
                Ok(Ok(Some(ep))) => {
                    api.update_endpoint(ep);
                    cx.update(|cx| open_main_window(false, true, cx));
                }
                Ok(Ok(None)) => {}
                Ok(Err(err)) => show_fatal_startup_error(&format!("无法恢复数据库，{err:#}")),
                Err(err) => show_fatal_startup_error(&err.to_string()),
            }
        })
        .detach();
        return;
    }
    let key = api.remote_id().to_string();
    let instance = if api.remote.is_some() {
        api.identity()
    } else {
        host.windows.local_id.clone()
    };
    let identity = if instance.is_empty() {
        key.clone()
    } else {
        instance.clone()
    };
    if host.quitting
        || host.windows.removing.contains(&key)
        || host.windows.pending.contains(&identity)
        || host.windows.pending.contains(&key)
        || host.windows.slots.iter().any(|s| s.key == key)
    {
        return;
    }
    let (rt, updater, has_tray) = (host.rt.clone(), host.updater.clone(), host.has_tray);
    let (sidecar, preferences_path) = match &api.remote {
        Some(r) => (SidecarManager::external(api.endpoint()), r.profile.prefs()),
        None => (host.sidecar.clone(), host.preferences_path.clone()),
    };
    let mut preferences = ui::preferences::DesktopPreferences::load(&preferences_path);
    preferences.merge_global(&host.windows.prefs);
    let reopen_state = cx.update_global::<MainWindowHost, _>(|host, _| {
        host.windows.pending.insert(identity.clone());
        host.windows.pending.insert(key.clone());
        host.opening_window = true;
        host.hiding_to_tray = false;
        host.windows.parked.get(&key).cloned()
    });
    let open_count = cx.global::<MainWindowHost>().windows.slots.len();
    let mut bounds = preferences.window_bounds(cx);
    if !preferences.has_saved_window()
        && open_count > 0
        && let gpui::WindowBounds::Windowed(mut rect) = bounds
    {
        let step = ((open_count % 5) as f32).max(1.0) * 28.0;
        rect.origin.x += px(step);
        rect.origin.y += px(step);
        if let Some(display) = cx
            .displays()
            .into_iter()
            .find(|d| d.bounds().intersects(&rect))
            .or_else(|| cx.primary_display())
        {
            let db = display.bounds();
            let max_x = (db.origin.x + db.size.width - rect.size.width).max(db.origin.x);
            let max_y = (db.origin.y + db.size.height - rect.size.height).max(db.origin.y);
            rect.origin.x = rect.origin.x.min(max_x).max(db.origin.x);
            rect.origin.y = rect.origin.y.min(max_y).max(db.origin.y);
        }
        bounds = gpui::WindowBounds::Windowed(rect);
    }
    let window_opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(size(px(980.), px(640.))),
        show: !start_hidden,
        focus: !start_hidden,
        // The custom title bar handles both dragging and double-clicks on macOS.
        app_owns_titlebar_drag: cfg!(target_os = "macos"),
        titlebar: Some(TitlebarOptions {
            title: Some(format!("Tuka · {}", api.label()).into()),
            appears_transparent: cfg!(any(target_os = "windows", target_os = "macos")),
            traffic_light_position: cfg!(target_os = "macos").then_some(point(px(14.), px(14.))),
        }),
        ..Default::default()
    };

    let app_entity: Rc<std::cell::RefCell<Option<Entity<TukaApp>>>> =
        Rc::new(std::cell::RefCell::new(None));
    let app_entity_for_build = app_entity.clone();
    let slot_api = api.clone();
    #[cfg(any(target_os = "macos", windows))]
    let (notification_key, notification_instance) = (key.clone(), instance.clone());
    let open_task = cx.open_window(window_opts, move |window, cx| {
        ui::theme::apply(
            if preferences.dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            preferences.ui_scale_pct,
            preferences.ui_font_preset,
            preferences.ui_text_smoothing,
            window,
            cx,
        );

        let view = cx.new(|cx| {
            TukaApp::new(
                rt.clone(),
                sidecar.clone(),
                api.clone(),
                updater.clone(),
                (preferences.clone(), preferences_path.clone()),
                window,
                cx,
            )
        });

        #[cfg(any(target_os = "macos", windows))]
        let target = cx.update_global::<MainWindowHost, _>(|host, _| {
            host.take_notification_session(&notification_key, &notification_instance)
        });
        #[cfg(not(any(target_os = "macos", windows)))]
        let target = None;
        if let Some(state) = reopen_state {
            view.update(cx, |app, cx| {
                app.restore_reopen_state(state, target, window, cx)
            });
        } else if let Some(session_id) = target {
            view.update(cx, |app, cx| {
                app.open_session_from_notification(session_id, cx)
            });
        }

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
                    quit_with_terminals(cx, false);
                    false
                }
                WindowCloseDisposition::Hide { show_hint } => {
                    finish_hide_to_tray(window, upgraded.as_ref(), show_hint, cx)
                }
            }
        });
        *app_entity_for_build.borrow_mut() = Some(view.clone());
        cx.new(|cx| Root::new(view, window, cx))
    });

    cx.spawn(async move |cx| {
        let result = open_task.await;
        cx.update(|cx| {
            cx.update_global::<MainWindowHost, _>(|h, _| {
                h.windows.pending.remove(&identity);
                h.windows.pending.remove(&key);
                h.opening_window = !h.windows.pending.is_empty();
            })
        });
        cx.update(|cx| match result {
            Ok(main_window) => {
                let entity = app_entity.borrow_mut().take();
                let mut open_updates = false;
                #[cfg(any(target_os = "macos", windows))]
                let mut pending_notification_session = None;
                if cx.has_global::<MainWindowHost>() {
                    cx.update_global::<MainWindowHost, _>(|host, _cx| {
                        if let Some(view) = entity.clone() {
                            #[cfg(any(target_os = "macos", windows))]
                            {
                                pending_notification_session =
                                    host.take_notification_session(&key, &instance);
                            }
                            #[cfg(target_os = "macos")]
                            if key == "local"
                                && std::mem::take(&mut host.windows.manage_on_local_open)
                            {
                                let manager = view.clone();
                                _cx.defer(move |cx| {
                                    manager.update(cx, |a, cx| a.show_instances(None, cx))
                                });
                            }
                            host.windows.parked.remove(&key);
                            host.watch_remote(&slot_api);
                            host.windows.slots.push(window_host::Slot {
                                key,
                                window: main_window,
                                view,
                                instance,
                            });
                            host.recent();
                            if let Some(msg) = host.windows.error.take() {
                                let view = host.app_entity.clone().unwrap();
                                _cx.defer(move |cx| {
                                    view.update(cx, |a, cx| a.show_instances(Some(msg), cx))
                                });
                            }
                        }
                        open_updates = std::mem::take(&mut host.pending_open_updates);
                    });
                    window_host::finish_picker(picker, None, cx);
                    window_host::notify_all_views(cx);
                }
                #[cfg(any(target_os = "macos", windows))]
                if let Some(session_id) = pending_notification_session
                    && let Some(view) = &entity
                {
                    view.update(cx, |app, cx| {
                        app.open_session_from_notification(session_id, cx)
                    });
                }
                if open_updates && let Some(view) = entity {
                    view.update(cx, |app, cx| app.open_updates_from_external(cx));
                }
                if activate_after_open {
                    #[cfg(target_os = "macos")]
                    mac_icon::unhide_app();

                    let _ = main_window.update(cx, |_, window, _| {
                        #[cfg(windows)]
                        win_window::show(window);
                        window.activate_window()
                    });
                    cx.activate(true);
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to open main window");
                window_host::finish_picker(picker, Some("无法打开实例窗口，请重试".into()), cx);
                if cx.has_global::<MainWindowHost>() {
                    cx.update_global::<MainWindowHost, _>(|host, _cx| {
                        host.opening_window = false;
                        #[cfg(target_os = "macos")]
                        if key == "local" {
                            host.windows.manage_on_local_open = false;
                        }
                        #[cfg(any(target_os = "macos", windows))]
                        host.pending_notification_sessions.remove(&key);
                        host.park_remote(&key, Default::default(), _cx);
                    });
                }
            }
        });
    })
    .detach();
}

fn open_updates_window(cx: &mut gpui::App) {
    #[cfg(target_os = "macos")]
    mac_icon::unhide_app();

    if cx.has_global::<MainWindowHost>() {
        cx.update_global::<MainWindowHost, _>(|host, _| {
            host.hiding_to_tray = false;
        });
    }

    let existing = cx
        .try_global::<MainWindowHost>()
        .map(|host| (host.main_window, host.app_entity.clone()));
    if let Some((Some(win), Some(view))) = existing
        && win
            .update(cx, |_, window, cx| {
                #[cfg(windows)]
                win_window::show(window);
                window.activate_window();
                view.update(cx, |app, cx| app.open_updates_from_external(cx));
            })
            .is_ok()
    {
        cx.activate(true);
        return;
    }

    if cx.has_global::<MainWindowHost>() {
        cx.update_global::<MainWindowHost, _>(|host, _| {
            host.pending_open_updates = true;
        });
    }
    open_main_window(false, true, cx);
}

fn open_or_activate_main_window(cx: &mut gpui::App) {
    #[cfg(target_os = "macos")]
    mac_icon::unhide_app();

    if cx.has_global::<MainWindowHost>() {
        cx.update_global::<MainWindowHost, _>(|host, _| {
            host.hiding_to_tray = false;
        });
    }

    let existing = cx
        .try_global::<MainWindowHost>()
        .and_then(|host| host.main_window);
    if let Some(win) = existing
        && win
            .update(cx, |_, window, _| {
                #[cfg(windows)]
                win_window::show(window);
                window.activate_window()
            })
            .is_ok()
    {
        cx.activate(true);
        return;
    }

    let last = &cx.global::<MainWindowHost>().windows.last;
    if let Some(p) = targets::read()
        .unwrap_or_default()
        .into_iter()
        .find(|p| p.id == *last)
    {
        window_host::connect(p, None, cx)
    } else {
        open_main_window(false, true, cx)
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn refresh_instance_managers(cx: &mut gpui::App) {
    let host = cx.global::<MainWindowHost>();
    let views: Vec<_> = host
        .windows
        .slots
        .iter()
        .filter(|slot| slot.view.read(cx).instance_manager_visible())
        .map(|slot| slot.view.entity_id())
        .collect();
    for view in views {
        cx.notify(view);
    }
}

#[cfg(windows)]
fn deliver_windows_notification(
    api: ApiClient,
    command: notifications::NotificationCommand,
    received: std::time::Instant,
    cx: &mut gpui::App,
) {
    use gpui_component::WindowExt as _;
    use notifications::{NotificationCommand, NotificationKind, windows::Bridge};
    let host = cx.global::<MainWindowHost>();
    if host.quitting {
        return;
    }
    let prefs = host.windows.prefs.notifications;
    if matches!(command, NotificationCommand::ConnectionChanged) {
        refresh_instance_managers(cx);
        return;
    }
    if matches!(command, NotificationCommand::ClearSource) {
        cx.global_mut::<MainWindowHost>()
            .pending_notification_sessions
            .remove(api.remote_id());
        return cx
            .global_mut::<Bridge>()
            .deliver(&api, command, prefs, false);
    }
    let mut reading = false;
    if let NotificationCommand::Show(n) = &command {
        if host.notification_policy.stale(n.kind, received) {
            // Discard old content, but still retract any question it superseded.
            return cx.global_mut::<Bridge>().deliver(
                &api,
                NotificationCommand::Dismiss(n.session_id.clone()),
                prefs,
                false,
            );
        }
        if prefs.suppress_visible_completion
            && prefs.run_finished
            && matches!(n.kind, NotificationKind::RunFinished { failed: false })
            && let Some(slot) = host.windows.slots.iter().find(|slot| {
                slot.key == api.remote_id()
                    && (api.remote.is_none() || slot.instance == api.identity())
            })
            && slot.view.read(cx).is_reading_session(&n.session_id)
        {
            let window = slot.window;
            reading = window
                .update(cx, |_, w, cx| {
                    w.is_window_active() && w.is_visible() && !w.has_active_dialog(cx)
                })
                .unwrap_or(false);
        }
    }
    cx.global_mut::<Bridge>()
        .deliver(&api, command, prefs, reading);
}

#[cfg(any(target_os = "macos", windows))]
fn open_session_from_notification(tag: String, cx: &mut gpui::App) {
    let Some(mut target) = notifications::NotificationTarget::from_tag(&tag) else {
        return;
    };
    let Some(host) = cx.try_global::<MainWindowHost>() else {
        return;
    };
    if host.quitting {
        return;
    }
    // In-process clicks may only target the still-connected source. Never
    // silently dial a saved profile after an explicit disconnect or edit.
    if let Some(instance) = &target.instance
        && !host.windows.connected.get(&target.key).is_some_and(|connection| {
            let api = &connection.api;
            api.identity() == *instance
                && api
                    .remote
                    .as_ref()
                    .is_some_and(|r| !r.closed.load(std::sync::atomic::Ordering::SeqCst))
        })
    {
        return;
    }
    if let Some(slot) = host.windows.slots.iter().find(|slot| {
        target
            .instance
            .as_ref()
            .map_or(slot.key == target.key, |id| &slot.instance == id)
    }) {
        let (key, view) = (slot.key.clone(), slot.view.clone());
        window_host::focus(&key, cx);
        view.update(cx, |app, cx| {
            app.open_session_from_notification(target.session, cx)
        });
        return;
    }
    let profile = if let Some(instance) = &target.instance {
        if let Some(api) = host
            .windows
            .connected
            .values()
            .map(|connection| &connection.api)
            .find(|api| api.identity() == *instance)
        {
            target.key = api.remote_id().to_owned();
        }
        let Some(profile) = targets::read()
            .unwrap_or_default()
            .into_iter()
            .find(|profile| profile.id == target.key)
        else {
            return;
        };
        if (!profile.expected.is_empty() && profile.expected != *instance)
            || host
                .windows
                .connected
                .get(&profile.id)
                .is_some_and(|c| c.api.identity() != *instance)
        {
            return;
        }
        Some(profile)
    } else {
        None
    };
    cx.update_global::<MainWindowHost, _>(|host, _| {
        host.hiding_to_tray = false;
        host.pending_open_updates = false;
        host.pending_notification_sessions
            .insert(target.key.clone(), target);
    });
    if let Some(profile) = profile {
        window_host::connect(profile, None, cx);
    } else {
        window_host::local(cx);
    }
}

#[cfg(target_os = "macos")]
fn reopen_main_window_if_parked(cx: &mut gpui::App) {
    let should_open = cx.try_global::<MainWindowHost>().is_some_and(|host| {
        should_reopen_on_os_activation(
            host.main_window.is_some(),
            host.opening_window,
            host.hiding_to_tray,
            host.showing_tray_hint,
            host.quitting,
        )
    });
    if should_open {
        open_or_activate_main_window(cx);
    }
}

#[cfg(target_os = "macos")]
fn hide_or_quit_main_window(cx: &mut gpui::App) {
    let Some((main_window, app_view, has_tray)) = cx
        .try_global::<MainWindowHost>()
        .map(|host| (host.main_window, host.app_entity.clone(), host.has_tray))
    else {
        quit_with_terminals(cx, false);
        return;
    };

    if let (Some(win), Some(view)) = (main_window, app_view) {
        let outcome = win.update(cx, |_, window, cx| {
            let disposition = prepare_close_or_hide_window(window, &view, has_tray, cx);
            match disposition {
                WindowCloseDisposition::Cancel => {}
                WindowCloseDisposition::Quit => {
                    quit_with_terminals(cx, false);
                }
                WindowCloseDisposition::Hide { show_hint } => {
                    if finish_hide_to_tray(window, Some(&view), show_hint, cx) {
                        window.remove_window();
                    }
                }
            }
        });
        if let Err(err) = outcome {
            tracing::warn!(error = %err, "main window unavailable during hide/quit");
            let remaining = cx.update_global::<MainWindowHost, _>(|host, _| {
                host.windows.slots.retain(|slot| slot.window.window_id() != win.window_id());
                host.recent();
                host.main_window.is_some()
            });
            if remaining { return; }
            if has_tray {
                cx.hide();
            } else {
                quit_with_terminals(cx, false);
            }
        }
    } else if has_tray {
        cx.hide();
    } else {
        quit_with_terminals(cx, false);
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

/// Process-level watchdog that keeps the managed `tukad` sidecar alive even while the main
/// window is destroyed/parked in the tray (when `TukaApp`'s SSE reconnect loop is not running).
fn spawn_sidecar_watchdog(
    rt: &tokio::runtime::Handle,
    sidecar: SidecarManager,
    api: ApiClient,
    base_interval: Duration,
    max_backoff: Duration,
) -> Option<tokio::task::JoinHandle<()>> {
    if !sidecar.endpoint().managed {
        return None;
    }
    Some(rt.spawn(async move {
        let mut delay = base_interval;
        loop {
            tokio::time::sleep(delay).await;
            if sidecar.is_shutting_down() {
                break;
            }
            let sidecar_check = sidecar.clone();
            match tokio::task::spawn_blocking(move || sidecar_check.ensure_running()).await {
                Ok(Ok(Some(new_ep))) => {
                    tracing::warn!(
                        base_url = %new_ep.base_url,
                        "sidecar watchdog respawned exited tukad and updated desktop API endpoint"
                    );
                    api.update_endpoint(new_ep);
                    delay = base_interval;
                }
                Ok(Ok(None)) => {
                    delay = base_interval;
                }
                Ok(Err(err)) => {
                    tracing::warn!(
                        error = %err,
                        retry_secs = delay.as_secs(),
                        "sidecar watchdog failed to respawn tukad"
                    );
                    delay = delay.saturating_mul(2).min(max_backoff);
                }
                Err(err) => {
                    if err.is_cancelled() {
                        break;
                    }
                    tracing::warn!(error = %err, "sidecar watchdog task join failed");
                    delay = delay.saturating_mul(2).min(max_backoff);
                }
            }
        }
    }))
}

fn main() {
    // Relay uses an explicit AWS-LC provider. Preserve ring for other TLS consumers.
    let _ = rustls::crypto::ring::default_provider().install_default();
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--terminal-licenses")) {
        print!("{}", include_str!("terminal/LICENSES.txt"));
        return;
    }
    if std::env::args_os().any(|arg| arg == "--ui-driver") {
        #[cfg(all(debug_assertions, feature = "ui-driver"))]
        if std::env::var("GPUI_KIT_DRIVER").as_deref() == Ok("stdin") {
            return ui::chat_view::bench::driver::run();
        }
        eprintln!(
            "--ui-driver requires a Debug build with --features ui-driver and GPUI_KIT_DRIVER=stdin"
        );
        std::process::exit(2);
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--timeline-bench")) {
        #[cfg(all(target_os = "macos", feature = "timeline-bench"))]
        if terminal_lab::dispatch() {
            return;
        }
        #[cfg(feature = "timeline-bench")]
        return ui::chat_view::bench::run(std::env::var("TUKA_BENCH_SCENE").expect("scene"));
        #[cfg(not(feature = "timeline-bench"))]
        {
            eprintln!("Build with --features timeline-bench");
            std::process::exit(2);
        }
    }
    use tracing_subscriber::layer::{Layer as _, SubscriberExt as _};
    use tracing_subscriber::util::SubscriberInitExt as _;

    let console = tracing_subscriber::fmt::layer().with_filter(
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
            .add_directive("vte=off".parse().unwrap())
            .add_directive("portable_pty=off".parse().unwrap()),
    );
    let tracing = tracing_subscriber::registry().with(console);
    #[cfg(target_os = "macos")]
    let tracing = {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        use tracing_subscriber::filter::filter_fn;

        let log_dir = instance::resolve_data_dir().join("logs");
        let log_file = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&log_dir)
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(log_dir.join("desktop.log"))
            });
        let file_layer = match log_file {
            Ok(file) => Some(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(std::sync::Mutex::new(file))
                    .with_filter(filter_fn(|metadata| {
                        *metadata.level() <= tracing::Level::INFO
                            && matches!(metadata.target(), "tuka::session_load" | "tuka::bootstrap" | "tuka::relay")
                    })),
            ),
            Err(err) => {
                eprintln!("could not open desktop log: {err}");
                None
            }
        };
        tracing.with(file_layer)
    };
    tracing.init();

    let start_hidden = autostart::is_autostart_launch();
    let single_instance_dir =
        instance::should_enforce_single_instance().then(instance::resolve_data_dir);
    let _instance_guard = if let Some(data_dir) = single_instance_dir.as_deref() {
        match instance::acquire_for_data_dir(data_dir) {
            Ok(instance::InstanceLockOutcome::Acquired(guard)) => Some(guard),
            Ok(instance::InstanceLockOutcome::AlreadyRunning {
                existing_pid,
                lock_path,
            }) => {
                let activated = if start_hidden {
                    false
                } else {
                    instance::activate_existing_instance_for_data_dir(data_dir, existing_pid)
                };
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

    // First-install Gatekeeper: after the user has allowed this launch (仍要打开 /
    // 右键打开), strip quarantine before spawning bundled helpers such as tukad.
    #[cfg(target_os = "macos")]
    updater::maybe_clear_running_macos_app_quarantine();

    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("start tokio runtime");
    let rt_handle = tokio_rt.handle().clone();
    let tokio_rt = Rc::new(Cell::new(Some(tokio_rt)));
    #[cfg(target_os = "macos")]
    let tokio_for_native_quit = tokio_rt.clone();

    let sidecar = SidecarManager::start_or_connect(start_hidden).unwrap_or_else(|err| {
        show_fatal_startup_error(&format!("无法启动本地 tukad 引擎：{err}"));
        std::process::exit(1);
    });
    let endpoint = sidecar.endpoint();
    let client_dir = if endpoint.data_dir.is_empty() {
        instance::resolve_data_dir()
    } else {
        PathBuf::from(&endpoint.data_dir)
    };
    let preferences_path = client_dir.join("desktop-ui.json");
    let mut initial_prefs = ui::preferences::DesktopPreferences::load(&preferences_path);
    let channel = initial_prefs
        .update_channel
        .unwrap_or_else(updater::UpdateChannel::installed);
    // Persist implicit Alpha enrollment before a promotion can change the installed version.
    if initial_prefs.update_channel.is_none() && channel == updater::UpdateChannel::Alpha {
        initial_prefs.update_channel = Some(channel);
        if let Err(error) = initial_prefs.save(&preferences_path) {
            tracing::warn!(%error, "saving initial update channel failed");
        }
    }
    let updater = UpdateManager::new(
        rt_handle.clone(),
        client_dir,
        UpdateSettings {
            channel,
            auto_check: initial_prefs.auto_check_updates,
            auto_download: initial_prefs.auto_download_updates,
            download_source: initial_prefs.update_download_source,
            skipped_version: initial_prefs.skipped_update_version.clone(),
        },
    );
    let mut update_loop = Some(updater.spawn_background_loop());
    let managed = endpoint.managed;
    let api = ApiClient::new(endpoint);
    let local_id = if managed && !sidecar.needs_unlock() {
        std::fs::read_to_string(preferences_path.with_file_name("instance-id"))
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                rt_handle.block_on(async {
                    tokio::time::timeout(Duration::from_secs(2), api.capabilities(false))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .map(|c| c.instance_id)
                        .unwrap_or_default()
                })
            })
    } else {
        String::new()
    };

    let mut sidecar_watchdog = spawn_sidecar_watchdog(
        &rt_handle,
        sidecar.clone(),
        api.clone(),
        SIDECAR_WATCHDOG_BASE_INTERVAL,
        SIDECAR_WATCHDOG_MAX_BACKOFF,
    );

    let (tray_tx, tray_rx) = async_channel::unbounded::<TrayCommand>();
    let _activation_listener = single_instance_dir.as_deref().and_then(|dir| {
        let tx = tray_tx.clone();
        instance::start_activation_listener(dir, move || {
            let _ = tx.send_blocking(TrayCommand::ShowWindow);
        })
    });

    let autostart_status = autostart::status();

    let gpui_http = Arc::new(crate::http::ReqwestHttpClient::new(rt_handle.clone()));
    let app = gpui_platform::application()
        .with_assets(TukaAssets)
        .with_http_client(gpui_http);
    let sidecar_for_run = sidecar.clone();

    app.on_reopen(|cx| {
        open_or_activate_main_window(cx);
    });

    let terminals = Rc::new(std::cell::RefCell::new(terminal::Manager::default()));
    let terminal_guard = terminals.clone();
    app.run(move |cx| {
        #[cfg(windows)]
        cx.set_app_identity(notifications::windows::app_id(), "Tuka");
        #[cfg(target_os = "macos")]
        mac_icon::apply_dock_icon();

        gpui_component::init(cx);
        ui::theme::init_bundled_fonts(cx);
        ui::init_terminal_settings(cx);
        cx.bind_keys(app_key_bindings());

        #[cfg(target_os = "macos")]
        {
            use gpui::{Menu, MenuItem};
            cx.set_menus([
                Menu::new("Tuka").items([
                    MenuItem::action("设置…", OpenSettings),
                    MenuItem::action("检查更新…", CheckForUpdates),
                    MenuItem::separator(),
                    MenuItem::action("收起到菜单栏", HideToTray),
                    MenuItem::action("完全退出 Tuka", QuitTuka),
                ]),
                Menu::new("文件").items([
                    MenuItem::action("新建对话", NewTask),
                    MenuItem::action("关闭窗口", CloseToTray),
                ]),
                Menu::new("视图").items([
                    MenuItem::action("切换左侧栏", ToggleSidebar),
                    MenuItem::action("切换概览", ToggleOverview),
                    MenuItem::action("切换右侧边栏", ToggleInspector),
                    MenuItem::action("新建侧边会话", NewSideChat),
                    MenuItem::separator(),
                    MenuItem::action("切换全屏", ToggleFullscreen),
                ]),
                Menu::new("窗口").items([
                    // AppKit auto-assigns Cmd+M to performMiniaturize: even with an empty key.
                    MenuItem::action("最小化", MinimizeCurrentWindow),
                    MenuItem::separator(),
                    MenuItem::action("管理实例…", ManageInstances),
                ]),
            ]);
            mac_icon::install_window_menu();
            cx.set_dock_menu(vec![MenuItem::action("管理实例…", ManageInstances)]);
            cx.on_action(|_: &MinimizeCurrentWindow, cx| {
                if let Some(window) = cx.active_window() {
                    cx.defer(move |cx| {
                        let _ = window.update(cx, |_, window, _| window.minimize_window());
                    });
                }
            });
            cx.on_action(|_: &ManageInstances, cx| cx.defer(window_host::manage_instances));
        }

        #[cfg(target_os = "macos")]
        let tray_tx_for_activation = tray_tx.clone();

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
            cx.on_app_quit(move |cx| {
                if let Some(host)=cx.try_global::<MainWindowHost>() {host.terminals.borrow_mut().shutdown();}
                mark_host_quitting(cx);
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
        if has_tray && DESTROY_WINDOW_ON_HIDE {
            cx.set_quit_mode(QuitMode::Explicit);
        }
        let start_hidden = start_hidden && has_tray;
        #[cfg(any(target_os = "macos", windows))]
        let (notification_tx, notification_rx) = async_channel::bounded(64);
        cx.set_global(MainWindowHost {
            terminals, terminal_quit_pending: false,
            rt: rt_handle.clone(),
            sidecar: sidecar_for_run.clone(),
            api: api.clone(),
            updater: updater.clone(),
            preferences_path: preferences_path.clone(),
            has_tray,
            opening_window: false,
            hiding_to_tray: false,
            showing_tray_hint: false,
            quitting: false,
            pending_open_updates: false,
            #[cfg(any(target_os = "macos", windows))]
            pending_notification_sessions: Default::default(),
            #[cfg(any(target_os = "macos", windows))]
            notifications: notification_tx.clone(),
            #[cfg(windows)]
            notification_watcher: None,
            #[cfg(windows)]
            notification_policy: Default::default(),
            main_window: None,
            app_entity: None,
            windows: window_host::Windows {
                prefs: initial_prefs.clone(),
                local_id,
                ..Default::default()
            },
        });

        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(30)).await;
                cx.update(sweep_idle_terminals);
            }
        }).detach();

        #[cfg(any(target_os = "macos", windows))]
        {
            #[cfg(target_os = "macos")]
            use notifications::{NotificationCommand, NotificationTarget, permission};
            #[cfg(target_os = "macos")]
            permission::install_response_handler(cx, open_session_from_notification);
            #[cfg(target_os = "macos")]
            notifications::spawn_event_watcher(rt_handle.clone(), api.clone(), notification_tx);
            #[cfg(windows)]
            {
                notifications::windows::install(cx, rt_handle.clone(), open_session_from_notification);
                cx.update_global::<MainWindowHost, _>(|host, _| host.sync_local_notifications());
            }
            cx.spawn(async move |cx| {
                while let Ok((api, command, _received)) = notification_rx.recv().await {
                    if api.remote.as_ref().is_some_and(|remote| {
                        remote.closed.load(std::sync::atomic::Ordering::SeqCst)
                    }) {
                        continue;
                    }
                    #[cfg(windows)]
                    cx.update(|cx| deliver_windows_notification(api, command, _received, cx));
                    #[cfg(target_os = "macos")]
                    cx.update(|cx| match command {
                        NotificationCommand::ConnectionChanged => refresh_instance_managers(cx),
                        NotificationCommand::Show(notification) => {
                            tracing::info!(
                                kind = ?notification.kind,
                                session_id = %notification.session_id,
                                "queueing desktop notification"
                            );
                            let mut title = notification.title;
                            if api.remote.is_some() {
                                title.push_str(&format!(" · {}", api.label()));
                            }
                            permission::show(
                                gpui::SystemNotification {
                                    tag: NotificationTarget::tag(&api, &notification.session_id).into(),
                                    title: title.into(),
                                    body: notification.body.into(),
                                    actions: Vec::new(),
                                },
                                cx,
                            );
                        }
                        NotificationCommand::Dismiss(session) => {
                            permission::dismiss(&NotificationTarget::tag(&api, &session), cx);
                        }
                    });
                }
            })
            .detach();
        }

        // Keep tray menu update label synced with process-level UpdateManager state.
        let mut update_tray_rx = updater.subscribe();
        cx.spawn(async move |cx| {
            loop {
                let label = match &update_tray_rx.borrow().phase {
                    UpdatePhase::Available { release } => {
                        format!("发现新版本 v{}…", release.version)
                    }
                    UpdatePhase::Downloading { release, .. } => {
                        format!("正在下载 v{}…", release.version)
                    }
                    UpdatePhase::ReadyToInstall { release, .. } => {
                        format!("重启并安装 v{}…", release.version)
                    }
                    UpdatePhase::Installing { release } => {
                        format!("正在安装 v{}…", release.version)
                    }
                    _ => "检查更新…".to_string(),
                };
                cx.update(|cx| {
                    if let Some(tray) = cx.try_global::<TrayHandle>() {
                        tray.set_update_label(&label);
                    }
                });
                if update_tray_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .detach();

        // On macOS and Windows autostart (`--autostart`), defer window creation until the user
        // clicks the tray/menu bar/Dock icon or launches a second instance so zero GPU swapchain /
        // framebuffer or UI entity resources are allocated while idle.
        let defer_initial_window = start_hidden && DESTROY_WINDOW_ON_HIDE;
        if !defer_initial_window {
            open_main_window(start_hidden, false, cx);
        }
        #[cfg(target_os = "windows")]
        if defer_initial_window {
            win_window::trim_working_set();
        }

        #[cfg(target_os = "macos")]
        {
            cx.on_action(|_: &HideToTray, cx| {
                defer_hide_or_quit_main_window(cx);
            });

            cx.on_action(|_: &CloseToTray, cx| {
                defer_hide_or_quit_main_window(cx);
            });

            cx.on_action(|_: &ToggleFullscreen, cx| {
                cx.defer(|cx| {
                    let target = cx.active_window().or_else(|| {
                        cx.try_global::<MainWindowHost>()
                            .and_then(|host| host.main_window)
                            .map(Into::into)
                    });
                    if let Some(win) = target {
                        let _ = win.update(cx, |_, window, _| {
                            window.toggle_fullscreen();
                        });
                    }
                });
            });

            cx.on_action(|_: &CheckForUpdates, cx| {
                cx.defer(|cx| {
                    open_updates_window(cx);
                });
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
                                quit_with_terminals(cx, false);
                            }
                        }
                    } else {
                        quit_with_terminals(cx, false);
                    }
                });
            });
        }
        cx.spawn(async move |cx| {
            while let Ok(cmd) = tray_rx.recv().await {
                match cmd {
                    #[cfg(target_os = "macos")]
                    TrayCommand::ManageInstances => { cx.update(window_host::manage_instances); }
                    TrayCommand::Local => { cx.update(window_host::local); }
                    TrayCommand::Instance(id) => {
                        cx.update(|cx| {
                            if let Some(p) = targets::read().unwrap_or_default().into_iter().find(|p| p.id == id) {
                                window_host::connect(p, None, cx);
                            }
                        });
                    }
                    TrayCommand::ShowWindow => {
                        cx.update(|cx| {
                            open_or_activate_main_window(cx);
                        });
                    }
                    #[cfg(target_os = "macos")]
                    TrayCommand::ReopenIfParked => {
                        cx.update(|cx| {
                            reopen_main_window_if_parked(cx);
                        });
                    }
                    TrayCommand::ToggleAutostart => {
                        cx.update(|cx| {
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
                    TrayCommand::CheckUpdates => {
                        cx.update(|cx| {
                            open_updates_window(cx);
                        });
                    }
                    TrayCommand::QuitApp => {
                        cx.update(|cx| {
                            let existing = cx
                                .try_global::<MainWindowHost>()
                                .map(|host| (host.main_window, host.app_entity.clone()));
                            if let Some((Some(win), Some(view))) = existing {

                                cx.activate(true);
                                if win
                                    .update(cx, |_, window, cx| {
                                        view.update(cx, |app, cx| app.request_quit(window, cx))
                                    })
                                    .is_err()
                                {
                                    quit_with_terminals(cx, false);
                                }
                            } else {
                                quit_with_terminals(cx, false);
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

        #[cfg(target_os = "macos")]
        if let Some(observer) = mac_icon::MacActivationObserver::install(tray_tx_for_activation) {
            cx.set_global(observer);
        }
    });

    terminal_guard.borrow_mut().shutdown();
    if let Some(handle) = update_loop.take() {
        handle.abort();
    }
    if let Some(handle) = sidecar_watchdog.take() {
        handle.abort();
    }
    if let Some(runtime) = tokio_rt.take() {
        runtime.shutdown_timeout(Duration::from_millis(200));
    }
    sidecar.shutdown();
}

fn app_key_bindings() -> Vec<KeyBinding> {
    #[cfg(target_os = "macos")]
    let mut bindings = macos_key_bindings();
    #[cfg(not(target_os = "macos"))]
    let mut bindings = non_macos_key_bindings();
    // Bypass Root focus traversal in the grid. The workbench captures Ctrl+Tab
    // and Ctrl+Shift+Tab, while plain Tab and Shift+Tab reach the PTY.
    for key in ["tab", "shift-tab", "ctrl-tab", "ctrl-shift-tab"] {
        bindings.push(KeyBinding::new(key, gpui::NoAction {}, Some("Terminal")));
    }
    bindings
}

#[allow(dead_code)]
fn macos_key_bindings() -> Vec<KeyBinding> {
    const NON_TERMINAL: &str = "!Terminal && !TerminalEditor && !TerminalPanel";
    const CLOSE_WINDOW_CONTEXT: &str =
        "!RightWorkbench && !Terminal && !TerminalEditor && !TerminalPanel";
    const WORKBENCH_NON_TERMINAL: &str = "RightWorkbench && !Terminal";
    vec![
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-q", HideToTray, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-w", CloseToTray, Some(CLOSE_WINDOW_CONTEXT)),
        KeyBinding::new("cmd-w", CloseWorkbenchTab, Some(WORKBENCH_NON_TERMINAL)),
        KeyBinding::new("ctrl-w", CloseWorkbenchTab, Some(WORKBENCH_NON_TERMINAL)),
        KeyBinding::new("cmd-t", NewWorkbenchTab, Some("Tuka")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("ctrl-cmd-f", ToggleFullscreen, None),
        KeyBinding::new("cmd-n", NewTask, Some(NON_TERMINAL)),
        KeyBinding::new("cmd-b", ToggleSidebar, Some(NON_TERMINAL)),
        KeyBinding::new("cmd-k", FocusTaskSearch, Some(NON_TERMINAL)),
        KeyBinding::new("cmd-alt-b", ToggleInspector, Some(NON_TERMINAL)),
        KeyBinding::new("cmd-alt-o", ToggleOverview, Some(NON_TERMINAL)),
        KeyBinding::new("cmd-alt-s", NewSideChat, Some("Tuka")),
        KeyBinding::new("cmd-shift-b", CloseInspector, Some(NON_TERMINAL)),
        KeyBinding::new("cmd-,", OpenSettings, Some(NON_TERMINAL)),
        KeyBinding::new("cmd-left", NavigateBack, Some(NON_TERMINAL)),
        KeyBinding::new("cmd-right", NavigateForward, Some(NON_TERMINAL)),
        KeyBinding::new("cmd-s", SaveDocument, Some(NON_TERMINAL)),
        KeyBinding::new("escape", CancelRun, Some(NON_TERMINAL)),
    ]
}

#[allow(dead_code)]
fn non_macos_key_bindings() -> Vec<KeyBinding> {
    const NON_TERMINAL: &str = "!Terminal && !TerminalEditor && !TerminalPanel";
    const CLOSE_TAB_CONTEXT: &str = if cfg!(windows) {
        "RightWorkbench"
    } else {
        "RightWorkbench && !Terminal"
    };
    vec![
        KeyBinding::new("ctrl-w", CloseWorkbenchTab, Some(CLOSE_TAB_CONTEXT)),
        KeyBinding::new("ctrl-t", NewWorkbenchTab, Some("Tuka && !Terminal")),
        KeyBinding::new("ctrl-shift-t", NewWorkbenchTab, Some("Tuka")),
        KeyBinding::new("ctrl-n", NewTask, Some(NON_TERMINAL)),
        KeyBinding::new("ctrl-b", ToggleSidebar, Some(NON_TERMINAL)),
        KeyBinding::new("ctrl-k", FocusTaskSearch, Some(NON_TERMINAL)),
        KeyBinding::new("ctrl-alt-b", ToggleInspector, Some(NON_TERMINAL)),
        KeyBinding::new("ctrl-alt-o", ToggleOverview, Some(NON_TERMINAL)),
        KeyBinding::new("ctrl-alt-s", NewSideChat, Some("Tuka")),
        KeyBinding::new("ctrl-shift-b", CloseInspector, Some(NON_TERMINAL)),
        KeyBinding::new("ctrl-,", OpenSettings, Some(NON_TERMINAL)),
        KeyBinding::new("alt-left", NavigateBack, Some(NON_TERMINAL)),
        KeyBinding::new("alt-right", NavigateForward, Some(NON_TERMINAL)),
        KeyBinding::new("ctrl-s", SaveDocument, Some(NON_TERMINAL)),
        KeyBinding::new("escape", CancelRun, Some(NON_TERMINAL)),
    ]
}

#[cfg(test)]
mod keybinding_tests {
    use super::*;

    #[cfg(any(target_os = "macos", windows))]
    #[tokio::test]
    async fn notification_targets_are_consumed_once_and_only_by_the_right_instance() {
        let rt = tokio::runtime::Handle::current();
        let dir = std::env::temp_dir().join(format!("tuka-target-{}", targets::id()));
        let sidecar = SidecarManager::new_unmanaged_for_test("http://127.0.0.1:1");
        let mut host = MainWindowHost {
            terminals: Default::default(),
            terminal_quit_pending: false,
            updater: UpdateManager::new(rt.clone(), dir.clone(), Default::default()),
            api: ApiClient::new(sidecar.endpoint()),
            sidecar,
            rt,
            preferences_path: dir.join("ui.json"),
            has_tray: true,
            opening_window: false,
            hiding_to_tray: false,
            showing_tray_hint: false,
            quitting: false,
            pending_open_updates: false,
            pending_notification_sessions: Default::default(),
            notifications: async_channel::bounded(1).0,
            #[cfg(windows)]
            notification_watcher: None,
            #[cfg(windows)]
            notification_policy: Default::default(),
            main_window: None,
            app_entity: None,
            windows: Default::default(),
        };
        let queue = |host: &mut MainWindowHost, tag: &str| {
            let target = notifications::NotificationTarget::from_tag(tag).unwrap();
            host.pending_notification_sessions
                .insert(target.key.clone(), target);
        };
        queue(&mut host, "shared");
        queue(&mut host, r#"remote:["a","A","shared"]"#);
        queue(&mut host, r#"remote:["a","A","latest"]"#);
        assert_eq!(
            host.take_notification_session("a", "A").as_deref(),
            Some("latest")
        );
        assert!(host.take_notification_session("a", "A").is_none());
        queue(&mut host, r#"remote:["a","A","during-build"]"#);
        assert_eq!(
            host.take_notification_session("a", "A").as_deref(),
            Some("during-build")
        );
        queue(&mut host, r#"remote:["a","A","stale"]"#);
        assert!(host.take_notification_session("a", "B").is_none());
        assert!(host.take_notification_session("a", "A").is_none());
        assert_eq!(
            host.take_notification_session("local", "L").as_deref(),
            Some("shared")
        );
    }

    #[test]
    fn macos_and_non_macos_key_bindings_parse_cleanly_including_right_sidebar_shortcuts() {
        let mac = macos_key_bindings();
        let win = non_macos_key_bindings();
        assert_eq!(mac.len(), if cfg!(target_os = "macos") { 18 } else { 15 });
        assert_eq!(win.len(), 15);
        {
            use gpui::Action as _;
            assert!(mac.iter().any(|b| {
                b.action().name() == NewSideChat.name()
                    && b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == "s"
                    && b.keystrokes()[0].modifiers().platform
                    && b.keystrokes()[0].modifiers().alt
                    && !b.keystrokes()[0].modifiers().control
                    && !b.keystrokes()[0].modifiers().shift
            }));
            assert!(mac.iter().any(|b| {
                b.action().name() == ToggleOverview.name()
                    && b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == "o"
                    && b.keystrokes()[0].modifiers().platform
                    && b.keystrokes()[0].modifiers().alt
            }));
            assert!(win.iter().any(|b| {
                b.action().name() == NewSideChat.name()
                    && b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == "s"
                    && b.keystrokes()[0].modifiers().control
                    && b.keystrokes()[0].modifiers().alt
            }));
            assert!(win.iter().any(|b| {
                b.action().name() == ToggleOverview.name()
                    && b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == "o"
                    && b.keystrokes()[0].modifiers().control
                    && b.keystrokes()[0].modifiers().alt
            }));
            assert!(mac.iter().any(|b| {
                b.action().name() == NavigateBack.name()
                    && b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == "left"
                    && b.keystrokes()[0].modifiers().platform
                    && !b.keystrokes()[0].modifiers().control
                    && !b.keystrokes()[0].modifiers().alt
                    && !b.keystrokes()[0].modifiers().shift
            }));
            assert!(mac.iter().any(|b| {
                b.action().name() == NavigateForward.name()
                    && b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == "right"
                    && b.keystrokes()[0].modifiers().platform
                    && !b.keystrokes()[0].modifiers().control
                    && !b.keystrokes()[0].modifiers().alt
                    && !b.keystrokes()[0].modifiers().shift
            }));
            assert!(win.iter().any(|b| {
                b.action().name() == NavigateBack.name()
                    && b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == "left"
                    && b.keystrokes()[0].modifiers().alt
                    && !b.keystrokes()[0].modifiers().platform
                    && !b.keystrokes()[0].modifiers().control
                    && !b.keystrokes()[0].modifiers().shift
            }));
            assert!(win.iter().any(|b| {
                b.action().name() == NavigateForward.name()
                    && b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == "right"
                    && b.keystrokes()[0].modifiers().alt
                    && !b.keystrokes()[0].modifiers().platform
                    && !b.keystrokes()[0].modifiers().control
                    && !b.keystrokes()[0].modifiers().shift
            }));
        }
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
            assert!(mac.iter().any(|b| {
                b.action().name() == ToggleFullscreen.name()
                    && b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == "f"
                    && b.keystrokes()[0].modifiers().control
                    && b.keystrokes()[0].modifiers().platform
                    && !b.keystrokes()[0].modifiers().alt
                    && !b.keystrokes()[0].modifiers().shift
            }));
            assert!(!mac.iter().any(|b| b.action().name() == QuitTuka.name()));
        }
    }

    #[test]
    fn sidebar_close_tab_shortcuts_resolve_only_when_right_workbench_focused() {
        use gpui::{Action as _, KeyContext, Keymap, Keystroke};

        let ctx = |names: &[&str]| -> Vec<KeyContext> {
            names
                .iter()
                .map(|n| KeyContext::parse(n).expect("valid key context"))
                .collect()
        };
        let resolved_action =
            |keymap: &Keymap, key: &'static str, stack: &[KeyContext]| -> Option<String> {
            let ks = Keystroke::parse(key).expect("valid keystroke");
            let (bindings, _) = keymap.bindings_for_input(&[ks], stack);
            bindings.first().map(|b| b.action().name().to_string())
        };

        let mut mac_map = Keymap::default();
        mac_map.add_bindings(macos_key_bindings());

        let main_chat = ctx(&["Tuka"]);
        let workbench = ctx(&["Tuka", "RightWorkbench"]);
        let workbench_input = ctx(&["Tuka", "RightWorkbench", "Input"]);
        let terminal_panel = ctx(&["Tuka", "RightWorkbench", "TerminalPanel"]);
        let terminal_editor = ctx(&["Tuka", "RightWorkbench", "TerminalPanel", "TerminalEditor"]);
        let terminal_pty = ctx(&["Tuka", "RightWorkbench", "TerminalPanel", "Terminal"]);

        // Leave window cycling and Hide to AppKit; preserve the tray's Cmd+M.
        for stack in [&main_chat, &workbench_input, &terminal_pty] {
            for key in ["cmd-`", "cmd-shift-`", "cmd-h", "cmd-m"] {
                assert_eq!(resolved_action(&mac_map, key, stack), None, "{key}");
            }
        }
        let close_tab = Some(CloseWorkbenchTab.name().to_string());
        let new_tab = Some(NewWorkbenchTab.name().to_string());

        #[cfg(target_os = "macos")]
        assert_eq!(
            resolved_action(&mac_map, "cmd-w", &main_chat),
            Some(CloseToTray.name().to_string())
        );
        assert_eq!(resolved_action(&mac_map, "ctrl-w", &main_chat), None);
        for stack in [&workbench, &workbench_input, &terminal_panel, &terminal_editor] {
            assert_eq!(resolved_action(&mac_map, "cmd-w", stack), close_tab);
            assert_eq!(resolved_action(&mac_map, "ctrl-w", stack), close_tab);
        }
        // Active PTY terminal retains its own Cmd+W (Command::Close) and Ctrl+W (^W) handling.
        assert_eq!(resolved_action(&mac_map, "cmd-w", &terminal_pty), None);
        assert_eq!(resolved_action(&mac_map, "ctrl-w", &terminal_pty), None);

        // macOS Cmd+T opens a new right-sidebar tab from anywhere in Tuka, including inside Terminal.
        for stack in [
            &main_chat,
            &workbench,
            &workbench_input,
            &terminal_panel,
            &terminal_editor,
            &terminal_pty,
        ] {
            assert_eq!(resolved_action(&mac_map, "cmd-t", stack), new_tab);
        }

        let mut win_map = Keymap::default();
        win_map.add_bindings(non_macos_key_bindings());

        assert_eq!(resolved_action(&win_map, "ctrl-w", &main_chat), None);
        for stack in [&workbench, &workbench_input, &terminal_panel, &terminal_editor] {
            assert_eq!(resolved_action(&win_map, "ctrl-w", stack), close_tab);
        }
        assert_eq!(
            resolved_action(&win_map, "ctrl-w", &terminal_pty),
            if cfg!(windows) { close_tab } else { None }
        );
        assert_eq!(
            resolved_action(&win_map, "ctrl-shift-w", &terminal_pty),
            None
        );

        // Windows/Linux Ctrl+T opens a new right-sidebar tab outside PTY (^T stays intact in PTY);
        // Ctrl+Shift+T opens a new right-sidebar tab from anywhere, including inside PTY.
        for stack in [
            &main_chat,
            &workbench,
            &workbench_input,
            &terminal_panel,
            &terminal_editor,
        ] {
            assert_eq!(resolved_action(&win_map, "ctrl-t", stack), new_tab);
            assert_eq!(resolved_action(&win_map, "ctrl-shift-t", stack), new_tab);
        }
        assert_eq!(resolved_action(&win_map, "ctrl-t", &terminal_pty), None);
        assert_eq!(resolved_action(&win_map, "ctrl-shift-t", &terminal_pty), new_tab);
    }

    #[test]
    fn os_activation_reopens_only_when_parked_without_active_lifecycle_guards() {
        assert!(should_reopen_on_os_activation(
            false, false, false, false, false
        ));
        // Already has an open window -> do not duplicate.
        assert!(!should_reopen_on_os_activation(
            true, false, false, false, false
        ));
        // Already opening a window -> deduplicate multiple notifications.
        assert!(!should_reopen_on_os_activation(
            false, true, false, false, false
        ));
        // Currently hiding to tray -> wait until hide completes.
        assert!(!should_reopen_on_os_activation(
            false, false, true, false, false
        ));
        // First-time tray hint dialog is showing -> do not pop open behind the alert.
        assert!(!should_reopen_on_os_activation(
            false, false, false, true, false
        ));
        // Quitting -> never reopen.
        assert!(!should_reopen_on_os_activation(
            false, false, false, false, true
        ));
    }

    #[test]
    fn tuka_assets_serves_all_model_logos() {
        let assets = TukaAssets;
        let listed = assets.list("tuka/models").unwrap();
        assert_eq!(listed.len(), 5);
        for path in listed {
            let data = assets
                .load(path.as_ref())
                .unwrap()
                .unwrap_or_else(|| panic!("asset {path} should load from TukaAssets"));
            assert!(!data.is_empty(), "asset {path} should not be empty");
        }
    }

    #[test]
    fn sidecar_watchdog_skips_unmanaged_endpoint() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");
        let sidecar = SidecarManager::new_unmanaged_for_test("http://127.0.0.1:9999");
        let api = ApiClient::new(sidecar.endpoint());
        assert!(
            spawn_sidecar_watchdog(
                rt.handle(),
                sidecar,
                api,
                Duration::from_millis(20),
                Duration::from_millis(100),
            )
            .is_none(),
            "unmanaged external daemon should not spawn a local watchdog"
        );
    }

    #[test]
    fn sidecar_watchdog_respawns_crashed_tukad_and_updates_api_endpoint() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");
        let suffix: u64 = rand::random();
        let temp = std::env::temp_dir().join(format!("tuka-watchdog-test-{suffix:016x}"));
        std::fs::create_dir_all(&temp).expect("create temp dir");

        let Some(sidecar) = SidecarManager::start_managed_for_test(&temp) else {
            let _ = std::fs::remove_dir_all(&temp);
            return;
        };
        let initial_ep = sidecar.endpoint();
        let api = ApiClient::new(initial_ep.clone());

        let handle = spawn_sidecar_watchdog(
            rt.handle(),
            sidecar.clone(),
            api.clone(),
            Duration::from_millis(50),
            Duration::from_millis(200),
        )
        .expect("managed sidecar should spawn watchdog");

        sidecar.kill_running_for_test();

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let current = api.endpoint();
            if current.token != initial_ep.token {
                assert!(current.base_url.starts_with("http://127.0.0.1:"));
                assert_eq!(current.base_url, sidecar.endpoint().base_url);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "watchdog should respawn crashed tukad and update ApiClient endpoint"
            );
            std::thread::sleep(Duration::from_millis(50));
        }

        sidecar.shutdown();
        handle.abort();
        rt.shutdown_timeout(Duration::from_millis(200));
        let _ = std::fs::remove_dir_all(&temp);
    }
}
