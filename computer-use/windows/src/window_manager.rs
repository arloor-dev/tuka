use crate::models::{CtlError, CtlResult, RectDTO, RunningAppInfo, WindowInfo, WindowSelector};
use crate::tray::{tray_icon_labels, tray_label_matches};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use windows::Win32::Foundation::{
    CloseHandle, E_ACCESSDENIED, HANDLE, HWND, LPARAM, RECT, RPC_E_CHANGED_MODE,
};
use windows::Win32::Graphics::Dwm::{
    DWM_CLOAKED_SHELL, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromRect,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor,
    GetForegroundWindow, GetShellWindow, GetWindow, GetWindowLongW, GetWindowPlacement,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HWND_MESSAGE,
    IsIconic, IsWindow,
    IsWindowVisible, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    WINDOWPLACEMENT, WS_CAPTION, WS_CHILD, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_SYSMENU,
    WS_THICKFRAME,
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
    if dpi == 0 { 1.0 } else { dpi as f64 / 96.0 }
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
    window_cloak(hwnd) != 0
}

fn window_cloak(hwnd: HWND) -> u32 {
    let mut cloaked: u32 = 0;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            size_of::<u32>() as u32,
        )
        .map_or(0, |()| cloaked)
    }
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

#[derive(Debug, PartialEq, Eq)]
pub enum WindowVisibility {
    OnScreen,
    Minimized,
    Hidden,
    Offscreen,
    OtherDesktop,
    Excluded,
}

pub fn intersects_any_display(bounds: &RectDTO, displays: &[RectDTO]) -> bool {
    let valid = |r: &RectDTO| {
        r.w > 0.0
            && r.h > 0.0
            && [r.x, r.y, r.x + r.w, r.y + r.h]
                .into_iter()
                .all(f64::is_finite)
    };
    valid(bounds)
        && displays.iter().any(|display| {
            valid(display)
                && bounds.x < display.x + display.w
                && display.x < bounds.x + bounds.w
                && bounds.y < display.y + display.h
                && display.y < bounds.y + bounds.h
        })
}

pub fn classify_visibility(
    visible: bool,
    iconic: bool,
    cloaked: u32,
    on_current_desktop: Option<bool>,
    bounds: &RectDTO,
    displays: &[RectDTO],
) -> WindowVisibility {
    if cloaked != 0 && (cloaked != DWM_CLOAKED_SHELL || on_current_desktop != Some(false)) {
        return WindowVisibility::Excluded;
    }
    if !visible {
        WindowVisibility::Hidden
    } else if iconic {
        WindowVisibility::Minimized
    } else if cloaked == DWM_CLOAKED_SHELL {
        WindowVisibility::OtherDesktop
    } else if intersects_any_display(bounds, displays) {
        WindowVisibility::OnScreen
    } else {
        WindowVisibility::Offscreen
    }
}

fn rect_dto(rect: RECT, scale: f64) -> RectDTO {
    RectDTO::new(
        f64::from(rect.left) / scale,
        f64::from(rect.top) / scale,
        (f64::from(rect.right) - f64::from(rect.left)) / scale,
        (f64::from(rect.bottom) - f64::from(rect.top)) / scale,
    )
}

fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(monitor, &mut info).as_bool() }.then_some(info)
}

pub fn active_monitor_bounds() -> Vec<RectDTO> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let displays = unsafe { &mut *(data.0 as *mut Vec<RectDTO>) };
        if let Some(info) = monitor_info(monitor) {
            displays.push(rect_dto(info.rcMonitor, 1.0));
        }
        BOOL(1)
    }

    let mut displays = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut displays as *mut _ as isize),
        );
    }
    displays
}

pub fn move_into_work_area(hwnd: HWND) {
    let Some(rect) = raw_window_rect(hwnd) else {
        return;
    };
    let monitor = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) };
    let Some(info) = monitor_info(monitor) else {
        return;
    };

    let work = info.rcWork;
    let x = rect.left.clamp(
        work.left,
        (work.right - (rect.right - rect.left)).max(work.left),
    );
    let y = rect.top.clamp(
        work.top,
        (work.bottom - (rect.bottom - rect.top)).max(work.top),
    );
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
    }
}

