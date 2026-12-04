use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::*;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const READY_TIMEOUT: Duration = Duration::from_secs(6);
const SAMPLE_INTERVAL: Duration = Duration::from_millis(15);
const NO_TASKBAR: &str = "no Shell_TrayWnd in isolated desktop; run on interactive desktop";
const QUADRANTS: [&str; 4] = ["TL", "TR", "BL", "BR"];
const SCENES: [&str; 4] = [
    "Occluded Background Automation",
    "Lifecycle & Real System Tray",
    "Explicit L3 Activation",
    "Overlay Non-Interruption",
];

struct Options {
    cli: PathBuf,
    app: PathBuf,
    output: PathBuf,
    demo: bool,
}

impl Options {
    fn parse() -> Result<Option<Self>> {
        let exe = std::env::current_exe()?;
        let examples = exe.parent().ok_or("runner executable has no directory")?;
        let profile = examples
            .parent()
            .ok_or("runner executable has no profile directory")?;
        let mut cli = profile.join("win-ctl.exe");
        let mut app = examples.join("win_ctl_test_app.exe");
        let mut output = std::env::current_dir()?
            .join("target")
            .join("integration-results")
            .join(format!(
                "{}-{}",
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
                std::process::id()
            ));
        let mut demo = false;
        let mut args = std::env::args_os().skip(1);
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--help" | "-h") => {
                    println!(
                        "win_ctl_integration_runner [--win-ctl PATH] [--test-app PATH] [--demo] [--output DIR]"
                    );
                    return Ok(None);
                }
                Some("--demo") => demo = true,
                Some("--win-ctl" | "--test-app" | "--output") => {
                    let value =
                        PathBuf::from(args.next().ok_or_else(|| {
                            format!("missing value for {}", arg.to_string_lossy())
                        })?);
                    match arg.to_str() {
                        Some("--win-ctl") => cli = value,
                        Some("--test-app") => app = value,
                        _ => output = value,
                    }
                }
                _ => return Err(format!("unknown option {}", arg.to_string_lossy()).into()),
            }
        }
        fs::create_dir_all(&output)?;
        Ok(Some(Self {
            cli: cli.canonicalize()?,
            app: app.canonicalize()?,
            output: output.canonicalize()?,
            demo,
        }))
    }
}

fn hwnd(id: u64) -> HWND {
    HWND(id as usize as *mut _)
}
fn hwnd_id(window: HWND) -> u64 {
    window.0 as usize as u64
}
fn foreground() -> u64 {
    hwnd_id(unsafe { GetForegroundWindow() })
}

fn window_pid(window: u64) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd(window), Some(&mut pid)) };
    pid
}

fn cursor() -> Option<[i32; 2]> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }
        .ok()
        .map(|()| [point.x, point.y])
}

fn poll<T>(timeout: Duration, mut read: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = read() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(SAMPLE_INTERVAL);
    }
}

fn window_order() -> windows::core::Result<Vec<u64>> {
    unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> windows::core::BOOL {
        unsafe { &mut *(data.0 as *mut Vec<u64>) }.push(hwnd_id(window));
        true.into()
    }
    let mut order = Vec::new();
    unsafe {
        EnumWindows(
            Some(collect),
            LPARAM((&mut order as *mut Vec<u64>) as isize),
        )?
    };
    Ok(order)
}

fn ahead(order: &[u64], front: u64, back: u64) -> bool {
    let position = |window| order.iter().position(|&id| id == window);
    matches!((position(front), position(back)), (Some(a), Some(b)) if a < b)
}

struct ChildGuard(Child);

impl ChildGuard {
    fn spawn(command: &mut Command) -> io::Result<Self> {
        command.creation_flags(CREATE_NO_WINDOW.0).spawn().map(Self)
    }

    fn wait(&mut self, timeout: Duration) -> io::Result<Option<ExitStatus>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(Some(status));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn stop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn ready(&mut self) -> Result<String> {
        let stdout = self.0.stdout.take().ok_or("missing child stdout")?;
        let (send, recv) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let result = reader.read_line(&mut line).map(|_| line);
            let _ = send.send(result);
            let _ = io::copy(&mut reader, &mut io::sink());
        });
        let line = recv.recv_timeout(READY_TIMEOUT)??;
        Ok(line
            .trim()
            .strip_prefix("READY ")
            .ok_or_else(|| format!("expected READY line, got {line:?}"))?
            .to_owned())
    }
}

use std::io;

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn loopback(address: &str) -> Result<SocketAddr> {
    let address: SocketAddr = address.parse()?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(format!("invalid loopback endpoint {address}").into());
    }
    Ok(address)
}

struct Fixture {
    child: ChildGuard,
    endpoint: SocketAddr,
    pid: u32,
    window: u64,
}

