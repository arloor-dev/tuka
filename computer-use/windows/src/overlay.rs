use crate::event_injector::logical_to_physical_screen;
use crate::models::{RectDTO, WindowInfo};
use crate::window_manager::{hwnd_from_id, is_window_cloaked, physical_window_rect, window_dpi_scale};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{self, BufRead, Write};
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CLEARTYPE_QUALITY, CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET,
    DIB_RGB_COLORS, DT_CALCRECT, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FW_SEMIBOLD, GetDC,
    HGDIOBJ, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GA_ROOT, GetAncestor,
    GetMessageW, GetSystemMetrics, HWND_TOPMOST, IsIconic, IsWindowVisible, KillTimer, MSG,
    PostMessageW, PostQuitMessage, RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA,
    SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetTimer,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, SystemParametersInfoW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE,
    WM_CLOSE, WM_DESTROY, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WindowFromPoint,
};
use windows::core::w;

pub const OVERLAY_ADDR_ENV: &str = "TUKA_COMPUTER_OVERLAY_ADDR";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OverlayEvent {
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<RectDTO>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub background: bool,
}

pub fn parse_loopback_endpoint(raw: &str) -> Option<SocketAddr> {
    let trimmed = raw.trim();
    let (host, port_str) = trimmed.rsplit_once(':')?;
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }
    if host == "127.0.0.1" || host == "localhost" {
        Some(SocketAddr::from(([127, 0, 0, 1], port)))
    } else {
        None
    }
}

fn configured_endpoint() -> Option<SocketAddr> {
    let raw = std::env::var(OVERLAY_ADDR_ENV).ok()?;
    parse_loopback_endpoint(&raw)
}

/// Returns true when `hwnd` is visible, unminimized, uncloaked, and is the topmost
/// non-transparent window at physical screen point `(px, py)`.
pub fn is_point_visible_in_window(hwnd: HWND, px: i32, py: i32) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || is_window_cloaked(hwnd) {
            return false;
        }
        let hit = WindowFromPoint(POINT { x: px, y: py });
        if hit.0.is_null() {
            return false;
        }
        let root = GetAncestor(hit, GA_ROOT);
        root == hwnd || hit == hwnd
    }
}

fn logical_rect_to_physical(window: &WindowInfo, rel: &RectDTO) -> RectDTO {
    let hwnd = hwnd_from_id(window.window_id);
    let scale = window_dpi_scale(hwnd);
    let (ox, oy) = if let Some(r) = physical_window_rect(hwnd) {
        (r.left as f64, r.top as f64)
    } else {
        (window.bounds.x * scale, window.bounds.y * scale)
    };
    RectDTO {
        x: (ox + rel.x * scale).round(),
        y: (oy + rel.y * scale).round(),
        w: (rel.w * scale).round(),
        h: (rel.h * scale).round(),
    }
}

fn send_event(ev: &OverlayEvent, lead_ms: u64) {
    let Some(endpoint) = configured_endpoint() else {
        return;
    };
    let Ok(payload) = serde_json::to_vec(ev) else {
        return;
    };
    if let Ok(sock) = UdpSocket::bind("127.0.0.1:0") {
        let _ = sock.send_to(&payload, endpoint);
    }
    if lead_ms > 0 {
        thread::sleep(Duration::from_millis(lead_ms));
    }
}

pub fn notify_click(
    window: &WindowInfo,
    rx: f64,
    ry: f64,
    target_rect: Option<&RectDTO>,
    right_button: bool,
    double_click: bool,
) {
    if configured_endpoint().is_none() {
        return;
    }
    let hwnd = hwnd_from_id(window.window_id);
    let (px, py) = logical_to_physical_screen(window, rx, ry);
    let visible = is_point_visible_in_window(hwnd, px, py);
    let action = if right_button {
        "right_click"
    } else if double_click {
        "double_click"
    } else {
        "click"
    };
    let label = if right_button {
        "右键"
    } else if double_click {
        "双击"
    } else {
        "点击"
    };
    let ev = OverlayEvent {
        action: action.to_string(),
        x: Some(px as f64),
        y: Some(py as f64),
        rect: target_rect.map(|r| logical_rect_to_physical(window, r)),
        app: Some(window.app_name.clone()),
        label: Some(label.to_string()),
        background: !visible,
    };
    send_event(&ev, if visible { 110 } else { 0 });
}

pub fn notify_fill(window: &WindowInfo, rx: f64, ry: f64, target_rect: Option<&RectDTO>) {
    if configured_endpoint().is_none() {
        return;
    }
    let hwnd = hwnd_from_id(window.window_id);
    let (px, py) = logical_to_physical_screen(window, rx, ry);
    let visible = is_point_visible_in_window(hwnd, px, py);
    let ev = OverlayEvent {
        action: "fill".to_string(),
        x: Some(px as f64),
        y: Some(py as f64),
        rect: target_rect.map(|r| logical_rect_to_physical(window, r)),
        app: Some(window.app_name.clone()),
        label: Some("输入".to_string()),
        background: !visible,
    };
    send_event(&ev, if visible { 90 } else { 0 });
}

