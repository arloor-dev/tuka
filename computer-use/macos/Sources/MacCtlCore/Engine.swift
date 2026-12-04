import Foundation
import AppKit

public struct ActionOptions: Sendable {
    public var mode: RequestedMode
    public var restoreFocus: Bool
    public var allowSensitive: Bool
    public var waitMs: Int
    public var screenshotOut: String?
    public var annotateScreenshot: Bool
    public var gridScreenshot: Bool

    public init(
        mode: RequestedMode = .auto,
        restoreFocus: Bool = true,
        allowSensitive: Bool = false,
        waitMs: Int = 150,
        screenshotOut: String? = nil,
        annotateScreenshot: Bool = false,
        gridScreenshot: Bool = false
    ) {
        self.mode = mode
        self.restoreFocus = restoreFocus
        self.allowSensitive = allowSensitive
        self.waitMs = waitMs
        self.screenshotOut = screenshotOut
        self.annotateScreenshot = annotateScreenshot
        self.gridScreenshot = gridScreenshot
    }
}

public enum Engine {
    public static func doctor() -> DoctorResult {
        Permissions.doctor()
    }

    public static func listWindows(
        app: String? = nil,
        title: String? = nil,
        pid: Int32? = nil,
        includeOffScreen: Bool = true
    ) -> [WindowInfo] {
        WindowManager.listWindows(
            appFilter: app,
            titleFilter: title,
            pidFilter: pid,
            includeOffScreen: includeOffScreen
        )
    }

    public static func snapshot(
        selector: WindowSelector,
        maxNodes: Int = 250,
        maxDepth: Int = 16,
        includeStaticText: Bool = true,
        allowSensitive: Bool = false
    ) throws -> SnapshotResult {
        try snapshotWithPrevious(
            selector: selector,
            maxNodes: maxNodes,
            maxDepth: maxDepth,
            includeStaticText: includeStaticText,
            allowSensitive: allowSensitive
        ).current
    }