#[derive(Default)]
pub struct VirtualDesktops {
    manager: OnceCell<Option<IVirtualDesktopManager>>,
    uninitialize: std::cell::Cell<bool>,
}

impl VirtualDesktops {
    pub fn is_current(&self, hwnd: HWND) -> Option<bool> {
        let manager = self.manager.get_or_init(|| unsafe {
            let init = CoInitializeEx(None, COINIT_MULTITHREADED);
            // A thread already initialized as STA can use its existing apartment.
            if init.is_err() && init != RPC_E_CHANGED_MODE {
                return None;
            }
            self.uninitialize.set(init.is_ok());
            CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_INPROC_SERVER).ok()
        });
        unsafe { manager.as_ref()?.IsWindowOnCurrentVirtualDesktop(hwnd) }
            .ok()
            .map(|value| value.as_bool())
    }
}

impl Drop for VirtualDesktops {
    fn drop(&mut self) {
        drop(self.manager.take());
        if self.uninitialize.get() {
            unsafe { CoUninitialize() };
        }
    }
}

pub fn is_screen_locked() -> bool {
    unsafe {
        let desktop = match OpenInputDesktop(Default::default(), false, DESKTOP_READOBJECTS) {
            Ok(desktop) => desktop,
            Err(error) => return error.code() == E_ACCESSDENIED,
        };
        let mut name = [0u16; 256];
        let result = GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of::<[u16; 256]>() as u32,
            None,
        );
        let _ = CloseDesktop(desktop);
        match result {
            Ok(()) => {
                let end = name
                    .iter()
                    .position(|&value| value == 0)
                    .unwrap_or(name.len());
                !String::from_utf16_lossy(&name[..end]).eq_ignore_ascii_case("Default")
            }
            Err(error) => error.code() == E_ACCESSDENIED,
        }
    }
}

pub fn require_unlocked_session() -> CtlResult<()> {
    if is_screen_locked() {
        return Err(CtlError::new(
            "screen_locked",
            "当前 Windows 屏幕已锁定，无法读取窗口控件或投递输入；请先解锁屏幕后重试。",
        ));
    }
    Ok(())
}

pub fn window_pid(hwnd: HWND) -> Option<u32> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

pub(crate) fn top_level_windows() -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        unsafe { &mut *(data.0 as *mut Vec<HWND>) }.push(hwnd);
        BOOL(1)
    }

    let mut windows = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut windows as *mut _ as isize));
    }
    windows
}

fn gui_windows(pid_filter: Option<u32>) -> impl Iterator<Item = (u32, HWND)> {
    let mut windows = top_level_windows();
    let mut previous = None;
    while let Ok(hwnd) = unsafe { FindWindowExW(Some(HWND_MESSAGE), previous, None, None) } {
        windows.push(hwnd);
        previous = Some(hwnd);
    }
    windows.into_iter().filter_map(move |hwnd| {
        let pid = window_pid(hwnd)?;
        pid_filter.is_none_or(|want| want == pid).then_some((pid, hwnd))
    })
}

pub(crate) fn callback_titles(pid: u32) -> Vec<String> {
    gui_windows(Some(pid))
        .filter(|&(_, hwnd)| !unsafe { IsWindowVisible(hwnd).as_bool() })
        .map(|(_, hwnd)| get_window_title(hwnd))
        .filter(|title| !title.trim().is_empty())
        .collect()
}

fn running_process_ids() -> Vec<u32> {
    let mut pids = vec![0; 1024];
    loop {
        let bytes = (pids.len() * size_of::<u32>()) as u32;
        let mut used = 0;
        if unsafe { EnumProcesses(pids.as_mut_ptr(), bytes, &mut used) }.is_err() {
            return Vec::new();
        }
        if used < bytes {
            pids.truncate(used as usize / size_of::<u32>());
            return pids;
        }
        pids.resize(pids.len() * 2, 0);
    }
}

fn normal_window_rect(hwnd: HWND) -> Option<RECT> {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement) }.ok()?;
    let rect = placement.rcNormalPosition;
    (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
}

struct WindowDiscovery {
    displays: Vec<RectDTO>,
    desktops: VirtualDesktops,
    foreground: HWND,
}

impl WindowDiscovery {
    fn new() -> Self {
        Self {
            displays: active_monitor_bounds(),
            desktops: VirtualDesktops::default(),
            foreground: unsafe { GetForegroundWindow() },
        }
    }

