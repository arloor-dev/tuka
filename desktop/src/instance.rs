use anyhow::{Context, Result};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Resolves the Tuka local data directory matching `daemon/cmd/tukad` precedence:
/// `TUKA_DATA_DIR` > `<config_dir>/tuka` > `~/.tuka` > `./data`.
pub fn resolve_data_dir() -> PathBuf {
    if let Ok(explicit) = std::env::var("TUKA_DATA_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(base) = dirs::config_dir() {
        return base.join("tuka");
    }
    if let Some(home) = dirs::home_dir() {
        return home.join(".tuka");
    }
    PathBuf::from("data")
}

/// Returns whether single-instance protection should be enforced for the current launch.
/// Skipped when connecting to an external daemon (`TUKA_DAEMON_URL`) or when explicitly
/// opted out via `TUKA_ALLOW_MULTI_INSTANCE=1`.
pub fn should_enforce_single_instance() -> bool {
    if std::env::var("TUKA_DAEMON_URL")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return false;
    }
    if std::env::var("TUKA_ALLOW_MULTI_INSTANCE")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    {
        return false;
    }
    true
}

pub enum InstanceLockOutcome {
    Acquired(SingleInstanceGuard),
    AlreadyRunning {
        existing_pid: Option<u32>,
        lock_path: PathBuf,
    },
}

/// Holds an OS-level exclusive lock on `<data_dir>/desktop.lock` for the
/// lifetime of the desktop process. Released automatically by the OS on normal exit
/// or crash.
pub struct SingleInstanceGuard {
    _file: File,
    lock_path: PathBuf,
}

impl SingleInstanceGuard {
    #[allow(dead_code)]
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }
}

pub fn acquire_for_data_dir(data_dir: &Path) -> Result<InstanceLockOutcome> {
    std::fs::create_dir_all(data_dir)
        .with_context(|| format!("create tuka data dir {}", data_dir.display()))?;
    let lock_path = data_dir.join("desktop.lock");
    let pid_path = data_dir.join("desktop.pid");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false) // Only replace the PID after acquiring the lock.
        .open(&lock_path)
        .with_context(|| format!("open instance lock {}", lock_path.display()))?;

    match file.try_lock() {
        Ok(()) => {
            let pid_text = format!("{}\n", std::process::id());
            let _ = file.set_len(0);
            let _ = file.seek(SeekFrom::Start(0));
            let _ = file.write_all(pid_text.as_bytes());
            let _ = file.flush();
            // Store PID in a separate unlocked file as well so Windows (where file locks
            // are mandatory and block reads from another handle) can still read the PID.
            let _ = std::fs::write(&pid_path, pid_text.as_bytes());
            Ok(InstanceLockOutcome::Acquired(SingleInstanceGuard {
                _file: file,
                lock_path,
            }))
        }
        Err(TryLockError::WouldBlock) => {
            let existing_pid =
                read_pid_from_path(&pid_path).or_else(|| read_pid_from_lock(&mut file));
            Ok(InstanceLockOutcome::AlreadyRunning {
                existing_pid,
                lock_path,
            })
        }
        Err(TryLockError::Error(err)) => {
            Err(err).with_context(|| format!("lock instance file {}", lock_path.display()))
        }
    }
}

fn read_pid_from_path(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()
}

fn read_pid_from_lock(file: &mut File) -> Option<u32> {
    let _ = file.seek(SeekFrom::Start(0));
    let mut buf = String::new();
    file.read_to_string(&mut buf).ok()?;
    buf.trim().parse::<u32>().ok()
}

/// Normalizes a `data_dir` path and derives a session-local Windows named event identifier
/// (`Local\TukaActivate-<fnv1a64>`) so separate `TUKA_DATA_DIR` instances remain isolated.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn activation_event_name(data_dir: &Path) -> String {
    let canonical = std::fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let raw = canonical.to_string_lossy();
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    let normalized = stripped
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("Local\\TukaActivate-{hash:016x}")
}

/// Keeps an OS-level wake-up listener active while this process holds the single-instance lock
/// so a second launch can ask the primary instance to open or restore its window even when no
/// top-level window currently exists (e.g. minimized/closed to tray or `--autostart`).
pub struct InstanceActivationListener {
    #[cfg(target_os = "windows")]
    inner: Option<windows_activation::ListenerState>,
}

