import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

public struct WindowSelector: Sendable {
    public var windowId: UInt32?
    public var app: String?
    public var title: String?
    public var pid: Int32?

    public init(windowId: UInt32? = nil, app: String? = nil, title: String? = nil, pid: Int32? = nil) {
        self.windowId = windowId
        self.app = app
        self.title = title
        self.pid = pid
    }

    public var isEmpty: Bool {
        windowId == nil && (app?.isEmpty ?? true) && (title?.isEmpty ?? true) && pid == nil
    }
}

public enum WindowManager {
    // CGDisplayBounds and CGWindowBounds both use the global top-left coordinate system.
    static func activeDisplayBounds() -> [RectDTO] {
        var count: UInt32 = 0
        guard CGGetActiveDisplayList(0, nil, &count) == .success, count > 0 else { return [] }
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        guard CGGetActiveDisplayList(count, &ids, &count) == .success else { return [] }
        return ids.prefix(Int(count)).map {
            let r = CGDisplayBounds($0)
            return RectDTO(x: r.minX, y: r.minY, w: r.width, h: r.height)
        }
    }

    static func isFullScreen(bounds: RectDTO, displays: [RectDTO]) -> Bool {
        // Match the entire display, not its visible work area (menu bar/Dock excluded).
        displays.contains { d in
            abs(bounds.x - d.x) <= 1 && abs(bounds.y - d.y) <= 1
                && abs(bounds.w - d.w) <= 1 && abs(bounds.h - d.h) <= 1
        }
    }

    static func stableVisibleWindow(_ previous: WindowInfo?, _ current: WindowInfo?,
                                    expectedFrame: RectDTO? = nil, expectedSize: RectDTO? = nil) -> Bool {
        guard let previous, let current, previous.pid == current.pid, previous.windowId == current.windowId,
              previous.isOnScreen, !previous.isHidden, !previous.isMinimized, !previous.isOtherSpace,
              current.isOnScreen, !current.isHidden, !current.isMinimized, !current.isOtherSpace else { return false }
        let a = previous.bounds, b = current.bounds
        guard [b.x, b.y, b.w, b.h].allSatisfy(\.isFinite), b.w > 0, b.h > 0,
              abs(a.x - b.x) <= 1, abs(a.y - b.y) <= 1,
              abs(a.w - b.w) <= 1, abs(a.h - b.h) <= 1 else { return false }
        if let expected = expectedFrame, (abs(expected.x - b.x) > 1 || abs(expected.y - b.y) > 1) { return false }
        guard let expected = expectedFrame ?? expectedSize else { return true }
        return abs(expected.w - b.w) <= 1 && abs(expected.h - b.h) <= 1
    }

    static func waitForStableWindow(pid: Int32, windowId: UInt32? = nil, title: String? = nil,
                                    expectedFrame: RectDTO? = nil, expectedSize: RectDTO? = nil,
                                    requireActive: Bool = false, timeout: Double) async throws -> WindowInfo? {
        let deadline = ProcessInfo.processInfo.systemUptime + timeout
        var previous: WindowInfo?
        repeat {
            let visible = listWindows(titleFilter: title, pidFilter: pid, includeOffScreen: false, windowIdFilter: windowId)
            let current = !requireActive || EventInjector.isFrontmost(pid: pid) ? visible.first : nil
            if stableVisibleWindow(previous, current, expectedFrame: expectedFrame, expectedSize: expectedSize) { return current }
            previous = current
            try await Task.sleep(nanoseconds: 140_000_000)
        } while ProcessInfo.processInfo.systemUptime <= deadline
        return nil
    }