    fn inspect(&self, hwnd: HWND, pid: u32, title: String) -> Option<WindowInfo> {
        let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
        let iconic = unsafe { IsIconic(hwnd).as_bool() };
        let cloaked = window_cloak(hwnd);
        let on_current_desktop = if cloaked == DWM_CLOAKED_SHELL {
            self.desktops.is_current(hwnd)
        } else {
            None
        };
        let rect = physical_window_rect(hwnd)
            .or_else(|| {
                (!visible || iconic)
                    .then(|| normal_window_rect(hwnd))
                    .flatten()
            })
            .unwrap_or_default();
        let bounds = rect_dto(rect, window_dpi_scale(hwnd));
        let visibility = classify_visibility(
            visible,
            iconic,
            cloaked,
            on_current_desktop,
            &rect_dto(rect, 1.0),
            &self.displays,
        );
        if visibility == WindowVisibility::Excluded {
            return None;
        }
        let (app_name, bundle_id) = get_process_names(pid);
        Some(WindowInfo {
            window_id: id_from_hwnd(hwnd),
            pid,
            app_name,
            bundle_id,
            title,
            bounds,
            is_on_screen: visibility == WindowVisibility::OnScreen,
            is_minimized: iconic,
            is_hidden: !visible,
            is_other_desktop: cloaked == DWM_CLOAKED_SHELL && on_current_desktop == Some(false),
            is_frontmost: hwnd == self.foreground,
        })
    }
}

pub fn inspect_window(hwnd: HWND) -> Option<WindowInfo> {
    if !unsafe { IsWindow(Some(hwnd)).as_bool() && GetAncestor(hwnd, GA_ROOT) == hwnd }
        || (unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32 & WS_CHILD.0) != 0
    {
        return None;
    }
    WindowDiscovery::new().inspect(hwnd, window_pid(hwnd)?, get_window_title(hwnd))
}

fn matches_filter(value: &str, filter: Option<&str>) -> bool {
    filter.is_none_or(|filter| value.to_lowercase().contains(filter))
}

fn has_app_chrome(hwnd: HWND) -> bool {
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    style & WS_CAPTION.0 == WS_CAPTION.0 || style & (WS_SYSMENU.0 | WS_THICKFRAME.0) != 0
}

pub fn list_windows(
    app_filter: Option<&str>,
    title_filter: Option<&str>,
    pid_filter: Option<u32>,
    include_offscreen: bool,
) -> Vec<WindowInfo> {
    let app_filter = app_filter.map(|s| s.trim().to_lowercase());
    let title_filter = title_filter.map(|s| s.trim().to_lowercase());
    let discovery = WindowDiscovery::new();
    let desktop = unsafe { GetShellWindow() };
    top_level_windows()
        .into_iter()
        .filter_map(|hwnd| {
            if hwnd == desktop {
                return None;
            }
            let pid = window_pid(hwnd)?;
            if pid_filter.is_some_and(|want| want != pid)
                || unsafe { !IsWindowVisible(hwnd).as_bool() || GetWindow(hwnd, GW_OWNER).is_ok() }
            {
                return None;
            }
            let title = get_window_title(hwnd);
            let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
            if !matches_filter(&title, title_filter.as_deref())
                || (title.trim().is_empty()
                    && (ex_style & WS_EX_TOOLWINDOW.0 != 0
                        || (ex_style & WS_EX_APPWINDOW.0 == 0 && !has_app_chrome(hwnd))))
            {
                return None;
            }
            let win = discovery.inspect(hwnd, pid, title)?;
            if win.is_hidden
                || (!include_offscreen && !win.is_on_screen)
                || (!win.is_minimized && (win.bounds.w < 60.0 || win.bounds.h < 40.0))
                || !(matches_filter(&win.app_name, app_filter.as_deref())
                    || matches_filter(&win.bundle_id, app_filter.as_deref()))
            {
                return None;
            }
            Some(win)
        })
        .collect()
}

