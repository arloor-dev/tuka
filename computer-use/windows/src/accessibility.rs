use crate::models::{AxNode, CtlError, CtlResult, RectDTO, SnapshotResult, WindowInfo};
use crate::output_formatter;
use crate::window_manager::{hwnd_from_id, physical_window_rect, window_dpi_scale};
use std::cmp::Reverse;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, ExpandCollapseState, ExpandCollapseState_Expanded, IUIAutomation,
    IUIAutomation2, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
    IUIAutomationTreeWalker,
    IUIAutomationValuePattern, ToggleState, UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID,
    UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_CustomControlTypeId,
    UIA_DataGridControlTypeId, UIA_DataItemControlTypeId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_ExpandCollapsePatternId, UIA_GroupControlTypeId,
    UIA_HeaderControlTypeId, UIA_HeaderItemControlTypeId, UIA_HyperlinkControlTypeId,
    UIA_InvokePatternId, UIA_ListControlTypeId, UIA_ListItemControlTypeId,
    UIA_MenuBarControlTypeId, UIA_MenuControlTypeId, UIA_MenuItemControlTypeId,
    UIA_PaneControlTypeId, UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId,
    UIA_SelectionItemPatternId, UIA_SliderControlTypeId, UIA_SpinnerControlTypeId,
    UIA_SplitButtonControlTypeId, UIA_TabControlTypeId, UIA_TabItemControlTypeId,
    UIA_TableControlTypeId, UIA_TextControlTypeId, UIA_TitleBarControlTypeId, UIA_TogglePatternId,
    UIA_ToolBarControlTypeId, UIA_TreeControlTypeId, UIA_TreeItemControlTypeId, UIA_ValuePatternId,
    UIA_WindowControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetForegroundWindow};
use windows::core::{BOOL, BSTR, Interface, w};

pub fn init_uia() -> CtlResult<IUIAutomation> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| {
                CtlError::new(
                    "permission_denied",
                    format!("无法初始化 Windows UI Automation：{e}"),
                )
            })?;
        // Providers for shell and non-client chrome can stall on a non-interactive desktop.
        if GetForegroundWindow().0.is_null()
            && FindWindowW(w!("Shell_TrayWnd"), None).is_err()
            && let Ok(client) = uia.cast::<IUIAutomation2>()
        {
            let _ = client.SetConnectionTimeout(300);
            let _ = client.SetTransactionTimeout(400);
        }
        Ok(uia)
    }
}

fn control_type_info(ct: i32) -> (&'static str, bool, bool) {
    // Returns (role_name, is_interactive, is_text)
    match ct {
        x if x == UIA_ButtonControlTypeId.0 => ("Button", true, false),
        x if x == UIA_SplitButtonControlTypeId.0 => ("SplitButton", true, false),
        x if x == UIA_EditControlTypeId.0 => ("TextField", true, false),
        x if x == UIA_DocumentControlTypeId.0 => ("TextArea", true, false),
        x if x == UIA_CheckBoxControlTypeId.0 => ("CheckBox", true, false),
        x if x == UIA_RadioButtonControlTypeId.0 => ("RadioButton", true, false),
        x if x == UIA_ComboBoxControlTypeId.0 => ("ComboBox", true, false),
        x if x == UIA_ListItemControlTypeId.0 => ("ListItem", true, false),
        x if x == UIA_MenuItemControlTypeId.0 => ("MenuItem", true, false),
        x if x == UIA_TabItemControlTypeId.0 => ("Tab", true, false),
        x if x == UIA_HyperlinkControlTypeId.0 => ("Link", true, false),
        x if x == UIA_SliderControlTypeId.0 => ("Slider", true, false),
        x if x == UIA_SpinnerControlTypeId.0 => ("Spinner", true, false),
        x if x == UIA_TreeItemControlTypeId.0 => ("TreeItem", true, false),
        x if x == UIA_DataItemControlTypeId.0 => ("DataItem", true, false),
        x if x == UIA_HeaderItemControlTypeId.0 => ("Heading", false, true),
        x if x == UIA_TextControlTypeId.0 => ("StaticText", false, true),
        _ => ("Element", false, false),
    }
}

