import Foundation
import CoreFoundation

/// Minimal zero-dependency stdio JSON-RPC 2.0 MCP Server exposing all `mac-ctl` capabilities.
/// Supports Antigravity and any MCP-compatible coding agent directly via `mac-ctl mcp`.
public enum McpServer {
    public static let instructions = """
    PID mouse dispatch may reorder AppKit windows; some views reject first mouse. Verify the observed result.
    Read-only snapshot/screenshot work directly on hidden/minimized/offscreen/other-Space windows without show or Space switching. After show_failed/window_other_space with snapshot nodes, never repeat show; read the tree. Try Chinese and English --query identifiers (香港, hongkong, account from URL/Header).
    [other-space] auto/background can verify fill @eN, single left click @eN on table rows or readable state controls, and scroll when the native AXScrollArea has an axis-matching AXScrollBar.
    GPUI virtual-list scroll, stateless buttons, coordinate clicks, right/double clicks, key and type return window_other_space. Read back uncertain AX results before retrying. To switch, run show --window <WID> --no-restore-focus once, keep previousPid, finish the segment, then run restore-focus --pid <previousPid>. The daemon returns outstanding focus at run end, including partial/timeout/cancellation/error; direct CLI/MCP callers restore it themselves.
    Explicit --mode activate can cross Spaces, wait for stable geometry and active focus, then restore focus by default. Hidden/minimized/same-Space offscreen/tray input still requires show first. Unhide/unminimize may reveal other-Space state.
    MCP: use mac_show restoreFocus=false, then mac_restore_focus pid=<previousPid>.
    Use the latest snapshot/screenshot to locate the intended scrollable pane, not just the window. Coordinates are logical points from the window's top-left, not normalized fractions or Retina pixels. Use mac_scroll with direction=up/down/left/right and positive amount (default 120). Direction means which content to reveal; the controller maps signs and emits a complete continuous began/changed/ended gesture. Do not calculate signs or compensate for Natural scrolling or Mos in the caller. If unchanged, check pane hit-testing, scroll boundaries and direction before retrying; use mode=activate only after background delivery is demonstrably ineffective. Wait for scrolling/UI updates to settle, then verify visible rows or scrollbar position. An ok result confirms event dispatch, not that the intended pane moved. After clicking a row, verify the selected row and detail title before reading its values. Never change the user's scrolling preferences or quit their utilities as an automation workaround.
    """

    public static func runStdioLoop() async {
        while let line = readLine(strippingNewline: true) {
            let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty { continue }
            if let response = await handleLine(trimmed) {
                if let data = try? JSONSerialization.data(withJSONObject: response, options: [.sortedKeys]),
                   let str = String(data: data, encoding: .utf8)
                {
                    FileHandle.standardOutput.write((str + "\n").data(using: .utf8)!)
                }
            }
        }
    }

    public static func handleLine(_ line: String) async -> [String: Any]? {
        guard let data = line.data(using: .utf8),
              let req = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        else {
            return errorResponse(id: NSNull(), code: -32700, message: "Parse error")
        }

        let id = req["id"]
        let method = req["method"] as? String ?? ""
        let params = req["params"] as? [String: Any] ?? [:]

        // Notifications have no id and expect no response.
        if id == nil {
            return nil
        }
        let respId = id!

        switch method {
        case "initialize":
            return okResponse(id: respId, result: [
                "protocolVersion": "2024-11-05",
                "instructions": instructions,
                "capabilities": [
                    "tools": [:]
                ],
                "serverInfo": [
                    "name": "mac-ctl",
                    "version": "1.0.0",
                ],
            ])
        case "ping":
            return okResponse(id: respId, result: [:])
        case "tools/list":
            return okResponse(id: respId, result: ["tools": toolSchemas()])
        case "tools/call":
            let name = params["name"] as? String ?? ""
            let args = params["arguments"] as? [String: Any] ?? [:]
            return await dispatchTool(id: respId, name: name, args: args)
        default:
            return errorResponse(id: respId, code: -32601, message: "Method not found: \(method)")
        }
    }

