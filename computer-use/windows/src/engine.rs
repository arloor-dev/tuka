use crate::accessibility;
use crate::event_injector;
use crate::models::{
    ActionOptions, ActionResult, CtlResult, DoctorResult, ExecutionMode, RequestedMode,
    ScreenshotResult, SnapshotResult, ScrollInput, WindowInfo, WindowSelector,
};
use crate::overlay;
use crate::safety;
use crate::screen_capture;
use crate::window_manager;
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub fn doctor() -> DoctorResult {
    let uia_ok = accessibility::init_uia().is_ok();
    let is_elevated = check_process_elevated();
    let os_version = read_windows_version();
    let mut hints = Vec::new();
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
        ok: uia_ok,
        platform: "windows".to_string(),
        os_version,
        screen_recording: true,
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
    if let Ok(out) = std::process::Command::new("cmd.exe")
        .args(["/c", "ver"])
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !text.is_empty() {
            return text;
        }
    }
    "Windows".to_string()
}

pub fn list_windows(
    app: Option<&str>,
    title: Option<&str>,
    pid: Option<u32>,
    include_offscreen: bool,
) -> Vec<WindowInfo> {
    window_manager::list_windows(app, title, pid, include_offscreen)
}

pub fn snapshot(
    selector: &WindowSelector,
    max_nodes: usize,
    max_depth: usize,
    include_static_text: bool,
    allow_sensitive: bool,
) -> CtlResult<SnapshotResult> {
    let win = window_manager::resolve_window(selector)?;
    safety::check_allowed(&win, allow_sensitive)?;
    accessibility::snapshot(&win, max_nodes, max_depth, include_static_text)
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
    let win = window_manager::resolve_window(selector)?;
    safety::check_allowed(&win, opts.allow_sensitive)?;
    let (el, node) = accessibility::resolve_ref(&win, node_ref)?;

    let cx = node.frame.center_x();
    let cy = node.frame.center_y();
    overlay::notify_click(&win, cx, cy, Some(&node.frame), right_button, double_click);
    let label = node
        .title
        .as_deref()
        .or(node.description.as_deref())
        .unwrap_or("");

    let (mode, restored, detail) =
        if !right_button && !double_click && opts.mode != RequestedMode::Activate {
            if accessibility::perform_press(&el) {
                (
                    ExecutionMode::Ax,
                    false,
                    format!("UIA Invoke {} ({} {})", node.node_ref, node.role, label),
                )
            } else {
                // In both `auto` and `background` modes, fall back to L2 non-activating
                // PostMessageW click instead of stealing foreground focus.
                event_injector::post_mouse_click_background(&win, cx, cy, false, false)?;
                (
                    ExecutionMode::PidEvent,
                    false,
                    format!(
                        "background click {} at ({}, {})",
                        node.node_ref, cx as i32, cy as i32
                    ),
                )
            }
        } else if opts.mode == RequestedMode::Activate {
            let restored =
                event_injector::with_temporary_activation(&win, opts.restore_focus, || {
                    event_injector::send_mouse_click_hid(&win, cx, cy, right_button, double_click)
                })?;
            (
                ExecutionMode::Activated,
                restored,
                format!("click {} at ({}, {})", node.node_ref, cx as i32, cy as i32),
            )
        } else {
            event_injector::post_mouse_click_background(&win, cx, cy, right_button, double_click)?;
            (
                ExecutionMode::PidEvent,
                false,
                format!(
                    "background click {} at ({}, {})",
                    node.node_ref, cx as i32, cy as i32
                ),
            )
        };

    let shot_path = post_action_wait_and_capture(&win, opts)?;
    Ok(ActionResult {
        ok: true,
        action: "click".to_string(),
        mode,
        window: win,
        detail,
        restored_focus: restored,
        screenshot_path: shot_path,
    })
}

pub fn click_coords(
    selector: &WindowSelector,
    rx: f64,
    ry: f64,
    right_button: bool,
    double_click: bool,
    opts: &ActionOptions,
) -> CtlResult<ActionResult> {
    let win = window_manager::resolve_window(selector)?;
    safety::check_allowed(&win, opts.allow_sensitive)?;
    overlay::notify_click(&win, rx, ry, None, right_button, double_click);

    let (mode, restored) = if opts.mode == RequestedMode::Activate {
        let restored = event_injector::with_temporary_activation(&win, opts.restore_focus, || {
            event_injector::send_mouse_click_hid(&win, rx, ry, right_button, double_click)
        })?;
        (ExecutionMode::Activated, restored)
    } else {
        event_injector::post_mouse_click_background(&win, rx, ry, right_button, double_click)?;
        (ExecutionMode::PidEvent, false)
    };

    let shot_path = post_action_wait_and_capture(&win, opts)?;
    Ok(ActionResult {
        ok: true,
        action: "click".to_string(),
        mode,
        window: win,
        detail: format!("click rel({}, {})", rx as i32, ry as i32),
        restored_focus: restored,
        screenshot_path: shot_path,
    })
}