    static func activeSpaceIDs() -> [UInt64]? {
        let handle = UnsafeMutableRawPointer(bitPattern: -2)
        guard let symbol = dlsym(handle, "SLSCopyManagedDisplaySpaces"),
              let conn = dlsym(handle, "SLSMainConnectionID") else { return nil }
        let copy = unsafeBitCast(symbol, to: (@convention(c) (Int32) -> Unmanaged<CFArray>?).self)
        let id = unsafeBitCast(conn, to: (@convention(c) () -> Int32).self)()
        guard let displays = copy(id)?.takeRetainedValue() as? [[String: Any]], !displays.isEmpty else { return nil }
        let ids = displays.compactMap { display -> UInt64? in
            let space = display["Current Space"] as? [String: Any]
            return (space?["id64"] ?? space?["ManagedSpaceID"]) as? UInt64
        }
        return ids.count == displays.count ? ids : nil
    }

    static func windowSpaceIDs(for windowId: UInt32) -> [UInt64]? {
        let handle = UnsafeMutableRawPointer(bitPattern: -2)
        guard let symbol = dlsym(handle, "SLSCopySpacesForWindows"),
              let conn = dlsym(handle, "SLSMainConnectionID") else { return nil }
        let copy = unsafeBitCast(symbol, to: (@convention(c) (Int32, Int32, CFArray) -> Unmanaged<CFArray>?).self)
        let id = unsafeBitCast(conn, to: (@convention(c) () -> Int32).self)()
        let windows = [NSNumber(value: windowId)] as CFArray
        // Mask 0x7 covers user, fullscreen, and system spaces.
        guard let spaces = copy(id, 0x7, windows)?.takeRetainedValue() as? [NSNumber] else { return nil }
        return spaces.map(\.uint64Value)
    }

    static func isOtherSpace(
        window: WindowInfo,
        frontIsFullScreen: Bool,
        displays: [RectDTO],
        windowSpaces: [UInt64]? = nil,
        activeSpaces: [UInt64]? = nil
    ) -> Bool {
        let b = window.bounds
        guard !window.isOnScreen, !window.isHidden, !window.isMinimized,
              b.x.isFinite, b.y.isFinite, b.w.isFinite, b.h.isFinite, b.w >= 60, b.h >= 40 else { return false }
        if let windowSpaces, let activeSpaces, !activeSpaces.isEmpty {
            guard !windowSpaces.isEmpty else { return false }
            return Set(windowSpaces).isDisjoint(with: activeSpaces)
        }
        guard frontIsFullScreen else { return false }
        return displays.contains { d in
            b.x < d.x + d.w && b.x + b.w > d.x && b.y < d.y + d.h && b.y + b.h > d.y
        }
    }

    static func frontHasFullScreenWindow(rawList: [[String: Any]], frontPid: Int32, displays: [RectDTO]) -> Bool {
        var frontHasOnScreenNormalWindow = false
        var nonDockFullScreenVisible = false
        for entry in rawList {
            guard entry[kCGWindowLayer as String] as? Int == 0,
                  entry[kCGWindowIsOnscreen as String] as? Bool == true,
                  let ownerPid = entry[kCGWindowOwnerPID as String] as? Int32,
                  let b = entry[kCGWindowBounds as String] as? [String: Any],
                  let x = b["X"] as? Double, let y = b["Y"] as? Double,
                  let w = b["Width"] as? Double, let h = b["Height"] as? Double else { continue }
            let rect = RectDTO(x: x, y: y, w: w, h: h)
            let full = isFullScreen(bounds: rect, displays: displays)
            if ownerPid == frontPid {
                frontHasOnScreenNormalWindow = true
                if full { return true }
            } else if full {
                let owner = entry[kCGWindowOwnerName as String] as? String ?? ""
                let bundle = NSRunningApplication(processIdentifier: ownerPid)?.bundleIdentifier ?? ""
                if bundle != "com.apple.dock" && owner != "Dock" && owner != "程序坞" {
                    nonDockFullScreenVisible = true
                }
            }
        }
        // During transient focus loss (e.g. unhiding an offscreen app), the visible full-screen Space window still fills the display.
        return !frontHasOnScreenNormalWindow && nonDockFullScreenVisible
    }

