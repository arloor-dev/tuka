//! A regular Dock application's status menu can track clicks on another app's
//! full-screen Space while its popup stays on the desktop. Only the popup needs
//! to join that Space, not Tuka's workbench or the application as a whole.

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSEvent, NSEventTrackingRunLoopMode, NSMenu,
    NSMenuDidBeginTrackingNotification, NSMenuDidEndTrackingNotification, NSPanel,
    NSPopUpMenuWindowLevel, NSWindowCollectionBehavior, NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{NSArray, NSNotificationCenter, NSRect, NSRunLoop, NSSize};
use std::cell::RefCell;
use tray_icon::menu::{ContextMenu, Menu};

pub(super) struct MenuSpace([Retained<ProtocolObject<dyn NSObjectProtocol>>; 2]);

thread_local! {
    static ANCHOR: RefCell<Option<Retained<NSPanel>>> = const { RefCell::new(None) };
}

impl MenuSpace {
    pub(super) fn observe(menu: &Menu) -> Option<Self> {
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: muda owns this NSMenu for the tray's lifetime. Both callbacks
        // run synchronously on the posting thread and only use AppKit on main.
        unsafe {
            let menu = menu.ns_menu().cast::<NSMenu>().as_ref()?;
            Some(Self([
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSMenuDidBeginTrackingNotification),
                    Some(menu),
                    None,
                    &RcBlock::new(|_| begin_tracking()),
                ),
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSMenuDidEndTrackingNotification),
                    Some(menu),
                    None,
                    &RcBlock::new(|_| end_tracking()),
                ),
            ]))
        }
    }
}

impl Drop for MenuSpace {
    fn drop(&mut self) {
        let center = NSNotificationCenter::defaultCenter();
        for token in &self.0 {
            // SAFETY: these are the registrations returned by this center.
            unsafe { center.removeObserver(token.as_ref()) };
        }
        end_tracking();
    }
}

fn begin_tracking() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    if app.isActive() {
        return;
    }
    let existing: Vec<_> = app
        .windows()
        .iter()
        .filter(|w| w.level() == NSPopUpMenuWindowLevel && w.isVisible())
        .map(|w| w.windowNumber())
        .collect();
    let panel = menu_anchor(mtm);
    let number = panel.windowNumber();
    ANCHOR.with(|anchor| anchor.replace(Some(panel)));

    // The popup is created *after* didBeginTracking, inside AppKit's nested
    // event loop. A normal GPUI task may not run until the menu has closed.
    let attach = RcBlock::new(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(panel) = ANCHOR.with(|anchor| anchor.borrow().clone()) else {
            return;
        };
        if panel.windowNumber() != number {
            return;
        }
        let windows = NSApplication::sharedApplication(mtm).windows();
        if let Some(popup) = windows.iter().find(|w| {
            w.level() == NSPopUpMenuWindowLevel
                && w.isVisible()
                && w.parentWindow().is_none()
                && w.windowNumber() != number
                && !existing.contains(&w.windowNumber())
        }) {
            // SAFETY: fresh, unparented popup, distinct from the anchor panel.
            unsafe { panel.addChildWindow_ordered(&popup, NSWindowOrderingMode::Above) };
        }
    });
    // SAFETY: the block captures only owned window numbers and runs on main.
    unsafe {
        NSRunLoop::mainRunLoop()
            .performInModes_block(&NSArray::from_slice(&[NSEventTrackingRunLoopMode]), &attach);
    }
}

fn menu_anchor(mtm: MainThreadMarker) -> Retained<NSPanel> {
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        NSRect::new(NSEvent::mouseLocation(), NSSize::new(1.0, 1.0)),
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    panel.setExcludedFromWindowsMenu(true);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setIgnoresMouseEvents(true);
    panel.setHidesOnDeactivate(false);
    panel.setCanHide(false);
    panel.setLevel(NSPopUpMenuWindowLevel);
    let mut behavior = NSWindowCollectionBehavior::CanJoinAllSpaces
        | NSWindowCollectionBehavior::FullScreenAuxiliary;
    if objc2::available!(macos = 13.0) {
        behavior |= NSWindowCollectionBehavior::CanJoinAllApplications;
    }
    panel.setCollectionBehavior(behavior);
    panel.orderFrontRegardless();
    panel
}

fn end_tracking() {
    if let Some(panel) = ANCHOR.with(|anchor| anchor.take()) {
        if let Some(children) = panel.childWindows() {
            for child in children.iter() {
                panel.removeChildWindow(&child);
            }
        }
        panel.orderOut(None);
    }
}
