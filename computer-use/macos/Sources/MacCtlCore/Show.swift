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
        let runningApplications = NSWorkspace.shared.runningApplications
        let candidates = windowlessPids(runningPids: runningApplications.map(\.processIdentifier),
                                       normalWindows: listWindows(includeOffScreen: true))
        let raw = CGWindowListCopyWindowInfo(.optionAll, kCGNullWindowID) as? [[String: Any]] ?? []
        let trayPids = Set(raw.filter { ($0[kCGWindowLayer as String] as? Int) == 25 }
            .compactMap { $0[kCGWindowOwnerPID as String] as? Int32 })
        return runningApplications.compactMap { running in
            let id = running.processIdentifier
            guard candidates.contains(id), pid == nil || pid == id else { return nil }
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
        var completed = false
        var activated = false
        defer {
            if (restoreFocus || !completed), let previous,
               focusReturnPid(mode: .activate, previousPid: previous.processIdentifier, targetPid: pid,
                              currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier) != nil {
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
                let currentPid = NSWorkspace.shared.frontmostApplication?.processIdentifier
                restored = currentPid == previous.processIdentifier
                    || (focusReturnPid(mode: .activate, previousPid: previous.processIdentifier, targetPid: pid,
                                       currentPid: currentPid) != nil && EventInjector.restoreFrontmost(app: previous))
            }
            completed = true
            return ActionResult(ok: true, action: "show", mode: activated ? .activated : .ax, window: win,
                detail: "visible", restoredFocus: restored,
                previousPid: focusReturnPid(mode: .activate, previousPid: previous?.processIdentifier, targetPid: pid,
                                            currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier))
        }
        if let win = visible() { return result(win) }
        if let existing, existing.isOtherSpace {
            if restoreFocus { try requireVisible(existing) }
            activated = true
            return result(try await activateOtherSpace(existing))
        }
        if running.isHidden || existing?.isHidden == true {
            running.unhide()
            _ = AXUIElementSetAttributeValue(AXUIElementCreateApplication(pid), kAXHiddenAttribute as CFString, kCFBooleanFalse)
        }
        // Hidden apps can also have minimized windows; refresh after unhide before restoring them.
        if let current = try? WindowManager.resolveWindow(selector), current.isMinimized,
           let ax = Accessibility.findAXWindow(appEl: AXUIElementCreateApplication(pid), target: current) {
            _ = AXUIElementSetAttributeValue(ax, kAXMinimizedAttribute as CFString, kCFBooleanFalse)
        }
        if let win = await poll(0.25) { return result(win) }
        // Unhide/unminimize can reveal that the normal window belongs to another Space.
        if let current = try? WindowManager.resolveWindow(selector), current.isOtherSpace {
            if restoreFocus { try requireVisible(current) }
            activated = true
            return result(try await activateOtherSpace(current))
        }
        if existing == nil { Accessibility.pressShowStatusItem(pid: pid) }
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
        if let current = try? WindowManager.resolveWindow(selector), current.isOtherSpace {
            if restoreFocus { try requireVisible(current) }
            activated = true
            return result(try await activateOtherSpace(current))
        }
        throw MacCtlError("show_failed", "应用未显示目标窗口；请从应用的托盘菜单打开窗口后重试。未发送输入事件。")
    }
}
