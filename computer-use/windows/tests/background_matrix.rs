#![cfg(windows)]

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, UdpSocket};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{self, Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::json;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    COLOR_APPWORKSPACE, COLOR_WINDOW, ClientToScreen, GetSysColorBrush, MONITOR_DEFAULTTONULL,
    MonitorFromWindow, ScreenToClient,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, GetCurrentThreadId};
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem,
    GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_CONTROL, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const TARGET_CLASS: PCWSTR = w!("WinCtlMatrixTarget");
const PANE_CLASS: PCWSTR = w!("WinCtlMatrixPane");
const DOUBLE_CLASS: PCWSTR = w!("WinCtlMatrixDoubleClickCanvas");
const COVER_CLASS: PCWSTR = w!("WinCtlMatrixCover");
const FIRST_CORNER: i32 = 101;
const BUTTON_ID: i32 = 105;
const DOUBLE_CANVAS_ID: i32 = 109;
const FIRST_PANE: i32 = 120;
const DRAIN: u32 = WM_APP + 1;
const QUADRANTS: [&str; 4] = ["TL", "TR", "BL", "BR"];
const MODES: [&str; 2] = ["auto", "background"];
const SAMPLE_INTERVAL: Duration = Duration::from_millis(15);
const CLI_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug)]
struct Pointer {
    message: u32,
    point: POINT,
}

#[derive(Clone, Copy, Debug)]
struct Wheel {
    dx: i32,
    dy: i32,
    screen: POINT,
}

#[derive(Default)]
struct Delivery {
    clicks: [usize; 5],
    canvas: Vec<Pointer>,
    double_canvas: Vec<Pointer>,
    chars: Vec<u16>,
    keys: Vec<u16>,
    // The fifth bucket catches wheel events misrouted to the top-level canvas.
    wheels: [Vec<Wheel>; 5],
}

struct Recorder {
    delivery: Mutex<Delivery>,
    drained: mpsc::Sender<()>,
}

fn unpack_point(lparam: LPARAM) -> POINT {
    POINT {
        x: lparam.0 as i16 as i32,
        y: (lparam.0 >> 16) as i16 as i32,
    }
}