fn hidden_main_windows(pid_filter: Option<u32>, title_filter: Option<&str>) -> Vec<WindowInfo> {
    let discovery = WindowDiscovery::new();
    let title_filter = title_filter.map(|s| s.trim().to_lowercase());
    top_level_windows()
        .into_iter()
        .filter_map(|hwnd| {
            let pid = window_pid(hwnd)?;
            if pid_filter.is_some_and(|want| want != pid)
                || unsafe { IsWindowVisible(hwnd).as_bool() || GetWindow(hwnd, GW_OWNER).is_ok() }
            {
                return None;
            }
            let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
            if ex_style & WS_EX_TOOLWINDOW.0 != 0 || !has_app_chrome(hwnd) {
                return None;
            }
            let title = get_window_title(hwnd);
            if title.trim().is_empty() || !matches_filter(&title, title_filter.as_deref()) {
                return None;
            }
            let win = discovery.inspect(hwnd, pid, title)?;
            (win.is_hidden
                && (win.bounds.w > 0.0 && win.bounds.h > 0.0
                    || normal_window_rect(hwnd).is_some()
                    || !win.bundle_id.is_empty()))
            .then_some(win)
        })
        .collect()
}

pub fn find_hidden_main_windows(pid: u32, title_filter: Option<&str>) -> Vec<WindowInfo> {
    hidden_main_windows(Some(pid), title_filter)
}