impl Fixture {
    fn spawn(path: &Path, role: &str, mode: &str, title: &str, rect: [i32; 4]) -> Result<Self> {
        let [x, y, w, h] = rect.map(|n| n.to_string());
        let mut child = ChildGuard::spawn(
            Command::new(path)
                .args([
                    "--role", role, "--mode", mode, "--title", title, "--x", &x, "--y", &y,
                    "--width", &w, "--height", &h,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped()),
        )?;
        let ready = child.ready()?;
        let field = |name: &str| -> Result<&str> {
            ready
                .split_whitespace()
                .filter_map(|part| part.split_once('='))
                .find_map(|(key, value)| (key == name).then_some(value))
                .ok_or_else(|| format!("missing {name} in READY {ready}").into())
        };
        let pid = field("pid")?.parse()?;
        let window = field("hwnd")?.parse()?;
        let endpoint = loopback(field("control")?)?;
        if pid != child.0.id()
            || field("role")? != role
            || field("mode")? != mode
            || (window != 0 && window_pid(window) != pid)
        {
            return Err(format!("invalid fixture identity: READY {ready}").into());
        }
        Ok(Self {
            child,
            endpoint,
            pid,
            window,
        })
    }

    fn send(&self, request: Value) -> Result<Value> {
        let mut stream = TcpStream::connect_timeout(&self.endpoint, Duration::from_secs(1))?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        writeln!(stream, "{request}")?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        let result: Value = serde_json::from_str(&line).map_err(|error| {
            format!(
                "fixture pid={} request {request}: invalid reply {line:?}: {error}",
                self.pid
            )
        })?;
        if result["ok"] != true {
            return Err(format!("fixture pid={} rejected {request}: {result}", self.pid).into());
        }
        Ok(result)
    }

    fn command(&self, cmd: &str) -> Result<()> {
        self.send(json!({"cmd": cmd}))?;
        Ok(())
    }

    fn state(&self) -> Result<Value> {
        let state = self.send(json!({"cmd": "state"}))?;
        if state["pid"] != self.pid {
            return Err(format!(
                "fixture identity changed: expected pid={}, got {state}",
                self.pid
            )
            .into());
        }
        Ok(state)
    }

    fn close(&mut self) -> Result<Option<ExitStatus>> {
        self.command("quit")?;
        Ok(self.child.wait(Duration::from_secs(2))?)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !matches!(self.child.0.try_wait(), Ok(Some(_))) {
            let _ = self.close();
        }
    }
}

#[derive(Default, Serialize)]
struct Samples {
    total: u64,
    max_gap_ms: f64,
    target_foreground: u64,
    overlay_foreground: u64,
    anchor_losses: u64,
    cover_violations: u64,
    order_errors: u64,
    cursor_moves: u64,
    cursor_unavailable: u64,
    first_foreground_violation: Option<String>,
    first_cover_violation: Option<String>,
    first_cursor_violation: Option<String>,
}

struct Monitor {
    stop: Arc<AtomicBool>,
    overlay_pid: Arc<AtomicU32>,
    step: Arc<std::sync::Mutex<String>>,
    thread: Option<JoinHandle<Samples>>,
    anchor_held: bool,
    start_cursor: Option<[i32; 2]>,
}

impl Monitor {
    fn start(target: u64, anchor: u64, cover: Option<u64>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let overlay_pid = Arc::new(AtomicU32::new(0));
        let step = Arc::new(std::sync::Mutex::new(String::from("setup")));
        let anchor_held = foreground() == anchor;
        let start_cursor = cursor();
        let (stop_signal, overlay, current_step) =
            (stop.clone(), overlay_pid.clone(), step.clone());
        let thread = thread::spawn(move || {
            let mut samples = Samples::default();
            let mut previous = Instant::now();
            loop {
                let now = Instant::now();
                if samples.total > 0 {
                    samples.max_gap_ms = samples
                        .max_gap_ms
                        .max((now - previous).as_secs_f64() * 1000.0);
                }
                previous = now;
                samples.total += 1;
                let front = foreground();
                let overlay_pid = overlay.load(Ordering::Relaxed);
                let is_target = front == target;
                let is_overlay = overlay_pid != 0 && window_pid(front) == overlay_pid;
                let lost_anchor = anchor_held && front != anchor;
                samples.target_foreground += u64::from(is_target);
                samples.overlay_foreground += u64::from(is_overlay);
                samples.anchor_losses += u64::from(lost_anchor);
                if is_target || is_overlay || lost_anchor {
                    samples.first_foreground_violation.get_or_insert_with(|| {
                        format!("{} (foreground HWND {front})", current_step.lock().unwrap())
                    });
                }
                if let Some(cover) = cover {
                    match window_order() {
                        Ok(order)
                            if ahead(&order, cover, target)
                                && unsafe { IsWindowVisible(hwnd(cover)) }.as_bool() => {}
                        Ok(_) => {
                            samples.cover_violations += 1;
                            samples
                                .first_cover_violation
                                .get_or_insert_with(|| current_step.lock().unwrap().clone());
                        }
                        Err(_) => samples.order_errors += 1,
                    }
                }
                match (start_cursor, cursor()) {
                    (Some(expected), Some(actual)) if expected != actual => {
                        samples.cursor_moves += 1;
                        samples.first_cursor_violation.get_or_insert_with(|| {
                            format!(
                                "{} ({expected:?} -> {actual:?})",
                                current_step.lock().unwrap()
                            )
                        });
                    }
                    (_, None) => samples.cursor_unavailable += 1,
                    _ => {}
                }
                if stop_signal.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(SAMPLE_INTERVAL.saturating_sub(now.elapsed()));
            }
            samples
        });
        Self {
            stop,
            overlay_pid,
            step,
            thread: Some(thread),
            anchor_held,
            start_cursor,
        }
    }

    fn step(&self, name: &str) {
        *self.step.lock().unwrap() = name.to_owned();
    }

    fn finish(&mut self) -> Samples {
        self.stop.store(true, Ordering::Relaxed);
        self.thread
            .take()
            .expect("active monitor")
            .join()
            .expect("desktop sampler")
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.finish();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum Status {
    Pass,
    Fail,
    Skip,
    Info,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Skip => "SKIP",
            Self::Info => "INFO",
        }
    }
}

#[derive(Serialize)]
struct Check {
    scene: usize,
    name: String,
    status: Status,
    detail: String,
}

#[derive(Serialize)]
struct CommandOutput {
    scene: usize,
    args: Vec<String>,
    exit_code: Option<i32>,
    timed_out: bool,
    elapsed_ms: u128,
    stdout: String,
    stderr: String,
}

impl CommandOutput {
    fn ok(&self, prefix: &str) -> bool {
        !self.timed_out && self.exit_code == Some(0) && self.stdout.starts_with(prefix)
    }

    fn error(&self, code: &str) -> bool {
        !self.timed_out
            && self.exit_code.is_some_and(|status| status != 0)
            && self
                .stderr
                .lines()
                .chain(self.stdout.lines())
                .any(|line| line.starts_with(&format!("error [{code}]")))
    }

    fn detail(&self) -> String {
        let first = |text: &str| {
            text.lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or_default()
                .to_owned()
        };
        format!(
            "exit={:?} timed_out={} {}{}",
            self.exit_code,
            self.timed_out,
            first(&self.stdout),
            if self.stderr.trim().is_empty() {
                String::new()
            } else {
                format!(" | {}", first(&self.stderr))
            }
        )
    }
}

struct Run {
    options: Options,
    cache: PathBuf,
    begin: Instant,
    scene: usize,
    checks: Vec<Check>,
    commands: Vec<CommandOutput>,
    samples: Vec<(usize, String, Samples)>,
    screenshots: Vec<String>,
}

impl Run {
    fn check(&mut self, name: &str, pass: bool, detail: impl Into<String>) {
        self.record(name, if pass { Status::Pass } else { Status::Fail }, detail);
    }

    fn record(&mut self, name: &str, status: Status, detail: impl Into<String>) {
        let detail = detail.into();
        println!("[{}] S{} {name} — {detail}", status.label(), self.scene);
        self.checks.push(Check {
            scene: self.scene,
            name: name.into(),
            status,
            detail,
        });
    }