unsafe extern "system" fn record_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let recorder = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Recorder;
    if let Some(recorder) = unsafe { recorder.as_ref() } {
        if message == DRAIN {
            let _ = recorder.drained.send(());
            return LRESULT(0);
        }
        let mut delivery = recorder.delivery.lock().unwrap();
        let id = unsafe { GetDlgCtrlID(hwnd) };
        match message {
            WM_COMMAND if (wparam.0 >> 16) == BN_CLICKED as usize => {
                let id = wparam.0 as u16 as i32;
                if (FIRST_CORNER..=BUTTON_ID).contains(&id) {
                    delivery.clicks[(id - FIRST_CORNER) as usize] += 1;
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_LBUTTONDBLCLK
            | WM_RBUTTONDBLCLK => {
                let events = if id == DOUBLE_CANVAS_ID {
                    &mut delivery.double_canvas
                } else {
                    &mut delivery.canvas
                };
                events.push(Pointer {
                    message,
                    point: unpack_point(lparam),
                });
                return LRESULT(0);
            }
            WM_CHAR => {
                delivery.chars.push(wparam.0 as u16);
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                delivery.keys.push(wparam.0 as u16);
                return LRESULT(0);
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let bucket = if (FIRST_PANE..FIRST_PANE + 4).contains(&id) {
                    (id - FIRST_PANE) as usize
                } else {
                    4
                };
                let delta = (wparam.0 >> 16) as i16 as i32;
                let (dx, dy) = if message == WM_MOUSEWHEEL {
                    (0, delta)
                } else {
                    (delta, 0)
                };
                delivery.wheels[bucket].push(Wheel {
                    dx,
                    dy,
                    screen: unpack_point(lparam),
                });
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn register_class(
    class: PCWSTR,
    style: WNDCLASS_STYLES,
    proc: WNDPROC,
    instance: HINSTANCE,
    color: windows::Win32::Graphics::Gdi::SYS_COLOR_INDEX,
) {
    let class = WNDCLASSW {
        style,
        lpfnWndProc: proc,
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.expect("load arrow cursor"),
        hbrBackground: unsafe { GetSysColorBrush(color) },
        lpszClassName: class,
        ..Default::default()
    };
    assert_ne!(
        unsafe { RegisterClassW(&class) },
        0,
        "register matrix class"
    );
}

fn module() -> HINSTANCE {
    unsafe { GetModuleHandleW(None) }
        .expect("get test module")
        .into()
}

fn use_physical_pixels() {
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

fn pump_messages() {
    let mut message = MSG::default();
    loop {
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            0 => break,
            -1 => panic!("GetMessageW: {}", windows::core::Error::from_win32()),
            _ => unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
    }
}

struct OwnedWindow(HWND);

impl Drop for OwnedWindow {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

fn create_cover(instance: HINSTANCE, title: PCWSTR) -> OwnedWindow {
    OwnedWindow(
        unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                COVER_CLASS,
                title,
                WS_POPUP | WS_BORDER,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .expect("create opaque cover"),
    )
}

#[test]
#[ignore = "requires a Windows desktop session"]
fn helper_window_process() {
    let Ok(role) = std::env::var("WIN_CTL_MATRIX_HELPER") else {
        return;
    };
    use_physical_pixels();
    let instance = module();
    register_class(
        COVER_CLASS,
        WNDCLASS_STYLES::default(),
        Some(record_message),
        instance,
        COLOR_APPWORKSPACE,
    );
    let window = match role.as_str() {
        "anchor" => {
            let anchor = OwnedWindow(
                unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        COVER_CLASS,
                        w!("win-ctl matrix anchor"),
                        WS_OVERLAPPEDWINDOW,
                        720,
                        120,
                        320,
                        260,
                        None,
                        None,
                        Some(instance),
                        None,
                    )
                }
                .expect("create foreground anchor"),
            );
            unsafe {
                let _ = ShowWindow(anchor.0, SW_SHOW);
                let _ = SetForegroundWindow(anchor.0);
            }
            anchor
        }
        "cover" => create_cover(instance, w!("win-ctl matrix external cover")),
        _ => panic!("unknown matrix helper {role:?}"),
    };
    let thread_id = unsafe { GetCurrentThreadId() };
    let stdin = thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
        let _ = unsafe { PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    });
    // With --nocapture the harness can emit a test heading on the same line.
    println!("\nREADY {} {}", window.0.0 as usize, process::id());
    io::stdout().flush().expect("publish helper window");
    pump_messages();
    drop(stdin);
}

struct Fixture {
    target: HWND,
    sibling: HWND,
    corners: [HWND; 4],
    button: HWND,
    checkbox: HWND,
    edit: HWND,
    list: HWND,
    double_canvas: HWND,
    panes: [HWND; 4],
    recorder: Arc<Recorder>,
    drained: mpsc::Receiver<()>,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Fixture {
    fn start() -> Self {
        use_physical_pixels();
        let (ready, handles) = mpsc::sync_channel(0);
        let (drain_signal, drained) = mpsc::channel();
        let recorder = Arc::new(Recorder {
            delivery: Mutex::new(Delivery::default()),
            drained: drain_signal,
        });
        let ui_recorder = Arc::clone(&recorder);
        let thread = thread::spawn(move || unsafe {
            let instance = module();
            for (class, style, color) in [
                (TARGET_CLASS, WNDCLASS_STYLES::default(), COLOR_WINDOW),
                (PANE_CLASS, WNDCLASS_STYLES::default(), COLOR_APPWORKSPACE),
                (DOUBLE_CLASS, CS_DBLCLKS, COLOR_APPWORKSPACE),
            ] {
                register_class(class, style, Some(record_message), instance, color);
            }
            register_class(
                COVER_CLASS,
                WNDCLASS_STYLES::default(),
                Some(record_message),
                instance,
                COLOR_APPWORKSPACE,
            );
            let mut outer = RECT {
                right: 580,
                bottom: 392,
                ..Default::default()
            };
            AdjustWindowRectExForDpi(
                &mut outer,
                WS_OVERLAPPEDWINDOW,
                false,
                WINDOW_EX_STYLE::default(),
                GetDpiForSystem(),
            )
            .expect("size target for a physical 580×392 client area");
            let target = OwnedWindow(
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    TARGET_CLASS,
                    w!("win-ctl matrix target"),
                    WS_OVERLAPPEDWINDOW,
                    140,
                    120,
                    outer.right - outer.left,
                    outer.bottom - outer.top,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .expect("create matrix target"),
            );
            SetWindowLongPtrW(target.0, GWLP_USERDATA, Arc::as_ptr(&ui_recorder) as isize);
            let child = |class, title, style, id, [x, y, width, height]: [i32; 4]| {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    class,
                    title,
                    WS_CHILD | WS_VISIBLE | style,
                    x,
                    y,
                    width,
                    height,
                    Some(target.0),
                    Some(HMENU(id as usize as *mut _)),
                    Some(instance),
                    None,
                )
                .expect("create matrix control")
            };
            let corners = [
                (w!("Corner TL"), [20, 20, 91, 25]),
                (w!("Corner TR"), [442, 16, 104, 31]),
                (w!("Corner BL"), [29, 339, 98, 33]),
                (w!("Corner BR"), [455, 352, 111, 24]),
            ];
            let corners: [HWND; 4] = std::array::from_fn(|index| {
                let (title, rect) = corners[index];
                child(
                    w!("BUTTON"),
                    title,
                    WINDOW_STYLE::default(),
                    FIRST_CORNER + index as i32,
                    rect,
                )
            });
            let button = child(
                w!("BUTTON"),
                w!("Run Action"),
                WINDOW_STYLE::default(),
                BUTTON_ID,
                [147, 24, 118, 30],
            );
            let checkbox = child(
                w!("BUTTON"),
                w!("Enable Option"),
                WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                106,
                [277, 24, 144, 26],
            );
            let edit = child(
                w!("EDIT"),
                w!(""),
                WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                107,
                [25, 69, 242, 30],
            );
            let list = child(
                w!("LISTBOX"),
                w!(""),
                WS_BORDER | WS_VSCROLL | WINDOW_STYLE(LBS_NOTIFY as u32),
                108,
                [25, 122, 176, 180],
            );
            let double_canvas = child(
                DOUBLE_CLASS,
                w!(""),
                WS_BORDER,
                DOUBLE_CANVAS_ID,
                [381, 73, 140, 33],
            );
            let panes: [HWND; 4] = std::array::from_fn(|index| {
                child(
                    PANE_CLASS,
                    w!(""),
                    WS_BORDER,
                    FIRST_PANE + index as i32,
                    [
                        248 + (index % 2) as i32 * 151,
                        130 + (index / 2) as i32 * 89,
                        145,
                        84,
                    ],
                )
            });
            for hwnd in panes.into_iter().chain([double_canvas]) {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, Arc::as_ptr(&ui_recorder) as isize);
            }
            for index in 1..=40 {
                let text: Vec<u16> = format!("Item {index:02}\0").encode_utf16().collect();
                let result = SendMessageW(
                    list,
                    LB_ADDSTRING,
                    None,
                    Some(LPARAM(text.as_ptr() as isize)),
                );
                assert_eq!(result.0, index - 1, "populate native LISTBOX");
            }
            let sibling = create_cover(instance, w!("win-ctl matrix sibling cover"));
            let _ = ShowWindow(target.0, SW_SHOWNOACTIVATE);
            let windows = [
                target.0,
                sibling.0,
                button,
                checkbox,
                edit,
                list,
                double_canvas,
            ];
            if ready
                .send((
                    GetCurrentThreadId(),
                    windows.map(raw),
                    corners.map(raw),
                    panes.map(raw),
                ))
                .is_ok()
            {
                pump_messages();
            }
        });
        let (thread_id, windows, corners, panes) = handles.recv().expect("receive fixture windows");
        let [target, sibling, button, checkbox, edit, list, double_canvas] = windows.map(hwnd);
        Self {
            target,
            sibling,
            corners: corners.map(hwnd),
            button,
            checkbox,
            edit,
            list,
            double_canvas,
            panes: panes.map(hwnd),
            recorder,
            drained,
            thread_id,
            thread: Some(thread),
        }
    }

    fn delivery(&self) -> Result<Delivery, String> {
        // A posted barrier sits behind the action's posted input in the fixture's queue.
        unsafe { PostMessageW(Some(self.target), DRAIN, WPARAM(0), LPARAM(0)) }
            .map_err(|error| error.to_string())?;
        self.drained
            .recv_timeout(Duration::from_secs(2))
            .map_err(|error| error.to_string())?;
        Ok(std::mem::take(&mut *self.recorder.delivery.lock().unwrap()))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn hwnd(raw: usize) -> HWND {
    HWND(raw as *mut _)
}

fn raw(hwnd: HWND) -> usize {
    hwnd.0 as usize
}

fn pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

fn visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd) }.as_bool()
}

fn iconic(hwnd: HWND) -> bool {
    unsafe { IsIconic(hwnd) }.as_bool()
}

fn on_monitor(hwnd: HWND) -> bool {
    !unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) }.is_invalid()
}

fn foreground() -> HWND {
    unsafe { GetForegroundWindow() }
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.expect("read native window rectangle");
    rect
}

fn center(rect: RECT) -> POINT {
    POINT {
        x: (rect.left + rect.right) / 2,
        y: (rect.top + rect.bottom) / 2,
    }
}

fn client_point(hwnd: HWND, mut point: POINT) -> POINT {
    assert!(
        unsafe { ScreenToClient(hwnd, &mut point) }.as_bool(),
        "convert to client pixels"
    );
    point
}

fn screen_point(hwnd: HWND, mut point: POINT) -> POINT {
    assert!(
        unsafe { ClientToScreen(hwnd, &mut point) }.as_bool(),
        "convert to screen pixels"
    );
    point
}

fn logical_coords(target: HWND, screen: POINT) -> [String; 2] {
    let mut frame = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            target,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .expect("read DWM extended frame for logical coordinates");
    let dpi = unsafe { GetDpiForWindow(target) };
    assert!(dpi > 0 && frame.right > frame.left && frame.bottom > frame.top);
    let scale = f64::from(dpi) / 96.0;
    [screen.x - frame.left, screen.y - frame.top]
        .map(|offset| (f64::from(offset) / scale).to_string())
}

fn global_order() -> windows::core::Result<Vec<usize>> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
        unsafe { &mut *(data.0 as *mut Vec<usize>) }.push(raw(hwnd));
        true.into()
    }
    let mut windows = Vec::new();
    unsafe {
        EnumWindows(
            Some(collect),
            LPARAM((&mut windows as *mut Vec<usize>) as isize),
        )
    }?;
    Ok(windows)
}

