import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

public enum Accessibility {
    public static let interactiveRoles: Set<String> = [
        "AXButton",
        "AXTextField",
        "AXTextArea",
        "AXSearchField",
        "AXSecureTextField",
        "AXPopUpButton",
        "AXMenuButton",
        "AXMenuItem",
        "AXCheckBox",
        "AXRadioButton",
        "AXSwitch",
        "AXTab",
        "AXLink",
        "AXSlider",
        "AXDisclosureTriangle",
        "AXIncrementor",
        "AXComboBox",
        "AXCell",
        "AXRow",
        "AXSegmentedControl",
    ]

    public static let textRoles: Set<String> = [
        "AXStaticText",
        "AXHeading",
    ]

    /// Container roles whose children are indented one level in compact tree output.
    public static let semanticContainerRoles: Set<String> = [
        "AXToolbar",
        "AXSheet",
        "AXDialog",
        "AXDrawer",
        "AXPopover",
        "AXMenu",
        "AXTabGroup",
        "AXList",
        "AXTable",
        "AXOutline",
        "AXRow",
        "AXSplitGroup",
    ]

    /// Container-like interactive roles that are skipped when empty and not directly pressable.
    private static let prunableContainerRoles: Set<String> = [
        "AXRow",
        "AXCell",
    ]