    fn cli(&mut self, args: &[&str]) -> Result<&CommandOutput> {
        let start = Instant::now();
        let mut command = Command::new(&self.options.cli);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("TEMP", &self.cache)
            .env("TMP", &self.cache)
            .env_remove("TUKA_COMPUTER_OVERLAY_ADDR");
        let mut child = ChildGuard::spawn(&mut command)?;
        let read = |mut pipe: Box<dyn Read + Send>| {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                pipe.read_to_end(&mut bytes)?;
                Ok::<_, io::Error>(String::from_utf8_lossy(&bytes).replace("\r\n", "\n"))
            })
        };
        let stdout = read(Box::new(child.0.stdout.take().ok_or("missing CLI stdout")?));
        let stderr = read(Box::new(child.0.stderr.take().ok_or("missing CLI stderr")?));
        let status = child.wait(COMMAND_TIMEOUT)?;
        if status.is_none() {
            child.stop();
        }
        self.commands.push(CommandOutput {
            scene: self.scene,
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            exit_code: status.and_then(|status| status.code()),
            timed_out: status.is_none(),
            elapsed_ms: start.elapsed().as_millis(),
            stdout: stdout.join().map_err(|_| "CLI stdout reader panicked")??,
            stderr: stderr.join().map_err(|_| "CLI stderr reader panicked")??,
        });
        Ok(self.commands.last().expect("just recorded CLI output"))
    }

    fn target_cli(
        &mut self,
        verb: &str,
        target: &Fixture,
        args: &[&str],
    ) -> Result<&CommandOutput> {
        let id = target.window.to_string();
        let mut command = vec![verb, "--window", &id];
        command.extend_from_slice(args);
        self.cli(&command)
    }

    fn step(&self, desktop: &Desktop, name: &str, monitor: Option<&Monitor>) -> Result<()> {
        if let Some(monitor) = monitor {
            monitor.step(name);
        }
        if self.options.demo {
            let text = format!("Scene {}  |  {name}", self.scene);
            desktop
                .target
                .send(json!({"cmd": "set_banner", "text": text}))?;
            desktop
                .cover
                .send(json!({"cmd": "set_banner", "text": text}))?;
            thread::sleep(Duration::from_millis(400));
        }
        Ok(())
    }

    fn capture(&mut self, target: &Fixture, name: &str, annotate: bool) -> Result<bool> {
        let path = self.options.output.join(name);
        if path.exists() {
            fs::remove_file(&path)?;
        }
        let path_arg = path.to_str().ok_or("screenshot path is not UTF-8")?;
        let mut args = vec!["--grid", "--out", path_arg];
        if annotate {
            args.push("--annotate");
        }
        let output = self.target_cli("screenshot", target, &args)?;
        let flags = output.ok("ok screenshot ")
            && output.stdout.contains("grid=true")
            && (!annotate || output.stdout.contains("annotated=true"));
        let detail = output.detail();
        let decoded = (|| -> Result<_> {
            let mut reader = png::Decoder::new(BufReader::new(File::open(&path)?)).read_info()?;
            let mut pixels = vec![0; reader.output_buffer_size()];
            let image = reader.next_frame(&mut pixels)?;
            let channels = image.color_type.samples();
            let canvas_pixels = pixels[..image.buffer_size()]
                .chunks_exact(channels)
                .filter(|pixel| pixel.starts_with(&[0x59, 0x3d, 0x4b]))
                .count();
            Ok((image.width, image.height, canvas_pixels))
        })();
        if decoded.is_ok() {
            self.screenshots.push(name.to_owned());
        }
        let valid =
            flags && matches!(decoded, Ok((w, h, pixels)) if w > 0 && h > 0 && pixels >= 100);
        self.check(
            if annotate {
                "annotated and gridded target PNG"
            } else {
                "gridded target PNG"
            },
            valid,
            format!("{detail} | decoded (width, height, Canvas color pixels)={decoded:?}"),
        );
        Ok(valid)
    }

    fn invariants(&mut self, name: &str, monitor: &mut Monitor, cover: bool, overlay: bool) {
        let samples = monitor.finish();
        self.check(
            "zero target foreground steals",
            samples.total > 0 && samples.target_foreground == 0,
            format!(
                "samples={} steals={} first={:?}",
                samples.total, samples.target_foreground, samples.first_foreground_violation
            ),
        );
        if monitor.anchor_held {
            self.check(
                "zero anchor focus losses",
                samples.anchor_losses == 0,
                format!(
                    "loss samples={} first={:?}",
                    samples.anchor_losses, samples.first_foreground_violation
                ),
            );
        } else {
            self.record(
                "anchor focus preservation",
                Status::Skip,
                "Windows did not grant anchor foreground at the start",
            );
        }
        if cover {
            self.check(
                "zero cross-process cover Z-order violations",
                samples.total > 0 && samples.cover_violations == 0 && samples.order_errors == 0,
                format!(
                    "violations={} order_errors={} first={:?}",
                    samples.cover_violations, samples.order_errors, samples.first_cover_violation
                ),
            );
        }
        if overlay {
            self.check(
                "zero overlay foreground steals",
                samples.total > 0 && samples.overlay_foreground == 0,
                format!(
                    "steal samples={} first={:?}",
                    samples.overlay_foreground, samples.first_foreground_violation
                ),
            );
        }
        if cover || overlay {
            if monitor.start_cursor.is_none() || samples.cursor_unavailable == samples.total {
                self.record(
                    "physical cursor preservation",
                    Status::Skip,
                    "GetCursorPos was unavailable",
                );
            } else {
                self.check(
                    "zero physical cursor moves",
                    samples.cursor_moves == 0 && samples.cursor_unavailable == 0,
                    format!(
                        "move samples={} missing={} first={:?}",
                        samples.cursor_moves,
                        samples.cursor_unavailable,
                        samples.first_cursor_violation
                    ),
                );
            }
        }
        self.record(
            "desktop sampler",
            Status::Info,
            format!(
                "{name}, {} samples, requested interval 15 ms, largest sample gap {:.2} ms",
                samples.total, samples.max_gap_ms
            ),
        );
        self.samples.push((self.scene, name.into(), samples));
    }
}

struct Desktop {
    target: Fixture,
    cover: Fixture,
    anchor: Fixture,
    target_geometry: [i32; 4],
}

impl Desktop {
    fn spawn(path: &Path) -> Result<Self> {
        let mut work = RECT::default();
        unsafe {
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut work as *mut RECT).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )?
        };
        let (width, height) = (work.right - work.left, work.bottom - work.top);
        if width < 640 || height < 440 {
            return Err(format!(
                "desktop work area is too small for the test layout ({width}x{height})"
            )
            .into());
        }
        let scale = |dips| dips * unsafe { GetDpiForSystem() }.max(96) as i32 / 96;
        let geometry = [
            work.left + 16,
            work.top + 16,
            (width * 72 / 100).max(560).min(scale(840)),
            (height - 32).min(scale(610)),
        ];
        let anchor_width = (width / 2 - 18).min(scale(380));
        let anchor_rect = [
            work.right - anchor_width - 16,
            work.top + 70,
            anchor_width,
            (height - 96).min(scale(230)),
        ];
        let anchor = Fixture::spawn(
            path,
            "anchor",
            "normal",
            "Tuka WinCtl Foreground Anchor",
            anchor_rect,
        )?;
        let target = Fixture::spawn(path, "target", "normal", "Tuka WinCtl Test App", geometry)?;
        let cover = Fixture::spawn(
            path,
            "cover",
            "normal",
            "Tuka WinCtl Occluding Cover",
            geometry,
        )?;
        Ok(Self {
            target,
            cover,
            anchor,
            target_geometry: geometry,
        })
    }

    fn focus_anchor(&self) -> Result<bool> {
        let _ = unsafe { AllowSetForegroundWindow(self.anchor.pid) };
        self.anchor.command("focus")?;
        Ok(poll(Duration::from_millis(350), || {
            (foreground() == self.anchor.window).then_some(())
        })
        .is_some())
    }

    fn occlude(&self) -> Result<()> {
        let rect = self.target.state()?["window_rect"].clone();
        self.cover.send(json!({
            "cmd": "cover", "left": rect["left"], "top": rect["top"],
            "width": rect["width"], "height": rect["height"], "target_hwnd": self.target.window
        }))?;
        Ok(())
    }

    fn reset(&self) -> Result<()> {
        self.cover.command("hide")?;
        self.target.command("restore_normal")?;
        let state = self.target.state()?;
        if state["hwnd"] != self.target.window || !shown(&state) {
            return Err(format!(
                "fixture could not restore its original main window: {}",
                state_summary(&state)
            )
            .into());
        }
        self.target.command("reset")?;
        Ok(())
    }
}

fn shown(state: &Value) -> bool {
    state["visible"] == true && state["iconic"] == false && state["on_monitor"] == true
}

fn state_summary(state: &Value) -> String {
    format!(
        "hwnd={} visible={} iconic={} on_monitor={} foreground={} tray_added={} tray_revealed={} shell_taskbar_hwnd={}",
        state["hwnd"],
        state["visible"],
        state["iconic"],
        state["on_monitor"],
        state["foreground_hwnd"],
        state["tray_icon_added"],
        state["tray_revealed"],
        state["shell_taskbar_hwnd"]
    )
}

