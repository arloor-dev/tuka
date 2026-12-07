// A coordinator, separate AppKit receiver processes, and a WindowServer sampler.
import AppKit
import ApplicationServices
import CoreGraphics
import CryptoKit
import ImageIO
import MacCtlCore

private func uptime() -> Double { ProcessInfo.processInfo.systemUptime }
private func digest(_ data: Data) -> String { SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined() }

private struct ProbeError: Error, CustomStringConvertible {
    let description: String
    init(_ description: String) { self.description = description }
}

private func axValue(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
    var value: CFTypeRef?
    return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
}

private func axActions(_ element: AXUIElement) -> [String] {
    var names: CFArray?
    AXUIElementCopyActionNames(element, &names)
    return names as? [String] ?? []
}

private func axTree(_ root: AXUIElement?) -> [AXUIElement] {
    guard let root else { return [] }
    var pending = [root]
    var result: [AXUIElement] = []
    var visited = Set<AXUIElement>()
    while let element = pending.popLast(), result.count < 1200 {
        guard visited.insert(element).inserted else { continue }
        result.append(element)
        pending.append(contentsOf: (axValue(element, "AXChildren") as? [AXUIElement] ?? []).reversed())
    }
    return result
}

private func axWindow(pid: Int32, wid: UInt32) -> AXUIElement? {
    let application = AXUIElementCreateApplication(pid)
    AXUIElementSetMessagingTimeout(application, 0.25)
    let windows = axValue(application, "AXWindows") as? [AXUIElement] ?? []
    guard let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "_AXUIElementGetWindow") else { return nil }
    let getID = unsafeBitCast(symbol, to: (@convention(c) (AXUIElement, UnsafeMutablePointer<UInt32>) -> Int32).self)
    return windows.first { element in
        var id: UInt32 = 0
        return getID(element, &id) == 0 && id == wid
    }
}

private func axFocusedPID() -> Int32 {
    let system = AXUIElementCreateSystemWide()
    AXUIElementSetMessagingTimeout(system, 0.04)
    if let value = axValue(system, "AXFocusedApplication"), CFGetTypeID(value) == AXUIElementGetTypeID() {
        var pid: pid_t = 0
        if AXUIElementGetPid(value as! AXUIElement, &pid) == .success, pid > 0 { return pid }
    }
    return -1
}

private func livePID() -> Int32 {
    let ax = axFocusedPID()
    if ax > 0 && NSRunningApplication(processIdentifier: ax)?.isActive == true { return ax }
    for app in NSWorkspace.shared.runningApplications {
        let pid = app.processIdentifier
        if NSRunningApplication(processIdentifier: pid)?.isActive == true { return pid }
    }
    return -1
}

private struct Window {
    let id: UInt32
    let pid: Int32
    let rect: CGRect
    let on: Bool
    let layer: Int
    init?(_ row: [String: Any]) {
        guard let id = row[kCGWindowNumber as String] as? UInt32,
              let pid = row[kCGWindowOwnerPID as String] as? Int32,
              let dictionary = row[kCGWindowBounds as String] as? [String: Any],
              let rect = CGRect(dictionaryRepresentation: dictionary as CFDictionary) else { return nil }
        self.id = id
        self.pid = pid
        self.rect = rect
        on = row[kCGWindowIsOnscreen as String] as? Bool ?? false
        layer = row[kCGWindowLayer as String] as? Int ?? -1
    }
}

private func windows() -> [Window] {
    (CGWindowListCopyWindowInfo([.optionAll, .excludeDesktopElements], 0) as? [[String: Any]] ?? []).compactMap(Window.init)
}

// Read-only corroboration when an AppKit/Electron provider has no reliable AXFullScreen.
private enum Spaces {
    typealias Copy = @convention(c) (Int32) -> Unmanaged<CFArray>?
    private static let functions: (Copy, Int32)? = {
        let handle = UnsafeMutableRawPointer(bitPattern: -2)
        guard let copy = dlsym(handle, "SLSCopyManagedDisplaySpaces"),
              let connection = dlsym(handle, "SLSMainConnectionID") else { return nil }
        return (unsafeBitCast(copy, to: Copy.self),
                unsafeBitCast(connection, to: (@convention(c) () -> Int32).self)())
    }()
    private static let displayID: String? = {
        guard let uuid = CGDisplayCreateUUIDFromDisplayID(CGMainDisplayID())?.takeRetainedValue() else { return nil }
        return CFUUIDCreateString(nil, uuid) as String
    }()

    static func current() -> [String: Any] {
        guard let (copy, connection) = functions,
              let displays = copy(connection)?.takeRetainedValue() as? [[String: Any]] else { return [:] }
        let display = displays.count == 1 ? displays.first : displays.first {
            let name = $0["Display Identifier"] as? String
            return name == "Main" || name == displayID
        }
        return display?["Current Space"] as? [String: Any] ?? [:]
    }
}

private struct Sample {
    let time: Double
    let focused: Int32
    let axFocused: Int32
    let frontActive: Bool
    let targetActive: Bool
    let frontOn: Bool
    let targetOn: Bool
    let targetBounds: CGRect?
    let frontBounds: CGRect?
    let cursor: CGPoint
    let ahead: Set<UInt32>
    let targetListed: Bool
    let spaceID: Int

    init(front: Window, target: Window) {
        time = uptime()
        let list = windows()
        frontActive = NSRunningApplication(processIdentifier: front.pid)?.isActive == true
        targetActive = NSRunningApplication(processIdentifier: target.pid)?.isActive == true
        axFocused = axFocusedPID()
        spaceID = Spaces.current()["id64"] as? Int ?? -1
        if frontActive {
            focused = front.pid
        } else if targetActive {
            focused = target.pid
        } else if axFocused > 0 && NSRunningApplication(processIdentifier: axFocused)?.isActive == true {
            focused = axFocused
        } else {
            let candidates = Set(list.filter { $0.layer == 0 && $0.on }.map(\.pid))
            focused = candidates.first { NSRunningApplication(processIdentifier: $0)?.isActive == true } ?? -1
        }
        frontOn = list.first { $0.id == front.id }?.on == true
        let listedTarget = list.first { $0.id == target.id }
        targetOn = listedTarget?.on == true
        targetBounds = listedTarget?.rect
        frontBounds = list.first { $0.id == front.id }?.rect
        cursor = CGEvent(source: nil)?.location ?? CGPoint(x: -1, y: -1)
        if let index = list.firstIndex(where: { $0.id == target.id }) {
            targetListed = true
            ahead = Set(list[..<index].filter { $0.layer == 0 && $0.rect.intersects(target.rect) }.map(\.id))
        } else {
            targetListed = false
            ahead = []
        }
    }

    func json(start: Double, cover: UInt32) -> [String: Any] {
        func bounds(_ frame: CGRect?) -> [Double] {
            guard let frame else { return [] }
            return [frame.minX, frame.minY, frame.width, frame.height]
        }
        return ["ms": (time - start) * 1000, "focused": focused, "axFocused": axFocused, "frontActive": frontActive,
         "targetActive": targetActive, "frontOn": frontOn, "targetOn": targetOn, "cursor": xy(cursor),
         "targetBounds": bounds(targetBounds), "frontBounds": bounds(frontBounds),
         "spaceID": spaceID, "targetListed": targetListed, "coverAhead": ahead.contains(cover), "ahead": ahead.sorted()]
    }
}

private final class Monitor {
    let front: Window
    let target: Window
    let cover: UInt32
    let queue = DispatchQueue(label: "cross-space.sample", qos: .userInteractive)
    var timer: DispatchSourceTimer?
    var samples: [Sample] = []