    /// Input is the normal layer-0 list, including hidden/minimized/offscreen windows.
    static func windowlessPids(runningPids: [Int32], normalWindows: [WindowInfo]) -> Set<Int32> {
        Set(runningPids).subtracting(normalWindows.map(\.pid))
    }

    /// Returns true for tiny utility windows, macOS cursor indicator helpers, and untitled offscreen
    /// chrome/title-bar strips (e.g. Chromium/Electron 41–44px companion strips) that cause noise or misclicks.
    public static func shouldExcludeWindow(
        owner: String,
        bundleId: String,
        title: String,
        bounds: RectDTO,
        isOnScreen: Bool
    ) -> Bool {
        if bounds.w < 60 || bounds.h < 40 {
            return true
        }
        if owner == "CursorUIViewService" || bundleId == "com.apple.CursorUIViewService" {
            return true
        }
        if title.isEmpty && bounds.h <= 60 && (bounds.y + bounds.h) <= 0 {
            return true
        }
        if !isOnScreen && title.isEmpty && bounds.h <= 48 && bounds.w >= 300 {
            return true
        }
        return false
    }

    /// Lists normal desktop application windows (layer == 0) in CoreGraphics front-to-back order.
    public static func listWindows(
        appFilter: String? = nil,
        titleFilter: String? = nil,
        pidFilter: Int32? = nil,
        includeOffScreen: Bool = true,
        includeHelperStrips: Bool = false,
        windowIdFilter: UInt32? = nil
    ) -> [WindowInfo] {
        let options: CGWindowListOption = includeOffScreen
            ? [.optionAll, .excludeDesktopElements]
            : [.optionOnScreenOnly, .excludeDesktopElements]
        guard let rawList = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] else {
            return []
        }

        let frontPid = EventInjector.currentFrontmostApplication()?.processIdentifier ?? -1
        let displays = activeDisplayBounds()
        let activeSpaces = activeSpaceIDs()
        let frontIsFullScreen = frontHasFullScreenWindow(rawList: rawList, frontPid: frontPid, displays: displays)
        var appBundleCache: [Int32: (name: String, bundleId: String)] = [:]

        func resolveAppMeta(_ pid: Int32, fallbackName: String) -> (name: String, bundleId: String) {
            if let cached = appBundleCache[pid] {
                return cached
            }
            let running = NSRunningApplication(processIdentifier: pid)
            let name = running?.localizedName ?? fallbackName
            let bundle = running?.bundleIdentifier ?? ""
            let meta = (name, bundle)
            appBundleCache[pid] = meta
            return meta
        }

        let appNeedle = appFilter?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let titleNeedle = titleFilter?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()

