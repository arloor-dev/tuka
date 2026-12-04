use crate::models::{CtlError, CtlResult, WindowInfo};
use crate::window_manager::{hwnd_from_id, physical_window_rect, window_dpi_scale};
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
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
    ChildWindowFromPointEx, GCL_STYLE, GetClassLongW, GetCursorPos, GetForegroundWindow,
    GetSystemMetrics, GetWindowThreadProcessId, IsIconic, PostMessageW, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_RESTORE, SW_SHOW, SetCursorPos,
    SetForegroundWindow, ShowWindow, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK,
    WM_RBUTTONDOWN, WM_RBUTTONUP,
};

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

/// Temporarily activates the target window, executes `body`, and optionally restores
/// the previous foreground window and mouse cursor position.
pub fn with_temporary_activation<F>(
    window: &WindowInfo,
    restore_focus: bool,
    body: F,
) -> CtlResult<bool>
where
    F: FnOnce() -> CtlResult<()>,
{
    let target_hwnd = hwnd_from_id(window.window_id);
    let prev_fg = unsafe { GetForegroundWindow() };
    let mut prev_cursor = POINT::default();
    let has_cursor = unsafe { GetCursorPos(&mut prev_cursor).is_ok() };

    let was_different = !prev_fg.0.is_null() && prev_fg != target_hwnd;

    bring_window_to_front(target_hwnd, window.pid);
    thread::sleep(Duration::from_millis(120));

    let res = body();

    let mut restored = false;
    if has_cursor {
        unsafe {
            let _ = SetCursorPos(prev_cursor.x, prev_cursor.y);
        }
    }
    if restore_focus && was_different {
        thread::sleep(Duration::from_millis(50));
        bring_window_to_front(prev_fg, 0);
        restored = true;
    }

    res?;
    Ok(restored)
}

fn bring_window_to_front(hwnd: HWND, pid: u32) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let cur_tid = GetCurrentThreadId();
        let fg_hwnd = GetForegroundWindow();
        let fg_tid = if !fg_hwnd.0.is_null() {
            GetWindowThreadProcessId(fg_hwnd, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(hwnd, None);
        let attached_fg = fg_tid != 0 && fg_tid != cur_tid
            && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0 && target_tid != cur_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        if attached_target {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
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

/// L2 background key press via PostMessageW (no activation).
pub fn post_key_background(window: &WindowInfo, ks: &ParsedKeystroke) -> CtlResult<()> {
    let hwnd = hwnd_from_id(window.window_id);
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
    let hwnd = hwnd_from_id(window.window_id);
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
pub fn post_mouse_click_background(
    window: &WindowInfo,
    rx: f64,
    ry: f64,
    right_button: bool,
    double_click: bool,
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
        thread::sleep(Duration::from_millis(15));

        PostMessageW(Some(target), down_msg, wparam, lp)
            .map_err(|e| CtlError::new("internal_error", format!("PostMessageW click 失败：{e}")))?;
        thread::sleep(Duration::from_millis(40));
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
            thread::sleep(Duration::from_millis(40));
            let _ = PostMessageW(Some(target), second_down, wparam, lp);
            thread::sleep(Duration::from_millis(40));
            let _ = PostMessageW(Some(target), up_msg, WPARAM(0), lp);
        }
    }
    thread::sleep(Duration::from_millis(80));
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
