import Foundation

public enum OutputFormatter {
    // MARK: - Doctor

    public static func formatDoctor(_ res: DoctorResult) -> String {
        var lines: [String] = [
            "\(res.ok ? "ok" : "fail") doctor | \(res.macOSVersion) | screenRecording=\(res.screenRecording) accessibility=\(res.accessibility)"
        ]
        if res.screenLocked { lines[0] += " | screenLocked=true" }
        for hint in res.hints {
            lines.append("- \(hint)")
        }
        return lines.joined(separator: "\n")
    }

    // MARK: - Windows

    public static func formatWindows(_ windows: [WindowInfo], windowlessApps: [RunningAppInfo] = []) -> String {
        if windows.isEmpty && windowlessApps.isEmpty {
            return "# 0 windows"
        }
        var lines: [String] = ["# \(windows.count) window\(windows.count == 1 ? "" : "s")"]
        if !windowlessApps.isEmpty { lines[0] += " | \(windowlessApps.count) running app(s) without visible windows" }
        lines.reserveCapacity(windows.count + windowlessApps.count + 1)
        for w in windows {
            var parts: [String] = [
                "wid=\(w.windowId)",
                "pid=\(w.pid)",
                quote(w.appName),
            ]
            if !w.bundleId.isEmpty {
                parts.append("(\(w.bundleId))")
            }
            if !w.title.isEmpty && w.title != w.appName {
                parts.append("title=\(quote(w.title))")
            }
            let rx = Int(w.bounds.x.rounded())
            let ry = Int(w.bounds.y.rounded())
            let rw = Int(w.bounds.w.rounded())
            let rh = Int(w.bounds.h.rounded())
            parts.append("\(rw)x\(rh)@\(rx),\(ry)")
            if w.isFrontmost {
                parts.append("[front]")
            }
            if w.isMinimized { parts.append("[minimized]") }
            if w.isHidden { parts.append("[hidden]") }
            if !w.isOnScreen && !w.isMinimized && !w.isHidden {
                parts.append(w.isOtherSpace ? "[other-space]" : "[offscreen]")
            }
            lines.append(parts.joined(separator: " "))
        }
        for app in windowlessApps {
            lines.append("pid=\(app.pid) \(quote(app.name)) (\(app.bundleId)) "
                + (app.isTray ? "[tray] " : "") + (app.isHidden ? "[hidden] " : "") + "[no-window]")
        }
        return lines.joined(separator: "\n")
    }

    // MARK: - Snapshot

    public static func formatSnapshot(
        _ snapshot: SnapshotResult,
        options: SnapshotFormatOptions = SnapshotFormatOptions()
    ) -> String {
        let queryRaw = options.query?.trimmingCharacters(in: .whitespacesAndNewlines)
        let queryNeedle = (queryRaw?.isEmpty == false) ? queryRaw!.lowercased() : nil

        let w = snapshot.window
        var header = "# wid=\(w.windowId) \(w.appName)"
        if !w.title.isEmpty && w.title != w.appName {
            header += " \(quote(w.title))"
        }
        header += " \(Int(w.bounds.w.rounded()))x\(Int(w.bounds.h.rounded())) | nodes=\(snapshot.nodeCount)"
        if snapshot.truncated {
            header += " (truncated)"
        }

        if let previous = options.previous {
            if let diffOutput = formatSnapshotDiff(
                current: snapshot,
                previous: previous,
                baseHeader: header,
                withBounds: options.withBounds,
                queryRaw: queryRaw,
                queryNeedle: queryNeedle
            ) {
                return diffOutput
            }
            header += " | diff fallback (full snapshot)"
        }

        let displayNodes: [AxNode]
        if let needle = queryNeedle {
            displayNodes = snapshot.nodes.filter { matchesQuery($0, needle: needle) }
            header += " | matched=\(displayNodes.count)/\(snapshot.nodeCount) query=\(quote(queryRaw!))"
        } else {
            displayNodes = snapshot.nodes
        }

        var lines: [String] = [header]
        lines.reserveCapacity(displayNodes.count + 2)
        for node in displayNodes {
            lines.append(formatNode(node, withBounds: options.withBounds, indent: queryNeedle == nil))
        }
        if let note = snapshot.note, !note.isEmpty {
            lines.append("# note: \(sanitize(note))")
        }
        return lines.joined(separator: "\n")
    }