fn point(state: &Value, control: &str) -> Result<[String; 2]> {
    let coord = &state["control_rects"][control]["logical_center"];
    let x = coord[0]
        .as_f64()
        .ok_or_else(|| format!("missing logical X for {control}"))?;
    let y = coord[1]
        .as_f64()
        .ok_or_else(|| format!("missing logical Y for {control}"))?;
    Ok([x.to_string(), y.to_string()])
}

fn node_ref(snapshot: &str, matches: impl Fn(&str) -> bool) -> Option<String> {
    snapshot.lines().find_map(|line| {
        let reference = line.split_whitespace().next()?;
        let digits = reference.strip_prefix("@e")?;
        (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && matches(line))
            .then(|| reference.to_owned())
    })
}

fn count(state: &Value, button: &str) -> u64 {
    state["button_counts"][button]
        .as_u64()
        .expect("fixture reports native button count")
}

impl Run {
    fn scene_one(&mut self, desktop: &Desktop) -> Result<()> {
        desktop.reset()?;
        let anchor = desktop.focus_anchor()?;
        desktop.occlude()?;
        let target = desktop.target.state()?;
        let cover = desktop.cover.state()?;
        let occluded = shown(&target)
            && shown(&cover)
            && target["window_rect"] == cover["window_rect"]
            && desktop.target.pid != desktop.cover.pid
            && ahead(
                &window_order()?,
                desktop.cover.window,
                desktop.target.window,
            );
        self.check(
            "separate cover fully occludes target",
            occluded,
            format!(
                "anchor_foreground={anchor} target={} cover={}",
                target["window_rect"], cover["window_rect"]
            ),
        );
        if !occluded {
            return Err("could not establish occlusion".into());
        }
        if anchor && foreground() != desktop.anchor.window {
            self.check(
                "cover placement preserves anchor focus",
                false,
                format!("foreground HWND {}", foreground()),
            );
        }
        let mut monitor = Monitor::start(
            desktop.target.window,
            desktop.anchor.window,
            Some(desktop.cover.window),
        );
        let result = self.background_actions(desktop, &monitor, &target);
        self.invariants("entire occluded scene", &mut monitor, true, false);
        desktop.cover.command("hide")?;
        if self.options.demo {
            self.step(desktop, "Background results on the test controls", None)?;
        }
        result
    }

