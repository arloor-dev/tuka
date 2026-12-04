use crate::accessibility;
use crate::event_injector::{self, CoverZOrderGuard};
use crate::models::{
    ActionOptions, ActionResult, CtlError, CtlResult, DoctorResult, ExecutionMode, RequestedMode,
    ScreenshotResult, ScrollInput, SnapshotResult, WindowInfo, WindowSelector,
};
use crate::overlay;
use crate::safety;
use crate::screen_capture;
use crate::show::activate_other_desktop;
use crate::window_manager;
use std::thread;
use std::time::Duration;
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub fn doctor() -> DoctorResult {
    let screen_locked = window_manager::is_screen_locked();
    let uia_ok = accessibility::init_uia().is_ok();
    let is_elevated = check_process_elevated();
    let os_version = read_windows_version();
    let mut hints = Vec::new();
    if screen_locked {
        hints.push("当前 Windows 屏幕已锁定，辅助功能与输入投递不可用，请先解锁屏幕。".to_string());
    }
    if !uia_ok {
        hints.push("UI Automation COM 初始化失败，请检查当前用户桌面会话权限。".to_string());
    }
    if !is_elevated {
        hints.push(
            "当前以标准用户权限运行，可正常控制普通桌面应用；若目标窗口以管理员身份运行（UIPI 隔离），需以管理员权限启动 win-ctl。"
                .to_string(),
        );
    }
    DoctorResult {
        ok: uia_ok && !screen_locked,
        platform: "windows".to_string(),
        os_version,
        screen_recording: true,
        screen_locked,
        accessibility: uia_ok,
        is_elevated,
        hints,
    }
}

