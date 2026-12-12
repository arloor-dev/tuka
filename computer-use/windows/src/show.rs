use crate::engine::require_visible;
use crate::event_injector::{
    FocusReturn, bring_window_to_front, cached_focus_window, is_visible_window_of_pid,
    windows_ahead,
};
use crate::models::{
    ActionResult, CtlError, CtlResult, ExecutionMode, RunningAppInfo, WindowInfo, WindowSelector,
};
use crate::safety;
use crate::tray::{
    TaskbarTray, TrayButton, TrayClick, dismiss_new_native_menus, dismiss_overflow,
    overflow_window, tray_label_matches, visible_windows_of_pid,
};
use crate::window_manager::{
    VirtualDesktops, callback_titles, find_hidden_main_windows, hwnd_from_id, inspect_window,
    list_windows, move_into_work_area, require_unlocked_session, resolve_window, window_pid,
    windowless_apps,
};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetForegroundWindow, GetWindowLongW, IsIconic, IsWindowVisible, SW_RESTORE,
    SW_SHOW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    ShowWindowAsync, WS_EX_TOPMOST,
};

pub fn activate_other_desktop(window: &WindowInfo) -> CtlResult<WindowInfo> {
    let hwnd = hwnd_from_id(window.window_id);
    if !is_visible_window_of_pid(hwnd, window.pid) {
        return Err(CtlError::new(
            "activation_failed",
            "未能激活其他虚拟桌面的目标应用；未发送输入事件。",
        ));
    }
    let requested = bring_window_to_front(hwnd, window.pid);
    let desktops = VirtualDesktops::default();
    let mut visible_since = None;
    let window = poll(Duration::from_secs(3), || {
        if unsafe { GetForegroundWindow() } == hwnd
            && desktops.is_current(hwnd) == Some(true)
            && let Some(current) = inspect_window(hwnd)
            && current.pid == window.pid
            && current.is_on_screen
        {
            let since = visible_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_millis(200) {
                return Some(current);
            }
        } else {
            visible_since = None;
        }
        None
    });
    window.ok_or_else(|| {
        if requested {
            CtlError::new(
                "window_other_desktop",
                "切换虚拟桌面后目标窗口仍不可见；未发送输入。只读可直接 snapshot/screenshot。",
            )
        } else {
            CtlError::new(
                "activation_failed",
                "未能激活其他虚拟桌面的目标应用；未发送输入事件。",
            )
        }
    })
}