    fn background_actions(
        &mut self,
        desktop: &Desktop,
        monitor: &Monitor,
        geometry: &Value,
    ) -> Result<()> {
        let f = &desktop.target;
        self.step(desktop, "Doctor and window discovery", Some(monitor))?;
        let doctor = self.cli(&["doctor"])?;
        let (ok, detail) = (doctor.ok("ok doctor"), doctor.detail());
        self.check("doctor", ok, detail);
        let pid = f.pid.to_string();
        let windows = self.cli(&["windows", "--pid", &pid])?;
        let (ok, detail) = (
            windows.ok("# ")
                && windows
                    .stdout
                    .lines()
                    .any(|line| line.starts_with(&format!("wid={} pid={pid} ", f.window))),
            windows.stdout.trim().to_owned(),
        );
        self.check("windows discovers the occluded target", ok, detail);

        // Annotated capture also populates the CLI snapshot cache. Take the interactive
        // snapshot afterward so reference clicks use the same node numbering as the report.
        self.step(
            desktop,
            "Annotated screenshot behind the cover",
            Some(monitor),
        )?;
        if !self.capture(f, "scene-1-occluded-annotated.png", true)? {
            self.capture(f, "scene-1-occluded-grid.png", false)?;
        }

        self.step(desktop, "Interactive UI Automation snapshot", Some(monitor))?;
        let snapshot = self.target_cli("snapshot", f, &["--interactive", "--bounds"])?;
        let refs = [
            node_ref(&snapshot.stdout, |line| {
                line.contains(" button \"Run Action\"")
            }),
            node_ref(&snapshot.stdout, |line| {
                line.contains(" checkbox \"Enable Option\"")
            }),
            node_ref(&snapshot.stdout, |line| {
                line.contains(" button \"Corner TL\"")
            }),
            node_ref(&snapshot.stdout, |line| {
                line.contains(" textfield") || line.contains(" textarea")
            }),
        ];
        let (ok, detail) = (
            snapshot.ok(&format!("# wid={} ", f.window))
                && refs.iter().all(Option::is_some)
                && snapshot.stdout.lines().any(|line| {
                    line.contains("\"Run Action\"") && line.contains(" [") && line.contains('x')
                }),
            format!(
                "{} | button, checkbox, corner and edit refs={refs:?}",
                snapshot.detail()
            ),
        );
        self.check(
            "snapshot --interactive --bounds exposes controls and bounds",
            ok,
            detail,
        );
        let query = self.target_cli(
            "snapshot",
            f,
            &["--interactive", "--bounds", "--query", "Run Action"],
        )?;
        let nodes: Vec<_> = query
            .stdout
            .lines()
            .filter(|line| line.trim_start().starts_with("@e"))
            .collect();
        let (ok, detail) = (
            query.ok("# ")
                && query.stdout.contains("query=\"Run Action\"")
                && nodes.len() == 1
                && nodes[0].contains("\"Run Action\""),
            format!("{} | nodes={nodes:?}", query.detail()),
        );
        self.check("snapshot --query filters to Run Action", ok, detail);

        for (name, button, reference, args, mode) in [
            (
                "L1 button reference click",
                "run_action",
                &refs[0],
                &[][..],
                "ok click [ax]",
            ),
            (
                "L1 checkbox reference click",
                "checkbox",
                &refs[1],
                &[][..],
                "ok click [ax]",
            ),
            (
                "L2 background reference click",
                "corner_tl",
                &refs[2],
                &["--mode", "background"][..],
                "ok click [pid_event]",
            ),
        ] {
            let Some(reference) = reference.as_deref() else {
                self.record(
                    name,
                    Status::Skip,
                    "required snapshot reference was missing",
                );
                continue;
            };
            self.step(desktop, name, Some(monitor))?;
            let before = f.state()?;
            let mut click = vec![reference];
            click.extend_from_slice(args);
            let output = self.target_cli("click", f, &click)?;
            let (ok, detail) = (output.ok(mode), output.detail());
            let after = f.state()?;
            let (changed, observation) = if button == "checkbox" {
                (
                    before["checkbox_checked"] == false && after["checkbox_checked"] == true,
                    format!(
                        "checked {} -> {}",
                        before["checkbox_checked"], after["checkbox_checked"]
                    ),
                )
            } else {
                let (a, b) = (count(&before, button), count(&after, button));
                (b == a + 1, format!("{button} count {a} -> {b}"))
            };
            self.check(name, ok && changed, format!("{detail} | {observation}"));
        }

        {
            let button = "corner_br";
            let name = "L1.5 coordinate click on Corner BR";
            self.step(desktop, name, Some(monitor))?;
            let [x, y] = point(geometry, button)?;
            let before = count(&f.state()?, button);
            let output = self.target_cli("click", f, &[&x, &y])?;
            let (ok, detail) = (
                output.ok("ok click [ax]") && output.stdout.contains("UIA Press rel"),
                output.detail(),
            );
            let after = count(&f.state()?, button);
            self.check(
                name,
                ok && after == before + 1,
                format!("{detail} | count {before} -> {after}"),
            );
        }

        let [x, y] = point(geometry, "canvas")?;
        for (name, flags, expected) in [
            ("Canvas single click", &[][..], [1, 0, 0]),
            ("Canvas double click", &["--double"][..], [2, 1, 0]),
            ("Canvas right click", &["--right"][..], [0, 0, 1]),
        ] {
            f.command("reset")?;
            self.step(desktop, name, Some(monitor))?;
            let mut click = vec![x.as_str(), y.as_str(), "--mode", "background"];
            click.extend_from_slice(flags);
            let output = self.target_cli("click", f, &click)?;
            let (ok, detail) = (output.ok("ok click [pid_event]"), output.detail());
            let state = f.state()?;
            let observed = [
                "canvas_clicks",
                "canvas_double_clicks",
                "canvas_right_clicks",
            ]
            .map(|key| state[key].as_u64().unwrap_or(u64::MAX));
            self.check(
                name,
                ok && observed == expected,
                format!("{detail} | single-down/double/right={observed:?}, expected {expected:?}"),
            );
        }

        let directions = [
            ("up", 120, [0, 120]),
            ("down", 240, [0, -240]),
            ("left", 37, [-37, 0]),
            ("right", 165, [165, 0]),
        ];
        for pane in QUADRANTS {
            let [x, y] = point(geometry, pane)?;
            for (direction, amount, delta) in directions {
                let name = format!("scroll {pane} {direction} {amount}");
                self.step(desktop, &name, Some(monitor))?;
                let before = f.state()?;
                let amount = amount.to_string();
                let output = self.target_cli(
                    "scroll",
                    f,
                    &[
                        &x,
                        &y,
                        "--direction",
                        direction,
                        "--amount",
                        &amount,
                        "--mode",
                        "background",
                    ],
                )?;
                let (ok, detail) = (output.ok("ok scroll [pid_event]"), output.detail());
                let after = f.state()?;
                let actual = QUADRANTS.map(|name| {
                    [0, 1].map(|axis| {
                        after["quadrant_deltas"][name][axis]
                            .as_i64()
                            .expect("reported total")
                            - before["quadrant_deltas"][name][axis]
                                .as_i64()
                                .expect("reported total")
                    })
                });
                let expected = QUADRANTS.map(|name| if name == pane { delta } else { [0, 0] });
                let stray = after["other_wheel_events"]
                    .as_u64()
                    .expect("reported event count")
                    - before["other_wheel_events"]
                        .as_u64()
                        .expect("reported event count");
                self.check(&name, ok && actual == expected && stray == 0,
                    format!("{detail} | TL/TR/BL/BR deltas {actual:?}, expected {expected:?}, stray wheel events={stray}"));
            }
        }

        self.step(desktop, "Native ListBox background scroll", Some(monitor))?;
        let [x, y] = point(geometry, "list")?;
        let before = f.state()?["list_top_index"]
            .as_i64()
            .ok_or("missing ListBox top index")?;
        let scroll = self.target_cli(
            "scroll",
            f,
            &[
                &x,
                &y,
                "--direction",
                "down",
                "--amount",
                "360",
                "--mode",
                "background",
            ],
        )?;
        let (ok, detail) = (scroll.ok("ok scroll [pid_event]"), scroll.detail());
        let after = f.state()?["list_top_index"]
            .as_i64()
            .ok_or("missing ListBox top index")?;
        self.check(
            "native ListBox scrolls while occluded",
            ok && after > before,
            format!("{detail} | ListBox top {before} -> {after}"),
        );

        self.step(
            desktop,
            "Fill the native EDIT and inspect snapshot diff",
            Some(monitor),
        )?;
        let baseline = self.target_cli("snapshot", f, &["--interactive", "--bounds"])?;
        let edit = node_ref(&baseline.stdout, |line| {
            line.contains(" textfield") || line.contains(" textarea")
        });
        if let Some(reference) = edit.as_deref().filter(|_| baseline.ok("# ")) {
            let output = self.target_cli("fill", f, &[reference, "Filled by UIA"])?;
            let (ok, detail) = (output.ok("ok fill [ax]"), output.detail());
            let diff = self.target_cli("snapshot", f, &["--interactive", "--bounds", "--diff"])?;
            let diff_report = (
                diff.ok("# ")
                    && diff.stdout.contains(" | diff: ")
                    && diff.stdout.lines().any(|line| {
                        line.starts_with('~') && line.contains("Filled by UIA")
                    }),
                format!(
                    "{} | edit diff={:?}",
                    diff.detail(),
                    diff.stdout
                        .lines()
                        .find(|line| line.starts_with('~') && line.contains("textfield"))
                ),
            );
            let text = f.state()?["edit_text"].clone();
            self.check(
                "L1 fill changes native EDIT",
                ok && text == "Filled by UIA",
                format!("{detail} | live edit={text}"),
            );
            self.check(
                "snapshot --diff reports changed EDIT value",
                diff_report.0,
                diff_report.1,
            );
        } else {
            let detail = baseline.detail();
            self.check(
                "fill and EDIT snapshot diff",
                false,
                format!("EDIT reference was missing from the baseline | {detail}"),
            );
        }

        self.step(desktop, "Background Unicode type and key", Some(monitor))?;
        let state = f.state()?;
        let [x, y] = point(&state, "canvas")?;
        let click = self.target_cli("click", f, &[&x, &y, "--mode", "background"])?;
        let (ok, detail) = (click.ok("ok click [pid_event]"), click.detail());
        let before = f.state()?;
        self.check(
            "Canvas receives a background click before keyboard input",
            ok && state["canvas_clicks"]
                .as_u64()
                .is_some_and(|count| before["canvas_clicks"] == count + 1),
            detail,
        );
        let typed = self.target_cli("type", f, &["文字", "--mode", "background"])?;
        let (ok, detail) = (typed.ok("ok type [pid_event]"), typed.detail());
        let after = f.state()?;
        let expected = format!(
            "{}文字",
            before["canvas_chars"].as_str().unwrap_or_default()
        );
        self.check(
            "type delivers exact Unicode to the Canvas keyboard surface",
            ok && after["canvas_chars"] == expected && after["edit_text"] == before["edit_text"],
            format!(
                "{detail} | Canvas chars={} EDIT={}",
                after["canvas_chars"], after["edit_text"]
            ),
        );
        let count_before = after["canvas_keys"]
            .as_array()
            .ok_or("missing Canvas keys")?
            .len();
        let key = self.target_cli("key", f, &["f6", "--mode", "background"])?;
        let (ok, detail) = (key.ok("ok key [pid_event]"), key.detail());
        let state = f.state()?;
        let observed = state["canvas_keys"]
            .as_array()
            .ok_or("missing Canvas keys")?;
        self.check(
            "key delivers exactly one F6 keydown to Canvas",
            ok && observed.get(count_before..) == Some(&[json!(0x75)]),
            format!("{detail} | Canvas keydowns={observed:?}"),
        );
        Ok(())
    }

