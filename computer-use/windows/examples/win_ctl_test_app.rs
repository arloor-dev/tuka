use std::cell::{Cell, OnceCell, RefCell};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetDoubleClickTime, SetFocus};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAIN: PCWSTR = w!("TukaTestDesktopMain");
const SURFACE: PCWSTR = w!("TukaTestDesktopSurface");
const CALLBACK: PCWSTR = w!("TukaTestDesktopCallback");
const TRAY_MESSAGE: u32 = WM_APP + 10;
const CONTROL_MESSAGE: u32 = WM_APP + 11;
const TRAY_ID: u32 = 1;
const BANNER: i32 = 110;
const CHECKBOX: i32 = 106;
const EDIT: i32 = 107;
const LIST: i32 = 108;
const CANVAS: i32 = 109;
const PANES: i32 = 120;

struct Control {
    id: i32,
    key: &'static str,
    label: PCWSTR,
    class: PCWSTR,
    style: u32,
    bounds: [i32; 4],
}

const CONTROLS: [Control; 14] = [
    Control {
        id: BANNER,
        key: "banner",
        label: w!(""),
        class: SURFACE,
        style: 0,
        bounds: [0, 0, 720, 56],
    },
    Control {
        id: 101,
        key: "corner_tl",
        label: w!("Corner TL"),
        class: w!("BUTTON"),
        style: WS_TABSTOP.0,
        bounds: [16, 68, 110, 32],
    },
    Control {
        id: 102,
        key: "corner_tr",
        label: w!("Corner TR"),
        class: w!("BUTTON"),
        style: WS_TABSTOP.0,
        bounds: [594, 68, 110, 32],
    },
    Control {
        id: 103,
        key: "corner_bl",
        label: w!("Corner BL"),
        class: w!("BUTTON"),
        style: WS_TABSTOP.0,
        bounds: [16, 452, 110, 32],
    },
    Control {
        id: 104,
        key: "corner_br",
        label: w!("Corner BR"),
        class: w!("BUTTON"),
        style: WS_TABSTOP.0,
        bounds: [594, 452, 110, 32],
    },
    Control {
        id: 105,
        key: "run_action",
        label: w!("Run Action"),
        class: w!("BUTTON"),
        style: WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
        bounds: [146, 68, 130, 32],
    },
    Control {
        id: CHECKBOX,
        key: "checkbox",
        label: w!("Enable Option"),
        class: w!("BUTTON"),
        style: WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        bounds: [294, 68, 144, 32],
    },
    Control {
        id: EDIT,
        key: "edit",
        label: w!(""),
        class: w!("EDIT"),
        style: WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        bounds: [16, 114, 688, 30],
    },
    Control {
        id: LIST,
        key: "list",
        label: w!(""),
        class: w!("LISTBOX"),
        style: WS_TABSTOP.0 | WS_VSCROLL.0 | LBS_NOINTEGRALHEIGHT as u32,
        bounds: [16, 158, 160, 280],
    },
    Control {
        id: CANVAS,
        key: "canvas",
        label: w!("Canvas"),
        class: SURFACE,
        style: WS_TABSTOP.0,
        bounds: [192, 158, 512, 88],
    },
    Control {
        id: PANES,
        key: "TL",
        label: w!("TL"),
        class: SURFACE,
        style: 0,
        bounds: [192, 258, 250, 84],
    },
    Control {
        id: PANES + 1,
        key: "TR",
        label: w!("TR"),
        class: SURFACE,
        style: 0,
        bounds: [454, 258, 250, 84],
    },
    Control {
        id: PANES + 2,
        key: "BL",
        label: w!("BL"),
        class: SURFACE,
        style: 0,
        bounds: [192, 354, 250, 84],
    },
    Control {
        id: PANES + 3,
        key: "BR",
        label: w!("BR"),
        class: SURFACE,
        style: 0,
        bounds: [454, 354, 250, 84],
    },
];
const QUADRANTS: [&str; 4] = ["TL", "TR", "BL", "BR"];

