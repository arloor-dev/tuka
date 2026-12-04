use crate::accessibility::init_uia;
use crate::window_manager::{top_level_windows, window_pid};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
    IUIAutomationLegacyIAccessiblePattern, UIA_ButtonControlTypeId, UIA_InvokePatternId,
    UIA_LegacyIAccessiblePatternId, UIA_MenuItemControlTypeId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetClassNameW, IsChild, IsWindowVisible, PostMessageW,
    WM_CANCELMODE, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WindowFromPoint,
};
use windows::core::w;

pub(crate) fn tray_label_matches(label: &str, needles: &[&str]) -> bool {
    let label = label.to_lowercase();
    needles.iter().any(|needle| {
        let needle = needle.trim();
        !needle.is_empty() && label.contains(&needle.to_lowercase())
    })
}

pub(crate) fn is_safe_tray_reveal_menu_item(title: &str) -> bool {
    !tray_label_matches(title, &["quit", "exit", "close", "退出", "关闭"])
        && tray_label_matches(
            title,
            &["show", "open", "restore", "显示", "打开", "恢复", "主窗口"],
        )
}

fn overflow_name(name: &str) -> bool {
    [
        "Show hidden icons",
        "显示隐藏的图标",
        "Notification Chevron",
    ]
    .iter()
    .any(|want| name.trim().eq_ignore_ascii_case(want))
}

pub(crate) fn is_tray_overflow_toggle(name: &str, automation_id: &str) -> bool {
    overflow_name(name) || ["SystemTrayIcon", "Chevron"].contains(&automation_id)
}

fn is_overflow_button(name: &str, class: &str, id: &str, in_tray: bool) -> bool {
    // Normal XAML notification buttons can share the SystemTrayIcon ID.
    overflow_name(name)
        || class == "SystemTray.Chevron"
        || (in_tray
            && is_tray_overflow_toggle(name, id)
            && (id == "Chevron" || (name.is_empty() && class != "SystemTray.NormalButton")))
}

fn is_shell_chrome(name: &str, class: &str, id: &str) -> bool {
    [
        "Start",
        "开始",
        "Search",
        "搜索",
        "Task View",
        "任务视图",
        "Widgets",
        "小组件",
        "Notification Center",
        "通知中心",
        "System Clock",
        "时钟",
        "Quick Settings",
        "快速设置",
        "Show desktop",
        "显示桌面",
    ]
    .iter()
    .any(|want| name.eq_ignore_ascii_case(want))
        || class == "SystemTray.OmniButton"
        || [
            "ClockButton",
            "ControlCenterButton",
            "NotificationCenterButton",
        ]
        .contains(&id)
}

pub(crate) fn overflow_window() -> Option<HWND> {
    [
        w!("TopLevelWindowForOverflowXamlIsland"),
        w!("NotifyIconOverflowWindow"),
    ]
    .into_iter()
    .find_map(|class| unsafe {
        let hwnd = FindWindowW(class, None).ok()?;
        IsWindowVisible(hwnd).as_bool().then_some(hwnd)
    })
}

