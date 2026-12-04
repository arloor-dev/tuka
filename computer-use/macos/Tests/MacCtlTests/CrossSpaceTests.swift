import Foundation
import CoreGraphics
import Testing
@testable import MacCtlCore

@Test func otherSpaceRequiresFullScreenAndNormalInvisibleWindow() {
    let displays = [RectDTO(x: 0, y: 0, w: 1920, h: 1080), RectDTO(x: -1440, y: 0, w: 1440, h: 900)]
    let normal = WindowInfo(windowId: 7, pid: 8, appName: "Example", bundleId: "test", title: "Test",
        bounds: RectDTO(x: 96, y: 60, w: 1728, h: 929), isOnScreen: false, isFrontmost: false)
    #expect(WindowManager.isOtherSpace(window: normal, frontIsFullScreen: true, displays: displays))
    #expect(!WindowManager.isOtherSpace(window: normal, frontIsFullScreen: false, displays: displays))
    #expect(!WindowManager.isOtherSpace(window: normal, frontIsFullScreen: true, displays: []))
    var occluded = normal
    occluded.isOnScreen = true
    #expect(!WindowManager.isOtherSpace(window: occluded, frontIsFullScreen: true, displays: displays))
    var hidden = normal
    hidden.isHidden = true
    #expect(!WindowManager.isOtherSpace(window: hidden, frontIsFullScreen: true, displays: displays))
    var minimized = normal
    minimized.isMinimized = true
    #expect(!WindowManager.isOtherSpace(window: minimized, frontIsFullScreen: true, displays: displays))
    for bounds in [RectDTO(x: -10000, y: -10000, w: 600, h: 400),
                   RectDTO(x: 1920, y: 0, w: 600, h: 400),
                   RectDTO(x: 0, y: 0, w: 20, h: 20),
                   RectDTO(x: .infinity, y: 0, w: 600, h: 400),
                   RectDTO(x: 0, y: 0, w: .nan, h: 400)] {
        var invalid = normal
        invalid.bounds = bounds
        #expect(!WindowManager.isOtherSpace(window: invalid, frontIsFullScreen: true, displays: displays))
    }
    var secondary = normal
    secondary.bounds = RectDTO(x: -1400, y: 30, w: 600, h: 400)
    #expect(WindowManager.isOtherSpace(window: secondary, frontIsFullScreen: true, displays: displays))
    #expect(WindowManager.isFullScreen(bounds: displays[0], displays: displays))
    #expect(WindowManager.isFullScreen(bounds: displays[1], displays: displays))
    // Ordinary maximization leaves the menu bar (and usually Dock) outside the window.
    #expect(!WindowManager.isFullScreen(bounds: RectDTO(x: 0, y: 25, w: 1920, h: 1055), displays: displays))
}

@Test func fullScreenDetectionUsesUnfilteredFrontPidLayerZeroWindows() {
    let displays = [RectDTO(x: 0, y: 0, w: 1920, h: 1080)]
    let front: [String: Any] = [kCGWindowOwnerPID as String: Int32(10), kCGWindowLayer as String: 0,
        kCGWindowIsOnscreen as String: true,
        kCGWindowBounds as String: ["X": 0.0, "Y": 0.0, "Width": 1920.0, "Height": 1080.0]]
    let target: [String: Any] = [kCGWindowOwnerPID as String: Int32(20), kCGWindowLayer as String: 0,
        kCGWindowIsOnscreen as String: false,
        kCGWindowBounds as String: ["X": 96.0, "Y": 60.0, "Width": 1728.0, "Height": 929.0]]
    #expect(WindowManager.frontHasFullScreenWindow(rawList: [target, front], frontPid: 10, displays: displays))
    #expect(!WindowManager.frontHasFullScreenWindow(rawList: [target, front], frontPid: 20, displays: displays))
    for (key, value) in [(kCGWindowLayer as String, 25 as Any), (kCGWindowIsOnscreen as String, false as Any)] {
        var invalid = front
        invalid[key] = value
        #expect(!WindowManager.frontHasFullScreenWindow(rawList: [target, invalid], frontPid: 10, displays: displays))
    }
}