    private static var sessionDir: URL {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("mac-ctl", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    public static func sessionFileURL(windowId: UInt32) -> URL {
        sessionDir.appendingPathComponent("session-\(windowId).json")
    }

    public static func saveSnapshot(_ snapshot: SnapshotResult) {
        let url = sessionFileURL(windowId: snapshot.window.windowId)
        let data = JSONUtil.encode(snapshot).data(using: .utf8) ?? Data()
        try? data.write(to: url, options: [.atomic])
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
    }

    public static func loadSnapshot(windowId: UInt32) -> SnapshotResult? {
        let url = sessionFileURL(windowId: windowId)
        guard let data = try? Data(contentsOf: url) else { return nil }
        return try? JSONDecoder().decode(SnapshotResult.self, from: data)
    }

    /// Container roles that should never be pressed as a substitute for a coordinate click.
    private static let nonPressableContainerRoles: Set<String> = [
        "AXWindow",
        "AXApplication",
        "AXScrollArea",
        "AXWebArea",
        "AXSplitGroup",
        "AXToolbar",
        "AXSheet",
        "AXDialog",
    ]

    /// Requests Electron/Chromium applications to expose their Accessibility tree on demand.
    /// Non-Electron apps safely ignore this attribute with `.attributeUnsupported`.
    @discardableResult
    public static func enableManualAccessibility(appEl: AXUIElement) -> Bool {
        AXUIElementSetAttributeValue(appEl, "AXManualAccessibility" as CFString, kCFBooleanTrue) == .success
    }

    /// Captures a pruned Accessibility tree for `window` without activating the app,
    /// assigns stable `@e1`, `@e2`... references, and caches them for subsequent commands.
    public static func snapshot(
        window: WindowInfo,
        maxNodes: Int = 250,
        maxDepth: Int = 16,
        includeStaticText: Bool = true
    ) throws -> SnapshotResult {
        try Permissions.requireUnlockedSession()
        try Permissions.requireAccessibility()
        let appEl = AXUIElementCreateApplication(window.pid)
        let enabledManual = enableManualAccessibility(appEl: appEl)
        var winElOpt = findAXWindow(appEl: appEl, target: window)
        if winElOpt == nil && enabledManual && window.isOnScreen {
            usleep(60_000)
            winElOpt = findAXWindow(appEl: appEl, target: window)
        }
        guard let winEl = winElOpt else {
            let note = window.isOnScreen
                ? "未获取到该窗口的 AXUIElement 节点（可能是自绘 GPU 窗口或窗口尚未暴露辅助功能树），请结合 `screenshot --grid` 使用坐标操作。"
                : "该窗口当前处于离屏状态（可能位于其他桌面空间/全屏空间或已最小化/隐藏），macOS 辅助功能 API 无法直接读取其控件树；建议先切到对应桌面空间，或结合 `screenshot --grid` 查看。"
            let empty = SnapshotResult(
                window: window,
                nodeCount: 0,
                truncated: false,
                nodes: [],
                note: note
            )
            saveSnapshot(empty)
            return empty
        }

        func collectNodes(from root: AXUIElement) -> (nodes: [AxNode], truncated: Bool) {
            var nodes: [AxNode] = []
            var truncated = false
            var visited = 0
            let maxVisited = 4000

            func walk(_ el: AXUIElement, depth: Int, semanticDepth: Int, path: [Int]) {
                if nodes.count >= maxNodes || visited >= maxVisited {
                    truncated = true
                    return
                }
                if depth > maxDepth { return }
                visited += 1

                let role = stringAttr(el, kAXRoleAttribute) ?? ""
                let subrole = stringAttr(el, kAXSubroleAttribute)
                let title = cleanText(stringAttr(el, kAXTitleAttribute))
                let desc = cleanText(stringAttr(el, kAXDescriptionAttribute))
                let help = cleanText(stringAttr(el, kAXHelpAttribute))
                let label = desc ?? help
                let isSecure = role == "AXSecureTextField" || subrole == "AXSecureTextField"
                let rawValue = isSecure ? "<redacted>" : cleanValue(el)
                let enabled = boolAttr(el, kAXEnabledAttribute) ?? true
                let focused = boolAttr(el, kAXFocusedAttribute) ?? false
                let actions = actionNames(el)

                let frameAbs = elementFrame(el)
                let relFrame: RectDTO? = frameAbs.map { abs in
                    RectDTO(
                        x: abs.origin.x - window.bounds.x,
                        y: abs.origin.y - window.bounds.y,
                        w: abs.size.width,
                        h: abs.size.height
                    )
                }

                let hasLabel = (title?.isEmpty == false) || (label?.isEmpty == false) || (rawValue?.isEmpty == false)
                let hasDirectAction = actions.contains("AXPress") || actions.contains("AXConfirm") || actions.contains("AXPick")
                let isPrunableEmptyContainer = prunableContainerRoles.contains(role) && !hasLabel && !hasDirectAction

                let isInteractive = !isPrunableEmptyContainer && (
                    interactiveRoles.contains(role)
                    || actions.contains("AXPress")
                    || actions.contains("AXConfirm")
                )
                let isUsefulText = includeStaticText
                    && textRoles.contains(role)
                    && ((title?.isEmpty == false) || (rawValue?.isEmpty == false))

                var emitted = false
                if depth > 0, (isInteractive || isUsefulText), let rf = relFrame, rf.w >= 2, rf.h >= 2 {
                    // Skip elements completely outside window bounds (virtualized offscreen rows).
                    let insideWindow = (rf.x + rf.w) > -4 && rf.x < (window.bounds.w + 4)
                        && (rf.y + rf.h) > -4 && rf.y < (window.bounds.h + 4)
                    if insideWindow {
                        let ref = "@e\(nodes.count + 1)"
                        nodes.append(AxNode(
                            ref: ref,
                            role: role,
                            subrole: subrole,
                            title: title,
                            description: label,
                            value: rawValue,
                            enabled: enabled,
                            focused: focused,
                            actions: actions.filter { $0 != "AXShowMenu" || isInteractive },
                            frame: rf,
                            axPath: path,
                            depth: min(semanticDepth, 4)
                        ))
                        emitted = true
                    }
                }

                let nextSemanticDepth = (depth > 0 && (emitted || semanticContainerRoles.contains(role)))
                    ? min(semanticDepth + 1, 4)
                    : semanticDepth

                let children = childElements(el)
                for (idx, child) in children.enumerated() {
                    if nodes.count >= maxNodes || visited >= maxVisited {
                        truncated = true
                        break
                    }
                    walk(child, depth: depth + 1, semanticDepth: nextSemanticDepth, path: path + [idx])
                }
            }

            walk(root, depth: 0, semanticDepth: 0, path: [])
            return (nodes, truncated)
        }

        var (nodes, truncated) = collectNodes(from: winEl)
        if nodes.isEmpty && enabledManual {
            usleep(60_000)
            (nodes, truncated) = collectNodes(from: winEl)
        }

        let note: String? = nodes.isEmpty
            ? "该窗口未暴露交互式 AX 控件节点（常见于 Metal/Canvas/GPUI 自绘界面），建议搭配 `screenshot --grid` 使用坐标点击或 `key` 快捷键。"
            : nil

        let result = SnapshotResult(
            window: window,
            nodeCount: nodes.count,
            truncated: truncated,
            nodes: nodes,
            note: note
        )
        saveSnapshot(result)
        return result
    }

    /// Resolves a `@eN` reference from cached snapshot (refreshing once if needed) to both its metadata and live AXUIElement.
    public static func resolveRef(
        _ ref: String,
        window: WindowInfo
    ) throws -> (node: AxNode, element: AXUIElement) {
        try Permissions.requireAccessibility()
        let normalized = ref.hasPrefix("@") ? ref : "@\(ref)"
        var cached = loadSnapshot(windowId: window.windowId)
        if cached == nil {
            cached = try snapshot(window: window)
        }
        guard let snap = cached, let node = snap.nodes.first(where: { $0.ref == normalized }) else {
            throw MacCtlError(
                "ref_not_found",
                "未找到控件引用 \(normalized)。请先对 windowId=\(window.windowId) 执行 `mac-ctl snapshot`。"
            )
        }

        let appEl = AXUIElementCreateApplication(window.pid)
        _ = enableManualAccessibility(appEl: appEl)
        guard let winEl = findAXWindow(appEl: appEl, target: window, requireMatchingFrame: window.isOtherSpace) else {
            throw MacCtlError("ax_window_not_found", "无法定位窗口的 AXUIElement 根节点。")
        }

        // Fast path: follow stored child-index path and verify role matches.
        if let direct = elementAtPath(winEl, path: node.axPath) {
            let liveRole = stringAttr(direct, kAXRoleAttribute) ?? ""
            let liveTitle = cleanText(stringAttr(direct, kAXTitleAttribute))
            if liveRole == node.role && (node.title == nil || liveTitle == node.title)
                && (!window.isOtherSpace || matchesCrossSpaceReference(direct, node: node, window: window)) {
                return (node, direct)
            }
        }

        // Fallback: search live tree for matching (role, title/description, nearest frame).
        if let matched = findMatchingElement(winEl: winEl, targetNode: node, window: window) {
            return (node, matched)
        }

        throw MacCtlError(
            "stale_ref",
            "控件 \(normalized) (\(node.role) \(node.title ?? "")) 在界面中已失效，请重新运行 `snapshot`。"
        )
    }

    /// Performs true background semantic press (`AXPress`, fallback `AXConfirm` / `AXPick`).
    public static func performPress(element: AXUIElement) -> Bool {
        if selectRow(containing: element) { return true }
        let role = stringAttr(element, kAXRoleAttribute) ?? ""
        let stateful = ["AXCheckBox", "AXSwitch", "AXRadioButton", "AXToggleButton"].contains(role)
        let before = cleanValue(element)
        let actions = actionNames(element)
        let action = ["AXPress", "AXConfirm", "AXPick", "AXOpen"].first(where: actions.contains) ?? "AXPress"
        guard AXUIElementPerformAction(element, action as CFString) == .success else { return false }
        // Only observable stateful controls may be retried. A stateless button can
        // launch asynchronous work; retrying it merely because no value changed is unsafe.
        if stateful, let before {
            usleep(40_000)
            return cleanValue(element) != before
        }
        return true
    }

    static func selectRow(containing element: AXUIElement) -> Bool {
        selectTableRow(containing: element) == true
    }

    /// nil means this reference did not address a table or outline row.
    private static func selectTableRow(containing element: AXUIElement) -> Bool? {
        var current: AXUIElement? = element
        for _ in 0..<8 {
            guard let row = current else { break }
            let role = stringAttr(row, kAXRoleAttribute) ?? ""
            if role == "AXRow" {
                var ancestor = parentElement(row)
                for _ in 0..<5 {
                    guard let container = ancestor else { break }
                    if ["AXTable", "AXOutline"].contains(stringAttr(container, kAXRoleAttribute) ?? "") {
                        if boolAttr(row, kAXSelectedAttribute) == true { return true }
                        guard AXUIElementSetAttributeValue(row, kAXSelectedAttribute as CFString, kCFBooleanTrue) == .success else { return false }
                        return boolAttr(row, kAXSelectedAttribute) == true
                    }
                    ancestor = parentElement(container)
                }
                return nil
            }
            if role == "AXWindow" { break }
            current = parentElement(row)
        }
        return nil
    }

    static let crossSpacePressRoles: Set<String> = [
        "AXCheckBox", "AXSwitch", "AXRadioButton", "AXDisclosureTriangle", "AXTab", "AXRow", "AXToggleButton",
    ]

    static func performCrossSpaceClick(element: AXUIElement) async throws -> Bool {
        if let selected = selectTableRow(containing: element) { return selected }
        let role = stringAttr(element, kAXRoleAttribute) ?? ""
        guard crossSpacePressRoles.contains(role),
              boolAttr(element, kAXEnabledAttribute) != false,
              actionNames(element).contains(kAXPressAction) else { return false }
        let observed = [kAXValueAttribute, kAXSelectedAttribute].compactMap { attribute in
            scalarValue(element, attribute).map { (attribute, $0) }
        }
        guard !observed.isEmpty else { return false }
        let result = AXUIElementPerformAction(element, kAXPressAction as CFString)
        guard result == .success || result == .cannotComplete else { return false }
        // AppKit can commit a press before AX returns cannotComplete. Observe only.
        for _ in 0..<3 {
            try await Task.sleep(nanoseconds: 60_000_000)
            if observed.contains(where: { verifiedPress(result, before: $0.1, after: scalarValue(element, $0.0)) }) { return true }
        }
        return false
    }

    static func verifiedPress(_ result: AXError, before: NSNumber?, after: NSNumber?) -> Bool {
        guard result == .success || result == .cannotComplete, let before, let after else { return false }
        return before != after
    }

    static func scrollBar(at point: CGPoint, in window: WindowInfo, direction: ScrollDirection) -> AXUIElement? {
        guard point.x >= 0, point.y >= 0, point.x < window.bounds.w, point.y < window.bounds.h else { return nil }
        let app = AXUIElementCreateApplication(window.pid)
        AXUIElementSetMessagingTimeout(app, 0.25)
        guard let root = findAXWindow(appEl: app, target: window, requireMatchingFrame: true) else { return nil }
        let absolute = CGPoint(x: point.x + window.bounds.x, y: point.y + window.bounds.y)
        // Global hit-testing would hit the foreground Space. Walk only the verified
        // target window and choose the innermost scroll area at the requested point.
        var pending: [(AXUIElement, [Int])] = [(root, [])]
        var visited = Set<AXUIElement>()
        var areas: [(AXUIElement, [Int])] = []
        while let (element, path) = pending.popLast() {
            guard visited.insert(element).inserted else { continue }
            guard visited.count <= 600, path.count <= 16 else { return nil }
            let role = stringAttr(element, kAXRoleAttribute)
            if role == kAXScrollAreaRole {
                guard let frame = elementFrame(element), frame.contains(absolute) else { continue }
                areas.append((element, path))
            }
            if role != kAXScrollBarRole {
                pending.append(contentsOf: childElements(element).enumerated().reversed().map { ($0.element, path + [$0.offset]) })
            }
        }
        guard let (area, path) = areas.max(by: { $0.1.count < $1.1.count }),
              areas.allSatisfy({ path.starts(with: $0.1) }) else { return nil }
        let attribute = direction == .up || direction == .down ? kAXVerticalScrollBarAttribute : kAXHorizontalScrollBarAttribute
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(area, attribute as CFString, &value) == .success,
              let value, CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        let bar = value as! AXUIElement
        guard stringAttr(bar, kAXRoleAttribute) == kAXScrollBarRole,
              boolAttr(bar, kAXEnabledAttribute) != false,
              isSettable(bar, kAXValueAttribute) else { return nil }
        return bar
    }

    static func scrollBarValue(_ bar: AXUIElement) -> Double? {
        guard let number = scalarValue(bar, kAXValueAttribute), CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
        let value = number.doubleValue
        guard (0...1).contains(value),
              (scalarValue(bar, kAXMinValueAttribute)?.doubleValue ?? 0) == 0,
              (scalarValue(bar, kAXMaxValueAttribute)?.doubleValue ?? 1) == 1 else { return nil }
        return value
    }

    /// L1.5 background upgrade for raw coordinate clicks: resolves the AX element at `(rx, ry)` inside
    /// `window` (scoped to `window.pid` and verified against the target `AXWindow`) and performs an
    /// explicit `AXPress`/`AXConfirm`/`AXPick` without activating the app or moving the cursor.
    /// Returns a compact description of the pressed control when handled, or `nil` to fall back to L2.
    public static func performPressAt(window: WindowInfo, rx: Double, ry: Double, rowsOnly: Bool = false) -> String? {
        guard Permissions.hasAccessibility() else { return nil }
        let appEl = AXUIElementCreateApplication(window.pid)
        _ = enableManualAccessibility(appEl: appEl)
        guard let targetWinEl = findAXWindow(appEl: appEl, target: window) else {
            return nil
        }

        let absX = window.bounds.x + rx
        let absY = window.bounds.y + ry
        var hitRef: AXUIElement?
        guard AXUIElementCopyElementAtPosition(appEl, Float(absX), Float(absY), &hitRef) == .success,
              let startEl = hitRef
        else {
            return nil
        }

        // Verify the hit element belongs to the intended window (important for multi-window apps).
        if let hitWin = owningWindow(of: startEl) {
            if !CFEqual(hitWin, targetWinEl) {
                if let f = elementFrame(hitWin) {
                    let delta = abs(f.origin.x - window.bounds.x) + abs(f.origin.y - window.bounds.y)
                        + abs(f.size.width - window.bounds.w) + abs(f.size.height - window.bounds.h)
                    if delta > 8.0 {
                        return nil
                    }
                } else {
                    return nil
                }
            }
        }

        if selectRow(containing: startEl) { return "row selected" }
        if rowsOnly { return nil }
        let pt = CGPoint(x: absX, y: absY)
        let explicitActions = ["AXPress", "AXConfirm", "AXPick"]
        var current: AXUIElement? = startEl
        for _ in 0..<5 {
            guard let el = current else { break }
            let role = stringAttr(el, kAXRoleAttribute) ?? ""
            if nonPressableContainerRoles.contains(role) {
                break
            }

            let actions = actionNames(el)
            let enabled = boolAttr(el, kAXEnabledAttribute) ?? true
            let frameOk: Bool
            if let f = elementFrame(el) {
                let expanded = f.insetBy(dx: -2, dy: -2)
                let coversAlmostWholeWindow = f.width >= window.bounds.w * 0.9 && f.height >= window.bounds.h * 0.9
                frameOk = expanded.contains(pt) && (!coversAlmostWholeWindow || interactiveRoles.contains(role))
            } else {
                frameOk = false
            }

            if enabled && frameOk, explicitActions.contains(where: actions.contains) {
                if performPress(element: el) {
                    let subrole = stringAttr(el, kAXSubroleAttribute)
                    let short = OutputFormatter.shortRole(role: role, subrole: subrole)
                    let label = cleanText(stringAttr(el, kAXTitleAttribute))
                        ?? cleanText(stringAttr(el, kAXDescriptionAttribute))
                    if let label, !label.isEmpty {
                        return "\(short) \"\(label)\""
                    }
                    return short
                }
            }
            current = parentElement(el)
        }
        return nil
    }

    /// Performs true background text fill via `kAXValueAttribute`.
    public static func performFill(element: AXUIElement, text: String, verifyValue: Bool = false) -> Bool {
        if verifyValue {
            guard [kAXTextFieldRole, kAXTextAreaRole].contains(stringAttr(element, kAXRoleAttribute) ?? ""),
                  boolAttr(element, kAXEnabledAttribute) != false,
                  stringAttr(element, kAXValueAttribute) != nil,
                  isSettable(element, kAXValueAttribute) else { return false }
            let result = AXUIElementSetAttributeValue(element, kAXValueAttribute as CFString, text as CFTypeRef)
            guard result == .success || result == .cannotComplete else { return false }
            for _ in 0..<3 {
                if stringAttr(element, kAXValueAttribute) == text { return true }
                usleep(40_000)
            }
            return false
        }
        if isSettable(element, kAXValueAttribute) {
            if AXUIElementSetAttributeValue(element, kAXValueAttribute as CFString, text as CFTypeRef) == .success {
                return true
            }
        }
        // Some AppKit text views accept AXValue even if settable check returns false; try once.
        if AXUIElementSetAttributeValue(element, kAXValueAttribute as CFString, text as CFTypeRef) == .success {
            return true
        }
        return false
    }

    /// Raises the specific AXWindow without necessarily switching spaces.
    public static func raiseWindow(window: WindowInfo) {
        let appEl = AXUIElementCreateApplication(window.pid)
        if let winEl = findAXWindow(appEl: appEl, target: window) {
            _ = AXUIElementPerformAction(winEl, kAXRaiseAction as CFString)
        }
    }

    /// Only known reveal actions are safe. Never guess the first arbitrary menu item.
    static func pressShowStatusItem(pid: Int32) {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(AXUIElementCreateApplication(pid), "AXExtrasMenuBar" as CFString, &value) == .success,
              let value else { return }
        let bar = value as! AXUIElement
        for item in childElements(bar) {
            guard AXUIElementPerformAction(item, kAXPressAction as CFString) == .success else { continue }
            usleep(40_000)
            func reveal(_ node: AXUIElement, depth: Int) -> Bool {
                guard depth < 5 else { return false }
                let title = (stringAttr(node, kAXTitleAttribute) ?? "").lowercased()
                if !["quit", "exit", "退出", "关闭"].contains(where: title.contains),
                   ["show", "open", "显示", "打开"].contains(where: title.contains),
                   boolAttr(node, kAXEnabledAttribute) != false,
                   AXUIElementPerformAction(node, kAXPressAction as CFString) == .success { return true }
                return childElements(node).contains { reveal($0, depth: depth + 1) }
            }
            if reveal(item, depth: 0) { return }
            // Dismiss an unrecognized menu without sending Escape to the user's foreground app.
            for child in childElements(item) { _ = AXUIElementPerformAction(child, "AXCancel" as CFString) }
        }
    }

    // MARK: - Private AX Helpers

    public static func findAXWindow(appEl: AXUIElement, target: WindowInfo, requireMatchingFrame: Bool = false) -> AXUIElement? {
        var value: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(appEl, kAXWindowsAttribute as CFString, &value)
        guard err == .success, let rawList = value as? [AXUIElement], !rawList.isEmpty else {
            // Fallback to focused window.
            var focused: CFTypeRef?
            if AXUIElementCopyAttributeValue(appEl, kAXFocusedWindowAttribute as CFString, &focused) == .success,
               let f = focused
            {
                let element = f as! AXUIElement
                guard stringAttr(element, kAXRoleAttribute) == "AXWindow",
                      !requireMatchingFrame || matchesWindowFrame(element, target: target) else { return nil }
                return element
            }
            return nil
        }
        // Some AX providers return application-root aliases in AXWindows. They
        // are not windows; traversing them can cycle through the whole app.
        let list = rawList.filter {
            stringAttr($0, kAXRoleAttribute) == "AXWindow"
                && (!requireMatchingFrame || matchesWindowFrame($0, target: target))
        }
        guard !list.isEmpty else { return nil }
        if requireMatchingFrame, list.count > 1 {
            let named = list.filter { stringAttr($0, kAXTitleAttribute) == target.title }
            return !target.title.isEmpty && named.count == 1 ? named.first : nil
        }

        // 1. Best match by frame proximity + title.
        var best: (el: AXUIElement, score: Double)?
        for win in list {
            var score = 0.0
            if let f = elementFrame(win) {
                let dx = abs(f.origin.x - target.bounds.x)
                let dy = abs(f.origin.y - target.bounds.y)
                let dw = abs(f.size.width - target.bounds.w)
                let dh = abs(f.size.height - target.bounds.h)
                let delta = dx + dy + dw + dh
                if delta <= 8.0 {
                    score += 100.0 - delta
                } else {
                    score += max(0.0, 40.0 - delta / 20.0)
                }
            }
            let title = stringAttr(win, kAXTitleAttribute) ?? ""
            if !target.title.isEmpty && title == target.title {
                score += 50.0
            }
            if best == nil || score > best!.score {
                best = (win, score)
            }
        }
        return best?.el ?? list.first
    }

    private static func matchesWindowFrame(_ element: AXUIElement, target: WindowInfo) -> Bool {
        guard let f = elementFrame(element) else { return false }
        let b = target.bounds
        let originDelta = abs(Double(f.minX) - b.x) + abs(Double(f.minY) - b.y)
        let sizeDelta = abs(Double(f.width) - b.w) + abs(Double(f.height) - b.h)
        return originDelta + sizeDelta <= 8
    }

    private static func matchesCrossSpaceReference(_ element: AXUIElement, node: AxNode, window: WindowInfo) -> Bool {
        guard let frame = elementFrame(element) else { return false }
        let origin = window.bounds
        return abs(frame.minX - origin.x - node.frame.x) + abs(frame.minY - origin.y - node.frame.y) <= 8
    }

    private static func elementAtPath(_ root: AXUIElement, path: [Int]) -> AXUIElement? {
        var cur = root
        for idx in path {
            let children = childElements(cur)
            guard idx >= 0 && idx < children.count else { return nil }
            cur = children[idx]
        }
        return cur
    }

    private static func findMatchingElement(
        winEl: AXUIElement,
        targetNode: AxNode,
        window: WindowInfo
    ) -> AXUIElement? {
        var best: (el: AXUIElement, dist: Double)?
        var visited = 0

        func search(_ el: AXUIElement, depth: Int) {
            if depth > 16 || visited > 3000 { return }
            visited += 1
            let role = stringAttr(el, kAXRoleAttribute) ?? ""
            if role == targetNode.role {
                let title = cleanText(stringAttr(el, kAXTitleAttribute))
                let desc = cleanText(stringAttr(el, kAXDescriptionAttribute))
                let titleMatch = targetNode.title == nil || title == targetNode.title
                let descMatch = targetNode.description == nil || desc == targetNode.description
                if titleMatch && descMatch && (!window.isOtherSpace || matchesCrossSpaceReference(el, node: targetNode, window: window)) {
                    var dist = 0.0
                    if let f = elementFrame(el) {
                        let rx = f.origin.x - window.bounds.x
                        let ry = f.origin.y - window.bounds.y
                        dist = abs(rx - targetNode.frame.x) + abs(ry - targetNode.frame.y)
                    }
                    if best == nil || dist < best!.dist {
                        best = (el, dist)
                    }
                }
            }
            for child in childElements(el) {
                search(child, depth: depth + 1)
            }
        }

        search(winEl, depth: 0)
        return best?.el
    }

    private static func parentElement(_ el: AXUIElement) -> AXUIElement? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, kAXParentAttribute as CFString, &value) == .success,
              let ref = value
        else { return nil }
        return (ref as! AXUIElement)
    }

