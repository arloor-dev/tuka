use crate::models::{CtlError, CtlResult, RequestedMode, WindowInfo};
use crate::window_manager::{
    hwnd_from_id, id_from_hwnd, is_window_cloaked, physical_window_rect, raw_window_rect,
    require_unlocked_session, window_dpi_scale, window_pid,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VIRTUAL_KEY, VK_ADD,
    VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5,
    VK_F6, VK_F7, VK_F8, VK_F9, VK_F10, VK_F11, VK_F12, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU,
    VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
    VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, CS_DBLCLKS, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE,
    ChildWindowFromPointEx, EnumWindows, GCL_STYLE, GUITHREADINFO, GW_HWNDPREV, GWL_EXSTYLE,
    GetClassLongW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics,
    GetWindow, GetWindowLongW, GetWindowThreadProcessId, IsChild, IsIconic, IsWindow,
    IsWindowVisible, PostMessageW, SET_WINDOW_POS_FLAGS, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSENDCHANGING, SWP_NOSIZE, SetCursorPos, SetForegroundWindow, SetWindowPos, WM_CHAR,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WS_EX_TOPMOST,
};
use windows::core::BOOL;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedKeystroke {
    pub vk: u16,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub win: bool,
}

impl ParsedKeystroke {
    pub fn has_modifiers(&self) -> bool {
        self.ctrl || self.shift || self.alt || self.win
    }
}

pub fn parse_keystroke(combo: &str) -> CtlResult<ParsedKeystroke> {
    let parts: Vec<String> = combo
        .split('+')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(CtlError::new("invalid_key", "按键组合不能为空。"));
    }

    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut win = false;
    let mut key_token: Option<&str> = None;

    for tok in &parts {
        match tok.as_str() {
            "ctrl" | "control" => ctrl = true,
            "shift" => shift = true,
            "alt" | "opt" | "option" => alt = true,
            "win" | "windows" | "cmd" | "command" | "meta" | "super" => win = true,
            other => key_token = Some(other),
        }
    }

    let Some(token) = key_token else {
        return Err(CtlError::new(
            "invalid_key",
            format!("按键组合缺少主键：{combo}"),
        ));
    };

    let vk = map_key_name(token).ok_or_else(|| {
        CtlError::new("invalid_key", format!("无法识别的按键名称：{token}"))
    })?;

    Ok(ParsedKeystroke {
        vk,
        ctrl,
        shift,
        alt,
        win,
    })
}

fn map_key_name(token: &str) -> Option<u16> {
    if token.len() == 1 {
        let ch = token.bytes().next()?;
        if ch.is_ascii_lowercase() {
            return Some((ch - b'a' + b'A') as u16);
        }
        if ch.is_ascii_digit() {
            return Some(ch as u16);
        }
    }

    let vk = match token {
        "enter" | "return" => VK_RETURN.0,
        "tab" => VK_TAB.0,
        "space" => VK_SPACE.0,
        "backspace" | "delete" => VK_BACK.0,
        "forwarddelete" | "del" => VK_DELETE.0,
        "esc" | "escape" => VK_ESCAPE.0,
        "home" => VK_HOME.0,
        "end" => VK_END.0,
        "pageup" => VK_PRIOR.0,
        "pagedown" => VK_NEXT.0,
        "left" => VK_LEFT.0,
        "right" => VK_RIGHT.0,
        "up" => VK_UP.0,
        "down" => VK_DOWN.0,
        "f1" => VK_F1.0,
        "f2" => VK_F2.0,
        "f3" => VK_F3.0,
        "f4" => VK_F4.0,
        "f5" => VK_F5.0,
        "f6" => VK_F6.0,
        "f7" => VK_F7.0,
        "f8" => VK_F8.0,
        "f9" => VK_F9.0,
        "f10" => VK_F10.0,
        "f11" => VK_F11.0,
        "f12" => VK_F12.0,
        "=" | "equal" => VK_OEM_PLUS.0,
        "+" | "plus" => VK_ADD.0,
        "-" | "minus" => VK_OEM_MINUS.0,
        "[" => VK_OEM_4.0,
        "]" => VK_OEM_6.0,
        "\\" => VK_OEM_5.0,
        ";" => VK_OEM_1.0,
        "'" => VK_OEM_7.0,
        "," | "comma" => VK_OEM_COMMA.0,
        "." | "period" => VK_OEM_PERIOD.0,
        "/" | "slash" => VK_OEM_2.0,
        "`" => VK_OEM_3.0,
        _ => return token.parse::<u16>().ok(),
    };
    Some(vk)
}

