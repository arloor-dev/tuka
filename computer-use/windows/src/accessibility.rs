use crate::models::{AxNode, CtlError, CtlResult, RectDTO, SnapshotResult, WindowInfo};
use crate::window_manager::{hwnd_from_id, physical_window_rect, window_dpi_scale};
use std::path::PathBuf;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
    IUIAutomationTreeWalker, IUIAutomationValuePattern, UIA_ButtonControlTypeId,
    UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_DataItemControlTypeId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_ExpandCollapsePatternId,
    UIA_HeaderItemControlTypeId, UIA_HyperlinkControlTypeId, UIA_InvokePatternId,
    UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId, UIA_RadioButtonControlTypeId,
    UIA_SelectionItemPatternId, UIA_SliderControlTypeId, UIA_SpinnerControlTypeId,
    UIA_SplitButtonControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId,
    UIA_TogglePatternId, UIA_TreeItemControlTypeId, UIA_ValuePatternId,
    ExpandCollapseState_Expanded,
};
use windows::core::{BSTR, Interface};

pub fn init_uia() -> CtlResult<IUIAutomation> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| {
            CtlError::new(
                "permission_denied",
                format!("无法初始化 Windows UI Automation：{e}"),
            )
        })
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
    let first = snapshot_once(window, max_nodes, max_depth, include_static_text)?;
    // Frameworks such as GPUI (AccessKit), Chromium/Edge, and Electron activate their
    // UI Automation tree lazily on the first WM_GETOBJECT query. If only standard Win32
    // titlebar chrome nodes (<= 6) were returned, briefly wait and re-walk once.
    if first.nodes.len() <= 6 && !first.truncated {
        std::thread::sleep(std::time::Duration::from_millis(200));
        let second = snapshot_once(window, max_nodes, max_depth, include_static_text)?;
        if second.nodes.len() > first.nodes.len() {
            return Ok(second);
        }
    }
    Ok(first)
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
            let empty = SnapshotResult {
                window: window.clone(),
                node_count: 0,
                truncated: false,
                nodes: Vec::new(),
                note: Some("未找到该窗口的 UI Automation 根节点（可能为自绘/GPU 应用），请使用 screenshot --grid。".to_string()),
            };
            let _ = save_snapshot(&empty);
            return Ok(empty);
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

        if depth > 0 {
            let ct = unsafe { el.CurrentControlType().map(|c| c.0).unwrap_or(0) };
            let (role, is_interactive_role, is_text_role) = control_type_info(ct);
            let actions = element_actions(el);
            let is_interactive = is_interactive_role || !actions.is_empty();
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
                        });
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
        let mut child_idx = 0usize;
        while let Some(child) = child_opt {
            path.push(child_idx);
            walk(
                walker,
                &child,
                depth + 1,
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

    let result = SnapshotResult {
        window: window.clone(),
        node_count: nodes.len(),
        truncated,
        nodes,
        note,
    };
    let _ = save_snapshot(&result);
    Ok(result)
}

pub fn cache_path(window_id: u64) -> PathBuf {
    std::env::temp_dir()
        .join("win-ctl")
        .join(format!("session-{window_id}.json"))
}

pub fn save_snapshot(snap: &SnapshotResult) -> CtlResult<()> {
    let path = cache_path(snap.window.window_id);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serde_json::to_string(snap)
        .map_err(|e| CtlError::new("encode_error", format!("序列化快照缓存失败：{e}")))?;
    std::fs::write(&path, json)
        .map_err(|e| CtlError::new("internal_error", format!("写入快照缓存失败：{e}")))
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

/// L1 semantic background click via UI Automation patterns (works even when window is occluded).
pub fn perform_press(el: &IUIAutomationElement) -> bool {
    unsafe {
        if let Ok(pat) = el
            .GetCurrentPattern(UIA_InvokePatternId)
            .and_then(|p| p.cast::<IUIAutomationInvokePattern>())
        {
            if pat.Invoke().is_ok() {
                return true;
            }
        }
        if let Ok(pat) = el
            .GetCurrentPattern(UIA_TogglePatternId)
            .and_then(|p| p.cast::<IUIAutomationTogglePattern>())
        {
            if pat.Toggle().is_ok() {
                return true;
            }
        }
        if let Ok(pat) = el
            .GetCurrentPattern(UIA_SelectionItemPatternId)
            .and_then(|p| p.cast::<IUIAutomationSelectionItemPattern>())
        {
            if pat.Select().is_ok() {
                return true;
            }
        }
        if let Ok(pat) = el
            .GetCurrentPattern(UIA_ExpandCollapsePatternId)
            .and_then(|p| p.cast::<IUIAutomationExpandCollapsePattern>())
        {
            let state = pat.CurrentExpandCollapseState().ok();
            let res = if state == Some(ExpandCollapseState_Expanded) {
                pat.Collapse()
            } else {
                pat.Expand()
            };
            if res.is_ok() {
                return true;
            }
        }
    }
    false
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
