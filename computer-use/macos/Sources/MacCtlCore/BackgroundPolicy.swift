import AppKit
import ApplicationServices

/// Validate before resolving any target.
public enum BackgroundPolicy {
    public static let denied = MacCtlError("background_requires_activation", "此模式或授权不允许该操作。")
    static let ambiguous = MacCtlError("background_target_ambiguous", "目标或前台状态无法确认，请重新读取窗口和快照。")
    static let unknown = MacCtlError("background_effect_unverified", "可能已经生效，只读核对，不要重复执行。")
    static let changed = MacCtlError("background_isolation_changed", "前台或窗口状态变化，停止写入，不恢复焦点。")
    static let unsupported = MacCtlError("background_action_unsupported", "此目标没有已验证的后台操作路径。")
    static let activationFailed = MacCtlError("activation_failed", "未能将目标窗口切至前台，未发送输入。")

    // LaunchServices can omit launchDate for executables started via Process.
    // Use the same kernel identity at capture, resolution and every mutation check.
    static func processStartMicros(_ pid: Int32) -> UInt64? {
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard pid > 0, proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size,
              info.pbi_pid == UInt32(pid), info.pbi_start_tvsec > 0, info.pbi_start_tvusec < 1_000_000
        else { return nil }
        return info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec
    }

    static func canTryBackgroundPath(_ window: WindowInfo) -> Bool {
        !window.isHidden && !window.isMinimized && (window.isOnScreen || window.isOtherSpace)
    }

    public static func validate(_ args: [String]) throws {
        var windowSeen = false
        var pidSeen = false
        for (i, raw) in args.enumerated() {
            if raw == "--" { break }
            let pair = raw.lowercased().split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
            switch pair.first {
            case "--mode", "--background", "--activate", "--restore-focus", "--allow-sensitive":
                throw denied
            case "--pid":
                let value = pair.count == 2 ? String(pair[1]) : (i + 1 < args.count ? args[i + 1] : "")
                guard !pidSeen, let pid = Int32(value), pid > 0 else { throw ambiguous }
                pidSeen = true
            case "--window", "-w":
                guard !windowSeen else { throw ambiguous }
                windowSeen = true
            default: break
            }
        }
    }
    static func activateApplication(_ app: NSRunningApplication, pid: Int32) -> Bool {
        let appEl = AXUIElementCreateApplication(pid)
        _ = AXUIElementSetAttributeValue(appEl, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
        _ = app.activate(options: [.activateAllWindows])
        for _ in 0..<15 {
            if EventInjector.currentFrontmostApplication()?.processIdentifier == pid {
                return true
            }
            usleep(20_000)
        }
        EventInjector.activateViaSystemEvents(pid: pid)
        for _ in 0..<25 {
            if EventInjector.currentFrontmostApplication()?.processIdentifier == pid {
                return true
            }
            usleep(20_000)
        }
        return EventInjector.currentFrontmostApplication()?.processIdentifier == pid
    }
}

/// Sample both sides of each AX mutation. Never warp the cursor or repair focus.
struct BackgroundTarget {
    let window: WindowInfo
    let snapshot: SnapshotResult?
    let processStartMicros: UInt64
    let front: Int32
    let focused: AXUIElement?
    private let spaces: [UInt64]
    private let covers: [UInt32]

    static func focusedWindow(_ pid: Int32) -> AXUIElement? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(AXUIElementCreateApplication(pid), kAXFocusedWindowAttribute as CFString, &value) == .success,
              let value, CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        return (value as! AXUIElement)
    }

    static func sameWindowIdentity(_ a: WindowInfo, _ b: WindowInfo) -> Bool {
        a.windowId == b.windowId
            && a.pid == b.pid
            && a.bundleId == b.bundleId
            && a.bounds == b.bounds
            && a.isOnScreen == b.isOnScreen
            && a.isHidden == b.isHidden
            && a.isMinimized == b.isMinimized
            && a.isOtherSpace == b.isOtherSpace
    }

    static func sameBundle(_ actual: String?, _ expected: String) -> Bool {
        (actual ?? "") == expected
    }

    private static func sameElement(_ a: AXUIElement?, _ b: AXUIElement?) -> Bool {
        switch (a, b) {
        case (nil, nil): return true
        case let (lhs?, rhs?): return CFEqual(lhs, rhs)
        default: return false
        }
    }

    private static func activeSpaces() -> [UInt64]? {
        WindowManager.activeSpaceIDs()
    }