    // MARK: - Screenshot / Action / Error

    public static func formatScreenshot(_ res: ScreenshotResult) -> String {
        let logicalW = max(0, Int(res.window.bounds.w.rounded()))
        let logicalH = max(0, Int(res.window.bounds.h.rounded()))
        var parts: [String] = [
            "ok screenshot",
            "wid=\(res.window.windowId)",
            "\(res.width)x\(res.height)",
        ]
        if logicalW > 0 && logicalH > 0 {
            parts.append("logical=\(logicalW)x\(logicalH)")
        }
        parts.append("method=\(res.captureMethod)")
        parts.append("path=\(res.path)")
        if res.annotated {
            parts.append("annotated=true")
            parts.append("nodes=\(res.nodeCount)")
        }
        if res.grid {
            parts.append("grid=true")
        }
        return parts.joined(separator: " ")
    }

    public static func formatAction(_ res: ActionResult) -> String {
        var line = "\(res.ok ? "ok" : "fail") \(res.action) [\(res.mode.rawValue)] wid=\(res.window.windowId): \(sanitize(res.detail))"
        if res.restoredFocus {
            line += " | restoredFocus=true"
        }
        if !res.restoredFocus, let pid = res.previousPid {
            line += " | previousPid=\(pid)"
        }
        if let shot = res.screenshotPath, !shot.isEmpty {
            line += " | screenshot=\(shot)"
        }
        return line
    }

    public static func formatError(_ err: ErrorResponse) -> String {
        return "error [\(err.code)]: \(sanitize(err.error))"
    }

    // MARK: - Node Formatting Helpers

    public static func shortRole(role: String, subrole: String? = nil) -> String {
        let base: String
        switch role {
        case "AXButton": base = "button"
        case "AXStaticText": base = "text"
        case "AXTextField": base = "textfield"
        case "AXTextArea": base = "textarea"
        case "AXSearchField": base = "search"
        case "AXSecureTextField": base = "password"
        case "AXPopUpButton": base = "popup"
        case "AXMenuButton": base = "menubutton"
        case "AXMenuItem": base = "menuitem"
        case "AXCheckBox": base = "checkbox"
        case "AXRadioButton": base = "radio"
        case "AXSwitch": base = "switch"
        case "AXTab": base = "tab"
        case "AXLink": base = "link"
        case "AXSlider": base = "slider"
        case "AXDisclosureTriangle": base = "disclosure"
        case "AXIncrementor": base = "stepper"
        case "AXComboBox": base = "combobox"
        case "AXHeading": base = "heading"
        case "AXSegmentedControl": base = "segmented"
        case "AXRow": base = "row"
        case "AXCell": base = "cell"
        default:
            if role.hasPrefix("AX") && role.count > 2 {
                base = String(role.dropFirst(2)).lowercased()
            } else if role.isEmpty {
                base = "node"
            } else {
                base = role.lowercased()
            }
        }

        guard let sub = subrole, !sub.isEmpty, sub != role else {
            return base
        }
        let meaningfulSubroles: [String: String] = [
            "AXCloseButton": "close",
            "AXMinimizeButton": "minimize",
            "AXZoomButton": "zoom",
            "AXFullScreenButton": "fullscreen",
            "AXTabButton": "tab",
            "AXSearchField": "search",
            "AXSecureTextField": "password",
            "AXSwitch": "switch",
            "AXToggle": "toggle",
            "AXSortButton": "sort",
        ]
        if let mapped = meaningfulSubroles[sub], mapped != base {
            return "\(base)/\(mapped)"
        }
        return base
    }