    fn scene_two(&mut self, desktop: &Desktop) -> Result<()> {
        let f = &desktop.target;
        desktop.reset()?;
        let _ = desktop.focus_anchor()?;
        let [x, y] = point(&f.state()?, "run_action")?;
        let desktop_state = f.state()?;
        let registration = "normal target registered a real tray icon";
        if desktop_state["shell_taskbar_hwnd"] == 0 {
            self.record(registration, Status::Skip, NO_TASKBAR);
        } else {
            self.check(
                registration,
                desktop_state["tray_icon_added"] == true,
                state_summary(&desktop_state),
            );
        }
        for (label, transition, code) in [
            ("2a minimized", "minimize", "window_minimized"),
            ("2b hidden to tray", "hide_to_tray", "window_hidden"),
            ("2d offscreen", "move_offscreen", "window_offscreen"),
        ] {
            if transition == "move_offscreen" {
                if let Err(error) = self.tray_only(desktop) {
                    self.check(
                        "2c zero-window tray scenario completed",
                        false,
                        error.to_string(),
                    );
                }
            }
            desktop.reset()?;
            let _ = desktop.focus_anchor()?;
            self.step(desktop, label, None)?;
            f.command(transition)?;
            let before = f.state()?;
            let condition = match transition {
                "minimize" => before["iconic"] == true,
                "hide_to_tray" => before["visible"] == false,
                _ => {
                    before["visible"] == true
                        && before["on_monitor"] == false
                        && before["iconic"] == false
                }
            };
            self.check(
                &format!("{label} precondition"),
                condition,
                state_summary(&before),
            );
            if transition == "hide_to_tray" {
                let output = self.cli(&["windows", "--pid", &f.pid.to_string()])?;
                let (ok, detail) = (
                    output.ok("# ")
                        && output.stdout.lines().any(|line| {
                            line.starts_with(&format!("pid={} ", f.pid))
                                && line.ends_with("[tray] [hidden] [no-window]")
                        }),
                    output.stdout.trim().to_owned(),
                );
                self.check("2b windows lists tray, hidden and no-window", ok, detail);
            }
            let rejected = self.target_cli("click", f, &[&x, &y])?;
            let (ok, detail) = (rejected.error(code), rejected.detail());
            let after = f.state()?;
            self.check(
                &format!("{label} click rejected as {code}"),
                condition && ok && before["button_counts"] == after["button_counts"],
                detail,
            );
            let id = f.window.to_string();
            self.quiet_show(
                desktop,
                &format!("{label} show --window"),
                &["show", "--window", &id],
                condition,
            )?;
            if transition == "move_offscreen" {
                let after_show = f.state()?;
                self.check(
                    "2d restored window fits inside the monitor work area",
                    after_show["in_work_area"] == true,
                    format!("restored rectangle {}", after_show["window_rect"]),
                );
            }
            if transition == "hide_to_tray" {
                f.command("hide_to_tray")?;
                let hidden = f.state()?;
                let app_name = self
                    .options
                    .app
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .ok_or("fixture executable has no name")?
                    .to_owned();
                self.quiet_show(
                    desktop,
                    "2b hidden to tray show --app",
                    &["show", "--app", &app_name, "--pid", &f.pid.to_string()],
                    hidden["visible"] == false,
                )?;
            }
        }
        Ok(())
    }

    fn quiet_show(
        &mut self,
        desktop: &Desktop,
        name: &str,
        command: &[&str],
        precondition: bool,
    ) -> Result<()> {
        let mut monitor = Monitor::start(desktop.target.window, desktop.anchor.window, None);
        monitor.step(name);
        let output = self.cli(command)?;
        let (ok, detail) = (
            output.ok("ok show ") && output.stdout.contains(": visible"),
            output.detail(),
        );
        let after = desktop.target.state()?;
        let samples = monitor.finish();
        let quiet = samples.target_foreground == 0;
        self.check(
            name,
            precondition && ok && shown(&after) && quiet,
            format!(
                "{detail} | {} | target foreground samples={}",
                state_summary(&after),
                samples.target_foreground
            ),
        );
        if monitor.anchor_held {
            let still_behind = ahead(
                &window_order()?,
                desktop.anchor.window,
                desktop.target.window,
            );
            self.check(
                &format!("{name} preserves anchor and places target behind it"),
                samples.anchor_losses == 0 && foreground() == desktop.anchor.window && still_behind,
                format!(
                    "anchor loss samples={}, anchor above target={still_behind}",
                    samples.anchor_losses
                ),
            );
        } else {
            self.record(
                &format!("{name} preserves anchor focus"),
                Status::Skip,
                "Windows did not grant anchor foreground",
            );
        }
        self.samples.push((self.scene, name.into(), samples));
        Ok(())
    }

    fn tray_only(&mut self, desktop: &Desktop) -> Result<()> {
        self.step(desktop, "2c Genuine zero-window tray process", None)?;
        let mut tray = Fixture::spawn(
            &self.options.app,
            "target",
            "tray-only",
            "Tuka WinCtl TrayOnly",
            desktop.target_geometry,
        )?;
        let before = tray.state()?;
        let zero_window = before["hwnd"] == 0 && tray.window == 0 && before["visible"] == false;
        self.check(
            "2c zero main HWND at startup",
            zero_window,
            state_summary(&before),
        );
        let registration = "2c Shell_NotifyIconW registered a genuine tray icon";
        let reveal = "2c show --pid reports visible";
        let callback = "2c tray callback dynamically creates and shows the main window";
        let has_taskbar = before["shell_taskbar_hwnd"] != 0;
        let real_tray = before["tray_icon_added"] == true;
        if has_taskbar {
            self.check(registration, real_tray, state_summary(&before));
        } else {
            self.record(registration, Status::Skip, NO_TASKBAR);
        }
        let pid = tray.pid.to_string();
        let list = self.cli(&["windows", "--pid", &pid])?;
        let (ok, detail) = (
            list.ok("# ")
                && list.stdout.lines().any(|line| {
                    line.starts_with(&format!("pid={pid} ")) && line.ends_with("[tray] [no-window]")
                }),
            list.stdout.trim().to_owned(),
        );
        self.check(
            "2c windows discovers the zero-window tray process",
            zero_window && ok,
            detail,
        );
        for filter in ["Tuka WinCtl TrayOnly", "win_ctl_test_app"] {
            let list = self.cli(&["windows", "--app", filter])?;
            let ok = list.ok("# ") && list.stdout.lines().any(|line| {
                line.starts_with(&format!("pid={pid} ")) && line.ends_with("[tray] [no-window]")
            });
            let detail = list.detail();
            self.check(
                &format!("2c windows --app {filter:?} discovers the tray process"),
                ok,
                detail,
            );
        }
        if has_taskbar {
            let show = self.cli(&["show", "--pid", &pid])?;
            let (ok, detail) = (
                show.ok("ok show ") && show.stdout.contains(": visible"),
                show.detail(),
            );
            self.check(reveal, zero_window && ok, detail);
            let after = tray.state()?;
            let id = after["hwnd"].as_u64().unwrap_or_default();
            self.check(
                callback,
                zero_window
                    && real_tray
                    && id != 0
                    && window_pid(id) == tray.pid
                    && shown(&after)
                    && after["tray_revealed"] == true,
                state_summary(&after),
            );
        } else {
            self.record(reveal, Status::Skip, NO_TASKBAR);
            self.record(callback, Status::Skip, NO_TASKBAR);
        }
        let exit = tray.close()?;
        self.check(
            "2c tray process exits gracefully",
            exit.is_some_and(|status| status.success()),
            format!("exit={exit:?}"),
        );
        Ok(())
    }