#[derive(Clone, Copy, Debug)]
struct Order {
    cover: Option<usize>,
    target: Option<usize>,
    anchor: Option<usize>,
}

impl Order {
    fn capture(target: HWND, cover: Option<HWND>, anchor: HWND) -> windows::core::Result<Self> {
        let windows = global_order()?;
        let index = |handle| windows.iter().position(|&id| id == raw(handle));
        Ok(Self {
            cover: cover.and_then(index),
            target: index(target),
            anchor: index(anchor),
        })
    }

    fn cover_ahead(self) -> bool {
        self.cover
            .zip(self.target)
            .is_some_and(|(cover, target)| cover < target)
    }

    fn anchor_ahead(self) -> bool {
        self.anchor
            .zip(self.target)
            .is_some_and(|(anchor, target)| anchor < target)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Counts {
    samples: usize,
    target_foreground_hits: usize,
    anchor_lost_focus_hits: usize,
    foreground_changes: usize,
    z_order_violations: usize,
    z_order_errors: usize,
    overlay_foreground_hits: usize,
}

#[derive(Default)]
struct MonitorState {
    armed_cover: Option<usize>,
    overlay_pid: Option<u32>,
    counts: Counts,
    last_sample: Option<Instant>,
    max_gap_ms: f64,
    last_foreground: Option<usize>,
    cursor_available: bool,
    last_cursor: Option<POINT>,
    cursor_moves: usize,
    cursor_error: Option<String>,
}

struct Monitor {
    state: Arc<Mutex<MonitorState>>,
    stop: mpsc::Sender<()>,
    thread: Option<JoinHandle<()>>,
    target: HWND,
    anchor: HWND,
}

impl Monitor {
    fn start(target: HWND, anchor: HWND, anchor_started_foreground: bool) -> Self {
        let (stop, signal) = mpsc::channel();
        let state = Arc::new(Mutex::new(MonitorState::default()));
        let sampled = Arc::clone(&state);
        let (target_id, anchor_id) = (raw(target), raw(anchor));
        let (ready, started) = mpsc::sync_channel(0);
        let thread = thread::spawn(move || {
            let sample = |initial| {
                let mut state = sampled.lock().unwrap();
                let now = Instant::now();
                if let Some(previous) = state.last_sample.replace(now) {
                    state.max_gap_ms = state
                        .max_gap_ms
                        .max((now - previous).as_secs_f64() * 1000.0);
                }
                state.counts.samples += 1;
                let front = foreground();
                let front_id = raw(front);
                state.counts.target_foreground_hits += usize::from(front_id == target_id);
                state.counts.anchor_lost_focus_hits +=
                    usize::from(anchor_started_foreground && front_id != anchor_id);
                let previous = state.last_foreground.replace(front_id);
                state.counts.foreground_changes +=
                    usize::from(previous.is_some_and(|id| id != front_id));
                state.counts.overlay_foreground_hits +=
                    usize::from(state.overlay_pid.is_some_and(|id| pid(front) == id));
                if let Some(cover) = state.armed_cover {
                    match Order::capture(hwnd(target_id), Some(hwnd(cover)), hwnd(anchor_id)) {
                        Ok(order) if order.cover_ahead() => {}
                        Ok(_) => state.counts.z_order_violations += 1,
                        Err(_) => state.counts.z_order_errors += 1,
                    }
                }
                let mut cursor = POINT::default();
                let cursor_position = unsafe { GetCursorPos(&mut cursor) };
                if initial {
                    state.cursor_available = cursor_position.is_ok();
                }
                match cursor_position {
                    Ok(()) => {
                        let previous = state.last_cursor.replace(cursor);
                        state.cursor_moves +=
                            usize::from(previous.is_some_and(|point| point != cursor));
                    }
                    Err(error) => {
                        state.cursor_error.get_or_insert_with(|| error.to_string());
                    }
                }
            };
            sample(true);
            let _ = ready.send(());
            while let Err(mpsc::RecvTimeoutError::Timeout) = signal.recv_timeout(SAMPLE_INTERVAL) {
                sample(false);
            }
            sample(false);
        });
        let monitor = Self {
            state,
            stop,
            thread: Some(thread),
            target,
            anchor,
        };
        started.recv().expect("start 15 ms desktop monitor");
        monitor
    }

    fn arm(&self, cover: Option<HWND>) {
        self.state.lock().unwrap().armed_cover = cover.map(raw);
    }

    fn counts(&self) -> Counts {
        self.state.lock().unwrap().counts
    }

    fn observe(&self) -> Desktop {
        let cover = self.state.lock().unwrap().armed_cover.map(hwnd);
        Desktop {
            foreground: foreground(),
            order: Order::capture(self.target, cover, self.anchor)
                .map_err(|error| error.to_string()),
            counts: self.counts(),
        }
    }

    fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = self.stop.send(());
            let _ = thread.join();
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Desktop {
    foreground: HWND,
    order: Result<Order, String>,
    counts: Counts,
}

struct ChildProcess {
    child: Child,
    output_reader: Option<JoinHandle<()>>,
}

impl ChildProcess {
    fn spawn(command: &mut Command) -> io::Result<Self> {
        Ok(Self {
            child: command.spawn()?,
            output_reader: None,
        })
    }

    fn ready(&mut self) -> Result<String, String> {
        let stdout = self.child.stdout.take().ok_or("missing READY pipe")?;
        let (ready, line) = mpsc::sync_channel(1);
        self.output_reader = Some(thread::spawn(move || {
            let mut sent = false;
            for result in BufReader::new(stdout).lines() {
                let Ok(output) = result else { break };
                if !sent && let Some(payload) = output.strip_prefix("READY ") {
                    let _ = ready.send(payload.to_owned());
                    sent = true;
                }
            }
        }));
        line.recv_timeout(Duration::from_secs(5))
            .map_err(|error| format!("READY: {error}"))
    }

    fn wait(&mut self, timeout: Duration) -> io::Result<Option<ExitStatus>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(Some(status));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        let stdin = self.child.stdin.take();
        let graceful = stdin.is_some();
        drop(stdin);
        let grace = if graceful {
            Duration::from_millis(250)
        } else {
            Duration::ZERO
        };
        if !matches!(self.wait(grace), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(reader) = self.output_reader.take() {
            let _ = reader.join();
        }
    }
}

struct Helper {
    window: HWND,
    process: ChildProcess,
}

impl Helper {
    fn start(role: &str) -> Result<Self, String> {
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let mut process = ChildProcess::spawn(
            Command::new(executable)
                .args([
                    "--exact",
                    "helper_window_process",
                    "--ignored",
                    "--nocapture",
                ])
                .env("WIN_CTL_MATRIX_HELPER", role)
                .creation_flags(CREATE_NO_WINDOW.0)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        )
        .map_err(|error| error.to_string())?;
        let ready = process.ready()?;
        let (handle, child_pid) = ready
            .split_once(' ')
            .ok_or_else(|| format!("invalid READY {ready:?}"))?;
        let handle = handle.parse::<usize>().map_err(|error| error.to_string())?;
        let child_pid = child_pid
            .parse::<u32>()
            .map_err(|error| error.to_string())?;
        if handle == 0 || child_pid != process.child.id() || child_pid != pid(hwnd(handle)) {
            return Err(format!("invalid {role} HWND/PID {ready}"));
        }
        Ok(Self {
            window: hwnd(handle),
            process,
        })
    }
}

struct Cli {
    temp: PathBuf,
    wid: String,
}

struct CliOutput {
    status: Result<Option<ExitStatus>, String>,
    stdout: String,
    stderr: String,
}

impl CliOutput {
    fn matches(&self, prefix: &str, success: bool) -> bool {
        matches!(&self.status, Ok(Some(status)) if status.success() == success)
            && self.stdout.starts_with(prefix)
    }

    fn detail(&self) -> String {
        let exit = match &self.status {
            Ok(Some(status)) => status.to_string(),
            Ok(None) => format!("timed out after {CLI_TIMEOUT:?}"),
            Err(error) => error.clone(),
        };
        format!(
            "exit={exit} stdout={:?} stderr={:?}",
            self.stdout.trim(),
            self.stderr.trim()
        )
    }
}

impl Cli {
    fn new(target: HWND) -> Self {
        let wid = raw(target).to_string();
        let temp = std::env::temp_dir().join(format!("win-ctl-matrix-{}-{wid}", process::id()));
        fs::create_dir(&temp).expect("create isolated matrix directory");
        Self { temp, wid }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_win-ctl"));
        command
            .creation_flags(CREATE_NO_WINDOW.0)
            .env("TEMP", &self.temp)
            .env("TMP", &self.temp)
            .env_remove("TUKA_COMPUTER_OVERLAY_ADDR");
        command
    }

    fn target(&self, monitor: &Monitor, verb: &str, args: &[&str]) -> (CliOutput, Desktop) {
        let stdout = self.temp.join("stdout.txt");
        let stderr = self.temp.join("stderr.txt");
        let status = (|| {
            let mut child = ChildProcess::spawn(
                self.command()
                    .args([verb, "--window", &self.wid])
                    .args(args)
                    .stdout(File::create(&stdout)?)
                    .stderr(File::create(&stderr)?),
            )?;
            let status = child.wait(CLI_TIMEOUT);
            // Observe before reading logs, draining the fixture, or resetting cover order.
            Ok::<_, io::Error>((status, monitor.observe()))
        })();
        let (status, desktop) = match status {
            Ok((status, desktop)) => (status.map_err(|error| error.to_string()), desktop),
            Err(error) => (Err(error.to_string()), monitor.observe()),
        };
        let read = |path| {
            fs::read(path)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_else(|error| format!("cannot read CLI output: {error}"))
        };
        (
            CliOutput {
                status,
                stdout: read(stdout),
                stderr: read(stderr),
            },
            desktop,
        )
    }
}

impl Drop for Cli {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.temp) {
            eprintln!("matrix temp cleanup {}: {error}", self.temp.display());
        }
    }
}

const SCENARIOS: [&str; 8] = [
    "Desktop, anchor and continuous monitor",
    "Asymmetric corner clicks",
    "Native controls and canvas clicks",
    "Four wheel panes and native list scrolling",
    "Occluded text, edit and keys",
    "Visibility guards and show",
    "UDP overlay non-interruption",
    "Same-process sibling cover",
];

struct Check {
    scenario: usize,
    name: String,
    pass: bool,
    detail: String,
}

#[derive(Default)]
struct Results(Vec<Check>);

impl Results {
    fn check(
        &mut self,
        scenario: usize,
        name: impl Into<String>,
        pass: bool,
        detail: impl Into<String>,
    ) {
        let name = name.into();
        let detail = detail.into();
        let label = if pass { "PASS" } else { "FAIL" };
        println!("{label} W{scenario} {name} | {detail}");
        self.0.push(Check {
            scenario,
            name,
            pass,
            detail,
        });
    }

