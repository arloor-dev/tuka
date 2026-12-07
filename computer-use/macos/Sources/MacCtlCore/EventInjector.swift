import AppKit
import ApplicationServices
import CoreGraphics
import Darwin
import Dispatch
import Foundation

public struct ParsedKeystroke: Equatable, Sendable {
    public var keyCode: CGKeyCode
    public var flags: CGEventFlags

    public init(keyCode: CGKeyCode, flags: CGEventFlags) {
        self.keyCode = keyCode
        self.flags = flags
    }
}

public enum EventInjector {
    // A private source receives its own positive runtime state ID on macOS 15;
    // -1 requests allocation, it is not the ID stamped on resulting events.
    static let privateEventSource = CGEventSource(stateID: .privateState)!

    // PID posting bypasses WindowServer hit testing. The public pointer-window
    // hints alone do not populate AppKit's window-local event location. Resolve
    // this SPI at runtime so unsupported systems fail before sending input.
    private typealias SetWindowLocation = @convention(c) (CGEvent, Double, Double) -> Void
    private static let setWindowLocation: SetWindowLocation? = {
        let defaultHandle = UnsafeMutableRawPointer(bitPattern: -2) // RTLD_DEFAULT
        guard let symbol = dlsym(defaultHandle, "CGEventSetWindowLocation") else {
            return nil
        }
        return unsafeBitCast(symbol, to: SetWindowLocation.self)
    }()

    private static let keyMap: [String: CGKeyCode] = [
        "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9,
        "b": 11, "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17,
        "1": 18, "2": 19, "3": 20, "4": 21, "6": 22, "5": 23, "=": 24, "9": 25, "7": 26,
        "-": 27, "8": 28, "0": 29, "]": 30, "o": 31, "u": 32, "[": 33, "i": 34, "p": 35,
        "enter": 36, "return": 36, "l": 37, "j": 38, "'": 39, "k": 40, ";": 41, "\\": 42,
        ",": 43, "comma": 43, "/": 44, "slash": 44, "n": 45, "m": 46, ".": 47, "period": 47,
        "tab": 48, "space": 49, "`": 50, "backspace": 51, "delete": 51, "esc": 53, "escape": 53,
        "f1": 122, "f2": 120, "f3": 99, "f4": 118, "f5": 96, "f6": 97, "f7": 98, "f8": 100,
        "f9": 101, "f10": 109, "f11": 103, "f12": 111,
        "home": 115, "pageup": 116, "forwarddelete": 117, "end": 119, "pagedown": 121,
        "left": 123, "right": 124, "down": 125, "up": 126,
    ]

    public static func parseKeystroke(_ spec: String) throws -> ParsedKeystroke {
        let rawTokens = spec
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .split(separator: "+")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }
            .filter { !$0.isEmpty }

        guard !rawTokens.isEmpty else {
            throw MacCtlError("invalid_key", "按键组合不能为空。")
        }

        var flags: CGEventFlags = []
        var keyToken: String?
        for tok in rawTokens {
            switch tok {
            case "cmd", "command", "meta", "super":
                flags.insert(.maskCommand)
            case "shift":
                flags.insert(.maskShift)
            case "alt", "opt", "option":
                flags.insert(.maskAlternate)
            case "ctrl", "control":
                flags.insert(.maskControl)
            default:
                keyToken = tok
            }
        }