    init(front: Window, target: Window, cover: UInt32) {
        self.front = front
        self.target = target
        self.cover = cover
        samples = [Sample(front: front, target: target)]
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + .milliseconds(15), repeating: .milliseconds(15), leeway: .milliseconds(1))
        timer.setEventHandler { [weak self] in
            guard let self else { return }
            self.samples.append(Sample(front: self.front, target: self.target))
        }
        self.timer = timer
        timer.resume()
    }

    func end() -> [String: Any] {
        queue.sync {
            timer?.cancel()
            timer = nil
            samples.append(Sample(front: front, target: target))
            let first = samples[0]
            let last = samples[samples.count - 1]
            let maxGap = zip(samples, samples.dropFirst()).map { ($1.time - $0.time) * 1000 }.max() ?? 0
            let excursions = samples.filter { ($0.focused > 0 && $0.focused != front.pid) || $0.targetActive || ($0.axFocused > 0 && $0.axFocused != front.pid) }
            let reorder = Set(samples.filter(\.targetListed).flatMap { first.ahead.subtracting($0.ahead) })
            return [
                "samples": samples.map { $0.json(start: first.time, cover: cover) },
                "startUptime": first.time, "maxGapMs": maxGap, "ms": (last.time - first.time) * 1000,
                "focusChanged": !excursions.isEmpty, "focusedPIDs": Set(samples.map(\.focused)).sorted(),
                 "axFocusedPIDs": Set(samples.map(\.axFocused)).sorted(),
                "frontInactiveSamples": samples.filter { !$0.frontActive }.count,
                "unresolvedFocusSamples": samples.filter { $0.focused < 0 && $0.axFocused < 0 }.count,
                "spaceChanged": samples.contains { !$0.frontOn || $0.targetOn || (first.spaceID >= 0 && $0.spaceID >= 0 && $0.spaceID != first.spaceID) },
                "cursorMoved": samples.contains { $0.cursor != first.cursor },
                "maxCursorDelta": samples.map { hypot($0.cursor.x - first.cursor.x, $0.cursor.y - first.cursor.y) }.max() ?? 0,
                "orderChangedAgainst": reorder.sorted(),
                "coverWasAhead": first.ahead.contains(cover),
                "raisedOverCover": first.ahead.contains(cover) && samples.contains { $0.targetListed && !$0.ahead.contains(cover) },
                "targetMissing": samples.contains { !$0.targetListed },
                "firstTargetOnMs": samples.first { $0.targetOn }.map { ($0.time - first.time) * 1000 } as Any? ?? NSNull(),
                "firstTargetActiveMs": samples.first { $0.targetActive }.map { ($0.time - first.time) * 1000 } as Any? ?? NSNull(),
                "firstFrontOffMs": samples.first { !$0.frontOn }.map { ($0.time - first.time) * 1000 } as Any? ?? NSNull(),
            ]
        }
    }
}

private struct Invocation {
    let process: Process
    let path: URL
    let began: Double
    init(_ executable: String, _ args: [String], scratch: URL) throws {
        path = scratch.appendingPathComponent(UUID().uuidString + ".log")
        FileManager.default.createFile(atPath: path.path, contents: nil)
        let log = try FileHandle(forWritingTo: path)
        defer { try? log.close() }
        process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = args
        process.standardOutput = log
        process.standardError = log
        var env = ProcessInfo.processInfo.environment
        env["TMPDIR"] = scratch.path
        process.environment = env
        began = uptime()
        try process.run()
    }
    func result(timeout: Double = 6) -> [String: Any] {
        while process.isRunning && uptime() - began < timeout { usleep(5_000) }
        let timedOut = process.isRunning
        if timedOut { kill(process.processIdentifier, SIGKILL) }
        process.waitUntilExit()
        let output = (try? String(contentsOf: path, encoding: .utf8)) ?? ""
        try? FileManager.default.removeItem(at: path)
        return ["exit": timedOut ? 124 : Int(process.terminationStatus), "stdout": output,
                "startUptime": began, "ms": (uptime() - began) * 1000]
    }
}

