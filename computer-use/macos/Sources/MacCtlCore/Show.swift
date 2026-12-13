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
    /// Reveal a hidden, minimized, offscreen, other-Space, or tray/windowless application window.
    public static func show(
        selector: WindowSelector,
        restoreFocus: Bool = true,
        allowSensitive: Bool = false
    ) async throws -> ActionResult {
        try Permissions.requireUnlockedSession()
        try Permissions.requireAccessibility()
        guard !selector.isEmpty else {
            throw MacCtlError("missing_target", "show 需要 --window、--app 或 --pid。")
        }
        let previous = EventInjector.currentFrontmostApplication()
        let existing = try? WindowManager.resolveWindow(selector)
        let candidates = existing == nil ? WindowManager.windowlessApps(app: selector.app, pid: selector.pid) : []
        guard let pid = existing?.pid ?? (selector.windowId == nil ? candidates.first?.pid : nil),
              let running = NSRunningApplication(processIdentifier: pid) else {
            throw MacCtlError("app_not_found", "未找到运行中的目标应用。请先运行 windows。")
        }
        let safetyTarget = existing ?? WindowInfo(
            windowId: 0,
            pid: pid,
            appName: running.localizedName ?? "",
            bundleId: running.bundleIdentifier ?? "",
            title: "",
            bounds: RectDTO(x: 0, y: 0, w: 0, h: 0),
            isOnScreen: false,
            isFrontmost: false
        )
        try Safety.checkAllowed(safetyTarget, allowSensitive: allowSensitive)

        var completed = false
        var activated = false
        defer {
            if !completed, activated, let previous, previous.processIdentifier != pid,
               EventInjector.currentFrontmostApplication()?.processIdentifier == pid {
                _ = BackgroundPolicy.activateApplication(previous, pid: previous.processIdentifier)
            }
        }

        let appEl = AXUIElementCreateApplication(pid)
        let restoredSize = existing?.isMinimized == true ? existing?.bounds : nil
        func poll(_ seconds: Double, recoveringMinimized: Bool = false, requireActive: Bool = false) async throws -> WindowInfo? {
            let wid = selector.windowId ?? (recoveringMinimized && restoredSize != nil ? existing?.windowId : nil)
            return try await WindowManager.waitForStableWindow(
                pid: pid,
                windowId: wid,
                title: selector.title,
                expectedSize: recoveringMinimized ? restoredSize : nil,
                requireActive: requireActive,
                timeout: seconds
            )
        }

        func raiseTargetWindow(_ target: WindowInfo?) {
            guard let target,
                  let root = Accessibility.findAXWindow(appEl: appEl, target: target),
                  Accessibility.windowID(root) == target.windowId else { return }
            if target.isMinimized {
                _ = AXUIElementSetAttributeValue(root, kAXMinimizedAttribute as CFString, kCFBooleanFalse)
            }
            _ = AXUIElementSetAttributeValue(root, kAXMainAttribute as CFString, kCFBooleanTrue)
            _ = AXUIElementPerformAction(root, kAXRaiseAction as CFString)
        }

        func finish(_ win: WindowInfo) async throws -> ActionResult {
            if !restoreFocus && EventInjector.currentFrontmostApplication()?.processIdentifier != pid {
                activated = true
                _ = BackgroundPolicy.activateApplication(running, pid: pid)
                raiseTargetWindow(win)
            }
            var restored = false
            var previousPid: Int32? = nil
            if let prev = previous, prev.processIdentifier != pid {
                let currentPid = EventInjector.currentFrontmostApplication()?.processIdentifier
                if restoreFocus {
                    if activated || currentPid == pid {
                        restored = BackgroundPolicy.activateApplication(prev, pid: prev.processIdentifier)
                        if !restored { previousPid = prev.processIdentifier }
                    }
                } else if activated || currentPid == pid {
                    previousPid = prev.processIdentifier
                }
            }
            completed = true
            return ActionResult(
                ok: true,
                action: "show",
                mode: activated ? .activated : .ax,
                window: win,
                detail: "visible",
                restoredFocus: restored,
                previousPid: previousPid
            )
        }

        if let existing, existing.isOnScreen, !existing.isHidden, !existing.isMinimized {
            if !restoreFocus {
                if previous?.processIdentifier != pid { activated = true }
                _ = BackgroundPolicy.activateApplication(running, pid: pid)
                raiseTargetWindow(existing)
                if let settled = try await poll(0.9, requireActive: true) {
                    return try await finish(settled)
                }
            }
            return try await finish(existing)
        }

        if running.isHidden || existing?.isHidden == true {
            running.unhide()
            _ = AXUIElementSetAttributeValue(appEl, kAXHiddenAttribute as CFString, kCFBooleanFalse)
        }
        if let current = try? WindowManager.resolveWindow(selector), current.isMinimized {
            raiseTargetWindow(current)
        }
        if let existing {
            if previous?.processIdentifier != pid { activated = true }
            raiseTargetWindow(existing)
            _ = BackgroundPolicy.activateApplication(running, pid: pid)
            if let refreshed = try? WindowManager.resolveWindow(WindowSelector(windowId: existing.windowId)) {
                raiseTargetWindow(refreshed)
            }
            if let win = try await poll(restoredSize != nil ? 1.5 : 1.2, recoveringMinimized: restoredSize != nil, requireActive: true) {
                return try await finish(win)
            }
        }

        // Tray / windowless / orderOut-to-tray recovery paths:
        // 1. Menu bar status item ("Show" / "Open" / "显示" / "打开").
        Accessibility.pressShowStatusItem(pid: pid)
        if let win = try await poll(0.6) {
            if previous?.processIdentifier != pid && EventInjector.currentFrontmostApplication()?.processIdentifier == pid {
                activated = true
            }
            return try await finish(win)
        }

        // 2. Standard macOS reopen AppleEvent addressed by PID (also works for unbundled dev binaries).
        var target = AEAddressDesc(), event = AppleEvent()
        var process = pid
        if AECreateDesc(DescType(typeKernelProcessID), &process, MemoryLayout.size(ofValue: process), &target) == noErr {
            defer { AEDisposeDesc(&target) }
            if AECreateAppleEvent(
                AEEventClass(kCoreEventClass),
                AEEventID(kAEReopenApplication),
                &target,
                AEReturnID(kAutoGenerateReturnID),
                AETransactionID(kAnyTransactionID),
                &event
            ) == noErr {
                defer { AEDisposeDesc(&event) }
                _ = AESendMessage(&event, nil, AESendMode(kAENoReply | kAENeverInteract), 15)
            }
        }
        if let win = try await poll(0.65) {
            if previous?.processIdentifier != pid && EventInjector.currentFrontmostApplication()?.processIdentifier == pid {
                activated = true
            }
            return try await finish(win)
        }

        // 3. LaunchServices reopen for bundled apps.
        if let url = running.bundleURL {
            let config = NSWorkspace.OpenConfiguration()
            config.activates = !restoreFocus
            if config.activates && previous?.processIdentifier != pid { activated = true }
            NSWorkspace.shared.openApplication(at: url, configuration: config) { _, _ in }
        }
        if let win = try await poll(0.85) {
            if previous?.processIdentifier != pid && EventInjector.currentFrontmostApplication()?.processIdentifier == pid {
                activated = true
            }
            return try await finish(win)
        }

        throw MacCtlError("show_failed", "应用未显示目标窗口；请从应用的托盘菜单打开窗口后重试。")
    }

    public static func restoreFocus(pid: Int32) async throws -> String {
        try Permissions.requireUnlockedSession()
        guard pid > 0, let app = NSRunningApplication(processIdentifier: pid) else {
            throw MacCtlError("app_not_found", "未找到要恢复焦点的进程 pid=\(pid)。")
        }
        let windows = WindowManager.listWindows(pidFilter: pid, includeOffScreen: true)
        let displays = WindowManager.activeDisplayBounds()
        // Prefer the fullscreen window when the recorded app is in another Space.
        let fullscreen = windows.first { WindowManager.isFullScreen(bounds: $0.bounds, displays: displays) }
        guard BackgroundPolicy.activateApplication(app, pid: pid) else {
            throw MacCtlError("restore_focus_failed", "未能在时限内归还焦点给 pid=\(pid)。")
        }
        if !windows.isEmpty {
            _ = try await WindowManager.waitForStableWindow(
                pid: pid,
                windowId: fullscreen?.windowId,
                expectedFrame: fullscreen?.bounds,
                requireActive: true,
                timeout: 2.5
            )
        }
        return "ok restore-focus pid=\(pid)"
    }
}