        var results: [WindowInfo] = []
        for entry in rawList {
            let layer = entry[kCGWindowLayer as String] as? Int ?? 0
            if layer != 0 { continue }
            if !includeOffScreen, (entry[kCGWindowAlpha as String] as? Double ?? 1) <= 0.01 { continue }

            guard let wid = entry[kCGWindowNumber as String] as? UInt32,
                  let pid = entry[kCGWindowOwnerPID as String] as? Int32,
                  let boundsDict = entry[kCGWindowBounds as String] as? [String: Any],
                  let x = boundsDict["X"] as? Double,
                  let y = boundsDict["Y"] as? Double,
                  let w = boundsDict["Width"] as? Double,
                  let h = boundsDict["Height"] as? Double
            else { continue }

            if let windowIdFilter, windowIdFilter != wid { continue }
            let owner = entry[kCGWindowOwnerName as String] as? String ?? ""
            let title = entry[kCGWindowName as String] as? String ?? ""
            let onScreen = (entry[kCGWindowIsOnscreen as String] as? Bool) ?? false
            let meta = resolveAppMeta(pid, fallbackName: owner)
            let bounds = RectDTO(x: x, y: y, w: w, h: h)

            if includeHelperStrips {
                if w < 60 || h < 40 { continue }
            } else if shouldExcludeWindow(
                owner: owner,
                bundleId: meta.bundleId,
                title: title,
                bounds: bounds,
                isOnScreen: onScreen
            ) {
                continue
            }

            if let pidFilter, pid != pidFilter { continue }
            if let appNeedle, !appNeedle.isEmpty {
                let matchOwner = owner.lowercased().contains(appNeedle)
                let matchLocalized = meta.name.lowercased().contains(appNeedle)
                let matchBundle = meta.bundleId.lowercased().contains(appNeedle)
                if !matchOwner && !matchLocalized && !matchBundle {
                    continue
                }
            }
            if let titleNeedle, !titleNeedle.isEmpty {
                if !title.lowercased().contains(titleNeedle) {
                    continue
                }
            }

            var info = WindowInfo(
                windowId: wid,
                pid: pid,
                appName: meta.name.isEmpty ? owner : meta.name,
                bundleId: meta.bundleId,
                title: title,
                bounds: bounds,
                isOnScreen: onScreen,
                isFrontmost: pid == frontPid,
                isHidden: NSRunningApplication(processIdentifier: pid)?.isHidden ?? false
            )
            if !onScreen && !info.isHidden {
                let application = AXUIElementCreateApplication(pid)
                AXUIElementSetMessagingTimeout(application, 0.25)
                // Unbundled/accessory apps may not publish hidden state to LaunchServices.
                var hidden: CFTypeRef?
                if AXUIElementCopyAttributeValue(application, kAXHiddenAttribute as CFString, &hidden) == .success {
                    info.isHidden = (hidden as? Bool) ?? false
                }
                if !info.isHidden, let ax = Accessibility.findAXWindow(appEl: application, target: info) {
                    var value: CFTypeRef?
                    if AXUIElementCopyAttributeValue(ax, kAXMinimizedAttribute as CFString, &value) == .success {
                        info.isMinimized = (value as? Bool) ?? false
                    }
                }
            }
            let windowSpaces = (!onScreen && !info.isHidden && !info.isMinimized && activeSpaces != nil)
                ? windowSpaceIDs(for: wid)
                : nil
            info.isOtherSpace = isOtherSpace(
                window: info,
                frontIsFullScreen: frontIsFullScreen,
                displays: displays,
                windowSpaces: windowSpaces,
                activeSpaces: activeSpaces
            )
            results.append(info)
        }

        return results
    }

    /// Resolves a single target window by explicit windowId, pid, app name, and/or title.
    public static func resolveWindow(_ selector: WindowSelector) throws -> WindowInfo {
        if selector.isEmpty {
            throw MacCtlError(
                "missing_target",
                "必须指定目标窗口（--window <id>、--app <name> 或 --pid <pid>），禁止无目标盲操作。"
            )
        }

        if let wid = selector.windowId {
            let all = listWindows(includeOffScreen: true, includeHelperStrips: true, windowIdFilter: wid)
            if let found = all.first(where: { $0.windowId == wid }) {
                return found
            }
            throw MacCtlError("window_not_found", "未找到 windowId=\(wid) 的窗口（可能已关闭）。")
        }

        let candidates = listWindows(
            appFilter: selector.app,
            titleFilter: selector.title,
            pidFilter: selector.pid,
            includeOffScreen: true
        )
        guard !candidates.isEmpty else {
            let desc = [
                selector.app.map { "app=\($0)" },
                selector.title.map { "title=\($0)" },
                selector.pid.map { "pid=\($0)" },
            ].compactMap { $0 }.joined(separator: ", ")
            throw MacCtlError("window_not_found", "未找到匹配的窗口（\(desc)）。请先用 `mac-ctl windows` 查看可用窗口。")
        }

        // Prefer on-screen windows, then largest area.
        let sorted = candidates.sorted { a, b in
            if a.isOnScreen != b.isOnScreen { return a.isOnScreen }
            return (a.bounds.w * a.bounds.h) > (b.bounds.w * b.bounds.h)
        }
        return sorted[0]
    }
}