impl Drop for InstanceActivationListener {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        if let Some(state) = self.inner.take() {
            state.shutdown();
        }
    }
}

/// Starts listening for activation signals from secondary launches targeting the same `data_dir`.
pub fn start_activation_listener<F>(
    data_dir: &Path,
    on_activate: F,
) -> Option<InstanceActivationListener>
where
    F: Fn() + Send + 'static,
{
    #[cfg(target_os = "windows")]
    {
        windows_activation::start_listener(data_dir, on_activate)
            .map(|state| InstanceActivationListener { inner: Some(state) })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (data_dir, on_activate);
        None
    }
}

/// Best-effort wakes an already-running Tuka instance for `data_dir` and brings it to the
/// foreground, even if its main window was destroyed while parked in the system tray.
pub fn activate_existing_instance_for_data_dir(
    data_dir: &Path,
    existing_pid: Option<u32>,
) -> bool {
    #[cfg(target_os = "windows")]
    {
        if let Some(pid) = existing_pid {
            windows_activation::allow_foreground(pid);
        }
        if windows_activation::signal_listener(data_dir) {
            return true;
        }
        existing_pid.map(activate_existing_instance).unwrap_or(false)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = data_dir;
        existing_pid.map(activate_existing_instance).unwrap_or(false)
    }
}

#[cfg(target_os = "windows")]
mod windows_activation {
    use super::activation_event_name;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::thread::JoinHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForMultipleObjects,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub struct ListenerState {
        wake_handle: usize,
        stop_handle: usize,
        thread: Option<JoinHandle<()>>,
    }

    impl ListenerState {
        pub fn shutdown(mut self) {
            unsafe {
                let _ = SetEvent(self.stop_handle as HANDLE);
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            unsafe {
                let _ = CloseHandle(self.wake_handle as HANDLE);
                let _ = CloseHandle(self.stop_handle as HANDLE);
            }
        }
    }

    pub fn start_listener<F>(data_dir: &Path, on_activate: F) -> Option<ListenerState>
    where
        F: Fn() + Send + 'static,
    {
        let event_name = activation_event_name(data_dir);
        let wide_name = to_wide_null(&event_name);
        let wake_handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide_name.as_ptr()) };
        if wake_handle.is_null() {
            tracing::warn!(
                event_name = %event_name,
                "failed to create Windows single-instance activation event"
            );
            return None;
        }
        let stop_handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if stop_handle.is_null() {
            unsafe {
                let _ = CloseHandle(wake_handle);
            }
            tracing::warn!("failed to create Windows activation listener stop event");
            return None;
        }

        let wake_raw = wake_handle as usize;
        let stop_raw = stop_handle as usize;
        let thread = match std::thread::Builder::new()
            .name("tuka-instance-activate".into())
            .spawn(move || {
                let handles = [stop_raw as HANDLE, wake_raw as HANDLE];
                loop {
                    let wait = unsafe {
                        WaitForMultipleObjects(
                            handles.len() as u32,
                            handles.as_ptr(),
                            0,
                            INFINITE,
                        )
                    };
                    if wait == WAIT_OBJECT_0 {
                        break;
                    }
                    if wait == WAIT_OBJECT_0 + 1 {
                        on_activate();
                        continue;
                    }
                    break;
                }
            }) {
            Ok(thread) => thread,
            Err(err) => {
                tracing::warn!(error = %err, "failed to spawn Windows activation listener thread");
                unsafe {
                    let _ = CloseHandle(wake_handle);
                    let _ = CloseHandle(stop_handle);
                }
                return None;
            }
        };

        Some(ListenerState {
            wake_handle: wake_raw,
            stop_handle: stop_raw,
            thread: Some(thread),
        })
    }

    pub fn allow_foreground(pid: u32) {
        unsafe {
            let _ = AllowSetForegroundWindow(pid);
        }
    }

    pub fn signal_listener(data_dir: &Path) -> bool {
        let event_name = activation_event_name(data_dir);
        let wide_name = to_wide_null(&event_name);
        let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, wide_name.as_ptr()) };
        if handle.is_null() {
            return false;
        }
        let signaled = unsafe { SetEvent(handle) != 0 };
        unsafe {
            let _ = CloseHandle(handle);
        }
        signaled
    }
}