struct Options {
    role: String,
    mode: String,
    title: String,
    geometry: [i32; 4],
    port: u16,
}

impl Options {
    fn parse() -> Result<Self> {
        let mut role = "target".to_string();
        let mut mode = "normal".to_string();
        let mut title = None;
        let mut geometry = [None; 4];
        let mut port = 0;
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            let value = args
                .next()
                .ok_or_else(|| format!("missing value for {arg}"))?;
            match arg.as_str() {
                "--role" => role = value,
                "--mode" => mode = value,
                "--title" => title = Some(value),
                "--x" => geometry[0] = Some(value.parse()?),
                "--y" => geometry[1] = Some(value.parse()?),
                "--width" => geometry[2] = Some(value.parse()?),
                "--height" => geometry[3] = Some(value.parse()?),
                "--control-port" => port = value.parse()?,
                _ => return Err(format!("unknown option {arg}").into()),
            }
        }
        let (default_title, size) = match (role.as_str(), mode.as_str()) {
            ("target", "normal") => ("Tuka WinCtl Test App", [760, 550]),
            ("target", "tray-only") => ("Tuka WinCtl TrayOnly", [760, 550]),
            ("cover", "normal") => ("Tuka WinCtl Occluding Cover", [760, 550]),
            ("anchor", "normal") => ("Tuka WinCtl Foreground Anchor", [410, 220]),
            _ => {
                return Err(
                    "expected target, anchor or cover and normal or target tray-only".into(),
                );
            }
        };
        let work = work_area()?;
        let scale = unsafe { GetDpiForSystem() }.max(96) as i32;
        let defaults = [
            work.left + 24,
            work.top + 24,
            size[0] * scale / 96,
            size[1] * scale / 96,
        ];
        let geometry = std::array::from_fn(|i| geometry[i].unwrap_or(defaults[i]));
        if geometry[2] <= 0 || geometry[3] <= 0 {
            return Err("width and height must be positive".into());
        }
        Ok(Self {
            role,
            mode,
            title: title.unwrap_or_else(|| default_title.into()),
            geometry,
            port,
        })
    }
}

#[derive(Default)]
struct Delivery {
    buttons: [u64; 5],
    clicks: u64,
    double_clicks: u64,
    right_clicks: u64,
    last_down: Option<(std::time::Instant, i32, i32)>,
    chars: Vec<u16>,
    keys: Vec<u64>,
    wheels: [[i64; 2]; 4],
    other_wheels: [i64; 2],
    other_wheel_events: u64,
}

struct Request {
    value: Value,
    reply: mpsc::SyncSender<Value>,
}

struct App {
    options: Options,
    instance: HINSTANCE,
    main: Cell<HWND>,
    callback: Cell<HWND>,
    taskbar_created: u32,
    tray_added: Cell<bool>,
    tray_revealed: Cell<bool>,
    banner: RefCell<String>,
    delivery: RefCell<Delivery>,
    requests: mpsc::Receiver<Request>,
}

thread_local! {
    static APP: OnceCell<App> = const { OnceCell::new() };
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn as_hwnd(raw: u64) -> HWND {
    HWND(raw as usize as *mut _)
}

fn hwnd_id(hwnd: HWND) -> u64 {
    hwnd.0 as usize as u64
}

fn work_area() -> Result<RECT> {
    let mut rect = RECT::default();
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut rect as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )?;
    }
    Ok(rect)
}

fn register(instance: HINSTANCE, class: PCWSTR) -> Result<()> {
    let window_class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }?,
        lpszClassName: class,
        ..Default::default()
    };
    if unsafe { RegisterClassW(&window_class) } == 0 {
        return Err(windows::core::Error::from_win32().into());
    }
    Ok(())
}