    public static func formatNode(_ node: AxNode, withBounds: Bool = false, indent: Bool = true) -> String {
        let prefix = indent && node.depth > 0 ? String(repeating: "  ", count: min(node.depth, 4)) : ""
        let roleStr = shortRole(role: node.role, subrole: node.subrole)

        let cleanTitle = node.title.map(sanitize).flatMap { $0.isEmpty ? nil : $0 }
        let cleanDesc = node.description.map(sanitize).flatMap { $0.isEmpty ? nil : $0 }
        let cleanVal = node.value.map(sanitize).flatMap { $0.isEmpty ? nil : $0 }

        var parts: [String] = ["\(prefix)\(node.ref)", roleStr]

        let isTextRole = Accessibility.textRoles.contains(node.role)
        var primaryLabel: String?
        var consumedValue = false

        if let t = cleanTitle {
            primaryLabel = t
        } else if isTextRole, let v = cleanVal {
            primaryLabel = v
            consumedValue = true
        } else if let d = cleanDesc {
            primaryLabel = d
        }

        if let primary = primaryLabel {
            parts.append(quote(primary))
        }

        if let d = cleanDesc, d != primaryLabel {
            parts.append("desc=\(quote(d))")
        }

        if !consumedValue, let v = cleanVal, v != primaryLabel, v != cleanDesc {
            parts.append("val=\(quote(v))")
        }

        if !node.enabled {
            parts.append("[disabled]")
        }
        if node.focused {
            parts.append("[focused]")
        }

        if withBounds {
            let x = Int(node.frame.x.rounded())
            let y = Int(node.frame.y.rounded())
            let w = Int(node.frame.w.rounded())
            let h = Int(node.frame.h.rounded())
            parts.append("[\(x),\(y) \(w)x\(h)]")
        }

        return parts.joined(separator: " ")
    }

    // MARK: - Snapshot Diff