pub fn notify_scroll(window: &WindowInfo, rx: f64, ry: f64, dx: i32, dy: i32) {
    if configured_endpoint().is_none() {
        return;
    }
    let hwnd = hwnd_from_id(window.window_id);
    let (px, py) = logical_to_physical_screen(window, rx, ry);
    let visible = is_point_visible_in_window(hwnd, px, py);
    let label = if dy < 0 {
        "向下滚动"
    } else if dy > 0 {
        "向上滚动"
    } else if dx != 0 {
        "横向滚动"
    } else {
        "滚动"
    };
    let ev = OverlayEvent {
        action: "scroll".to_string(),
        x: Some(px as f64),
        y: Some(py as f64),
        rect: None,
        app: Some(window.app_name.clone()),
        label: Some(label.to_string()),
        background: !visible,
    };
    send_event(&ev, if visible { 80 } else { 0 });
}

pub fn notify_key(window: &WindowInfo, combo: &str) {
    if configured_endpoint().is_none() {
        return;
    }
    let hwnd = hwnd_from_id(window.window_id);
    let (px, py) = logical_to_physical_screen(window, window.bounds.w / 2.0, window.bounds.h / 2.0);
    let visible = is_point_visible_in_window(hwnd, px, py);
    let ev = OverlayEvent {
        action: "key".to_string(),
        x: if visible { Some(px as f64) } else { None },
        y: if visible { Some(py as f64) } else { None },
        rect: None,
        app: Some(window.app_name.clone()),
        label: Some(format!("按键 {combo}")),
        background: !visible,
    };
    send_event(&ev, 0);
}

pub fn notify_type(window: &WindowInfo) {
    if configured_endpoint().is_none() {
        return;
    }
    let hwnd = hwnd_from_id(window.window_id);
    let (px, py) = logical_to_physical_screen(window, window.bounds.w / 2.0, window.bounds.h / 2.0);
    let visible = is_point_visible_in_window(hwnd, px, py);
    let ev = OverlayEvent {
        action: "type".to_string(),
        x: if visible { Some(px as f64) } else { None },
        y: if visible { Some(py as f64) } else { None },
        rect: None,
        app: Some(window.app_name.clone()),
        label: Some("输入文本".to_string()),
        background: !visible,
    };
    send_event(&ev, 0);
}

// ============================================================================
// Native Win32 Per-Pixel Layered Virtual Cursor Overlay Host (`win-ctl overlay`)
// ============================================================================

#[derive(Clone)]
struct Ripple {
    started: Instant,
    delay: Duration,
    color: [u8; 3],
}

enum VisualMode {
    Hidden,
    Cursor,
    BackgroundBadge,
}

struct OverlayState {
    queue: Arc<Mutex<VecDeque<OverlayEvent>>>,
    cursor_hwnd: HWND,
    highlight_hwnd: HWND,
    scale: f32,
    idle_timeout: Duration,
    last_activity: Instant,

    mode: VisualMode,
    has_pos: bool,
    from_x: f64,
    from_y: f64,
    to_x: f64,
    to_y: f64,
    cur_x: f64,
    cur_y: f64,
    move_start: Instant,
    press_start: Option<Instant>,
    press_emerald: bool,
    ripples: Vec<Ripple>,
    label: String,
    bg_text: String,

    highlight_rect: Option<RectDTO>,
    highlight_until: Option<Instant>,
    badge_until: Option<Instant>,
    cursor_fade_start: Option<Instant>,
    cursor_hide_at: Option<Instant>,

    dirty: bool,
    cursor_shown: bool,
    highlight_shown: bool,
}

static STATE_CELL: Mutex<Option<usize>> = Mutex::new(None);

