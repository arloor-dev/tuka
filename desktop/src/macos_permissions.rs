use std::path::{Path, PathBuf};

// This optional execution policy is independent of the desktop-control guide
// and its automatic signature cleanup. Explicit revocation covers all three.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeveloperToolStatus {
    Checking,
    NotGranted,
    Restricted,
    Granted,
    Unknown,
}

impl DeveloperToolStatus {
    #[cfg(any(target_os = "macos", test))]
    fn from_raw(status: isize) -> Self {
        // EPDeveloperToolStatus (ExecutionPolicy/EPDeveloperTool.h).
        match status {
            0 | 2 => Self::NotGranted, // NotDetermined or Denied
            1 => Self::Restricted,
            3 => Self::Granted,
            _ => Self::Unknown,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Checking => "检测中",
            Self::NotGranted => "未授权",
            Self::Restricted => "受限制",
            Self::Granted => "已授权",
            Self::Unknown => "无法检测",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionPane {
    Accessibility,
    ScreenRecording,
}

// Only the desktop-control panes participate in automatic signature cleanup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivacyTarget {
    Desktop(PermissionPane),
    DeveloperTools,
}

impl PrivacyTarget {
    pub fn needs_drag_bar(self, control: &MacOsPermissionStatus, dev: DeveloperToolStatus) -> bool {
        match self {
            Self::Desktop(pane) => !control.is_pane_granted(pane),
            Self::DeveloperTools => control.supported && dev == DeveloperToolStatus::NotGranted,
        }
    }
}

impl PermissionPane {
    pub const fn tcc_service(self) -> &'static str {
        match self {
            Self::Accessibility => "Accessibility",
            Self::ScreenRecording => "ScreenCapture",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Accessibility => "辅助功能",
            Self::ScreenRecording => "屏幕录制",
        }
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatingBarAnchor {
    pub settings_window: ScreenRect,
    pub privacy_list_rect: Option<ScreenRect>,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatingBarDragDirection {
    Up,
    Down,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatingBarPlacement {
    pub frame: ScreenRect,
    pub drag_direction: FloatingBarDragDirection,
}

#[cfg(any(target_os = "macos", test))]
pub fn floating_bar_pill_label(
    target: PrivacyTarget,
    direction: FloatingBarDragDirection,
) -> &'static str {
    use FloatingBarDragDirection::{Down, Up};
    use PermissionPane::{Accessibility, ScreenRecording};
    use PrivacyTarget::{Desktop, DeveloperTools};
    match (target, direction) {
        (Desktop(Accessibility), Up) => "↑ 拖入上方「辅助功能」",
        (Desktop(Accessibility), Down) => "↓ 拖入下方「辅助功能」",
        (Desktop(ScreenRecording), Up) => "↑ 拖入上方「屏幕录制」",
        (Desktop(ScreenRecording), Down) => "↓ 拖入下方「屏幕录制」",
        (DeveloperTools, Up) => "↑ 拖入上方「开发者工具」",
        (DeveloperTools, Down) => "↓ 拖入下方「开发者工具」",
    }
}

#[cfg(any(target_os = "macos", test))]
const BAR_HEIGHT: f64 = 48.0;

pub const FLOATING_BAR_FADE_MS: u64 = 180;

/// Computes the bottom-left AppKit frame and drag direction for the floating drag bar.
#[cfg(any(target_os = "macos", test))]
pub fn compute_floating_bar_placement(
    anchor: Option<FloatingBarAnchor>,
    visible_frame: ScreenRect,
    bar_height: f64,
) -> FloatingBarPlacement {
    let (center, pane_width, y, drag_direction) = match anchor {
        Some(anchor) => {
            let settings = anchor.settings_window;
            let sidebar_width = if settings.width >= 560.0 { 232.0 } else { 0.0 };
            let (pane_x, pane_width) = anchor
                .privacy_list_rect
                .map(|list| (list.x, list.width))
                .unwrap_or((
                    settings.x + sidebar_width + 20.0,
                    settings.width - sidebar_width - 40.0,
                ));
            let inside_y = anchor
                .privacy_list_rect
                .map(|list| list.y - bar_height - 2.0)
                .filter(|y| *y >= settings.y + 10.0);
            let below_y = settings.y - bar_height - 12.0;
            let above_y = settings.y + settings.height + 12.0;
            let (y, drag_direction) = if let Some(y) = inside_y {
                (y, FloatingBarDragDirection::Up)
            } else if below_y >= visible_frame.y + 12.0 {
                (below_y, FloatingBarDragDirection::Up)
            } else if above_y + bar_height <= visible_frame.y + visible_frame.height - 12.0 {
                (above_y, FloatingBarDragDirection::Down)
            } else {
                (below_y, FloatingBarDragDirection::Up)
            };
            (pane_x + pane_width / 2.0, pane_width, y, drag_direction)
        }
        None => (
            visible_frame.x + visible_frame.width / 2.0,
            460.0,
            visible_frame.y + 64.0,
            FloatingBarDragDirection::Up,
        ),
    };
    let bar_width = pane_width.clamp(320.0, 520.0);
    let clamp = |value: f64, origin: f64, extent: f64, size: f64| {
        let margin = ((extent - size) / 2.0).clamp(0.0, 12.0);
        value.clamp(
            origin + margin,
            origin + (extent - size - margin).max(margin),
        )
    };
    let frame = ScreenRect {
        x: clamp(
            center - bar_width / 2.0,
            visible_frame.x,
            visible_frame.width,
            bar_width,
        ),
        y: clamp(y, visible_frame.y, visible_frame.height, bar_height),
        width: bar_width,
        height: bar_height,
    };
    FloatingBarPlacement {
        frame,
        drag_direction,
    }
}

/// Computes the bottom-left AppKit frame for the floating drag bar.
#[cfg(test)]
pub fn compute_floating_bar_frame(
    anchor: Option<FloatingBarAnchor>,
    visible_frame: ScreenRect,
    bar_height: f64,
) -> ScreenRect {
    compute_floating_bar_placement(anchor, visible_frame, bar_height).frame
}

#[cfg(any(target_os = "macos", test))]
pub fn cg_rect_to_cocoa(cg: ScreenRect, primary_screen_height: f64) -> ScreenRect {
    ScreenRect {
        y: primary_screen_height - cg.y - cg.height,
        ..cg
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrivacyListTukaState {
    pub present: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MacOsPermissionStatus {
    pub supported: bool,
    pub accessibility: bool,
    pub screen_recording: bool,
    pub app_bundle_path: Option<PathBuf>,
}

impl MacOsPermissionStatus {
    pub fn is_pane_granted(&self, pane: PermissionPane) -> bool {
        !self.supported
            || match pane {
                PermissionPane::Accessibility => self.accessibility,
                PermissionPane::ScreenRecording => self.screen_recording,
            }
    }

    pub fn all_granted(&self) -> bool {
        !self.supported || (self.accessibility && self.screen_recording)
    }

    pub fn missing_count(&self) -> usize {
        if self.supported {
            usize::from(!self.accessibility) + usize::from(!self.screen_recording)
        } else {
            0
        }
    }
}

pub fn resolve_app_bundle_path_from_exe(exe: &Path) -> Option<PathBuf> {
    exe.ancestors()
        .skip(1)
        .find(|dir| {
            dir.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        })
        .map(Path::to_path_buf)
}

pub fn resolve_app_bundle_path() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| resolve_app_bundle_path_from_exe(&exe))
        .or_else(|| {
            let installed = PathBuf::from("/Applications/Tuka.app");
            installed.is_dir().then_some(installed)
        })
}

pub const DEFAULT_MACOS_BUNDLE_ID: &str = "com.arloor.tuka";
pub const LEGACY_MAC_CTL_BUNDLE_ID: &str = "com.arloor.tuka.mac-ctl";

fn tcc_reset_bundle_ids(main_bundle_id: Option<&str>) -> Vec<(String, bool)> {
    let primary = main_bundle_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(DEFAULT_MACOS_BUNDLE_ID);
    let mut bundle_ids: Vec<(String, bool)> = vec![(primary.to_owned(), true)];
    if primary != DEFAULT_MACOS_BUNDLE_ID {
        bundle_ids.push((DEFAULT_MACOS_BUNDLE_ID.to_owned(), true));
    }
    if primary != LEGACY_MAC_CTL_BUNDLE_ID {
        bundle_ids.push((LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false));
    }
    bundle_ids
}

pub fn tcc_reset_targets_for_pane(
    pane: PermissionPane,
    main_bundle_id: Option<&str>,
) -> Vec<(&'static str, String, bool)> {
    let service = pane.tcc_service();
    tcc_reset_bundle_ids(main_bundle_id)
        .into_iter()
        .map(|(bundle_id, required)| (service, bundle_id, required))
        .collect()
}

pub fn tcc_reset_targets(main_bundle_id: Option<&str>) -> Vec<(&'static str, String, bool)> {
    let bundle_ids = tcc_reset_bundle_ids(main_bundle_id);
    let mut targets = Vec::with_capacity(bundle_ids.len() * 3);
    for (bundle_id, required) in bundle_ids {
        targets.push((
            PermissionPane::Accessibility.tcc_service(),
            bundle_id.clone(),
            required,
        ));
        targets.push((
            PermissionPane::ScreenRecording.tcc_service(),
            bundle_id.clone(),
            required,
        ));
        // Developer Tools belongs to Tuka, never to the legacy mac-ctl helper.
        if bundle_id != LEGACY_MAC_CTL_BUNDLE_ID {
            targets.push(("DeveloperTool", bundle_id, required));
        }
    }
    targets
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct TccSignatureState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_recording: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_signature: Option<String>,
}

impl TccSignatureState {
    pub fn for_pane(&self, pane: PermissionPane) -> Option<&str> {
        match pane {
            PermissionPane::Accessibility => self.accessibility.as_deref(),
            PermissionPane::ScreenRecording => self.screen_recording.as_deref(),
        }
    }

    pub fn set_for_pane(&mut self, pane: PermissionPane, signature: String) {
        match pane {
            PermissionPane::Accessibility => self.accessibility = Some(signature),
            PermissionPane::ScreenRecording => self.screen_recording = Some(signature),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleTccDecision {
    ResetAfterSignatureChange,
    ResetInitialUntrusted,
    Keep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleTccCleanupOutcome {
    Unchanged,
    ClearedInitial,
    ClearedAfterSignatureChange,
}

pub fn parse_codesign_designated_requirement(output: &str) -> Option<String> {
    for raw_line in output.lines() {
        let line = raw_line.trim().trim_start_matches('#').trim();
        if let Some(requirement) = line.strip_prefix("designated =>") {
            let normalized = requirement.trim();
            if !normalized.is_empty() {
                return Some(normalized.to_owned());
            }
        }
    }
    None
}

pub fn evaluate_stale_tcc_before_open(
    state: &TccSignatureState,
    pane: PermissionPane,
    current_sig: &str,
    pane_granted: bool,
) -> StaleTccDecision {
    if pane_granted {
        return StaleTccDecision::Keep;
    }
    let pane_sig = state.for_pane(pane);
    if pane_sig.is_some_and(|saved| saved != current_sig)
        || (pane_sig.is_none()
            && state
                .last_signature
                .as_deref()
                .is_some_and(|saved| saved != current_sig))
    {
        return StaleTccDecision::ResetAfterSignatureChange;
    }
    if pane == PermissionPane::Accessibility && pane_sig.is_none() {
        return StaleTccDecision::ResetInitialUntrusted;
    }
    StaleTccDecision::Keep
}

pub fn apply_observed_permissions(
    state: &mut TccSignatureState,
    status: &MacOsPermissionStatus,
    current_sig: &str,
) -> bool {
    let before = state.clone();
    if status.accessibility {
        state.accessibility = Some(current_sig.to_owned());
    }
    if status.screen_recording {
        state.screen_recording = Some(current_sig.to_owned());
    }
    if state.last_signature.is_none()
        || (state.accessibility.as_deref() == Some(current_sig)
            && state.screen_recording.as_deref() == Some(current_sig))
    {
        state.last_signature = Some(current_sig.to_owned());
    }
    *state != before
}

pub fn apply_pane_cleaned(
    state: &mut TccSignatureState,
    pane: PermissionPane,
    current_sig: &str,
) {
    state.set_for_pane(pane, current_sig.to_owned());
    if state.accessibility.as_deref() == Some(current_sig)
        && state.screen_recording.as_deref() == Some(current_sig)
    {
        state.last_signature = Some(current_sig.to_owned());
    }
}

pub fn apply_all_reset(state: &mut TccSignatureState, current_sig: &str) {
    state.accessibility = Some(current_sig.to_owned());
    state.screen_recording = Some(current_sig.to_owned());
    state.last_signature = Some(current_sig.to_owned());
}

pub fn payload_indicates_macos_permission_error(text: &str) -> bool {
    [
        "AXIsProcessTrusted",
        "CGPreflightScreenCaptureAccess",
        "缺少 macOS 辅助功能权限",
        "缺少 macOS 屏幕录制权限",
    ]
    .iter()
    .any(|marker| text.contains(marker))
        || (text.contains("permission_denied")
            && ["辅助功能", "屏幕录制", "Accessibility", "Screen Recording"]
                .iter()
                .any(|permission| text.contains(permission)))
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use objc2::encode::{Encoding, RefEncode};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{
        AnyThread, ClassType, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel,
    };
    use objc2_app_kit::{
        NSAnimationContext, NSBackingStoreType, NSButton, NSColor, NSCursor, NSDragOperation,
        NSDraggingContext, NSDraggingItem, NSDraggingSession, NSDraggingSource, NSEvent,
        NSFloatingWindowLevel, NSFont, NSImage, NSImageView, NSPanel, NSRunningApplication,
        NSScreen, NSTextField, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
        NSVisualEffectState, NSVisualEffectView, NSWindowCollectionBehavior, NSWindowStyleMask,
        NSWorkspace,
    };
    use objc2_foundation::{MainThreadMarker, NSArray, NSPoint, NSRect, NSSize, NSString, NSURL};
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateApplication(pid: i32) -> *const c_void;
        fn AXUIElementSetMessagingTimeout(element: *const c_void, timeout: f32) -> i32;
        fn AXUIElementCopyAttributeValue(
            element: *const c_void,
            attribute: *const c_void,
            value: *mut *const c_void,
        ) -> i32;
        fn AXValueGetTypeID() -> usize;
        fn AXValueGetValue(value: *const c_void, kind: u32, output: *mut c_void) -> bool;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGWindowListCopyWindowInfo(options: u32, relative_to_window: u32) -> *const c_void;
        fn CGRectMakeWithDictionaryRepresentation(dict: *const c_void, rect: *mut NSRect) -> bool;
        static kCGWindowOwnerPID: *const c_void;
        static kCGWindowLayer: *const c_void;
        static kCGWindowBounds: *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFGetTypeID(object: *const c_void) -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFArrayGetCount(array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
        fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFNumberGetValue(number: *const c_void, kind: isize, value: *mut c_void) -> u8;
        fn CFEqual(first: *const c_void, second: *const c_void) -> u8;
        fn CFRetain(object: *const c_void) -> *const c_void;
        fn CFRelease(object: *const c_void);
        fn CFStringGetTypeID() -> usize;
        fn CFNumberGetTypeID() -> usize;
        static kCFBooleanTrue: *const c_void;
    }

    const CF_NUMBER_SINT32_TYPE: isize = 3;

    struct CfOwned(*const c_void);

    impl CfOwned {
        fn new(value: *const c_void) -> Option<Self> {
            if value.is_null() {
                None
            } else {
                Some(Self(value))
            }
        }
    }

    impl Drop for CfOwned {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0) };
        }
    }

    fn ax_attribute(element: *const c_void, attribute: &str) -> Option<CfOwned> {
        let attribute = NSString::from_str(attribute);
        let mut value = std::ptr::null();
        let result = unsafe {
            AXUIElementCopyAttributeValue(element, Retained::as_ptr(&attribute).cast(), &mut value)
        };
        let value = CfOwned::new(value);
        if result == 0 { value } else { None }
    }

    fn ax_rect(element: *const c_void) -> Option<ScreenRect> {
        const AX_VALUE_CG_POINT: u32 = 1;
        const AX_VALUE_CG_SIZE: u32 = 2;
        let position = ax_attribute(element, "AXPosition")?;
        let size = ax_attribute(element, "AXSize")?;
        let mut origin = NSPoint::ZERO;
        let mut extent = NSSize::new(0.0, 0.0);
        let valid = unsafe {
            CFGetTypeID(position.0) == AXValueGetTypeID()
                && CFGetTypeID(size.0) == AXValueGetTypeID()
                && AXValueGetValue(position.0, AX_VALUE_CG_POINT, (&raw mut origin).cast())
                && AXValueGetValue(size.0, AX_VALUE_CG_SIZE, (&raw mut extent).cast())
        };
        (valid && extent.width > 0.0 && extent.height > 0.0)
            .then(|| NSRect::new(origin, extent).into())
    }

    fn find_system_settings_privacy_list_cg(
        pid: i32,
        settings_cg: ScreenRect,
    ) -> Option<(ScreenRect, Option<CfOwned>)> {
        const MAX_DEPTH: usize = 14;
        const MAX_NODES: usize = 300;
        const MIN_LIST_WIDTH: f64 = 200.0;
        let app = CfOwned::new(unsafe { AXUIElementCreateApplication(pid) })?;
        if unsafe { AXUIElementSetMessagingTimeout(app.0, 0.15) } != 0 {
            return None;
        }
        let preferred_window =
            ax_attribute(app.0, "AXFocusedWindow").or_else(|| ax_attribute(app.0, "AXMainWindow"));
        let windows;
        let window = if let Some(window) = &preferred_window {
            window.0
        } else {
            windows = ax_attribute(app.0, "AXWindows")?;
            if unsafe {
                CFGetTypeID(windows.0) != CFArrayGetTypeID() || CFArrayGetCount(windows.0) == 0
            } {
                return None;
            }
            let first = unsafe { CFArrayGetValueAtIndex(windows.0, 0) };
            if first.is_null() {
                return None;
            }
            first
        };
        let window_rect = ax_rect(window)?;
        if (window_rect.x - settings_cg.x).abs() > 12.0
            || (window_rect.y - settings_cg.y).abs() > 12.0
            || (window_rect.width - settings_cg.width).abs() > 12.0
            || (window_rect.height - settings_cg.height).abs() > 12.0
        {
            return None;
        }

        let sidebar = if settings_cg.width >= 560.0 {
            232.0
        } else {
            0.0
        };
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut queue = VecDeque::from([(window, 0)]);
        // These arrays own the queued elements for the duration of the traversal.
        let mut child_arrays = Vec::new();
        let mut visited = 0;
        let mut list: Option<(ScreenRect, *const c_void)> = None;
        let mut compact_scroll_area: Option<ScreenRect> = None;
        let table = NSString::from_str("AXTable");
        let outline = NSString::from_str("AXOutline");
        let scroll_area = NSString::from_str("AXScrollArea");
        let leaf_roles =
            ["AXRow", "AXCell", "AXColumn", "AXScrollBar", "AXToolbar"].map(NSString::from_str);
        while let Some((element, depth)) = queue.pop_front() {
            if Instant::now() >= deadline {
                break;
            }
            visited += 1;
            let role = ax_attribute(element, "AXRole");
            let matches_role = |label: &Retained<NSString>| {
                role.as_ref().is_some_and(|role| unsafe {
                    CFEqual(role.0, Retained::as_ptr(label).cast()) != 0
                })
            };
            if leaf_roles.iter().any(matches_role) {
                continue;
            }
            let explicit_list = matches_role(&table) || matches_role(&outline);
            let is_scroll_area = matches_role(&scroll_area);
            if (depth >= 2 || explicit_list || is_scroll_area)
                && let Some(rect) = ax_rect(element)
            {
                let right = rect.x + rect.width;
                let bottom = rect.y + rect.height;
                if depth >= 2
                    && ((rect.width > 0.0 && right <= settings_cg.x + sidebar + 16.0)
                        || bottom <= settings_cg.y + 56.0)
                {
                    continue;
                }
                let inside_pane = rect.x >= settings_cg.x + sidebar - 36.0
                    && right <= settings_cg.x + settings_cg.width + 4.0
                    && rect.y >= settings_cg.y + 44.0
                    && bottom <= settings_cg.y + settings_cg.height + 2.0
                    && rect.width >= MIN_LIST_WIDTH
                    && rect.height >= 16.0;
                if inside_pane {
                    if explicit_list
                        && list.is_none_or(|(best, _)| {
                            rect.y < best.y
                                || (rect.y == best.y
                                    && rect.width * rect.height > best.width * best.height)
                        })
                    {
                        list = Some((rect, element));
                    } else if is_scroll_area
                        && rect.height < settings_cg.height - 140.0
                        && compact_scroll_area.is_none_or(|best| rect.y < best.y)
                    {
                        compact_scroll_area = Some(rect);
                    }
                }
            }
            if !explicit_list
                && depth < MAX_DEPTH
                && visited + queue.len() < MAX_NODES
                && let Some(children) = ax_children(element)
            {
                let remaining = (MAX_NODES - visited - queue.len()) as isize;
                for index in 0..unsafe { CFArrayGetCount(children.0) }.min(remaining) {
                    let child = unsafe { CFArrayGetValueAtIndex(children.0, index) };
                    if !child.is_null() {
                        queue.push_back((child, depth + 1));
                    }
                }
                child_arrays.push(children);
            }
        }

        if let Some((rect, element)) = list {
            return Some((rect, CfOwned::new(unsafe { CFRetain(element) })));
        }
        compact_scroll_area.map(|rect| (rect, None))
    }

    fn ax_children(element: *const c_void) -> Option<CfOwned> {
        let children = ax_attribute(element, "AXChildren")?;
        (unsafe { CFGetTypeID(children.0) == CFArrayGetTypeID() }).then_some(children)
    }

    fn ax_text_matches(value: &CfOwned, matches: impl FnOnce(&str) -> bool) -> bool {
        unsafe {
            CFGetTypeID(value.0) == CFStringGetTypeID()
                && matches(&(&*value.0.cast::<NSString>()).to_string())
        }
    }

    pub fn system_settings_top_list_tuka_state() -> Option<PrivacyListTukaState> {
        if !unsafe { AXIsProcessTrusted() } {
            return None;
        }
        let (pid, settings_cg) = find_system_settings_window_cg()?;
        let (_, list) = find_system_settings_privacy_list_cg(pid, settings_cg)?;
        let list = list?;
        let mut state = PrivacyListTukaState::default();
        let Some(rows) = ax_children(list.0) else {
            return Some(state);
        };
        let deadline = Instant::now() + Duration::from_millis(150);
        let row_role = NSString::from_str("AXRow");
        for index in 0..unsafe { CFArrayGetCount(rows.0) }.min(50) {
            if Instant::now() >= deadline {
                break;
            }
            let row = unsafe { CFArrayGetValueAtIndex(rows.0, index) };
            if !ax_attribute(row, "AXRole").is_some_and(|role| unsafe {
                CFEqual(role.0, Retained::as_ptr(&row_role).cast()) != 0
            }) {
                continue;
            }

            // SwiftUI can wrap the app label and toggle in cells or groups.
            inspect_tuka_row(row, 0, deadline, &mut state);
            if state.enabled {
                break;
            }
        }
        Some(state)
    }

    fn inspect_tuka_row(
        element: *const c_void,
        depth: usize,
        deadline: Instant,
        state: &mut PrivacyListTukaState,
    ) {
        if Instant::now() >= deadline || state.enabled {
            return;
        }
        let identifier = ax_attribute(element, "AXIdentifier");
        let value = ax_attribute(element, "AXValue");
        let is_tuka_toggle = identifier
            .as_ref()
            .is_some_and(|id| ax_text_matches(id, |id| id.contains("Tuka_Toggle")));
        state.present |= identifier
            .as_ref()
            .is_some_and(|id| ax_text_matches(id, |id| id.contains("Tuka")))
            || ax_attribute(element, "AXTitle")
                .as_ref()
                .is_some_and(|title| ax_text_matches(title, |title| title == "Tuka"))
            || value
                .as_ref()
                .is_some_and(|value| ax_text_matches(value, |value| value == "Tuka"));
        state.enabled |= is_tuka_toggle
            && value.as_ref().is_some_and(|value| unsafe {
                let mut number = 0_i32;
                CFEqual(value.0, kCFBooleanTrue) != 0
                    || (CFGetTypeID(value.0) == CFNumberGetTypeID()
                        && CFNumberGetValue(
                            value.0,
                            CF_NUMBER_SINT32_TYPE,
                            (&raw mut number).cast(),
                        ) != 0
                        && number == 1)
            });

        if depth < 3
            && let Some(children) = ax_children(element)
        {
            for index in 0..unsafe { CFArrayGetCount(children.0) }.min(16) {
                let child = unsafe { CFArrayGetValueAtIndex(children.0, index) };
                inspect_tuka_row(child, depth + 1, deadline, state);
            }
        }
    }

    pub fn check_permissions() -> MacOsPermissionStatus {
        // mac-ctl targets macOS 14. Don't probe TCC or offer grants for an
        // unavailable controller on Monterey and Ventura.
        if !objc2::available!(macos = 14.0) {
            return MacOsPermissionStatus::default();
        }
        MacOsPermissionStatus {
            supported: true,
            accessibility: unsafe { AXIsProcessTrusted() },
            screen_recording: unsafe { CGPreflightScreenCaptureAccess() },
            app_bundle_path: resolve_app_bundle_path(),
        }
    }

    pub fn supports_floating_drag_bar() -> bool {
        // macOS 27.3 redesigned privacy permission granting; skip the floating drag bar there.
        objc2::available!(macos = 14.0) && !objc2::available!(macos = 27.3)
    }

    #[link(name = "ExecutionPolicy", kind = "framework")]
    unsafe extern "C" {}

    pub fn developer_tool_status() -> DeveloperToolStatus {
        // Query only. requestDeveloperToolAccess would add an entry in Settings.
        // Drop the object after each check to release its XPC connection.
        let Some(class) = objc2::runtime::AnyClass::get(c"EPDeveloperTool") else {
            return DeveloperToolStatus::Unknown;
        };
        let tool: Option<Retained<NSObject>> = unsafe { msg_send![class, new] };
        let Some(tool) = tool else {
            return DeveloperToolStatus::Unknown;
        };
        DeveloperToolStatus::from_raw(unsafe { msg_send![&*tool, authorizationStatus] })
    }

    pub fn open_settings_pane(target: PrivacyTarget) {
        let pane = match target {
            PrivacyTarget::Desktop(PermissionPane::Accessibility) => "Privacy_Accessibility",
            PrivacyTarget::Desktop(PermissionPane::ScreenRecording) => "Privacy_ScreenCapture",
            PrivacyTarget::DeveloperTools => "Privacy_DevTools",
        };
        let address = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
        if NSURL::URLWithString(&NSString::from_str(&address))
            .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
        {
            return;
        }
        let _ = Command::new("/usr/bin/open").arg(address).spawn();
    }

    #[repr(C)]
    struct CGColor {
        _opaque: [u8; 0],
    }

    // Match CGColorRef's Objective-C encoding when messaging NSColor and CALayer.
    unsafe impl RefEncode for CGColor {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
    }

    fn view_rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    fn close_button_frame(width: f64) -> NSRect {
        view_rect(width - 34.0, 11.0, 26.0, 26.0)
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    enum DragPhase {
        #[default]
        Idle,
        Pressed(NSPoint),
        InSession,
    }

    #[derive(Default)]
    struct DragViewIvars {
        app_path: RefCell<PathBuf>,
        phase: Cell<DragPhase>,
    }

    impl DragViewIvars {
        fn press(&self, origin: NSPoint) -> bool {
            if self.phase.get() != DragPhase::Idle {
                return false;
            }
            self.phase.set(DragPhase::Pressed(origin));
            true
        }

        fn begin_session(&self, location: NSPoint) -> bool {
            let DragPhase::Pressed(origin) = self.phase.get() else {
                return false;
            };
            if (location.x - origin.x).hypot(location.y - origin.y) < 3.0 {
                return false;
            }
            // AppKit can deliver more mouse events before the session ends.
            self.phase.set(DragPhase::InSession);
            true
        }

        fn finish(&self) -> bool {
            self.phase.replace(DragPhase::Idle) != DragPhase::Idle
        }
    }

    #[test]
    fn floating_drag_blocks_reentry_and_recovers_after_cancel_or_rejection() {
        let drag = DragViewIvars::default();
        let origin = NSPoint::new(10.0, 10.0);
        let moved = NSPoint::new(13.0, 10.0);
        assert!(drag.press(origin));
        assert!(!drag.begin_session(NSPoint::new(11.0, 11.0)));
        assert!(drag.begin_session(moved));
        assert!(!drag.press(origin));
        assert!(!drag.begin_session(moved));
        assert_eq!(drag.phase.get(), DragPhase::InSession);

        // AppKit rejected or ended the drag. Pop the cursor exactly once.
        assert!(drag.finish());
        assert!(!drag.finish());
        assert!(!drag.begin_session(moved));
        assert!(drag.press(origin));
        assert!(drag.begin_session(moved));
        assert!(drag.finish());
    }

    define_class!(
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        #[ivars = DragViewIvars]
        struct TukaFloatingDragView;

        impl TukaFloatingDragView {
            #[unsafe(method(acceptsFirstMouse:))]
            fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
                true
            }

            #[unsafe(method_id(hitTest:))]
            fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
                let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: point] };
                // Route icon, title, and pill hits to the drag view, while preserving the close button.
                hit.map(|view| {
                    if view.isKindOfClass(NSButton::class()) {
                        view
                    } else {
                        self.as_super().retain()
                    }
                })
            }

            #[unsafe(method(resetCursorRects))]
            fn reset_cursor_rects(&self) {
                unsafe { let _: () = msg_send![super(self), resetCursorRects]; }
                let bounds = self.bounds();
                let close = close_button_frame(bounds.size.width);
                let right = close.origin.x + close.size.width;
                let top = close.origin.y + close.size.height;
                let cursor = NSCursor::openHandCursor();
                for rect in [
                    view_rect(0.0, 0.0, close.origin.x, bounds.size.height),
                    view_rect(right, 0.0, bounds.size.width - right, bounds.size.height),
                    view_rect(close.origin.x, 0.0, close.size.width, close.origin.y),
                    view_rect(close.origin.x, top, close.size.width, bounds.size.height - top),
                ] {
                    self.addCursorRect_cursor(rect, &cursor);
                }
            }

            #[unsafe(method(mouseDown:))]
            fn mouse_down(&self, event: &NSEvent) {
                if self.ivars().press(event.locationInWindow()) {
                    NSCursor::closedHandCursor().push();
                }
            }

            #[unsafe(method(mouseDragged:))]
            fn mouse_dragged(&self, event: &NSEvent) {
                let location = event.locationInWindow();
                if !self.ivars().begin_session(location) {
                    return;
                }

                let path = NSString::from_str(&self.ivars().app_path.borrow().to_string_lossy());
                let url = NSURL::fileURLWithPath(&path);
                let item = NSDraggingItem::initWithPasteboardWriter(
                    NSDraggingItem::alloc(),
                    ProtocolObject::from_ref(&*url),
                );
                let icon = app_icon(&path);
                let point = self.convertPoint_fromView(location, None);
                let frame = NSRect::new(
                    NSPoint::new(point.x - 18.0, point.y - 18.0),
                    NSSize::new(36.0, 36.0),
                );
                // AppKit accepts NSImage as dragging item contents.
                unsafe {
                    item.setDraggingFrame_contents(frame, icon.as_deref().map(|image| image.as_ref()));
                }
                let items = NSArray::from_retained_slice(&[item]);
                // Despite the nonnull SDK annotation, AppKit returns nil when
                // the previous drag is still winding down. The generated
                // Retained<NSDraggingSession> binding would panic on nil.
                let source: &ProtocolObject<dyn NSDraggingSource> = ProtocolObject::from_ref(self);
                let session: Option<Retained<NSDraggingSession>> = unsafe {
                    msg_send![self, beginDraggingSessionWithItems: &*items, event: event, source: source]
                };
                if let Some(session) = session {
                    session.setAnimatesToStartingPositionsOnCancelOrFail(false);
                } else {
                    self.finish_drag();
                }
            }

            #[unsafe(method(mouseUp:))]
            fn mouse_up(&self, _event: &NSEvent) {
                // A mouse-up may precede draggingSession:endedAtPoint:operation:.
                if matches!(self.ivars().phase.get(), DragPhase::Pressed(_)) {
                    self.finish_drag();
                }
            }
        }

        unsafe impl NSObjectProtocol for TukaFloatingDragView {}

        unsafe impl NSDraggingSource for TukaFloatingDragView {
            #[unsafe(method(draggingSession:endedAtPoint:operation:))]
            fn dragging_ended(
                &self,
                _session: &NSDraggingSession,
                _point: NSPoint,
                operation: NSDragOperation,
            ) {
                let _self = self.retain();
                self.finish_drag();
                if !operation.is_empty()
                    && FLOATING_DRAG_BAR.with_borrow(|bar| {
                        bar.as_ref().is_some_and(|bar| std::ptr::eq(&*bar.drag_view, self))
                    })
                {
                    hide_floating_drag_bar();
                }
            }

            #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
            fn source_operation_mask(
                &self,
                _session: &NSDraggingSession,
                _context: NSDraggingContext,
            ) -> NSDragOperation {
                NSDragOperation::Copy | NSDragOperation::Link | NSDragOperation::Generic
            }
        }
    );

    impl TukaFloatingDragView {
        fn finish_drag(&self) {
            if self.ivars().finish() {
                NSCursor::closedHandCursor().pop();
            }
        }
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        struct TukaFloatingBarCloseTarget;

        impl TukaFloatingBarCloseTarget {
            #[unsafe(method(closeFloatingBar:))]
            fn close_floating_bar(&self, _sender: &NSButton) {
                // The target is owned by the state being removed.
                let _target = self.retain();
                hide_floating_drag_bar();
            }
        }
    );

    struct FloatingDragBarState {
        panel: Retained<NSPanel>,
        background: Retained<NSVisualEffectView>,
        drag_view: Retained<TukaFloatingDragView>,
        icon_view: Retained<NSImageView>,
        title_label: Retained<NSTextField>,
        pill_view: Retained<NSView>,
        pill_label: Retained<NSTextField>,
        close_button: Retained<NSButton>,
        pane: PrivacyTarget,
        direction: Cell<FloatingBarDragDirection>,
        granted: Cell<bool>,
        _close_target: Retained<TukaFloatingBarCloseTarget>,
    }

    thread_local! {
        static FLOATING_DRAG_BAR: RefCell<Option<FloatingDragBarState>> = const { RefCell::new(None) };
    }

    fn app_icon(path: &NSString) -> Option<Retained<NSImage>> {
        let icon = NSWorkspace::sharedWorkspace().iconForFile(path);
        if icon.isValid() {
            Some(icon)
        } else {
            crate::mac_icon::load_app_icon()
        }
    }

    impl FloatingDragBarState {
        fn new(
            mtm: MainThreadMarker,
            position: ScreenRect,
            pane: PrivacyTarget,
            direction: FloatingBarDragDirection,
        ) -> Self {
            let frame = view_rect(0.0, 0.0, position.width, position.height);
            let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
                NSPanel::alloc(mtm),
                view_rect(position.x, position.y, position.width, position.height),
                NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                NSBackingStoreType::Buffered,
                false,
            );
            panel.setAlphaValue(0.0);
            panel.setOpaque(false);
            panel.setBackgroundColor(Some(&NSColor::clearColor()));
            panel.setHasShadow(true);
            panel.setFloatingPanel(true);
            panel.setHidesOnDeactivate(false);
            panel.setLevel(NSFloatingWindowLevel);
            panel.setCollectionBehavior(
                NSWindowCollectionBehavior::MoveToActiveSpace
                    | NSWindowCollectionBehavior::FullScreenAuxiliary,
            );
            unsafe { panel.setReleasedWhenClosed(false) };

            let background =
                NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
            background.setMaterial(NSVisualEffectMaterial::ContentBackground);
            background.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
            background.setState(NSVisualEffectState::Active);
            background.setWantsLayer(true);
            // Use Objective-C selectors for the layer and CGColor without adding dependencies.
            unsafe {
                let layer: Option<Retained<AnyObject>> = msg_send![&background, layer];
                if let Some(layer) = layer {
                    let accent = NSColor::controlAccentColor().colorWithAlphaComponent(0.42);
                    let border: *const CGColor = msg_send![&accent, CGColor];
                    let _: () = msg_send![&layer, setCornerRadius: 10.0_f64];
                    let _: () = msg_send![&layer, setMasksToBounds: Bool::YES];
                    let _: () = msg_send![&layer, setBorderWidth: 1.0_f64];
                    let _: () = msg_send![&layer, setBorderColor: border];
                }
            }

            let drag_view: Retained<TukaFloatingDragView> = unsafe {
                msg_send![super(TukaFloatingDragView::alloc(mtm).set_ivars(DragViewIvars::default())), initWithFrame: frame]
            };
            let icon_view = NSImageView::initWithFrame(
                NSImageView::alloc(mtm),
                view_rect(12.0, 11.0, 26.0, 26.0),
            );
            drag_view.addSubview(&icon_view);

            let title_label = NSTextField::labelWithString(&NSString::from_str("Tuka"), mtm);
            title_label.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
            title_label.setTextColor(Some(&NSColor::labelColor()));
            drag_view.addSubview(&title_label);

            let pill_view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
            pill_view.setWantsLayer(true);
            unsafe {
                let layer: Option<Retained<AnyObject>> = msg_send![&pill_view, layer];
                if let Some(layer) = layer {
                    let _: () = msg_send![&layer, setCornerRadius: 11.0_f64];
                }
            }
            let pill_label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
            pill_label.setFont(Some(&NSFont::systemFontOfSize(11.5)));
            pill_view.addSubview(&pill_label);
            drag_view.addSubview(&pill_view);

            let close_target: Retained<TukaFloatingBarCloseTarget> =
                unsafe { msg_send![TukaFloatingBarCloseTarget::alloc(mtm), init] };
            let button =
                NSButton::initWithFrame(NSButton::alloc(mtm), close_button_frame(position.width));
            button.setTitle(&NSString::from_str("×"));
            button.setFont(Some(&NSFont::systemFontOfSize(16.0)));
            button.setBordered(false);
            button.setToolTip(Some(&NSString::from_str("关闭")));
            unsafe {
                let _: () = msg_send![&button, setAccessibilityLabel: &*NSString::from_str("关闭")];
                button.setTarget(Some(close_target.as_ref()));
                button.setAction(Some(sel!(closeFloatingBar:)));
            }
            drag_view.addSubview(&button);

            background.addSubview(&drag_view);
            panel.setContentView(Some(&background));

            Self {
                panel,
                background,
                drag_view,
                icon_view,
                title_label,
                pill_view,
                pill_label,
                close_button: button,
                pane,
                direction: Cell::new(direction),
                granted: Cell::new(false),
                _close_target: close_target,
            }
        }

        fn layout(&self, width: f64) {
            let bounds = view_rect(0.0, 0.0, width, BAR_HEIGHT);
            self.background.setFrame(bounds);
            self.drag_view.setFrame(bounds);
            let close = close_button_frame(width);
            self.title_label.sizeToFit();
            let title = self.title_label.frame().size;
            self.title_label.setFrame(view_rect(
                46.0,
                ((BAR_HEIGHT - title.height) / 2.0).round(),
                title.width,
                title.height,
            ));
            self.pill_label.sizeToFit();
            let label = self.pill_label.frame().size;
            let pill_width = label.width.ceil() + 20.0;
            self.pill_view.setFrame(view_rect(
                close.origin.x - 8.0 - pill_width,
                13.0,
                pill_width,
                22.0,
            ));
            self.pill_label.setFrame(view_rect(
                (pill_width - label.width) / 2.0,
                ((22.0 - label.height) / 2.0).round(),
                label.width,
                label.height,
            ));
            self.close_button.setFrame(close);
            self.panel.invalidateCursorRectsForView(&self.drag_view);
        }

        fn set_pill(&self, label: &str, color: &NSColor) {
            self.pill_label.setStringValue(&NSString::from_str(label));
            self.pill_label.setTextColor(Some(color));
            unsafe {
                let layer: Option<Retained<AnyObject>> = msg_send![&self.pill_view, layer];
                if let Some(layer) = layer {
                    let tint = color.colorWithAlphaComponent(0.12);
                    let fill: *const CGColor = msg_send![&tint, CGColor];
                    let _: () = msg_send![&layer, setBackgroundColor: fill];
                }
            }
            self.layout(self.drag_view.frame().size.width);
        }
    }

    fn animate_alpha(panel: &NSPanel, alpha: f64) {
        NSAnimationContext::beginGrouping();
        NSAnimationContext::currentContext().setDuration(FLOATING_BAR_FADE_MS as f64 / 1000.0);
        unsafe {
            let animator: Retained<AnyObject> = msg_send![panel, animator];
            let _: () = msg_send![&animator, setAlphaValue: alpha];
        }
        NSAnimationContext::endGrouping();
    }

    pub fn show_floating_drag_bar(app_path: &Path, pane: PrivacyTarget) {
        hide_floating_drag_bar();
        if !supports_floating_drag_bar() {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(placement) = floating_bar_placement(mtm) else {
            return;
        };
        let state = FloatingDragBarState::new(mtm, placement.frame, pane, placement.drag_direction);
        state
            .drag_view
            .ivars()
            .app_path
            .replace(app_path.to_path_buf());
        let icon = app_icon(&NSString::from_str(&app_path.to_string_lossy()));
        state.icon_view.setImage(icon.as_deref());
        state.set_pill(
            floating_bar_pill_label(pane, placement.drag_direction),
            &NSColor::controlAccentColor(),
        );
        let panel = state.panel.clone();
        FLOATING_DRAG_BAR.with_borrow_mut(|slot| *slot = Some(state));
        panel.orderFrontRegardless();
        animate_alpha(&panel, 1.0);
    }

    pub fn show_floating_drag_bar_granted() {
        FLOATING_DRAG_BAR.with_borrow(|state| {
            if let Some(state) = state {
                state.granted.set(true);
                state.set_pill("✓ 已授权", &NSColor::systemGreenColor());
            }
        });
    }

    pub fn fade_out_floating_drag_bar() {
        FLOATING_DRAG_BAR.with_borrow(|state| {
            if let Some(state) = state {
                animate_alpha(&state.panel, 0.0);
            }
        });
    }

    pub fn hide_floating_drag_bar() {
        if let Some(state) = FLOATING_DRAG_BAR.with_borrow_mut(Option::take) {
            state.drag_view.finish_drag();
            state.panel.orderOut(None);
        }
    }

    pub fn is_floating_drag_bar_visible() -> bool {
        FLOATING_DRAG_BAR
            .with_borrow(|state| state.as_ref().is_some_and(|state| state.panel.isVisible()))
    }

    pub fn is_floating_drag_bar_dragging() -> bool {
        FLOATING_DRAG_BAR.with_borrow(|state| {
            state
                .as_ref()
                .is_some_and(|state| state.drag_view.ivars().phase.get() != DragPhase::Idle)
        })
    }

    pub fn reposition_floating_drag_bar() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        if !is_floating_drag_bar_visible() || is_floating_drag_bar_dragging() {
            return;
        }
        let Some(placement) = floating_bar_placement(mtm) else {
            hide_floating_drag_bar();
            return;
        };
        let frame = placement.frame;
        FLOATING_DRAG_BAR.with_borrow(|state| {
            if let Some(state) = state {
                let current = ScreenRect::from(state.panel.frame());
                let width_changed = (current.width - frame.width).abs() > 2.0;
                if width_changed
                    || (current.x - frame.x).abs() > 2.0
                    || (current.y - frame.y).abs() > 2.0
                {
                    let width = if width_changed {
                        frame.width
                    } else {
                        current.width
                    };
                    state
                        .panel
                        .setFrame_display(view_rect(frame.x, frame.y, width, frame.height), true);
                    if width_changed {
                        state.layout(width);
                    }
                }
                if !state.granted.get() && state.direction.replace(placement.drag_direction) != placement.drag_direction {
                    state.set_pill(
                        floating_bar_pill_label(state.pane, placement.drag_direction),
                        &NSColor::controlAccentColor(),
                    );
                }
            }
        });
    }

    pub fn is_system_settings_window_visible() -> bool {
        find_system_settings_window_cg().is_some()
    }

    fn floating_bar_placement(mtm: MainThreadMarker) -> Option<FloatingBarPlacement> {
        let (pid, settings_cg) = find_system_settings_window_cg()?;
        let screens = NSScreen::screens(mtm);
        let primary_height = screens.firstObject()?.frame().size.height;
        let settings = cg_rect_to_cocoa(settings_cg, primary_height);
        let privacy_list_rect = unsafe { AXIsProcessTrusted() }
            .then(|| find_system_settings_privacy_list_cg(pid, settings_cg))
            .flatten()
            .map(|(rect, _)| cg_rect_to_cocoa(rect, primary_height));
        // Pick the display with the most Settings window area, including windows spanning displays.
        let screen = screens
            .iter()
            .filter_map(|screen| {
                let frame = ScreenRect::from(screen.frame());
                let width = (frame.x + frame.width).min(settings.x + settings.width)
                    - frame.x.max(settings.x);
                let height = (frame.y + frame.height).min(settings.y + settings.height)
                    - frame.y.max(settings.y);
                (width > 0.0 && height > 0.0).then_some((width * height, screen))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, screen)| screen)?;
        let anchor = FloatingBarAnchor {
            settings_window: settings,
            privacy_list_rect,
        };
        let visible = screen.visibleFrame().into();
        Some(compute_floating_bar_placement(
            Some(anchor),
            visible,
            BAR_HEIGHT,
        ))
    }

    impl From<NSRect> for ScreenRect {
        fn from(rect: NSRect) -> Self {
            Self {
                x: rect.origin.x,
                y: rect.origin.y,
                width: rect.size.width,
                height: rect.size.height,
            }
        }
    }

    fn find_system_settings_window_cg() -> Option<(i32, ScreenRect)> {
        const ON_SCREEN_ONLY: u32 = 1 << 0;
        const EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;

        let running = NSRunningApplication::runningApplicationsWithBundleIdentifier(
            &NSString::from_str("com.apple.systempreferences"),
        );
        let pid = running.firstObject()?.processIdentifier();

        // The returned array owns the window dictionaries and their values until CFRelease.
        unsafe {
            let windows = CfOwned::new(CGWindowListCopyWindowInfo(
                ON_SCREEN_ONLY | EXCLUDE_DESKTOP_ELEMENTS,
                0,
            ))?;
            for index in 0..CFArrayGetCount(windows.0) {
                let window = CFArrayGetValueAtIndex(windows.0, index);
                let number = |key| {
                    let value = CFDictionaryGetValue(window, key);
                    let mut result = 0_i32;
                    (!value.is_null()
                        && CFNumberGetValue(value, CF_NUMBER_SINT32_TYPE, (&raw mut result).cast())
                            != 0)
                        .then_some(result)
                };
                if number(kCGWindowOwnerPID) != Some(pid) || number(kCGWindowLayer) != Some(0) {
                    continue;
                }
                let bounds = CFDictionaryGetValue(window, kCGWindowBounds);
                let mut rect = NSRect::ZERO;
                if bounds.is_null() || !CGRectMakeWithDictionaryRepresentation(bounds, &mut rect) {
                    continue;
                }
                let rect = ScreenRect::from(rect);
                if rect.width >= 300.0 && rect.height >= 200.0 {
                    return Some((pid, rect));
                }
            }
        }
        None
    }

    pub fn relaunch_app(app_path: Option<&Path>) -> bool {
        let Some(target) = app_path
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_exe().ok())
        else {
            return false;
        };
        Command::new("/bin/sh")
            .args(["-c", "sleep 0.4; /usr/bin/open -n \"$1\"", "_"])
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    }

    fn tcc_signature_state_path() -> PathBuf {
        crate::instance::resolve_data_dir().join("macos-tcc-signatures.json")
    }

    fn load_tcc_signature_state() -> TccSignatureState {
        let path = tcc_signature_state_path();
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save_tcc_signature_state(state: &TccSignatureState) {
        let path = tcc_signature_state_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(state) {
            let tmp_path = path.with_extension("json.tmp");
            if std::fs::write(&tmp_path, json).is_ok() {
                let _ = std::fs::rename(tmp_path, path);
            }
        }
    }

    fn read_app_signing_requirement(app_path: &Path) -> Option<String> {
        let output = Command::new("/usr/bin/codesign")
            .args(["-d", "-r-"])
            .arg(app_path)
            .output()
            .ok()?;
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        parse_codesign_designated_requirement(&combined)
    }

    fn current_app_signing_requirement(app_path: Option<&Path>) -> Option<String> {
        static CACHED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        CACHED
            .get_or_init(|| {
                let target = app_path
                    .map(Path::to_path_buf)
                    .or_else(resolve_app_bundle_path)
                    .or_else(|| std::env::current_exe().ok())?;
                read_app_signing_requirement(&target)
            })
            .clone()
    }

    fn run_tcc_reset_targets(targets: &[(&'static str, String, bool)]) -> Result<(), String> {
        let mut errors = Vec::new();
        for (service, bundle_id, required) in targets {
            let output = Command::new("/usr/bin/tccutil")
                .args(["reset", service, bundle_id])
                .output();
            match output {
                Ok(out) if out.status.success() => {}
                Ok(out) if *required => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                    let detail = if stderr.is_empty() {
                        format!("exit {}", out.status)
                    } else {
                        stderr
                    };
                    errors.push(format!("{service} ({bundle_id}): {detail}"));
                }
                Err(err) if *required => {
                    errors.push(format!("{service} ({bundle_id}): {err}"));
                }
                _ => {}
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("；"))
        }
    }

    pub fn record_observed_permissions(status: &MacOsPermissionStatus) {
        if !status.supported {
            return;
        }
        let Some(current_sig) = current_app_signing_requirement(status.app_bundle_path.as_deref())
        else {
            return;
        };
        let mut state = load_tcc_signature_state();
        if apply_observed_permissions(&mut state, status, &current_sig) {
            save_tcc_signature_state(&state);
        }
    }

    pub fn prepare_ungranted_pane_before_open(
        pane: PermissionPane,
        app_path: Option<&Path>,
    ) -> Result<StaleTccCleanupOutcome, String> {
        let status = check_permissions();
        if !status.supported || status.is_pane_granted(pane) {
            return Ok(StaleTccCleanupOutcome::Unchanged);
        }
        let Some(current_sig) =
            current_app_signing_requirement(app_path.or(status.app_bundle_path.as_deref()))
        else {
            return Ok(StaleTccCleanupOutcome::Unchanged);
        };
        let mut state = load_tcc_signature_state();
        let decision = evaluate_stale_tcc_before_open(&state, pane, &current_sig, false);
        match decision {
            StaleTccDecision::Keep => Ok(StaleTccCleanupOutcome::Unchanged),
            StaleTccDecision::ResetInitialUntrusted => {
                let targets = tcc_reset_targets_for_pane(pane, Some(DEFAULT_MACOS_BUNDLE_ID));
                run_tcc_reset_targets(&targets)?;
                apply_pane_cleaned(&mut state, pane, &current_sig);
                save_tcc_signature_state(&state);
                Ok(StaleTccCleanupOutcome::ClearedInitial)
            }
            StaleTccDecision::ResetAfterSignatureChange => {
                let targets = tcc_reset_targets_for_pane(pane, Some(DEFAULT_MACOS_BUNDLE_ID));
                run_tcc_reset_targets(&targets)?;
                apply_pane_cleaned(&mut state, pane, &current_sig);
                save_tcc_signature_state(&state);
                Ok(StaleTccCleanupOutcome::ClearedAfterSignatureChange)
            }
        }
    }

    pub fn reset_stale_permissions() -> Result<(), String> {
        let targets = tcc_reset_targets(Some(DEFAULT_MACOS_BUNDLE_ID));
        run_tcc_reset_targets(&targets)?;
        if let Some(current_sig) = current_app_signing_requirement(None) {
            let mut state = load_tcc_signature_state();
            apply_all_reset(&mut state, &current_sig);
            save_tcc_signature_state(&state);
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;

    pub fn check_permissions() -> MacOsPermissionStatus {
        MacOsPermissionStatus {
            app_bundle_path: resolve_app_bundle_path(),
            ..Default::default()
        }
    }

    pub fn system_settings_top_list_tuka_state() -> Option<PrivacyListTukaState> {
        None
    }

    pub fn developer_tool_status() -> DeveloperToolStatus {
        DeveloperToolStatus::Unknown
    }
    pub fn open_settings_pane(_: PrivacyTarget) {}
    pub fn supports_floating_drag_bar() -> bool {
        false
    }
    pub fn show_floating_drag_bar(_: &Path, _: PrivacyTarget) {}
    pub fn show_floating_drag_bar_granted() {}
    pub fn fade_out_floating_drag_bar() {}
    pub fn is_system_settings_window_visible() -> bool {
        false
    }
    pub fn is_floating_drag_bar_visible() -> bool {
        false
    }
    pub fn is_floating_drag_bar_dragging() -> bool {
        false
    }
    pub fn reposition_floating_drag_bar() {}
    pub fn hide_floating_drag_bar() {}
    pub fn relaunch_app(_: Option<&Path>) -> bool {
        false
    }
    pub fn record_observed_permissions(_: &MacOsPermissionStatus) {}
    pub fn prepare_ungranted_pane_before_open(
        _: PermissionPane,
        _: Option<&Path>,
    ) -> Result<StaleTccCleanupOutcome, String> {
        Ok(StaleTccCleanupOutcome::Unchanged)
    }
    pub fn reset_stale_permissions() -> Result<(), String> {
        Err("当前平台不支持撤销 macOS TCC 权限授权".into())
    }
}

pub use platform::*;

#[cfg(test)]
mod tests {
    use super::*;

    const VISIBLE_FRAME: ScreenRect = ScreenRect {
        x: 100.0,
        y: 24.0,
        width: 1200.0,
        height: 800.0,
    };
    const SETTINGS_WINDOW: ScreenRect = ScreenRect {
        x: 300.0,
        y: 240.0,
        width: 700.0,
        height: 500.0,
    };

    const LIST: ScreenRect = ScreenRect {
        x: 530.0,
        y: 390.0,
        width: 430.0,
        height: 280.0,
    };

    #[test]
    fn positions_floating_bar_inside_settings_directly_below_privacy_list() {
        let anchor = FloatingBarAnchor {
            settings_window: SETTINGS_WINDOW,
            privacy_list_rect: Some(LIST),
        };
        assert_eq!(
            compute_floating_bar_frame(Some(anchor), VISIBLE_FRAME, BAR_HEIGHT),
            ScreenRect {
                x: 530.0,
                y: 340.0,
                width: 430.0,
                height: 48.0
            }
        );
    }

    #[test]
    fn fits_macos_27_screen_recording_bar_below_the_configured_apps() {
        let settings_cg = ScreenRect {
            x: 953.0,
            y: 230.0,
            width: 740.0,
            height: 736.0,
        };
        let outline_cg = ScreenRect {
            x: 1205.0,
            y: 335.0,
            width: 468.0,
            height: 80.0,
        };
        let primary_screen_height = 1080.0;
        let settings_window = cg_rect_to_cocoa(settings_cg, primary_screen_height);
        let bar = compute_floating_bar_frame(
            Some(FloatingBarAnchor {
                settings_window,
                privacy_list_rect: Some(cg_rect_to_cocoa(outline_cg, primary_screen_height)),
            }),
            ScreenRect {
                x: 0.0,
                y: 0.0,
                width: 1920.0,
                height: primary_screen_height,
            },
            BAR_HEIGHT,
        );

        assert_eq!((bar.x, bar.width), (1205.0, 468.0));
        assert_eq!(primary_screen_height - bar.y - bar.height, 417.0);
        assert!(bar.y >= settings_window.y + 10.0);
    }

    #[test]
    fn caps_bar_width_for_wide_lists() {
        let anchor = FloatingBarAnchor {
            settings_window: SETTINGS_WINDOW,
            privacy_list_rect: Some(ScreenRect {
                width: 600.0,
                ..LIST
            }),
        };
        let bar = compute_floating_bar_frame(Some(anchor), VISIBLE_FRAME, BAR_HEIGHT);
        assert_eq!((bar.x, bar.width), (570.0, 520.0));
    }

    #[test]
    fn positions_floating_bar_below_settings_when_list_leaves_too_little_room_inside() {
        let anchor = FloatingBarAnchor {
            settings_window: SETTINGS_WINDOW,
            privacy_list_rect: Some(ScreenRect { y: 299.0, ..LIST }),
        };
        let frame = compute_floating_bar_frame(Some(anchor), VISIBLE_FRAME, BAR_HEIGHT);
        assert_eq!(
            frame,
            ScreenRect {
                x: 530.0,
                y: 180.0,
                width: 430.0,
                height: 48.0
            }
        );
        assert!(frame.y + frame.height < SETTINGS_WINDOW.y);
    }

    #[test]
    fn aligns_floating_bar_below_right_pane_without_ax() {
        let anchor = FloatingBarAnchor {
            settings_window: SETTINGS_WINDOW,
            privacy_list_rect: None,
        };
        assert_eq!(
            compute_floating_bar_frame(Some(anchor), VISIBLE_FRAME, BAR_HEIGHT),
            ScreenRect {
                x: 552.0,
                y: 180.0,
                width: 428.0,
                height: 48.0
            }
        );
    }

    #[test]
    fn places_floating_bar_above_settings_when_bottom_space_is_tight() {
        let anchor = FloatingBarAnchor {
            settings_window: ScreenRect {
                x: -300.0,
                y: 80.0,
                ..SETTINGS_WINDOW
            },
            privacy_list_rect: None,
        };
        let placement = compute_floating_bar_placement(Some(anchor), VISIBLE_FRAME, BAR_HEIGHT);
        // Bottom has insufficient space (80 - 48 - 12 = 20 < 36), so place above Settings (80 + 500 + 12 = 592).
        assert_eq!((placement.frame.x, placement.frame.y), (112.0, 592.0));
        assert_eq!(placement.drag_direction, FloatingBarDragDirection::Down);
        assert_eq!(
            floating_bar_pill_label(
                PrivacyTarget::Desktop(PermissionPane::Accessibility),
                placement.drag_direction
            ),
            "↓ 拖入下方「辅助功能」"
        );
        assert_eq!(
            floating_bar_pill_label(
                PrivacyTarget::Desktop(PermissionPane::ScreenRecording),
                placement.drag_direction
            ),
            "↓ 拖入下方「屏幕录制」"
        );

        let below_placement = compute_floating_bar_placement(
            Some(FloatingBarAnchor {
                settings_window: SETTINGS_WINDOW,
                privacy_list_rect: None,
            }),
            VISIBLE_FRAME,
            BAR_HEIGHT,
        );
        assert_eq!(below_placement.drag_direction, FloatingBarDragDirection::Up);
        assert_eq!(
            floating_bar_pill_label(
                PrivacyTarget::Desktop(PermissionPane::Accessibility),
                below_placement.drag_direction
            ),
            "↑ 拖入上方「辅助功能」"
        );
        assert_eq!(
            floating_bar_pill_label(
                PrivacyTarget::Desktop(PermissionPane::ScreenRecording),
                below_placement.drag_direction
            ),
            "↑ 拖入上方「屏幕录制」"
        );
    }

    #[test]
    fn clamps_floating_bar_to_visible_frame_margins() {
        for (settings_x, settings_y, settings_h, expected_x, expected_y) in [
            (-300.0, 40.0, 760.0, 112.0, 36.0),
            (1200.0, 900.0, 500.0, 860.0, 764.0),
        ] {
            let anchor = FloatingBarAnchor {
                settings_window: ScreenRect {
                    x: settings_x,
                    y: settings_y,
                    height: settings_h,
                    ..SETTINGS_WINDOW
                },
                privacy_list_rect: None,
            };
            let bar = compute_floating_bar_frame(Some(anchor), VISIBLE_FRAME, BAR_HEIGHT);
            assert_eq!((bar.x, bar.y), (expected_x, expected_y));
        }
    }

    #[test]
    fn uses_minimum_bar_width_for_narrow_panes() {
        let anchor = FloatingBarAnchor {
            settings_window: ScreenRect {
                width: 310.0,
                ..SETTINGS_WINDOW
            },
            privacy_list_rect: None,
        };
        let bar = compute_floating_bar_frame(Some(anchor), VISIBLE_FRAME, BAR_HEIGHT);
        assert_eq!((bar.x, bar.width), (295.0, 320.0));
    }

    #[test]
    fn converts_core_graphics_coordinates_using_primary_screen_height() {
        for (cg_y, cocoa_y) in [(120.0, 460.0), (-600.0, 1180.0), (1100.0, -520.0)] {
            let cg = ScreenRect {
                x: -800.0,
                y: cg_y,
                ..SETTINGS_WINDOW
            };
            assert_eq!(
                cg_rect_to_cocoa(cg, 1080.0),
                ScreenRect { y: cocoa_y, ..cg }
            );
        }
    }

    #[test]
    fn resolves_nearest_app_ancestor() {
        for (exe, bundle) in [
            (
                "/Applications/Tuka.app/Contents/MacOS/tuka",
                "/Applications/Tuka.app",
            ),
            (
                "/Users/me/My Apps/Tuka Preview.app/Contents/Helpers/bin",
                "/Users/me/My Apps/Tuka Preview.app",
            ),
            (
                "/Outer.app/Contents/Helpers/Inner.app/Contents/MacOS/bin",
                "/Outer.app/Contents/Helpers/Inner.app",
            ),
            ("Tuka.APP/Contents/MacOS/tuka", "Tuka.APP"),
        ] {
            assert_eq!(
                resolve_app_bundle_path_from_exe(Path::new(exe)),
                Some(PathBuf::from(bundle))
            );
        }
        for exe in [
            "/src/target/debug/tuka",
            "/tmp/Tuka.app.backup/Contents/bin",
            "/tmp/executable.app",
            "tuka",
        ] {
            assert_eq!(
                resolve_app_bundle_path_from_exe(Path::new(exe)),
                None,
                "{exe}"
            );
        }
    }

    #[test]
    fn developer_tools_drag_bar_only_guides_an_ungranted_app() {
        let control = MacOsPermissionStatus {
            supported: true,
            accessibility: true,
            screen_recording: true,
            ..Default::default()
        };
        let target = PrivacyTarget::DeveloperTools;
        assert!(control.all_granted());
        assert!(target.needs_drag_bar(&control, DeveloperToolStatus::NotGranted));
        for status in [
            DeveloperToolStatus::Granted,
            DeveloperToolStatus::Checking,
            DeveloperToolStatus::Restricted,
            DeveloperToolStatus::Unknown,
        ] {
            assert!(!target.needs_drag_bar(&control, status));
        }
        assert_eq!(
            floating_bar_pill_label(target, FloatingBarDragDirection::Up),
            "↑ 拖入上方「开发者工具」"
        );
        assert_eq!(
            floating_bar_pill_label(target, FloatingBarDragDirection::Down),
            "↓ 拖入下方「开发者工具」"
        );
    }

    #[test]
    fn developer_tool_status_only_reports_explicit_authorization() {
        for (raw, label) in [
            (0, "未授权"),
            (1, "受限制"),
            (2, "未授权"),
            (3, "已授权"),
            (4, "无法检测"),
        ] {
            assert_eq!(DeveloperToolStatus::from_raw(raw).label_zh(), label);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_developer_tool_status_from_execution_policy() {
        assert_ne!(developer_tool_status(), DeveloperToolStatus::Unknown);
    }

    #[test]
    fn floating_drag_bar_support_skips_macos_27_3_and_newer() {
        #[cfg(target_os = "macos")]
        assert_eq!(
            supports_floating_drag_bar(),
            objc2::available!(macos = 14.0) && !objc2::available!(macos = 27.3)
        );
        #[cfg(not(target_os = "macos"))]
        assert!(!supports_floating_drag_bar());
    }

    #[test]
    fn reports_missing_permissions() {
        let unsupported = MacOsPermissionStatus::default();
        assert!(unsupported.all_granted());
        assert!(unsupported.is_pane_granted(PermissionPane::Accessibility));
        assert!(unsupported.is_pane_granted(PermissionPane::ScreenRecording));
        assert_eq!(unsupported.missing_count(), 0);

        for (accessibility, screen_recording, missing) in [
            (false, false, 2),
            (true, false, 1),
            (false, true, 1),
            (true, true, 0),
        ] {
            let status = MacOsPermissionStatus {
                supported: true,
                accessibility,
                screen_recording,
                app_bundle_path: Some(PathBuf::from("/tmp/Tuka Preview.app")),
            };
            assert_eq!(
                status.is_pane_granted(PermissionPane::Accessibility),
                accessibility
            );
            assert_eq!(
                status.is_pane_granted(PermissionPane::ScreenRecording),
                screen_recording
            );
            assert_eq!(status.all_granted(), missing == 0);
            assert_eq!(status.missing_count(), missing);
        }
    }

    #[test]
    fn detects_permission_errors_in_live_payloads() {
        for text in [
            "AXIsProcessTrusted() returned false",
            "CGPreflightScreenCaptureAccess failed",
            "缺少 macOS 辅助功能权限",
            "缺少 macOS 屏幕录制权限",
            r#"{"code":"permission_denied","reason":"Accessibility"}"#,
            r#"{"code":"permission_denied","reason":"Screen Recording"}"#,
            "permission_denied: 辅助功能",
            "permission_denied: 屏幕录制",
        ] {
            assert!(payload_indicates_macos_permission_error(text), "{text}");
        }
        for text in [
            "",
            "permission_denied: open file",
            "Accessibility enabled",
            "Screen Recording available",
            "辅助功能已授权",
            "屏幕录制已授权",
            "tool_completed: success",
        ] {
            assert!(!payload_indicates_macos_permission_error(text), "{text}");
        }
    }

    #[test]
    fn builds_tcc_reset_targets_with_primary_and_legacy_helper() {
        let targets = tcc_reset_targets(None);
        assert_eq!(
            targets,
            vec![
                ("Accessibility", DEFAULT_MACOS_BUNDLE_ID.to_owned(), true),
                ("ScreenCapture", DEFAULT_MACOS_BUNDLE_ID.to_owned(), true),
                ("DeveloperTool", DEFAULT_MACOS_BUNDLE_ID.to_owned(), true),
                ("Accessibility", LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false),
                ("ScreenCapture", LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false),
            ]
        );
        assert_eq!(
            tcc_reset_targets_for_pane(PermissionPane::Accessibility, None),
            vec![
                ("Accessibility", DEFAULT_MACOS_BUNDLE_ID.to_owned(), true),
                ("Accessibility", LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false),
            ]
        );
        assert_eq!(
            tcc_reset_targets_for_pane(PermissionPane::ScreenRecording, None),
            vec![
                ("ScreenCapture", DEFAULT_MACOS_BUNDLE_ID.to_owned(), true),
                ("ScreenCapture", LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false),
            ]
        );
    }

    #[test]
    fn parses_cert_signed_and_adhoc_codesign_designated_requirements() {
        let cert_output = "\
Executable=/Applications/Tuka.app/Contents/MacOS/tuka
designated => identifier \"com.arloor.tuka\" and certificate leaf = H\"11796c990561e6d5f1ccba07c8bbf9fb39419cea\"
";
        assert_eq!(
            parse_codesign_designated_requirement(cert_output).as_deref(),
            Some(
                "identifier \"com.arloor.tuka\" and certificate leaf = H\"11796c990561e6d5f1ccba07c8bbf9fb39419cea\""
            )
        );

        let adhoc_output = "\
Executable=/Users/arloor/tuka/desktop/target/release/tuka
# designated => cdhash H\"11b1753b3853663ce263a7f7312eeefc945577db\"
";
        assert_eq!(
            parse_codesign_designated_requirement(adhoc_output).as_deref(),
            Some("cdhash H\"11b1753b3853663ce263a7f7312eeefc945577db\"")
        );

        assert_eq!(parse_codesign_designated_requirement("Executable=/bin/ls"), None);
    }

    #[test]
    fn detects_signature_change_per_pane_without_wiping_fresh_screen_recording_grant() {
        let cert_a = "identifier \"com.arloor.tuka\" and certificate leaf = H\"aaaa\"";
        let cert_b = "identifier \"com.arloor.tuka\" and certificate leaf = H\"bbbb\"";

        // 1. Initial launch with cert A: both granted.
        let mut state = TccSignatureState::default();
        let granted_both = MacOsPermissionStatus {
            supported: true,
            accessibility: true,
            screen_recording: true,
            app_bundle_path: None,
        };
        assert!(apply_observed_permissions(&mut state, &granted_both, cert_a));
        assert_eq!(state.accessibility.as_deref(), Some(cert_a));
        assert_eq!(state.screen_recording.as_deref(), Some(cert_a));
        assert_eq!(state.last_signature.as_deref(), Some(cert_a));

        // 2. Upgraded to cert B: neither is granted; observing must NOT erase cert A history.
        let ungranted_both = MacOsPermissionStatus {
            supported: true,
            accessibility: false,
            screen_recording: false,
            app_bundle_path: None,
        };
        assert!(!apply_observed_permissions(&mut state, &ungranted_both, cert_b));
        assert_eq!(state.accessibility.as_deref(), Some(cert_a));
        assert_eq!(state.screen_recording.as_deref(), Some(cert_a));

        // 3. Clicking Accessibility detects signature change and cleans only Accessibility.
        assert_eq!(
            evaluate_stale_tcc_before_open(&state, PermissionPane::Accessibility, cert_b, false),
            StaleTccDecision::ResetAfterSignatureChange
        );
        apply_pane_cleaned(&mut state, PermissionPane::Accessibility, cert_b);
        assert_eq!(state.accessibility.as_deref(), Some(cert_b));
        assert_eq!(state.screen_recording.as_deref(), Some(cert_a));

        // 4. Clicking ScreenRecording next STILL detects signature change independently.
        assert_eq!(
            evaluate_stale_tcc_before_open(
                &state,
                PermissionPane::ScreenRecording,
                cert_b,
                false
            ),
            StaleTccDecision::ResetAfterSignatureChange
        );
        apply_pane_cleaned(&mut state, PermissionPane::ScreenRecording, cert_b);
        assert_eq!(state.screen_recording.as_deref(), Some(cert_b));
        assert_eq!(state.last_signature.as_deref(), Some(cert_b));

        // 5. Clicking ScreenRecording again before restarting Tuka (still cached false) must NOT wipe fresh grant.
        assert_eq!(
            evaluate_stale_tcc_before_open(
                &state,
                PermissionPane::ScreenRecording,
                cert_b,
                false
            ),
            StaleTccDecision::Keep
        );

        // 6. Already granted pane is never reset even if signatures differed.
        assert_eq!(
            evaluate_stale_tcc_before_open(&state, PermissionPane::Accessibility, cert_a, true),
            StaleTccDecision::Keep
        );

        // 7. Partial history (only Accessibility previously granted under cert A) still catches
        //    signature change on ScreenRecording via last_signature, while same-cert stays Keep.
        let mut partial = TccSignatureState::default();
        let only_ax = MacOsPermissionStatus {
            supported: true,
            accessibility: true,
            screen_recording: false,
            app_bundle_path: None,
        };
        apply_observed_permissions(&mut partial, &only_ax, cert_a);
        assert_eq!(
            evaluate_stale_tcc_before_open(
                &partial,
                PermissionPane::ScreenRecording,
                cert_a,
                false
            ),
            StaleTccDecision::Keep
        );
        assert_eq!(
            evaluate_stale_tcc_before_open(
                &partial,
                PermissionPane::ScreenRecording,
                cert_b,
                false
            ),
            StaleTccDecision::ResetAfterSignatureChange
        );

        // 8. Brand-new state with live-untrusted Accessibility clears silently once.
        assert_eq!(
            evaluate_stale_tcc_before_open(
                &TccSignatureState::default(),
                PermissionPane::Accessibility,
                cert_b,
                false
            ),
            StaleTccDecision::ResetInitialUntrusted
        );
    }
}