pub fn show(
    selector: &WindowSelector,
    restore_focus: bool,
    allow_sensitive: bool,
) -> CtlResult<ActionResult> {
    require_unlocked_session()?;
    if selector.is_empty() {
        return Err(CtlError::new(
            "missing_target",
            "show 需要 --window、--app、--title 或 --pid。",
        ));
    }
    if !crate::models::host_allow_focus() {
        return Err(CtlError::new(
            "background_requires_activation",
            "宿主策略禁止切换前台焦点。",
        ));
    }

    let (mut win, tray_focus) = match resolve_window(selector) {
        Ok(win) => (win, None),
        Err(_) if selector.window_id.is_some() => return Err(app_not_found()),
        Err(_) => {
            let app = selector.app.as_deref();
            let title = selector.title.as_deref();
            let apps = windowless_apps(app, selector.pid);
            // With a title filter, a PID can own another normal window.
            let normal =
                title.map_or_else(Vec::new, |_| list_windows(app, None, selector.pid, true));
            let hidden = apps
                .iter()
                .filter(|app| app.is_hidden)
                .map(|app| app.pid)
                .chain(normal.into_iter().map(|win| win.pid))
                .find_map(|pid| find_hidden_main_windows(pid, title).into_iter().next());
            if let Some(win) = hidden {
                (win, None)
            } else {
                let tray_apps = if app.is_none() && selector.pid.is_none() {
                    windowless_apps(title, None)
                } else {
                    apps
                };
                let target = tray_apps
                    .into_iter()
                    .filter(|app| !app.is_hidden)
                    .min_by_key(|app| {
                        !title.is_some_and(|title| {
                            callback_titles(app.pid)
                                .iter()
                                .any(|name| tray_label_matches(name, &[title]))
                        })
                    })
                    .ok_or_else(app_not_found)?;
                safety::check_allowed_app(&target.name, &target.bundle_id, allow_sensitive)?;
                let prev_fg = unsafe { GetForegroundWindow() };
                let focus = FocusReturn::capture(target.pid);
                let (win, shell_focus_restored) = press_tray_icon_for_app(
                    &target,
                    selector,
                    allow_sensitive,
                    restore_focus,
                    prev_fg,
                )?;
                (win, Some((prev_fg, focus, shell_focus_restored)))
            }
        }
    };
    safety::check_allowed(&win, allow_sensitive)?;
    let mut mode = ExecutionMode::Ax;
    let (restored_focus, previous_pid) = if win.is_on_screen && tray_focus.is_none() {
        (false, None)
    } else {
        let from_tray = tray_focus.is_some();
        let (prev_fg, focus, shell_focus_restored) = tray_focus.unwrap_or_else(|| {
            (
                unsafe { GetForegroundWindow() },
                FocusReturn::capture(win.pid),
                false,
            )
        });
        let hwnd = hwnd_from_id(win.window_id);
        let pid = win.pid;
        let refresh = || inspect_window(hwnd).filter(|current| current.pid == pid);
        win = refresh().ok_or_else(show_failed)?;
        safety::check_allowed(&win, allow_sensitive)?;
        let revealing = from_tray || win.is_hidden || win.is_minimized;
        if win.is_hidden {
            let _ = unsafe { ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE) };
            let visible = || unsafe { IsWindowVisible(hwnd).as_bool() }.then_some(());
            if poll(Duration::from_millis(200), visible).is_none()
                && (!win.is_other_desktop || !restore_focus)
            {
                let _ = unsafe { ShowWindowAsync(hwnd, SW_SHOW) };
                poll(Duration::from_millis(500), visible).ok_or_else(show_failed)?;
            }
            win = refresh().ok_or_else(show_failed)?;
        }
        if win.is_minimized {
            let _ = unsafe { ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE) };
            let restored = || (!unsafe { IsIconic(hwnd).as_bool() }).then_some(());
            if poll(Duration::from_millis(150), restored).is_none()
                && (!win.is_other_desktop || !restore_focus)
            {
                let _ = unsafe { ShowWindowAsync(hwnd, SW_RESTORE) };
                poll(Duration::from_millis(500), restored).ok_or_else(show_failed)?;
            }
            win = refresh().ok_or_else(show_failed)?;
        }
        if win.is_other_desktop {
            if restore_focus {
                require_visible(&win)?;
            }
            win = activate_other_desktop(&win)?;
            mode = ExecutionMode::Activated;
        } else if !win.is_on_screen && !win.is_hidden && !win.is_minimized {
            move_into_work_area(hwnd);
            win = poll(Duration::from_millis(500), || {
                refresh().filter(|current| current.is_on_screen)
            })
            .ok_or_else(show_failed)?;
        }
        if !win.is_on_screen {
            return Err(show_failed());
        }
        let (restored, previous_pid) = focus.finish(restore_focus);
        if restore_focus
            && mode == ExecutionMode::Ax
            && !prev_fg.0.is_null()
            && prev_fg != hwnd
            && unsafe {
                IsWindowVisible(prev_fg).as_bool()
                    && (GetWindowLongW(prev_fg, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) == 0
            }
            && (revealing || windows_ahead(prev_fg).any(|window| window == hwnd))
        {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(prev_fg),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        (restored || shell_focus_restored, previous_pid)
    };

    Ok(ActionResult {
        ok: true,
        action: "show".into(),
        mode,
        window: win,
        detail: "visible".into(),
        restored_focus,
        previous_pid,
        screenshot_path: None,
    })
}

fn app_not_found() -> CtlError {
    CtlError::new(
        "app_not_found",
        "未找到运行中的目标应用。请先运行 windows。",
    )
}

fn show_failed() -> CtlError {
    CtlError::new(
        "show_failed",
        "应用未显示目标窗口；请从应用的托盘菜单打开窗口后重试。",
    )
}