    fn scene_three(&mut self, desktop: &Desktop) -> Result<()> {
        desktop.reset()?;
        let f = &desktop.target;
        let [bx, by] = point(&f.state()?, "run_action")?;
        let [lx, ly] = point(&f.state()?, "list")?;
        for (verb, name, args) in [
            (
                "click",
                "L3 activated click",
                vec![bx.as_str(), by.as_str(), "--mode", "activate"],
            ),
            (
                "scroll",
                "L3 activated ListBox scroll",
                vec![
                    lx.as_str(),
                    ly.as_str(),
                    "--direction",
                    "down",
                    "--amount",
                    "240",
                    "--mode",
                    "activate",
                ],
            ),
            (
                "click",
                "L3 activated click --no-restore-focus",
                vec![
                    bx.as_str(),
                    by.as_str(),
                    "--mode",
                    "activate",
                    "--no-restore-focus",
                ],
            ),
        ] {
            self.step(desktop, name, None)?;
            let anchor_foreground = desktop.focus_anchor()?;
            let state = f.state()?;
            if !shown(&state)
                || state["hwnd"] != f.window
                || window_pid(f.window) != f.pid
                || unsafe { IsWindowVisible(hwnd(desktop.cover.window)) }.as_bool()
            {
                return Err(format!(
                    "physical input precondition failed: {}",
                    state_summary(&state)
                )
                .into());
            }
            let anchor_window = desktop.anchor.window;
            let before_front = foreground();
            let before_cursor = cursor();
            let before_count = count(&state, "run_action");
            let before_top = state["list_top_index"]
                .as_i64()
                .ok_or("missing ListBox top index")?;
            let output = self.target_cli(verb, f, &args)?;
            let prefix = format!("ok {verb} [activated]");
            let ok = output.ok(&prefix);
            let activation_failed = output.error("activation_failed");
            let metadata = output.stdout.clone();
            let detail = output.detail();
            let after_front = foreground();
            let after_cursor = cursor();
            let after = f.state()?;
            let (delivered, observation) = if verb == "click" {
                let count = count(&after, "run_action");
                (
                    count == before_count + 1,
                    format!("Run Action count {before_count} -> {count}"),
                )
            } else {
                let top = after["list_top_index"]
                    .as_i64()
                    .ok_or("missing ListBox top index")?;
                (
                    top > before_top,
                    format!("ListBox top {before_top} -> {top}"),
                )
            };
            if before_front == 0 && !anchor_foreground && state["shell_taskbar_hwnd"] == 0 {
                let unchanged = count(&after, "run_action") == before_count
                    && after["list_top_index"] == before_top;
                if activation_failed && after_front == 0 && unchanged {
                    self.record(
                        name,
                        Status::Skip,
                        format!("isolated desktop denied SetForegroundWindow | {detail} | {observation}"),
                    );
                } else {
                    self.check(
                        name,
                        false,
                        format!("expected activation_failed without input delivery | {detail} | {observation} | foreground {before_front} -> {after_front}"),
                    );
                }
                continue;
            }
            self.check(name, ok && delivered, format!("{detail} | {observation}"));
            if args.contains(&"--no-restore-focus") {
                if before_front == anchor_window {
                    let receipt = format!("previousPid={}", desktop.anchor.pid);
                    let previous_pid = metadata.split_whitespace().any(|word| word == receipt);
                    self.check(
                        "L3 no-restore keeps target foreground and emits anchor PID",
                        previous_pid
                            && after_front == f.window
                            && !metadata.contains("restoredFocus=true"),
                        format!(
                            "{detail} | foreground {before_front} -> {after_front}, expected {}",
                            f.window
                        ),
                    );
                    if previous_pid {
                        let pid = desktop.anchor.pid.to_string();
                        let restore = self.cli(&["restore-focus", "--pid", &pid])?;
                        let (ok, detail) = (
                            restore.ok(&format!("ok restore-focus pid={pid}")),
                            restore.detail(),
                        );
                        self.check(
                            "L3 explicit restore-focus returns foreground to anchor",
                            ok && foreground() == anchor_window,
                            format!(
                                "{detail} | foreground={} anchor={anchor_window}",
                                foreground()
                            ),
                        );
                    } else {
                        self.check(
                            "L3 explicit restore-focus",
                            false,
                            "controller did not emit the anchor PID",
                        );
                    }
                } else {
                    self.check(
                        "L3 no-restore PID and explicit restore-focus",
                        false,
                        format!("Windows did not grant anchor foreground (HWND {before_front})"),
                    );
                }
                continue;
            }
            let focus_name = format!("{name} restores focus");
            if before_front == anchor_window {
                self.check(&focus_name, metadata.contains("restoredFocus=true") && after_front == anchor_window,
                    format!("restoredFocus=true emitted={} | foreground {before_front} -> {after_front}",
                        metadata.contains("restoredFocus=true")));
            } else {
                self.check(
                    &focus_name,
                    false,
                    format!("Windows did not grant anchor foreground (HWND {before_front})"),
                );
            }
            let cursor_name = format!("{name} restores physical cursor within 2 px");
            match (before_cursor, after_cursor) {
                (Some([x0, y0]), Some([x1, y1])) => self.check(
                    &cursor_name,
                    x0.abs_diff(x1) <= 2 && y0.abs_diff(y1) <= 2,
                    format!("({x0}, {y0}) -> ({x1}, {y1})"),
                ),
                _ => self.check(&cursor_name, false, "GetCursorPos was unavailable"),
            }
        }
        self.capture(f, "scene-3-after-activation.png", false)?;
        Ok(())
    }

    fn scene_four(&mut self, desktop: &Desktop) -> Result<()> {
        desktop.reset()?;
        let _ = desktop.focus_anchor()?;
        self.step(desktop, "Starting the real overlay", None)?;
        let mut monitor = Monitor::start(desktop.target.window, desktop.anchor.window, None);
        let result = self.overlay_events(desktop, &monitor);
        self.invariants(
            "overlay startup, events and shutdown",
            &mut monitor,
            false,
            true,
        );
        result
    }

    fn overlay_events(&mut self, desktop: &Desktop, monitor: &Monitor) -> Result<()> {
        let mut child = ChildGuard::spawn(
            Command::new(&self.options.cli)
                .args(["overlay", "--idle-timeout", "10"])
                // The overlay accepts stdin events and exits on EOF even when UDP is in use.
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .env_remove("TUKA_COMPUTER_OVERLAY_ADDR"),
        )?;
        let pid = child.0.id();
        monitor.overlay_pid.store(pid, Ordering::Relaxed);
        let endpoint = loopback(&child.ready()?)?;
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        socket.connect(endpoint)?;
        let mut overlay = Overlay { child, socket };
        let observe = |wanted| {
            poll(Duration::from_millis(850), || {
                let order = window_order().ok()?;
                let mut windows = 0;
                let mut visible = 0;
                for id in order.into_iter().filter(|&id| window_pid(id) == pid) {
                    let window = hwnd(id);
                    let mut class = [0_u16; 64];
                    let len = unsafe { GetClassNameW(window, &mut class) } as usize;
                    if class[..len]
                        .iter()
                        .copied()
                        .eq("TukaVirtualCursorOverlayClass".encode_utf16())
                    {
                        windows += 1;
                        visible += usize::from(unsafe { IsWindowVisible(window) }.as_bool());
                    }
                }
                (windows == 2 && visible == wanted).then_some(())
            })
            .is_some()
        };
        let hidden = observe(0);
        self.check(
            "overlay READY with two initially hidden surfaces",
            hidden,
            format!("pid={pid} endpoint={endpoint}"),
        );
        let state = desktop.target.state()?;
        let center = &state["control_rects"]["canvas"]["screen_center"];
        let x = center[0].as_i64().ok_or("missing Canvas screen X")?;
        let y = center[1].as_i64().ok_or("missing Canvas screen Y")?;
        for (action, background, surfaces) in [
            ("click", true, 1),
            ("click", false, 2),
            ("scroll", true, 1),
            ("status", true, 1),
        ] {
            let name = format!("UDP {action} background={background}");
            self.step(desktop, &name, Some(monitor))?;
            overlay.send(&json!({"action": "hide"}))?;
            let hidden = observe(0);
            let mut event = json!({"action": action, "background": background, "x": x, "y": y, "app": "Tuka test fixture", "label": name});
            if !background {
                event["rect"] = json!({"x": x - 24, "y": y - 14, "w": 48, "h": 28});
            }
            overlay.send(&event)?;
            let rendered = observe(surfaces);
            self.check(&format!("{name} renders"), hidden && rendered, format!("reset hidden={hidden}, expected visible surfaces={surfaces}, observed={rendered}"));
            // Keep the last rendered event in the observation interval as well.
            thread::sleep(SAMPLE_INTERVAL * 3);
        }
        self.step(desktop, "Overlay quit", Some(monitor))?;
        overlay.send(&json!({"action": "quit"}))?;
        let exit = overlay.child.wait(Duration::from_secs(3))?;
        self.check(
            "overlay exits cleanly on UDP quit",
            exit.is_some_and(|status| status.success()),
            format!("exit={exit:?}"),
        );
        Ok(())
    }