    fn finish(self) {
        println!("\nScenario  Result  Pass  Fail  Coverage");
        for (index, name) in SCENARIOS.iter().enumerate() {
            let checks = self.0.iter().filter(|check| check.scenario == index + 1);
            let passed = checks.clone().filter(|check| check.pass).count();
            let failed = checks.filter(|check| !check.pass).count();
            let status = if passed > 0 && failed == 0 {
                "PASS"
            } else {
                "FAIL"
            };
            println!(
                "W{:<8} {:<6} {:>4}  {:>4}  {name}",
                index + 1,
                status,
                passed,
                failed
            );
        }
        let failures: Vec<_> = self.0.iter().filter(|check| !check.pass).collect();
        assert!(
            failures.is_empty()
                && SCENARIOS
                    .iter()
                    .enumerate()
                    .all(|(i, _)| self.0.iter().any(|check| check.scenario == i + 1)),
            "{} failed matrix checks:\n{}",
            failures.len(),
            failures
                .iter()
                .map(|check| format!("W{} {} | {}", check.scenario, check.name, check.detail))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
}

fn control_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
    let mut result = 0;
    // A stuck provider or native control should produce a matrix failure and allow teardown.
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            message,
            wparam,
            lparam,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            1000,
            Some(&mut result),
        )
    };
    (sent.0 != 0).then_some(result as isize)
}

fn control_value(hwnd: HWND, message: u32) -> Option<isize> {
    control_message(hwnd, message, WPARAM(0), LPARAM(0))
}

fn edit_text(edit: HWND) -> Option<String> {
    let mut text = [0u16; 128];
    let length = control_message(
        edit,
        WM_GETTEXT,
        WPARAM(text.len()),
        LPARAM(text.as_mut_ptr() as isize),
    )?;
    String::from_utf16(text.get(..usize::try_from(length).ok()?)?).ok()
}

fn near(a: POINT, b: POINT) -> bool {
    a.x.abs_diff(b.x) <= 2 && a.y.abs_diff(b.y) <= 2
}

struct Matrix<'a> {
    fixture: &'a Fixture,
    anchor: HWND,
    external_cover: HWND,
    cover: HWND,
    cover_rect: RECT,
    monitor: Monitor,
    cli: Cli,
    results: Results,
    sibling_uia_transient_violations: usize,
}