impl App {
    fn create_main(&self) -> Result<HWND> {
        let [x, y, width, height] = self.options.geometry;
        let (ex, style) = if self.options.role == "cover" {
            (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, WS_POPUP | WS_BORDER)
        } else {
            (WINDOW_EX_STYLE(0), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN)
        };
        let title = wide(&self.options.title);
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                MAIN,
                PCWSTR(title.as_ptr()),
                style,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(self.instance),
                None,
            )?
        };
        self.main.set(hwnd);
        if self.options.role == "target" {
            if let Err(error) = self.create_controls(hwnd) {
                let _ = unsafe { DestroyWindow(hwnd) };
                self.main.set(HWND::default());
                return Err(error);
            }
        }
        Ok(hwnd)
    }

    fn create_controls(&self, main: HWND) -> Result<()> {
        let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
        for control in CONTROLS {
            let ex = if matches!(control.id, EDIT | LIST) {
                WS_EX_CLIENTEDGE
            } else {
                WINDOW_EX_STYLE(0)
            };
            let child = unsafe {
                CreateWindowExW(
                    ex,
                    control.class,
                    control.label,
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(control.style),
                    0,
                    0,
                    0,
                    0,
                    Some(main),
                    Some(HMENU(control.id as usize as *mut _)),
                    Some(self.instance),
                    None,
                )?
            };
            unsafe {
                SendMessageW(
                    child,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                )
            };
            if control.id == LIST {
                for i in 1..=40 {
                    let item = wide(&format!("Scrollable item {i:02}"));
                    unsafe {
                        SendMessageW(
                            child,
                            LB_ADDSTRING,
                            None,
                            Some(LPARAM(item.as_ptr() as isize)),
                        )
                    };
                }
            }
        }
        self.layout(main);
        Ok(())
    }

    fn child(&self, id: i32) -> HWND {
        unsafe { GetDlgItem(Some(self.main.get()), id) }.unwrap_or_default()
    }

    fn layout(&self, main: HWND) {
        let mut rect = RECT::default();
        if unsafe { GetClientRect(main, &mut rect) }.is_err() || rect.right == 0 || rect.bottom == 0
        {
            return;
        }
        for control in CONTROLS {
            let child = self.child(control.id);
            if !child.is_invalid() {
                let [x, y, w, h] = control.bounds;
                let _ = unsafe {
                    MoveWindow(
                        child,
                        x * rect.right / 720,
                        y * rect.bottom / 500,
                        w * rect.right / 720,
                        h * rect.bottom / 500,
                        true,
                    )
                };
            }
        }
    }

    fn tray_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.callback.get(),
            uID: TRAY_ID,
            ..Default::default()
        }
    }

    fn add_tray(&self) {
        let mut icon = self.tray_data();
        icon.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        icon.uCallbackMessage = TRAY_MESSAGE;
        icon.hIcon = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default();
        for (out, unit) in icon.szTip[..127]
            .iter_mut()
            .zip(self.options.title.encode_utf16())
        {
            *out = unit;
        }
        self.tray_added
            .set(unsafe { Shell_NotifyIconW(NIM_ADD, &icon) }.as_bool());
    }

    fn remove_tray(&self) {
        if self.options.role == "target" && !self.callback.get().is_invalid() {
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &self.tray_data()) };
            self.tray_added.set(false);
        }
    }

    fn reveal(&self, tray: bool) -> Result<()> {
        let mut main = self.main.get();
        if main.is_invalid() {
            main = self.create_main()?;
        }
        if unsafe { IsIconic(main) }.as_bool() {
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            unsafe { GetWindowPlacement(main, &mut placement)? };
            placement.showCmd = SW_SHOWNOACTIVATE.0 as u32;
            unsafe { SetWindowPlacement(main, &placement)? };
        }
        let _ = unsafe { ShowWindow(main, SW_SHOWNOACTIVATE) };
        if tray {
            self.tray_revealed.set(true);
        }
        Ok(())
    }

    fn tray_menu(&self, owner: HWND) -> Result<()> {
        let mut point = POINT::default();
        unsafe { GetCursorPos(&mut point)? };
        let menu = unsafe { CreatePopupMenu()? };
        let chosen = (|| -> Result<i32> {
            unsafe {
                AppendMenuW(menu, MF_STRING, 1, w!("Show Window"))?;
                AppendMenuW(menu, MF_STRING, 2, w!("Exit"))?;
                let _ = SetForegroundWindow(owner);
                let id = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                    point.x,
                    point.y,
                    Some(0),
                    owner,
                    None,
                )
                .0;
                let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
                Ok(id)
            }
        })();
        let _ = unsafe { DestroyMenu(menu) };
        match chosen? {
            1 => self.reveal(true),
            2 => {
                unsafe { PostQuitMessage(0) };
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn state(&self) -> Value {
        let hwnd = self.main.get();
        let mut rect = RECT::default();
        let mut frame = RECT::default();
        let mut controls = serde_json::Map::new();
        let mut edit = String::new();
        let mut checkbox = false;
        let mut list_top = 0;
        let mut on_monitor = false;
        let mut in_work_area = false;
        if !hwnd.is_invalid() {
            unsafe {
                let _ = GetWindowRect(hwnd, &mut rect);
                let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONULL);
                on_monitor = !monitor.is_invalid();
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if on_monitor && GetMonitorInfoW(monitor, &mut info).as_bool() {
                    let work = info.rcWork;
                    in_work_area = rect.left >= work.left
                        && rect.top >= work.top
                        && rect.right <= work.right
                        && rect.bottom <= work.bottom;
                }
                if DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&mut frame as *mut RECT).cast(),
                    size_of::<RECT>() as u32,
                )
                .is_err()
                {
                    frame = rect;
                }
                let scale = f64::from(GetDpiForWindow(hwnd).max(1)) / 96.0;
                if self.options.role == "target" {
                    for control in CONTROLS {
                        let mut bounds = RECT::default();
                        if GetWindowRect(self.child(control.id), &mut bounds).is_ok() {
                            let center = [
                                (bounds.left + bounds.right) / 2,
                                (bounds.top + bounds.bottom) / 2,
                            ];
                            controls.insert(control.key.into(), json!({
                                "screen_center": center,
                                "logical_center": [f64::from(center[0] - frame.left) / scale, f64::from(center[1] - frame.top) / scale],
                                "screen_rect": rect_json(bounds),
                            }));
                        }
                    }
                    let child = self.child(EDIT);
                    let mut buffer = vec![0; GetWindowTextLengthW(child) as usize + 1];
                    let len = GetWindowTextW(child, &mut buffer);
                    edit = String::from_utf16_lossy(&buffer[..len as usize]);
                    checkbox = SendMessageW(self.child(CHECKBOX), BM_GETCHECK, None, None).0
                        == BST_CHECKED.0 as isize;
                    list_top = SendMessageW(self.child(LIST), LB_GETTOPINDEX, None, None).0;
                }
            }
        }
        let delivery = self.delivery.borrow();
        let buttons: serde_json::Map<_, _> = CONTROLS[1..6]
            .iter()
            .zip(delivery.buttons)
            .map(|(control, count)| (control.key.into(), json!(count)))
            .collect();
        let quadrants: serde_json::Map<_, _> = QUADRANTS
            .into_iter()
            .zip(delivery.wheels)
            .map(|(name, deltas)| (name.into(), json!(deltas)))
            .collect();
        json!({
            "ok": true, "pid": std::process::id(), "hwnd": hwnd_id(hwnd),
            "visible": unsafe { IsWindowVisible(hwnd) }.as_bool(), "iconic": unsafe { IsIconic(hwnd) }.as_bool(),
            "on_monitor": on_monitor, "in_work_area": in_work_area, "foreground_hwnd": hwnd_id(unsafe { GetForegroundWindow() }),
            "window_rect": rect_json(rect), "banner": *self.banner.borrow(), "button_counts": buttons,
            "checkbox_checked": checkbox, "edit_text": edit, "list_top_index": list_top,
            "canvas_clicks": delivery.clicks, "canvas_double_clicks": delivery.double_clicks,
            "canvas_right_clicks": delivery.right_clicks, "canvas_chars": String::from_utf16_lossy(&delivery.chars),
            "canvas_keys": delivery.keys, "quadrant_deltas": quadrants, "other_wheel_deltas": delivery.other_wheels,
            "other_wheel_events": delivery.other_wheel_events,
            "tray_icon_added": self.tray_added.get(), "tray_revealed": self.tray_revealed.get(), "control_rects": controls,
            "shell_taskbar_hwnd": hwnd_id(unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.unwrap_or_default()),
        })
    }

    fn command(&self, value: &Value) -> Result<Value> {
        let cmd = value["cmd"].as_str().ok_or("expected string cmd")?;
        let main = self.main.get();
        let role = self.options.role.as_str();
        if cmd == "state" {
            return Ok(self.state());
        }
        if cmd == "quit" {
            return Ok(json!({"ok": true}));
        }
        match (role, cmd) {
            ("target" | "cover", "set_banner") => {
                *self.banner.borrow_mut() =
                    value["text"].as_str().ok_or("expected string text")?.into();
                repaint(if role == "target" {
                    self.child(BANNER)
                } else {
                    main
                });
            }
            ("target", "reset") => {
                *self.delivery.borrow_mut() = Delivery::default();
                if !main.is_invalid() {
                    unsafe {
                        SetWindowTextW(self.child(EDIT), w!(""))?;
                        SendMessageW(
                            self.child(CHECKBOX),
                            BM_SETCHECK,
                            Some(WPARAM(BST_UNCHECKED.0 as usize)),
                            None,
                        );
                        SendMessageW(
                            self.child(LIST),
                            LB_SETCURSEL,
                            Some(WPARAM(usize::MAX)),
                            None,
                        );
                        SendMessageW(self.child(LIST), LB_SETTOPINDEX, Some(WPARAM(0)), None);
                    }
                    for id in [CANVAS, PANES, PANES + 1, PANES + 2, PANES + 3] {
                        repaint(self.child(id));
                    }
                }
            }
            ("target", "minimize" | "hide_to_tray" | "destroy_to_tray" | "move_offscreen") => {
                if main.is_invalid() {
                    return Err("no main window".into());
                }
                unsafe {
                    match cmd {
                        "minimize" => {
                            let _ = ShowWindow(main, SW_SHOWMINNOACTIVE);
                        }
                        "hide_to_tray" => {
                            let _ = ShowWindow(main, SW_HIDE);
                        }
                        "destroy_to_tray" => {
                            DestroyWindow(main)?;
                        }
                        _ => {
                            let right = GetSystemMetrics(SM_XVIRTUALSCREEN)
                                + GetSystemMetrics(SM_CXVIRTUALSCREEN);
                            SetWindowPos(
                                main,
                                None,
                                right + 120,
                                0,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                            )?;
                        }
                    }
                }
            }
            ("target", "restore_normal") => {
                self.reveal(false)?;
                let [x, y, width, height] = self.options.geometry;
                unsafe {
                    SetWindowPos(
                        self.main.get(),
                        None,
                        x,
                        y,
                        width,
                        height,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    )?
                };
            }
            ("cover", "cover") => {
                let int = |key: &str| -> Result<i32> {
                    Ok(i32::try_from(
                        value[key]
                            .as_i64()
                            .ok_or_else(|| format!("expected integer {key}"))?,
                    )?)
                };
                let target = as_hwnd(
                    value["target_hwnd"]
                        .as_u64()
                        .ok_or("expected target_hwnd")?,
                );
                let (width, height) = (int("width")?, int("height")?);
                if !unsafe { IsWindow(Some(target)) }.as_bool() || width <= 0 || height <= 0 {
                    return Err("cover needs an existing target and positive geometry".into());
                }
                unsafe {
                    SetWindowPos(
                        main,
                        Some(HWND_TOP),
                        int("left")?,
                        int("top")?,
                        width,
                        height,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    )?
                };
            }
            ("cover", "hide") => {
                let _ = unsafe { ShowWindow(main, SW_HIDE) };
            }
            ("anchor", "focus") => unsafe {
                let _ = ShowWindow(main, SW_SHOW);
                let _ = SetForegroundWindow(main);
            },
            _ => return Err(format!("unsupported command {cmd} for {role}").into()),
        }
        Ok(json!({"ok": true}))
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.remove_tray();
        for hwnd in [self.main.get(), self.callback.get()] {
            if !hwnd.is_invalid() {
                let _ = unsafe { DestroyWindow(hwnd) };
            }
        }
    }
}