private func pixelHashes(_ path: URL, rect: CGRect, regions: [String: CGRect]) -> [String: String] {
    guard let source = CGImageSourceCreateWithURL(path as CFURL, nil),
          let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else { return [:] }
    var hashes: [String: String] = [:]
    let sx = Double(image.width) / rect.width
    let sy = Double(image.height) / rect.height
    for (name, roi) in regions.merging(["full": CGRect(origin: .zero, size: rect.size)], uniquingKeysWith: { a, _ in a }) {
        let area = CGRect(x: roi.minX * sx, y: roi.minY * sy, width: roi.width * sx, height: roi.height * sy).integral
        guard let crop = image.cropping(to: area), let context = CGContext(data: nil, width: crop.width,
            height: crop.height, bitsPerComponent: 8, bytesPerRow: crop.width * 4,
            space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
              let pixels = context.data else { continue }
        context.draw(crop, in: CGRect(x: 0, y: 0, width: crop.width, height: crop.height))
        hashes[name] = digest(Data(bytes: pixels, count: crop.width * crop.height * 4))
    }
    return hashes
}

private final class Receiver {
    let dir: URL
    let invocation: Invocation
    var state: [String: Any] { readJSON(dir.appendingPathComponent("state.json")) }

    init(directory: URL, origin: CGPoint, guardWindow: Bool) throws {
        dir = directory
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        invocation = try Invocation(CommandLine.arguments[0],
            [guardWindow ? "--key-guard" : "--fixture", dir.path, String(Double(origin.x)), String(Double(origin.y))], scratch: dir)
    }

    func request(_ action: String) throws {
        let token = UUID().uuidString
        try writeJSON(["action": action, "token": token], to: dir.appendingPathComponent("command.json"))
        guard wait(2, { self.state["command"] as? String == token }) else { throw ProbeError("fixture command timed out: " + action) }
    }

    func close() {
        if invocation.process.isRunning { invocation.process.terminate() }
        _ = invocation.result(timeout: 0.5)
    }
}

@discardableResult
private func wait(_ seconds: Double, _ condition: () -> Bool) -> Bool {
    let until = uptime() + seconds
    repeat {
        if condition() { return true }
        usleep(15_000)
    } while uptime() < until
    return false
}

private final class Probe {
    let cli: String
    let scratch: URL
    let output: URL
    var report: [String: Any] = [:]
    var cases: [[String: Any]] = []
    var original: Window!
    var userFront: Window!
    var userSpace = -1
    var testSpace = -1
    var isolatedFull: Receiver?
    var fixture: Receiver!
    var guardApp: Receiver?
    var target: Window!
    var cover: UInt32 = 0
    var reviews: [String: CGRect] = [:]
    var restoreNeeded = false
    var scrollVerified = false
    var productionChecks: [[String: Any]] = []
    var heldFixtureAX: AXUIElement?
    var heldFixtureTree: [AXUIElement] = []

    init(cli: String, scratch: URL, output: URL) {
        self.cli = cli
        self.scratch = scratch
        self.output = output
    }

    func checkCancellation() throws {
        if FileManager.default.fileExists(atPath: scratch.appendingPathComponent("stop").path) {
            throw ProbeError("cross-Space probe cancelled")
        }
    }

    func save() throws {
        report["cases"] = cases
        report["productionChecks"] = productionChecks
        try writeJSON(report, to: output)
    }

    func cliCall(_ args: [String]) throws -> [String: Any] {
        try Invocation(cli, args, scratch: scratch).result(timeout: args.first == "show" ? 10 : 6)
    }

    func observe(_ window: Window, regions: [String: CGRect], redact: Bool = false) throws -> [String: Any] {
        let path = scratch.appendingPathComponent(UUID().uuidString + ".png")
        let backing = scratch.appendingPathComponent(UUID().uuidString + ".png")
        defer {
            try? FileManager.default.removeItem(at: path)
            try? FileManager.default.removeItem(at: backing)
        }
        let id = String(window.id)
        let ax = try Invocation(cli, ["snapshot", "--window", id, "--bounds", "--max-nodes", "350"], scratch: scratch)
        let primary = try Invocation(cli, ["screenshot", "--window", id, "-o", path.path], scratch: scratch)
        let fallback = try Invocation("/usr/sbin/screencapture", ["-x", "-o", "-l", id, backing.path], scratch: scratch)
        var snapshot = ax.result()
        let axText = snapshot["stdout"] as? String ?? ""
        snapshot["sha256"] = digest(Data(axText.utf8))
        if redact {
            snapshot.removeValue(forKey: "stdout")
            snapshot["nodeLines"] = axText.split(separator: "\n").filter { $0.contains("@e") }.count
            if let sidebar = regions["sidebar"], let cached = Accessibility.loadSnapshot(windowId: window.id) {
                snapshot["sidebarNodes"] = cached.nodes.compactMap { node -> String? in
                    let b = node.frame
                    guard sidebar.contains(CGPoint(x: b.centerX, y: b.centerY)) else { return nil }
                    let fields = [node.role, node.title ?? "", node.description ?? "", node.value ?? ""]
                    return digest(Data(fields.joined(separator: "|").utf8)) + "@\(b.x),\(b.y),\(b.w),\(b.h)"
                }
            }
        }
        var screenshot = primary.result()
        var direct = fallback.result()
        screenshot["pixels"] = pixelHashes(path, rect: window.rect, regions: regions)
        direct["pixels"] = pixelHashes(backing, rect: window.rect, regions: regions)
        // Capture duration is observed subprocess completion, before image decoding.
        return ["ax": snapshot, "primary": screenshot, "backing": direct]
    }

    func effectUnchanged(_ scan: [String: Any]) -> Bool {
        ["spaceChanged", "focusChanged", "cursorMoved", "raisedOverCover", "targetMissing"].allSatisfy { scan[$0] as? Bool == false }
            && (scan["orderChangedAgainst"] as? [UInt32])?.isEmpty == true
    }

    func untouched(_ front: Window, _ window: Window) -> Bool {
        let sample = Sample(front: front, target: window)
        return sample.frontOn && sample.frontActive && sample.focused == front.pid && !sample.targetOn
            && !sample.targetActive && sample.targetListed
    }

    func stateWindow(_ receiver: Receiver) -> Window? {
        guard let wid = (receiver.state["wid"] as? NSNumber)?.uint32Value else { return nil }
        return windows().first { $0.id == wid && $0.pid == receiver.invocation.process.processIdentifier }
    }

    func restore() throws -> [String: Any] {
        let result = try Self.restore(cli: cli, scratch: scratch, pid: original.pid, wid: original.id, space: testSpace)
        var checked = result
        let separated = result["verified"] as? Bool == true && wait(1.5) { self.untouched(self.original, self.target) }
        checked["separationVerified"] = separated
        checked["verified"] = separated
        if separated { restoreNeeded = false }
        return checked
    }

    static func restore(cli: String, scratch: URL, pid: Int32, wid: UInt32, space: Int = -1) throws -> [String: Any] {
        func back() -> Bool {
            NSRunningApplication(processIdentifier: pid)?.isActive == true
                && livePID() == pid && windows().contains { $0.pid == pid && $0.id == wid && $0.on }
                && (space < 0 || Spaces.current()["id64"] as? Int == space)
        }
        if back() { return ["verified": true, "already": true] }
        var attempts: [[String: Any]] = []
        for _ in 0..<3 {
            let command = try Invocation(cli, ["restore-focus", "--pid", String(pid)], scratch: scratch).result()
            if back() || wait(1.6, back) { return ["verified": true, "previousAttempts": attempts, "cli": command] }
            attempts.append(command)
            if let window = axWindow(pid: pid, wid: wid) {
                AXUIElementPerformAction(window, "AXRaise" as CFString)
                if wait(1.6, back) { return ["verified": true, "via": "AXRaise + restore-focus", "previousAttempts": attempts] }
            }
        }
        return ["verified": false, "previousAttempts": attempts]
    }

    func start(isolated: Bool) throws {
        let display = CGDisplayBounds(CGMainDisplayID())
        var chosen: Window?
        var space: [String: Any] = [:]
        var candidateSince = uptime()
        guard wait(5, {
            let active = livePID()
            let visible = windows().filter { $0.pid == active && $0.layer == 0 && $0.on }
            guard NSRunningApplication(processIdentifier: active)?.isActive == true,
                  let window = visible.first(where: { $0.rect == display }) ?? visible.first else {
                chosen = nil
                return false
            }
            let currentSpace = Spaces.current()
            if window.id != chosen?.id || currentSpace["id64"] as? Int != space["id64"] as? Int {
                chosen = window
                space = currentSpace
                candidateSince = uptime()
            }
            return uptime() - candidateSince > 0.22
        }), let front = chosen else {
            throw ProbeError("PRECONDITION: no stable visible foreground window to restore")
        }
        let pid = front.pid
        userSpace = space["id64"] as? Int ?? -1
        let spaceType = space["type"] as? Int ?? -1
        userFront = front
        let frontAX = axWindow(pid: pid, wid: front.id).flatMap { axValue($0, "AXFullScreen") as? Bool }
        report["environment"] = ["os": ProcessInfo.processInfo.operatingSystemVersionString,
            "frontPID": pid, "frontWID": front.id, "frontApp": NSRunningApplication(processIdentifier: pid)?.localizedName ?? "",
            "frontAXFullScreen": frontAX as Any? ?? NSNull(), "spaceID": userSpace, "spaceType": spaceType,
            "display": [display.width, display.height], "isolatedFullscreen": isolated,
            "accessibility": AXIsProcessTrusted(), "screenRecording": CGPreflightScreenCaptureAccess()]
        guard AXIsProcessTrusted(), CGPreflightScreenCaptureAccess() else {
            throw ProbeError("PRECONDITION: grant Accessibility and Screen Recording to the invoking terminal")
        }
        if !isolated && (front.rect != display || (spaceType != 4 && !(spaceType == -1 && frontAX == true))) {
            throw ProbeError("PRECONDITION: foreground is not corroborated fullscreen; use --cross-space-isolated")
        }
        func recovery(_ fixtureID: UInt32? = nil) throws {
            var journal: [String: Any] = ["pid": pid, "wid": front.id, "space": userSpace]
            if let fixtureID { journal["fixtureWID"] = fixtureID }
            try writeJSON(journal, to: scratch.appendingPathComponent("recovery.json"))
        }
        try recovery()
        fixture = try Receiver(directory: scratch.appendingPathComponent("fixture"), origin: CGPoint(x: 150, y: 310), guardWindow: false)
        guard wait(3, { self.stateWindow(self.fixture) != nil }), let window = stateWindow(fixture) else {
            throw ProbeError("fixture never registered a WindowServer window")
        }
        target = window
        try recovery(window.id)
        if isolated {
            try fixture.request("activate")
            _ = wait(3) {
                self.heldFixtureAX = axWindow(pid: window.pid, wid: window.id)
                self.heldFixtureTree = axTree(self.heldFixtureAX)
                return self.heldFixtureTree.count > 15
            }
            try fixture.request("order-cover")
            report["desktopAXPrimingNodes"] = heldFixtureTree.count
            let receiver = try Receiver(directory: scratch.appendingPathComponent("fullscreen"),
                origin: CGPoint(x: 180, y: 290), guardWindow: true)
            isolatedFull = receiver
            original = try fullscreen(receiver)
        } else { original = front }
        testSpace = Spaces.current()["id64"] as? Int ?? -1
        report["testFullscreen"] = ["pid": original.pid, "wid": original.id, "spaceID": testSpace]
        cover = (fixture.state["cover"] as? NSNumber)?.uint32Value ?? 0
        let listing = try cliCall(["windows", "--pid", String(target.pid)])
        let targetAX = AXUIElementCreateApplication(target.pid)
        let axWindows = axValue(targetAX, "AXWindows") as? [AXUIElement] ?? []
        let first = Sample(front: original, target: target)
        report["preflight"] = ["windows": listing, "state": fixture.state, "sample": first.json(start: first.time, cover: cover),
            "axWindowTitles": axWindows.map { axValue($0, "AXTitle") as? String ?? "" },
            "exactAXWindow": axWindow(pid: target.pid, wid: target.id) != nil]
        try save()
        guard untouched(original, target), cover != 0,
              windows().first(where: { $0.id == cover })?.on == false,
              (listing["stdout"] as? String ?? "").split(separator: "\n").contains(where: {
                  $0.hasPrefix("wid=\(target.id) ") && $0.contains("[other-space]")
              }) else { throw ProbeError("PRECONDITION: ordinary fixture/cover did not stay off-Space, or mac-ctl did not classify fixture [other-space]") }

        let points = fixture.state["points"] as? [String: [Double]] ?? [:]
        guard points.count == 8, points.values.allSatisfy({ $0.count == 2 }) else { throw ProbeError("fixture geometry missing") }
        for (key, value) in points {
            let w: Double = ["table", "native"].contains(key) ? 270 : key == "consumer" ? 280 : key == "check" ? 176 : key == "field" ? 304 : 140
            let h: Double = ["table", "native"].contains(key) ? 275 : key == "consumer" ? 75 : 24
            reviews[key] = CGRect(x: value[0] - w / 2, y: value[1] - h / 2, width: w, height: h)
        }
        reviews["status"] = CGRect(x: 20, y: 32, width: 660, height: 21)
    }

    func trial(_ id: String, front: Window? = nil, window: Window? = nil,
               region: [String: CGRect]? = nil, redact: Bool = false, allowTransition: Bool = false,
               _ action: () throws -> [String: Any]) throws {
        try checkCancellation()
        let front = front ?? original!
        let window = window ?? target!
        let monitor = Monitor(front: front, target: window, cover: cover)
        var ended = false
        defer { if !ended { _ = monitor.end() } }
        let pre = fixture.state
        let keyboardReceiver = id.hasPrefix("L2-4 ") ? (guardApp ?? isolatedFull) : nil
        let guardPre = keyboardReceiver?.state
        let before = try observe(window, regions: region ?? reviews, redact: redact)
        try checkCancellation()
        let eligible = allowTransition || untouched(front, window)
        let operationStart = uptime()
        let operation: [String: Any]
        if eligible {
            do { operation = try action() } catch { operation = ["error": String(describing: error)] }
        } else { operation = ["skipped": "foreground/Space precondition changed before dispatch"] }
        let operationEnd = uptime()
        let immediate = try observe(window, regions: region ?? reviews, redact: redact)
        usleep(170_000)
        let settled = try observe(window, regions: region ?? reviews, redact: redact)
        let final = monitor.end()
        ended = true
        var row: [String: Any] = ["id": id, "before": before, "immediate": immediate, "settled": settled,
            "monitor": final, "operation": operation, "operationStart": operationStart, "operationEnd": operationEnd,
            "stateBefore": pre, "stateAfter": fixture.state]
        if let guardPre, let keyboardReceiver {
            row["guardBefore"] = guardPre
            row["guardAfter"] = keyboardReceiver.state
        }
        cases.append(row)
        try save()
        print("\(id) operation=\(operation) space=\(final["spaceChanged"]!) focus=\(final["focusChanged"]!) cursor=\(final["cursorMoved"]!) cover=\(final["raisedOverCover"]!)")
        if !allowTransition && (final["spaceChanged"] as? Bool == true || final["focusChanged"] as? Bool == true) {
            if front.id == original.id && (final["focusedPIDs"] as? [Int32])?.contains(window.pid) == true {
                restoreNeeded = true
            }
            throw ProbeError("\(id): foreground/Space invariant violated; stopped further input")
        }
    }

    func point(_ control: String) -> [Double] {
        (fixture.state["points"] as! [String: [Double]])[control]!
    }

    func windowInfo(_ window: Window) -> WindowInfo {
        WindowInfo(windowId: window.id, pid: window.pid, appName: "", bundleId: "", title: "",
            bounds: RectDTO(x: window.rect.minX, y: window.rect.minY, w: window.rect.width, h: window.rect.height),
            isOnScreen: window.on, isFrontmost: false)
    }

    func warmup() throws {
        restoreNeeded = true
        let monitor = Monitor(front: original, target: target, cover: cover)
        let show = try cliCall(["show", "--window", String(target.id), "--no-restore-focus"])
        if wait(1.5, { self.stateWindow(self.fixture)?.on == true && livePID() == self.target.pid }) {
            try fixture.request("order-cover")
            if let window = axWindow(pid: target.pid, wid: target.id) {
                heldFixtureAX = window
                heldFixtureTree = axTree(window)
            }
        }
        let during = fixture.state
        let back = try restore()
        report["fixtureWarmup"] = ["show": show, "restore": back, "monitor": monitor.end(),
            "hadAXWindowOnDesktop": heldFixtureAX != nil, "desktopState": during]
        try save()
        guard back["verified"] as? Bool == true, untouched(original, target) else {
            throw ProbeError("warm-up did not restore the original fullscreen/fixture separation")
        }
    }

    func semantics() throws {
        let cold = axWindow(pid: target.pid, wid: target.id)
        let fresh = axTree(cold ?? heldFixtureAX)
        let tree = fresh.count > 1 ? fresh : heldFixtureTree
        report["axWindowAfterWarmup"] = ["discoverable": cold != nil, "heldReference": heldFixtureAX != nil,
            "freshNodes": fresh.count, "nodes": tree.count]
        let controls = Dictionary(tree.compactMap { element -> (String, AXUIElement)? in
            guard let id = axValue(element, "AXIdentifier") as? String, id.hasPrefix("probe-") else { return nil }
            return (id, element)
        }, uniquingKeysWith: { a, _ in a })
        let tableRows = controls["probe-table"].flatMap { axValue($0, "AXRows") as? [AXUIElement] } ?? []
        let scroll = controls["probe-scroll"]
        let vertical: AXUIElement? = scroll.flatMap {
            guard let value = axValue($0, "AXVerticalScrollBar"), CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
            return (value as! AXUIElement)
        }
        let bars = axTree(scroll).filter { axValue($0, "AXRole") as? String == "AXScrollBar" }
        let label = axTree(scroll).first { (axValue($0, "AXValue") as? String)?.hasPrefix("Scrollable item 0 ") == true }
        report["axCapabilities"] = ["identifiers": controls.keys.sorted(), "rows": tableRows.count,
            "scrollbarActions": bars.map(axActions), "scrollAreaActions": scroll.map(axActions) ?? [],
            "documentItemActions": label.map(axActions) ?? []]
        func axTrial(_ id: String, _ element: AXUIElement?, read: String, _ change: (AXUIElement) -> AXError) throws {
            try trial(id) {
                guard let element else { return ["skipped": "AX element unavailable"] }
                let before = axValue(element, read)
                let error = change(element)
                let after = axValue(element, read)
                return ["axCode": error.rawValue, "before": before.map { String(describing: $0) } ?? "unavailable",
                        "after": after.map { String(describing: $0) } ?? "unavailable",
                        "actions": axActions(element), "readAttribute": read]
            }
        }
        try axTrial("L1-1 button AXPress", controls["probe-button"], read: "AXValue") { AXUIElementPerformAction($0, "AXPress" as CFString) }
        try axTrial("L1-2 checkbox AXPress", controls["probe-check"], read: "AXValue") { AXUIElementPerformAction($0, "AXPress" as CFString) }
        try axTrial("L1-3 text AXSetValue", controls["probe-field"], read: "AXValue") {
            AXUIElementSetAttributeValue($0, "AXValue" as CFString, "AX Cross Space Ω" as CFString)
        }
        try axTrial("L1-4 row AXSelected", tableRows.count > 3 ? tableRows[3] : nil, read: "AXSelected") {
            AXUIElementSetAttributeValue($0, "AXSelected" as CFString, kCFBooleanTrue)
        }
        try axTrial("L1-5a scrollbar AXValue", vertical, read: "AXValue") {
            AXUIElementSetAttributeValue($0, "AXValue" as CFString, NSNumber(value: 0.62))
        }
        for (id, action) in [("L1-5b", "AXIncrement"), ("L1-5c", "AXDecrement")] {
            try axTrial("\(id) scrollbar \(action)", vertical, read: "AXValue") { AXUIElementPerformAction($0, action as CFString) }
        }
        try axTrial("L1-5d item AXScrollToVisible", label, read: "AXPosition") {
            AXUIElementPerformAction($0, "AXScrollToVisible" as CFString)
        }
        try axTrial("L1-5e scroll area AXScrollToVisible", scroll, read: "AXVisibleChildren") {
            AXUIElementPerformAction($0, "AXScrollToVisible" as CFString)
        }
        try trial("L1-6 read-only snapshot + screenshot") { ["readOnly": true] }
    }

    func pointer() throws {
        for control in ["button", "yes", "no"] {
            for click in control == "button" ? ["single"] : ["single", "double", "right"] {
                let location = point(control)
                let id = control == "button" ? "L2-1" : "L2-2"
                try trial("\(id) \(control) \(click)") {
                    let result = try EventInjector.sendClick(window: windowInfo(target), rx: location[0], ry: location[1],
                        rightButton: click == "right", doubleClick: click == "double", mode: .background, restoreFocus: false)
                    return ["dispatch": result.0.rawValue, "windowXY": location]
                }
            }
        }
        var consumerVerified = true
        for control in ["native", "consumer"] {
            let location = point(control)
            for (direction, amount): (ScrollDirection, Int32) in [(.down, 120), (.up, 5), (.right, 73), (.left, 240)] {
                let input = try ScrollInput(direction: direction, amount: amount)
                try trial("L2-3 \(control) \(direction.rawValue) \(amount)") {
                    let result = try EventInjector.sendScroll(window: windowInfo(target), rx: location[0], ry: location[1],
                                                               input: input, mode: .background, restoreFocus: false)
                    return ["dispatch": result.0.rawValue, "windowXY": location, "expectedDelta": [input.dx, input.dy]]
                }
                let row = cases.last!
                if control == "consumer" {
                    let before = (row["stateBefore"] as? [String: Any])?["consumerEvents"] as? [[String: Any]] ?? []
                    let after = (row["stateAfter"] as? [String: Any])?["consumerEvents"] as? [[String: Any]] ?? []
                    let received = after.dropFirst(before.count)
                    let phases = received.compactMap { $0["phase"] as? Int }
                    let deltas = received.compactMap { $0["delta"] as? [Double] }
                    let sum = deltas.reduce([0.0, 0.0]) { [$0[0] + $1[0], $0[1] + $1[1]] }
                    consumerVerified = consumerVerified && phases == [1] + Array(repeating: 4, count: Int(min(6, amount))) + [8]
                        && sum == [Double(input.dx), Double(input.dy)]
                        && received.allSatisfy {
                            guard let xy = $0["windowXY"] as? [Double], xy.count == 2 else { return false }
                            return abs(xy[0] - location[0]) <= 1 && abs(xy[1] - location[1]) <= 1
                                && $0["precise"] as? Bool == true && $0["momentum"] as? Int == 0
                        }
                }
                consumerVerified = consumerVerified && effectUnchanged(row["monitor"] as! [String: Any])
            }
        }
        scrollVerified = consumerVerified
        report["fixtureScrollGate"] = scrollVerified
        try save()
    }

    func realApp(id: UInt32, point: [Double]?, edge: String, diagnostics: Bool) throws {
        guard let real = windows().first(where: { $0.id == id }),
              NSRunningApplication(processIdentifier: real.pid)?.bundleIdentifier == "dev.arloor.rust-http-proxy.mitm-desktop",
              untouched(original, real) else {
            report["realApp"] = ["skipped": "exact MITM Desktop window is not verified off-Space"]
            if !diagnostics { try checkProduction("MITM scroll gate", ["off-Space MITM fixture": false]) }
            return
        }
        let cache = Accessibility.sessionFileURL(windowId: id)
        let backup = scratch.appendingPathComponent("real-ax-cache-backup")
        let existed = FileManager.default.fileExists(atPath: cache.path)
        if existed { try FileManager.default.copyItem(at: cache, to: backup) }
        try writeJSON(["wid": id, "hadCache": existed], to: scratch.appendingPathComponent("real-ax-cache.json"))
        // The stub-rules modal uses the left column for its list and the right column
        // for selected rule details. Exclude the live network log behind the modal.
        let w = real.rect.width, h = real.rect.height
        let regions = ["sidebar": CGRect(x: w * 0.09, y: 165, width: w * 0.27, height: h - 197),
                       "detail": CGRect(x: w * 0.38, y: 114, width: w * 0.51, height: h - 152)]
        try trial("G4 GPUI read-only", window: real, region: regions, redact: true) {
            let info = try WindowManager.resolveWindow(WindowSelector(windowId: real.id))
            let application = AXUIElementCreateApplication(real.pid)
            AXUIElementSetMessagingTimeout(application, 0.25)
            let elements = axTree(Accessibility.findAXWindow(appEl: application, target: info))
            return ["nodesWalked": elements.count,
                    "scrollBars": elements.filter { axValue($0, "AXRole") as? String == "AXScrollBar" }.count,
                    "scrollToVisibleAdvertised": elements.filter { axActions($0).contains("AXScrollToVisible") }.count,
                    "scrollAreas": elements.filter { axValue($0, "AXRole") as? String == "AXScrollArea" }.count]
        }
        if !diagnostics {
            let topology = cases.last?["operation"] as? [String: Any]
            guard (topology?["nodesWalked"] as? Int ?? 0) > 0, topology?["scrollAreas"] as? Int == 0,
                  topology?["scrollBars"] as? Int == 0 else {
                try checkProduction("MITM scroll gate", ["MITM has no AX scroll container": false])
                return
            }
            let location = point ?? [min(360, w * 0.25), min(480, h * 0.55)]
            try trial("P2 MITM scroll gate", window: real, region: regions, redact: true) {
                try cliCall(["scroll", "--window", String(id), String(location[0]), String(location[1]),
                    "--direction", "down", "--amount", "240"])
            }
            try checkLastProductionCase(blocked: true)
            return
        }
        let rowSkip = "rule rows and enable switches are excluded"
        guard let point else {
            report["realApp"] = ["scrollSkipped": "requires a visually verified sidebar point and list edge",
                                 "rowPressSkipped": rowSkip]
            return
        }
        func pixels(_ row: [String: Any], moment: String, method: String, region: String) -> String? {
            let observation = (row[moment] as? [String: Any])?[method] as? [String: Any]
            return (observation?["pixels"] as? [String: String])?[region]
        }
        let baseline = cases.last!
        guard scrollVerified, effectUnchanged(baseline["monitor"] as! [String: Any]),
              (baseline["operation"] as? [String: Any])?["nodesWalked"] as? Int ?? 0 > 0,
              let baselinePixels = pixels(baseline, moment: "settled", method: "primary", region: "sidebar"),
              pixels(baseline, moment: "before", method: "primary", region: "sidebar") == baselinePixels,
              regions["sidebar"]!.contains(CGPoint(x: point[0], y: point[1])) else {
            report["realApp"] = ["scrollSkipped": "fixture scroll/read-only safety gate failed, baseline changed, or point outside sidebar",
                                 "rowPressSkipped": rowSkip]
            return
        }
        let returnDirection: ScrollDirection = edge == "bottom" ? .down : .up
        var awayFromEdge = false
        func step(_ direction: ScrollDirection) throws -> [String: Any] {
            guard untouched(original, real) else { throw ProbeError("MITM/Desktop session changed before wheel dispatch") }
            let result = try EventInjector.sendScroll(window: windowInfo(real), rx: point[0], ry: point[1],
                input: ScrollInput(direction: direction, amount: 240), mode: .background, restoreFocus: false)
            return ["dispatch": result.0.rawValue, "windowXY": point, "direction": direction.rawValue, "amount": 240]
        }
        defer {
            if awayFromEdge {
                if restoreNeeded { _ = try? restore() }
                report["emergencyInverse"] = (try? step(returnDirection)) ?? ["error": "baseline Space unavailable for inverse"]
                try? save()
            }
        }
        func wheel(_ id: String, _ direction: ScrollDirection) throws {
            try trial(id, window: real, region: regions, redact: true) {
                // Mark before dispatch so any interrupted attempt can be clamped back to the known edge.
                if direction != returnDirection { awayFromEdge = true }
                return try step(direction)
            }
            guard (cases.last?["operation"] as? [String: Any])?["dispatch"] as? String == "pid_event" else {
                throw ProbeError("MITM scroll did not dispatch")
            }
            if direction == returnDirection,
               pixels(cases.last!, moment: "settled", method: "primary", region: "sidebar") == baselinePixels {
                awayFromEdge = false
            }
        }
        if edge == "bottom" { try wheel("G4 GPUI prepare from bottom up 240", .up) }
        try wheel("G4 GPUI down 240", .down)
        try wheel("G4 GPUI up 240", .up)
        if edge == "bottom" { try wheel("G4 GPUI restore bottom down 240", .down) }
        let last = cases.last!
        let detailRestored = pixels(baseline, moment: "settled", method: "primary", region: "detail")
            == pixels(last, moment: "settled", method: "primary", region: "detail")
        report["realApp"] = ["rowPressSkipped": rowSkip, "scrollPoint": point, "startingEdge": edge,
                             "sidebarRestored": !awayFromEdge, "detailPixelsUnchanged": detailRestored]
        guard !awayFromEdge else { throw ProbeError("MITM sidebar did not match its initial pixel baseline after inverse") }
    }

    func checkProduction(_ name: String, _ conditions: [String: Bool]) throws {
        let passed = conditions.values.allSatisfy { $0 }
        productionChecks.append(["id": name, "passed": passed, "conditions": conditions])
        try save()
        print("\(passed ? "PASS" : "FAIL") \(name): \(conditions)")
    }

    func checkLastProductionCase(blocked: Bool, mode: String? = nil, pixels: String? = nil,
                                 conditions: ([String: Any], [String: Any]) -> [String: Bool] = { _, _ in [:] }) throws {
        let row = cases.last!
        let operation = row["operation"] as! [String: Any]
        let text = operation["stdout"] as? String ?? ""
        let monitor = row["monitor"] as! [String: Any]
        let baseline = row["stateBefore"] as! [String: Any]
        let after = row["stateAfter"] as! [String: Any]
        var checks = conditions(baseline, after)
        checks["CLI returned expected result"] = blocked
            ? operation["exit"] as? Int != 0 && text.contains("[window_other_space]")
            : operation["exit"] as? Int == 0 && text.contains("[\(mode!)]")
        checks["Space, foreground, and ordering stable"] =
            ["spaceChanged", "focusChanged", "raisedOverCover", "targetMissing"].allSatisfy { monitor[$0] as? Bool == false }
            && (monitor["orderChangedAgainst"] as? [UInt32])?.isEmpty == true
        // Observe the cursor from the sample before dispatch through the first
        // sample after the command returns. Retain the broader capture trace so
        // movement during the separate image reads is visible in the evidence.
        let epoch = monitor["startUptime"] as! Double
        let dispatch = ((row["operationStart"] as! Double) - epoch) * 1000
        let returned = ((row["operationEnd"] as! Double) - epoch) * 1000
        let samples = monitor["samples"] as! [[String: Any]]
        if let start = samples.lastIndex(where: { ($0["ms"] as! Double) <= dispatch }),
           let end = samples.firstIndex(where: { ($0["ms"] as! Double) >= returned }),
           let cursor = samples[start]["cursor"] as? [Double] {
            checks["cursor stable through CLI return"] = samples[start...end].allSatisfy { $0["cursor"] as? [Double] == cursor }
        } else {
            checks["cursor stable through CLI return"] = false
        }
        if let pixels {
            for capture in ["primary", "backing"] {
                func hash(_ phase: String) -> String? {
                    let part = (row[phase] as? [String: Any])?[capture] as? [String: Any]
                    return (part?["pixels"] as? [String: String])?[pixels]
                }
                let original = hash("before")
                let changed = hash("settled")
                checks["\(capture) \(pixels) pixels updated"] = original != nil && changed != nil && original != changed
            }
        }
        try checkProduction(row["id"] as! String, checks)
    }

    func productionInput() throws {
        let wid = String(target.id)
        let coordinates: (String) -> [String] = { self.point($0).map { String($0) } }
        func ref(_ role: String, label: String? = nil) throws -> String {
            let nodes = Accessibility.loadSnapshot(windowId: target.id)?.nodes ?? []
            guard let node = nodes.first(where: {
                $0.role == role && (label == nil || [$0.title, $0.value, $0.description].contains(label))
            }) else { throw ProbeError("production snapshot has no \(role) \(label ?? "") reference") }
            return node.ref
        }
        try trial("P2 fill field") {
            try cliCall(["fill", "--window", wid, ref("AXTextField"), "Phase 2 AX Ω"])
        }
        try checkLastProductionCase(blocked: false, mode: "ax", pixels: "field") { _, after in
            ["AppKit field value": after["text"] as? String == "Phase 2 AX Ω"]
        }
        try trial("P2 select table row") {
            try cliCall(["click", "--window", wid, ref("AXStaticText", label: "Fixture row 3")])
        }
        try checkLastProductionCase(blocked: false, mode: "ax", pixels: "table") { _, after in
            ["AppKit row selected": after["row"] as? Int == 3]
        }
        try trial("P2 press checkbox") {
            try cliCall(["click", "--window", wid, ref("AXCheckBox"), "--mode", "background"])
        }
        try checkLastProductionCase(blocked: false, mode: "ax", pixels: "check") { before, after in
            ["state flipped": before["check"] as? Int == 0 && after["check"] as? Int == 1,
             "one action": (after["checkboxActions"] as? Int ?? 0) - (before["checkboxActions"] as? Int ?? 0) == 1]
        }
        for kind in ["stateless button", "coordinate", "right button", "double click"] {
            try trial("P2 block \(kind)") {
                var args = ["click", "--window", wid]
                if kind == "coordinate" { args += coordinates("button") }
                else if kind == "stateless button" { args += [try ref("AXButton", label: "Press counter")] }
                else { args += [try ref("AXCheckBox"), kind == "right button" ? "--right" : "--double"] }
                return try cliCall(args)
            }
            try checkLastProductionCase(blocked: true) { before, after in
                ["no button action": before["button"] as? Int == after["button"] as? Int,
                 "no checkbox action": before["checkboxActions"] as? Int == after["checkboxActions"] as? Int]
            }
        }
        for direction in ["down", "right"] {
            try trial("P2 native scroll \(direction)") {
                try cliCall(["scroll", "--window", wid] + coordinates("native") + ["--direction", direction, "--amount", "120"])
            }
            try checkLastProductionCase(blocked: false, mode: "pid_event", pixels: "native") { before, after in
                ["native document moved": before["documentXY"] as? [Double] != after["documentXY"] as? [Double],
                 "one phased wheel": (after["nativeEvents"] as? [[String: Any]] ?? []).count
                     - (before["nativeEvents"] as? [[String: Any]] ?? []).count == 8]
            }
        }
        try trial("P2 block custom scroll") {
            try cliCall(["scroll", "--window", wid] + coordinates("consumer") + ["--direction", "down", "--amount", "120"])
        }
        try checkLastProductionCase(blocked: true) { before, after in
            ["no wheel delivered": (before["consumerEvents"] as? [[String: Any]] ?? []).count
                == (after["consumerEvents"] as? [[String: Any]] ?? []).count]
        }
    }

    func activation(repeats: Int, diagnostics: Bool) throws {
        try fixture.request("regular")
        for cycle in 1...repeats {
            for state in ["normal", "minimized", "hidden"] {
                try checkCancellation()
                guard untouched(original, target) else { throw ProbeError("new activation trial needs the original fullscreen Space") }
                restoreNeeded = true
                let monitor = Monitor(front: original, target: target, cover: cover)
                if state != "normal" {
                    try fixture.request(state == "hidden" ? "hide" : "minimize")
                    guard wait(2, { self.fixture.state[state] as? Bool == true }) else {
                        throw ProbeError("fixture \(state) precondition failed")
                    }
                }
                let listing = try cliCall(["windows", "--pid", String(target.pid)])
                let blocked = state == "normal" || cycle != 1 ? [:] : try cliCall(["show", "--window", String(target.id)])
                let afterDefault = try cliCall(["windows", "--pid", String(target.pid)])
                if !diagnostics && !blocked.isEmpty {
                    try checkProduction("P2 default show \(state)", [
                        "reports other Space": (blocked["stdout"] as? String ?? "").contains("[window_other_space]"),
                        "kept foreground": untouched(original, target),
                    ])
                    try fixture.request(state == "hidden" ? "hide" : "minimize")
                    guard wait(2, { self.fixture.state[state] as? Bool == true }) else {
                        throw ProbeError("could not reestablish \(state) before explicit show")
                    }
                }
                let preShow = fixture.state
                let show = try cliCall(["show", "--window", String(target.id), "--no-restore-focus"])
                let returned = Sample(front: original, target: target)
                let ready = returned.targetOn && returned.targetActive && !returned.frontOn
                    && returned.focused == target.pid && returned.targetBounds == target.rect
                var sameSpace: [[String: Any]] = []
                let before = fixture.state
                var after = before
                if show["exit"] as? Int == 0 && ready {
                    if state == "normal" {
                        try checkCancellation()
                        let location = point("button")
                        sameSpace.append(try cliCall(["click", "--window", String(target.id),
                            String(location[0]), String(location[1]), "--mode", "auto"]))
                        sameSpace.append(try cliCall(["snapshot", "--window", String(target.id), "--query", "Press"]))
                        // Only send the positive keyboard control when our disposable target owns both
                        // WindowServer visibility and live foreground focus.
                        try fixture.request("field")
                        sameSpace.append(try cliCall(["type", "--window", String(target.id), "baseline Ω", "--mode", "background"]))
                        after = fixture.state
                    }
                }
                let shownObservation = ready ? try observe(target, regions: reviews) : [:]
                let returnStart = uptime()
                let restored = try restore()
                let returnMs = (uptime() - returnStart) * 1000
                let scan = monitor.end()
                let finalListing = try cliCall(["windows", "--pid", String(target.pid)])
                cases.append(["id": "G5 \(cycle) \(state)", "beforeWindows": listing, "defaultShow": blocked,
                    "afterDefaultShowWindows": afterDefault, "stateBeforeShow": preShow,
                    "explicitShow": show, "targetReady": ready, "sameSpace": sameSpace,
                    "stateBeforeInput": before, "stateAfterInput": after, "restore": restored,
                    "returnMs": returnMs, "shownObservation": shownObservation,
                    "afterRestoreWindows": finalListing, "monitor": scan])
                try save()
                print("G5 \(cycle) \(state) ready=\(ready) show=\(show) restored=\(restored)")
                if !diagnostics {
                    let showText = show["stdout"] as? String ?? ""
                    let expectedFlag = state == "normal" ? "[other-space]" : "[\(state)]"
                    let returnOffset = (returned.time - (scan["startUptime"] as! Double)) * 1000
                    let samples = scan["samples"] as! [[String: Any]]
                    let normalFrame = [target.rect.minX, target.rect.minY, target.rect.width, target.rect.height].map { Double($0) }
                    let prior = samples.last { ($0["ms"] as! Double) <= returnOffset - 120 }
                    try checkProduction("P2 show/restore \(cycle) \(state)", [
                        "initial classification": (listing["stdout"] as? String ?? "").split(separator: "\n").contains {
                            $0.hasPrefix("wid=\(target.id) ") && $0.contains(expectedFlag)
                        },
                        "explicit show returned previous PID": show["exit"] as? Int == 0
                            && showText.contains("previousPid=\(original.pid)"),
                        "normal geometry and foreground settled at return": ready
                            && prior?["targetBounds"] as? [Double] == normalFrame
                            && prior?["targetOn"] as? Bool == true && prior?["targetActive"] as? Bool == true,
                        "production restore verified": (restored["cli"] as? [String: Any])?["exit"] as? Int == 0
                            && restored["verified"] as? Bool == true && untouched(original, target),
                    ])
                }
                guard restored["verified"] as? Bool == true, untouched(original, target) else {
                    throw ProbeError("activation did not return the original fullscreen Space")
                }
            }
        }
    }

    func fullscreen(_ receiver: Receiver) throws -> Window {
        guard wait(8, {
            guard let guardWindow = self.stateWindow(receiver) else { return false }
            return receiver.state["full"] as? Bool == true && receiver.state["keyWindow"] as? Bool == true
                && guardWindow.on && livePID() == guardWindow.pid
                && Spaces.current()["type"] as? Int == 4
        }), let front = stateWindow(receiver), untouched(front, target) else {
            throw ProbeError("isolation precondition failed: no key-owning disposable fullscreen Space")
        }
        return front
    }

    func keyboard(diagnostics: Bool) throws {
        try checkCancellation()
        restoreNeeded = true
        let receiver: Receiver
        if let isolatedFull { receiver = isolatedFull }
        else {
            receiver = try Receiver(directory: scratch.appendingPathComponent("key-guard"),
                                      origin: CGPoint(x: 210, y: 280), guardWindow: true)
            guardApp = receiver
        }
        let front = try fullscreen(receiver)
        report["keyboardIsolation"] = ["window": front.id, "pid": front.pid, "targetState": fixture.state, "guardState": receiver.state]
        try fixture.request("field")
        if !diagnostics {
            for command in ["key", "type"] {
                try trial("L2-4 P2 block \(command)", front: front) {
                    try cliCall([command, "--window", String(target.id), command == "key" ? "return" : "blocked Ω"])
                }
                let row = cases.last!
                let guardBefore = (row["guardBefore"] as? [String: Any])?["keys"] as? [[String: Any]]
                let guardAfter = (row["guardAfter"] as? [String: Any])?["keys"] as? [[String: Any]]
                try checkLastProductionCase(blocked: true) { before, after in
                    ["no guard keys": guardBefore?.count == guardAfter?.count && guardAfter != nil,
                     "no target keys": (before["keys"] as? [[String: Any]])?.count == (after["keys"] as? [[String: Any]])?.count,
                     "text unchanged": before["text"] as? String == after["text"] as? String]
                }
            }
        }
        for spec in diagnostics ? ["return", "down", "cmd+a", "unicode"] : [] {
            try trial("L2-4 \(spec)", front: front) {
                guard untouched(front, target), receiver.state["keyWindow"] as? Bool == true,
                      receiver.state["full"] as? Bool == true else {
                    return ["skipped": "keyboard guard lost key/fullscreen state"]
                }
                // No HID delivery and no activation path. Both the sender and any
                // possible foreground receiver are disposable fixtures.
                let result = try spec == "unicode"
                    ? EventInjector.sendType(window: windowInfo(target), text: "测Ω🙂", mode: .background, restoreFocus: false)
                    : EventInjector.sendKey(window: windowInfo(target), combo: spec, mode: .background, restoreFocus: false)
                return ["dispatch": result.0.rawValue, "isolationPID": front.pid]
            }
        }
        report["keyboardFinalGuardState"] = receiver.state
        report["keyboardRestore"] = try restore()
        if isolatedFull == nil {
            receiver.close()
            guardApp = nil
        }
        guard untouched(original, target) else { throw ProbeError("original fullscreen not restored after keyboard isolation") }
    }

    static func cleanCaches(scratch: URL) {
        let recovery = readJSON(scratch.appendingPathComponent("recovery.json"))
        if let wid = (recovery["fixtureWID"] as? NSNumber)?.uint32Value {
            try? FileManager.default.removeItem(at: Accessibility.sessionFileURL(windowId: wid))
        }
        let journal = scratch.appendingPathComponent("real-ax-cache.json")
        let real = readJSON(journal)
        if let wid = (real["wid"] as? NSNumber)?.uint32Value, let existed = real["hadCache"] as? Bool {
            let ref = Accessibility.sessionFileURL(windowId: wid)
            let backup = scratch.appendingPathComponent("real-ax-cache-backup")
            do {
                if existed {
                    let contents = try Data(contentsOf: backup)
                    try contents.write(to: ref, options: .atomic)
                    try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: ref.path)
                } else if FileManager.default.fileExists(atPath: ref.path) {
                    try FileManager.default.removeItem(at: ref)
                }
                try FileManager.default.removeItem(at: journal)
            } catch {
                fputs("AX cache cleanup failed: \(error)\n", stderr)
            }
        }
    }

    func finish() {
        if let userFront, (restoreNeeded || isolatedFull != nil || guardApp != nil) {
            report["finalRestore"] = (try? Self.restore(cli: cli, scratch: scratch, pid: userFront.pid,
                wid: userFront.id, space: userSpace)) ?? ["verified": false]
        }
        guardApp?.close()
        isolatedFull?.close()
        fixture?.close()
        if let userFront {
            let restored = wait(0.75) {
                livePID() == userFront.pid && windows().contains { $0.id == userFront.id && $0.on }
                    && (self.userSpace < 0 || Spaces.current()["id64"] as? Int == self.userSpace)
            }
            report["originalRestored"] = restored
        }
        Self.cleanCaches(scratch: scratch)
        report["fixtureProcessesGone"] = [fixture, guardApp, isolatedFull].compactMap { $0 }
            .allSatisfy { !$0.invocation.process.isRunning }
        try? save()
    }
}

