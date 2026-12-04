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

    /// Sends a key combination either directly to `target.pid` (L2 background) or via short activation (L3).
    public static func sendKey(
        window: WindowInfo,
        combo: String,
        mode: RequestedMode,
        restoreFocus: Bool
    ) throws -> (ExecutionMode, Bool) {
        try Permissions.requireAccessibility()
        let parsed = try parseKeystroke(combo)

        if mode == .activate {
            let restored = withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
                postKey(parsed, pid: nil)
            }
            return (.activated, restored)
        }

        // L2 true background process-targeted key delivery via CGEvent.postToPid!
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
        if mode == .activate {
            let restored = withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
                postUnicodeText(text, pid: nil)
            }
            return (.activated, restored)
        }
        postUnicodeText(text, pid: window.pid)
        return (.pidEvent, false)
    }

    /// Sends a coordinate click relative to `window.bounds`.
    /// In `.background` mode uses `CGEvent.postToPid`; in `.activate` or `.auto` (for raw coords) can briefly activate & restore focus.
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

        if mode == .background {
            postMouseClick(at: pt, windowId: window.windowId, rightButton: rightButton, doubleClick: doubleClick, pid: window.pid)
            return (.pidEvent, false)
        }

        // Raw coordinate clicks on custom GPU/AppKit windows work most reliably with brief activation + instant focus restore.
        let restored = withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
            postMouseClick(at: pt, windowId: window.windowId, rightButton: rightButton, doubleClick: doubleClick, pid: nil)
        }
        return (.activated, restored)
    }

    /// Sends smooth pixel scroll events at relative window coordinates `(rx, ry)`.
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

        if mode == .background {
            postScroll(at: pt, dx: dx, dy: dy, pid: window.pid)
            return (.pidEvent, false)
        }

        let restored = withTemporaryActivation(window: window, restoreFocus: restoreFocus) {
            postScroll(at: pt, dx: dx, dy: dy, pid: nil)
        }
        return (.activated, restored)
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

        if pid == nil {
            deliver(CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: btn))
            usleep(30_000)
        }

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
        usleep(80_000)
    }

    private static func postScroll(at pt: CGPoint, dx: Int32, dy: Int32, pid: Int32?) {
        if pid == nil {
            let move = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left)
            move?.post(tap: .cghidEventTap)
            usleep(30_000)
        }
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
                if let pid {
                    ev.postToPid(pid)
                } else {
                    ev.post(tap: .cghidEventTap)
                }
            }
            usleep(22_000)
        }
        usleep(80_000)
    }

    /// Briefly brings `window`'s owning app to the front for L3 interaction,
    /// then immediately restores the user's previous frontmost application when `restoreFocus` is true.
    private static func withTemporaryActivation(
        window: WindowInfo,
        restoreFocus: Bool,
        body: () -> Void
    ) -> Bool {
        let prevFront = NSWorkspace.shared.frontmostApplication
        let wasDifferent = prevFront != nil && prevFront?.processIdentifier != window.pid

        if wasDifferent {
            bringFrontmost(pid: window.pid, window: window)
        } else {
            Accessibility.raiseWindow(window: window)
        }

        body()

        if restoreFocus && wasDifferent, let prev = prevFront {
            usleep(50_000)
            prev.activate(options: [.activateAllWindows])
            return true
        }
        return false
    }

    private static func bringFrontmost(pid: Int32, window: WindowInfo) {
        if let app = NSRunningApplication(processIdentifier: pid) {
            app.activate(options: [.activateAllWindows])
        }
        Accessibility.raiseWindow(window: window)
        // Use System Events fallback if macOS 14+ cooperative activation kept the previous app active.
        if NSWorkspace.shared.frontmostApplication?.processIdentifier != pid {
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
        usleep(120_000)
    }
}