fn rect_json(rect: RECT) -> Value {
    json!({"left": rect.left, "top": rect.top, "width": rect.right - rect.left, "height": rect.bottom - rect.top})
}

fn repaint(hwnd: HWND) {
    if !hwnd.is_invalid() {
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    }
}

fn draw(app: &App, hwnd: HWND, id: i32, dc: HDC) {
    let (text, color, size) = if hwnd == app.main.get() {
        match app.options.role.as_str() {
            "cover" => (
                format!(
                    "OCCLUDING COVER WINDOW\n(Target is behind me)\n\n{}",
                    app.banner.borrow()
                ),
                0x393027,
                24,
            ),
            "anchor" => (
                "USER FOREGROUND WINDOW\n(Must stay focused)".to_string(),
                0x5d422a,
                22,
            ),
            _ => (String::new(), 0xf5f1eb, 18),
        }
    } else {
        let data = app.delivery.borrow();
        match id {
            BANNER => (app.banner.borrow().clone(), 0x503523, 22),
            CANVAS => (
                format!(
                    "Canvas\nClicks {}   Double {}   Right {}\nChars {}   Keys {}",
                    data.clicks,
                    data.double_clicks,
                    data.right_clicks,
                    data.chars.len(),
                    data.keys.len()
                ),
                0x4b3d59,
                18,
            ),
            _ if (PANES..PANES + 4).contains(&id) => {
                let pane = (id - PANES) as usize;
                let [dx, dy] = data.wheels[pane];
                (
                    format!("{}    Wheel ({dx}, {dy})", QUADRANTS[pane]),
                    [0x655332, 0x51426e, 0x3e6452, 0x485d30][pane],
                    20,
                )
            }
            _ => (String::new(), 0xf5f1eb, 18),
        }
    };
    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rect);
        let brush = CreateSolidBrush(COLORREF(color));
        FillRect(dc, &rect, brush);
        let _ = DeleteObject(brush.into());
        if !text.is_empty() {
            let height = size * GetDpiForWindow(hwnd).max(96) as i32 / 96;
            let font = CreateFontW(
                -height,
                0,
                0,
                0,
                600,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                DEFAULT_QUALITY,
                0,
                w!("Segoe UI"),
            );
            let previous = SelectObject(dc, font.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00ffffff));
            let lines: Vec<_> = text.lines().collect();
            let first_y = (rect.bottom - lines.len() as i32 * height) / 2;
            for (index, line) in lines.into_iter().enumerate() {
                if line.is_empty() {
                    continue;
                }
                let top = first_y + index as i32 * height;
                let mut line_rect = RECT {
                    top,
                    bottom: top + height,
                    left: 8,
                    right: rect.right - 8,
                };
                let mut line: Vec<u16> = line.encode_utf16().collect();
                DrawTextW(
                    dc,
                    &mut line,
                    &mut line_rect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            }
            SelectObject(dc, previous);
            let _ = DeleteObject(font.into());
        }
    }
}