pub fn fill_ref(
    selector: &WindowSelector,
    node_ref: &str,
    text: &str,
    opts: &ActionOptions,
) -> CtlResult<ActionResult> {
    let win = window_manager::resolve_window(selector)?;
    safety::check_allowed(&win, opts.allow_sensitive)?;
    let (el, node) = accessibility::resolve_ref(&win, node_ref)?;

    let cx = node.frame.center_x();
    let cy = node.frame.center_y();
    overlay::notify_fill(&win, cx, cy, Some(&node.frame));
    let count = text.chars().count();

    let (mode, restored, detail) = if opts.mode != RequestedMode::Activate
        && accessibility::perform_fill(&el, text)
    {
        (
            ExecutionMode::Ax,
            false,
            format!("UIA SetValue {} ({count} chars)", node.node_ref),
        )
    } else if opts.mode == RequestedMode::Activate {
        let restored = event_injector::with_temporary_activation(&win, opts.restore_focus, || {
            event_injector::send_mouse_click_hid(&win, cx, cy, false, false)?;
            event_injector::send_unicode_text_hid(text)
        })?;
        (
            ExecutionMode::Activated,
            restored,
            format!("fallback click+type {} ({count} chars)", node.node_ref),
        )
    } else {
        event_injector::post_mouse_click_background(&win, cx, cy, false, false)?;
        event_injector::post_unicode_text_background(&win, text)?;
        (
            ExecutionMode::PidEvent,
            false,
            format!("background click+type {} ({count} chars)", node.node_ref),
        )
    };

    let shot_path = post_action_wait_and_capture(&win, opts)?;
    Ok(ActionResult {
        ok: true,
        action: "fill".to_string(),
        mode,
        window: win,
        detail,
        restored_focus: restored,
        screenshot_path: shot_path,
    })
}

pub fn key(
    selector: &WindowSelector,
    combo: &str,
    opts: &ActionOptions,
) -> CtlResult<ActionResult> {
    let win = window_manager::resolve_window(selector)?;
    safety::check_allowed(&win, opts.allow_sensitive)?;
    let ks = event_injector::parse_keystroke(combo)?;
    overlay::notify_key(&win, combo);

    // On Windows, modifier combos (Ctrl+B, Alt+F4, etc.) are checked via GetKeyState by
    // most apps, so PostMessageW ignores them unless activated. In `auto` mode: plain keys
    // use L2 background PostMessageW, while modifier combos use L3 brief activation + focus
    // restore; `--mode background` always forces L2 PostMessageW.
    let use_activated = match opts.mode {
        RequestedMode::Activate => true,
        RequestedMode::Background => false,
        RequestedMode::Auto => ks.has_modifiers(),
    };

    let (mode, restored) = if use_activated {
        let restored = event_injector::with_temporary_activation(&win, opts.restore_focus, || {
            event_injector::send_key_hid(&ks)
        })?;
        (ExecutionMode::Activated, restored)
    } else {
        event_injector::post_key_background(&win, &ks)?;
        (ExecutionMode::PidEvent, false)
    };

    let shot_path = post_action_wait_and_capture(&win, opts)?;
    Ok(ActionResult {
        ok: true,
        action: "key".to_string(),
        mode,
        window: win,
        detail: format!("key {combo}"),
        restored_focus: restored,
        screenshot_path: shot_path,
    })
}

pub fn type_text(
    selector: &WindowSelector,
    text: &str,
    opts: &ActionOptions,
) -> CtlResult<ActionResult> {
    let win = window_manager::resolve_window(selector)?;
    safety::check_allowed(&win, opts.allow_sensitive)?;
    overlay::notify_type(&win);
    let count = text.chars().count();

    let (mode, restored) = if opts.mode == RequestedMode::Activate {
        let restored = event_injector::with_temporary_activation(&win, opts.restore_focus, || {
            event_injector::send_unicode_text_hid(text)
        })?;
        (ExecutionMode::Activated, restored)
    } else {
        event_injector::post_unicode_text_background(&win, text)?;
        (ExecutionMode::PidEvent, false)
    };

    let shot_path = post_action_wait_and_capture(&win, opts)?;
    Ok(ActionResult {
        ok: true,
        action: "type".to_string(),
        mode,
        window: win,
        detail: format!("type {count} chars"),
        restored_focus: restored,
        screenshot_path: shot_path,
    })
}

pub fn scroll(
    selector: &WindowSelector,
    rx: f64,
    ry: f64,
    input: &ScrollInput,
    opts: &ActionOptions,
) -> CtlResult<ActionResult> {
    let (dx, dy) = (input.dx, input.dy);
    let win = window_manager::resolve_window(selector)?;
    safety::check_allowed(&win, opts.allow_sensitive)?;
    overlay::notify_scroll(&win, rx, ry, dx, dy);

    let (mode, restored) = if opts.mode == RequestedMode::Activate {
        let restored = event_injector::with_temporary_activation(&win, opts.restore_focus, || {
            event_injector::send_scroll_hid(&win, rx, ry, dx, dy)
        })?;
        (ExecutionMode::Activated, restored)
    } else {
        event_injector::post_scroll_background(&win, rx, ry, dx, dy)?;
        (ExecutionMode::PidEvent, false)
    };

    let shot_path = post_action_wait_and_capture(&win, opts)?;
    Ok(ActionResult {
        ok: true,
        action: "scroll".to_string(),
        mode,
        window: win,
        detail: format!("scroll rel({}, {}) direction={} amount={}", rx as i32, ry as i32, input.direction, input.amount),
        restored_focus: restored,
        screenshot_path: shot_path,
    })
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
    let shot =
        screen_capture::capture_window(win, out_path, false, &nodes, opts.grid_screenshot)?;
    Ok(Some(shot.path))
}