@main
struct CrossSpaceMain {
    static func main() {
        var args = CommandLine.arguments
        let diagnostics = args.last == "--diagnostics"
        if diagnostics { args.removeLast() }
        let isolated = args.last == "--isolated"
        if isolated { args.removeLast() }
        let bottom = args.last == "--bottom"
        if bottom { args.removeLast() }
        if args.count == 5 && ["--fixture", "--key-guard"].contains(args[1]) {
            let app = NSApplication.shared
            app.setActivationPolicy(.regular)
            let host = CrossFixture(directory: URL(fileURLWithPath: args[2]), guardWindow: args[1] == "--key-guard",
                                    origin: CGPoint(x: Double(args[3])!, y: Double(args[4])!))
            app.delegate = host
            withExtendedLifetime(host) { app.run() }
            return
        }
        if args.count == 4 && args[1] == "--recover" {
            let scratch = URL(fileURLWithPath: args[3])
            let saved = readJSON(scratch.appendingPathComponent("recovery.json"))
            guard let pid = (saved["pid"] as? NSNumber)?.int32Value,
                  let wid = (saved["wid"] as? NSNumber)?.uint32Value else { return }
            Probe.cleanCaches(scratch: scratch)
            let result = (try? Probe.restore(cli: args[2], scratch: scratch, pid: pid, wid: wid, space: saved["space"] as? Int ?? -1)) ?? ["verified": false]
            print(result)
            exit(result["verified"] as? Bool == true ? 0 : 1)
        }
        guard args.count == 5 || args.count == 6 || args.count == 8, let repeats = Int(args[4]), repeats > 0 else {
            fputs("usage: CrossSpaceProbe CLI SCRATCH JSON REPEATS [MITM_WID [RX RY]]\n", stderr)
            exit(2)
        }
        let probe = Probe(cli: args[1], scratch: URL(fileURLWithPath: args[2]), output: URL(fileURLWithPath: args[3]))
        var status: Int32 = 0
        do {
            try probe.start(isolated: isolated)
            if !isolated && probe.heldFixtureTree.isEmpty {
                try probe.warmup()
            }
            if diagnostics {
                try probe.semantics()
                try probe.pointer()
            } else {
                try probe.productionInput()
            }
            if args.count >= 6, let id = UInt32(args[5]) {
                let point = args.count == 8 ? [Double(args[6]), Double(args[7])].compactMap { $0 } : nil
                guard point == nil || point?.count == 2 else { throw ProbeError("invalid GPUI point") }
                try probe.realApp(id: id, point: point, edge: bottom ? "bottom" : "top", diagnostics: diagnostics)
            }
            try probe.activation(repeats: repeats, diagnostics: diagnostics)
            try probe.keyboard(diagnostics: diagnostics)
            if probe.productionChecks.contains(where: { $0["passed"] as? Bool == false }) {
                throw ProbeError("one or more production assertions failed; see productionChecks")
            }
        } catch {
            let detail = String(describing: error)
            probe.report["error"] = detail
            fputs(detail + "\n", stderr)
            status = detail.hasPrefix("PRECONDITION:") ? 3 : 1
        }
        probe.finish()
        if probe.report["originalRestored"] as? Bool == false { status = 1 }
        exit(status)
    }
}