pub fn logical_to_physical_screen(window: &WindowInfo, rx: f64, ry: f64) -> (i32, i32) {
    let hwnd = hwnd_from_id(window.window_id);
    let scale = window_dpi_scale(hwnd);
    if let Some(rect) = physical_window_rect(hwnd) {
        let px = rect.left + (rx * scale).round() as i32;
        let py = rect.top + (ry * scale).round() as i32;
        (px, py)
    } else {
        let px = ((window.bounds.x + rx) * scale).round() as i32;
        let py = ((window.bounds.y + ry) * scale).round() as i32;
        (px, py)
    }
}

pub(crate) fn windows_ahead(hwnd: HWND) -> impl Iterator<Item = HWND> {
    let mut visited = HashSet::from([id_from_hwnd(hwnd)]);
    std::iter::successors(Some(hwnd), |&current| unsafe {
        GetWindow(current, GW_HWNDPREV).ok()
    })
    .skip(1)
    // Windows can reorder during the walk and lead back to an already visited handle.
    .take_while(move |&window| visited.insert(id_from_hwnd(window)))
}

pub(crate) fn lowest_displaced_cover(
    z_order_top_to_bottom: &[u64],
    target: u64,
    covers_bottom_to_top: &[u64],
) -> Option<u64> {
    let target_index = z_order_top_to_bottom.iter().position(|&id| id == target)?;
    let behind_target = &z_order_top_to_bottom[target_index + 1..];
    if covers_bottom_to_top
        .iter()
        .any(|cover| behind_target.contains(cover))
    {
        return covers_bottom_to_top
            .iter()
            .copied()
            .find(|cover| z_order_top_to_bottom.contains(cover));
    }
    None
}

pub(crate) struct CoverZOrderGuard {
    target_id: u64,
    covers_bottom_to_top: Vec<u64>,
}

impl CoverZOrderGuard {
    pub(crate) fn capture(target: HWND) -> Self {
        let mut covers_bottom_to_top = Vec::new();
        if let Some(target_rect) = raw_window_rect(target) {
            covers_bottom_to_top.extend(
                windows_ahead(target)
                    .filter(|&window| {
                        (unsafe {
                            IsWindowVisible(window).as_bool()
                                && !IsIconic(window).as_bool()
                                && (GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0)
                                    == 0
                        }) && raw_window_rect(window).is_some_and(|rect| {
                            rect.left.max(target_rect.left) < rect.right.min(target_rect.right)
                                && rect.top.max(target_rect.top)
                                    < rect.bottom.min(target_rect.bottom)
                        }) && !is_window_cloaked(window)
                    })
                    .map(id_from_hwnd),
            );
        }
        Self {
            target_id: id_from_hwnd(target),
            covers_bottom_to_top,
        }
    }

    pub(crate) fn guard<T>(&self, body: impl FnOnce() -> T) -> T {
        if self.covers_bottom_to_top.is_empty() {
            return body();
        }

        thread::scope(|scope| {
            let (stop, stopped) = mpsc::channel::<()>();
            scope.spawn(move || {
                while stopped.recv_timeout(Duration::from_millis(4))
                    == Err(mpsc::RecvTimeoutError::Timeout)
                {
                    self.restore_async();
                }
            });
            let result = body();
            // Disconnecting wakes the watchdog before the scope joins it, including on unwind.
            drop(stop);
            result
        })
    }

    fn restore_async(&self) {
        // The UIA call may be waiting on the target's input thread.
        self.restore_z_order(SWP_ASYNCWINDOWPOS);
    }

    fn restore_z_order(&self, flags: SET_WINDOW_POS_FLAGS) {
        unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
            unsafe { &mut *(data.0 as *mut Vec<u64>) }.push(id_from_hwnd(hwnd));
            true.into()
        }