fn walk_uia(
    uia: &IUIAutomation,
    hwnd: HWND,
    in_tray: bool,
    mut visit: impl FnMut(&IUIAutomationElement, bool) -> bool,
) {
    unsafe {
        let (Ok(root), Ok(walker)) = (uia.ElementFromHandle(hwnd), uia.RawViewWalker()) else {
            return;
        };
        let mut pending = vec![(root, 0, in_tray)];
        for _ in 0..512 {
            let Some((element, depth, inherited_tray)) = pending.pop() else {
                break;
            };
            if depth > 0
                && let Ok(sibling) = walker.GetNextSiblingElement(&element)
            {
                pending.push((sibling, depth, inherited_tray));
            }
            let class = element.CurrentClassName().unwrap_or_default().to_string();
            let id = element
                .CurrentAutomationId()
                .unwrap_or_default()
                .to_string();
            let in_tray = inherited_tray
                || class.starts_with("SystemTray.")
                || ["TrayNotifyWnd", "SystemTrayFrame"].contains(&class.as_str())
                || ["SystemTrayFrame", "NotificationArea"].contains(&id.as_str())
                || (class == "ToolbarWindow32"
                    && tray_label_matches(
                        &element.CurrentName().unwrap_or_default().to_string(),
                        &["notification area", "通知区域"],
                    ));
            if visit(&element, in_tray) {
                break;
            }
            if depth < 16
                && let Ok(child) = walker.GetFirstChildElement(&element)
            {
                pending.push((child, depth + 1, in_tray));
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct TrayButton {
    pub label: String,
    element: IUIAutomationElement,
    root: HWND,
}

#[derive(Clone, Copy)]
pub(crate) enum TrayClick {
    Left,
    Double,
    Right,
}

fn invoke(element: &IUIAutomationElement) -> bool {
    unsafe {
        element
            .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
            .and_then(|pattern| pattern.Invoke())
            .is_ok()
    }
}

impl TrayButton {
    pub(crate) fn invoke_or_click(&self) -> bool {
        invoke(&self.element) || self.click(TrayClick::Left)
    }

    pub(crate) fn click(&self, click: TrayClick) -> bool {
        unsafe {
            let Ok(rect) = self.element.CurrentBoundingRectangle() else {
                return false;
            };
            if rect.right <= rect.left || rect.bottom <= rect.top {
                return false;
            }
            let mut pt = POINT {
                x: rect.left + (rect.right - rect.left) / 2,
                y: rect.top + (rect.bottom - rect.top) / 2,
            };
            let target = WindowFromPoint(pt);
            if target != self.root && !IsChild(self.root, target).as_bool() {
                return false;
            }
            if !ScreenToClient(target, &mut pt).as_bool() {
                return false;
            }
            let pos = LPARAM((((pt.y as u16 as u32) << 16) | pt.x as u16 as u32) as isize);
            let (down, up, button) = match click {
                TrayClick::Left | TrayClick::Double => (WM_LBUTTONDOWN, WM_LBUTTONUP, 1),
                TrayClick::Right => (WM_RBUTTONDOWN, WM_RBUTTONUP, 2),
            };
            let post = |message, keys| PostMessageW(Some(target), message, WPARAM(keys), pos);
            let _ = post(WM_MOUSEMOVE, 0);
            if post(down, button).and_then(|()| post(up, 0)).is_err() {
                return false;
            }
            if matches!(click, TrayClick::Double) {
                return post(WM_LBUTTONDBLCLK, button)
                    .and_then(|()| post(up, 0))
                    .is_ok();
            }
            true
        }
    }
}

fn tray_buttons(
    uia: &IUIAutomation,
    root: HWND,
    overflow: bool,
) -> (Vec<TrayButton>, Option<TrayButton>) {
    let mut icons = Vec::new();
    let mut toggle = None;
    walk_uia(uia, root, overflow, |element, in_tray| {
        unsafe {
            if element.CurrentControlType().ok() != Some(UIA_ButtonControlTypeId)
                || element
                    .CurrentIsOffscreen()
                    .is_ok_and(|offscreen| offscreen.as_bool())
                || !element
                    .CurrentIsEnabled()
                    .is_ok_and(|enabled| enabled.as_bool())
            {
                return false;
            }
            let label = element.CurrentName().unwrap_or_default().to_string();
            let label = label.trim();
            let id = element
                .CurrentAutomationId()
                .unwrap_or_default()
                .to_string();
            let class = element.CurrentClassName().unwrap_or_default().to_string();
            if is_shell_chrome(label, &class, &id) {
                return false;
            }
            let button = || TrayButton {
                label: label.into(),
                element: element.clone(),
                root,
            };
            if is_overflow_button(label, &class, &id, in_tray) {
                if !overflow && toggle.is_none() {
                    toggle = Some(button());
                }
            } else if in_tray && !label.is_empty() {
                icons.push(button());
            }
        }
        false
    });
    (icons, toggle)
}

pub(crate) struct TaskbarTray {
    pub hwnd: HWND,
    uia: IUIAutomation,
    pub icons: Vec<TrayButton>,
    pub toggle: Option<TrayButton>,
}

impl TaskbarTray {
    pub(crate) fn find() -> Option<Self> {
        let hwnd = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.ok()?;
        let uia = init_uia().ok()?;
        let (mut icons, mut toggle) = tray_buttons(&uia, hwnd, false);
        // Explorer on Windows 10 exposes the notification toolbar through this native child.
        if (icons.is_empty() || toggle.is_none())
            && let Ok(notify) =
                unsafe { FindWindowExW(Some(hwnd), None, w!("TrayNotifyWnd"), None) }
        {
            let (native_icons, native_toggle) = tray_buttons(&uia, notify, false);
            if icons.is_empty() {
                icons = native_icons;
            }
            toggle = toggle.or(native_toggle);
        }
        Some(Self {
            hwnd,
            uia,
            icons,
            toggle,
        })
    }

    pub(crate) fn overflow_icons(&self, hwnd: HWND) -> Vec<TrayButton> {
        tray_buttons(&self.uia, hwnd, true).0
    }

    pub(crate) fn invoke_reveal_menu(&self, pid: u32, existing: &[HWND]) -> bool {
        for hwnd in visible_windows_of_pid(pid) {
            if existing.contains(&hwnd) {
                continue;
            }
            let mut invoked = false;
            walk_uia(&self.uia, hwnd, false, |element, _| {
                unsafe {
                    invoked = element.CurrentControlType().ok() == Some(UIA_MenuItemControlTypeId)
                        && element
                            .CurrentIsEnabled()
                            .is_ok_and(|enabled| enabled.as_bool())
                        && element
                            .CurrentName()
                            .is_ok_and(|name| is_safe_tray_reveal_menu_item(&name.to_string()))
                        && (invoke(element)
                            || element
                                .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                                    UIA_LegacyIAccessiblePatternId,
                                )
                                .and_then(|pattern| pattern.DoDefaultAction())
                                .is_ok());
                }
                invoked
            });
            if invoked {
                return true;
            }
        }
        false
    }
}

pub(crate) fn visible_windows_of_pid(pid: u32) -> Vec<HWND> {
    top_level_windows()
        .into_iter()
        .filter(|&hwnd| unsafe { IsWindowVisible(hwnd).as_bool() } && window_pid(hwnd) == Some(pid))
        .collect()
}

pub(crate) fn tray_icon_labels() -> Vec<String> {
    let Some(tray) = TaskbarTray::find() else {
        return Vec::new();
    };
    overflow_window()
        .into_iter()
        .flat_map(|hwnd| tray.overflow_icons(hwnd))
        .map(|icon| icon.label)
        .chain(tray.icons.iter().map(|icon| icon.label.clone()))
        .collect()
}

pub(crate) fn dismiss_overflow(hwnd: HWND) {
    if overflow_window() == Some(hwnd) {
        unsafe {
            let key = WPARAM(VK_ESCAPE.0 as usize);
            let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, key, LPARAM(1));
            let _ = PostMessageW(Some(hwnd), WM_KEYUP, key, LPARAM(0xc0000001u32 as isize));
        }
    }
}

pub(crate) fn dismiss_new_native_menus(pid: u32, existing: &[HWND]) {
    for hwnd in visible_windows_of_pid(pid) {
        if existing.contains(&hwnd) {
            continue;
        }
        let mut class = [0; 32];
        let len = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
        if class[..len].iter().copied().eq("#32768".encode_utf16()) {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CANCELMODE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_any_nonempty_needle_without_case_sensitivity() {
        assert!(tray_label_matches(
            "Tuka WinCtl TrayOnly",
            &["other", "wInCtL"]
        ));
        assert!(tray_label_matches("Tuka WinCtl TrayOnly", &[" TrayOnly "]));
        assert!(tray_label_matches("Überwachung 已连接", &["ÜBER", "状态"]));
        assert!(tray_label_matches("网络状态：已连接", &["已连接"]));
        assert!(!tray_label_matches("Tuka", &[]));
        assert!(!tray_label_matches("Tuka", &["", "  ", "other"]));
        assert!(!tray_label_matches("", &["tuka"]));
    }

    #[test]
    fn detects_english_chinese_and_automation_overflow_markers() {
        for name in [
            "Show hidden icons",
            "显示隐藏的图标",
            "Notification Chevron",
            "SHOW HIDDEN ICONS",
        ] {
            assert!(is_tray_overflow_toggle(name, ""), "{name}");
        }
        for id in ["SystemTrayIcon", "Chevron"] {
            assert!(is_tray_overflow_toggle("", id), "{id}");
        }
        for (name, id) in [
            ("Tuka WinCtl TrayOnly", "NotifyItemIcon"),
            ("Show Window", "TrayIcon"),
            ("Show hidden icons settings", "SystemTrayIconPreview"),
            ("Start", ""),
            ("", ""),
        ] {
            assert!(!is_tray_overflow_toggle(name, id), "{name} {id}");
        }
    }

    #[test]
    fn notification_buttons_with_shared_automation_ids_are_not_toggles() {
        assert!(!is_overflow_button(
            "App Name",
            "SystemTray.NormalButton",
            "SystemTrayIcon",
            true
        ));
        assert!(!is_overflow_button(
            "",
            "SystemTray.NormalButton",
            "SystemTrayIcon",
            true
        ));
        assert!(!is_overflow_button("App Name", "Other", "Chevron", false));
        assert!(is_overflow_button(
            "通知区域",
            "SystemTray.Chevron",
            "SystemTrayIcon",
            true
        ));
        assert!(is_overflow_button("", "Button", "SystemTrayIcon", true));
        assert!(is_overflow_button("Show hidden icons", "Button", "", false));
    }

    #[test]
    fn menu_reveal_requires_positive_keywords_and_rejects_destructive_items() {
        for item in [
            "Show Window",
            "Open",
            "RESTORE Window",
            "显示主窗口",
            "打开",
            "恢复",
            "主窗口",
        ] {
            assert!(is_safe_tray_reveal_menu_item(item), "{item}");
        }
        for item in [
            "",
            "Preferences",
            "Exit",
            "Quit",
            "Close",
            "退出",
            "关闭",
            "Show and QUIT",
            "Open then EXIT",
            "Restore or Close",
            "显示后退出",
            "打开或关闭",
        ] {
            assert!(!is_safe_tray_reveal_menu_item(item), "{item}");
        }
    }
}