fn clean_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut chars = trimmed.chars();
    let truncated: String = chars.by_ref().take(120).collect();
    if chars.next().is_some() {
        Some(format!("{truncated}…"))
    } else {
        Some(truncated)
    }
}

fn element_actions(el: &IUIAutomationElement) -> Vec<String> {
    let mut actions = Vec::new();
    unsafe {
        if el
            .GetCurrentPattern(UIA_InvokePatternId)
            .ok()
            .and_then(|p| p.cast::<IUIAutomationInvokePattern>().ok())
            .is_some()
        {
            actions.push("Invoke".to_string());
        }
        if el
            .GetCurrentPattern(UIA_TogglePatternId)
            .ok()
            .and_then(|p| p.cast::<IUIAutomationTogglePattern>().ok())
            .is_some()
        {
            actions.push("Toggle".to_string());
        }
        if el
            .GetCurrentPattern(UIA_SelectionItemPatternId)
            .ok()
            .and_then(|p| p.cast::<IUIAutomationSelectionItemPattern>().ok())
            .is_some()
        {
            actions.push("Select".to_string());
        }
        if el
            .GetCurrentPattern(UIA_ExpandCollapsePatternId)
            .ok()
            .and_then(|p| p.cast::<IUIAutomationExpandCollapsePattern>().ok())
            .is_some()
        {
            actions.push("ExpandCollapse".to_string());
        }
        if el
            .GetCurrentPattern(UIA_ValuePatternId)
            .ok()
            .and_then(|p| p.cast::<IUIAutomationValuePattern>().ok())
            .is_some()
        {
            actions.push("SetValue".to_string());
        }
    }
    actions
}

fn element_value(el: &IUIAutomationElement, is_password: bool) -> Option<String> {
    if is_password {
        return Some("<redacted>".to_string());
    }
    unsafe {
        let pat = el
            .GetCurrentPattern(UIA_ValuePatternId)
            .ok()?
            .cast::<IUIAutomationValuePattern>()
            .ok()?;
        let val = pat.CurrentValue().ok()?.to_string();
        clean_text(&val)
    }
}

fn element_relative_frame(
    el: &IUIAutomationElement,
    win_phys_x: f64,
    win_phys_y: f64,
    scale: f64,
) -> Option<RectDTO> {
    let rect = unsafe { el.CurrentBoundingRectangle().ok()? };
    let w = (rect.right - rect.left) as f64 / scale;
    let h = (rect.bottom - rect.top) as f64 / scale;
    if w < 2.0 || h < 2.0 {
        return None;
    }
    let rx = (rect.left as f64 - win_phys_x) / scale;
    let ry = (rect.top as f64 - win_phys_y) / scale;
    Some(RectDTO::new(rx, ry, w, h))
}

pub fn snapshot(
    window: &WindowInfo,
    max_nodes: usize,
    max_depth: usize,
    include_static_text: bool,
) -> CtlResult<SnapshotResult> {
    let mut result = snapshot_once(window, max_nodes, max_depth, include_static_text)?;
    // Frameworks such as GPUI (AccessKit), Chromium/Edge, and Electron activate their
    // UI Automation tree lazily on the first WM_GETOBJECT query. If only standard Win32
    // titlebar chrome nodes (<= 6) were returned, briefly wait and re-walk once.
    if result.nodes.len() <= 6 && !result.truncated {
        std::thread::sleep(std::time::Duration::from_millis(200));
        let second = snapshot_once(window, max_nodes, max_depth, include_static_text)?;
        if second.nodes.len() > result.nodes.len() {
            result = second;
        }
    }
    if window.is_minimized && result.nodes.is_empty() {
        result.note = Some(format!(
            "Windows 最小化窗口的几何位置在屏幕外，应用未公开 UI Automation 控件；如需读取内容，请先运行 show --window {}。",
            window.window_id
        ));
    }
    let _ = save_snapshot(&result);
    Ok(result)
}