        let mut order = Vec::new();
        if unsafe { EnumWindows(Some(collect), LPARAM(&mut order as *mut Vec<u64> as isize)) }
            .is_ok()
            && let Some(cover) =
                lowest_displaced_cover(&order, self.target_id, &self.covers_bottom_to_top)
        {
            unsafe {
                let _ = SetWindowPos(
                    hwnd_from_id(self.target_id),
                    Some(hwnd_from_id(cover)),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOSENDCHANGING | flags,
                );
            }
        }
    }

    fn wait_and_restore(&self, duration: Duration) {
        if self.covers_bottom_to_top.is_empty() {
            thread::sleep(duration);
            return;
        }
        let deadline = Instant::now() + duration;
        loop {
            self.restore_z_order(SET_WINDOW_POS_FLAGS::default());
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(5)));
        }
    }

    pub(crate) fn restore(mut self) {
        self.settle();
        self.covers_bottom_to_top.clear();
    }

    fn settle(&self) {
        if !self.covers_bottom_to_top.is_empty() {
            // UIA Invoke can return before a native button processes its posted BM_CLICK.
            self.wait_and_restore(Duration::from_millis(25));
        }
    }
}

impl Drop for CoverZOrderGuard {
    fn drop(&mut self) {
        self.settle();
    }
}

pub fn focus_return_pid(
    mode: RequestedMode,
    previous_pid: Option<u32>,
    target_pid: u32,
    current_pid: Option<u32>,
) -> Option<u32> {
    previous_pid.filter(|&pid| {
        mode == RequestedMode::Activate
            && pid > 0
            && pid != target_pid
            && current_pid == Some(target_pid)
    })
}

pub struct FocusReturn {
    previous_hwnd: HWND,
    previous_pid: Option<u32>,
    target_pid: u32,
    completed: bool,
}

impl FocusReturn {
    pub fn capture(target_pid: u32) -> Self {
        let previous_hwnd = unsafe { GetForegroundWindow() };
        let previous_pid = window_pid(previous_hwnd).filter(|&pid| pid != target_pid);
        if let Some(pid) = previous_pid {
            cache_focus_window(pid, previous_hwnd);
        }
        Self {
            previous_hwnd,
            previous_pid,
            target_pid,
            completed: false,
        }
    }

    fn return_pid(&self) -> Option<u32> {
        focus_return_pid(
            RequestedMode::Activate,
            self.previous_pid,
            self.target_pid,
            window_pid(unsafe { GetForegroundWindow() }),
        )
    }

    fn restore(&self) -> bool {
        let Some(pid) = self.return_pid() else {
            return false;
        };
        if !is_visible_window_of_pid(self.previous_hwnd, pid) || self.return_pid() != Some(pid) {
            return false;
        }
        bring_window_to_front(self.previous_hwnd, pid);
        wait_for_foreground(self.previous_hwnd, Duration::from_millis(300))
    }

    pub fn finish(mut self, restore_focus: bool) -> (bool, Option<u32>) {
        let restored = restore_focus && self.restore();
        self.completed = true;
        (restored, if restored { None } else { self.return_pid() })
    }
}

impl Drop for FocusReturn {
    fn drop(&mut self) {
        if !self.completed {
            self.restore();
        }
    }
}

fn focus_cache_path(pid: u32) -> PathBuf {
    std::env::temp_dir()
        .join("win-ctl")
        .join(format!("focus-pid-{pid}.json"))
}

fn cache_focus_window(pid: u32, hwnd: HWND) {
    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
    let path = focus_cache_path(pid);
    let temp = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed),
    ));
    let result = std::fs::create_dir_all(path.parent().expect("cache directory"))
        .and_then(|()| {
            std::fs::write(
                &temp,
                serde_json::json!({"windowId": id_from_hwnd(hwnd)}).to_string(),
            )
        })
        .and_then(|()| std::fs::rename(&temp, &path));
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
}

pub fn is_visible_window_of_pid(hwnd: HWND, pid: u32) -> bool {
    (unsafe { IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool() })
        && window_pid(hwnd) == Some(pid)
}