@Test func normalWindowOwnersAreExcludedFromWindowlessRegardlessOfVisibility() {
    let windows: [WindowInfo] = (0..<4).map { (index: Int) -> WindowInfo in
        WindowInfo(windowId: UInt32(index+1), pid: Int32(index+10), appName: "App", bundleId: "test", title: "Window",
            bounds: RectDTO(x: 96, y: 60, w: 800, h: 600), isOnScreen: false, isFrontmost: false,
            isMinimized: index == 1, isHidden: index == 2, isOtherSpace: index == 3)
    }
    let running: [Int32] = [10, 11, 12, 13, 99]
    #expect(WindowManager.windowlessPids(runningPids: running, normalWindows: windows) == Set([99]))
    // Closing all normal windows leaves every still-running process eligible for tray discovery.
    #expect(WindowManager.windowlessPids(runningPids: running, normalWindows: []) == Set(running))
}

@Test func otherSpaceErrorsAndBackwardCompatibleActionMetadata() throws {
    let legacyWindow = #"{"windowId":7,"pid":8,"appName":"Example","bundleId":"test","title":"Test","bounds":{"x":0,"y":0,"w":600,"h":400},"isOnScreen":false,"isFrontmost":false}"#
    var window = try JSONDecoder().decode(WindowInfo.self, from: Data(legacyWindow.utf8))
    #expect(!window.isOtherSpace)
    window.isOtherSpace = true
    do {
        try Engine.requireVisible(window)
        Issue.record("other Space must reject default input")
    } catch let error as MacCtlError {
        #expect(error.code == "window_other_space")
        for hint in ["其他 Space", "snapshot/screenshot", "show --window 7 --no-restore-focus", "restore-focus --pid"] {
            #expect(error.message.contains(hint))
        }
    }
    let listing = OutputFormatter.formatWindows([window])
    #expect(listing.contains("[other-space]"))
    #expect(!listing.contains("[offscreen]"))
    #expect(try JSONDecoder().decode(WindowInfo.self, from: Data(JSONUtil.encode(window).utf8)) == window)
    let legacyAction = "{\"ok\":true,\"action\":\"show\",\"mode\":\"ax\",\"window\":\(legacyWindow),\"detail\":\"visible\",\"restoredFocus\":false}"
    let old = try JSONDecoder().decode(ActionResult.self, from: Data(legacyAction.utf8))
    #expect(old.previousPid == nil)
    var result = ActionResult(ok: true, action: "show", mode: .activated, window: window, detail: "visible", previousPid: 42)
    #expect(OutputFormatter.formatAction(result).contains(" | previousPid=42"))
    #expect(try JSONDecoder().decode(ActionResult.self, from: Data(JSONUtil.encode(result).utf8)) == result)
    result.restoredFocus = true
    #expect(!OutputFormatter.formatAction(result).contains("previousPid="))
}

@Test func focusReturnOnlyOwnsExplicitActivationStillInForeground() {
    // auto/background never acquire focus ownership, even if the target becomes frontmost externally.
    for mode in [RequestedMode.auto, .background] {
        for current: Int32? in [10, 20, 30, nil] {
            #expect(Engine.focusReturnPid(mode: mode, previousPid: 10, targetPid: 20, currentPid: current) == nil)
        }
    }
    #expect(Engine.focusReturnPid(mode: .activate, previousPid: 10, targetPid: 20, currentPid: 20) == 10)
    // After activation, a manual switch to a third app during post-action wait relinquishes ownership.
    #expect(Engine.focusReturnPid(mode: .activate, previousPid: 10, targetPid: 20, currentPid: 30) == nil)
    #expect(Engine.focusReturnPid(mode: .activate, previousPid: 10, targetPid: 20, currentPid: 10) == nil)
    #expect(Engine.focusReturnPid(mode: .activate, previousPid: 10, targetPid: 20, currentPid: nil) == nil)
    #expect(Engine.focusReturnPid(mode: .activate, previousPid: 20, targetPid: 20, currentPid: 20) == nil)
    #expect(Engine.focusReturnPid(mode: .activate, previousPid: nil, targetPid: 20, currentPid: 20) == nil)
}

@Test func mcpRestoreFocusRejectsBooleanPidBeforeActivation() async {
    for pid in ["true", "false", "0", "-1", "1.5", "2147483648", "null", "\"42\""] {
        let response = await McpServer.handleLine("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"mac_restore_focus\",\"arguments\":{\"pid\":\(pid)}}}")
        let result = response?["result"] as? [String: Any]
        let text = ((result?["content"] as? [[String: Any]])?.first?["text"] as? String) ?? ""
        #expect(result?["isError"] as? Bool == true)
        #expect(text.contains("[invalid_argument]"))
    }
}