    fn write_reports(&self) -> Result<bool> {
        let elapsed = self.begin.elapsed().as_secs_f64();
        let totals = |scene: Option<usize>| {
            [Status::Pass, Status::Fail, Status::Skip, Status::Info].map(|status| {
                self.checks
                    .iter()
                    .filter(|check| {
                        check.status == status && scene.is_none_or(|scene| scene == check.scene)
                    })
                    .count()
            })
        };
        let tally = |scene| {
            let [pass, fail, skip, info] = totals(scene);
            json!({"pass": pass, "fail": fail, "skip": skip, "info": info})
        };
        let scenes: Vec<_> = SCENES
            .iter()
            .enumerate()
            .map(|(i, name)| json!({"number": i + 1, "name": name, "totals": tally(Some(i + 1))}))
            .collect();
        let sample_reports: Vec<_> = self
            .samples
            .iter()
            .map(|(scene, name, samples)| json!({"scene": scene, "name": name, "samples": samples}))
            .collect();
        let summary = json!({
            "win_ctl": self.options.cli, "test_app": self.options.app, "demo": self.options.demo,
            "elapsed_seconds": elapsed, "totals": tally(None), "scenes": scenes, "checks": self.checks,
            "commands": self.commands, "monitors": sample_reports, "screenshots": self.screenshots,
        });
        let mut file = File::create(self.options.output.join("summary.json"))?;
        serde_json::to_writer_pretty(&mut file, &summary)?;
        writeln!(file)?;

        let mut report = format!(
            "# Windows desktop integration\n\nElapsed {elapsed:.2} seconds. Full CLI transcripts and monitor samples are in [summary.json](summary.json).\n\n"
        );
        let count_line = |[pass, fail, skip, info]: [usize; 4]| {
            format!("{pass} PASS · {fail} FAIL · {skip} SKIP · {info} INFO")
        };
        writeln!(report, "**{}**", count_line(totals(None)))?;
        for (scene, name) in std::iter::once((0, "Fixture setup and teardown"))
            .chain(SCENES.iter().enumerate().map(|(i, &name)| (i + 1, name)))
        {
            if !self.checks.iter().any(|check| check.scene == scene) {
                continue;
            }
            let heading = if scene == 0 {
                name.to_owned()
            } else {
                format!("Scene {scene} — {name}")
            };
            writeln!(
                report,
                "\n## {heading}\n\n{}\n",
                count_line(totals(Some(scene)))
            )?;
            for check in self.checks.iter().filter(|check| check.scene == scene) {
                let detail = check.detail.replace('\n', " / ").replace('\r', "");
                writeln!(
                    report,
                    "- **{}** {} — {}",
                    check.status.label(),
                    check.name,
                    detail
                )?;
            }
        }
        if !self.screenshots.is_empty() {
            writeln!(report, "\n## Screenshots\n")?;
            for name in &self.screenshots {
                writeln!(report, "- [{name}]({name})")?;
            }
        }
        let report_path = self.options.output.join("report.md");
        fs::write(&report_path, report)?;
        for (i, name) in SCENES.iter().enumerate() {
            println!(
                "Scene {} — {name} — {}",
                i + 1,
                count_line(totals(Some(i + 1)))
            );
        }
        let totals = totals(None);
        println!("{}\nReport {}", count_line(totals), report_path.display());
        Ok(totals[1] == 0)
    }
}

struct Overlay {
    child: ChildGuard,
    socket: UdpSocket,
}

impl Overlay {
    fn send(&self, event: &Value) -> io::Result<()> {
        let payload = event.to_string();
        if self.socket.send(payload.as_bytes())? != payload.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "incomplete overlay datagram",
            ));
        }
        Ok(())
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        if !matches!(self.child.0.try_wait(), Ok(Some(_))) {
            let _ = self.send(&json!({"action": "quit"}));
            let _ = self.child.wait(Duration::from_millis(500));
        }
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn main() -> Result<std::process::ExitCode> {
    let Some(options) = Options::parse()? else {
        return Ok(std::process::ExitCode::SUCCESS);
    };
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let cache = options
        .output
        .join(format!(".scratch-{}", std::process::id()));
    fs::create_dir(&cache)?;
    let _scratch = Scratch(cache.clone());
    let mut run = Run {
        options,
        cache,
        begin: Instant::now(),
        scene: 0,
        checks: Vec::new(),
        commands: Vec::new(),
        samples: Vec::new(),
        screenshots: Vec::new(),
    };
    match Desktop::spawn(&run.options.app) {
        Ok(mut desktop) => {
            run.record(
                "fixture processes ready",
                Status::Info,
                format!(
                    "anchor={} cover={} target={}",
                    desktop.anchor.pid, desktop.cover.pid, desktop.target.pid
                ),
            );
            let scenes = [
                Run::scene_one,
                Run::scene_two,
                Run::scene_three,
                Run::scene_four,
            ];
            for (i, scene) in scenes.into_iter().enumerate() {
                run.scene = i + 1;
                println!("\nScene {} — {}", run.scene, SCENES[i]);
                if let Err(error) = scene(&mut run, &desktop) {
                    run.check("scene completed", false, error.to_string());
                }
            }
            run.scene = 0;
            for (role, fixture) in [
                ("cover", &mut desktop.cover),
                ("target", &mut desktop.target),
                ("anchor", &mut desktop.anchor),
            ] {
                let exit = fixture.close();
                run.check(
                    &format!("{role} exits gracefully"),
                    matches!(&exit, Ok(Some(status)) if status.success()),
                    format!("{exit:?}"),
                );
            }
        }
        Err(error) => {
            run.check("fixture startup", false, error.to_string());
            for scene in 1..=SCENES.len() {
                run.scene = scene;
                run.record("scene blocked", Status::Skip, "fixture startup failed");
            }
        }
    }
    Ok(if run.write_reports()? {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    })
}
