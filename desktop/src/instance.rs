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
}
