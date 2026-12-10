use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionPane {
    Accessibility,
    ScreenRecording,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Computes the bottom-left AppKit frame for the floating drag bar.
/// Centers it 12pt below Settings, or 64pt above the visible screen's bottom
/// when Settings has no visible window, keeping a 12pt screen margin where possible.
#[cfg(any(target_os = "macos", test))]
pub fn compute_floating_bar_frame(
    settings_window: Option<ScreenRect>,
    visible_frame: ScreenRect,
    bar_width: f64,
    bar_height: f64,
) -> ScreenRect {
    let (x, y) = match settings_window {
        Some(settings) => (
            settings.x + (settings.width - bar_width) / 2.0,
            settings.y - bar_height - 12.0,
        ),
        None => (
            visible_frame.x + (visible_frame.width - bar_width) / 2.0,
            visible_frame.y + 64.0,
        ),
    };
    let clamp = |value: f64, origin: f64, extent: f64, size: f64| {
        let margin = ((extent - size) / 2.0).clamp(0.0, 12.0);
        value.clamp(
            origin + margin,
            origin + (extent - size - margin).max(margin),
        )
    };
    ScreenRect {
        x: clamp(x, visible_frame.x, visible_frame.width, bar_width),
        y: clamp(y, visible_frame.y, visible_frame.height, bar_height),
        width: bar_width,
        height: bar_height,
    }
}

#[cfg(any(target_os = "macos", test))]
pub fn cg_rect_to_cocoa(cg: ScreenRect, primary_screen_height: f64) -> ScreenRect {
    ScreenRect {
        y: primary_screen_height - cg.y - cg.height,
        ..cg
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MacOsPermissionStatus {
    pub supported: bool,
    pub accessibility: bool,
    pub screen_recording: bool,
    pub app_bundle_path: Option<PathBuf>,
}

impl MacOsPermissionStatus {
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

pub fn tcc_reset_targets(main_bundle_id: Option<&str>) -> Vec<(&'static str, String, bool)> {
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
    let mut targets = Vec::with_capacity(bundle_ids.len() * 2);
    for (bundle_id, required) in bundle_ids {
        targets.push(("Accessibility", bundle_id.clone(), required));
        targets.push(("ScreenCapture", bundle_id, required));
    }
    targets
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
        NSBackingStoreType, NSButton, NSColor, NSDragOperation, NSDraggingContext, NSDraggingItem,
        NSDraggingSession, NSDraggingSource, NSEvent, NSFloatingWindowLevel, NSFont, NSImage,
        NSImageView, NSPanel, NSRunningApplication, NSScreen, NSTextField, NSView,
        NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
        NSVisualEffectView, NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
    };
    use objc2_foundation::{MainThreadMarker, NSArray, NSPoint, NSRect, NSSize, NSString, NSURL};
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::process::{Command, Stdio};

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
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
        fn CFArrayGetCount(array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
        fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFNumberGetValue(number: *const c_void, kind: isize, value: *mut c_void) -> u8;
        fn CFRelease(object: *const c_void);
    }

    pub fn check_permissions() -> MacOsPermissionStatus {
        MacOsPermissionStatus {
            supported: true,
            accessibility: unsafe { AXIsProcessTrusted() },
            screen_recording: unsafe { CGPreflightScreenCaptureAccess() },
            app_bundle_path: resolve_app_bundle_path(),
        }
    }

    pub fn open_settings_pane(pane: PermissionPane) {
        let pane = match pane {
            PermissionPane::Accessibility => "Privacy_Accessibility",
            PermissionPane::ScreenRecording => "Privacy_ScreenCapture",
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

    const BAR_WIDTH: f64 = 440.0;
    const BAR_HEIGHT: f64 = 72.0;
    const CLOSE_BUTTON_FRAME: NSRect =
        NSRect::new(NSPoint::new(392.0, 20.0), NSSize::new(36.0, 32.0));

    struct DragViewIvars {
        app_path: RefCell<PathBuf>,
        drag_origin: Cell<Option<NSPoint>>,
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
                // Route icon and label hits to the drag view, while preserving the close button.
                hit.map(|view| {
                    if view.isKindOfClass(NSButton::class()) {
                        view
                    } else {
                        self.as_super().retain()
                    }
                })
            }

            #[unsafe(method(mouseDown:))]
            fn mouse_down(&self, event: &NSEvent) {
                self.ivars().drag_origin.set(Some(event.locationInWindow()));
            }

            #[unsafe(method(mouseDragged:))]
            fn mouse_dragged(&self, event: &NSEvent) {
                let Some(origin) = self.ivars().drag_origin.get() else {
                    return;
                };
                let location = event.locationInWindow();
                if (location.x - origin.x).hypot(location.y - origin.y) < 3.0 {
                    return;
                }
                self.ivars().drag_origin.set(None);

                let path = NSString::from_str(&self.ivars().app_path.borrow().to_string_lossy());
                let url = NSURL::fileURLWithPath(&path);
                let item = NSDraggingItem::initWithPasteboardWriter(
                    NSDraggingItem::alloc(),
                    ProtocolObject::from_ref(&*url),
                );
                let icon = app_icon(&path);
                let point = self.convertPoint_fromView(location, None);
                let frame = NSRect::new(
                    NSPoint::new(point.x - 24.0, point.y - 24.0),
                    NSSize::new(48.0, 48.0),
                );
                // AppKit accepts NSImage as dragging item contents.
                unsafe {
                    item.setDraggingFrame_contents(frame, icon.as_deref().map(|image| image.as_ref()));
                }
                let items = NSArray::from_retained_slice(&[item]);
                self.beginDraggingSessionWithItems_event_source(
                    &items,
                    event,
                    ProtocolObject::from_ref(self),
                );
            }

            #[unsafe(method(mouseUp:))]
            fn mouse_up(&self, _event: &NSEvent) {
                self.ivars().drag_origin.set(None);
            }
        }

        unsafe impl NSObjectProtocol for TukaFloatingDragView {}

        unsafe impl NSDraggingSource for TukaFloatingDragView {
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
        drag_view: Retained<TukaFloatingDragView>,
        icon_view: Retained<NSImageView>,
        title_label: Retained<NSTextField>,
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
        fn new(mtm: MainThreadMarker) -> Self {
            let frame = NSRect::new(NSPoint::ZERO, NSSize::new(BAR_WIDTH, BAR_HEIGHT));
            let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
                NSPanel::alloc(mtm),
                frame,
                NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                NSBackingStoreType::Buffered,
                false,
            );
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
            background.setMaterial(NSVisualEffectMaterial::Popover);
            background.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
            background.setState(NSVisualEffectState::Active);
            background.setWantsLayer(true);
            // Use Objective-C selectors for the layer and CGColor without adding dependencies.
            unsafe {
                let layer: Option<Retained<AnyObject>> = msg_send![&background, layer];
                if let Some(layer) = layer {
                    let separator = NSColor::separatorColor();
                    let border: *const CGColor = msg_send![&separator, CGColor];
                    let _: () = msg_send![&layer, setCornerRadius: 16.0_f64];
                    let _: () = msg_send![&layer, setMasksToBounds: Bool::YES];
                    let _: () = msg_send![&layer, setBorderWidth: 1.0_f64];
                    let _: () = msg_send![&layer, setBorderColor: border];
                }
            }

            let drag_view: Retained<TukaFloatingDragView> = unsafe {
                msg_send![super(TukaFloatingDragView::alloc(mtm).set_ivars(DragViewIvars {
                    app_path: RefCell::new(PathBuf::new()),
                    drag_origin: Cell::new(None),
                })), initWithFrame: frame]
            };
            let icon_view = NSImageView::initWithFrame(
                NSImageView::alloc(mtm),
                NSRect::new(NSPoint::new(14.0, 14.0), NSSize::new(44.0, 44.0)),
            );
            drag_view.addSubview(&icon_view);

            let title_label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
            title_label.setFrame(NSRect::new(
                NSPoint::new(70.0, 37.0),
                NSSize::new(312.0, 19.0),
            ));
            title_label.setFont(Some(&NSFont::boldSystemFontOfSize(13.5)));
            title_label.setTextColor(Some(&NSColor::labelColor()));
            drag_view.addSubview(&title_label);

            let subtitle = NSTextField::labelWithString(
                &NSString::from_str("Tuka.app · 拖入并打开开关后回到 Tuka 即可"),
                mtm,
            );
            subtitle.setFrame(NSRect::new(
                NSPoint::new(70.0, 17.0),
                NSSize::new(312.0, 17.0),
            ));
            subtitle.setFont(Some(&NSFont::systemFontOfSize(11.5)));
            subtitle.setTextColor(Some(&NSColor::secondaryLabelColor()));
            drag_view.addSubview(&subtitle);

            let close_target: Retained<TukaFloatingBarCloseTarget> =
                unsafe { msg_send![TukaFloatingBarCloseTarget::alloc(mtm), init] };
            let button = NSButton::initWithFrame(NSButton::alloc(mtm), CLOSE_BUTTON_FRAME);
            button.setTitle(&NSString::from_str("×"));
            button.setFont(Some(&NSFont::systemFontOfSize(20.0)));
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
                drag_view,
                icon_view,
                title_label,
                _close_target: close_target,
            }
        }
    }

    pub fn show_floating_drag_bar(app_path: &Path, pane: PermissionPane) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let panel = FLOATING_DRAG_BAR.with_borrow_mut(|state| {
            let state = state.get_or_insert_with(|| FloatingDragBarState::new(mtm));
            state
                .drag_view
                .ivars()
                .app_path
                .replace(app_path.to_path_buf());
            state.drag_view.ivars().drag_origin.set(None);
            let icon = app_icon(&NSString::from_str(&app_path.to_string_lossy()));
            state.icon_view.setImage(icon.as_deref());
            state
                .title_label
                .setStringValue(&NSString::from_str(match pane {
                    PermissionPane::Accessibility => "按住拖入上方「辅助功能」列表",
                    PermissionPane::ScreenRecording => "按住拖入上方「屏幕录制」列表",
                }));
            state.panel.clone()
        });
        reposition_floating_drag_bar();
        panel.orderFrontRegardless();
    }

    pub fn hide_floating_drag_bar() {
        if let Some(state) = FLOATING_DRAG_BAR.with_borrow_mut(Option::take) {
            state.panel.orderOut(None);
        }
    }

    pub fn reposition_floating_drag_bar() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(panel) =
            FLOATING_DRAG_BAR.with_borrow(|state| state.as_ref().map(|state| state.panel.clone()))
        else {
            return;
        };
        let settings = find_system_settings_window_rect_cocoa(mtm);
        // Pick the display with the most Settings window area, including windows spanning displays.
        let screen = settings
            .and_then(|settings| {
                NSScreen::screens(mtm)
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
                    .map(|(_, screen)| screen)
            })
            .or_else(|| NSScreen::mainScreen(mtm));
        if let Some(screen) = screen {
            let frame = compute_floating_bar_frame(
                settings,
                screen.visibleFrame().into(),
                BAR_WIDTH,
                BAR_HEIGHT,
            );
            panel.setFrame_display(
                NSRect::new(
                    NSPoint::new(frame.x, frame.y),
                    NSSize::new(frame.width, frame.height),
                ),
                true,
            );
        }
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

    fn find_system_settings_window_rect_cocoa(mtm: MainThreadMarker) -> Option<ScreenRect> {
        const ON_SCREEN_ONLY: u32 = 1 << 0;
        const EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
        const CF_NUMBER_SINT32_TYPE: isize = 3;

        let screens = NSScreen::screens(mtm);
        let primary_height = screens.firstObject()?.frame().size.height;
        let running = NSRunningApplication::runningApplicationsWithBundleIdentifier(
            &NSString::from_str("com.apple.systempreferences"),
        );
        let pid = running.firstObject()?.processIdentifier();
        let mut largest: Option<ScreenRect> = None;

        // The returned array owns the window dictionaries and their values until CFRelease.
        unsafe {
            let windows = CGWindowListCopyWindowInfo(ON_SCREEN_ONLY | EXCLUDE_DESKTOP_ELEMENTS, 0);
            if windows.is_null() {
                return None;
            }
            for index in 0..CFArrayGetCount(windows) {
                let window = CFArrayGetValueAtIndex(windows, index);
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
                if rect.width >= 300.0
                    && rect.height >= 200.0
                    && largest
                        .is_none_or(|best| rect.width * rect.height > best.width * best.height)
                {
                    largest = Some(rect);
                }
            }
            CFRelease(windows);
        }
        largest.map(|rect| cg_rect_to_cocoa(rect, primary_height))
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

    pub fn reset_stale_permissions() -> Result<(), String> {
        let mut errors = Vec::new();
        for (service, bundle_id, required) in tcc_reset_targets(Some(DEFAULT_MACOS_BUNDLE_ID)) {
            let output = Command::new("/usr/bin/tccutil")
                .args(["reset", service, &bundle_id])
                .output();
            match output {
                Ok(out) if out.status.success() => {}
                Ok(out) if required => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                    let detail = if stderr.is_empty() {
                        format!("exit {}", out.status)
                    } else {
                        stderr
                    };
                    errors.push(format!("{service} ({bundle_id}): {detail}"));
                }
                Err(err) if required => {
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

    pub fn open_settings_pane(_: PermissionPane) {}
    pub fn show_floating_drag_bar(_: &Path, _: PermissionPane) {}
    pub fn reposition_floating_drag_bar() {}
    pub fn hide_floating_drag_bar() {}
    pub fn relaunch_app(_: Option<&Path>) -> bool {
        false
    }
    pub fn reset_stale_permissions() -> Result<(), String> {
        Err("当前平台不支持重置 macOS TCC 权限记录".into())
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

    #[test]
    fn centers_floating_bar_below_settings() {
        assert_eq!(
            compute_floating_bar_frame(Some(SETTINGS_WINDOW), VISIBLE_FRAME, 440.0, 72.0),
            ScreenRect {
                x: 430.0,
                y: 156.0,
                width: 440.0,
                height: 72.0
            }
        );
    }

    #[test]
    fn clamps_floating_bar_to_bottom_margin() {
        let settings = ScreenRect {
            y: 80.0,
            ..SETTINGS_WINDOW
        };
        let bar = compute_floating_bar_frame(Some(settings), VISIBLE_FRAME, 440.0, 72.0);
        assert_eq!(bar.y, 36.0);
    }

    #[test]
    fn clamps_floating_bar_to_horizontal_margins() {
        for (settings_x, expected_x) in [(-300.0, 112.0), (1200.0, 848.0)] {
            let settings = ScreenRect {
                x: settings_x,
                ..SETTINGS_WINDOW
            };
            let bar = compute_floating_bar_frame(Some(settings), VISIBLE_FRAME, 440.0, 72.0);
            assert_eq!(bar.x, expected_x);
        }
    }

    #[test]
    fn centers_floating_bar_low_on_screen_without_settings() {
        let bar = compute_floating_bar_frame(None, VISIBLE_FRAME, 440.0, 72.0);
        assert_eq!((bar.x, bar.y), (480.0, 88.0));
    }

    #[test]
    fn positions_floating_bar_when_the_screen_cannot_fit_both_margins() {
        let visible = ScreenRect {
            width: 450.0,
            height: 60.0,
            ..VISIBLE_FRAME
        };
        let bar = compute_floating_bar_frame(None, visible, 440.0, 72.0);
        assert_eq!((bar.x, bar.y), (105.0, 24.0));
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
    fn reports_missing_permissions() {
        let unsupported = MacOsPermissionStatus::default();
        assert!(unsupported.all_granted());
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
                ("Accessibility", LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false),
                ("ScreenCapture", LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false),
            ]
        );
    }
}