impl Matrix<'_> {
    fn reestablish_cover(&self) -> Result<Order, String> {
        self.monitor.arm(None);
        let target = self.fixture.target;
        let cover = self.cover;
        let rect = if visible(target) && !iconic(target) && on_monitor(target) {
            window_rect(target)
        } else {
            self.cover_rect
        };
        // Insert immediately above the target in the normal band without touching focus.
        let previous = unsafe { GetWindow(target, GW_HWNDPREV) }.ok();
        let insert_after = previous
            .filter(|&above| {
                (unsafe { GetWindowLongW(above, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0) == 0
            })
            .unwrap_or(HWND_TOP);
        let flags = if insert_after == cover {
            SWP_NOZORDER
        } else {
            SET_WINDOW_POS_FLAGS(0)
        };
        let placed = unsafe {
            SetWindowPos(
                cover,
                Some(insert_after),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                flags | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER,
            )
        };
        self.monitor.arm(Some(cover));
        placed.map_err(|error| error.to_string())?;
        let order =
            Order::capture(target, Some(cover), self.anchor).map_err(|error| error.to_string())?;
        if !visible(cover) || window_rect(cover) != rect || !order.cover_ahead() {
            return Err(format!(
                "cover does not occlude the target pre-action: {order:?}, intended rect={rect:?}"
            ));
        }
        Ok(order)
    }

    fn action(
        &mut self,
        scenario: usize,
        name: &str,
        verb: &str,
        args: &[&str],
        expected: &str,
    ) -> Option<Delivery> {
        let pre_cover = self.reestablish_cover();
        let before = self.monitor.observe();
        let (output, after) = self.cli.target(&self.monitor, verb, args);
        self.results.check(
            scenario,
            format!("{name} CLI"),
            output.matches(expected, !expected.starts_with("error")),
            output.detail(),
        );
        let sampled_delta = after.counts.z_order_violations - before.counts.z_order_violations;
        let same_thread_uia_click =
            self.cover == self.fixture.sibling && verb == "click" && expected == "ok click [ax]";
        if same_thread_uia_click {
            self.sibling_uia_transient_violations += sampled_delta;
            if sampled_delta > 0 {
                println!(
                    "INFO W{scenario} {name} transient same-thread BM_CLICK raise observed | sampled violations +{sampled_delta} (restored post-action)"
                );
            }
        }
        let sampled_ok = if same_thread_uia_click {
            // Win32 BM_CLICK inside the same UI thread briefly calls SetFocus before the 4 ms
            // watchdog restores Z-order; keep a tight bound so an unguarded raise still fails.
            sampled_delta <= 3
        } else {
            sampled_delta == 0
        };
        self.results.check(
            scenario,
            format!("{name} cover order"),
            pre_cover.is_ok()
                && after.order.as_ref().is_ok_and(|order| order.cover_ahead())
                && sampled_ok
                && after.counts.z_order_errors == before.counts.z_order_errors,
            format!(
                "before={pre_cover:?} after={:?} sampled violations +{sampled_delta} errors +{}",
                after.order,
                after.counts.z_order_errors - before.counts.z_order_errors
            ),
        );
        self.check_focus(scenario, name, &before, &after);
        match self.fixture.delivery() {
            Ok(delivery) => Some(delivery),
            Err(error) => {
                self.results.check(
                    scenario,
                    format!("{name} drain fixture messages"),
                    false,
                    error,
                );
                None
            }
        }
    }

    fn check_focus(&mut self, scenario: usize, name: &str, before: &Desktop, after: &Desktop) {
        let steals = after.counts.target_foreground_hits - before.counts.target_foreground_hits;
        let changes = after.counts.foreground_changes - before.counts.foreground_changes;
        let anchor_losses =
            after.counts.anchor_lost_focus_hits - before.counts.anchor_lost_focus_hits;
        self.results.check(
            scenario, format!("{name} foreground"),
            after.foreground != self.fixture.target && before.foreground == after.foreground
                && steals == 0 && changes == 0 && anchor_losses == 0,
            format!("before={:?} after={:?} target samples +{steals}, foreground changes +{changes}, anchor losses +{anchor_losses}",
                before.foreground, after.foreground),
        );
    }

    fn snapshot(&mut self, scenario: usize) -> String {
        let (output, _) = self.cli.target(&self.monitor, "snapshot", &["--bounds"]);
        let ok = output.matches(&format!("# wid={} ", self.cli.wid), true);
        let detail = if ok {
            output.stdout.lines().next().unwrap_or_default().to_owned()
        } else {
            output.detail()
        };
        self.results
            .check(scenario, "UIA snapshot for live references", ok, detail);
        output.stdout
    }

    fn reference(&mut self, scenario: usize, snapshot: &str, node: &str) -> Option<String> {
        let reference = snapshot.lines().find_map(|line| {
            let (reference, description) = line.trim_start().split_once(' ')?;
            (reference.starts_with("@e") && description.starts_with(node))
                .then(|| reference.to_owned())
        });
        self.results.check(
            scenario,
            format!("UIA reference {node}"),
            reference.is_some(),
            format!("{reference:?}"),
        );
        reference
    }

    fn click_counts(
        &mut self,
        scenario: usize,
        name: &str,
        delivery: Option<Delivery>,
        index: usize,
    ) {
        let mut expected = [0; 5];
        expected[index] = 1;
        let observed = delivery.map(|state| state.clicks);
        self.results.check(
            scenario,
            format!("{name} button notifications"),
            observed == Some(expected),
            format!("expected={expected:?} actual={observed:?}"),
        );
    }

    fn pointer_delivery(
        &mut self,
        scenario: usize,
        name: &str,
        delivery: Option<Delivery>,
        canvas: HWND,
        point: POINT,
        sequence: &[u32],
    ) {
        let local = client_point(canvas, point);
        let double = canvas == self.fixture.double_canvas;
        let actual = delivery.as_ref().map(|delivery| {
            if double {
                (&delivery.double_canvas, &delivery.canvas)
            } else {
                (&delivery.canvas, &delivery.double_canvas)
            }
        });
        let pass = actual.is_some_and(|(events, other)| {
            other.is_empty()
                && events
                    .iter()
                    .map(|event| event.message)
                    .eq(sequence.iter().copied())
                && events.iter().all(|event| near(event.point, local))
        });
        self.results.check(
            scenario,
            format!("{name} exact pointer messages and client coordinates"),
            pass,
            format!(
                "expected messages={sequence:?} near {local:?}, actual (intended, other)={actual:?}"
            ),
        );
    }

    fn w2_corners(&mut self) {
        for mode in MODES {
            for (index, corner) in QUADRANTS.iter().enumerate() {
                let control = self.fixture.corners[index];
                let [x, y] = logical_coords(self.fixture.target, center(window_rect(control)));
                let name = format!("corner {corner} {mode}");
                let delivery =
                    self.action(2, &name, "click", &[&x, &y, "--mode", mode], "ok click [");
                self.click_counts(2, &name, delivery, index);
            }
        }
    }

    fn w3_controls(&mut self) {
        let snapshot = self.snapshot(3);
        if let Some(button) = self.reference(3, &snapshot, "button \"Run Action\"") {
            for (mode, tier) in [("auto", "ax"), ("background", "pid_event")] {
                let name = format!("button {button} {mode}");
                let delivery = self.action(
                    3,
                    &name,
                    "click",
                    &[&button, "--mode", mode],
                    &format!("ok click [{tier}]"),
                );
                self.click_counts(3, &name, delivery, 4);
            }
        }
        if let Some(checkbox) = self.reference(3, &snapshot, "checkbox \"Enable Option\"") {
            let before = control_value(self.fixture.checkbox, BM_GETCHECK);
            self.action(
                3,
                "checkbox auto toggle",
                "click",
                &[&checkbox, "--mode", "auto"],
                "ok click [ax]",
            );
            let after = control_value(self.fixture.checkbox, BM_GETCHECK);
            self.results.check(
                3,
                "checkbox unchecked → checked",
                before == Some(BST_UNCHECKED.0 as isize) && after == Some(BST_CHECKED.0 as isize),
                format!("before={before:?} after={after:?}"),
            );
        }
        for (mode, row) in [("auto", 3), ("background", 7)] {
            if let Some(item) = self.reference(3, &snapshot, &format!("listitem \"Item {row:02}\""))
            {
                let name = format!("LISTBOX row {row} {mode}");
                self.action(3, &name, "click", &[&item, "--mode", mode], "ok click [");
                let selected = control_value(self.fixture.list, LB_GETCURSEL);
                self.results.check(
                    3,
                    format!("{name} selection"),
                    selected == Some(row - 1),
                    format!("expected index={} actual={selected:?}", row - 1),
                );
            }
        }
        let target = self.fixture.target;
        let root_point = screen_point(target, POINT { x: 310, y: 86 });
        let double_point = center(window_rect(self.fixture.double_canvas));
        let left = [WM_LBUTTONDOWN, WM_LBUTTONUP];
        let right = [WM_RBUTTONDOWN, WM_RBUTTONUP];
        let double_plain = [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDOWN, WM_LBUTTONUP];
        let double_native = [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, WM_LBUTTONUP];
        for mode in MODES {
            for (name, canvas, point, flag, sequence) in [
                ("canvas left", target, root_point, None, left.as_slice()),
                (
                    "canvas right",
                    target,
                    root_point,
                    Some("--right"),
                    right.as_slice(),
                ),
                (
                    "canvas double without CS_DBLCLKS",
                    target,
                    root_point,
                    Some("--double"),
                    double_plain.as_slice(),
                ),
                (
                    "canvas double with CS_DBLCLKS",
                    self.fixture.double_canvas,
                    double_point,
                    Some("--double"),
                    double_native.as_slice(),
                ),
            ] {
                let name = format!("{name} {mode}");
                let [x, y] = logical_coords(target, point);
                let mut args = vec![x.as_str(), y.as_str(), "--mode", mode];
                args.extend(flag);
                let delivery = self.action(3, &name, "click", &args, "ok click [pid_event]");
                self.pointer_delivery(3, &name, delivery, canvas, point, sequence);
            }
        }
    }

    fn wheel_delivery(
        &mut self,
        scenario: usize,
        name: &str,
        delivery: Option<Delivery>,
        pane: usize,
        point: POINT,
        expected: (i32, i32),
    ) {
        let actual = delivery.as_ref().map(|state| &state.wheels);
        let counts = actual.map(|buckets| std::array::from_fn::<_, 5, _>(|i| buckets[i].len()));
        let sum = actual.map(|buckets| {
            buckets[pane]
                .iter()
                .fold((0, 0), |(x, y), event| (x + event.dx, y + event.dy))
        });
        let pass = actual.is_some_and(|buckets| {
            (0..buckets.len()).all(|i| i == pane || buckets[i].is_empty())
                && !buckets[pane].is_empty()
                && sum == Some(expected)
                && buckets[pane].iter().all(|event| {
                    near(event.screen, point)
                        && event.dx.signum() == expected.0.signum()
                        && event.dy.signum() == expected.1.signum()
                })
        });
        let detail = format!(
            "counts TL/TR/BL/BR/root={counts:?}, delta expected={expected:?} actual={sum:?}, screen={point:?}"
        );
        let detail = if pass {
            detail
        } else {
            format!("{detail}, events={actual:?}")
        };
        self.results.check(
            scenario,
            format!("{name} wheel routing, delta and screen coordinates"),
            pass,
            detail,
        );
    }

    fn w4_scrolling(&mut self) {
        for mode in MODES {
            for (pane, quadrant) in QUADRANTS.iter().enumerate() {
                let point = screen_point(
                    self.fixture.panes[pane],
                    POINT {
                        x: 29 + 11 * pane as i32,
                        y: 18 + 7 * pane as i32,
                    },
                );
                let [x, y] = logical_coords(self.fixture.target, point);
                for (direction, dx, dy) in [
                    ("up", 0, 1),
                    ("down", 0, -1),
                    ("left", -1, 0),
                    ("right", 1, 0),
                ] {
                    for amount in [1, 5, 120, 240] {
                        let name = format!("{quadrant} {direction} {amount} {mode}");
                        let delivery = self.action(
                            4,
                            &name,
                            "scroll",
                            &[
                                &x,
                                &y,
                                "--direction",
                                direction,
                                "--amount",
                                &amount.to_string(),
                                "--mode",
                                mode,
                            ],
                            "ok scroll [pid_event]",
                        );
                        self.wheel_delivery(
                            4,
                            &name,
                            delivery,
                            pane,
                            point,
                            (dx * amount, dy * amount),
                        );
                    }
                }
            }
            let list = self.fixture.list;
            let point = center(window_rect(list));
            let [x, y] = logical_coords(self.fixture.target, point);
            // Each mode starts from the same native scroll position.
            let reset = control_value(list, LB_SETTOPINDEX);
            let before = control_value(list, LB_GETTOPINDEX);
            self.action(
                4,
                &format!("native LISTBOX down {mode}"),
                "scroll",
                &[
                    &x,
                    &y,
                    "--direction",
                    "down",
                    "--amount",
                    "240",
                    "--mode",
                    mode,
                ],
                "ok scroll [pid_event]",
            );
            let down = control_value(list, LB_GETTOPINDEX);
            self.results.check(
                4,
                format!("native LISTBOX advances {mode}"),
                reset == Some(0) && before == Some(0) && down.is_some_and(|index| index > 0),
                format!("reset={reset:?} before={before:?} down={down:?}"),
            );
            self.action(
                4,
                &format!("native LISTBOX up {mode}"),
                "scroll",
                &[
                    &x,
                    &y,
                    "--direction",
                    "up",
                    "--amount",
                    "240",
                    "--mode",
                    mode,
                ],
                "ok scroll [pid_event]",
            );
            let up = control_value(list, LB_GETTOPINDEX);
            self.results.check(
                4,
                format!("native LISTBOX returns to top {mode}"),
                down.is_some_and(|index| index > 0) && up == Some(0),
                format!("down={down:?} up={up:?}"),
            );
        }
    }

    fn w5_text_and_keys(&mut self) {
        let target = self.fixture.target;
        let point = screen_point(target, POINT { x: 310, y: 86 });
        let [x, y] = logical_coords(target, point);
        let delivery = self.action(
            5,
            "target canvas in background",
            "click",
            &[&x, &y, "--mode", "background"],
            "ok click [pid_event]",
        );
        self.pointer_delivery(
            5,
            "target canvas in background",
            delivery,
            target,
            point,
            &[WM_LBUTTONDOWN, WM_LBUTTONUP],
        );

        let text = "abc世界";
        let delivery = self.action(
            5,
            "type Unicode on canvas",
            "type",
            &[text, "--mode", "background"],
            "ok type [pid_event]",
        );
        let chars = delivery.map(|state| state.chars);
        let expected: Vec<_> = text.encode_utf16().collect();
        self.results.check(
            5,
            "canvas UTF-16 delivery",
            chars.as_ref() == Some(&expected),
            format!("expected={expected:?} actual={chars:?}"),
        );
        for (combo, mode, expected) in [
            ("enter", "auto", vec![VK_RETURN.0]),
            ("backspace", "auto", vec![VK_BACK.0]),
            ("ctrl+b", "background", vec![VK_CONTROL.0, u16::from(b'B')]),
        ] {
            let name = format!("canvas key {combo} {mode}");
            let keys = self
                .action(
                    5,
                    &name,
                    "key",
                    &[combo, "--mode", mode],
                    "ok key [pid_event]",
                )
                .map(|state| state.keys);
            self.results.check(
                5,
                format!("{name} WM_KEYDOWN"),
                keys.as_ref() == Some(&expected),
                format!("expected={expected:?} actual={keys:?}"),
            );
        }

        let edit = self.fixture.edit;
        let snapshot = self.snapshot(5);
        if let Some(reference) = self.reference(5, &snapshot, "textfield") {
            self.action(
                5,
                "fill native EDIT",
                "fill",
                &[&reference, "Hello WinCtl", "--mode", "auto"],
                "ok fill [",
            );
            let actual = edit_text(edit);
            self.results.check(
                5,
                "EDIT fill readback",
                actual.as_deref() == Some("Hello WinCtl"),
                format!("actual={actual:?}"),
            );
        }
        let cleared = control_message(
            edit,
            WM_SETTEXT,
            WPARAM(0),
            LPARAM(w!("").as_ptr() as isize),
        );
        self.results.check(
            5,
            "empty EDIT before typing",
            cleared == Some(1) && edit_text(edit).as_deref() == Some(""),
            format!("WM_SETTEXT={cleared:?}"),
        );
        let [x, y] = logical_coords(target, center(window_rect(edit)));
        self.action(
            5,
            "target EDIT in background",
            "click",
            &[&x, &y, "--mode", "background"],
            "ok click [",
        );
        self.action(
            5,
            "type Unicode on EDIT",
            "type",
            &[text, "--mode", "background"],
            "ok type [pid_event]",
        );
        let actual = edit_text(edit);
        self.results.check(
            5,
            "EDIT Unicode readback",
            actual.as_deref() == Some(text),
            format!("expected={text:?} actual={actual:?}"),
        );
    }

    fn w6_show(&mut self) {
        let target = self.fixture.target;
        let [x, y] = logical_coords(target, center(window_rect(self.fixture.button)));
        for state in ["hidden", "offscreen", "minimized"] {
            self.monitor.arm(None);
            let change = unsafe {
                match state {
                    "hidden" => {
                        let _ = ShowWindow(target, SW_HIDE);
                        Ok(())
                    }
                    "offscreen" => SetWindowPos(
                        target,
                        None,
                        30000,
                        30000,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                    ),
                    "minimized" => {
                        let _ = ShowWindow(target, SW_SHOWMINNOACTIVE);
                        Ok(())
                    }
                    _ => unreachable!(),
                }
            };
            let (shown, minimized, intersects) =
                (visible(target), iconic(target), on_monitor(target));
            let valid = match state {
                "hidden" => !shown && !minimized,
                "offscreen" => shown && !minimized && !intersects,
                "minimized" => shown && minimized,
                _ => unreachable!(),
            };
            self.results.check(6, format!("{state} fixture state"), change.is_ok() && valid && visible(self.anchor),
                format!("transition={change:?} target visible={shown} iconic={minimized} on-monitor={intersects} anchor visible={}", visible(self.anchor)));
            let rejected = self.action(
                6,
                &format!("{state} click rejection"),
                "click",
                &[&x, &y, "--mode", "background"],
                &format!("error [window_{state}]"),
            );
            let delivered =
                rejected.map(|state| (state.clicks, state.canvas.len(), state.double_canvas.len()));
            self.results.check(
                6,
                format!("{state} rejected click has no delivery"),
                delivered == Some(([0; 5], 0, 0)),
                format!("button counts and canvas events={delivered:?}"),
            );

            // Recovery deliberately changes visibility and location. Its ordering contract is
            // against the foreground anchor, independently of the now-stale occlusion geometry.
            self.monitor.arm(None);
            let before = self.monitor.observe();
            let (output, after) = self.cli.target(&self.monitor, "show", &[]);
            self.results.check(
                6,
                format!("show {state} CLI"),
                output.matches("ok show ", true),
                output.detail(),
            );
            let (shown, minimized, intersects) =
                (visible(target), iconic(target), on_monitor(target));
            self.results.check(
                6,
                format!("show {state} recovers visibility"),
                shown && !minimized && intersects,
                format!("visible={shown} iconic={minimized} on-monitor={intersects}"),
            );
            self.check_focus(6, &format!("show {state}"), &before, &after);
            if before.foreground == self.anchor {
                self.results.check(
                    6,
                    format!("show {state} retains anchor Z-order"),
                    after.foreground == self.anchor
                        && after.order.as_ref().is_ok_and(|order| order.anchor_ahead()),
                    format!("before={:?} after={:?}", before.order, after.order),
                );
            } else {
                println!(
                    "INFO W6 show {state} anchor Z-order condition inactive | foreground={:?}, anchor={:?}",
                    before.foreground, self.anchor
                );
            }
        }
    }

    fn w7_overlay(&mut self) {
        let pre_cover = self.reestablish_cover();
        let before = self.monitor.observe();
        let result = self.probe_overlay();
        thread::sleep(SAMPLE_INTERVAL * 2);
        let after = self.monitor.observe();
        self.monitor.state.lock().unwrap().overlay_pid = None;
        if let Err(error) = result {
            self.results.check(7, "overlay probe", false, error);
        }
        self.check_focus(7, "overlay startup, events and shutdown", &before, &after);
        let overlay_hits =
            after.counts.overlay_foreground_hits - before.counts.overlay_foreground_hits;
        self.results.check(
            7,
            "overlay never foreground",
            overlay_hits == 0,
            format!("foreground samples from overlay PID={overlay_hits}"),
        );
        self.results.check(
            7,
            "overlay preserves target occlusion",
            pre_cover.is_ok()
                && after.order.as_ref().is_ok_and(|order| order.cover_ahead())
                && before.counts.z_order_violations == after.counts.z_order_violations
                && before.counts.z_order_errors == after.counts.z_order_errors,
            format!("before={pre_cover:?} after={:?}", after.order),
        );
    }

    fn probe_overlay(&mut self) -> Result<(), String> {
        let mut overlay = ChildProcess::spawn(
            self.cli
                .command()
                .args(["overlay", "--idle-timeout", "10"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        )
        .map_err(|error| error.to_string())?;
        let overlay_pid = overlay.child.id();
        self.monitor.state.lock().unwrap().overlay_pid = Some(overlay_pid);
        let ready = overlay.ready()?;
        let address: SocketAddr = ready
            .parse()
            .map_err(|error| format!("invalid overlay READY {ready:?}: {error}"))?;
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err(format!("invalid overlay endpoint {address}"));
        }
        let socket = UdpSocket::bind("127.0.0.1:0").map_err(|error| error.to_string())?;
        socket.connect(address).map_err(|error| error.to_string())?;
        let overlay_windows = || {
            global_order().map(|order| {
                let mut total = 0;
                let mut shown = 0;
                for window in order
                    .into_iter()
                    .map(hwnd)
                    .filter(|&window| pid(window) == overlay_pid)
                {
                    let mut class = [0; 64];
                    let len = unsafe { GetClassNameW(window, &mut class) } as usize;
                    if !class[..len]
                        .iter()
                        .copied()
                        .eq("TukaVirtualCursorOverlayClass".encode_utf16())
                    {
                        continue;
                    }
                    total += 1;
                    shown += usize::from(visible(window));
                }
                (total, shown)
            })
        };
        let wait_for_visibility = |expected| {
            let deadline = Instant::now() + Duration::from_millis(600);
            loop {
                let windows = overlay_windows().map_err(|error| error.to_string())?;
                if windows == (2, expected) {
                    break Ok(windows);
                }
                if Instant::now() >= deadline {
                    break Err(format!(
                        "total/visible={windows:?}, expected (2, {expected})"
                    ));
                }
                thread::sleep(Duration::from_millis(10));
            }
        };
        let startup = wait_for_visibility(0);
        self.results.check(
            7,
            "overlay announces endpoint and creates two windows",
            startup.is_ok(),
            format!("READY {address} pid={overlay_pid} total/visible={startup:?}"),
        );
        let point = center(window_rect(self.fixture.target));
        for (action, background) in [
            ("click", true),
            ("click", false),
            ("scroll", true),
            ("status", true),
        ] {
            let name = format!("UDP {action} background={background}");
            // Hide between events so a visible surface proves this datagram was handled.
            let reset = socket.send(br#"{"action":"hide"}"#);
            let hidden = wait_for_visibility(0);
            let before = self.monitor.observe();
            let mut event = json!({
                "action": action, "background": background, "x": point.x, "y": point.y,
                "app": "Fixture", "label": name,
            });
            if !background {
                event["rect"] = json!({"x": point.x - 20, "y": point.y - 12, "w": 40, "h": 24});
            }
            let payload = event.to_string();
            let sent = socket.send(payload.as_bytes());
            let rendered = wait_for_visibility(if background { 1 } else { 2 });
            thread::sleep(SAMPLE_INTERVAL * 4);
            let after = self.monitor.observe();
            self.results.check(
                7,
                format!("{name} rendered"),
                reset.is_ok()
                    && hidden.is_ok()
                    && sent.as_ref().is_ok_and(|&size| size == payload.len())
                    && rendered.is_ok(),
                format!("reset={reset:?} hidden={hidden:?} sent={sent:?} rendered={rendered:?}"),
            );
            self.check_focus(7, &name, &before, &after);
        }
        let sent = socket.send(br#"{"action":"quit"}"#);
        let exit = overlay.wait(Duration::from_secs(2));
        self.results.check(
            7,
            "overlay exits on UDP quit",
            sent.is_ok() && matches!(&exit, Ok(Some(status)) if status.success()),
            format!("send={sent:?} exit={exit:?}"),
        );
        Ok(())
    }

    fn w8_sibling_cover(&mut self) {
        self.monitor.arm(None);
        unsafe {
            let _ = ShowWindow(self.external_cover, SW_HIDE);
        }
        self.cover = self.fixture.sibling;
        let target = self.fixture.target;
        let (target_thread, sibling_thread) = unsafe {
            (
                GetWindowThreadProcessId(target, None),
                GetWindowThreadProcessId(self.cover, None),
            )
        };
        self.results.check(
            8,
            "independent sibling shares the target process and UI thread",
            self.cover != target
                && pid(self.cover) == process::id()
                && pid(target) == process::id()
                && target_thread != 0
                && target_thread == sibling_thread
                && unsafe { GetWindow(self.cover, GW_OWNER) }.is_err()
                && !visible(self.external_cover),
            format!(
                "target thread={target_thread} sibling thread={sibling_thread} sibling PID={}",
                pid(self.cover)
            ),
        );
        let snapshot = self.snapshot(8);
        if let Some(button) = self.reference(8, &snapshot, "button \"Run Action\"") {
            for (mode, tier) in [("auto", "ax"), ("background", "pid_event")] {
                let name = format!("sibling cover button {button} {mode}");
                let delivery = self.action(
                    8,
                    &name,
                    "click",
                    &[&button, "--mode", mode],
                    &format!("ok click [{tier}]"),
                );
                self.click_counts(8, &name, delivery, 4);
            }
        }
        let [x, y] = logical_coords(target, center(window_rect(self.fixture.button)));
        let name = "sibling cover coordinate button background";
        let delivery = self.action(
            8,
            name,
            "click",
            &[&x, &y, "--mode", "background"],
            "ok click [",
        );
        self.click_counts(8, name, delivery, 4);
        let pane = 3;
        let point = screen_point(self.fixture.panes[pane], POINT { x: 64, y: 39 });
        let [x, y] = logical_coords(target, point);
        let name = "sibling cover BR scroll left background";
        let delivery = self.action(
            8,
            name,
            "scroll",
            &[
                &x,
                &y,
                "--direction",
                "left",
                "--amount",
                "120",
                "--mode",
                "background",
            ],
            "ok scroll [pid_event]",
        );
        self.wheel_delivery(8, name, delivery, pane, point, (-120, 0));
        self.monitor.arm(None);
        unsafe {
            let _ = ShowWindow(self.cover, SW_HIDE);
        }
        self.cover = self.external_cover;
    }
}

#[test]
#[ignore = "requires a Windows desktop session"]
fn windows_background_non_interruption_matrix() {
    let fixture = Fixture::start();
    let cover = Helper::start("cover").expect("start cross-process cover");
    let anchor = Helper::start("anchor").expect("start cross-process anchor");
    let target = fixture.target;
    let initial_foreground = foreground();
    let anchor_started_foreground = initial_foreground == anchor.window;
    let mut matrix = Matrix {
        fixture: &fixture,
        anchor: anchor.window,
        external_cover: cover.window,
        cover: cover.window,
        cover_rect: window_rect(target),
        monitor: Monitor::start(target, anchor.window, anchor_started_foreground),
        cli: Cli::new(target),
        results: Results::default(),
        sibling_uia_transient_violations: 0,
    };
    let [anchor_pid, cover_pid] = [anchor.process.child.id(), cover.process.child.id()];
    matrix.results.check(1, "distinct native processes and visible foreground anchor",
        anchor_pid != cover_pid && anchor_pid != process::id() && cover_pid != process::id()
            && visible(anchor.window) && visible(target) && !iconic(target) && on_monitor(target)
            && initial_foreground != target,
        format!("target PID={} anchor PID={anchor_pid} cover PID={cover_pid} initial foreground={initial_foreground:?} anchor held foreground={anchor_started_foreground}", process::id()));
    let order = matrix.reestablish_cover();
    let observed = fixture
        .corners
        .map(|corner| unsafe { WindowFromPoint(center(window_rect(corner))) });
    matrix.results.check(
        1,
        "external cover spans all corner controls and is above the target",
        order.is_ok() && observed == [cover.window; 4],
        format!(
            "order={order:?} WindowFromPoint={observed:?} cover={:?}",
            cover.window
        ),
    );

    // Begin keyboard tests before any native button/list action can leave a child focused.
    matrix.w5_text_and_keys();
    matrix.w2_corners();
    matrix.w3_controls();
    matrix.w4_scrolling();
    matrix.w7_overlay();
    matrix.w8_sibling_cover();
    matrix.w6_show();

    matrix.monitor.stop();
    {
        let monitor = matrix.monitor.state.lock().unwrap();
        let counts = monitor.counts;
        matrix.results.check(
            1,
            "continuous 15 ms monitor sampled desktop",
            counts.samples > 1,
            format!(
                "samples={} max_gap_ms={:.3}",
                counts.samples, monitor.max_gap_ms
            ),
        );
        matrix.results.check(1, "continuous foreground invariants",
            counts.target_foreground_hits == 0 && counts.anchor_lost_focus_hits == 0 && counts.foreground_changes == 0,
            format!("target_foreground_hits={} anchor_lost_focus_hits={} foreground_changes={} anchor held foreground={anchor_started_foreground}",
                counts.target_foreground_hits, counts.anchor_lost_focus_hits, counts.foreground_changes));
        let cross_process_violations = counts
            .z_order_violations
            .saturating_sub(matrix.sibling_uia_transient_violations);
        matrix.results.check(
            1,
            "continuous armed cross-process cover order",
            cross_process_violations == 0 && counts.z_order_errors == 0,
            format!(
                "cross_process_violations={cross_process_violations} sibling_uia_transient_violations={} enum_errors={}",
                matrix.sibling_uia_transient_violations, counts.z_order_errors
            ),
        );
        if monitor.cursor_available {
            matrix.results.check(
                1,
                "physical cursor stayed still",
                monitor.cursor_moves == 0 && monitor.cursor_error.is_none(),
                format!(
                    "cursor_moves={} cursor_error={:?}",
                    monitor.cursor_moves, monitor.cursor_error
                ),
            );
        } else {
            println!(
                "INFO W1 physical cursor monitoring unavailable in this desktop session | initial GetCursorPos failed: {:?}",
                monitor.cursor_error
            );
        }
    }
    matrix.results.finish();
}