fn handle_message(app: &App, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if hwnd == app.callback.get() {
        match msg {
            WM_CLOSE => unsafe { PostQuitMessage(0) },
            CONTROL_MESSAGE => {
                while let Ok(request) = app.requests.try_recv() {
                    let reply = app
                        .command(&request.value)
                        .unwrap_or_else(|error| json!({"ok": false, "error": error.to_string()}));
                    let _ = request.reply.send(reply);
                }
            }
            TRAY_MESSAGE if wp.0 == TRAY_ID as usize => {
                let result = match lp.0 as u32 {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => app.reveal(true),
                    WM_RBUTTONUP => app.tray_menu(hwnd),
                    _ => Ok(()),
                };
                if let Err(error) = result {
                    eprintln!("tray callback: {error}");
                }
            }
            message if message == app.taskbar_created && app.options.role == "target" => {
                app.add_tray()
            }
            _ => return None,
        }
        return Some(LRESULT(0));
    }
    let is_main = hwnd == app.main.get();
    let id = if is_main {
        0
    } else {
        unsafe { GetDlgCtrlID(hwnd) }
    };
    match msg {
        WM_PAINT if is_main || id != 0 => {
            let mut ps = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(hwnd, &mut ps) };
            draw(app, hwnd, id, dc);
            let _ = unsafe { EndPaint(hwnd, &ps) };
        }
        WM_PRINTCLIENT if is_main || id != 0 => draw(app, hwnd, id, HDC(wp.0 as *mut _)),
        WM_ERASEBKGND => return Some(LRESULT(1)),
        WM_SIZE if is_main && app.options.role == "target" => app.layout(hwnd),
        WM_DPICHANGED if is_main => {
            let rect = unsafe { &*(lp.0 as *const RECT) };
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                )
            };
        }
        WM_CLOSE if is_main => unsafe { PostQuitMessage(0) },
        WM_DESTROY if is_main => app.main.set(HWND::default()),
        WM_COMMAND if is_main && (wp.0 >> 16) == BN_CLICKED as usize => {
            let button = wp.0 as u16 as i32;
            if (101..=105).contains(&button) {
                app.delivery.borrow_mut().buttons[(button - 101) as usize] += 1;
            }
        }
        WM_LBUTTONDOWN if id == CANVAS => {
            let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
            let now = std::time::Instant::now();
            {
                let mut data = app.delivery.borrow_mut();
                data.clicks += 1;
                let within_double = data.last_down.is_some_and(|(at, px, py)| unsafe {
                    now.duration_since(at).as_millis() <= u128::from(GetDoubleClickTime())
                        && (x - px).abs() <= GetSystemMetrics(SM_CXDOUBLECLK) / 2
                        && (y - py).abs() <= GetSystemMetrics(SM_CYDOUBLECLK) / 2
                });
                if within_double {
                    data.double_clicks += 1;
                    data.last_down = None;
                } else {
                    data.last_down = Some((now, x, y));
                }
            }
            let _ = unsafe { SetFocus(Some(hwnd)) };
            repaint(hwnd);
        }
        WM_LBUTTONDBLCLK if id == CANVAS => {
            let mut data = app.delivery.borrow_mut();
            data.clicks += 1;
            data.double_clicks += 1;
            data.last_down = None;
            repaint(hwnd);
        }
        WM_RBUTTONDOWN if id == CANVAS => {
            app.delivery.borrow_mut().right_clicks += 1;
            repaint(hwnd);
        }
        WM_CHAR if id == CANVAS => {
            app.delivery.borrow_mut().chars.push(wp.0 as u16);
            repaint(hwnd);
        }
        WM_KEYDOWN if id == CANVAS => {
            app.delivery.borrow_mut().keys.push(wp.0 as u64);
            repaint(hwnd);
        }
        WM_CHAR | WM_KEYDOWN if is_main && app.options.role == "target" => {
            // Canvas is the window's keyboard surface when no native child owns focus.
            let canvas = app.child(CANVAS);
            if !canvas.is_invalid() {
                unsafe { SendMessageW(canvas, msg, Some(wp), Some(lp)) };
            }
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL if app.options.role == "target" => {
            let delta = (wp.0 >> 16) as i16 as i64;
            let axis = usize::from(msg == WM_MOUSEWHEEL);
            let mut data = app.delivery.borrow_mut();
            if (PANES..PANES + 4).contains(&id) {
                data.wheels[(id - PANES) as usize][axis] += delta;
                repaint(hwnd);
            } else {
                data.other_wheels[axis] += delta;
                data.other_wheel_events += 1;
            }
        }
        _ => return None,
    }
    Some(LRESULT(0))
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let result = APP.try_with(|slot| {
        slot.get()
            .and_then(|app| handle_message(app, hwnd, msg, wp, lp))
    });
    result
        .ok()
        .flatten()
        .unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
}