    private static func owningWindow(of el: AXUIElement) -> AXUIElement? {
        var value: CFTypeRef?
        if AXUIElementCopyAttributeValue(el, kAXWindowAttribute as CFString, &value) == .success,
           let ref = value
        {
            return (ref as! AXUIElement)
        }
        var cur: AXUIElement? = el
        for _ in 0..<24 {
            guard let node = cur else { break }
            if stringAttr(node, kAXRoleAttribute) == "AXWindow" {
                return node
            }
            cur = parentElement(node)
        }
        return nil
    }

    private static func childElements(_ el: AXUIElement) -> [AXUIElement] {
        var value: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(el, kAXChildrenAttribute as CFString, &value)
        if err == .success, let arr = value as? [AXUIElement] {
            return arr
        }
        return []
    }

    private static func stringAttr(_ el: AXUIElement, _ attr: String) -> String? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, attr as CFString, &value) == .success,
              let str = value as? String
        else { return nil }
        return str
    }

    private static func boolAttr(_ el: AXUIElement, _ attr: String) -> Bool? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, attr as CFString, &value) == .success else { return nil }
        if let b = value as? Bool { return b }
        if let n = value as? NSNumber { return n.boolValue }
        return nil
    }

    private static func isSettable(_ element: AXUIElement, _ attribute: String) -> Bool {
        var value: DarwinBoolean = false
        return AXUIElementIsAttributeSettable(element, attribute as CFString, &value) == .success && value.boolValue
    }

    private static func scalarValue(_ element: AXUIElement, _ attribute: String) -> NSNumber? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, attribute as CFString, &value) == .success else { return nil }
        return value as? NSNumber
    }

    private static func actionNames(_ el: AXUIElement) -> [String] {
        var names: CFArray?
        guard AXUIElementCopyActionNames(el, &names) == .success,
              let arr = names as? [String]
        else { return [] }
        return arr
    }

    private static func cleanText(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return nil }
        if trimmed.count > 120 {
            return String(trimmed.prefix(120)) + "…"
        }
        return trimmed
    }

    private static func cleanValue(_ el: AXUIElement) -> String? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, kAXValueAttribute as CFString, &value) == .success,
              let value
        else { return nil }
        if let s = value as? String {
            return cleanText(s)
        }
        if let n = value as? NSNumber {
            return n.stringValue
        }
        return nil
    }

    private static func elementFrame(_ el: AXUIElement) -> CGRect? {
        var posVal: CFTypeRef?
        var sizeVal: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, kAXPositionAttribute as CFString, &posVal) == .success,
              AXUIElementCopyAttributeValue(el, kAXSizeAttribute as CFString, &sizeVal) == .success,
              let posRef = posVal,
              let sizeRef = sizeVal
        else { return nil }

        var pt = CGPoint.zero
        var sz = CGSize.zero
        guard AXValueGetValue(posRef as! AXValue, .cgPoint, &pt),
              AXValueGetValue(sizeRef as! AXValue, .cgSize, &sz)
        else { return nil }
        return CGRect(origin: pt, size: sz)
    }
}
