import AppKit
import ApplicationServices

extension BackgroundTarget {
    func absolute(_ point: CGPoint) throws -> CGPoint {
        let b = window.bounds
        guard point.x >= 0, point.x < b.w, point.y >= 0, point.y < b.h else {
            throw MacCtlError("invalid_argument", "坐标必须在目标窗口内。")
        }
        return CGPoint(x: b.x + point.x, y: b.y + point.y)
    }

    func liveAbsolute(_ point: CGPoint) throws -> CGPoint {
        let live = try checkForeground()
        let b = live.bounds
        guard point.x >= 0, point.x < b.w, point.y >= 0, point.y < b.h else {
            throw MacCtlError("invalid_argument", "坐标必须在目标窗口内。")
        }
        return CGPoint(x: b.x + point.x, y: b.y + point.y)
    }

    func checkPoint(_ point: CGPoint) throws {
        let live = try checkForeground()
        // Reject if another on-screen window covers this exact screen point.
        let covering = EventInjector.coveringWindows(
            target: live,
            onScreenWindows: WindowManager.listWindows(includeOffScreen: false)
        )
        if covering.contains(where: { w in
            CGRect(x: w.bounds.x, y: w.bounds.y, width: w.bounds.w, height: w.bounds.h).contains(point)
        }) {
            throw BackgroundPolicy.ambiguous
        }
        // Best-effort AX check: always block secure password fields and mismatched windows,
        // but do not reject self-drawn GPUI/Metal/popover regions where AX hit-testing returns nil.
        var hit: AXUIElement?
        if AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(point.x), Float(point.y), &hit) == .success,
           let hit {
            if Accessibility.stringAttr(hit, kAXRoleAttribute) == "AXSecureTextField"
                || Accessibility.stringAttr(hit, kAXSubroleAttribute) == "AXSecureTextField" {
                throw BackgroundPolicy.denied
            }
            if let root = Accessibility.owningWindow(of: hit),
               let hitWinId = Accessibility.windowID(root),
               hitWinId != window.windowId {
                throw BackgroundPolicy.ambiguous
            }
        }
    }

    func postPair(_ down: CGEvent?, _ up: CGEvent?) throws {
        guard let down, let up else { throw BackgroundPolicy.unsupported }
        try checkForeground()
        down.post(tap: .cgSessionEventTap)
        up.post(tap: .cgSessionEventTap)
    }

    func input(_ text: String, key: Bool, field: AXUIElement? = nil) throws {
        try checkForeground()
        let app = AXUIElementCreateApplication(window.pid)
        var value: CFTypeRef?
        let focus: AXUIElement?
        if AXUIElementCopyAttributeValue(app, kAXFocusedUIElementAttribute as CFString, &value) == .success,
           let value, CFGetTypeID(value) == AXUIElementGetTypeID() {
            focus = (value as! AXUIElement)
        } else {
            focus = nil
        }
        if let focus {
            guard Accessibility.stringAttr(focus, kAXSubroleAttribute) != "AXSecureTextField",
                  Accessibility.stringAttr(focus, kAXRoleAttribute) != "AXSecureTextField" else {
                throw BackgroundPolicy.denied
            }
        }
        if key {
            let parsed = try EventInjector.parseKeystroke(text)
            try postPair(EventInjector.makeKeyEvent(parsed, down: true), EventInjector.makeKeyEvent(parsed, down: false))
            return
        }
        var units = text[...]
        while !units.isEmpty {
            let chunk = units.prefix(8)
            var chars = Array(chunk.utf16)
            guard chars.count <= 255 else { throw BackgroundPolicy.unsupported }
            try checkForeground()
            if let focus {
                var live: CFTypeRef?
                if AXUIElementCopyAttributeValue(app, kAXFocusedUIElementAttribute as CFString, &live) == .success,
                   let live, CFGetTypeID(live) == AXUIElementGetTypeID() {
                    let liveEl = live as! AXUIElement
                    if Accessibility.stringAttr(liveEl, kAXSubroleAttribute) == "AXSecureTextField"
                        || Accessibility.stringAttr(liveEl, kAXRoleAttribute) == "AXSecureTextField" {
                        throw BackgroundPolicy.denied
                    }
                    if !CFEqual(liveEl, focus) { throw BackgroundPolicy.changed }
                }
            }
            try postPair(EventInjector.makeUnicodeEvent(&chars, down: true), EventInjector.makeUnicodeEvent(&chars, down: false))
            units = units.dropFirst(chunk.count)
        }
    }
}

extension Engine {
    static func foreground(_ target: BackgroundTarget, action: String, options: ActionOptions,
                           perform: () async throws -> Void) async throws -> ActionResult {
        var changed = false
        let restored: Bool
        let previousPid: Int32?
        do {
            try await target.activate(changed: &changed)
            try await perform()
            try await Task.sleep(nanoseconds: 80_000_000)
            if options.restoreFocus {
                restored = changed && target.restore()
                previousPid = (changed && !restored && target.front != target.window.pid) ? target.front : nil
            } else {
                restored = false
                previousPid = (changed && target.front != target.window.pid) ? target.front : nil
            }
        } catch {
            if changed { _ = target.restore() }
            throw error
        }
        let shot = try await postActionWaitAndCapture(window: target.window, options: options)
        let detail = options.restoreFocus
            ? "dispatched; verify effect; focus restored=\(restored)"
            : "dispatched; verify effect"
        return ActionResult(ok: true, action: action, mode: .activated, window: target.window,
                            detail: detail, restoredFocus: restored, screenshotPath: shot, previousPid: previousPid)
    }

    public static func keyboard(selector: WindowSelector, value: String, key: Bool, options: ActionOptions) async throws -> ActionResult {
        guard !value.isEmpty else { throw MacCtlError("invalid_argument", "缺少输入内容。") }
        if key { _ = try EventInjector.parseKeystroke(value) }
        let action = key ? "key" : "type"
        let target = try BackgroundTarget(selector, options: options, action: action)
        return try await foreground(target, action: action, options: options) {
            try target.input(value, key: key)
        }
    }
}