fn check_process_elevated() -> bool {
    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

fn read_windows_version() -> String {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    if unsafe { RtlGetVersion(&mut version).is_ok() } {
        return format!(
            "Windows {}.{}.{}",
            version.dwMajorVersion, version.dwMinorVersion, version.dwBuildNumber
        );
    }
    "Windows".to_string()
}

#[cfg(test)]
mod tests {
    use super::read_windows_version;

    #[test]
    fn windows_version_is_clean_ascii() {
        let version = read_windows_version();
        assert!(
            version.is_ascii() && !version.contains('\u{fffd}'),
            "{version:?}"
        );
        let components: Vec<_> = version
            .strip_prefix("Windows ")
            .unwrap()
            .split('.')
            .collect();
        assert_eq!(components.len(), 3, "{version}");
        assert!(
            components.iter().all(|part| part.parse::<u32>().is_ok()),
            "{version}"
        );
    }
}

pub fn list_windows(
    app: Option<&str>,
    title: Option<&str>,
    pid: Option<u32>,
    include_offscreen: bool,
) -> Vec<WindowInfo> {
    window_manager::list_windows(app, title, pid, include_offscreen)
}

pub use crate::show::{restore_focus, show};

pub fn require_visible(win: &WindowInfo) -> CtlResult<()> {
    if win.is_hidden {
        return Err(CtlError::new(
            "window_hidden",
            format!(
                "窗口已隐藏；请先运行 show --window {} 或 show --app \"{}\"。",
                win.window_id, win.app_name
            ),
        ));
    }
    if win.is_minimized {
        return Err(CtlError::new(
            "window_minimized",
            format!("窗口已最小化；请先运行 show --window {}。", win.window_id),
        ));
    }
    if win.is_other_desktop {
        return Err(CtlError::new(
            "window_other_desktop",
            format!(
                "窗口位于其他虚拟桌面；只读可直接 snapshot/screenshot，不需要 show。需要点击、滚动或输入时，使用 show --window {} --no-restore-focus 临时切换虚拟桌面，完成本段操作后用 restore-focus --pid <previousPid> 恢复原前台。",
                win.window_id
            ),
        ));
    }
    if !win.is_on_screen {
        return Err(CtlError::new(
            "window_offscreen",
            format!(
                "窗口离屏；请先运行 show --window {} 或 show --app \"{}\"。",
                win.window_id, win.app_name
            ),
        ));
    }
    Ok(())
}

fn prepare_input(
    selector: &WindowSelector,
    opts: &ActionOptions,
) -> CtlResult<(WindowInfo, Option<event_injector::FocusReturn>)> {
    window_manager::require_unlocked_session()?;
    let mut win = window_manager::resolve_window(selector)?;
    safety::check_allowed(&win, opts.allow_sensitive)?;
    let mut focus = None;
    if win.is_other_desktop
        && opts.mode == RequestedMode::Activate
        && !win.is_hidden
        && !win.is_minimized
    {
        focus = Some(event_injector::FocusReturn::capture(win.pid));
        win = activate_other_desktop(&win)?;
        safety::check_allowed(&win, opts.allow_sensitive)?;
    }
    require_visible(&win)?;
    Ok((win, focus))
}

fn activated_action(
    win: WindowInfo,
    action: &str,
    detail: String,
    opts: &ActionOptions,
    focus: Option<event_injector::FocusReturn>,
    send: impl FnOnce(&WindowInfo) -> CtlResult<()>,
) -> CtlResult<ActionResult> {
    let mut screenshot_path = None;
    let (restored_focus, previous_pid) =
        event_injector::with_temporary_activation(&win, opts.restore_focus, focus, || {
            send(&win)?;
            screenshot_path = post_action_wait_and_capture(&win, opts)?;
            Ok(())
        })?;
    Ok(ActionResult {
        ok: true,
        action: action.into(),
        mode: ExecutionMode::Activated,
        window: win,
        detail,
        restored_focus,
        previous_pid,
        screenshot_path,
    })
}

fn background_result(
    win: WindowInfo,
    action: &str,
    detail: String,
    mode: ExecutionMode,
    opts: &ActionOptions,
    covers: CoverZOrderGuard,
) -> CtlResult<ActionResult> {
    covers.restore();
    let screenshot_path = post_action_wait_and_capture(&win, opts)?;
    Ok(ActionResult {
        ok: true,
        action: action.into(),
        mode,
        window: win,
        detail,
        restored_focus: false,
        previous_pid: None,
        screenshot_path,
    })
}

pub fn snapshot_with_previous(
    selector: &WindowSelector,
    max_nodes: usize,
    max_depth: usize,
    include_static_text: bool,
    allow_sensitive: bool,
) -> CtlResult<(SnapshotResult, Option<SnapshotResult>)> {
    let win = window_manager::resolve_window(selector)?;
    safety::check_allowed(&win, allow_sensitive)?;
    let previous = accessibility::load_snapshot(win.window_id);
    let current = accessibility::snapshot(&win, max_nodes, max_depth, include_static_text)?;
    Ok((current, previous))
}

pub fn screenshot(
    selector: &WindowSelector,
    out_path: &str,
    retina: bool,
    annotate: bool,
    grid: bool,
    allow_sensitive: bool,
) -> CtlResult<ScreenshotResult> {
    let win = window_manager::resolve_window(selector)?;
    safety::check_allowed(&win, allow_sensitive)?;
    let nodes = if annotate {
        accessibility::snapshot(&win, 250, 16, true)
            .map(|s| s.nodes)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    screen_capture::capture_window(&win, out_path, retina, &nodes, grid)
}

pub fn click_ref(
    selector: &WindowSelector,
    node_ref: &str,
    right_button: bool,
    double_click: bool,
    opts: &ActionOptions,
) -> CtlResult<ActionResult> {
    let (win, focus) = prepare_input(selector, opts)?;
    let (el, node) = accessibility::resolve_ref(&win, node_ref)?;

    let cx = node.frame.center_x();
    let cy = node.frame.center_y();
    overlay::notify_click(&win, cx, cy, Some(&node.frame), right_button, double_click);
    let position = format!("{} at ({}, {})", node.node_ref, cx as i32, cy as i32);
    if opts.mode == RequestedMode::Activate {
        return activated_action(
            win,
            "click",
            format!("click {position}"),
            opts,
            focus,
            |win| event_injector::send_mouse_click_hid(win, cx, cy, right_button, double_click),
        );
    }
    let covers = CoverZOrderGuard::capture(window_manager::hwnd_from_id(win.window_id));
    if !right_button && !double_click {
        let detail = match opts.mode {
            RequestedMode::Background
                if covers.guard(|| accessibility::perform_select_row(&el)) =>
            {
                Some(format!("UIA Select {}", node.node_ref))
            }
            RequestedMode::Auto if covers.guard(|| accessibility::perform_press(&el)) => {
                let label = node
                    .title
                    .as_deref()
                    .or(node.description.as_deref())
                    .unwrap_or("");
                Some(format!(
                    "UIA Press {} ({} {})",
                    node.node_ref, node.role, label
                ))
            }
            _ => None,
        };
        if let Some(detail) = detail {
            return background_result(win, "click", detail, ExecutionMode::Ax, opts, covers);
        }
    }

    event_injector::post_mouse_click_background(&win, cx, cy, right_button, double_click, &covers)?;
    background_result(
        win,
        "click",
        format!("background click {position}"),
        ExecutionMode::PidEvent,
        opts,
        covers,
    )
}

pub fn click_coords(
    selector: &WindowSelector,
    rx: f64,
    ry: f64,
    right_button: bool,
    double_click: bool,
    opts: &ActionOptions,
) -> CtlResult<ActionResult> {
    let (win, focus) = prepare_input(selector, opts)?;
    overlay::notify_click(&win, rx, ry, None, right_button, double_click);
    let detail = format!("click rel({}, {})", rx as i32, ry as i32);

    if opts.mode == RequestedMode::Activate {
        return activated_action(win, "click", detail, opts, focus, |win| {
            event_injector::send_mouse_click_hid(win, rx, ry, right_button, double_click)
        });
    }
    let covers = CoverZOrderGuard::capture(window_manager::hwnd_from_id(win.window_id));
    if !right_button
        && !double_click
        && let Some(hit_desc) = covers.guard(|| {
            accessibility::perform_press_at(&win, rx, ry, opts.mode == RequestedMode::Background)
        })
    {
        let detail = format!("UIA Press rel({}, {}) -> {hit_desc}", rx as i32, ry as i32);
        return background_result(win, "click", detail, ExecutionMode::Ax, opts, covers);
    }
    event_injector::post_mouse_click_background(&win, rx, ry, right_button, double_click, &covers)?;
    background_result(win, "click", detail, ExecutionMode::PidEvent, opts, covers)
}

pub fn fill_ref(
    selector: &WindowSelector,
    node_ref: &str,
    text: &str,
    opts: &ActionOptions,
) -> CtlResult<ActionResult> {
    let (win, focus) = prepare_input(selector, opts)?;
    let (el, node) = accessibility::resolve_ref(&win, node_ref)?;

    let cx = node.frame.center_x();
    let cy = node.frame.center_y();
    overlay::notify_fill(&win, cx, cy, Some(&node.frame));
    let count = text.chars().count();
    let target = format!("{} ({count} chars)", node.node_ref);

    if opts.mode == RequestedMode::Activate {
        return activated_action(
            win,
            "fill",
            format!("fallback click+type {target}"),
            opts,
            focus,
            |win| {
                event_injector::send_mouse_click_hid(win, cx, cy, false, false)?;
                event_injector::require_foreground(win)?;
                event_injector::send_unicode_text_hid(text)
            },
        );
    }
    let covers = CoverZOrderGuard::capture(window_manager::hwnd_from_id(win.window_id));
    if covers.guard(|| accessibility::perform_fill(&el, text)) {
        return background_result(
            win,
            "fill",
            format!("UIA SetValue {target}"),
            ExecutionMode::Ax,
            opts,
            covers,
        );
    }
    event_injector::post_mouse_click_background(&win, cx, cy, false, false, &covers)?;
    event_injector::post_unicode_text_background(&win, text)?;
    background_result(
        win,
        "fill",
        format!("background click+type {target}"),
        ExecutionMode::PidEvent,
        opts,
        covers,
    )
}

pub fn key(
    selector: &WindowSelector,
    combo: &str,
    opts: &ActionOptions,
) -> CtlResult<ActionResult> {
    let (win, focus) = prepare_input(selector, opts)?;
    let ks = event_injector::parse_keystroke(combo)?;
    overlay::notify_key(&win, combo);
    let detail = format!("key {combo}");

    // Modifier combos typically rely on GetKeyState and need real keyboard input in auto mode.
    let use_activated = match opts.mode {
        RequestedMode::Activate => true,
        RequestedMode::Background => false,
        RequestedMode::Auto => ks.has_modifiers(),
    };
    if use_activated {
        return activated_action(win, "key", detail, opts, focus, |_| {
            event_injector::send_key_hid(&ks)
        });
    }
    let covers = CoverZOrderGuard::capture(window_manager::hwnd_from_id(win.window_id));
    event_injector::post_key_background(&win, &ks)?;
    background_result(win, "key", detail, ExecutionMode::PidEvent, opts, covers)
}

pub fn type_text(
    selector: &WindowSelector,
    text: &str,
    opts: &ActionOptions,
) -> CtlResult<ActionResult> {
    let (win, focus) = prepare_input(selector, opts)?;
    overlay::notify_type(&win);
    let detail = format!("type {} chars", text.chars().count());

    if opts.mode == RequestedMode::Activate {
        return activated_action(win, "type", detail, opts, focus, |_| {
            event_injector::send_unicode_text_hid(text)
        });
    }
    let covers = CoverZOrderGuard::capture(window_manager::hwnd_from_id(win.window_id));
    event_injector::post_unicode_text_background(&win, text)?;
    background_result(win, "type", detail, ExecutionMode::PidEvent, opts, covers)
}

pub fn scroll(
    selector: &WindowSelector,
    rx: f64,
    ry: f64,
    input: &ScrollInput,
    opts: &ActionOptions,
) -> CtlResult<ActionResult> {
    let (win, focus) = prepare_input(selector, opts)?;
    let (dx, dy) = (input.dx, input.dy);
    overlay::notify_scroll(&win, rx, ry, dx, dy);
    let detail = format!(
        "scroll rel({}, {}) direction={} amount={}",
        rx as i32, ry as i32, input.direction, input.amount
    );

    if opts.mode == RequestedMode::Activate {
        return activated_action(win, "scroll", detail, opts, focus, |win| {
            event_injector::send_scroll_hid(win, rx, ry, dx, dy)
        });
    }
    let covers = CoverZOrderGuard::capture(window_manager::hwnd_from_id(win.window_id));
    event_injector::post_scroll_background(&win, rx, ry, dx, dy)?;
    background_result(win, "scroll", detail, ExecutionMode::PidEvent, opts, covers)
}

fn post_action_wait_and_capture(
    win: &WindowInfo,
    opts: &ActionOptions,
) -> CtlResult<Option<String>> {
    if opts.wait_ms > 0 {
        thread::sleep(Duration::from_millis(opts.wait_ms));
    }
    let Some(ref out_path) = opts.screenshot_out else {
        return Ok(None);
    };
    if out_path.trim().is_empty() {
        return Ok(None);
    }
    let nodes = if opts.annotate_screenshot {
        accessibility::snapshot(win, 250, 16, true)
            .map(|s| s.nodes)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let shot = screen_capture::capture_window(win, out_path, false, &nodes, opts.grid_screenshot)?;
    Ok(Some(shot.path))
}
