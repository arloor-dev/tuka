import Foundation
import Testing
@testable import MacCtlCore

@Test func safetyBlocksSensitiveAppsByDefault() {
    #expect(Safety.isSensitive(bundleId: "com.apple.keychainaccess", appName: "Keychain Access"))
    #expect(Safety.isSensitive(bundleId: "com.apple.systempreferences", appName: "System Settings"))
    #expect(Safety.isSensitive(bundleId: "com.agilebits.onepassword7", appName: "1Password"))
    #expect(Safety.isSensitive(bundleId: "", appName: "系统设置"))
    #expect(!Safety.isSensitive(bundleId: "com.apple.calculator", appName: "Calculator"))
    #expect(!Safety.isSensitive(bundleId: "com.tuka.desktop", appName: "Tuka"))

    let sensitiveWin = WindowInfo(
        windowId: 1,
        pid: 99,
        appName: "System Settings",
        bundleId: "com.apple.systempreferences",
        title: "Privacy",
        bounds: RectDTO(x: 0, y: 0, w: 800, h: 600),
        isOnScreen: true,
        isFrontmost: false
    )
    #expect(throws: MacCtlError.self) {
        try Safety.checkAllowed(sensitiveWin, allowSensitive: false)
    }
    #expect(throws: Never.self) {
        try Safety.checkAllowed(sensitiveWin, allowSensitive: true)
    }
}

@Test func keystrokeParsingHandlesCombosAndErrors() throws {
    let cmdB = try EventInjector.parseKeystroke("cmd+b")
    #expect(cmdB.keyCode == 11)
    #expect(cmdB.flags.contains(.maskCommand))

    let combo = try EventInjector.parseKeystroke("Command+Shift+I")
    #expect(combo.keyCode == 34)
    #expect(combo.flags.contains(.maskCommand))
    #expect(combo.flags.contains(.maskShift))

    let esc = try EventInjector.parseKeystroke("esc")
    #expect(esc.keyCode == 53)
    #expect(esc.flags.isEmpty)

    let enter = try EventInjector.parseKeystroke("enter")
    #expect(enter.keyCode == 36)

    #expect(throws: MacCtlError.self) { try EventInjector.parseKeystroke("") }
    #expect(throws: MacCtlError.self) { try EventInjector.parseKeystroke("cmd+") }
    #expect(throws: MacCtlError.self) { try EventInjector.parseKeystroke("cmd+nonexistent_key") }
}

@Test func snapshotSessionCacheRoundTripsCleanly() {
    let win = WindowInfo(
        windowId: 987654,
        pid: 1234,
        appName: "Calculator",
        bundleId: "com.apple.calculator",
        title: "Calculator",
        bounds: RectDTO(x: 100, y: 100, w: 300, h: 420),
        isOnScreen: true,
        isFrontmost: false
    )
    let node = AxNode(
        ref: "@e1",
        role: "AXButton",
        title: "7",
        enabled: true,
        focused: false,
        actions: ["AXPress"],
        frame: RectDTO(x: 12, y: 180, w: 50, h: 50),
        axPath: [0, 2, 1]
    )
    let snap = SnapshotResult(window: win, nodeCount: 1, truncated: false, nodes: [node])
    Accessibility.saveSnapshot(snap)

    let loaded = Accessibility.loadSnapshot(windowId: 987654)
    #expect(loaded == snap)
    try? FileManager.default.removeItem(at: Accessibility.sessionFileURL(windowId: 987654))
}

@Test func mcpProtocolHandshakeAndTools() async {
    let notifResp = await McpServer.handleLine(#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
    #expect(notifResp == nil)

    let badResp = await McpServer.handleLine("not-json")
    #expect((badResp?["error"] as? [String: Any])?["code"] as? Int == -32700)

    let initResp = await McpServer.handleLine(#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
    let initResult = initResp?["result"] as? [String: Any]
    #expect(initResult?["protocolVersion"] as? String == "2024-11-05")

    let listResp = await McpServer.handleLine(#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
    let tools = (listResp?["result"] as? [String: Any])?["tools"] as? [[String: Any]]
    #expect(tools?.count == 9)

    let docResp = await McpServer.handleLine(#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mac_doctor","arguments":{}}}"#)
    let docResult = docResp?["result"] as? [String: Any]
    #expect(docResult?["isError"] as? Bool == false)
}