    public static func toolSchemas() -> [[String: Any]] {
        let targetProps: [String: Any] = [
            "windowId": ["type": "integer", "description": "Target macOS CGWindowID (preferred when known)."],
            "app": ["type": "string", "description": "Target application name or bundle ID substring."],
            "title": ["type": "string", "description": "Optional window title substring filter."],
            "pid": ["type": "integer", "description": "Optional owning process PID."],
            "allowSensitive": ["type": "boolean", "description": "Allow operating blocked system/password apps (default false)."],
        ]

        func merge(_ extra: [String: Any]) -> [String: Any] {
            var merged = targetProps
            for (k, v) in extra { merged[k] = v }
            return merged
        }

        return [
            [
                "name": "mac_doctor",
                "description": "Check macOS Screen Recording and Accessibility permissions required for computer use.",
                "inputSchema": ["type": "object", "properties": [:]],
            ],
            [
                "name": "mac_list_windows",
                "description": "List desktop windows and running tray/windowless UI apps, including hidden/minimized state.",
                "inputSchema": [
                    "type": "object",
                    "properties": [
                        "app": ["type": "string", "description": "Optional app name or bundle ID substring filter."],
                        "title": ["type": "string", "description": "Optional window title substring filter."],
                        "pid": ["type": "integer", "description": "Optional process PID filter."],
                        "onScreenOnly": ["type": "boolean", "description": "Only return on-screen windows (default false)."],
                    ],
                ],
            ],
            [
                "name": "mac_restore_focus",
                "description": "Return focus to the original user application after a cross-Space interaction segment.",
                "inputSchema": ["type": "object", "properties": ["pid": ["type": "integer", "minimum": 1]], "required": ["pid"]],
            ],
            [
                "name": "mac_show",
                "description": "Reveal a minimized, hidden, offscreen or tray app window. Restores user focus by default.",
                "inputSchema": ["type": "object", "properties": merge(["restoreFocus": ["type": "boolean"]])],
            ],
            [
                "name": "mac_snapshot",
                "description": "Capture a pruned macOS Accessibility tree for a target window without activating it, assigning @e1/@e2 refs in a token-efficient compact format.",
                "inputSchema": [
                    "type": "object",
                    "properties": merge([
                        "maxNodes": ["type": "integer", "description": "Max interactive/text nodes to return (default 250)."],
                        "maxDepth": ["type": "integer", "description": "Max AX tree traversal depth (default 16)."],
                        "interactiveOnly": ["type": "boolean", "description": "Omit static text nodes and return interactive controls only (default false)."],
                        "withBounds": ["type": "boolean", "description": "Include compact [x,y wxh] logical bounds per node (default false)."],
                        "query": ["type": "string", "description": "Optional case-insensitive substring filter on role, title, description, or value."],
                        "diff": ["type": "boolean", "description": "Return only changes relative to the previous cached snapshot for this window (default false)."],
                    ]),
                ],
            ],
            [
                "name": "mac_screenshot",
                "description": "Capture a target window completely in the background via ScreenCaptureKit, optionally with @eN SoM annotations or 100px coordinate grid. Returns inline PNG image + metadata.",
                "inputSchema": [
                    "type": "object",
                    "properties": merge([
                        "annotate": ["type": "boolean", "description": "Overlay @eN bounding boxes from Accessibility tree."],
                        "grid": ["type": "boolean", "description": "Overlay 100px logical coordinate grid (useful for GPU/self-drawn apps)."],
                        "outPath": ["type": "string", "description": "Optional file path to save PNG."],
                    ]),
                ],
            ],
            [
                "name": "mac_click",
                "description": "Click an @eN Accessibility element (true background AXPress by default) or relative window coordinates (rx, ry; tries background AX hit-test press then CGEvent.postToPid by default without activating; only activates when mode='activate').",
                "inputSchema": [
                    "type": "object",
                    "properties": merge([
                        "ref": ["type": "string", "description": "Element reference like @e3 from mac_snapshot."],
                        "rx": ["type": "number", "description": "Relative X coordinate inside window (logical points)."],
                        "ry": ["type": "number", "description": "Relative Y coordinate inside window (logical points)."],
                        "mode": ["type": "string", "enum": ["auto", "background", "activate"], "description": "auto tries AX first without activation. background uses verified AX row selection or window-targeted mouse events; use it after AXPress accepts but does not act. activate is the foreground fallback. Verify the selected item/detail after clicking."],
                        "restoreFocus": ["type": "boolean", "description": "Restore previous frontmost app after explicit activate mode (default true)."],
                        "doubleClick": ["type": "boolean", "description": "Double-click instead of single click."],
                        "rightButton": ["type": "boolean", "description": "Right-click instead of left-click."],
                    ]),
                ],
            ],
            [
                "name": "mac_fill",
                "description": "Fill text into an @eN input field via true background AXSetValue (falls back to click+type if needed).",
                "inputSchema": [
                    "type": "object",
                    "required": ["ref", "text"],
                    "properties": merge([
                        "ref": ["type": "string", "description": "Input element reference like @e5."],
                        "text": ["type": "string", "description": "Text to set in the input field."],
                        "mode": ["type": "string", "enum": ["auto", "background", "activate"]],
                        "restoreFocus": ["type": "boolean"],
                    ]),
                ],
            ],
            [
                "name": "mac_key",
                "description": "Send a keyboard shortcut (e.g. cmd+b, esc, enter) directly to the target process via CGEvent.postToPid without activating it.",
                "inputSchema": [
                    "type": "object",
                    "required": ["combo"],
                    "properties": merge([
                        "combo": ["type": "string", "description": "Key combo like cmd+b, cmd+shift+i, esc, enter."],
                        "mode": ["type": "string", "enum": ["auto", "background", "activate"]],
                        "restoreFocus": ["type": "boolean"],
                    ]),
                ],
            ],
            [
                "name": "mac_type",
                "description": "Type Unicode text directly into the target process via CGEvent.postToPid.",
                "inputSchema": [
                    "type": "object",
                    "required": ["text"],
                    "properties": merge([
                        "text": ["type": "string", "description": "Text to type."],
                        "mode": ["type": "string", "enum": ["auto", "background", "activate"]],
                        "restoreFocus": ["type": "boolean"],
                    ]),
                ],
            ],
            [
                "name": "mac_scroll",
                "description": "Scroll inside the intended pane using direction (up/down/left/right) and positive amount (default 120 pixels). The controller maps direction and sends a complete continuous gesture. Verify pane movement; ok only confirms dispatch.",
                "inputSchema": [
                    "type": "object",
                    "required": ["rx", "ry", "direction"],
                    "additionalProperties": false,
                    "properties": merge([
                        "rx": ["type": "number", "description": "X in logical points from window left; choose a point inside the target scrollable pane, not a normalized fraction or screenshot physical pixel."],
                        "ry": ["type": "number", "description": "Y in logical points from window top; choose a point inside the target scrollable pane."],
                        "direction": ["type": "string", "enum": ["up", "down", "left", "right"], "description": "Which content to reveal: down reveals lower content, right reveals content to the right."],
                        "amount": ["type": "integer", "minimum": 1, "maximum": 2147483647, "default": 120, "description": "Positive pixel delta for direction. Requires direction; actual movement depends on app handling and boundaries."],
                        "mode": ["type": "string", "enum": ["auto", "background", "activate"], "description": "Default auto posts to the process without activation. Use activate only after checking pane, boundaries and direction and verifying background delivery failed."],
                        "restoreFocus": ["type": "boolean", "description": "Restore the previous frontmost app after explicit activate mode (default true)."],
                    ]),
                ],
            ],
        ]
    }

