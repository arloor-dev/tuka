#![cfg(windows)]

use std::fs::{self, File};
use std::io::BufReader;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{self, Command};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, GetSysColorBrush, MONITOR_DEFAULTTONULL, MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, GetCurrentThreadId};
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const FIXTURE_CLASS: PCWSTR = w!("WinCtlBackgroundIntegrationFixture");
const RUN_BUTTON_ID: u16 = 101;

unsafe extern "system" fn fixture_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_COMMAND
        && wparam.0 as u16 == RUN_BUTTON_ID
        && (wparam.0 >> 16) == BN_CLICKED as usize
    {
        let clicks = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const AtomicUsize;
        // The UI thread owns an Arc for at least as long as the window exists.
        if let Some(clicks) = unsafe { clicks.as_ref() } {
            clicks.fetch_add(1, Ordering::Relaxed);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

struct OwnedWindow(HWND);

impl Drop for OwnedWindow {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct Fixture {
    target: HWND,
    cover: HWND,
    label: HWND,
    button: HWND,
    checkbox: HWND,
    edit: HWND,
    list: HWND,
    clicks: Arc<AtomicUsize>,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
    cover_thread_id: u32,
    cover_thread: Option<JoinHandle<()>>,
}

impl Fixture {
    fn start() -> Self {
        // Use the same physical coordinate space as win-ctl, including on scaled monitors.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let (ready, handles) = mpsc::channel();
        let clicks = Arc::new(AtomicUsize::new(0));
        let ui_clicks = Arc::clone(&clicks);
        let thread = thread::spawn(move || unsafe {
            let module = GetModuleHandleW(None).expect("get fixture module");
            let instance = HINSTANCE(module.0);
            // Both ignored tests can use the class in the same process.
            if GetClassInfoW(Some(instance), FIXTURE_CLASS, &mut WNDCLASSW::default()).is_err() {
                let class = WNDCLASSW {
                    lpfnWndProc: Some(fixture_proc),
                    hInstance: instance,
                    hCursor: LoadCursorW(None, IDC_ARROW).expect("load arrow cursor"),
                    hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                    lpszClassName: FIXTURE_CLASS,
                    ..Default::default()
                };
                assert_ne!(RegisterClassW(&class), 0, "register fixture class");
            }

            let target = OwnedWindow(
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    FIXTURE_CLASS,
                    w!("win-ctl test target"),
                    WS_OVERLAPPEDWINDOW,
                    120,
                    120,
                    520,
                    440,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .expect("create target window"),
            );
            SetWindowLongPtrW(target.0, GWLP_USERDATA, Arc::as_ptr(&ui_clicks) as isize);

            let child =
                |class: PCWSTR, title: PCWSTR, style: WINDOW_STYLE, y, width, height, id| {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        class,
                        title,
                        WS_CHILD | WS_VISIBLE | style,
                        24,
                        y,
                        width,
                        height,
                        Some(target.0),
                        Some(HMENU(id as *mut _)),
                        Some(instance),
                        None,
                    )
                    .expect("create native child control")
                };
            let button = child(
                w!("BUTTON"),
                w!("Run Action"),
                WINDOW_STYLE(BS_PUSHBUTTON as u32),
                50,
                160,
                32,
                usize::from(RUN_BUTTON_ID),
            );
            let checkbox = child(
                w!("BUTTON"),
                w!("Enable Option"),
                WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                92,
                200,
                28,
                102,
            );
            let edit = child(
                w!("EDIT"),
                w!(""),
                WS_BORDER | WINDOW_STYLE((ES_LEFT | ES_AUTOHSCROLL) as u32),
                130,
                240,
                28,
                103,
            );
            let list = child(
                w!("LISTBOX"),
                w!(""),
                WS_BORDER | WS_VSCROLL | WINDOW_STYLE(LBS_NOTIFY as u32),
                170,
                240,
                160,
                104,
            );
            let label = child(
                w!("STATIC"),
                w!("Status: ready"),
                WINDOW_STYLE::default(),
                16,
                240,
                24,
                100usize,
            );
            for index in 1..=40 {
                let item: Vec<u16> = format!("Item {index:02}\0").encode_utf16().collect();
                let result = SendMessageW(
                    list,
                    LB_ADDSTRING,
                    None,
                    Some(LPARAM(item.as_ptr() as isize)),
                );
                assert_eq!(result.0, index - 1, "populate list box");
            }

            let windows = [target.0, label, button, checkbox, edit, list];
            // HWND values are opaque identifiers. The owning thread keeps the windows alive.
            ready
                .send((GetCurrentThreadId(), windows.map(|hwnd| hwnd.0 as usize)))
                .expect("send fixture handles");

            let mut message = MSG::default();
            loop {
                match GetMessageW(&mut message, None, 0, 0).0 {
                    0 => break,
                    -1 => panic!(
                        "fixture GetMessageW failed: {}",
                        windows::core::Error::from_win32()
                    ),
                    _ => {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        });

        let (thread_id, windows) = match handles.recv() {
            Ok(handles) => handles,
            Err(_) => {
                thread
                    .join()
                    .expect("fixture UI thread failed during setup");
                panic!("fixture UI thread exited without publishing its handles");
            }
        };
        let [target, label, button, checkbox, edit, list] =
            windows.map(|handle| HWND(handle as *mut _));

        // Put the occluding cover on a separate UI thread to simulate an external covering app
        // (same-thread SetFocus inside Win32 BM_CLICK can reorder sibling windows of the same thread).
        let (cover_ready, cover_handles) = mpsc::channel();
        let cover_thread = thread::spawn(move || unsafe {
            let module = GetModuleHandleW(None).expect("get fixture module");
            let instance = HINSTANCE(module.0);
            let cover = OwnedWindow(
                CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    FIXTURE_CLASS,
                    w!("win-ctl test cover"),
                    WS_POPUP | WS_BORDER,
                    120,
                    120,
                    520,
                    440,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .expect("create cover window"),
            );
            cover_ready
                .send((GetCurrentThreadId(), cover.0.0 as usize))
                .expect("send cover handle");

            let mut message = MSG::default();
            loop {
                match GetMessageW(&mut message, None, 0, 0).0 {
                    0 => break,
                    -1 => panic!(
                        "cover GetMessageW failed: {}",
                        windows::core::Error::from_win32()
                    ),
                    _ => {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        });
        let (cover_thread_id, cover_raw) = cover_handles.recv().expect("receive cover handle");
        let cover = HWND(cover_raw as *mut _);
        Self {
            target,
            cover,
            label,
            button,
            checkbox,
            edit,
            list,
            clicks,
            thread_id,
            thread: Some(thread),
            cover_thread_id,
            cover_thread: Some(cover_thread),
        }
    }

    fn show_target(&self) {
        let _ = unsafe { ShowWindow(self.target, SW_SHOWNOACTIVATE) };
        assert!(
            unsafe { IsWindowVisible(self.target) }.as_bool(),
            "show test target"
        );
    }

    fn show_cover(&self) {
        let rect = window_rect(self.target);
        unsafe {
            let _ = ShowWindow(self.cover, SW_SHOWNOACTIVATE);
            SetWindowPos(
                self.cover,
                Some(HWND_TOP),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE,
            )
            .expect("position cover over target");
        }
        assert_eq!(window_rect(self.cover), rect, "cover must span the target");
        self.assert_occluded();
    }

    fn assert_occluded(&self) {
        for control in [self.button, self.checkbox, self.edit, self.list] {
            assert_eq!(
                unsafe { WindowFromPoint(center(window_rect(control))) },
                self.cover,
                "cover must be above target control {control:?}",
            );
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let cover_posted =
            unsafe { PostThreadMessageW(self.cover_thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        let cover_joined = self
            .cover_thread
            .take()
            .expect("cover UI thread")
            .join();
        let posted = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        let joined = self.thread.take().expect("fixture UI thread").join();
        if !thread::panicking() {
            cover_joined.expect("join cover UI thread");
            cover_posted.expect("quit cover UI thread");
            joined.expect("join fixture UI thread");
            posted.expect("quit fixture UI thread");
        }
    }
}

#[derive(Debug, Default)]
struct Samples {
    fixture_foreground_hits: usize,
    cover_foreground_hits: usize,
    cursor_available: bool,
    cursor_moves: usize,
    cursor_error: Option<windows::core::Error>,
}

struct DesktopMonitor {
    stop: mpsc::Sender<()>,
    thread: Option<JoinHandle<Samples>>,
}

impl DesktopMonitor {
    fn start(fixture: &Fixture) -> Self {
        let target = fixture.target.0 as usize;
        let cover = fixture.cover.0 as usize;
        let (stop, signal) = mpsc::channel();
        let (ready, started) = mpsc::sync_channel(0);
        let thread = thread::spawn(move || {
            let mut samples = Samples::default();
            let mut previous_cursor = None;
            let mut sample = || {
                let foreground = unsafe { GetForegroundWindow() }.0 as usize;
                samples.fixture_foreground_hits += usize::from(foreground == target);
                samples.cover_foreground_hits += usize::from(foreground == cover);
                let mut cursor = POINT::default();
                match unsafe { GetCursorPos(&mut cursor) } {
                    Ok(()) => {
                        samples.cursor_available = true;
                        samples.cursor_moves +=
                            usize::from(previous_cursor.is_some_and(|p| p != cursor));
                        previous_cursor = Some(cursor);
                    }
                    Err(error) => {
                        samples.cursor_error.get_or_insert(error);
                    }
                }
            };
            sample();
            ready.send(()).expect("signal desktop monitor startup");
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                signal.recv_timeout(Duration::from_millis(15))
            {
                sample();
            }
            sample();
            samples
        });
        let mut monitor = Self {
            stop,
            thread: Some(thread),
        };
        if started.recv().is_err() {
            monitor.stop().unwrap().expect("start desktop monitor");
            panic!("desktop monitor exited before its first sample");
        }
        monitor
    }

    fn stop(&mut self) -> Option<thread::Result<Samples>> {
        let thread = self.thread.take()?;
        let _ = self.stop.send(());
        let result = thread.join();
        if let Ok(samples) = &result {
            eprintln!("Desktop monitor: {samples:?}");
        }
        Some(result)
    }
}

impl Drop for DesktopMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Cli {
    temp: PathBuf,
    wid: String,
    pid: String,
}

impl Cli {
    fn new(fixture: &Fixture) -> Self {
        let wid = (fixture.target.0 as usize).to_string();
        let pid = process::id().to_string();
        let temp = std::env::temp_dir().join(format!("win-ctl-background-{pid}-{wid}"));
        fs::create_dir(&temp).expect("create isolated win-ctl temp directory");
        Self { temp, wid, pid }
    }

    fn run(&self, args: &[&str], error: Option<&str>) -> String {
        let stdout_path = self.temp.join("stdout.txt");
        let stderr_path = self.temp.join("stderr.txt");
        let mut child = Command::new(env!("CARGO_BIN_EXE_win-ctl"))
            .args(args)
            .creation_flags(CREATE_NO_WINDOW.0)
            .env("TEMP", &self.temp)
            .env("TMP", &self.temp)
            .env_remove("TUKA_COMPUTER_OVERLAY_ADDR")
            .stdout(File::create(&stdout_path).expect("open win-ctl stdout log"))
            .stderr(File::create(&stderr_path).expect("open win-ctl stderr log"))
            .spawn()
            .unwrap_or_else(|err| panic!("launch win-ctl {args:?}: {err}"));
        // A stalled UI Automation provider must still let the test tear down its windows.
        let timeout = Duration::from_secs(20);
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll win-ctl exit") {
                break Some(status);
            }
            if started.elapsed() >= timeout {
                let _ = child.kill();
                child.wait().expect("reap timed-out win-ctl");
                break None;
            }
            thread::sleep(Duration::from_millis(15));
        };
        let stdout = fs::read_to_string(stdout_path)
            .unwrap_or_else(|err| panic!("invalid UTF-8 from win-ctl {args:?}: {err}"));
        let stderr = fs::read(stderr_path).expect("read win-ctl stderr");
        let stderr = String::from_utf8_lossy(&stderr);
        let status = status.unwrap_or_else(|| {
            panic!(
                "win-ctl {args:?} timed out after {timeout:?}\nstdout: {stdout}\nstderr: {stderr}"
            )
        });
        if let Some(code) = error {
            assert!(
                !status.success() && stdout.starts_with(&format!("error [{code}]")),
                "win-ctl {args:?}: expected {code}, got {status}\nstdout: {stdout}\nstderr: {stderr}",
            );
        } else {
            assert!(
                status.success(),
                "win-ctl {args:?}: {status}\nstdout: {stdout}\nstderr: {stderr}"
            );
        }
        stdout
    }

    fn target(&self, command: &str, args: &[&str], error: Option<&str>) -> String {
        let mut command_args = vec![command, "--window", &self.wid];
        command_args.extend_from_slice(args);
        self.run(&command_args, error)
    }

    fn windows(&self) -> String {
        self.run(&["windows", "--pid", &self.pid], None)
    }

    fn target_line<'a>(&self, listing: &'a str) -> &'a str {
        listing
            .lines()
            .find(|line| line.starts_with(&format!("wid={} ", self.wid)))
            .unwrap_or_else(|| panic!("target wid={} missing from windows:\n{listing}", self.wid))
    }

    fn show(&self) {
        let show = self.target("show", &[], None);
        assert!(show.starts_with("ok show "), "{show}");
        assert_contains(&show, &format!("wid={}: visible", self.wid));
    }
}

impl Drop for Cli {
    fn drop(&mut self) {
        // Remove the PNG and win-ctl's session/focus caches, even after an assertion fails.
        if let Err(err) = fs::remove_dir_all(&self.temp) {
            if !thread::panicking() {
                panic!("remove test artifacts from {}: {err}", self.temp.display());
            }
            eprintln!("could not remove {}: {err}", self.temp.display());
        }
    }
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.expect("read native window rectangle");
    rect
}

fn frame_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    let result = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if result.is_ok() && rect.right > rect.left && rect.bottom > rect.top {
        rect
    } else {
        window_rect(hwnd)
    }
}

fn center(rect: RECT) -> POINT {
    POINT {
        x: (rect.left + rect.right) / 2,
        y: (rect.top + rect.bottom) / 2,
    }
}

fn dpi_scale(hwnd: HWND) -> f64 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    assert_ne!(dpi, 0, "get fixture DPI");
    f64::from(dpi) / 96.0
}

fn relative_center(target: HWND, control: HWND) -> [String; 2] {
    let frame = frame_rect(target);
    let point = center(window_rect(control));
    let scale = dpi_scale(target);
    [point.x - frame.left, point.y - frame.top]
        .map(|offset| (f64::from(offset) / scale).to_string())
}

fn assert_contains(output: &str, expected: &str) {
    assert!(
        output.contains(expected),
        "expected {expected:?} in:\n{output}"
    );
}

fn node_line<'a>(snapshot: &'a str, description: &str) -> &'a str {
    snapshot
        .lines()
        .find(|line| {
            let line = line.trim_start();
            line.starts_with("@e")
                && line
                    .split_once(' ')
                    .is_some_and(|(_, node)| node.starts_with(description))
        })
        .unwrap_or_else(|| panic!("missing {description:?} in snapshot:\n{snapshot}"))
}

fn assert_node_bounds(line: &str) {
    let coordinates = line
        .rsplit_once(" [")
        .and_then(|(_, bounds)| bounds.strip_suffix(']'));
    let valid = coordinates.and_then(|bounds| {
        let (origin, size) = bounds.split_once(' ')?;
        let (x, y) = origin.split_once(',')?;
        let (width, height) = size.split_once('x')?;
        Some(
            x.parse::<i32>().is_ok()
                && y.parse::<i32>().is_ok()
                && width.parse::<u32>().is_ok_and(|w| w > 0)
                && height.parse::<u32>().is_ok_and(|h| h > 0),
        )
    });
    assert_eq!(valid, Some(true), "expected [x,y wxh] bounds in {line:?}");
}

fn control_value(hwnd: HWND, message: u32) -> isize {
    unsafe { SendMessageW(hwnd, message, None, None) }.0
}

#[test]
#[ignore = "requires an unlocked interactive Windows desktop session"]
fn background_operations_while_occluded() {
    let fixture = Fixture::start();
    let cli = Cli::new(&fixture);
    let mut monitor = DesktopMonitor::start(&fixture);
    fixture.show_target();
    fixture.show_cover();

    let doctor = cli.run(&["doctor"], None);
    assert!(doctor.starts_with("ok doctor | Windows "), "{doctor}");
    assert_contains(&doctor, "accessibility=true");
    assert!(!doctor.contains('\u{fffd}'), "{doctor}");

    let frame = frame_rect(fixture.target);
    let scale = dpi_scale(fixture.target);
    let [width, height] = [frame.right - frame.left, frame.bottom - frame.top]
        .map(|pixels| (f64::from(pixels) / scale).round() as u32);
    let listing = cli.windows();
    let target = cli.target_line(&listing);
    assert_contains(target, &format!(" {width}x{height}@"));
    for flag in ["[minimized]", "[offscreen]", "[hidden]"] {
        assert!(!target.contains(flag), "{target}");
    }

    let snapshot = cli.target("snapshot", &[], None);
    for node in [
        "button \"Run Action\"",
        "checkbox \"Enable Option\"",
        "textfield",
    ] {
        node_line(&snapshot, node);
    }
    assert_contains(&snapshot, "\"Status: ready\"");
    let interactive = cli.target("snapshot", &["--interactive"], None);
    assert!(!interactive.contains("Status: ready"), "{interactive}");
    let query = cli.target("snapshot", &["--query", "Enable"], None);
    assert_contains(&query, "matched=");
    assert_contains(&query, "\"Enable Option\"");

    let bounds = cli.target("snapshot", &["--bounds"], None);
    let button_line = node_line(&bounds, "button \"Run Action\"");
    assert_node_bounds(button_line);
    assert_node_bounds(node_line(&bounds, "listitem \"Item 01\""));
    let reference = |line: &str| line.split_whitespace().next().unwrap().to_owned();
    let button = reference(button_line);
    let checkbox = reference(node_line(&bounds, "checkbox \"Enable Option\""));
    let edit = reference(node_line(&bounds, "textfield"));

    assert_eq!(
        control_value(fixture.checkbox, BM_GETCHECK),
        BST_UNCHECKED.0 as isize
    );
    let toggle = cli.target("click", &[&checkbox], None);
    assert_contains(&toggle, "ok click [ax]");
    assert_eq!(
        control_value(fixture.checkbox, BM_GETCHECK),
        BST_CHECKED.0 as isize,
        "{toggle}"
    );

    unsafe { SetWindowTextW(fixture.label, w!("Status: updated")) }.expect("update static label");
    let diff = cli.target("snapshot", &["--diff"], None);
    assert_contains(&diff, "| diff:");
    assert!(
        diff.lines()
            .any(|line| (line.starts_with("+ ") || line.starts_with("~ "))
                && line.contains("\"Status: updated\"")),
        "expected an added or changed status node:\n{diff}",
    );

    let [button_x, button_y] = relative_center(fixture.target, fixture.button);
    for (args, mode) in [
        (&[button.as_str()][..], "ax"),
        (&[button.as_str(), "--mode", "background"][..], "pid_event"),
        (&[button_x.as_str(), button_y.as_str()][..], "ax"),
    ] {
        fixture.assert_occluded();
        let before = fixture.clicks.load(Ordering::Relaxed);
        let click = cli.target("click", args, None);
        assert_contains(&click, &format!("ok click [{mode}]"));
        assert_eq!(
            fixture.clicks.load(Ordering::Relaxed),
            before + 1,
            "{click}"
        );
    }

    let fill = cli.target("fill", &[&edit, "Hello WinCtl"], None);
    assert_contains(&fill, "ok fill [ax]");
    let mut text = [0; 64];
    let length = unsafe { GetWindowTextW(fixture.edit, &mut text) } as usize;
    assert_eq!(String::from_utf16(&text[..length]).unwrap(), "Hello WinCtl");

    let [list_x, list_y] = relative_center(fixture.target, fixture.list);
    assert_eq!(control_value(fixture.list, LB_GETTOPINDEX), 0);
    let scroll = cli.target(
        "scroll",
        &[&list_x, &list_y, "--direction", "down", "--amount", "240"],
        None,
    );
    assert_contains(&scroll, "ok scroll [pid_event]");
    assert!(
        control_value(fixture.list, LB_GETTOPINDEX) > 0,
        "list must scroll: {scroll}"
    );

    fixture.assert_occluded();
    let path = cli.temp.join("occluded.png");
    let capture = cli.target(
        "screenshot",
        &["-o", path.to_str().unwrap(), "--annotate", "--grid"],
        None,
    );
    assert!(
        capture.starts_with(&format!("ok screenshot wid={} ", cli.wid)),
        "{capture}"
    );
    assert_contains(&capture, &format!(" logical={width}x{height} "));
    assert_contains(&capture, " annotated=true ");
    assert_contains(&capture, " grid=true");
    let decoder = png::Decoder::new(BufReader::new(
        File::open(&path).expect("open screenshot PNG"),
    ));
    let mut reader = decoder.read_info().expect("read screenshot PNG headers");
    let mut buffer = vec![0; reader.output_buffer_size()];
    let decoded = reader
        .next_frame(&mut buffer)
        .expect("decode screenshot pixels");
    assert!(
        decoded.width.abs_diff(width) <= 1 && decoded.height.abs_diff(height) <= 1,
        "decoded {}x{} vs native logical {width}x{height}",
        decoded.width,
        decoded.height
    );
    assert!(
        cli.temp
            .join("win-ctl")
            .join(format!("session-{}.json", cli.wid))
            .is_file()
    );

    let samples = monitor.stop().unwrap().expect("join desktop monitor");
    assert_eq!(
        (
            samples.fixture_foreground_hits,
            samples.cover_foreground_hits
        ),
        (0, 0),
        "{samples:?}"
    );
    if samples.cursor_available {
        assert!(
            samples.cursor_error.is_none(),
            "GetCursorPos failed during monitoring: {samples:?}"
        );
        assert_eq!(
            samples.cursor_moves, 0,
            "keep the mouse still during this test: {samples:?}"
        );
    } else {
        eprintln!(
            "note: physical cursor check unavailable in this desktop session (initial GetCursorPos denied: {:?})",
            samples.cursor_error
        );
    }
}

#[test]
#[ignore = "requires an unlocked interactive Windows desktop session"]
fn visibility_guards_and_show_recovery() {
    let fixture = Fixture::start();
    let cli = Cli::new(&fixture);
    // The cover stays hidden so it cannot count as a visible window for this PID.
    fixture.show_target();
    let [x, y] = relative_center(fixture.target, fixture.button);
    let coords = [x.as_str(), y.as_str()];
    let activate = [x.as_str(), y.as_str(), "--mode", "activate"];

    let _ = unsafe { ShowWindow(fixture.target, SW_MINIMIZE) };
    assert!(
        unsafe { IsIconic(fixture.target) }.as_bool(),
        "minimize target"
    );
    assert_contains(cli.target_line(&cli.windows()), "[minimized]");
    cli.target("click", &coords, Some("window_minimized"));
    cli.target("click", &activate, Some("window_minimized"));
    cli.show();
    assert!(
        !unsafe { IsIconic(fixture.target) }.as_bool(),
        "restore minimized target"
    );

    unsafe {
        SetWindowPos(
            fixture.target,
            None,
            30000,
            30000,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
        )
    }
    .expect("move target offscreen");
    assert!(
        unsafe { MonitorFromWindow(fixture.target, MONITOR_DEFAULTTONULL) }.is_invalid(),
        "move target outside all monitors"
    );
    assert_contains(cli.target_line(&cli.windows()), "[offscreen]");
    cli.target("click", &activate, Some("window_offscreen"));
    cli.show();
    assert!(
        !unsafe { MonitorFromWindow(fixture.target, MONITOR_DEFAULTTONULL) }.is_invalid(),
        "recover target onto a visible monitor"
    );

    let _ = unsafe { ShowWindow(fixture.target, SW_HIDE) };
    assert!(
        !unsafe { IsWindowVisible(fixture.target) }.as_bool(),
        "hide target"
    );
    cli.target("click", &coords, Some("window_hidden"));
    let listing = cli.windows();
    let app = listing
        .lines()
        .find(|line| line.starts_with(&format!("pid={} ", cli.pid)))
        .unwrap_or_else(|| panic!("hidden PID {} missing from windows:\n{listing}", cli.pid));
    assert_contains(app, "[tray] [hidden] [no-window]");
    cli.show();
    assert!(
        unsafe { IsWindowVisible(fixture.target) }.as_bool(),
        "reveal hidden target"
    );
}