fn snapshot_once(
    window: &WindowInfo,
    max_nodes: usize,
    max_depth: usize,
    include_static_text: bool,
) -> CtlResult<SnapshotResult> {
    let uia = init_uia()?;
    let hwnd = hwnd_from_id(window.window_id);
    let root = match unsafe { uia.ElementFromHandle(hwnd) } {
        Ok(el) => el,
        Err(_) => {
            return Ok(SnapshotResult {
                window: window.clone(),
                node_count: 0,
                truncated: false,
                nodes: Vec::new(),
                note: Some("未找到该窗口的 UI Automation 根节点（可能为自绘/GPU 应用），请使用 screenshot --grid。".to_string()),
            });
        }
    };

    let walker = unsafe { uia.ControlViewWalker() }.map_err(|e| {
        CtlError::new("internal_error", format!("获取 UIA ControlViewWalker 失败：{e}"))
    })?;

    let scale = window_dpi_scale(hwnd);
    let (win_phys_x, win_phys_y) = physical_window_rect(hwnd)
        .map(|r| (r.left as f64, r.top as f64))
        .unwrap_or((window.bounds.x * scale, window.bounds.y * scale));

    let max_visited: usize = 4000;
    let mut visited: usize = 0;
    let mut truncated = false;
    let mut nodes: Vec<AxNode> = Vec::new();
    let mut path: Vec<usize> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn walk(
        walker: &IUIAutomationTreeWalker,
        el: &IUIAutomationElement,
        depth: usize,
        semantic_depth: usize,
        path: &mut Vec<usize>,
        window: &WindowInfo,
        win_phys_x: f64,
        win_phys_y: f64,
        scale: f64,
        max_nodes: usize,
        max_depth: usize,
        max_visited: usize,
        include_static_text: bool,
        visited: &mut usize,
        truncated: &mut bool,
        nodes: &mut Vec<AxNode>,
    ) {
        if nodes.len() >= max_nodes || *visited >= max_visited {
            *truncated = true;
            return;
        }
        *visited += 1;

        let mut emitted = false;
        let mut control_type = 0;
        if depth > 0 {
            control_type = unsafe { el.CurrentControlType().map(|c| c.0).unwrap_or(0) };
            let (role, is_interactive_role, is_text_role) = control_type_info(control_type);
            let actions = element_actions(el);
            let title = unsafe {
                el.CurrentName()
                    .ok()
                    .and_then(|s| clean_text(&s.to_string()))
            };
            let description = unsafe {
                el.CurrentHelpText()
                    .ok()
                    .and_then(|s| clean_text(&s.to_string()))
                    .or_else(|| {
                        el.CurrentAutomationId()
                            .ok()
                            .and_then(|s| clean_text(&s.to_string()))
                    })
            };
            let is_password = unsafe { el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) };
            let value = element_value(el, is_password);
            let is_empty_container_item = matches!(role, "ListItem" | "DataItem" | "TreeItem")
                && title.is_none()
                && description.is_none()
                && value.is_none()
                && actions.is_empty();
            let is_interactive = (is_interactive_role || !actions.is_empty()) && !is_empty_container_item;
            let is_useful_text = include_static_text
                && is_text_role
                && (title.is_some() || value.is_some());

            if is_interactive || is_useful_text {
                if let Some(frame) = element_relative_frame(el, win_phys_x, win_phys_y, scale) {
                    let intersects = (frame.x + frame.w) > -4.0
                        && frame.x < (window.bounds.w + 4.0)
                        && (frame.y + frame.h) > -4.0
                        && frame.y < (window.bounds.h + 4.0);
                    if intersects {
                        let enabled =
                            unsafe { el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true) };
                        let focused = unsafe {
                            el.CurrentHasKeyboardFocus()
                                .map(|b| b.as_bool())
                                .unwrap_or(false)
                        };
                        let subrole = unsafe {
                            el.CurrentLocalizedControlType()
                                .ok()
                                .and_then(|s| clean_text(&s.to_string()))
                        };
                        let idx = nodes.len() + 1;
                        nodes.push(AxNode {
                            node_ref: format!("@e{idx}"),
                            role: role.to_string(),
                            subrole,
                            title,
                            description,
                            value,
                            enabled,
                            focused,
                            actions,
                            frame,
                            ax_path: path.clone(),
                            depth: semantic_depth,
                        });
                        emitted = true;
                    }
                }
            }
        }

        if depth >= max_depth || nodes.len() >= max_nodes || *visited >= max_visited {
            if nodes.len() >= max_nodes || *visited >= max_visited {
                *truncated = true;
            }
            return;
        }

        let mut child_opt = unsafe { walker.GetFirstChildElement(el).ok() };
        let is_container = [
            UIA_ToolBarControlTypeId.0,
            UIA_PaneControlTypeId.0,
            UIA_WindowControlTypeId.0,
            UIA_GroupControlTypeId.0,
            UIA_TabControlTypeId.0,
            UIA_ListControlTypeId.0,
            UIA_TableControlTypeId.0,
            UIA_TreeControlTypeId.0,
            UIA_MenuControlTypeId.0,
            UIA_DataGridControlTypeId.0,
            UIA_HeaderControlTypeId.0,
        ]
        .contains(&control_type)
            || (child_opt.is_some()
                && [UIA_CustomControlTypeId.0, UIA_SplitButtonControlTypeId.0].contains(&control_type));
        let next_semantic_depth = if emitted || is_container {
            (semantic_depth + 1).min(4)
        } else {
            semantic_depth
        };
        let mut child_idx = 0usize;
        while let Some(child) = child_opt {
            path.push(child_idx);
            walk(
                walker,
                &child,
                depth + 1,
                next_semantic_depth,
                path,
                window,
                win_phys_x,
                win_phys_y,
                scale,
                max_nodes,
                max_depth,
                max_visited,
                include_static_text,
                visited,
                truncated,
                nodes,
            );
            path.pop();
            if *truncated {
                break;
            }
            child_idx += 1;
            child_opt = unsafe { walker.GetNextSiblingElement(&child).ok() };
        }
    }

    walk(
        &walker,
        &root,
        0,
        0,
        &mut path,
        window,
        win_phys_x,
        win_phys_y,
        scale,
        max_nodes,
        max_depth,
        max_visited,
        include_static_text,
        &mut visited,
        &mut truncated,
        &mut nodes,
    );

    let note = if nodes.is_empty() {
        Some("未发现 UI Automation 语义控件（可能为 GPU/自绘界面如 GPUI/DirectX/Canvas），请改用 `screenshot --grid` 配合相对坐标操作。".to_string())
    } else {
        None
    };

    Ok(SnapshotResult {
        window: window.clone(),
        node_count: nodes.len(),
        truncated,
        nodes,
        note,
    })
}