    public static func snapshotWithPrevious(
        selector: WindowSelector,
        maxNodes: Int = 250,
        maxDepth: Int = 16,
        includeStaticText: Bool = true,
        allowSensitive: Bool = false
    ) throws -> (current: SnapshotResult, previous: SnapshotResult?) {
        let win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: allowSensitive)
        let previous = Accessibility.loadSnapshot(windowId: win.windowId)
        let current = try Accessibility.snapshot(
            window: win,
            maxNodes: maxNodes,
            maxDepth: maxDepth,
            includeStaticText: includeStaticText
        )
        return (current, previous)
    }

    public static func screenshot(
        selector: WindowSelector,
        outPath: String,
        retina: Bool = false,
        annotate: Bool = false,
        grid: Bool = false,
        allowSensitive: Bool = false
    ) async throws -> ScreenshotResult {
        let win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: allowSensitive)
        var nodes: [AxNode] = []
        if annotate {
            if let snap = try? Accessibility.snapshot(window: win) {
                nodes = snap.nodes
            }
        }
        return try await ScreenCapture.captureWindow(
            window: win,
            outPath: outPath,
            retina: retina,
            annotateNodes: nodes,
            drawGrid: grid
        )
    }

    /// Clicks either a `@eN` accessibility reference (L1 AXPress → L2 background event / L3 activate)
    /// or relative coordinates `(rx, ry)` (L1.5 AX hit-test press → L2 background event / L3 activate).
    public static func click(
        selector: WindowSelector,
        ref: String? = nil,
        rx: Double? = nil,
        ry: Double? = nil,
        rightButton: Bool = false,
        doubleClick: Bool = false,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        try Permissions.requireUnlockedSession()
        var win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: options.allowSensitive)
        let previous = options.mode == .activate ? NSWorkspace.shared.frontmostApplication : nil
        var completed = false
        defer {
            // Failed operations must not strand the user in a different Space, even with no-restore-focus.
            if (!completed || options.restoreFocus), let previous,
               focusReturnPid(mode: options.mode, previousPid: previous.processIdentifier, targetPid: win.pid,
                              currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier) != nil {
                _ = EventInjector.restoreFrontmost(app: previous)
            }
        }
        if win.isOtherSpace && options.mode == .activate && !win.isHidden && !win.isMinimized {
            win = try await activateOtherSpace(win)
        }
        try requireVisible(win)

        var usedMode: ExecutionMode = .ax
        var restored = false
        var detail = ""

        if let ref, !ref.isEmpty {
            let (node, element) = try Accessibility.resolveRef(ref, window: win)
            CursorOverlayClient.notifyClick(
                window: win,
                rx: node.frame.centerX,
                ry: node.frame.centerY,
                targetRect: node.frame,
                rightButton: rightButton,
                doubleClick: doubleClick
            )
            if !rightButton && !doubleClick && options.mode == .background,
               Accessibility.selectRow(containing: element) {
                detail = "AXSelect \(node.ref)"
            } else if !rightButton && !doubleClick && options.mode == .auto {
                if Accessibility.performPress(element: element) {
                    usedMode = .ax
                    detail = "AXPress \(node.ref) (\(node.role) \(node.title ?? node.description ?? ""))"
                } else {
                    // Fallback to clicking the center of the resolved element's frame without escalating auto to activate.
                    let cx = node.frame.centerX
                    let cy = node.frame.centerY
                    let (m, r) = try EventInjector.sendClick(
                        window: win,
                        rx: cx,
                        ry: cy,
                        rightButton: rightButton,
                        doubleClick: doubleClick,
                        mode: options.mode,
                        restoreFocus: false
                    )
                    usedMode = m
                    restored = r
                    detail = "fallback click \(node.ref) at (\(Int(cx)), \(Int(cy)))"
                }
            } else {
                let cx = node.frame.centerX
                let cy = node.frame.centerY
                let (m, r) = try EventInjector.sendClick(
                    window: win,
                    rx: cx,
                    ry: cy,
                    rightButton: rightButton,
                    doubleClick: doubleClick,
                    mode: options.mode,
                    restoreFocus: false
                )
                usedMode = m
                restored = r
                detail = "click \(node.ref) at (\(Int(cx)), \(Int(cy)))"
            }
        } else if let rx, let ry {
            CursorOverlayClient.notifyClick(
                window: win,
                rx: rx,
                ry: ry,
                rightButton: rightButton,
                doubleClick: doubleClick
            )
            // Background bypasses AXPress, but verified AX row selection is safe in both modes.
            if !rightButton && !doubleClick && options.mode != .activate,
               let hitDesc = Accessibility.performPressAt(window: win, rx: rx, ry: ry, rowsOnly: options.mode == .background)
            {
                usedMode = .ax
                restored = false
                detail = "AXPress rel(\(Int(rx)), \(Int(ry))) -> \(hitDesc)"
            } else {
                let (m, r) = try EventInjector.sendClick(
                    window: win,
                    rx: rx,
                    ry: ry,
                    rightButton: rightButton,
                    doubleClick: doubleClick,
                    mode: options.mode,
                    restoreFocus: false
                )
                usedMode = m
                restored = r
                detail = "click rel(\(Int(rx)), \(Int(ry)))"
            }
        } else {
            throw MacCtlError("invalid_argument", "click 需要传入 `@eN` 控件引用或 `<rx> <ry>` 窗口相对坐标。")
        }

        let shotPath = try await postActionWaitAndCapture(window: win, options: options)
        let focusRestored = options.restoreFocus
            && focusReturnPid(mode: options.mode, previousPid: previous?.processIdentifier, targetPid: win.pid,
                              currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier) != nil
            && previous.map { EventInjector.restoreFrontmost(app: $0) } == true
        completed = true
        return ActionResult(
            ok: true,
            action: "click",
            mode: usedMode,
            window: win,
            detail: detail,
            restoredFocus: focusRestored || restored,
            screenshotPath: shotPath,
            previousPid: focusReturnPid(mode: options.mode, previousPid: previous?.processIdentifier, targetPid: win.pid,
                                        currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier)
        )
    }

    /// Fills text into a `@eN` input via L1 `AXSetValue` (falls back to click + type if not settable).
    public static func fill(
        selector: WindowSelector,
        ref: String,
        text: String,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        try Permissions.requireUnlockedSession()
        var win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: options.allowSensitive)
        let previous = options.mode == .activate ? NSWorkspace.shared.frontmostApplication : nil
        var completed = false
        defer {
            // Failed operations must not strand the user in a different Space, even with no-restore-focus.
            if (!completed || options.restoreFocus), let previous,
               focusReturnPid(mode: options.mode, previousPid: previous.processIdentifier, targetPid: win.pid,
                              currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier) != nil {
                _ = EventInjector.restoreFrontmost(app: previous)
            }
        }
        if win.isOtherSpace && options.mode == .activate && !win.isHidden && !win.isMinimized {
            win = try await activateOtherSpace(win)
        }
        try requireVisible(win)
        let (node, element) = try Accessibility.resolveRef(ref, window: win)
        CursorOverlayClient.notifyFill(
            window: win,
            rx: node.frame.centerX,
            ry: node.frame.centerY,
            targetRect: node.frame
        )

        var usedMode: ExecutionMode = .ax
        var restored = false
        var detail = ""

        if options.mode != .activate && Accessibility.performFill(element: element, text: text) {
            usedMode = .ax
            detail = "AXSetValue \(node.ref) (\(text.count) chars)"
        } else {
            // Fallback: click + type in one scope (L2 background in auto/background, single L3 activation in activate).
            let cx = node.frame.centerX
            let cy = node.frame.centerY
            let (m, r) = try EventInjector.sendClickAndType(
                window: win,
                rx: cx,
                ry: cy,
                text: text,
                mode: options.mode,
                restoreFocus: false
            )
            usedMode = m
            restored = r
            detail = "fallback click+type \(node.ref) (\(text.count) chars)"
        }

        let shotPath = try await postActionWaitAndCapture(window: win, options: options)
        let focusRestored = options.restoreFocus
            && focusReturnPid(mode: options.mode, previousPid: previous?.processIdentifier, targetPid: win.pid,
                              currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier) != nil
            && previous.map { EventInjector.restoreFrontmost(app: $0) } == true
        completed = true
        return ActionResult(
            ok: true,
            action: "fill",
            mode: usedMode,
            window: win,
            detail: detail,
            restoredFocus: focusRestored || restored,
            screenshotPath: shotPath,
            previousPid: focusReturnPid(mode: options.mode, previousPid: previous?.processIdentifier, targetPid: win.pid,
                                        currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier)
        )
    }

    public static func key(
        selector: WindowSelector,
        combo: String,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        try Permissions.requireUnlockedSession()
        var win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: options.allowSensitive)
        let previous = options.mode == .activate ? NSWorkspace.shared.frontmostApplication : nil
        var completed = false
        defer {
            // Failed operations must not strand the user in a different Space, even with no-restore-focus.
            if (!completed || options.restoreFocus), let previous,
               focusReturnPid(mode: options.mode, previousPid: previous.processIdentifier, targetPid: win.pid,
                              currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier) != nil {
                _ = EventInjector.restoreFrontmost(app: previous)
            }
        }
        if win.isOtherSpace && options.mode == .activate && !win.isHidden && !win.isMinimized {
            win = try await activateOtherSpace(win)
        }
        try requireVisible(win)
        CursorOverlayClient.notifyKey(window: win, combo: combo)
        let (m, r) = try EventInjector.sendKey(
            window: win,
            combo: combo,
            mode: options.mode,
            restoreFocus: false
        )
        let shotPath = try await postActionWaitAndCapture(window: win, options: options)
        let focusRestored = options.restoreFocus
            && focusReturnPid(mode: options.mode, previousPid: previous?.processIdentifier, targetPid: win.pid,
                              currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier) != nil
            && previous.map { EventInjector.restoreFrontmost(app: $0) } == true
        completed = true
        return ActionResult(
            ok: true,
            action: "key",
            mode: m,
            window: win,
            detail: "key \(combo)",
            restoredFocus: focusRestored || r,
            screenshotPath: shotPath,
            previousPid: focusReturnPid(mode: options.mode, previousPid: previous?.processIdentifier, targetPid: win.pid,
                                        currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier)
        )
    }

    public static func typeText(
        selector: WindowSelector,
        text: String,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        try Permissions.requireUnlockedSession()
        var win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: options.allowSensitive)
        let previous = options.mode == .activate ? NSWorkspace.shared.frontmostApplication : nil
        var completed = false
        defer {
            // Failed operations must not strand the user in a different Space, even with no-restore-focus.
            if (!completed || options.restoreFocus), let previous,
               focusReturnPid(mode: options.mode, previousPid: previous.processIdentifier, targetPid: win.pid,
                              currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier) != nil {
                _ = EventInjector.restoreFrontmost(app: previous)
            }
        }
        if win.isOtherSpace && options.mode == .activate && !win.isHidden && !win.isMinimized {
            win = try await activateOtherSpace(win)
        }
        try requireVisible(win)
        CursorOverlayClient.notifyType(window: win)
        let (m, r) = try EventInjector.sendType(
            window: win,
            text: text,
            mode: options.mode,
            restoreFocus: false
        )
        let shotPath = try await postActionWaitAndCapture(window: win, options: options)
        let focusRestored = options.restoreFocus
            && focusReturnPid(mode: options.mode, previousPid: previous?.processIdentifier, targetPid: win.pid,
                              currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier) != nil
            && previous.map { EventInjector.restoreFrontmost(app: $0) } == true
        completed = true
        return ActionResult(
            ok: true,
            action: "type",
            mode: m,
            window: win,
            detail: "type \(text.count) chars",
            restoredFocus: focusRestored || r,
            screenshotPath: shotPath,
            previousPid: focusReturnPid(mode: options.mode, previousPid: previous?.processIdentifier, targetPid: win.pid,
                                        currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier)
        )
    }

    public static func scroll(
        selector: WindowSelector,
        rx: Double,
        ry: Double,
        input: ScrollInput,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        try Permissions.requireUnlockedSession()
        let dx = input.dx, dy = input.dy
        var win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: options.allowSensitive)
        let previous = options.mode == .activate ? NSWorkspace.shared.frontmostApplication : nil
        var completed = false
        defer {
            // Failed operations must not strand the user in a different Space, even with no-restore-focus.
            if (!completed || options.restoreFocus), let previous,
               focusReturnPid(mode: options.mode, previousPid: previous.processIdentifier, targetPid: win.pid,
                              currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier) != nil {
                _ = EventInjector.restoreFrontmost(app: previous)
            }
        }
        if win.isOtherSpace && options.mode == .activate && !win.isHidden && !win.isMinimized {
            win = try await activateOtherSpace(win)
        }
        try requireVisible(win)
        CursorOverlayClient.notifyScroll(window: win, rx: rx, ry: ry, dx: dx, dy: dy)
        let (m, r) = try EventInjector.sendScroll(
            window: win,
            rx: rx,
            ry: ry,
            input: input,
            mode: options.mode,
            restoreFocus: false
        )
        let shotPath = try await postActionWaitAndCapture(window: win, options: options)
        let focusRestored = options.restoreFocus
            && focusReturnPid(mode: options.mode, previousPid: previous?.processIdentifier, targetPid: win.pid,
                              currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier) != nil
            && previous.map { EventInjector.restoreFrontmost(app: $0) } == true
        completed = true
        return ActionResult(
            ok: true,
            action: "scroll",
            mode: m,
            window: win,
            detail: "scroll rel(\(Int(rx)), \(Int(ry))) direction=\(input.direction.rawValue) amount=\(input.amount) gesture=phased",
            restoredFocus: focusRestored || r,
            screenshotPath: shotPath,
            previousPid: focusReturnPid(mode: options.mode, previousPid: previous?.processIdentifier, targetPid: win.pid,
                                        currentPid: NSWorkspace.shared.frontmostApplication?.processIdentifier)
        )
    }

    /// Only return focus that an explicit activation still holds. A user-selected third app wins.
    /// Shared by success metadata and failure cleanup so neither can claim unrelated focus changes.
    static func focusReturnPid(mode: RequestedMode, previousPid: Int32?, targetPid: Int32, currentPid: Int32?) -> Int32? {
        guard mode == .activate, let previousPid, previousPid != targetPid, currentPid == targetPid else { return nil }
        return previousPid
    }

    static func requireVisible(_ window: WindowInfo) throws {
        if window.isHidden {
            throw MacCtlError("app_hidden", "应用已隐藏；请先运行 show --app \"\(window.appName)\"。")
        }
        if window.isMinimized {
            throw MacCtlError("window_minimized", "窗口已最小化；请先运行 show --window \(window.windowId)。")
        }
        if window.isOtherSpace {
            throw MacCtlError("window_other_space", "窗口位于其他 Space；只读可直接 snapshot/screenshot，不需要 show。需要点击、滚动或输入时，使用 show --window \(window.windowId) --no-restore-focus 临时切换 Space，完成本段操作后用 restore-focus --pid <previousPid> 恢复原前台。")
        }
        if !window.isOnScreen {
            throw MacCtlError("window_offscreen", "窗口离屏；请先运行 show --window \(window.windowId) 或 show --app \"\(window.appName)\"。")
        }
    }

    /// Activation and Space animations are separate: wait for the window, then use refreshed bounds.
    static func activateOtherSpace(_ window: WindowInfo) async throws -> WindowInfo {
        try Permissions.requireAccessibility()
        guard EventInjector.bringFrontmost(pid: window.pid, window: window) else {
            throw MacCtlError("activation_failed", "未能激活其他 Space 的目标应用；未发送输入事件。")
        }
        let deadline = ProcessInfo.processInfo.systemUptime + 3.0
        repeat {
            try await Task.sleep(nanoseconds: 80_000_000)
            if let current = try? WindowManager.resolveWindow(WindowSelector(windowId: window.windowId)),
               current.isOnScreen && !current.isHidden && !current.isMinimized {
                // Leave time for the Space transition to settle before resolving coordinates again.
                try await Task.sleep(nanoseconds: 200_000_000)
                let settled = try WindowManager.resolveWindow(WindowSelector(windowId: window.windowId))
                if settled.isOnScreen && !settled.isHidden && !settled.isMinimized { return settled }
            }
        } while ProcessInfo.processInfo.systemUptime < deadline
        throw MacCtlError("window_other_space", "切换 Space 后目标窗口仍不可见；未发送输入。只读可直接 snapshot/screenshot。")
    }

    public static func restoreFocus(pid: Int32) throws -> String {
        try Permissions.requireUnlockedSession()
        guard pid > 0, let app = NSRunningApplication(processIdentifier: pid) else {
            throw MacCtlError("app_not_found", "未找到要恢复焦点的进程 pid=\(pid)。")
        }
        guard EventInjector.restoreFrontmost(app: app) else {
            throw MacCtlError("restore_focus_failed", "未能在时限内归还焦点给 pid=\(pid)。")
        }
        return "ok restore-focus pid=\(pid)"
    }

    private static func postActionWaitAndCapture(
        window: WindowInfo,
        options: ActionOptions
    ) async throws -> String? {
        if options.waitMs > 0 {
            try? await Task.sleep(nanoseconds: UInt64(options.waitMs) * 1_000_000)
        }
        guard let out = options.screenshotOut, !out.isEmpty else { return nil }
        var nodes: [AxNode] = []
        if options.annotateScreenshot {
            if let snap = try? Accessibility.snapshot(window: window) {
                nodes = snap.nodes
            }
        }
        let shot = try await ScreenCapture.captureWindow(
            window: window,
            outPath: out,
            retina: false,
            annotateNodes: nodes,
            drawGrid: options.gridScreenshot
        )
        return shot.path
    }
}
