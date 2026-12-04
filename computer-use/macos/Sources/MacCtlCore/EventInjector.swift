import AppKit
import CoreGraphics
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
            let restored = withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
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
            let restored = withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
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
            let restored = withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
                postMouseClick(at: pt, windowId: window.windowId, rightButton: false, doubleClick: false, pid: nil)
                postUnicodeText(text, pid: nil)
            }
            return (.activated, restored)
        }

        postMouseClick(at: pt, windowId: window.windowId, rightButton: false, doubleClick: false, pid: window.pid)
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
            let restored = withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
                postMouseClick(at: pt, windowId: window.windowId, rightButton: rightButton, doubleClick: doubleClick, pid: nil)
            }
            return (.activated, restored)
        }

        postMouseClick(at: pt, windowId: window.windowId, rightButton: rightButton, doubleClick: doubleClick, pid: window.pid)
        return (.pidEvent, false)
    }

    /// Sends smooth pixel scroll events at relative window coordinates `(rx, ry)`.
    /// Defaults to non-activating `CGEvent.postToPid` in `.auto` and `.background` modes;
    /// only activates the target window when `mode == .activate`.
    public static func sendScroll(
        window: WindowInfo,
        rx: Double,
        ry: Double,
        dx: Int32,
        dy: Int32,
        mode: RequestedMode,
        restoreFocus: Bool
    ) throws -> (ExecutionMode, Bool) {
        try Permissions.requireAccessibility()
        let pt = CGPoint(x: window.bounds.x + rx, y: window.bounds.y + ry)

        if shouldActivate(for: mode) {
            let restored = withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
                postScroll(at: pt, windowId: window.windowId, dx: dx, dy: dy, pid: nil)
            }
            return (.activated, restored)
        }

        postScroll(at: pt, windowId: window.windowId, dx: dx, dy: dy, pid: window.pid)
        return (.pidEvent, false)
    }

    // MARK: - Low-level CGEvent Delivery

    private static func postKey(_ parsed: ParsedKeystroke, pid: Int32?) {
        let down = CGEvent(keyboardEventSource: nil, virtualKey: parsed.keyCode, keyDown: true)
        down?.flags = parsed.flags
        let up = CGEvent(keyboardEventSource: nil, virtualKey: parsed.keyCode, keyDown: false)
        up?.flags = parsed.flags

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
            let down = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: true)
            down?.keyboardSetUnicodeString(stringLength: chars.count, unicodeString: &chars)
            let up = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: false)
            up?.keyboardSetUnicodeString(stringLength: chars.count, unicodeString: &chars)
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
        windowId: UInt32,
        rightButton: Bool,
        doubleClick: Bool,
        pid: Int32?
    ) {
        let btn: CGMouseButton = rightButton ? .right : .left
        let downType: CGEventType = rightButton ? .rightMouseDown : .leftMouseDown
        let upType: CGEventType = rightButton ? .rightMouseUp : .leftMouseUp

        func deliver(_ ev: CGEvent?) {
            guard let ev else { return }
            ev.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(windowId))
            ev.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(windowId))
            if let pid {
                ev.postToPid(pid)
            } else {
                ev.post(tap: .cghidEventTap)
            }
        }

        // Send mouseMoved first so AppKit/Electron/GPUI update internal hover/cursor state
        // before receiving button down/up (postToPid does not move the physical system cursor).
        deliver(CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: btn))
        usleep(pid == nil ? 30_000 : 15_000)

        let clicks = doubleClick ? 2 : 1
        for clickState in 1...clicks {
            let down = CGEvent(mouseEventSource: nil, mouseType: downType, mouseCursorPosition: pt, mouseButton: btn)
            down?.setIntegerValueField(.mouseEventClickState, value: Int64(clickState))
            let up = CGEvent(mouseEventSource: nil, mouseType: upType, mouseCursorPosition: pt, mouseButton: btn)
            up?.setIntegerValueField(.mouseEventClickState, value: Int64(clickState))
            deliver(down)
            usleep(40_000)
            deliver(up)
            usleep(40_000)
        }
        usleep(60_000)
    }

    private static func postScroll(at pt: CGPoint, windowId: UInt32, dx: Int32, dy: Int32, pid: Int32?) {
        func deliver(_ ev: CGEvent?) {
            guard let ev else { return }
            ev.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(windowId))
            ev.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(windowId))
            if let pid {
                ev.postToPid(pid)
            } else {
                ev.post(tap: .cghidEventTap)
            }
        }

        deliver(CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left))
        usleep(pid == nil ? 30_000 : 15_000)

        let steps = 6
        let stepY = dy / Int32(steps)
        let stepX = dx / Int32(steps)
        for _ in 0..<steps {
            if let ev = CGEvent(
                scrollWheelEvent2Source: nil,
                units: .pixel,
                wheelCount: 2,
                wheel1: stepY,
                wheel2: stepX,
                wheel3: 0
            ) {
                ev.location = pt
                deliver(ev)
            }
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
    ) -> Bool {
        let prevFront = NSWorkspace.shared.frontmostApplication
        let prevCursor = CGEvent(source: nil)?.location
        let wasDifferent = prevFront != nil && prevFront?.processIdentifier != window.pid

        if wasDifferent {
            bringFrontmost(pid: window.pid, window: window)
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

    private static func bringFrontmost(pid: Int32, window: WindowInfo) {
        if let app = NSRunningApplication(processIdentifier: pid) {
            app.activate(options: [.activateAllWindows])
        }
        Accessibility.raiseWindow(window: window)
        if waitForFrontmost(pid: pid, timeoutMs: 40) {
            usleep(20_000)
            return
        }
        // Use System Events fallback if macOS 14+ cooperative activation kept the previous app active.
        activateViaSystemEvents(pid: pid)
        Accessibility.raiseWindow(window: window)
        _ = waitForFrontmost(pid: pid, timeoutMs: 120)
        usleep(20_000)
    }

    private static func restoreFrontmost(app: NSRunningApplication) -> Bool {
        let pid = app.processIdentifier
        app.activate(options: [.activateAllWindows])
        if waitForFrontmost(pid: pid, timeoutMs: 40) {
            return true
        }
        // macOS 14+ cooperative activation often ignores NSRunningApplication.activate from a background CLI.
        activateViaSystemEvents(pid: pid)
        return waitForFrontmost(pid: pid, timeoutMs: 150)
    }

    private static func waitForFrontmost(pid: Int32, timeoutMs: Int) -> Bool {
        let stepUs: useconds_t = 10_000
        let maxSteps = max(1, timeoutMs / 10)
        for _ in 0..<maxSteps {
            if NSWorkspace.shared.frontmostApplication?.processIdentifier == pid {
                return true
            }
            usleep(stepUs)
        }
        return NSWorkspace.shared.frontmostApplication?.processIdentifier == pid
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
        try? proc.run()
        proc.waitUntilExit()
    }
}