pub fn cached_focus_window(pid: u32) -> Option<HWND> {
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(focus_cache_path(pid)).ok()?).ok()?;
    let id = json.get("windowId")?.as_u64()?;
    let hwnd = hwnd_from_id(id);
    (id_from_hwnd(hwnd) == id && is_visible_window_of_pid(hwnd, pid)).then_some(hwnd)
}

fn wait_for_foreground(hwnd: HWND, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if unsafe { GetForegroundWindow() } == hwnd {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub fn require_foreground(window: &WindowInfo) -> CtlResult<()> {
    require_unlocked_session()?;
    let hwnd = hwnd_from_id(window.window_id);
    if unsafe { GetForegroundWindow() != hwnd || IsIconic(hwnd).as_bool() }
        || !is_visible_window_of_pid(hwnd, window.pid)
        || is_window_cloaked(hwnd)
    {
        return Err(CtlError::new(
            "activation_failed",
            "目标窗口不在前台；未继续发送输入事件。",
        ));
    }
    Ok(())
}

/// Keep the previous foreground window guarded through input and post-action work.
pub fn with_temporary_activation(
    window: &WindowInfo,
    restore_focus: bool,
    cross_desktop_focus: Option<FocusReturn>,
    body: impl FnOnce() -> CtlResult<()>,
) -> CtlResult<(bool, Option<u32>)> {
    let target = hwnd_from_id(window.window_id);
    let already_activated = cross_desktop_focus.is_some();
    let focus = cross_desktop_focus.unwrap_or_else(|| FocusReturn::capture(window.pid));
    if !already_activated && unsafe { GetForegroundWindow() } != target {
        if is_visible_window_of_pid(target, window.pid) {
            bring_window_to_front(target, window.pid);
            if wait_for_foreground(target, Duration::from_millis(300)) {
                // Allow the target to process its activation before injecting input.
                thread::sleep(Duration::from_millis(120));
            }
        }
    }
    require_foreground(window)?;

    let mut cursor = POINT::default();
    let has_cursor = unsafe { GetCursorPos(&mut cursor).is_ok() };
    let result = body();
    if has_cursor {
        unsafe {
            let _ = SetCursorPos(cursor.x, cursor.y);
        }
    }
    result?;
    Ok(focus.finish(restore_focus))
}

pub fn bring_window_to_front(hwnd: HWND, pid: u32) -> bool {
    unsafe {
        if GetForegroundWindow() == hwnd || SetForegroundWindow(hwnd).as_bool() {
            return true;
        }
        let _ = AllowSetForegroundWindow(pid);
        let cur_tid = GetCurrentThreadId();
        let fg_tid = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let target_tid = GetWindowThreadProcessId(hwnd, None);
        let attached_fg =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let activated = SetForegroundWindow(hwnd).as_bool();

        if attached_target {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
        activated
    }
}

fn make_lparam(x: i32, y: i32) -> LPARAM {
    let lx = (x as i16 as u16) as usize;
    let ly = (y as i16 as u16) as usize;
    LPARAM(((ly << 16) | lx) as isize)
}

fn find_deepest_child(root: HWND, screen_x: i32, screen_y: i32) -> (HWND, POINT) {
    let mut current = root;
    loop {
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        unsafe {
            if !ScreenToClient(current, &mut pt).as_bool() {
                return (current, pt);
            }
            let child =
                ChildWindowFromPointEx(current, pt, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED);
            if child.0.is_null() || child == current {
                return (current, pt);
            }
            current = child;
        }
    }
}

fn resolve_keyboard_target(hwnd: HWND) -> HWND {
    let mut gui_info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let tid = GetWindowThreadProcessId(hwnd, None);
        if tid != 0 && GetGUIThreadInfo(tid, &mut gui_info).is_ok() {
            let focus = gui_info.hwndFocus;
            if !focus.0.is_null() && (focus == hwnd || IsChild(hwnd, focus).as_bool()) {
                return focus;
            }
        }
    }
    hwnd
}

/// L2 background key press via PostMessageW (no activation).
pub fn post_key_background(window: &WindowInfo, ks: &ParsedKeystroke) -> CtlResult<()> {
    let hwnd = resolve_keyboard_target(hwnd_from_id(window.window_id));
    unsafe {
        if ks.ctrl {
            let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(VK_CONTROL.0 as usize), LPARAM(0));
        }
        if ks.alt {
            let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(VK_MENU.0 as usize), LPARAM(0));
        }
        if ks.shift {
            let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(VK_SHIFT.0 as usize), LPARAM(0));
        }
        if ks.win {
            let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(VK_LWIN.0 as usize), LPARAM(0));
        }
        PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(ks.vk as usize), LPARAM(0))
            .map_err(|e| CtlError::new("internal_error", format!("PostMessageW WM_KEYDOWN 失败：{e}")))?;
        thread::sleep(Duration::from_millis(25));
        let _ = PostMessageW(Some(hwnd), WM_KEYUP, WPARAM(ks.vk as usize), LPARAM(0));
        if ks.win {
            let _ = PostMessageW(Some(hwnd), WM_KEYUP, WPARAM(VK_LWIN.0 as usize), LPARAM(0));
        }
        if ks.shift {
            let _ = PostMessageW(Some(hwnd), WM_KEYUP, WPARAM(VK_SHIFT.0 as usize), LPARAM(0));
        }
        if ks.alt {
            let _ = PostMessageW(Some(hwnd), WM_KEYUP, WPARAM(VK_MENU.0 as usize), LPARAM(0));
        }
        if ks.ctrl {
            let _ = PostMessageW(Some(hwnd), WM_KEYUP, WPARAM(VK_CONTROL.0 as usize), LPARAM(0));
        }
    }
    thread::sleep(Duration::from_millis(60));
    Ok(())
}

