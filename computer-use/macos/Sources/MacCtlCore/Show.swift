import AppKit
import ApplicationServices
import Carbon

/// Separate from WindowInfo: a running application is not a synthetic window ID.
public struct RunningAppInfo: Codable, Sendable {
    public var pid: Int32
    public var name: String
    public var bundleId: String
    public var isHidden: Bool
    public var isTray: Bool
}

extension WindowManager {
    public static func windowlessApps(app: String? = nil, pid: Int32? = nil) -> [RunningAppInfo] {
        let visible = Set(listWindows(includeOffScreen: false).map(\.pid))
        let raw = CGWindowListCopyWindowInfo(.optionAll, kCGNullWindowID) as? [[String: Any]] ?? []
        let trayPids = Set(raw.filter { ($0[kCGWindowLayer as String] as? Int) == 25 }
            .compactMap { $0[kCGWindowOwnerPID as String] as? Int32 })
        return NSWorkspace.shared.runningApplications.compactMap { running in
            let id = running.processIdentifier
            guard !visible.contains(id), pid == nil || pid == id else { return nil }
            let name = running.localizedName ?? "", bundle = running.bundleIdentifier ?? ""
            if let app, !app.isEmpty, !name.localizedCaseInsensitiveContains(app), !bundle.localizedCaseInsensitiveContains(app) { return nil }
            var extras: CFTypeRef?
            // Only probe AX for candidates; a prohibited process can still own a status item.
            let ax = AXUIElementCreateApplication(id)
            AXUIElementSetMessagingTimeout(ax, 0.15)
            var hasStatusItems = false
            if !trayPids.contains(id), AXUIElementCopyAttributeValue(ax, "AXExtrasMenuBar" as CFString, &extras) == .success,
               let extras {
                var children: CFTypeRef?
                if AXUIElementCopyAttributeValue(extras as! AXUIElement, kAXChildrenAttribute as CFString, &children) == .success {
                    hasStatusItems = !(children as? [AXUIElement] ?? []).isEmpty
                }
            }
            let tray = trayPids.contains(id) || hasStatusItems
            guard running.activationPolicy == .regular || running.isHidden || tray else { return nil }
            return RunningAppInfo(pid: id, name: name, bundleId: bundle, isHidden: running.isHidden, isTray: tray)
        }
    }
}

extension Engine {
    /// Reveal a target, never equate a successful reopen request with a visible window.
    public static func show(selector: WindowSelector, restoreFocus: Bool = true, allowSensitive: Bool = false) async throws -> ActionResult {
        try Permissions.requireUnlockedSession()
        try Permissions.requireAccessibility()
        guard !selector.isEmpty else { throw MacCtlError("missing_target", "show 需要 --window、--app 或 --pid。") }
        let previous = NSWorkspace.shared.frontmostApplication
        let existing = try? WindowManager.resolveWindow(selector)
        let candidates = existing == nil ? WindowManager.windowlessApps(app: selector.app, pid: selector.pid) : []
        guard let pid = existing?.pid ?? (selector.windowId == nil ? candidates.first?.pid : nil),
              let running = NSRunningApplication(processIdentifier: pid) else {
            throw MacCtlError("app_not_found", "未找到运行中的目标应用。请先运行 windows。")
        }
        let safetyTarget = existing ?? WindowInfo(windowId: 0, pid: pid, appName: running.localizedName ?? "",
            bundleId: running.bundleIdentifier ?? "", title: "", bounds: RectDTO(x: 0, y: 0, w: 0, h: 0), isOnScreen: false, isFrontmost: false)
        try Safety.checkAllowed(safetyTarget, allowSensitive: allowSensitive)
        defer {
            if restoreFocus, let previous, previous.processIdentifier != pid,
               NSWorkspace.shared.frontmostApplication?.processIdentifier != previous.processIdentifier {
                _ = EventInjector.restoreFrontmost(app: previous)
            }
        }
        func visible() -> WindowInfo? {
            WindowManager.listWindows(titleFilter: selector.title, pidFilter: pid, includeOffScreen: false)
                .first { selector.windowId == nil || $0.windowId == selector.windowId }
        }
        func poll(_ seconds: Double) async -> WindowInfo? {
            let end = ProcessInfo.processInfo.systemUptime + seconds
            repeat {
                if let win = visible() { return win }
                try? await Task.sleep(nanoseconds: 30_000_000)
            } while ProcessInfo.processInfo.systemUptime < end
            return visible()
        }
        func result(_ win: WindowInfo) -> ActionResult {
            var restored = false
            if restoreFocus, let previous, previous.processIdentifier != pid {
                restored = NSWorkspace.shared.frontmostApplication?.processIdentifier == previous.processIdentifier
                    || EventInjector.restoreFrontmost(app: previous)
            }
            return ActionResult(ok: true, action: "show", mode: .ax, window: win, detail: "visible", restoredFocus: restored)
        }
        if let win = visible() { return result(win) }
        if let existing, existing.isMinimized,
           let ax = Accessibility.findAXWindow(appEl: AXUIElementCreateApplication(pid), target: existing) {
            _ = AXUIElementSetAttributeValue(ax, kAXMinimizedAttribute as CFString, kCFBooleanFalse)
        }
        if running.isHidden || existing?.isHidden == true {
            running.unhide()
            _ = AXUIElementSetAttributeValue(AXUIElementCreateApplication(pid), kAXHiddenAttribute as CFString, kCFBooleanFalse)
        }
        if let win = await poll(0.25) { return result(win) }
        Accessibility.pressShowStatusItem(pid: pid)
        if let win = await poll(0.35) { return result(win) }
        // Standard reopen AppleEvent, addressed by PID (works for unbundled UI helpers too).
        var target = AEAddressDesc(), event = AppleEvent()
        var process = pid
        if AECreateDesc(DescType(typeKernelProcessID), &process, MemoryLayout.size(ofValue: process), &target) == noErr {
            defer { AEDisposeDesc(&target) }
            if AECreateAppleEvent(AEEventClass(kCoreEventClass), AEEventID(kAEReopenApplication), &target,
                                 AEReturnID(kAutoGenerateReturnID), AETransactionID(kAnyTransactionID), &event) == noErr {
                defer { AEDisposeDesc(&event) }
                _ = AESendMessage(&event, nil, AESendMode(kAENoReply | kAENeverInteract), 15)
            }
        }
        if let win = await poll(0.35) { return result(win) }
        if let url = running.bundleURL {
            let config = NSWorkspace.OpenConfiguration()
            config.activates = false
            // No continuation: the completion callback must not make this operation unbounded.
            NSWorkspace.shared.openApplication(at: url, configuration: config) { _, _ in }
        }
        if let win = await poll(0.55) { return result(win) }
        throw MacCtlError("show_failed", "应用未显示目标窗口；请从应用的托盘菜单打开窗口后重试。未发送输入事件。")
    }
}