pub fn run_overlay(idle_timeout_secs: u64) -> i32 {
    let sock = match UdpSocket::bind("127.0.0.1:0") {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error [overlay_bind_failed]: {e}");
            return 1;
        }
    };
    let Ok(local_addr) = sock.local_addr() else {
        eprintln!("error [overlay_bind_failed]: failed to query bound port");
        return 1;
    };

    let queue: Arc<Mutex<VecDeque<OverlayEvent>>> = Arc::new(Mutex::new(VecDeque::new()));

    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("TukaVirtualCursorOverlayClass");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW;

        let Ok(cursor_hwnd) = CreateWindowExW(
            ex_style,
            class_name,
            w!("Tuka Cursor Overlay"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinstance.into()),
            None,
        ) else {
            eprintln!("error [overlay_window_failed]: failed to create cursor window");
            return 1;
        };

        let Ok(highlight_hwnd) = CreateWindowExW(
            ex_style,
            class_name,
            w!("Tuka Highlight Overlay"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinstance.into()),
            None,
        ) else {
            let _ = DestroyWindow(cursor_hwnd);
            eprintln!("error [overlay_window_failed]: failed to create highlight window");
            return 1;
        };

        let _ = SetWindowDisplayAffinity(cursor_hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = SetWindowDisplayAffinity(highlight_hwnd, WDA_EXCLUDEFROMCAPTURE);

        let sys_dpi = GetDpiForSystem();
        let scale = if sys_dpi == 0 {
            1.0
        } else {
            (sys_dpi as f32 / 96.0).clamp(1.0, 2.5)
        };

        let mut state = Box::new(OverlayState {
            queue: Arc::clone(&queue),
            cursor_hwnd,
            highlight_hwnd,
            scale,
            idle_timeout: Duration::from_secs(idle_timeout_secs.max(5)),
            last_activity: Instant::now(),
            mode: VisualMode::Hidden,
            has_pos: false,
            from_x: 0.0,
            from_y: 0.0,
            to_x: 0.0,
            to_y: 0.0,
            cur_x: 0.0,
            cur_y: 0.0,
            move_start: Instant::now(),
            press_start: None,
            press_emerald: true,
            ripples: Vec::new(),
            label: "Tuka".to_string(),
            bg_text: "Tuka 后台操作中".to_string(),
            highlight_rect: None,
            highlight_until: None,
            badge_until: None,
            cursor_fade_start: None,
            cursor_hide_at: None,
            dirty: false,
            cursor_shown: false,
            highlight_shown: false,
        });

        let state_ptr = (&mut *state as *mut OverlayState) as usize;
        if let Ok(mut guard) = STATE_CELL.lock() {
            *guard = Some(state_ptr);
        }

        // Spawn UDP receiver thread
        let q_udp = Arc::clone(&queue);
        let hwnd_raw = cursor_hwnd.0 as usize;
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok((n, _)) = sock.recv_from(&mut buf) {
                if let Ok(ev) = serde_json::from_slice::<OverlayEvent>(&buf[..n]) {
                    let is_quit = matches!(ev.action.as_str(), "quit" | "exit");
                    if let Ok(mut q) = q_udp.lock() {
                        q.push_back(ev);
                    }
                    if is_quit {
                        let _ = PostMessageW(
                            Some(HWND(hwnd_raw as *mut std::ffi::c_void)),
                            WM_CLOSE,
                            WPARAM(0),
                            LPARAM(0),
                        );
                        break;
                    }
                }
            }
        });

        // Spawn stdin watcher thread (supports NDJSON + clean exit on EOF)
        let q_stdin = Arc::clone(&queue);
        thread::spawn(move || {
            let stdin = io::stdin();
            for line in stdin.lock().lines() {
                let Ok(text) = line else {
                    break;
                };
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(ev) = serde_json::from_str::<OverlayEvent>(trimmed) {
                    let is_quit = matches!(ev.action.as_str(), "quit" | "exit");
                    if let Ok(mut q) = q_stdin.lock() {
                        q.push_back(ev);
                    }
                    if is_quit {
                        break;
                    }
                }
            }
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut std::ffi::c_void)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        });

        // Ready handshake for parent daemon
        println!("READY 127.0.0.1:{}", local_addr.port());
        let _ = io::stdout().flush();

        let _ = SetTimer(Some(cursor_hwnd), 1, 16, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }

        let _ = KillTimer(Some(cursor_hwnd), 1);
        if let Ok(mut guard) = STATE_CELL.lock() {
            *guard = None;
        }
        let _ = DestroyWindow(highlight_hwnd);
        let _ = DestroyWindow(cursor_hwnd);
        drop(state);
    }

    0
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER => {
            if let Ok(guard) = STATE_CELL.lock() {
                if let Some(ptr) = *guard {
                    let state = unsafe { &mut *(ptr as *mut OverlayState) };
                    if hwnd == state.cursor_hwnd {
                        state.tick();
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

impl OverlayState {
    fn tick(&mut self) {
        let mut drained = Vec::new();
        if let Ok(mut q) = self.queue.lock() {
            while let Some(ev) = q.pop_front() {
                drained.push(ev);
            }
        }
        for ev in drained {
            if self.apply_event(ev) {
                unsafe { PostQuitMessage(0) };
                return;
            }
        }

        let now = Instant::now();
        if now.duration_since(self.last_activity) >= self.idle_timeout {
            unsafe { PostQuitMessage(0) };
            return;
        }

        // Update cursor glide interpolation
        let moving = match self.mode {
            VisualMode::Cursor => {
                let elapsed = now.duration_since(self.move_start).as_secs_f64();
                let t = (elapsed / 0.18).clamp(0.0, 1.0);
                let ease = 1.0 - (1.0 - t).powi(3);
                self.cur_x = self.from_x + (self.to_x - self.from_x) * ease;
                self.cur_y = self.from_y + (self.to_y - self.from_y) * ease;
                t < 1.0
            }
            _ => false,
        };

        // Prune finished ripples
        let had_ripples = !self.ripples.is_empty();
        self.ripples
            .retain(|r| now.duration_since(r.started) < r.delay + Duration::from_millis(500));
        let animating_ripples = !self.ripples.is_empty() || had_ripples;

        let pressing = self
            .press_start
            .map(|s| now.duration_since(s) < Duration::from_millis(220))
            .unwrap_or(false);

        // Handle badge / cursor auto-hide
        if let VisualMode::BackgroundBadge = self.mode {
            if let Some(until) = self.badge_until {
                if now >= until {
                    self.mode = VisualMode::Hidden;
                    self.hide_cursor_window();
                } else if until.saturating_duration_since(now) < Duration::from_millis(320) {
                    self.dirty = true;
                }
            }
        } else if let VisualMode::Cursor = self.mode {
            if let Some(hide_at) = self.cursor_hide_at {
                if now >= hide_at {
                    self.mode = VisualMode::Hidden;
                    self.hide_cursor_window();
                } else if hide_at.saturating_duration_since(now) < Duration::from_millis(400) {
                    self.dirty = true;
                } else if let Some(fade_at) = self.cursor_fade_start {
                    if now >= fade_at {
                        self.dirty = true;
                    }
                }
            }
        }

        // Handle highlight auto-hide
        if let Some(until) = self.highlight_until {
            if now >= until {
                self.highlight_rect = None;
                self.highlight_until = None;
                self.hide_highlight_window();
            } else if until.saturating_duration_since(now) < Duration::from_millis(320) || self.dirty {
                let alpha = (until.saturating_duration_since(now).as_secs_f32() / 0.32).clamp(0.0, 1.0);
                if let Some(rect) = self.highlight_rect.clone() {
                    self.render_highlight(&rect, alpha);
                }
            }
        }

        if self.dirty || moving || animating_ripples || pressing {
            self.dirty = false;
            match self.mode {
                VisualMode::Cursor => self.render_cursor(now),
                VisualMode::BackgroundBadge => self.render_background_badge(now),
                VisualMode::Hidden => self.hide_cursor_window(),
            }
        }
    }

    /// Returns true if overlay should quit.
    fn apply_event(&mut self, ev: OverlayEvent) -> bool {
        let now = Instant::now();
        self.last_activity = now;
        let action = ev.action.to_ascii_lowercase();
        match action.as_str() {
            "quit" | "exit" => return true,
            "hide" => {
                self.mode = VisualMode::Hidden;
                self.hide_cursor_window();
                self.hide_highlight_window();
                return false;
            }
            "idle" => {
                self.cursor_fade_start = Some(now);
                self.dirty = true;
                return false;
            }
            _ => {}
        }

        let default_lbl = match action.as_str() {
            "click" => "点击",
            "double_click" => "双击",
            "right_click" => "右键",
            "fill" => "输入",
            "type" => "输入文本",
            "scroll" => "滚动",
            "key" => "按键",
            "move" => "移动",
            _ => "操作中",
        };
        let lbl = ev.label.as_deref().unwrap_or(default_lbl);

        if ev.background || ev.x.is_none() || ev.y.is_none() {
            self.mode = VisualMode::BackgroundBadge;
            self.bg_text = match ev.app.as_deref() {
                Some(app) if !app.is_empty() => format!("Tuka 后台操作 {app} · {lbl}"),
                _ => format!("Tuka 后台操作 · {lbl}"),
            };
            self.badge_until = Some(now + Duration::from_millis(2800));
            self.hide_highlight_window();
            self.dirty = true;
            return false;
        }

        let tx = ev.x.unwrap_or(0.0);
        let ty = ev.y.unwrap_or(0.0);
        self.mode = VisualMode::Cursor;
        if !self.has_pos {
            self.from_x = tx;
            self.from_y = ty;
            self.cur_x = tx;
            self.cur_y = ty;
            self.has_pos = true;
        } else {
            self.from_x = self.cur_x;
            self.from_y = self.cur_y;
        }
        self.to_x = tx;
        self.to_y = ty;
        self.move_start = now;
        self.label = format!("Tuka · {lbl}");
        self.cursor_fade_start = Some(now + Duration::from_millis(4000));
        self.cursor_hide_at = Some(now + Duration::from_millis(9000));

        match action.as_str() {
            "click" => {
                self.press_start = Some(now);
                self.press_emerald = true;
                self.ripples.push(Ripple {
                    started: now,
                    delay: Duration::ZERO,
                    color: [99, 102, 241],
                });
            }
            "double_click" => {
                self.press_start = Some(now);
                self.press_emerald = true;
                self.ripples.push(Ripple {
                    started: now,
                    delay: Duration::ZERO,
                    color: [99, 102, 241],
                });
                self.ripples.push(Ripple {
                    started: now,
                    delay: Duration::from_millis(95),
                    color: [124, 58, 237],
                });
            }
            "right_click" => {
                self.press_start = Some(now);
                self.press_emerald = false;
                self.ripples.push(Ripple {
                    started: now,
                    delay: Duration::ZERO,
                    color: [245, 158, 11],
                });
            }
            "fill" | "type" => {
                self.ripples.push(Ripple {
                    started: now,
                    delay: Duration::ZERO,
                    color: [52, 211, 153],
                });
            }
            "scroll" => {
                self.ripples.push(Ripple {
                    started: now,
                    delay: Duration::ZERO,
                    color: [99, 102, 241],
                });
            }
            _ => {}
        }

        if let Some(rect) = ev.rect {
            self.highlight_until = Some(now + Duration::from_millis(750));
            self.render_highlight(&rect, 1.0);
            self.highlight_rect = Some(rect);
        }

        self.dirty = true;
        false
    }

    fn hide_cursor_window(&mut self) {
        if self.cursor_shown {
            unsafe {
                let _ = ShowWindow(self.cursor_hwnd, SW_HIDE);
            }
            self.cursor_shown = false;
        }
    }

    fn hide_highlight_window(&mut self) {
        if self.highlight_shown {
            unsafe {
                let _ = ShowWindow(self.highlight_hwnd, SW_HIDE);
            }
            self.highlight_shown = false;
        }
    }

    fn render_cursor(&mut self, now: Instant) {
        let s = self.scale;
        let tip_ox = (36.0 * s).round() as i32;
        let tip_oy = (36.0 * s).round() as i32;
        let win_w = (300.0 * s).round() as i32;
        let win_h = (108.0 * s).round() as i32;

        let mut opacity = 1.0f32;
        if let Some(hide_at) = self.cursor_hide_at {
            let rem = hide_at.saturating_duration_since(now).as_secs_f32();
            if rem < 0.35 {
                opacity = (rem / 0.35).clamp(0.0, 1.0);
            } else if let Some(fade_at) = self.cursor_fade_start {
                if now >= fade_at {
                    opacity = 0.62;
                }
            }
        }

        let mut buf = PixelCanvas::new(win_w as usize, win_h as usize);
        let tx = tip_ox as f32;
        let ty = tip_oy as f32;

        // 1. Soft indigo-violet radial ambient halo behind cursor tip
        buf.draw_radial_halo(tx, ty, 16.0 * s, [99, 102, 241], 0.34 * opacity);

        // 2. Active click/scroll ripples
        for r in &self.ripples {
            if now < r.started + r.delay {
                continue;
            }
            let elapsed = now.duration_since(r.started + r.delay).as_secs_f32();
            let p = (elapsed / 0.48).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - p).powi(3);
            let radius = (4.0 + ease * 26.0) * s;
            let alpha = (1.0 - p) * 0.92 * opacity;
            buf.draw_ring(tx, ty, radius, 2.0 * s, r.color, alpha);
        }

        // 3. Pointer silhouette with subtle press bounce
        let press_scale = self
            .press_start
            .map(|st| {
                let e = now.duration_since(st).as_secs_f32();
                if e < 0.08 {
                    1.0 - (e / 0.08) * 0.16
                } else if e < 0.18 {
                    0.84 + ((e - 0.08) / 0.10) * 0.16
                } else {
                    1.0
                }
            })
            .unwrap_or(1.0);
        buf.draw_pointer(tx, ty, s * press_scale, opacity);

        // 4. Rounded dark-glass action pill beside cursor
        let pill_x = tx + 16.0 * s;
        let pill_y = ty + 18.0 * s;
        let text_w = measure_text_width(&self.label, (11.5 * s).round() as i32);
        let pill_h = (24.0 * s).round();
        let pill_w = ((text_w as f32) + 30.0 * s).clamp(64.0 * s, (win_w as f32) - pill_x - 4.0);
        buf.draw_rounded_rect(
            pill_x,
            pill_y,
            pill_w,
            pill_h,
            pill_h * 0.5,
            [15, 23, 42],
            0.90 * opacity,
            Some(([129, 140, 248], 0.65 * opacity, 1.1 * s)),
        );

        let dot_color = if self
            .press_start
            .map(|st| now.duration_since(st) < Duration::from_millis(350))
            .unwrap_or(false)
        {
            if self.press_emerald {
                [52, 211, 153]
            } else {
                [245, 158, 11]
            }
        } else {
            [129, 140, 248]
        };
        buf.draw_filled_circle(
            pill_x + 11.0 * s,
            pill_y + pill_h * 0.5,
            3.2 * s,
            dot_color,
            opacity,
        );

        let wx = self.cur_x.round() as i32 - tip_ox;
        let wy = self.cur_y.round() as i32 - tip_oy;
        let text_rect = RECT {
            left: (pill_x + 20.0 * s).round() as i32,
            top: pill_y.round() as i32,
            right: (pill_x + pill_w - 6.0 * s).round() as i32,
            bottom: (pill_y + pill_h).round() as i32,
        };
        present_layered_surface(
            self.cursor_hwnd,
            wx,
            wy,
            &mut buf,
            Some((&self.label, text_rect, (11.5 * s).round() as i32, opacity)),
            &mut self.cursor_shown,
        );
    }

    fn render_background_badge(&mut self, now: Instant) {
        let s = self.scale;
        let opacity = self
            .badge_until
            .map(|u| {
                let rem = u.saturating_duration_since(now).as_secs_f32();
                if rem < 0.30 {
                    (rem / 0.30).clamp(0.0, 1.0)
                } else {
                    1.0
                }
            })
            .unwrap_or(1.0);

        let font_px = (12.5 * s).round() as i32;
        let text_w = measure_text_width(&self.bg_text, font_px);
        let badge_h = (34.0 * s).round() as i32;
        let badge_w = ((text_w as f32) + 54.0 * s).clamp(160.0 * s, 460.0 * s).round() as i32;
        let pad = (6.0 * s).round() as i32;
        let win_w = badge_w + pad * 2;
        let win_h = badge_h + pad * 2;

        let mut buf = PixelCanvas::new(win_w as usize, win_h as usize);
        buf.draw_rounded_rect(
            pad as f32,
            pad as f32,
            badge_w as f32,
            badge_h as f32,
            (badge_h as f32) * 0.5,
            [15, 23, 42],
            0.92 * opacity,
            Some(([129, 140, 248], 0.65 * opacity, 1.2 * s)),
        );
        buf.draw_filled_circle(
            pad as f32 + 16.0 * s,
            pad as f32 + (badge_h as f32) * 0.5,
            4.0 * s,
            [52, 211, 153],
            opacity,
        );
        buf.draw_pointer(
            pad as f32 + 27.0 * s,
            pad as f32 + 9.0 * s,
            0.55 * s,
            opacity,
        );

        let work = primary_work_area();
        let margin = (20.0 * s).round() as i32;
        let wx = work.right - win_w - margin;
        let wy = work.bottom - win_h - margin;
        let text_rect = RECT {
            left: pad + (44.0 * s).round() as i32,
            top: pad,
            right: pad + badge_w - (12.0 * s).round() as i32,
            bottom: pad + badge_h,
        };
        present_layered_surface(
            self.cursor_hwnd,
            wx,
            wy,
            &mut buf,
            Some((&self.bg_text, text_rect, font_px, opacity)),
            &mut self.cursor_shown,
        );
    }

    fn render_highlight(&mut self, rect: &RectDTO, alpha: f32) {
        let s = self.scale;
        let pad = (4.0 * s).round() as i32;
        let rw = rect.w.round().max(4.0) as i32;
        let rh = rect.h.round().max(4.0) as i32;
        let win_w = (rw + pad * 2).min(3840);
        let win_h = (rh + pad * 2).min(2160);
        if win_w <= 2 || win_h <= 2 {
            return;
        }
        let mut buf = PixelCanvas::new(win_w as usize, win_h as usize);
        buf.draw_rounded_rect(
            pad as f32,
            pad as f32,
            rw as f32,
            rh as f32,
            6.0 * s,
            [99, 102, 241],
            0.12 * alpha,
            Some(([99, 102, 241], 0.85 * alpha, 1.8 * s)),
        );
        let wx = rect.x.round() as i32 - pad;
        let wy = rect.y.round() as i32 - pad;
        present_layered_surface(
            self.highlight_hwnd,
            wx,
            wy,
            &mut buf,
            None,
            &mut self.highlight_shown,
        );
    }
}

fn primary_work_area() -> RECT {
    let mut rc = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rc as *mut RECT as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if ok && rc.right > rc.left && rc.bottom > rc.top {
        rc
    } else {
        unsafe {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN).max(1280),
                bottom: GetSystemMetrics(SM_CYSCREEN).max(720),
            }
        }
    }
}

fn measure_text_width(text: &str, font_px: i32) -> i32 {
    unsafe {
        let hdc_screen = GetDC(None);
        let hdc = CreateCompatibleDC(Some(hdc_screen));
        let font = create_ui_font(font_px);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT::default();
        let _ = DrawTextW(
            hdc,
            &mut wide,
            &mut rc,
            DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
        );
        let _ = SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteDC(hdc);
        let _ = ReleaseDC(None, hdc_screen);
        (rc.right - rc.left).max(20)
    }
}

fn create_ui_font(height_px: i32) -> windows::Win32::Graphics::Gdi::HFONT {
    unsafe {
        CreateFontW(
            -height_px.max(10),
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            CLEARTYPE_QUALITY,
            0,
            w!("Microsoft YaHei UI"),
        )
    }
}

fn present_layered_surface(
    hwnd: HWND,
    wx: i32,
    wy: i32,
    canvas: &mut PixelCanvas,
    text_overlay: Option<(&str, RECT, i32, f32)>,
    shown_flag: &mut bool,
) {
    let w = canvas.w as i32;
    let h = canvas.h as i32;
    if w <= 0 || h <= 0 {
        return;
    }

    unsafe {
        let hdc_screen = GetDC(None);
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(Some(hdc_mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        else {
            let _ = DeleteDC(hdc_mem);
            let _ = ReleaseDC(None, hdc_screen);
            return;
        };

        let old_bmp = SelectObject(hdc_mem, HGDIOBJ(hbmp.0));
        if !bits.is_null() {
            let byte_len = canvas.data.len();
            std::ptr::copy_nonoverlapping(canvas.data.as_ptr(), bits as *mut u8, byte_len);

            // Render crisp label text using GDI onto an auxiliary mask pass so alpha stays clean.
            if let Some((label, mut rc, font_px, text_opacity)) = text_overlay {
                if !label.is_empty() && text_opacity > 0.02 {
                    // Snapshot pre-text pixels inside text rect so we can compute per-pixel text coverage.
                    let x0 = rc.left.clamp(0, w);
                    let y0 = rc.top.clamp(0, h);
                    let x1 = rc.right.clamp(0, w);
                    let y1 = rc.bottom.clamp(0, h);
                    let slice = std::slice::from_raw_parts_mut(bits as *mut u8, byte_len);
                    let mut saved = Vec::new();
                    for y in y0..y1 {
                        for x in x0..x1 {
                            let idx = ((y * w + x) * 4) as usize;
                            saved.push([slice[idx], slice[idx + 1], slice[idx + 2], slice[idx + 3]]);
                            slice[idx] = 0;
                            slice[idx + 1] = 0;
                            slice[idx + 2] = 0;
                            slice[idx + 3] = 0;
                        }
                    }

                    let font = create_ui_font(font_px);
                    let old_font = SelectObject(hdc_mem, HGDIOBJ(font.0));
                    let _ = SetBkMode(hdc_mem, TRANSPARENT);
                    let _ = SetTextColor(hdc_mem, COLORREF(0x00FFFFFF));
                    let mut wide: Vec<u16> = label.encode_utf16().collect();
                    let _ = DrawTextW(
                        hdc_mem,
                        &mut wide,
                        &mut rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                    let _ = SelectObject(hdc_mem, old_font);
                    let _ = DeleteObject(HGDIOBJ(font.0));

                    // Composite white glyph coverage over saved premultiplied background pixels.
                    let mut si = 0usize;
                    for y in y0..y1 {
                        for x in x0..x1 {
                            let idx = ((y * w + x) * 4) as usize;
                            let cov = ((slice[idx] as u32 + slice[idx + 1] as u32 + slice[idx + 2] as u32)
                                as f32)
                                / (3.0 * 255.0);
                            let bg = saved[si];
                            si += 1;
                            let sa = (cov * text_opacity).clamp(0.0, 1.0);
                            let inv = 1.0 - sa;
                            let out_b = (250.0 * sa + (bg[0] as f32) * inv).clamp(0.0, 255.0) as u8;
                            let out_g = (250.0 * sa + (bg[1] as f32) * inv).clamp(0.0, 255.0) as u8;
                            let out_r = (250.0 * sa + (bg[2] as f32) * inv).clamp(0.0, 255.0) as u8;
                            let out_a = (255.0 * sa + (bg[3] as f32) * inv).clamp(0.0, 255.0) as u8;
                            slice[idx] = out_b;
                            slice[idx + 1] = out_g;
                            slice[idx + 2] = out_r;
                            slice[idx + 3] = out_a;
                        }
                    }
                }
            }
        }

        let dst_pt = POINT { x: wx, y: wy };
        let dst_sz = SIZE { cx: w, cy: h };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        let _ = UpdateLayeredWindow(
            hwnd,
            Some(hdc_screen),
            Some(&dst_pt),
            Some(&dst_sz),
            Some(hdc_mem),
            Some(&src_pt),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        if !*shown_flag {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            *shown_flag = true;
        }

        let _ = SelectObject(hdc_mem, old_bmp);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        let _ = DeleteDC(hdc_mem);
        let _ = ReleaseDC(None, hdc_screen);
    }
}

// ============================================================================
// Lightweight Anti-Aliased Premultiplied BGRA Software Renderer
// ============================================================================

struct PixelCanvas {
    w: usize,
    h: usize,
    data: Vec<u8>, // BGRA premultiplied
}

impl PixelCanvas {
    fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            data: vec![0u8; w * h * 4],
        }
    }

    #[inline]
    fn blend(&mut self, x: i32, y: i32, rgb: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || alpha <= 0.001 {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        let idx = (y as usize * self.w + x as usize) * 4;
        let inv = 1.0 - a;
        let sr = rgb[0] as f32 * a;
        let sg = rgb[1] as f32 * a;
        let sb = rgb[2] as f32 * a;
        let sa = 255.0 * a;

        self.data[idx] = (sb + self.data[idx] as f32 * inv).clamp(0.0, 255.0) as u8;
        self.data[idx + 1] = (sg + self.data[idx + 1] as f32 * inv).clamp(0.0, 255.0) as u8;
        self.data[idx + 2] = (sr + self.data[idx + 2] as f32 * inv).clamp(0.0, 255.0) as u8;
        self.data[idx + 3] = (sa + self.data[idx + 3] as f32 * inv).clamp(0.0, 255.0) as u8;
    }

    fn draw_radial_halo(&mut self, cx: f32, cy: f32, radius: f32, rgb: [u8; 3], max_alpha: f32) {
        let min_x = (cx - radius).floor() as i32;
        let max_x = (cx + radius).ceil() as i32;
        let min_y = (cy - radius).floor() as i32;
        let max_y = (cy + radius).ceil() as i32;
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let d = ((x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy)) / radius;
                if d < 1.0 {
                    let falloff = (1.0 - d).powi(2);
                    self.blend(x, y, rgb, falloff * max_alpha);
                }
            }
        }
    }

    fn draw_filled_circle(&mut self, cx: f32, cy: f32, r: f32, rgb: [u8; 3], alpha: f32) {
        let min_x = (cx - r - 1.0).floor() as i32;
        let max_x = (cx + r + 1.0).ceil() as i32;
        let min_y = (cy - r - 1.0).floor() as i32;
        let max_y = (cy + r + 1.0).ceil() as i32;
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let dist = (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy);
                let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, rgb, cov * alpha);
                }
            }
        }
    }

    fn draw_ring(&mut self, cx: f32, cy: f32, radius: f32, thickness: f32, rgb: [u8; 3], alpha: f32) {
        let half = thickness * 0.5;
        let outer = radius + half + 1.5;
        let min_x = (cx - outer).floor() as i32;
        let max_x = (cx + outer).ceil() as i32;
        let min_y = (cy - outer).floor() as i32;
        let max_y = (cy + outer).ceil() as i32;
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let dist = (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy);
                let ring_d = (dist - radius).abs();
                let cov = (half + 0.6 - ring_d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, rgb, cov * alpha);
                }
            }
        }
    }

    fn draw_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        fill_rgb: [u8; 3],
        fill_alpha: f32,
        border: Option<([u8; 3], f32, f32)>,
    ) {
        let r = radius.min(w * 0.5).min(h * 0.5);
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let bx = w * 0.5 - r;
        let by = h * 0.5 - r;

        let min_x = (x - 2.0).floor() as i32;
        let max_x = (x + w + 2.0).ceil() as i32;
        let min_y = (y - 2.0).floor() as i32;
        let max_y = (y + h + 2.0).ceil() as i32;

        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let qx = (px as f32 + 0.5 - cx).abs() - bx;
                let qy = (py as f32 + 0.5 - cy).abs() - by;
                let sdf = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;

                let fill_cov = (0.5 - sdf).clamp(0.0, 1.0);
                if fill_cov > 0.0 {
                    self.blend(px, py, fill_rgb, fill_cov * fill_alpha);
                }
                if let Some((b_rgb, b_alpha, b_width)) = border {
                    let b_cov = (b_width * 0.5 + 0.5 - (sdf + b_width * 0.5).abs()).clamp(0.0, 1.0);
                    if b_cov > 0.0 {
                        self.blend(px, py, b_rgb, b_cov * b_alpha);
                    }
                }
            }
        }
    }

    fn draw_pointer(&mut self, ox: f32, oy: f32, s: f32, opacity: f32) {
        let pts: [(f32, f32); 7] = [
            (ox + 0.0 * s, oy + 0.0 * s),
            (ox + 0.0 * s, oy + 19.5 * s),
            (ox + 4.8 * s, oy + 15.0 * s),
            (ox + 8.6 * s, oy + 22.0 * s),
            (ox + 11.4 * s, oy + 20.6 * s),
            (ox + 7.7 * s, oy + 13.6 * s),
            (ox + 14.0 * s, oy + 13.4 * s),
        ];

        let min_x = (ox - 3.0 * s).floor() as i32;
        let max_x = (ox + 18.0 * s).ceil() as i32;
        let min_y = (oy - 3.0 * s).floor() as i32;
        let max_y = (oy + 26.0 * s).ceil() as i32;
        let stroke_w = 1.6 * s;

        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                let d_shadow = polygon_signed_dist(fx, fy - 2.0 * s, &pts);
                if d_shadow < 2.2 * s {
                    let sh = ((2.2 * s - d_shadow) / (3.2 * s)).clamp(0.0, 1.0);
                    self.blend(px, py, [15, 23, 42], sh * 0.32 * opacity);
                }

                let d = polygon_signed_dist(fx, fy, &pts);
                let fill_cov = (0.5 - d).clamp(0.0, 1.0);
                if fill_cov > 0.0 {
                    self.blend(px, py, [79, 70, 229], fill_cov * opacity);
                }
                let border_cov = (stroke_w * 0.5 + 0.5 - d.abs()).clamp(0.0, 1.0);
                if border_cov > 0.0 {
                    self.blend(px, py, [255, 255, 255], border_cov * opacity);
                }
            }
        }
    }
}