    private static func dispatchTool(id: Any, name: String, args: [String: Any]) async -> [String: Any] {
        do {
            let selector = WindowSelector(
                windowId: (args["windowId"] as? NSNumber)?.uint32Value,
                app: args["app"] as? String,
                title: args["title"] as? String,
                pid: (args["pid"] as? NSNumber)?.int32Value
            )
            let allowSensitive = (args["allowSensitive"] as? Bool) ?? false
            let mode = RequestedMode(rawValue: (args["mode"] as? String) ?? "auto") ?? .auto
            let restoreFocus = (args["restoreFocus"] as? Bool) ?? true
            let opts = ActionOptions(mode: mode, restoreFocus: restoreFocus, allowSensitive: allowSensitive)

            switch name {
            case "mac_doctor":
                let res = Engine.doctor()
                return toolTextResult(id: id, text: OutputFormatter.formatDoctor(res))

            case "mac_list_windows":
                let onScreenOnly = (args["onScreenOnly"] as? Bool) ?? false
                let res = Engine.listWindows(
                    app: selector.app,
                    title: selector.title,
                    pid: selector.pid,
                    includeOffScreen: !onScreenOnly
                )
                return toolTextResult(id: id, text: OutputFormatter.formatWindows(res, windowlessApps: onScreenOnly || selector.title != nil ? [] : WindowManager.windowlessApps(app: selector.app, pid: selector.pid)))

            case "mac_restore_focus":
                guard let number = args["pid"] as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID(),
                      let pid = Int32(number.stringValue), pid > 0 else {
                    throw MacCtlError("invalid_argument", "mac_restore_focus 需要正整数 pid。")
                }
                return toolTextResult(id: id, text: try await Engine.restoreFocus(pid: pid))

            case "mac_show":
                let res = try await Engine.show(selector: selector, restoreFocus: restoreFocus, allowSensitive: allowSensitive)
                return toolTextResult(id: id, text: OutputFormatter.formatAction(res))

            case "mac_snapshot":
                let maxNodes = (args["maxNodes"] as? NSNumber)?.intValue ?? 250
                let maxDepth = (args["maxDepth"] as? NSNumber)?.intValue ?? 16
                let interactiveOnly = (args["interactiveOnly"] as? Bool) ?? false
                let withBounds = (args["withBounds"] as? Bool) ?? false
                let query = args["query"] as? String
                let diff = (args["diff"] as? Bool) ?? false
                let (res, prev) = try Engine.snapshotWithPrevious(
                    selector: selector,
                    maxNodes: maxNodes,
                    maxDepth: maxDepth,
                    includeStaticText: !interactiveOnly,
                    allowSensitive: allowSensitive
                )
                let fmtOpts = SnapshotFormatOptions(
                    withBounds: withBounds,
                    query: query,
                    previous: diff ? prev : nil
                )
                return toolTextResult(id: id, text: OutputFormatter.formatSnapshot(res, options: fmtOpts))

            case "mac_screenshot":
                let annotate = (args["annotate"] as? Bool) ?? false
                let grid = (args["grid"] as? Bool) ?? false
                let out = (args["outPath"] as? String)
                    ?? FileManager.default.temporaryDirectory
                        .appendingPathComponent("mac-ctl-mcp-\(UUID().uuidString).png").path
                let res = try await Engine.screenshot(
                    selector: selector,
                    outPath: out,
                    retina: false,
                    annotate: annotate,
                    grid: grid,
                    allowSensitive: allowSensitive
                )
                var content: [[String: Any]] = [
                    ["type": "text", "text": OutputFormatter.formatScreenshot(res)]
                ]
                if let imgData = try? Data(contentsOf: URL(fileURLWithPath: res.path)) {
                    content.append([
                        "type": "image",
                        "mimeType": "image/png",
                        "data": imgData.base64EncodedString(),
                    ])
                }
                return okResponse(id: id, result: ["content": content, "isError": false])

            case "mac_click":
                let res = try await Engine.click(
                    selector: selector,
                    ref: args["ref"] as? String,
                    rx: (args["rx"] as? NSNumber)?.doubleValue,
                    ry: (args["ry"] as? NSNumber)?.doubleValue,
                    rightButton: (args["rightButton"] as? Bool) ?? false,
                    doubleClick: (args["doubleClick"] as? Bool) ?? false,
                    options: opts
                )
                return toolTextResult(id: id, text: OutputFormatter.formatAction(res))

            case "mac_fill":
                guard let ref = args["ref"] as? String, let text = args["text"] as? String else {
                    throw MacCtlError("invalid_argument", "mac_fill 需要 ref 和 text 参数。")
                }
                let res = try await Engine.fill(selector: selector, ref: ref, text: text, options: opts)
                return toolTextResult(id: id, text: OutputFormatter.formatAction(res))

            case "mac_key":
                guard let combo = args["combo"] as? String else {
                    throw MacCtlError("invalid_argument", "mac_key 需要 combo 参数。")
                }
                let res = try await Engine.key(selector: selector, combo: combo, options: opts)
                return toolTextResult(id: id, text: OutputFormatter.formatAction(res))

            case "mac_type":
                guard let text = args["text"] as? String else {
                    throw MacCtlError("invalid_argument", "mac_type 需要 text 参数。")
                }
                let res = try await Engine.typeText(selector: selector, text: text, options: opts)
                return toolTextResult(id: id, text: OutputFormatter.formatAction(res))

            case "mac_scroll":
                guard let rx = (args["rx"] as? NSNumber)?.doubleValue,
                      let ry = (args["ry"] as? NSNumber)?.doubleValue else {
                    throw MacCtlError("invalid_argument", "mac_scroll 需要 rx, ry 参数。")
                }
                if args["direction"] != nil && !(args["direction"] is String) {
                    throw MacCtlError("invalid_argument", "direction 必须是字符串。")
                }
                guard args["dx"] == nil && args["dy"] == nil else {
                    throw MacCtlError("invalid_argument", "dx/dy 已移除，请使用 direction 和 amount。")
                }
                var amount: String?
                if let value = args["amount"] {
                    guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else {
                        throw MacCtlError("invalid_argument", "amount 必须是正整数。")
                    }
                    amount = number.stringValue
                }
                let input = try ScrollInput.parse(direction: args["direction"] as? String, amount: amount)
                let res = try await Engine.scroll(selector: selector, rx: rx, ry: ry, input: input, options: opts)
                return toolTextResult(id: id, text: OutputFormatter.formatAction(res))

            default:
                return errorResponse(id: id, code: -32602, message: "Unknown tool: \(name)")
            }
        } catch let err as MacCtlError {
            return okResponse(id: id, result: [
                "content": [["type": "text", "text": OutputFormatter.formatError(ErrorResponse(code: err.code, error: err.message))]],
                "isError": true,
            ])
        } catch {
            return okResponse(id: id, result: [
                "content": [["type": "text", "text": OutputFormatter.formatError(ErrorResponse(code: "internal_error", error: error.localizedDescription))]],
                "isError": true,
            ])
        }
    }

    private static func okResponse(id: Any, result: [String: Any]) -> [String: Any] {
        ["jsonrpc": "2.0", "id": id, "result": result]
    }

    private static func errorResponse(id: Any, code: Int, message: String) -> [String: Any] {
        ["jsonrpc": "2.0", "id": id, "error": ["code": code, "message": message]]
    }

    private static func toolTextResult(id: Any, text: String) -> [String: Any] {
        okResponse(id: id, result: [
            "content": [["type": "text", "text": text]],
            "isError": false,
        ])
    }
}