        guard let key = keyToken else {
            throw MacCtlError("invalid_key", "按键组合缺少主键：\(spec)")
        }
        if let code = keyMap[key] {
            return ParsedKeystroke(keyCode: code, flags: flags)
        }
        if let numeric = UInt16(key) {
            return ParsedKeystroke(keyCode: numeric, flags: flags)
        }
        throw MacCtlError("invalid_key", "不支持的按键名：\(key)")
    }

    /// Returns true only when the caller explicitly requested foreground activation (`--mode activate`).
    /// Both `.auto` and `.background` default to non-activating L2 background event delivery.
    public static func shouldActivate(for mode: RequestedMode) -> Bool {
        mode == .activate
    }

    /// Sends a key combination either directly to `target.pid` (L2 background) or via short activation (L3).
    public static func sendKey(
        window: WindowInfo,
        combo: String,
        mode: RequestedMode,
        restoreFocus: Bool
    ) throws -> (ExecutionMode, Bool) {
        try Permissions.requireAccessibility()
        let parsed = try parseKeystroke(combo)

        if shouldActivate(for: mode) {
            let restored = try withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
                postKey(parsed, pid: nil)
            }
            return (.activated, restored)
        }

        // L2 true background process-targeted key delivery via CGEvent.postToPid.
        postKey(parsed, pid: window.pid)
        return (.pidEvent, false)
    }

    /// Types Unicode text directly into `target.pid` (L2 background) or via short activation (L3).
    public static func sendType(
        window: WindowInfo,
        text: String,
        mode: RequestedMode,
        restoreFocus: Bool
    ) throws -> (ExecutionMode, Bool) {
        try Permissions.requireAccessibility()
        if shouldActivate(for: mode) {
            let restored = try withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
                postUnicodeText(text, pid: nil)
            }
            return (.activated, restored)
        }
        postUnicodeText(text, pid: window.pid)
        return (.pidEvent, false)
    }

    /// Sends a coordinate click followed by Unicode text typing in a single activation scope when `mode == .activate`,
    /// or completely in the background via `CGEvent.postToPid` in `.auto` / `.background` modes.
    public static func sendClickAndType(
        window: WindowInfo,
        rx: Double,
        ry: Double,
        text: String,
        mode: RequestedMode,
        restoreFocus: Bool
    ) throws -> (ExecutionMode, Bool) {
        try Permissions.requireAccessibility()
        let pt = CGPoint(x: window.bounds.x + rx, y: window.bounds.y + ry)

        if shouldActivate(for: mode) {
            let restored = try withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
                postMouseClick(at: pt, window: window, rightButton: false, doubleClick: false, pid: nil)
                postUnicodeText(text, pid: nil)
            }
            return (.activated, restored)
        }

        try requireBackgroundPointerRouting()
        postMouseClick(at: pt, window: window, rightButton: false, doubleClick: false, pid: window.pid)
        postUnicodeText(text, pid: window.pid)
        return (.pidEvent, false)
    }

    /// Sends a coordinate click relative to `window.bounds`.
    /// Defaults to non-activating `CGEvent.postToPid` in `.auto` and `.background` modes;
    /// only activates the target window when `mode == .activate`.
    public static func sendClick(
        window: WindowInfo,
        rx: Double,
        ry: Double,
        rightButton: Bool = false,
        doubleClick: Bool = false,
        mode: RequestedMode,
        restoreFocus: Bool
    ) throws -> (ExecutionMode, Bool) {
        try Permissions.requireAccessibility()
        let pt = CGPoint(x: window.bounds.x + rx, y: window.bounds.y + ry)

        if shouldActivate(for: mode) {
            let restored = try withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
                postMouseClick(at: pt, window: window, rightButton: rightButton, doubleClick: doubleClick, pid: nil)
            }
            return (.activated, restored)
        }

        try requireBackgroundPointerRouting()
        postMouseClick(at: pt, window: window, rightButton: rightButton, doubleClick: doubleClick, pid: window.pid)
        return (.pidEvent, false)
    }

    /// Sends smooth pixel scroll events at relative window coordinates `(rx, ry)`.
    /// Emits a complete phased gesture to avoid mouse-wheel reversal/smoothing in Mos.
    /// Defaults to non-activating `CGEvent.postToPid` in `.auto` and `.background` modes;
    /// only activates the target window when `mode == .activate`.
    public static func sendScroll(
        window: WindowInfo,
        rx: Double,
        ry: Double,
        input: ScrollInput,
        mode: RequestedMode,
        restoreFocus: Bool
    ) throws -> (ExecutionMode, Bool) {
        try Permissions.requireAccessibility()
        let pt = CGPoint(x: window.bounds.x + rx, y: window.bounds.y + ry)
        let events = try makeScrollEvents(input: input)

        if shouldActivate(for: mode) {
            let restored = try withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
                postScroll(at: pt, window: window, events: events, pid: nil)
            }
            return (.activated, restored)
        }

        try requireBackgroundPointerRouting()
        postScroll(at: pt, window: window, events: events, pid: window.pid)
        return (.pidEvent, false)
    }

    // MARK: - Low-level CGEvent Delivery

    /// Input is the normal, visible window list in front-to-back CG order.
    /// Keep the top six overlapping windows, reversed for sequential AXRaise.
    static func coveringWindows(target: WindowInfo, onScreenWindows: [WindowInfo]) -> [WindowInfo] {
        guard let targetIndex = onScreenWindows.firstIndex(where: { $0.windowId == target.windowId }) else { return [] }
        let bounds = target.bounds
        return Array(onScreenWindows[..<targetIndex].filter { cover in
            let b = cover.bounds
            return cover.isOnScreen && !WindowManager.shouldExcludeWindow(
                owner: cover.appName, bundleId: cover.bundleId, title: cover.title,
                bounds: b, isOnScreen: cover.isOnScreen
            ) && b.x < bounds.x + bounds.w && b.x + b.w > bounds.x
                && b.y < bounds.y + bounds.h && b.y + b.h > bounds.y
        }.prefix(6).reversed())
    }

    /// Captured IDs are back-to-front; current CG order is front-to-back.
    /// Missing windows cannot be raised; a missing target gives no evidence to restore.
    static func displacedCoveringWindows(targetId: UInt32, beforeCoveringIds: [UInt32], afterOrder: [UInt32]) -> [UInt32] {
        guard let targetIndex = afterOrder.firstIndex(of: targetId) else { return [] }
        let behindTarget = Set(afterOrder.dropFirst(targetIndex + 1))
        return beforeCoveringIds.filter { behindTarget.contains($0) }
    }

    private static func restoreCoveringWindows(target: WindowInfo, covering: [WindowInfo]) {
        guard !covering.isEmpty else { return }
        let afterOrder = WindowManager.listWindows(includeOffScreen: false).map(\.windowId)
        guard !displacedCoveringWindows(targetId: target.windowId, beforeCoveringIds: covering.map(\.windowId),
                                        afterOrder: afterOrder).isEmpty else { return }
        // Re-raise all surviving covers: raising only a displaced lower cover
        // would put it above the undisplaced upper covers, reversing their order.
        let surviving = Set(afterOrder)
        for cover in covering where surviving.contains(cover.windowId) {
            Accessibility.raiseWindow(window: cover)
        }
    }

    private static func requireBackgroundPointerRouting() throws {
        guard setWindowLocation != nil else {
            throw MacCtlError(
                "background_pointer_unavailable",
                "当前系统不支持后台鼠标事件所需的窗口坐标投递；未发送事件。可显式使用 --mode activate。"
            )
        }
    }

    private static func routePointerEvent(_ event: CGEvent, at pt: CGPoint, window: WindowInfo) {
        // Field 51 is NSEvent.windowNumber; fields 91/92 are only pointer hints.
        // Stamp every move/down/up/wheel with its window-local, top-left position.
        event.setIntegerValueField(CGEventField(rawValue: 51)!, value: Int64(window.windowId))
        setWindowLocation?(event, pt.x - window.bounds.x, pt.y - window.bounds.y)
    }

    static func makeKeyEvent(_ parsed: ParsedKeystroke, down: Bool) -> CGEvent? {
        let event = CGEvent(keyboardEventSource: privateEventSource, virtualKey: parsed.keyCode, keyDown: down)
        event?.flags = parsed.flags
        return event
    }

    static func makeUnicodeEvent(_ chars: inout [UniChar], down: Bool) -> CGEvent? {
        let event = makeKeyEvent(ParsedKeystroke(keyCode: 0, flags: []), down: down)
        event?.keyboardSetUnicodeString(stringLength: chars.count, unicodeString: &chars)
        return event
    }

    static func makeMouseEvent(type: CGEventType, point: CGPoint, button: CGMouseButton) -> CGEvent? {
        let event = CGEvent(mouseEventSource: privateEventSource, mouseType: type, mouseCursorPosition: point, mouseButton: button)
        event?.flags = []
        return event
    }

    private static func postKey(_ parsed: ParsedKeystroke, pid: Int32?) {
        let down = makeKeyEvent(parsed, down: true)
        let up = makeKeyEvent(parsed, down: false)

        if let pid {
            down?.postToPid(pid)
            usleep(25_000)
            up?.postToPid(pid)
        } else {
            down?.post(tap: .cghidEventTap)
            usleep(25_000)
            up?.post(tap: .cghidEventTap)
        }
        usleep(60_000)
    }

    private static func postUnicodeText(_ text: String, pid: Int32?) {
        for scalar in text.unicodeScalars {
            if scalar == "\n" {
                postKey(ParsedKeystroke(keyCode: 36, flags: []), pid: pid)
                continue
            }
            var chars = Array(String(scalar).utf16)
            let down = makeUnicodeEvent(&chars, down: true)
            let up = makeUnicodeEvent(&chars, down: false)
            if let pid {
                down?.postToPid(pid)
                up?.postToPid(pid)
            } else {
                down?.post(tap: .cghidEventTap)
                up?.post(tap: .cghidEventTap)
            }
            usleep(10_000)
        }
        usleep(60_000)
    }

    private static func postMouseClick(
        at pt: CGPoint,
        window: WindowInfo,
        rightButton: Bool,
        doubleClick: Bool,
        pid: Int32?
    ) {
        let covering = pid != nil
            ? coveringWindows(target: window, onScreenWindows: WindowManager.listWindows(includeOffScreen: false))
            : []
        let btn: CGMouseButton = rightButton ? .right : .left
        let downType: CGEventType = rightButton ? .rightMouseDown : .leftMouseDown
        let upType: CGEventType = rightButton ? .rightMouseUp : .leftMouseUp

        func deliver(_ ev: CGEvent?) {
            guard let ev else { return }
            ev.flags = []
            ev.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(window.windowId))
            ev.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(window.windowId))
            if let pid {
                routePointerEvent(ev, at: pt, window: window)
                ev.postToPid(pid)
            } else {
                ev.post(tap: .cghidEventTap)
            }
        }

        // Send mouseMoved first so AppKit/Electron/GPUI update internal hover/cursor state
        // before receiving button down/up (postToPid does not move the physical system cursor).
        deliver(makeMouseEvent(type: .mouseMoved, point: pt, button: btn))
        usleep(pid == nil ? 30_000 : 15_000)

        let clicks = doubleClick ? 2 : 1
        for clickState in 1...clicks {
            let down = makeMouseEvent(type: downType, point: pt, button: btn)
            down?.setIntegerValueField(.mouseEventClickState, value: Int64(clickState))
            let up = makeMouseEvent(type: upType, point: pt, button: btn)
            up?.setIntegerValueField(.mouseEventClickState, value: Int64(clickState))
            deliver(down)
            usleep(40_000)
            // AppKit may order a window on mouse-down, including another window
            // in the frontmost app. Restore covers without activating their apps.
            restoreCoveringWindows(target: window, covering: covering)
            deliver(up)
            usleep(clickState == clicks ? 20_000 : 40_000)
            restoreCoveringWindows(target: window, covering: covering)
        }
        usleep(60_000)
    }

    /// Build the entire sequence before posting, so allocation failure cannot
    /// leave a partially opened gesture.
    static func makeScrollEvents(input: ScrollInput) throws -> [CGEvent] {
        let dx = input.dx, dy = input.dy
        let steps = Int(min(6, input.amount))
        var events: [CGEvent] = []
        func append(dx: Int32, dy: Int32, phase: CGScrollPhase) throws {
            guard let event = CGEvent(scrollWheelEvent2Source: privateEventSource, units: .pixel,
                                      wheelCount: 2, wheel1: dy, wheel2: dx, wheel3: 0) else {
                throw MacCtlError("event_creation_failed", "无法创建滚动事件；未发送事件。")
            }
            event.flags = []
            event.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
            event.setIntegerValueField(.scrollWheelEventScrollPhase, value: Int64(phase.rawValue))
            event.setIntegerValueField(.scrollWheelEventMomentumPhase, value: 0)
            events.append(event)
        }
        try append(dx: 0, dy: 0, phase: .began)
        for index in 0..<steps {
            // Cumulative division keeps every pixel, including amounts below six
            // and signed Int32 extremes, without multiplication overflow.
            let x = Int64(dx) * Int64(index + 1) / Int64(steps) - Int64(dx) * Int64(index) / Int64(steps)
            let y = Int64(dy) * Int64(index + 1) / Int64(steps) - Int64(dy) * Int64(index) / Int64(steps)
            try append(dx: Int32(x), dy: Int32(y), phase: .changed)
        }
        try append(dx: 0, dy: 0, phase: .ended)
        return events
    }

    private static func postScroll(at pt: CGPoint, window: WindowInfo, events: [CGEvent], pid: Int32?) {
        guard !events.isEmpty else { return }
        func deliver(_ ev: CGEvent?) {
            guard let ev else { return }
            ev.flags = []
            ev.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(window.windowId))
            ev.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(window.windowId))
            if let pid {
                routePointerEvent(ev, at: pt, window: window)
                ev.postToPid(pid)
            } else {
                ev.post(tap: .cghidEventTap)
            }
        }

        deliver(makeMouseEvent(type: .mouseMoved, point: pt, button: .left))
        usleep(pid == nil ? 30_000 : 15_000)

        for event in events {
            event.location = pt
            // Events were allocated together; stamp actual delivery time so
            // receivers see a gesture paced in time, not simultaneous changes.
            event.timestamp = DispatchTime.now().uptimeNanoseconds
            deliver(event)
            usleep(22_000)
        }
        usleep(60_000)
    }

    /// Briefly brings `window`'s owning app to the front for L3 interaction,
    /// then immediately restores the user's previous mouse cursor and frontmost application when `restoreFocus` is true.
    private static func withTemporaryActivation(
        window: WindowInfo,
        restoreFocus: Bool,
        body: () -> Void
    ) throws -> Bool {
        let prevFront = currentFrontmostApplication()
        let prevCursor = CGEvent(source: privateEventSource)?.location
        let wasDifferent = prevFront != nil && prevFront?.processIdentifier != window.pid

        if wasDifferent {
            guard bringFrontmost(pid: window.pid, window: window) else {
                if restoreFocus, let previous = prevFront { _ = restoreFrontmost(app: previous) }
                throw MacCtlError("activation_failed", "未能在时限内激活目标应用；未向前台发送输入。")
            }
        } else {
            Accessibility.raiseWindow(window: window)
        }

        body()

        if let prevCursor {
            CGWarpMouseCursorPosition(prevCursor)
        }

        if restoreFocus && wasDifferent, let prev = prevFront {
            usleep(30_000)
            return restoreFrontmost(app: prev)
        }
        return false
    }

    /// Live active check that does not rely on NSWorkspace's main-RunLoop KVO cache (which stays stale under dispatchMain).
    static func isFrontmost(pid: Int32) -> Bool {
        guard pid > 0 else { return false }
        return NSRunningApplication(processIdentifier: pid)?.isActive == true
    }

    /// Live frontmost application query safe under `dispatchMain()` without an AppKit RunLoop pump.
    static func currentFrontmostApplication() -> NSRunningApplication? {
        let systemWide = AXUIElementCreateSystemWide()
        var appRef: CFTypeRef?
        if AXUIElementCopyAttributeValue(systemWide, kAXFocusedApplicationAttribute as CFString, &appRef) == .success,
           let appRef {
            var pid: pid_t = 0
            if AXUIElementGetPid(appRef as! AXUIElement, &pid) == .success, pid > 0,
               let running = NSRunningApplication(processIdentifier: pid), running.isActive {
                return running
            }
        }
        for app in NSWorkspace.shared.runningApplications {
            let pid = app.processIdentifier
            if let fresh = NSRunningApplication(processIdentifier: pid), fresh.isActive {
                return fresh
            }
        }
        return nil
    }

    static func bringFrontmost(pid: Int32, window: WindowInfo) -> Bool {
        if let app = NSRunningApplication(processIdentifier: pid) {
            app.activate(options: [.activateAllWindows])
        }
        Accessibility.raiseWindow(window: window)
        if waitForFrontmost(pid: pid, timeoutMs: 350) {
            usleep(20_000)
            return true
        }
        // Use System Events fallback if macOS 14+ cooperative activation kept the previous app active.
        activateViaSystemEvents(pid: pid)
        Accessibility.raiseWindow(window: window)
        return waitForFrontmost(pid: pid, timeoutMs: 350)
    }

    static func restoreFrontmost(app: NSRunningApplication) -> Bool {
        let pid = app.processIdentifier
        app.activate(options: [.activateAllWindows])
        if waitForFrontmost(pid: pid, timeoutMs: 350) {
            return true
        }
        // macOS 14+ cooperative activation often ignores NSRunningApplication.activate from a background CLI.
        activateViaSystemEvents(pid: pid)
        return waitForFrontmost(pid: pid, timeoutMs: 350)
    }

    private static func waitForFrontmost(pid: Int32, timeoutMs: Int) -> Bool {
        let stepUs: useconds_t = 10_000
        let maxSteps = max(1, timeoutMs / 10)
        for _ in 0..<maxSteps {
            if isFrontmost(pid: pid) {
                return true
            }
            usleep(stepUs)
        }
        return isFrontmost(pid: pid)
    }

    private static func activateViaSystemEvents(pid: Int32) {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
        proc.arguments = [
            "-e",
            "tell application \"System Events\" to set frontmost of first process whose unix id is \(pid) to true",
        ]
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.nullDevice
        do { try proc.run() } catch { return }
        let deadline = ProcessInfo.processInfo.systemUptime + 0.8
        while proc.isRunning && ProcessInfo.processInfo.systemUptime < deadline { usleep(10_000) }
        if proc.isRunning {
            proc.terminate()
            usleep(20_000)
            if proc.isRunning { kill(proc.processIdentifier, SIGKILL) }
        }
    }
}
