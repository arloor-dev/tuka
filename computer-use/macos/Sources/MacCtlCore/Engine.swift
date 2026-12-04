import Foundation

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

    /// Clicks either a `@eN` accessibility reference (L1 AXPress → L2/L3 fallback) or relative coordinates `(rx, ry)`.
    public static func click(
        selector: WindowSelector,
        ref: String? = nil,
        rx: Double? = nil,
        ry: Double? = nil,
        rightButton: Bool = false,
        doubleClick: Bool = false,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        let win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: options.allowSensitive)

        var usedMode: ExecutionMode = .ax
        var restored = false
        var detail = ""

        if let ref, !ref.isEmpty {
            let (node, element) = try Accessibility.resolveRef(ref, window: win)
            if !rightButton && !doubleClick && options.mode != .activate {
                if Accessibility.performPress(element: element) {
                    usedMode = .ax
                    detail = "AXPress \(node.ref) (\(node.role) \(node.title ?? node.description ?? ""))"
                } else {
                    // Fallback to clicking the center of the resolved element's frame.
                    let cx = node.frame.centerX
                    let cy = node.frame.centerY
                    let fallbackMode: RequestedMode = options.mode == .background ? .background : .activate
                    let (m, r) = try EventInjector.sendClick(
                        window: win,
                        rx: cx,
                        ry: cy,
                        rightButton: rightButton,
                        doubleClick: doubleClick,
                        mode: fallbackMode,
                        restoreFocus: options.restoreFocus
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
                    mode: options.mode == .background ? .background : .activate,
                    restoreFocus: options.restoreFocus
                )
                usedMode = m
                restored = r
                detail = "click \(node.ref) at (\(Int(cx)), \(Int(cy)))"
            }
        } else if let rx, let ry {
            let (m, r) = try EventInjector.sendClick(
                window: win,
                rx: rx,
                ry: ry,
                rightButton: rightButton,
                doubleClick: doubleClick,
                mode: options.mode,
                restoreFocus: options.restoreFocus
            )
            usedMode = m
            restored = r
            detail = "click rel(\(Int(rx)), \(Int(ry)))"
        } else {
            throw MacCtlError("invalid_argument", "click 需要传入 `@eN` 控件引用或 `<rx> <ry>` 窗口相对坐标。")
        }

        let shotPath = try await postActionWaitAndCapture(window: win, options: options)
        return ActionResult(
            ok: true,
            action: "click",
            mode: usedMode,
            window: win,
            detail: detail,
            restoredFocus: restored,
            screenshotPath: shotPath
        )
    }

    /// Fills text into a `@eN` input via L1 `AXSetValue` (falls back to click + type if not settable).
    public static func fill(
        selector: WindowSelector,
        ref: String,
        text: String,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        let win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: options.allowSensitive)
        let (node, element) = try Accessibility.resolveRef(ref, window: win)

        var usedMode: ExecutionMode = .ax
        var restored = false
        var detail = ""

        if options.mode != .activate && Accessibility.performFill(element: element, text: text) {
            usedMode = .ax
            detail = "AXSetValue \(node.ref) (\(text.count) chars)"
        } else {
            // Fallback: focus element via click then type text.
            let cx = node.frame.centerX
            let cy = node.frame.centerY
            let targetMode: RequestedMode = options.mode == .background ? .background : .activate
            _ = try EventInjector.sendClick(
                window: win,
                rx: cx,
                ry: cy,
                mode: targetMode,
                restoreFocus: false
            )
            let (m, r) = try EventInjector.sendType(
                window: win,
                text: text,
                mode: targetMode,
                restoreFocus: options.restoreFocus
            )
            usedMode = m
            restored = r
            detail = "fallback click+type \(node.ref) (\(text.count) chars)"
        }

        let shotPath = try await postActionWaitAndCapture(window: win, options: options)
        return ActionResult(
            ok: true,
            action: "fill",
            mode: usedMode,
            window: win,
            detail: detail,
            restoredFocus: restored,
            screenshotPath: shotPath
        )
    }

    public static func key(
        selector: WindowSelector,
        combo: String,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        let win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: options.allowSensitive)
        let (m, r) = try EventInjector.sendKey(
            window: win,
            combo: combo,
            mode: options.mode,
            restoreFocus: options.restoreFocus
        )
        let shotPath = try await postActionWaitAndCapture(window: win, options: options)
        return ActionResult(
            ok: true,
            action: "key",
            mode: m,
            window: win,
            detail: "key \(combo)",
            restoredFocus: r,
            screenshotPath: shotPath
        )
    }

    public static func typeText(
        selector: WindowSelector,
        text: String,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        let win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: options.allowSensitive)
        let (m, r) = try EventInjector.sendType(
            window: win,
            text: text,
            mode: options.mode,
            restoreFocus: options.restoreFocus
        )
        let shotPath = try await postActionWaitAndCapture(window: win, options: options)
        return ActionResult(
            ok: true,
            action: "type",
            mode: m,
            window: win,
            detail: "type \(text.count) chars",
            restoredFocus: r,
            screenshotPath: shotPath
        )
    }

    public static func scroll(
        selector: WindowSelector,
        rx: Double,
        ry: Double,
        dx: Int32,
        dy: Int32,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        let win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: options.allowSensitive)
        let (m, r) = try EventInjector.sendScroll(
            window: win,
            rx: rx,
            ry: ry,
            dx: dx,
            dy: dy,
            mode: options.mode,
            restoreFocus: options.restoreFocus
        )
        let shotPath = try await postActionWaitAndCapture(window: win, options: options)
        return ActionResult(
            ok: true,
            action: "scroll",
            mode: m,
            window: win,
            detail: "scroll rel(\(Int(rx)), \(Int(ry))) dx=\(dx) dy=\(dy)",
            restoredFocus: r,
            screenshotPath: shotPath
        )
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