    init(_ selector: WindowSelector, options: ActionOptions, action: String, requireSnapshot: Bool = false) throws {
        guard !options.allowSensitive else { throw BackgroundPolicy.denied }
        guard !selector.isEmpty else { throw BackgroundPolicy.ambiguous }
        try Permissions.requireUnlockedSession()
        try Permissions.requireAccessibility()
        let win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: false)
        func ambiguous(_ reason: String) -> MacCtlError {
            MacCtlError("background_target_ambiguous", "目标或前台状态无法确认（\(reason)），请重新读取窗口和快照。")
        }
        guard selector.pid == nil || selector.pid == win.pid
        else { throw ambiguous("selector") }
        guard let app = NSRunningApplication(processIdentifier: win.pid),
              Self.sameBundle(app.bundleIdentifier, win.bundleId)
        else { throw ambiguous("bundle") }
        guard let liveStart = BackgroundPolicy.processStartMicros(win.pid) else { throw ambiguous("process_start_unavailable") }
        let loadedSnap = Accessibility.loadSnapshot(windowId: win.windowId)
        let validSnap: SnapshotResult?
        if let snap = loadedSnap,
           Self.sameWindowIdentity(snap.window, win),
           snap.processStartMicros == liveStart {
            validSnap = snap
        } else if requireSnapshot {
            if loadedSnap == nil { throw ambiguous("snapshot_missing") }
            if let snap = loadedSnap, !Self.sameWindowIdentity(snap.window, win) { throw ambiguous("window_changed") }
            if loadedSnap?.processStartMicros == nil { throw ambiguous("snapshot_identity_missing") }
            throw ambiguous("process_changed")
        } else {
            validSnap = nil
        }
        guard let pid = EventInjector.currentFrontmostApplication()?.processIdentifier
        else { throw ambiguous("front_pid") }
        let focus = Self.focusedWindow(pid)
        guard let active = Self.activeSpaces() else { throw ambiguous("active_spaces") }
        window = win
        snapshot = validSnap
        processStartMicros = liveStart
        front = pid
        focused = focus
        spaces = active
        covers = EventInjector.coveringWindows(target: win, onScreenWindows: WindowManager.listWindows(includeOffScreen: false)).map(\.windowId)
    }

    func requireSnapshot() throws -> SnapshotResult {
        guard let snapshot else {
            throw MacCtlError("background_target_ambiguous", "目标缺少匹配快照，请先执行 snapshot。")
        }
        return snapshot
    }

    var isAlreadyFocused: Bool {
        guard front == window.pid, window.isOnScreen, !window.isHidden, !window.isMinimized, let focused else { return false }
        return Accessibility.windowID(focused) == window.windowId
    }

    var canTryBackgroundPath: Bool {
        BackgroundPolicy.canTryBackgroundPath(window)
    }

    func check() throws {
        try Task.checkCancellation()
        try Permissions.requireUnlockedSession()
        guard let app = NSRunningApplication(processIdentifier: window.pid), app.isActive == (front == window.pid),
              let start = BackgroundPolicy.processStartMicros(window.pid), start == processStartMicros,
              let live = try? WindowManager.resolveWindow(WindowSelector(windowId: window.windowId)),
              Self.sameWindowIdentity(live, window),
              Self.activeSpaces() == spaces, Self.sameElement(Self.focusedWindow(front), focused),
              EventInjector.currentFrontmostApplication()?.processIdentifier == front,
              EventInjector.displacedCoveringWindows(targetId: window.windowId, beforeCoveringIds: covers,
                afterOrder: WindowManager.listWindows(includeOffScreen: false).map(\.windowId)).isEmpty
        else { throw BackgroundPolicy.changed }
    }
}

extension BackgroundTarget {
    @discardableResult
    func checkForeground() throws -> WindowInfo {
        try Task.checkCancellation()
        try Permissions.requireUnlockedSession()
        guard EventInjector.currentFrontmostApplication()?.processIdentifier == window.pid,
              let focus = Self.focusedWindow(window.pid), Accessibility.windowID(focus) == window.windowId,
              BackgroundPolicy.processStartMicros(window.pid) == processStartMicros,
              let live = try? WindowManager.resolveWindow(WindowSelector(windowId: window.windowId)),
              live.pid == window.pid, live.bundleId == window.bundleId,
              abs(live.bounds.w - window.bounds.w) <= 1, abs(live.bounds.h - window.bounds.h) <= 1,
              live.isOnScreen, !live.isHidden, !live.isMinimized else { throw BackgroundPolicy.changed }
        return live
    }