fn serve(stream: TcpStream, callback: u64, sender: &mpsc::Sender<Request>) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = Vec::new();
        if reader.by_ref().take(65_536).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if !line.ends_with(b"\n") {
            return Err("control request exceeds line limit or is missing newline".into());
        }
        let value: Value = match serde_json::from_slice(&line) {
            Ok(value) => value,
            Err(error) => {
                writeln!(
                    reader.get_mut(),
                    "{}",
                    json!({"ok": false, "error": error.to_string()})
                )?;
                continue;
            }
        };
        let quit = value["cmd"] == "quit";
        let (reply, response) = mpsc::sync_channel(1);
        sender.send(Request { value, reply })?;
        unsafe {
            PostMessageW(
                Some(as_hwnd(callback)),
                CONTROL_MESSAGE,
                WPARAM(0),
                LPARAM(0),
            )?
        };
        writeln!(
            reader.get_mut(),
            "{}",
            response.recv_timeout(Duration::from_secs(4))?
        )?;
        if quit {
            unsafe { PostMessageW(Some(as_hwnd(callback)), WM_CLOSE, WPARAM(0), LPARAM(0))? };
            return Ok(());
        }
    }
}

fn main() -> Result<()> {
    if std::env::args().any(|arg| arg == "--help" || arg == "-h") {
        println!(
            "win_ctl_test_app [--role target|cover|anchor] [--mode normal|tray-only] [--title TEXT] [--x N --y N --width N --height N] [--control-port PORT]"
        );
        return Ok(());
    }
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let options = Options::parse()?;
    let listener = TcpListener::bind(("127.0.0.1", options.port))?;
    let address = listener.local_addr()?;
    let (sender, requests) = mpsc::channel();
    let instance = unsafe { GetModuleHandleW(None) }?.into();
    for class in [MAIN, SURFACE, CALLBACK] {
        register(instance, class)?;
    }
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    APP.with(|slot| -> Result<()> {
        let app = slot.get_or_init(|| App {
            options,
            instance,
            main: Cell::default(),
            callback: Cell::default(),
            taskbar_created,
            tray_added: Cell::new(false),
            tray_revealed: Cell::new(false),
            banner: RefCell::new("Ready for desktop integration scenarios".into()),
            delivery: RefCell::default(),
            requests,
        });
        let title = wide(&app.options.title);
        let callback = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CALLBACK,
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        app.callback.set(callback);
        if app.options.role == "target" {
            app.add_tray();
        }
        if app.options.mode == "normal" {
            let main = app.create_main()?;
            if app.options.role != "cover" {
                let show = if app.options.role == "anchor" {
                    SW_SHOW
                } else {
                    SW_SHOWNOACTIVATE
                };
                let _ = unsafe { ShowWindow(main, show) };
            }
        }
        let callback_id = hwnd_id(callback);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let sender = sender.clone();
                std::thread::spawn(move || {
                    if let Err(error) = serve(stream, callback_id, &sender) {
                        eprintln!("control connection: {error}");
                    }
                });
            }
        });
        println!(
            "READY pid={} hwnd={} control={} role={} mode={}",
            std::process::id(),
            hwnd_id(app.main.get()),
            address,
            app.options.role,
            app.options.mode
        );
        io::stdout().flush()?;
        let mut msg = MSG::default();
        loop {
            match unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 {
                0 => break,
                -1 => return Err(windows::core::Error::from_win32().into()),
                _ => unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                },
            }
        }
        app.remove_tray();
        Ok(())
    })
}