    private static func formatSnapshotDiff(
        current: SnapshotResult,
        previous: SnapshotResult,
        baseHeader: String,
        withBounds: Bool,
        queryRaw: String?,
        queryNeedle: String?
    ) -> String? {
        guard current.window.windowId == previous.window.windowId,
              current.window.pid == previous.window.pid,
              !current.truncated, !previous.truncated else {
            return nil
        }
        let prevNodes = previous.nodes
        let currNodes = current.nodes

        var matchedPrevForCurr = Array<Int?>(repeating: nil, count: currNodes.count)
        var usedPrev = Array<Bool>(repeating: false, count: prevNodes.count)

        // Pass 1: exact (axPath, role) match for stable structural positions.
        var prevByPath: [String: [Int]] = [:]
        for (pi, p) in prevNodes.enumerated() where !p.axPath.isEmpty {
            let key = "\(p.role)|\(p.axPath.map(String.init).joined(separator: "."))"
            prevByPath[key, default: []].append(pi)
        }
        for (ci, c) in currNodes.enumerated() where !c.axPath.isEmpty {
            let key = "\(c.role)|\(c.axPath.map(String.init).joined(separator: "."))"
            if let candidates = prevByPath[key] {
                if let pi = candidates.first(where: { !usedPrev[$0] }) {
                    matchedPrevForCurr[ci] = pi
                    usedPrev[pi] = true
                }
            }
        }

        // Pass 2: semantic identity match (role, subrole, title, description) choosing nearest frame.
        func semanticKey(_ n: AxNode) -> String {
            "\(n.role)|\(n.subrole ?? "")|\(n.title ?? "")|\(n.description ?? "")"
        }
        var prevBySemantic: [String: [Int]] = [:]
        for (pi, p) in prevNodes.enumerated() where !usedPrev[pi] {
            prevBySemantic[semanticKey(p), default: []].append(pi)
        }
        for (ci, c) in currNodes.enumerated() where matchedPrevForCurr[ci] == nil {
            let key = semanticKey(c)
            if let candidates = prevBySemantic[key] {
                var bestPi: Int?
                var bestDist = Double.infinity
                for pi in candidates where !usedPrev[pi] {
                    let p = prevNodes[pi]
                    let dist = abs(c.frame.x - p.frame.x) + abs(c.frame.y - p.frame.y)
                    if dist < bestDist {
                        bestDist = dist
                        bestPi = pi
                    }
                }
                if let pi = bestPi {
                    matchedPrevForCurr[ci] = pi
                    usedPrev[pi] = true
                }
            }
        }

        // If too many refs shifted, fall back to full compact snapshot so the caller never uses stale refs.
        var shiftedCount = 0
        for (ci, optPi) in matchedPrevForCurr.enumerated() {
            if let pi = optPi, currNodes[ci].ref != prevNodes[pi].ref {
                shiftedCount += 1
            }
        }
        if !currNodes.isEmpty && shiftedCount > max(5, currNodes.count / 3) {
            return nil
        }

        var addedLines: [String] = []
        var modifiedLines: [String] = []
        var removedLines: [String] = []

        var visiblePrev = Set<Int>()
        for (ci, c) in currNodes.enumerated() {
            if let needle = queryNeedle, !matchesQuery(c, needle: needle) {
                continue
            }
            if let pi = matchedPrevForCurr[ci],
               queryNeedle.map({ matchesQuery(prevNodes[pi], needle: $0) }) ?? true {
                visiblePrev.insert(pi)
                let p = prevNodes[pi]
                let contentChanged =
                    c.title != p.title
                    || c.description != p.description
                    || c.value != p.value
                    || c.enabled != p.enabled
                    || c.focused != p.focused
                    || c.role != p.role
                    || c.subrole != p.subrole
                    || (withBounds && c.frame != p.frame)
                let refChanged = c.ref != p.ref
                if contentChanged || refChanged {
                    var line = "~ " + formatNode(c, withBounds: withBounds, indent: false)
                    if refChanged {
                        line += " (was \(p.ref))"
                    }
                    modifiedLines.append(line)
                }
            } else {
                addedLines.append("+ " + formatNode(c, withBounds: withBounds, indent: false))
            }
        }

        for (pi, p) in prevNodes.enumerated() where !visiblePrev.contains(pi) {
            if let needle = queryNeedle, !matchesQuery(p, needle: needle) {
                continue
            }
            let roleStr = shortRole(role: p.role, subrole: p.subrole)
            let label = (p.title ?? p.value ?? p.description).map(sanitize).flatMap { $0.isEmpty ? nil : $0 }
            if let label {
                removedLines.append("- \(p.ref) \(roleStr) \(quote(label))")
            } else {
                removedLines.append("- \(p.ref) \(roleStr)")
            }
        }

        var header = baseHeader
        if let q = queryRaw, queryNeedle != nil {
            header += " | query=\(quote(q))"
        }
        if addedLines.isEmpty && modifiedLines.isEmpty && removedLines.isEmpty {
            header += " | diff: no changes"
            if let note = current.note, !note.isEmpty {
                header += "\n# note: \(sanitize(note))"
            }
            return header
        }

        header += " | diff: +\(addedLines.count) ~\(modifiedLines.count) -\(removedLines.count)"
        var lines: [String] = [header]
        lines.append(contentsOf: modifiedLines)
        lines.append(contentsOf: addedLines)
        lines.append(contentsOf: removedLines)
        if let note = current.note, !note.isEmpty {
            lines.append("# note: \(sanitize(note))")
        }
        return lines.joined(separator: "\n")
    }

    // MARK: - Utilities

    private static func matchesQuery(_ node: AxNode, needle: String) -> Bool {
        if node.ref.lowercased().contains(needle) { return true }
        if node.role.lowercased().contains(needle) { return true }
        if shortRole(role: node.role, subrole: node.subrole).contains(needle) { return true }
        if let t = node.title, t.lowercased().contains(needle) { return true }
        if let d = node.description, d.lowercased().contains(needle) { return true }
        if let v = node.value, v.lowercased().contains(needle) { return true }
        return false
    }

    private static func sanitize(_ text: String) -> String {
        let collapsed = text
            .replacingOccurrences(of: "\r\n", with: " ")
            .replacingOccurrences(of: "\n", with: " ")
            .replacingOccurrences(of: "\r", with: " ")
            .replacingOccurrences(of: "\t", with: " ")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return collapsed
    }

    private static func quote(_ text: String) -> String {
        let escaped = sanitize(text)
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")
        return "\"\(escaped)\""
    }
}