pub fn windowless_apps(app_filter: Option<&str>, pid_filter: Option<u32>) -> Vec<RunningAppInfo> {
    const SYSTEM_HOSTS: &[&str] = &[
        "explorer",
        "svchost",
        "dwm",
        "ctfmon",
        "textinputhost",
        "shellexperiencehost",
        "startmenuexperiencehost",
        "searchhost",
        "applicationframehost",
        "systemsettings",
        "runtimebroker",
        "conhost",
        "dllhost",
        "sihost",
        "fontdrvhost",
        "csrss",
        "winlogon",
        "lockapp",
    ];
    let app_filter = app_filter.map(str::trim).filter(|s| !s.is_empty());
    let mut seen: HashSet<_> = list_windows(None, None, pid_filter, true)
        .into_iter()
        .map(|win| win.pid)
        .collect();
    let mut apps = Vec::new();
    for win in hidden_main_windows(pid_filter, None) {
        if seen.insert(win.pid)
            && !SYSTEM_HOSTS.contains(&win.app_name.to_ascii_lowercase().as_str())
            && app_filter.is_none_or(|filter| {
                tray_label_matches(&win.app_name, &[filter])
                    || tray_label_matches(&win.bundle_id, &[filter])
            })
        {
            apps.push(RunningAppInfo {
                pid: win.pid,
                name: win.app_name,
                bundle_id: win.bundle_id,
                is_hidden: true,
                is_tray: true,
            });
        }
    }

    let labels = tray_icon_labels();
    if app_filter.is_none() && pid_filter.is_none() && labels.is_empty() {
        return apps;
    }

    let mut callbacks = HashMap::<u32, Vec<String>>::new();
    for (pid, hwnd) in gui_windows(pid_filter) {
        let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
        if !seen.contains(&pid) && (!visible || pid_filter == Some(pid)) {
            let titles = callbacks.entry(pid).or_default();
            if !visible {
                let title = get_window_title(hwnd);
                if !title.trim().is_empty() {
                    titles.push(title);
                }
            }
        }
    }
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }.is_err() {
        return apps;
    }
    // Open only processes that have window evidence or could match a visible icon.
    for pid in running_process_ids() {
        if pid == 0
            || pid_filter.is_some_and(|want| want != pid)
            || seen.contains(&pid)
            || (labels.is_empty() && !callbacks.contains_key(&pid))
        {
            continue;
        }
        let mut candidate_session = 0;
        if unsafe { ProcessIdToSessionId(pid, &mut candidate_session) }.is_err()
            || candidate_session != session
        {
            continue;
        }
        let (name, bundle_id) = get_process_names(pid);
        if bundle_id.is_empty() || SYSTEM_HOSTS.contains(&name.to_ascii_lowercase().as_str()) {
            continue;
        }
        let titles = callbacks.get(&pid);
        let names: Vec<_> = [name.as_str(), bundle_id.as_str()]
            .into_iter()
            .chain(titles.into_iter().flatten().map(String::as_str))
            .collect();
        let mut matching_icons = labels.iter().filter(|label| tray_label_matches(label, &names));
        let has_evidence = if let Some(filter) = app_filter {
            let name_matches = names.iter().any(|name| tray_label_matches(name, &[filter]));
            (name_matches && titles.is_some())
                || matching_icons.any(|label| name_matches || tray_label_matches(label, &[filter]))
        } else {
            (pid_filter.is_some() && titles.is_some()) || matching_icons.next().is_some()
        };
        if has_evidence {
            apps.push(RunningAppInfo {
                pid,
                name,
                bundle_id,
                is_hidden: false,
                is_tray: true,
            });
        }
    }
    apps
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
        let hwnd = hwnd_from_id(wid);
        if id_from_hwnd(hwnd) == wid
            && let Some(win) = inspect_window(hwnd)
            && win.is_hidden
        {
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

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dwm::{DWM_CLOAKED_APP, DWM_CLOAKED_INHERITED};

    #[test]
    fn displays_require_positive_overlap_in_physical_coordinates() {
        let displays = [
            RectDTO::new(0.0, 0.0, 1920.0, 1080.0),
            RectDTO::new(-1440.0, 0.0, 1440.0, 900.0),
        ];
        for rect in [
            RectDTO::new(-1500.0, 50.0, 600.0, 400.0),
            RectDTO::new(1919.0, 50.0, 600.0, 400.0),
            RectDTO::new(-30.0, 100.0, 600.0, 400.0),
        ] {
            assert!(intersects_any_display(&rect, &displays));
        }
        for rect in [
            RectDTO::new(-10000.0, 0.0, 600.0, 400.0),
            RectDTO::new(1920.0, 0.0, 600.0, 400.0),
            RectDTO::new(-100.0, 900.0, 50.0, 50.0),
            RectDTO::new(0.0, 1080.0, 600.0, 400.0),
            RectDTO::new(100.0, 100.0, 0.0, 400.0),
            RectDTO::new(100.0, 100.0, 600.0, -400.0),
            RectDTO::new(f64::INFINITY, 0.0, 600.0, 400.0),
            RectDTO::new(0.0, 0.0, f64::NAN, 400.0),
        ] {
            assert!(!intersects_any_display(&rect, &displays), "{rect:?}");
        }
        assert!(!intersects_any_display(&displays[0], &[]));
    }

    #[test]
    fn visibility_requires_explicit_other_desktop_for_shell_cloaking() {
        use WindowVisibility::*;
        let display = RectDTO::new(0.0, 0.0, 1920.0, 1080.0);
        let on_screen = RectDTO::new(20.0, 40.0, 800.0, 600.0);
        let offscreen = RectDTO::new(3000.0, 40.0, 800.0, 600.0);
        for (visible, iconic, cloak, desktop, rect, expected) in [
            // Occlusion and z-order never participate in the visibility decision.
            (true, false, 0, None, &on_screen, OnScreen),
            (true, false, 0, Some(true), &on_screen, OnScreen),
            (true, true, 0, None, &on_screen, Minimized),
            (true, true, 0, None, &offscreen, Minimized),
            (false, false, 0, None, &on_screen, Hidden),
            (false, true, 0, None, &offscreen, Hidden),
            (true, false, 0, None, &offscreen, Offscreen),
            (
                true,
                false,
                DWM_CLOAKED_SHELL,
                Some(false),
                &on_screen,
                OtherDesktop,
            ),
            (
                true,
                false,
                DWM_CLOAKED_SHELL,
                Some(false),
                &offscreen,
                OtherDesktop,
            ),
            (
                true,
                false,
                DWM_CLOAKED_SHELL,
                Some(true),
                &on_screen,
                Excluded,
            ),
            (true, false, DWM_CLOAKED_SHELL, None, &on_screen, Excluded),
            (
                true,
                false,
                DWM_CLOAKED_APP,
                Some(false),
                &on_screen,
                Excluded,
            ),
            (
                true,
                false,
                DWM_CLOAKED_INHERITED,
                Some(false),
                &on_screen,
                Excluded,
            ),
            (
                true,
                false,
                DWM_CLOAKED_SHELL | DWM_CLOAKED_APP,
                Some(false),
                &on_screen,
                Excluded,
            ),
        ] {
            assert_eq!(
                classify_visibility(
                    visible,
                    iconic,
                    cloak,
                    desktop,
                    rect,
                    std::slice::from_ref(&display)
                ),
                expected
            );
        }
    }
}