pub fn cache_path(window_id: u64) -> PathBuf {
    std::env::temp_dir()
        .join("win-ctl")
        .join(format!("session-{window_id}.json"))
}

pub fn save_snapshot(snap: &SnapshotResult) -> CtlResult<()> {
    static NEXT_TEMP_ID: AtomicUsize = AtomicUsize::new(0);
    let path = cache_path(snap.window.window_id);
    let cache_error = |e| CtlError::new("internal_error", format!("写入快照缓存失败：{e}"));
    std::fs::create_dir_all(path.parent().expect("cache directory")).map_err(cache_error)?;
    let json = serde_json::to_string(snap)
        .map_err(|e| CtlError::new("encode_error", format!("序列化快照缓存失败：{e}")))?;
    // Publish only complete snapshots to readers in other win-ctl processes.
    let temp_path = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let result = std::fs::write(&temp_path, json).and_then(|()| std::fs::rename(&temp_path, &path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    result.map_err(cache_error)
}

pub fn load_snapshot(window_id: u64) -> Option<SnapshotResult> {
    let data = std::fs::read_to_string(cache_path(window_id)).ok()?;
    serde_json::from_str(&data).ok()
}

pub fn resolve_ref(
    window: &WindowInfo,
    raw_ref: &str,
) -> CtlResult<(IUIAutomationElement, AxNode)> {
    let normalized = if raw_ref.starts_with('@') {
        raw_ref.to_string()
    } else {
        format!("@{raw_ref}")
    };

    let snap = match load_snapshot(window.window_id) {
        Some(s) => s,
        None => snapshot(window, 250, 16, true)?,
    };
    let node = snap
        .nodes
        .into_iter()
        .find(|n| n.node_ref == normalized)
        .ok_or_else(|| {
            CtlError::new(
                "ref_not_found",
                format!("未找到控件引用 {normalized}，请先重新执行 snapshot。"),
            )
        })?;

    let uia = init_uia()?;
    let hwnd = hwnd_from_id(window.window_id);
    let root = unsafe { uia.ElementFromHandle(hwnd) }.map_err(|_| {
        CtlError::new(
            "ax_window_not_found",
            format!("未找到 windowId={} 的 UI Automation 窗口。", window.window_id),
        )
    })?;
    let walker = unsafe { uia.ControlViewWalker() }.map_err(|e| {
        CtlError::new("internal_error", format!("获取 UIA ControlViewWalker 失败：{e}"))
    })?;

    // Fast path: follow ax_path child indices
    if let Some(el) = follow_path(&walker, &root, &node.ax_path) {
        let ct = unsafe { el.CurrentControlType().map(|c| c.0).unwrap_or(0) };
        let (live_role, _, _) = control_type_info(ct);
        let live_title = unsafe {
            el.CurrentName()
                .ok()
                .and_then(|s| clean_text(&s.to_string()))
        };
        if live_role == node.role && (node.title.is_none() || live_title == node.title) {
            return Ok((el, node));
        }
    }

    // Fallback search: DFS matching role/title/description closest to cached frame
    let scale = window_dpi_scale(hwnd);
    let (win_phys_x, win_phys_y) = physical_window_rect(hwnd)
        .map(|r| (r.left as f64, r.top as f64))
        .unwrap_or((window.bounds.x * scale, window.bounds.y * scale));

    let mut best: Option<(f64, IUIAutomationElement)> = None;
    let mut visited = 0usize;

    #[allow(clippy::too_many_arguments)]
    fn search_best(
        walker: &IUIAutomationTreeWalker,
        el: &IUIAutomationElement,
        depth: usize,
        target: &AxNode,
        win_phys_x: f64,
        win_phys_y: f64,
        scale: f64,
        visited: &mut usize,
        best: &mut Option<(f64, IUIAutomationElement)>,
    ) {
        if *visited >= 3000 || depth > 16 {
            return;
        }
        *visited += 1;

        if depth > 0 {
            let ct = unsafe { el.CurrentControlType().map(|c| c.0).unwrap_or(0) };
            let (live_role, _, _) = control_type_info(ct);
            if live_role == target.role {
                let live_title = unsafe {
                    el.CurrentName()
                        .ok()
                        .and_then(|s| clean_text(&s.to_string()))
                };
                let title_ok = target.title.is_none() || live_title == target.title;
                if title_ok {
                    let dist = element_relative_frame(el, win_phys_x, win_phys_y, scale)
                        .map(|f| (f.x - target.frame.x).abs() + (f.y - target.frame.y).abs())
                        .unwrap_or(1e9);
                    let replace = best.as_ref().is_none_or(|(d, _)| dist < *d);
                    if replace {
                        *best = Some((dist, el.clone()));
                    }
                }
            }
        }

        let mut child_opt = unsafe { walker.GetFirstChildElement(el).ok() };
        while let Some(child) = child_opt {
            search_best(
                walker,
                &child,
                depth + 1,
                target,
                win_phys_x,
                win_phys_y,
                scale,
                visited,
                best,
            );
            if *visited >= 3000 {
                break;
            }
            child_opt = unsafe { walker.GetNextSiblingElement(&child).ok() };
        }
    }

    search_best(
        &walker,
        &root,
        0,
        &node,
        win_phys_x,
        win_phys_y,
        scale,
        &mut visited,
        &mut best,
    );

    if let Some((_, el)) = best {
        return Ok((el, node));
    }

    Err(CtlError::new(
        "stale_ref",
        format!("控件引用 {normalized} 已失效（界面可能已变化），请重新执行 snapshot。"),
    ))
}

fn follow_path(
    walker: &IUIAutomationTreeWalker,
    root: &IUIAutomationElement,
    path: &[usize],
) -> Option<IUIAutomationElement> {
    let mut current = root.clone();
    for &idx in path {
        let mut child = unsafe { walker.GetFirstChildElement(&current).ok()? };
        for _ in 0..idx {
            child = unsafe { walker.GetNextSiblingElement(&child).ok()? };
        }
        current = child;
    }
    Some(current)
}

const STATE_SETTLE_TIMEOUT: Duration = Duration::from_millis(180);
const STATE_SETTLE_POLL: Duration = Duration::from_millis(20);

fn wait_for_state_change(mut check: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + STATE_SETTLE_TIMEOUT;
    loop {
        thread::sleep(STATE_SETTLE_POLL);
        if check() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
    }
}

fn toggle_state_changed(before: ToggleState, after: Option<ToggleState>) -> bool {
    after.is_some_and(|state| state != before)
}

fn selection_verified(selected: Option<BOOL>) -> bool {
    selected == Some(BOOL(1))
}

fn expand_state_changed(before: ExpandCollapseState, after: Option<ExpandCollapseState>) -> bool {
    after.is_some_and(|state| state != before)
}

fn is_nested_action_control(role: &str) -> bool {
    matches!(
        role,
        "Button"
            | "SplitButton"
            | "CheckBox"
            | "RadioButton"
            | "TextField"
            | "TextArea"
            | "ComboBox"
            | "Link"
            | "Slider"
            | "Spinner"
            | "MenuItem"
    )
}

fn selection_item(el: &IUIAutomationElement) -> Option<IUIAutomationSelectionItemPattern> {
    unsafe {
        if let Ok(pattern) = el.GetCurrentPatternAs(UIA_SelectionItemPatternId) {
            return Some(pattern);
        }
        let ct = el.CurrentControlType().ok()?;
        if ct == UIA_WindowControlTypeId || is_nested_action_control(control_type_info(ct.0).0) {
            return None;
        }
        let walker = init_uia().ok()?.ControlViewWalker().ok()?;
        let mut current = el.clone();
        for _ in 0..6 {
            current = walker.GetParentElement(&current).ok()?;
            let ct = current.CurrentControlType().ok()?;
            if ct == UIA_WindowControlTypeId || is_nested_action_control(control_type_info(ct.0).0)
            {
                break;
            }
            if [
                UIA_ListItemControlTypeId,
                UIA_DataItemControlTypeId,
                UIA_TreeItemControlTypeId,
                UIA_TabItemControlTypeId,
            ]
            .contains(&ct)
                && let Ok(pattern) = current.GetCurrentPatternAs(UIA_SelectionItemPatternId)
            {
                return Some(pattern);
            }
        }
    }
    None
}

fn select_item(pattern: &IUIAutomationSelectionItemPattern) -> bool {
    unsafe {
        if selection_verified(pattern.CurrentIsSelected().ok()) {
            return true;
        }
        if pattern.Select().is_err() {
            return false;
        }
        wait_for_state_change(|| selection_verified(pattern.CurrentIsSelected().ok()))
    }
}

pub fn perform_select_row(el: &IUIAutomationElement) -> bool {
    selection_item(el).is_some_and(|pattern| select_item(&pattern))
}

/// L1 semantic background click via UI Automation patterns (works even when window is occluded).
pub fn perform_press(el: &IUIAutomationElement) -> bool {
    unsafe {
        if let Ok(pattern) =
            el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
        {
            let Ok(before) = pattern.CurrentToggleState() else {
                return false;
            };
            if pattern.Toggle().is_err() {
                return false;
            }
            return wait_for_state_change(|| {
                toggle_state_changed(before, pattern.CurrentToggleState().ok())
            });
        }
        if let Some(pattern) = selection_item(el) {
            return select_item(&pattern);
        }
        if let Ok(pattern) = el
            .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
        {
            let Ok(before) = pattern.CurrentExpandCollapseState() else {
                return false;
            };
            let result = if before == ExpandCollapseState_Expanded {
                pattern.Collapse()
            } else {
                pattern.Expand()
            };
            if result.is_err() {
                return false;
            }
            return wait_for_state_change(|| {
                expand_state_changed(before, pattern.CurrentExpandCollapseState().ok())
            });
        }
        el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
            .and_then(|pattern| pattern.Invoke())
            .is_ok()
    }
}

fn hit_test_rank(
    ct: UIA_CONTROLTYPE_ID,
    frame: &RectDTO,
    window_bounds: &RectDTO,
    (rx, ry): (f64, f64),
    depth: usize,
) -> Option<(f64, Reverse<usize>)> {
    if [
        UIA_WindowControlTypeId,
        UIA_PaneControlTypeId,
        UIA_GroupControlTypeId,
        UIA_ScrollBarControlTypeId,
        UIA_DocumentControlTypeId,
        UIA_ToolBarControlTypeId,
        UIA_MenuBarControlTypeId,
        UIA_TitleBarControlTypeId,
    ]
    .contains(&ct)
    {
        return None;
    }
    let covers_window = frame.w >= window_bounds.w * 0.9 && frame.h >= window_bounds.h * 0.9;
    let tolerance = 2.0;
    let contains_point = rx >= frame.x - tolerance
        && rx <= frame.x + frame.w + tolerance
        && ry >= frame.y - tolerance
        && ry <= frame.y + frame.h + tolerance;
    (contains_point && (!covers_window || control_type_info(ct.0).1))
        .then_some((frame.w * frame.h, Reverse(depth)))
}

/// L1.5 semantic hit-test scoped to the target HWND's UIA tree, including occluded windows.
pub fn perform_press_at(window: &WindowInfo, rx: f64, ry: f64, rows_only: bool) -> Option<String> {
    let hwnd = hwnd_from_id(window.window_id);
    let scale = window_dpi_scale(hwnd);
    let (win_phys_x, win_phys_y) = physical_window_rect(hwnd)
        .map(|r| (r.left as f64, r.top as f64))
        .unwrap_or((window.bounds.x * scale, window.bounds.y * scale));
    let uia = init_uia().ok()?;

    unsafe {
        let root = uia.ElementFromHandle(hwnd).ok()?;
        let walker = uia.ControlViewWalker().ok()?;
        let mut pending = vec![(root, 0)];
        let mut best = None;
        while let Some((el, depth)) = pending.pop() {
            if depth > 0
                && let Ok(sibling) = walker.GetNextSiblingElement(&el)
            {
                pending.push((sibling, depth));
            }
            if let Ok(child) = walker.GetFirstChildElement(&el) {
                pending.push((child, depth + 1));
            }

            if let Some(frame) = element_relative_frame(&el, win_phys_x, win_phys_y, scale)
                && let Ok(ct) = el.CurrentControlType()
                && let Some(rank) = hit_test_rank(ct, &frame, &window.bounds, (rx, ry), depth)
                && best
                    .as_ref()
                    .is_none_or(|(best_rank, _, _)| rank < *best_rank)
                && el.CurrentIsEnabled().is_ok_and(|enabled| enabled.as_bool())
            {
                let (role, explicit_interactive, _) = control_type_info(ct.0);
                if explicit_interactive
                    || [
                        UIA_TogglePatternId,
                        UIA_SelectionItemPatternId,
                        UIA_ExpandCollapsePatternId,
                        UIA_InvokePatternId,
                    ]
                    .into_iter()
                    .any(|pattern| el.GetCurrentPattern(pattern).is_ok())
                {
                    best = Some((rank, el, role));
                }
            }
        }
        let (_, el, role) = best?;
        if rows_only {
            return perform_select_row(&el).then(|| "row selected".to_string());
        }
        if !perform_press(&el) {
            return None;
        }

        let role = output_formatter::short_role(role, None);
        let label = el
            .CurrentName()
            .ok()
            .and_then(|s| clean_text(&s.to_string()))
            .or_else(|| {
                el.CurrentHelpText()
                    .ok()
                    .and_then(|s| clean_text(&s.to_string()))
            });
        Some(match label {
            Some(label) => format!("{role} {label:?}"),
            None => role.into_owned(),
        })
    }
}

/// L1 semantic background text fill via UI Automation ValuePattern.
pub fn perform_fill(el: &IUIAutomationElement, text: &str) -> bool {
    unsafe {
        if let Ok(pat) = el
            .GetCurrentPattern(UIA_ValuePatternId)
            .and_then(|p| p.cast::<IUIAutomationValuePattern>())
        {
            let bstr = BSTR::from(text);
            if pat.SetValue(&bstr).is_ok() {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Accessibility::{
        ExpandCollapseState_Collapsed, ExpandCollapseState_PartiallyExpanded, ToggleState_Off,
        ToggleState_On,
    };

    #[test]
    fn toggle_requires_a_state_change() {
        assert!(toggle_state_changed(ToggleState_Off, Some(ToggleState_On)));
        assert!(toggle_state_changed(ToggleState_On, Some(ToggleState_Off)));
        assert!(!toggle_state_changed(ToggleState_On, Some(ToggleState_On)));
        assert!(!toggle_state_changed(ToggleState_On, None));
    }

    #[test]
    fn selection_requires_selected_readback() {
        assert!(selection_verified(Some(BOOL(1))));
        assert!(!selection_verified(Some(BOOL(0))));
        assert!(!selection_verified(None));
    }

    #[test]
    fn expand_collapse_requires_a_state_change() {
        assert!(expand_state_changed(
            ExpandCollapseState_Collapsed,
            Some(ExpandCollapseState_PartiallyExpanded),
        ));
        assert!(expand_state_changed(
            ExpandCollapseState_Expanded,
            Some(ExpandCollapseState_Collapsed),
        ));
        assert!(!expand_state_changed(
            ExpandCollapseState_Expanded,
            Some(ExpandCollapseState_Expanded),
        ));
        assert!(!expand_state_changed(ExpandCollapseState_Expanded, None));
    }

    #[test]
    fn nested_action_controls_block_ancestor_selection() {
        for role in [
            "Button",
            "SplitButton",
            "CheckBox",
            "RadioButton",
            "TextField",
            "TextArea",
            "ComboBox",
            "Link",
            "Slider",
            "Spinner",
            "MenuItem",
        ] {
            assert!(is_nested_action_control(role), "{role}");
        }
        for role in [
            "ListItem",
            "DataItem",
            "TreeItem",
            "Tab",
            "StaticText",
            "Element",
        ] {
            assert!(!is_nested_action_control(role), "{role}");
        }
    }

    #[test]
    fn hit_test_prefers_the_smallest_control_and_breaks_ties_by_depth() {
        let bounds = RectDTO::new(500.0, 300.0, 100.0, 100.0);
        let row = RectDTO::new(5.0, 5.0, 80.0, 50.0);
        let button = RectDTO::new(10.0, 10.0, 25.0, 15.0);
        let group = RectDTO::new(10.0, 10.0, 5.0, 5.0);
        let candidates = [
            (UIA_DataItemControlTypeId, &row, 1),
            (UIA_ButtonControlTypeId, &button, 2),
            (UIA_ButtonControlTypeId, &button, 3),
            (UIA_GroupControlTypeId, &group, 4),
        ];
        let hit = candidates
            .into_iter()
            .enumerate()
            .filter_map(|(i, (ct, frame, depth))| {
                hit_test_rank(ct, frame, &bounds, (12.0, 12.0), depth).map(|rank| (rank, i))
            })
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        assert_eq!(hit.map(|(_, i)| i), Some(2));
    }

    #[test]
    fn hit_test_rejects_container_roles_and_whole_window_generic_elements() {
        let bounds = RectDTO::new(500.0, 300.0, 100.0, 100.0);
        let frame = RectDTO::new(5.0, 5.0, 90.0, 90.0);
        let point = (12.0, 12.0);
        for ct in [
            UIA_WindowControlTypeId,
            UIA_PaneControlTypeId,
            UIA_GroupControlTypeId,
            UIA_ScrollBarControlTypeId,
            UIA_DocumentControlTypeId,
            UIA_ToolBarControlTypeId,
            UIA_MenuBarControlTypeId,
            UIA_TitleBarControlTypeId,
            UIA_CustomControlTypeId,
        ] {
            assert!(
                hit_test_rank(ct, &frame, &bounds, point, 1).is_none(),
                "{ct:?}"
            );
        }
        assert!(hit_test_rank(UIA_ButtonControlTypeId, &frame, &bounds, point, 1).is_some());
    }

    #[test]
    fn hit_test_allows_two_logical_pixels_of_tolerance() {
        let bounds = RectDTO::new(500.0, 300.0, 100.0, 100.0);
        let frame = RectDTO::new(10.0, 20.0, 20.0, 10.0);
        for point in [(8.0, 18.0), (32.0, 32.0)] {
            assert!(hit_test_rank(UIA_ButtonControlTypeId, &frame, &bounds, point, 1).is_some());
        }
        for point in [(7.9, 18.0), (32.0, 32.1)] {
            assert!(hit_test_rank(UIA_ButtonControlTypeId, &frame, &bounds, point, 1).is_none());
        }
    }
}
