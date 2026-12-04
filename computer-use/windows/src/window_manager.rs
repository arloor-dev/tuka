use crate::models::{CtlError, CtlResult, RectDTO, WindowInfo, WindowSelector};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GW_OWNER, GetForegroundWindow, GetWindow, GetWindowLongW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::BOOL;

pub fn init_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn hwnd_from_id(window_id: u64) -> HWND {
    HWND(window_id as usize as *mut std::ffi::c_void)
}

pub fn id_from_hwnd(hwnd: HWND) -> u64 {
    hwnd.0 as usize as u64
}

pub fn window_dpi_scale(hwnd: HWND) -> f64 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        dpi as f64 / 96.0
    }
}

/// Returns the visible physical pixel rectangle of a window (preferring DWM extended
/// frame bounds which exclude Windows 10/11's invisible 7px resize drop-shadow).
pub fn physical_window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    if dwm_ok && rect.right > rect.left && rect.bottom > rect.top {
        return Some(rect);
    }
    let ok = unsafe { GetWindowRect(hwnd, &mut rect).is_ok() };
    if ok && rect.right > rect.left && rect.bottom > rect.top {
        Some(rect)
    } else {
        None
    }
}

pub fn raw_window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    let ok = unsafe { GetWindowRect(hwnd, &mut rect).is_ok() };
    if ok && rect.right > rect.left && rect.bottom > rect.top {
        Some(rect)
    } else {
        None
    }
}

pub fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
    };
    res.is_ok() && cloaked != 0
}

pub fn get_window_title(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    OsString::from_wide(&buf[..copied as usize])
        .to_string_lossy()
        .into_owned()
}

pub fn get_process_names(pid: u32) -> (String, String) {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (format!("pid-{pid}"), String::new());
        };
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || size == 0 {
            return (format!("pid-{pid}"), String::new());
        }
        let full = OsString::from_wide(&buf[..size as usize])
            .to_string_lossy()
            .into_owned();
        let path = Path::new(&full);
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&file_name)
            .to_string();
        (stem, file_name)
    }
}

pub fn list_windows(
    app_filter: Option<&str>,
    title_filter: Option<&str>,
    pid_filter: Option<u32>,
    include_offscreen: bool,
) -> Vec<WindowInfo> {
    struct EnumState {
        front_hwnd: HWND,
        app_filter: Option<String>,
        title_filter: Option<String>,
        pid_filter: Option<u32>,
        include_offscreen: bool,
        results: Vec<WindowInfo>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam.0 as *mut EnumState) };
        if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return BOOL(1);
        }
        let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
        if !visible {
            return BOOL(1);
        }
        if is_window_cloaked(hwnd) {
            return BOOL(1);
        }
        let iconic = unsafe { IsIconic(hwnd).as_bool() };
        let is_on_screen = visible && !iconic;
        if !state.include_offscreen && !is_on_screen {
            return BOOL(1);
        }

        // Skip owned helper popups and untitled tool windows
        let owner = unsafe { GetWindow(hwnd, GW_OWNER).unwrap_or_default() };
        if !owner.0.is_null() {
            return BOOL(1);
        }
        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        let title = get_window_title(hwnd);
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && title.trim().is_empty() {
            return BOOL(1);
        }

        let mut pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == 0 {
            return BOOL(1);
        }
        if let Some(want_pid) = state.pid_filter {
            if pid != want_pid {
                return BOOL(1);
            }
        }

        let Some(phys) = physical_window_rect(hwnd) else {
            return BOOL(1);
        };
        let scale = window_dpi_scale(hwnd);
        let w = (phys.right - phys.left) as f64 / scale;
        let h = (phys.bottom - phys.top) as f64 / scale;
        // Minimized windows report tiny offscreen rects (-32000,-32000); still allow them when include_offscreen
        if !iconic && (w < 60.0 || h < 40.0) {
            return BOOL(1);
        }

        let (app_name, bundle_id) = get_process_names(pid);
        if let Some(ref af) = state.app_filter {
            let matches_app = app_name.to_ascii_lowercase().contains(af)
                || bundle_id.to_ascii_lowercase().contains(af);
            if !matches_app {
                return BOOL(1);
            }
        }
        if let Some(ref tf) = state.title_filter {
            if !title.to_ascii_lowercase().contains(tf) {
                return BOOL(1);
            }
        }

        let bounds = RectDTO::new(
            phys.left as f64 / scale,
            phys.top as f64 / scale,
            w,
            h,
        );
        state.results.push(WindowInfo {
            window_id: id_from_hwnd(hwnd),
            pid,
            app_name,
            bundle_id,
            title,
            bounds,
            is_on_screen,
            is_frontmost: hwnd == state.front_hwnd,
        });
        BOOL(1)
    }

    let mut state = EnumState {
        front_hwnd: unsafe { GetForegroundWindow() },
        app_filter: app_filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty()),
        title_filter: title_filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty()),
        pid_filter,
        include_offscreen,
        results: Vec::new(),
    };

    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut state as *mut EnumState as isize));
    }
    state.results
}

pub fn resolve_window(selector: &WindowSelector) -> CtlResult<WindowInfo> {
    if selector.is_empty() {
        return Err(CtlError::new(
            "missing_target",
            "出于安全限制，必须显式指定目标窗口（--window、--app、--title 或 --pid）。",
        ));
    }

    if let Some(wid) = selector.window_id {
        let all = list_windows(None, None, None, true);
        if let Some(win) = all.into_iter().find(|w| w.window_id == wid) {
            return Ok(win);
        }
        return Err(CtlError::new(
            "window_not_found",
            format!("未找到 windowId={wid} 的窗口（可能已关闭）。"),
        ));
    }

    let mut matches = list_windows(
        selector.app.as_deref(),
        selector.title.as_deref(),
        selector.pid,
        true,
    );
    if matches.is_empty() {
        return Err(CtlError::new(
            "window_not_found",
            format!(
                "未找到匹配窗口（app={}, title={}, pid={:?}）。",
                selector.app.as_deref().unwrap_or(""),
                selector.title.as_deref().unwrap_or(""),
                selector.pid
            ),
        ));
    }

    matches.sort_by(|a, b| {
        b.is_on_screen.cmp(&a.is_on_screen).then_with(|| {
            let area_a = a.bounds.w * a.bounds.h;
            let area_b = b.bounds.w * b.bounds.h;
            area_b
                .partial_cmp(&area_a)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    Ok(matches.remove(0))
}