fn polygon_signed_dist(px: f32, py: f32, pts: &[(f32, f32)]) -> f32 {
    let n = pts.len();
    let mut min_d2 = f32::INFINITY;
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (ax, ay) = pts[i];
        let (bx, by) = pts[j];
        let ex = bx - ax;
        let ey = by - ay;
        let wx = px - ax;
        let wy = py - ay;
        let denom = ex * ex + ey * ey;
        let t = if denom > 1e-6 {
            ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dx = wx - ex * t;
        let dy = wy - ey * t;
        min_d2 = min_d2.min(dx * dx + dy * dy);

        let cond = (ay > py) != (by > py)
            && px < (bx - ax) * (py - ay) / (by - ay + 1e-9) + ax;
        if cond {
            inside = !inside;
        }
        j = i;
    }
    let d = min_d2.sqrt();
    if inside { -d } else { d }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_loopback_endpoint_accepts_only_loopback() {
        assert_eq!(
            parse_loopback_endpoint("127.0.0.1:45678"),
            Some(SocketAddr::from(([127, 0, 0, 1], 45678)))
        );
        assert_eq!(
            parse_loopback_endpoint("localhost:1234"),
            Some(SocketAddr::from(([127, 0, 0, 1], 1234)))
        );
        assert_eq!(parse_loopback_endpoint("192.168.1.10:1234"), None);
        assert_eq!(parse_loopback_endpoint("127.0.0.1:0"), None);
        assert_eq!(parse_loopback_endpoint("bad"), None);
    }

    #[test]
    fn overlay_event_round_trips_json() {
        let ev = OverlayEvent {
            action: "click".to_string(),
            x: Some(420.0),
            y: Some(260.0),
            rect: Some(RectDTO::new(400.0, 240.0, 40.0, 40.0)),
            app: Some("Notepad".to_string()),
            label: Some("点击".to_string()),
            background: false,
        };
        let encoded = serde_json::to_string(&ev).expect("serialize");
        let decoded: OverlayEvent = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, ev);
    }

    #[test]
    fn pixel_canvas_renders_pointer_and_pill_with_nonzero_alpha() {
        let mut canvas = PixelCanvas::new(120, 80);
        canvas.draw_pointer(20.0, 20.0, 1.0, 1.0);
        canvas.draw_rounded_rect(36.0, 38.0, 60.0, 22.0, 11.0, [15, 23, 42], 0.9, None);
        let non_zero_alpha = canvas.data.chunks_exact(4).filter(|px| px[3] > 0).count();
        assert!(non_zero_alpha > 200);
    }
}