/// L2 background Unicode text typing via WM_CHAR.
pub fn post_unicode_text_background(window: &WindowInfo, text: &str) -> CtlResult<()> {
    let hwnd = resolve_keyboard_target(hwnd_from_id(window.window_id));
    unsafe {
        for ch in text.chars() {
            if ch == '\n' {
                let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(VK_RETURN.0 as usize), LPARAM(0));
                let _ = PostMessageW(Some(hwnd), WM_KEYUP, WPARAM(VK_RETURN.0 as usize), LPARAM(0));
            } else {
                let mut buf = [0u16; 2];
                for &unit in ch.encode_utf16(&mut buf).iter() {
                    PostMessageW(Some(hwnd), WM_CHAR, WPARAM(unit as usize), LPARAM(0)).map_err(
                        |e| CtlError::new("internal_error", format!("PostMessageW WM_CHAR 失败：{e}")),
                    )?;
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    thread::sleep(Duration::from_millis(60));
    Ok(())
}

/// Splits a non-zero scroll delta into at most `max_steps` smooth integer steps whose sum equals `total`.
pub fn split_scroll_deltas(total: i32, max_steps: i32) -> Vec<i32> {
    if total == 0 || max_steps <= 0 {
        return Vec::new();
    }
    let steps = (max_steps as u32).min(total.unsigned_abs()) as i32;
    let base = total / steps;
    let rem = total % steps;
    let sign = if rem >= 0 { 1 } else { -1 };
    let extra_count = rem.abs();
    (0..steps)
        .map(|i| base + if i < extra_count { sign } else { 0 })
        .collect()
}

/// L2 background mouse click via PostMessageW to deepest child window at (rx, ry).
pub(crate) fn post_mouse_click_background(
    window: &WindowInfo,
    rx: f64,
    ry: f64,
    right_button: bool,
    double_click: bool,
    covers: &CoverZOrderGuard,
) -> CtlResult<()> {
    let hwnd = hwnd_from_id(window.window_id);
    let (sx, sy) = logical_to_physical_screen(window, rx, ry);
    let (target, pt) = find_deepest_child(hwnd, sx, sy);
    let lp = make_lparam(pt.x, pt.y);
    let (down_msg, up_msg, dbl_msg, wparam) = if right_button {
        (WM_RBUTTONDOWN, WM_RBUTTONUP, WM_RBUTTONDBLCLK, WPARAM(0x0002))
    } else {
        (WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, WPARAM(0x0001))
    };

    unsafe {
        // Send WM_MOUSEMOVE first so frameworks like GPUI/Electron/Qt update internal
        // hover/cursor state before handling button down/up in the background.
        let _ = PostMessageW(Some(target), WM_MOUSEMOVE, WPARAM(0), lp);
        covers.wait_and_restore(Duration::from_millis(15));

        PostMessageW(Some(target), down_msg, wparam, lp)
            .map_err(|e| CtlError::new("internal_error", format!("PostMessageW click 失败：{e}")))?;
        covers.wait_and_restore(Duration::from_millis(40));
        let _ = PostMessageW(Some(target), up_msg, WPARAM(0), lp);
        if double_click {
            // Windows classes without CS_DBLCLKS (such as GPUI) track double-clicks from
            // two consecutive WM_*BUTTONDOWN messages rather than WM_*BUTTONDBLCLK.
            let class_style = GetClassLongW(target, GCL_STYLE);
            let second_down = if (class_style & CS_DBLCLKS.0) != 0 {
                dbl_msg
            } else {
                down_msg
            };
            covers.wait_and_restore(Duration::from_millis(40));
            let _ = PostMessageW(Some(target), second_down, wparam, lp);
            covers.wait_and_restore(Duration::from_millis(40));
            let _ = PostMessageW(Some(target), up_msg, WPARAM(0), lp);
        }
    }
    covers.wait_and_restore(Duration::from_millis(80));
    Ok(())
}

/// L2 background mouse scroll via WM_MOUSEWHEEL / WM_MOUSEHWHEEL.
pub fn post_scroll_background(
    window: &WindowInfo,
    rx: f64,
    ry: f64,
    dx: i32,
    dy: i32,
) -> CtlResult<()> {
    let hwnd = hwnd_from_id(window.window_id);
    let (sx, sy) = logical_to_physical_screen(window, rx, ry);
    let (target, pt) = find_deepest_child(hwnd, sx, sy);
    let client_lp = make_lparam(pt.x, pt.y);
    // WM_MOUSEWHEEL takes screen coordinates in lParam and wheel delta in high word of wParam
    let screen_lp = make_lparam(sx, sy);
    let y_steps = split_scroll_deltas(dy, 6);
    let x_steps = split_scroll_deltas(dx, 6);
    let total_steps = y_steps.len().max(x_steps.len());

    unsafe {
        let _ = PostMessageW(Some(target), WM_MOUSEMOVE, WPARAM(0), client_lp);
        thread::sleep(Duration::from_millis(15));

        for i in 0..total_steps {
            if let Some(&step_y) = y_steps.get(i) {
                let wp = WPARAM((((step_y as i16) as u16) as usize) << 16);
                let _ = PostMessageW(Some(target), WM_MOUSEWHEEL, wp, screen_lp);
            }
            if let Some(&step_x) = x_steps.get(i) {
                let wp = WPARAM((((step_x as i16) as u16) as usize) << 16);
                let _ = PostMessageW(Some(target), WM_MOUSEHWHEEL, wp, screen_lp);
            }
            thread::sleep(Duration::from_millis(22));
        }
    }
    thread::sleep(Duration::from_millis(80));
    Ok(())
}

fn send_key_input(vk: u16, up: bool) {
    let flags = if up {
        KEYEVENTF_KEYUP
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

/// L3 hardware-level key combo via SendInput (must be called after window is activated).
pub fn send_key_hid(ks: &ParsedKeystroke) -> CtlResult<()> {
    if ks.ctrl {
        send_key_input(VK_CONTROL.0, false);
    }
    if ks.alt {
        send_key_input(VK_MENU.0, false);
    }
    if ks.shift {
        send_key_input(VK_SHIFT.0, false);
    }
    if ks.win {
        send_key_input(VK_LWIN.0, false);
    }
    send_key_input(ks.vk, false);
    thread::sleep(Duration::from_millis(25));
    send_key_input(ks.vk, true);
    if ks.win {
        send_key_input(VK_LWIN.0, true);
    }
    if ks.shift {
        send_key_input(VK_SHIFT.0, true);
    }
    if ks.alt {
        send_key_input(VK_MENU.0, true);
    }
    if ks.ctrl {
        send_key_input(VK_CONTROL.0, true);
    }
    thread::sleep(Duration::from_millis(60));
    Ok(())
}

/// L3 hardware-level Unicode text injection via KEYEVENTF_UNICODE.
pub fn send_unicode_text_hid(text: &str) -> CtlResult<()> {
    for ch in text.chars() {
        if ch == '\n' {
            send_key_input(VK_RETURN.0, false);
            thread::sleep(Duration::from_millis(15));
            send_key_input(VK_RETURN.0, true);
        } else {
            let mut buf = [0u16; 2];
            for &unit in ch.encode_utf16(&mut buf).iter() {
                let down = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                let up = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                unsafe {
                    SendInput(&[down, up], std::mem::size_of::<INPUT>() as i32);
                }
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_millis(60));
    Ok(())
}

fn move_mouse_absolute(screen_x: i32, screen_y: i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let norm_x = (((screen_x - vx) as f64) * 65535.0 / (vw - 1).max(1) as f64).round() as i32;
        let norm_y = (((screen_y - vy) as f64) * 65535.0 / (vh - 1).max(1) as f64).round() as i32;
        let mv = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: norm_x,
                    dy: norm_y,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        SendInput(&[mv], std::mem::size_of::<INPUT>() as i32);
        let _ = SetCursorPos(screen_x, screen_y);
    }
}

/// L3 hardware-level mouse click via SendInput.
pub fn send_mouse_click_hid(
    window: &WindowInfo,
    rx: f64,
    ry: f64,
    right_button: bool,
    double_click: bool,
) -> CtlResult<()> {
    let (sx, sy) = logical_to_physical_screen(window, rx, ry);
    move_mouse_absolute(sx, sy);
    thread::sleep(Duration::from_millis(30));

    let (down_flag, up_flag) = if right_button {
        (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
    } else {
        (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
    };
    let clicks = if double_click { 2 } else { 1 };
    for _ in 0..clicks {
        let down = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: down_flag,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let up = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: up_flag,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            SendInput(&[down], std::mem::size_of::<INPUT>() as i32);
        }
        thread::sleep(Duration::from_millis(40));
        unsafe {
            SendInput(&[up], std::mem::size_of::<INPUT>() as i32);
        }
        thread::sleep(Duration::from_millis(40));
    }
    thread::sleep(Duration::from_millis(80));
    Ok(())
}

/// L3 hardware-level smooth scroll via SendInput.
pub fn send_scroll_hid(window: &WindowInfo, rx: f64, ry: f64, dx: i32, dy: i32) -> CtlResult<()> {
    let (sx, sy) = logical_to_physical_screen(window, rx, ry);
    move_mouse_absolute(sx, sy);
    thread::sleep(Duration::from_millis(30));

    let y_steps = split_scroll_deltas(dy, 6);
    let x_steps = split_scroll_deltas(dx, 6);
    let total_steps = y_steps.len().max(x_steps.len());
    for i in 0..total_steps {
        if let Some(&step_y) = y_steps.get(i) {
            let inp = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: step_y as u32,
                        dwFlags: MOUSEEVENTF_WHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            unsafe {
                SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
            }
        }
        if let Some(&step_x) = x_steps.get(i) {
            let inp = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: step_x as u32,
                        dwFlags: MOUSEEVENTF_HWHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            unsafe {
                SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
            }
        }
        thread::sleep(Duration::from_millis(22));
    }
    thread::sleep(Duration::from_millis(80));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::lowest_displaced_cover;

    #[test]
    fn target_behind_covers_needs_no_restoration() {
        assert_eq!(lowest_displaced_cover(&[3, 2, 1], 1, &[2, 3]), None);
    }

    #[test]
    fn target_above_single_cover_restores_behind_it() {
        assert_eq!(lowest_displaced_cover(&[3, 1, 2], 1, &[2]), Some(2));
    }

    #[test]
    fn target_above_multiple_covers_restores_behind_lowest_captured_cover() {
        assert_eq!(lowest_displaced_cover(&[1, 3, 2], 1, &[2, 3]), Some(2));
        assert_eq!(lowest_displaced_cover(&[1, 2, 3], 1, &[2, 3]), Some(2));
        assert_eq!(lowest_displaced_cover(&[2, 1, 3], 1, &[2, 3]), Some(2));
    }

    #[test]
    fn closed_cover_is_skipped_during_restoration() {
        assert_eq!(lowest_displaced_cover(&[1, 3], 1, &[2, 3]), Some(3));
    }
}