/// Best-effort brings an already-running Tuka instance to the foreground on macOS.
#[cfg(target_os = "macos")]
pub fn activate_existing_instance(pid: u32) -> bool {
    use std::process::{Command, Stdio};
    let script = format!(
        "tell application \"System Events\" to tell (first process whose unix id is {pid})\n\
         set visible to true\n\
         set frontmost to true\n\
         end tell"
    );
    Command::new("osascript")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Best-effort brings an already-running Tuka instance (including one hidden in the
/// notification tray via `SW_HIDE`) to the foreground on Windows.
#[cfg(target_os = "windows")]
pub fn activate_existing_instance(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, EnumWindows, GW_OWNER, GetClassNameW, GetWindow,
        GetWindowThreadProcessId, IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    use windows_sys::core::BOOL;

    struct SearchState {
        target_pid: u32,
        found_hwnd: HWND,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam as *mut SearchState) };
        let mut window_pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut window_pid) };
        if window_pid == state.target_pid {
            let owner = unsafe { GetWindow(hwnd, GW_OWNER) };
            // GPUI's top-level window retains its class even when hidden in the tray.
            let mut class = [0u16; 64];
            let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
            if owner.is_null()
                && class[..len as usize]
                    .iter()
                    .copied()
                    .eq("Zed::Window".encode_utf16())
            {
                state.found_hwnd = hwnd;
                return 0; // stop enumeration
            }
        }
        1
    }

    let mut state = SearchState {
        target_pid: pid,
        found_hwnd: std::ptr::null_mut(),
    };
    unsafe {
        let _ = AllowSetForegroundWindow(pid);
        EnumWindows(Some(enum_proc), (&mut state as *mut SearchState) as LPARAM);
        if !state.found_hwnd.is_null() {
            ShowWindow(state.found_hwnd, SW_SHOW);
            if IsIconic(state.found_hwnd) != 0 {
                ShowWindow(state.found_hwnd, SW_RESTORE);
            }
            SetForegroundWindow(state.found_hwnd);
            return true;
        }
    }
    false
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn activate_existing_instance(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::RngCore;

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let mut bytes = [0u8; 6];
        rand::rng().fill_bytes(&mut bytes);
        let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        std::env::temp_dir().join(format!("{prefix}-{suffix}"))
    }

    #[test]
    fn acquire_blocks_second_instance_and_recovers_on_drop() {
        let dir = unique_temp_dir("tuka-instance-lock");
        let guard = match acquire_for_data_dir(&dir).expect("first acquire should succeed") {
            InstanceLockOutcome::Acquired(g) => g,
            InstanceLockOutcome::AlreadyRunning { .. } => {
                panic!("expected fresh lock to be acquired")
            }
        };
        assert_eq!(guard.lock_path(), dir.join("desktop.lock"));

        match acquire_for_data_dir(&dir).expect("second acquire should report already running") {
            InstanceLockOutcome::Acquired(_) => {
                panic!("expected second acquire to be rejected while lock is held")
            }
            InstanceLockOutcome::AlreadyRunning {
                existing_pid,
                lock_path,
            } => {
                assert_eq!(existing_pid, Some(std::process::id()));
                assert_eq!(lock_path, dir.join("desktop.lock"));
            }
        }

        drop(guard);

        match acquire_for_data_dir(&dir).expect("acquire after drop should succeed") {
            InstanceLockOutcome::Acquired(_) => {}
            InstanceLockOutcome::AlreadyRunning { .. } => {
                panic!("expected lock to be re-acquirable after drop")
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn activation_event_name_is_stable_across_path_variants() {
        let dir = unique_temp_dir("tuka-activate-name");
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let with_sep = PathBuf::from(format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR));
        assert_eq!(activation_event_name(&dir), activation_event_name(&with_sep));
        assert!(activation_event_name(&dir).starts_with("Local\\TukaActivate-"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_activation_listener_receives_cross_handle_signal_and_shuts_down_cleanly() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = unique_temp_dir("tuka-activate-ipc");
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let (tx, rx) = mpsc::channel();
        let listener = start_activation_listener(&dir, move || {
            let _ = tx.send(());
        })
        .expect("start Windows activation listener");

        assert!(
            activate_existing_instance_for_data_dir(&dir, Some(std::process::id())),
            "signaling active listener should succeed"
        );
        rx.recv_timeout(Duration::from_secs(2))
            .expect("listener should receive wake signal");

        drop(listener);
        assert!(
            !windows_activation::signal_listener(&dir),
            "closed activation event should no longer be signalable"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