fn press_tray_icon_for_app(
    app: &RunningAppInfo,
    selector: &WindowSelector,
    allow_sensitive: bool,
    restore_focus: bool,
    prev_fg: HWND,
) -> CtlResult<(WindowInfo, bool)> {
    let tray = TaskbarTray::find().ok_or_else(show_failed)?;
    let titles = callback_titles(app.pid);
    // Prefer a callback tooltip or process name to a potentially broad selector.
    let needles: Vec<_> = titles
        .iter()
        .map(String::as_str)
        .chain([app.name.as_str()])
        .chain(selector.app.as_deref())
        .chain(selector.title.as_deref())
        .collect();
    let rank = |icon: &TrayButton| {
        needles
            .iter()
            .position(|needle| tray_label_matches(&icon.label, &[*needle]))
    };
    let visible_icon = tray
        .icons
        .iter()
        .filter_map(|icon| Some((rank(icon)?, icon)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, icon)| icon.clone());
    let mut opened_overflow = None;
    let find_overflow = |timeout, opened: &mut Option<HWND>| {
        let was_open = overflow_window().is_some();
        if !was_open {
            let toggle = tray.toggle.as_ref()?;
            if timeout == Duration::ZERO || !toggle.invoke_or_click() {
                return None;
            }
        }
        poll(timeout, || {
            let hwnd = overflow_window()?;
            if !was_open {
                *opened = Some(hwnd);
            }
            tray.overflow_icons(hwnd)
                .into_iter()
                .filter_map(|icon| Some((rank(&icon)?, icon)))
                .min_by_key(|(rank, _)| *rank)
                .map(|(_, icon)| icon)
        })
    };
    let find_icon = |timeout, opened: &mut Option<HWND>| {
        visible_icon
            .clone()
            .or_else(|| find_overflow(timeout, opened))
            .ok_or_else(show_failed)
    };
    let result = (|| {
        let icon = find_icon(Duration::from_millis(400), &mut opened_overflow)?;
        safety::check_allowed_app(&icon.label, &icon.label, allow_sensitive)?;
        let visible = || {
            list_windows(None, None, Some(app.pid), true)
                .into_iter()
                .filter(|win| !win.is_minimized && !win.is_other_desktop)
                .max_by_key(|win| {
                    (
                        win.is_on_screen,
                        selector
                            .title
                            .as_deref()
                            .is_some_and(|title| tray_label_matches(&win.title, &[title])),
                    )
                })
        };
        if let Some(win) = visible() {
            return Ok(win);
        }
        let deadline = Instant::now() + Duration::from_millis(800);
        if icon.invoke_or_click()
            && let Some(win) = poll(Duration::from_millis(350), visible)
        {
            return Ok(win);
        }
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let icon = find_icon(
            remaining().min(Duration::from_millis(100)),
            &mut opened_overflow,
        )?;
        safety::check_allowed_app(&icon.label, &icon.label, allow_sensitive)?;
        if !remaining().is_zero()
            && icon.click(TrayClick::Double)
            && let Some(win) = poll(remaining().min(Duration::from_millis(150)), visible)
        {
            return Ok(win);
        }
        let icon = find_icon(
            remaining().min(Duration::from_millis(100)),
            &mut opened_overflow,
        )?;
        safety::check_allowed_app(&icon.label, &icon.label, allow_sensitive)?;
        let existing = visible_windows_of_pid(app.pid);
        if !remaining().is_zero() && icon.click(TrayClick::Right) {
            let mut invoked = false;
            let revealed = poll(remaining(), || {
                let found = visible();
                if found.is_none() && !invoked {
                    invoked = tray.invoke_reveal_menu(app.pid, &existing);
                }
                found
            });
            dismiss_new_native_menus(app.pid, &existing);
            return revealed.ok_or_else(show_failed);
        }
        poll(remaining(), visible).ok_or_else(show_failed)
    })();
    if let Some(hwnd) = opened_overflow
        && overflow_window() == Some(hwnd)
    {
        if !tray
            .toggle
            .as_ref()
            .is_some_and(TrayButton::invoke_or_click)
            || poll(Duration::from_millis(100), || {
                (overflow_window() != Some(hwnd)).then_some(())
            })
            .is_none()
        {
            dismiss_overflow(hwnd);
        }
    }
    let foreground = unsafe { GetForegroundWindow() };
    let mut restored = false;
    if restore_focus
        && foreground != prev_fg
        && (foreground == tray.hwnd || Some(foreground) == opened_overflow)
        && let Some(pid) = window_pid(prev_fg)
        && is_visible_window_of_pid(prev_fg, pid)
    {
        bring_window_to_front(prev_fg, pid);
        restored = poll(Duration::from_millis(300), || {
            (unsafe { GetForegroundWindow() } == prev_fg).then_some(())
        })
        .is_some();
    }
    result.map(|win| (win, restored))
}

pub fn restore_focus(pid: u32) -> CtlResult<String> {
    require_unlocked_session()?;
    let not_found = || {
        CtlError::new(
            "app_not_found",
            format!("未找到要恢复焦点的进程 pid={pid}。"),
        )
    };
    if pid == 0 {
        return Err(not_found());
    }
    let cached = cached_focus_window(pid);
    let hwnd = cached
        .or_else(|| {
            list_windows(None, None, Some(pid), false)
                .into_iter()
                .max_by(|a, b| {
                    a.is_frontmost.cmp(&b.is_frontmost).then_with(|| {
                        (a.bounds.w * a.bounds.h).total_cmp(&(b.bounds.w * b.bounds.h))
                    })
                })
                .map(|win| hwnd_from_id(win.window_id))
        })
        .filter(|&hwnd| is_visible_window_of_pid(hwnd, pid))
        .ok_or_else(not_found)?;
    if unsafe { IsIconic(hwnd).as_bool() } {
        let _ = unsafe { ShowWindowAsync(hwnd, SW_RESTORE) };
    }
    bring_window_to_front(hwnd, pid);
    poll(Duration::from_millis(300), || {
        let foreground = unsafe { GetForegroundWindow() };
        (window_pid(foreground) == Some(pid) && cached.is_none_or(|hwnd| hwnd == foreground))
            .then_some(())
    })
    .ok_or_else(|| {
        CtlError::new(
            "restore_focus_failed",
            format!("未能在时限内归还焦点给 pid={pid}。"),
        )
    })?;
    Ok(format!("ok restore-focus pid={pid}"))
}

fn poll<T>(timeout: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = check() {
            return Some(value);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        thread::sleep(remaining.min(Duration::from_millis(30)));
    }
}