    private static func requestFrontmost(app: NSRunningApplication, pid: Int32) {
        let appEl = AXUIElementCreateApplication(pid)
        _ = AXUIElementSetAttributeValue(appEl, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
        _ = app.activate(options: [.activateAllWindows])
    }

    private func waitForFrontmost(targetPid: Int32, allowedPreviousPid: Int32, steps: Int) async throws -> Bool {
        for _ in 0..<steps {
            try Task.checkCancellation()
            let active = EventInjector.currentFrontmostApplication()?.processIdentifier
            if active == targetPid { return true }
            if let active, active != allowedPreviousPid { throw BackgroundPolicy.changed }
            try await Task.sleep(nanoseconds: 25_000_000)
        }
        return EventInjector.currentFrontmostApplication()?.processIdentifier == targetPid
    }

    func activate(changed: inout Bool) async throws {
        try check()
        guard let app = NSRunningApplication(processIdentifier: window.pid) else {
            throw BackgroundPolicy.ambiguous
        }
        let appEl = AXUIElementCreateApplication(window.pid)
        if app.isHidden || window.isHidden {
            changed = true
            app.unhide()
            _ = AXUIElementSetAttributeValue(appEl, kAXHiddenAttribute as CFString, kCFBooleanFalse)
        }
        var root: AXUIElement?
        if let found = Accessibility.findAXWindow(appEl: appEl, target: window),
           Accessibility.windowID(found) == window.windowId {
            root = found
        }
        if let r = root {
            if window.isMinimized {
                changed = true
                _ = AXUIElementSetAttributeValue(r, kAXMinimizedAttribute as CFString, kCFBooleanFalse)
            }
            if !window.isOnScreen || front == window.pid {
                _ = AXUIElementSetAttributeValue(r, kAXMainAttribute as CFString, kCFBooleanTrue)
                _ = AXUIElementPerformAction(r, kAXRaiseAction as CFString)
            }
        }
        let needsActivation = front != window.pid || !window.isOnScreen || window.isHidden || window.isMinimized
        if needsActivation {
            changed = true
            Self.requestFrontmost(app: app, pid: window.pid)
            var isFront = try await waitForFrontmost(targetPid: window.pid, allowedPreviousPid: front, steps: 16)
            if !isFront {
                EventInjector.activateViaSystemEvents(pid: window.pid)
                isFront = try await waitForFrontmost(targetPid: window.pid, allowedPreviousPid: front, steps: 24)
            }
            guard isFront else { throw BackgroundPolicy.activationFailed }
        }
        if root == nil, let found = Accessibility.findAXWindow(appEl: appEl, target: window),
           Accessibility.windowID(found) == window.windowId {
            root = found
        }
        guard let targetRoot = root else { throw BackgroundPolicy.ambiguous }
        if window.isMinimized {
            _ = AXUIElementSetAttributeValue(targetRoot, kAXMinimizedAttribute as CFString, kCFBooleanFalse)
        }
        if !Self.sameElement(Self.focusedWindow(window.pid), targetRoot) {
            changed = true
            _ = AXUIElementSetAttributeValue(targetRoot, kAXMainAttribute as CFString, kCFBooleanTrue)
            _ = AXUIElementPerformAction(targetRoot, kAXRaiseAction as CFString)
        }
        for _ in 0..<60 {
            if (try? checkForeground()) != nil { return }
            let active = EventInjector.currentFrontmostApplication()?.processIdentifier
            if let active, active != window.pid, active != front { throw BackgroundPolicy.changed }
            try await Task.sleep(nanoseconds: 25_000_000)
        }
        throw BackgroundPolicy.activationFailed
    }

    func restore() -> Bool {
        guard (try? Permissions.requireUnlockedSession()) != nil,
              let original = NSRunningApplication(processIdentifier: front),
              EventInjector.currentFrontmostApplication()?.processIdentifier == window.pid else { return false }
        if front == window.pid {
            guard let focused, let current = Self.focusedWindow(window.pid),
                  !Self.sameElement(current, focused) else { return false }
            _ = AXUIElementPerformAction(focused, kAXRaiseAction as CFString)
            return Self.sameElement(Self.focusedWindow(front), focused)
        }
        guard BackgroundPolicy.activateApplication(original, pid: front) else { return false }
        if let focused, !Self.sameElement(Self.focusedWindow(front), focused) {
            _ = AXUIElementPerformAction(focused, kAXRaiseAction as CFString)
        }
        return focused == nil || Self.sameElement(Self.focusedWindow(front), focused)
    }
}
