// Black-box integration suite. Production MacCtlCore is intentionally not linked.
// Invoked by run_all.sh; all windows/processes/files belong to this fixture.
import AppKit
import ApplicationServices
import ImageIO
import Darwin

final class EventWindow: NSWindow {
    var events: [[String: Any]] = []
    var pointerEvent: ((NSEvent.EventType) -> Void)?
    override func sendEvent(_ e: NSEvent) {
        if [.leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp].contains(e.type) {
            pointerEvent?(e.type)
        }
        if [.leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp, .keyDown, .keyUp, .scrollWheel].contains(e.type) {
            events.append(["type": e.type.rawValue, "x": e.locationInWindow.x, "y": e.locationInWindow.y,
                           "flags": e.modifierFlags.rawValue, "clicks": [.leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp].contains(e.type) ? e.clickCount : 0])
        }
        super.sendEvent(e)
    }
}
// Deliberately do NOT override acceptsFirstMouse on the standard button.
class CountingButton: NSButton {
    var presses = 0
    @objc func pressed() { presses += 1 }
}
class LyingButton: CountingButton {
    var axPresses = 0
    override func accessibilityPerformPress() -> Bool { axPresses += 1; return true }
}
final class LyingToggle: LyingButton {
    override func accessibilityRole() -> NSAccessibility.Role? { .checkBox }
    override func accessibilityValue() -> Any? { NSNumber(value: presses % 2) }
}
class Canvas: NSView {
    var downs = 0, ups = 0, rights = 0
    var clicks: [Int] = [], keys: [String] = []
    var wheels: [[String: Any]] = []
    override var acceptsFirstResponder: Bool { true }
    override func mouseDown(with e: NSEvent) { downs += 1; clicks.append(e.clickCount); window?.makeFirstResponder(self) }
    override func mouseUp(with e: NSEvent) { ups += 1 }
    override func rightMouseDown(with e: NSEvent) { rights += 1 }
    override func keyDown(with e: NSEvent) { keys.append(e.characters ?? "") }
    override func scrollWheel(with e: NSEvent) {
        // Same coordinate/sign consumption as GPUI 0.2.2 (window, not view coordinates).
        wheels.append(["x": Double(e.locationInWindow.x), "y": Double((window?.frame.height ?? 0) - e.locationInWindow.y),
                       "dx": Double(e.scrollingDeltaX), "dy": Double(e.scrollingDeltaY),
                       "precise": e.hasPreciseScrollingDeltas, "phase": e.phase.rawValue])
    }
}
final class FirstMouseCanvas: Canvas {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}
final class Flipped: NSView { override var isFlipped: Bool { true } }
final class Pane: NSScrollView {
    var wheels: [NSEvent] = []
    var fields: [[String: Double]] = []
    override func scrollWheel(with e: NSEvent) {
        wheels.append(e)
        if let cg = e.cgEvent {
            fields.append(["lineY": cg.getDoubleValueField(.scrollWheelEventDeltaAxis1),
                "lineX": cg.getDoubleValueField(.scrollWheelEventDeltaAxis2),
                "fixedY": cg.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1),
                "fixedX": cg.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis2),
                "pointY": cg.getDoubleValueField(.scrollWheelEventPointDeltaAxis1),
                "pointX": cg.getDoubleValueField(.scrollWheelEventPointDeltaAxis2),
                "count": cg.getDoubleValueField(.scrollWheelEventScrollCount),
                "continuous": cg.getDoubleValueField(.scrollWheelEventIsContinuous),
                "phase": Double(e.phase.rawValue), "inverted": e.isDirectionInvertedFromDevice ? 1 : 0])
        }
        super.scrollWheel(with: e)
    }
}
final class Rows: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    func numberOfRows(in tableView: NSTableView) -> Int { 4 }
    func tableView(_ tableView: NSTableView, objectValueFor tableColumn: NSTableColumn?, row: Int) -> Any? { "Row \(row + 1)" }
}

struct Result: Codable {
    var scenario: String, name: String, pass: Bool, detail: String
}
final class Reopener: NSObject, NSApplicationDelegate {
    var reveal: (() -> Void)?
    @objc func showWindow() { reveal?() }
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        reveal?(); return true
    }
}
let reopener = Reopener()
let initialFront = NSWorkspace.shared.frontmostApplication
let initialCursor = CGEvent(source: nil)!.location
let app = NSApplication.shared
app.delegate = reopener
// Accessory command-line apps can activate when AppKit finishes launching.
// Keep activation prohibited; switching to accessory later also queues activation.
app.setActivationPolicy(.prohibited)
app.finishLaunching()
let args = CommandLine.arguments
// A separate process with no NSWindow ever constructed: genuine zero-window tray app.
if args.count > 1 && args[1] == "--tray-only" {
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    item.button?.title = "T"
    var revealed: NSWindow?
    reopener.reveal = {
        if revealed == nil {
            revealed = NSWindow(contentRect: NSRect(x: 100, y: 100, width: 320, height: 200), styleMask: [.titled], backing: .buffered, defer: false)
            revealed?.title = "Tray revealed"
        }
        revealed?.orderBack(nil)
    }
    item.button?.target = reopener; item.button?.action = #selector(Reopener.showWindow)
    print("READY \(getpid())"); fflush(stdout)
    DispatchQueue.main.asyncAfter(deadline: .now() + 5) {
        NSStatusBar.system.removeStatusItem(item); exit(0)
    }
    app.run(); exit(0)
}
guard args.count == 4, AXIsProcessTrusted(), CGPreflightScreenCaptureAccess() else {
    fputs("FAIL prerequisite: usage RedMatrix mac-ctl result.json scratch-dir; Accessibility + Screen Recording required\n", stderr)
    exit(2)
}
let executable = args[1], scratch = URL(fileURLWithPath: args[3], isDirectory: true)
var results: [Result] = []
var children: [Process] = []
var activeMonitor: Monitor?
var windows: [NSWindow] = []
var statusItem: NSStatusItem?
let began = ProcessInfo.processInfo.systemUptime
let hardDeadline = began + 55
func record(_ scenario: String, _ name: String, _ pass: Bool, _ detail: String) {
    results.append(Result(scenario: scenario, name: name, pass: pass, detail: detail))
    print("\(pass ? "PASS" : "FAIL") \(scenario) \(name): \(detail)")
    fflush(stdout)
}
func pump(_ duration: Double) {
    let until = Date().addingTimeInterval(duration)
    repeat {
        if let e = app.nextEvent(matching: .any, until: Date().addingTimeInterval(0.001), inMode: .default, dequeue: true) { app.sendEvent(e) }
        RunLoop.current.run(until: Date().addingTimeInterval(0.001))
    } while Date() < until
}
func cleanup() {
    for p in children where p.isRunning { p.terminate() }
    for w in windows { w.orderOut(nil) }
    if let item = statusItem { NSStatusBar.system.removeStatusItem(item) }
    // Restore only if one of OUR children stole focus. Never activate an arbitrary app.
    let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
    if front == getpid() || children.contains(where: { $0.processIdentifier == front }) {
        initialFront?.activate(options: [])
    }
}
// Independent watchdog also covers AppKit's nested mouse tracking loop.
DispatchQueue.global().asyncAfter(deadline: .now() + 58) {
    fputs("FAIL suite hard timeout (runner will reap the entire process group)\n", stderr)
    exit(124)
}
func run(_ arguments: [String], timeout: Double = 3) -> (Int32, String) {
    activeMonitor?.label(arguments.joined(separator: " "))
    let p = Process(), pipe = Pipe()
    p.executableURL = URL(fileURLWithPath: executable)
    p.arguments = arguments
    var env = ProcessInfo.processInfo.environment
    env.removeValue(forKey: "TUKA_COMPUTER_OVERLAY_ADDR")
    env["TMPDIR"] = scratch.path + "/"
    p.environment = env
    p.standardOutput = pipe; p.standardError = pipe
    children.append(p)
    do { try p.run() } catch { return (-1, "launch: \(error)") }
    let deadline = min(hardDeadline, ProcessInfo.processInfo.systemUptime + timeout)
    while p.isRunning && ProcessInfo.processInfo.systemUptime < deadline { pump(0.002) }
    if p.isRunning { p.terminate(); pump(0.03); if p.isRunning { kill(p.processIdentifier, SIGKILL) } }
    p.waitUntilExit()
    pump(0.006)
    let text = String(data: pipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
    return (p.terminationStatus, text.trimmingCharacters(in: .whitespacesAndNewlines))
}
let screen = NSScreen.main!.visibleFrame
let window = EventWindow(contentRect: NSRect(x: screen.minX + 80, y: screen.minY + 70, width: 600, height: 412),
                         styleMask: [.titled, .closable, .miniaturizable], backing: .buffered, defer: false)
window.setFrame(NSRect(x: screen.minX + 80, y: screen.minY + 70, width: 600, height: 440), display: true)
window.title = "Tuka RED fixture"
window.isReleasedWhenClosed = false
reopener.reveal = { window.orderBack(nil) }
windows.append(window)
let cover = NSWindow(contentRect: window.frame, styleMask: [.borderless], backing: .buffered, defer: false)
cover.title = "Tuka RED opaque cover"
cover.isReleasedWhenClosed = false
cover.backgroundColor = .darkGray; cover.isOpaque = true; cover.ignoresMouseEvents = true
windows.append(cover)
func coverTarget() {
    window.orderBack(nil)
    cover.setFrame(window.frame, display: true)
    cover.order(.above, relativeTo: window.windowNumber)
    pump(0.008)
}
func content() -> NSView {
    let v = NSView(frame: NSRect(origin: .zero, size: window.contentLayoutRect.size))
    window.contentView = v
    return v
}
// Public CLI coordinates: whole window top-left, including the title bar.
func point(_ view: NSView, at local: NSPoint? = nil) -> [String] {
    let p = view.convert(local ?? NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil)
    return [String(Double(p.x)), String(Double(window.frame.height - p.y))]
}
func action(_ command: String, _ rest: [String], mode: String = "background") -> (Int32, String) {
    // Re-establish occlusion after a preceding command may have raised the target.
    // That violation is retained by the monitor; it cannot invalidate later fixtures.
    if window.isVisible && !window.isMiniaturized && !app.isHidden {
        monitor.disarm(); coverTarget(); monitor.arm()
    }
    let result = run([command, "--window", String(window.windowNumber)] + rest + ["--mode", mode, "--wait-ms", "0"])
    if command == "click" && window.isVisible && !window.isMiniaturized && !app.isHidden {
        let order = monitor.order()
        let targetIndex = order.firstIndex(of: window.windowNumber)
        let coverIndex = order.firstIndex(of: cover.windowNumber)
        let preserved = targetIndex != nil && coverIndex != nil && coverIndex! < targetIndex!
        record("S3.1", "post-click cover restored", preserved,
               "mode=\(mode) args=\(rest) coverIndex=\(String(describing: coverIndex)) targetIndex=\(String(describing: targetIndex))")
    }
    return result
}
func ref(_ snapshot: String, containing: String) -> String? {
    snapshot.components(separatedBy: "\n").first(where: { $0.contains(containing) })?
        .split(separator: " ").first(where: { $0.hasPrefix("@e") }).map(String.init)
}

// Continuous 15 ms monitoring on its own queue, independent of AppKit event handling.
final class Monitor: @unchecked Sendable {
    let lock = NSLock()
    var samples = 0, focus = 0, cursor = 0, z = 0
    var maxGap: Double = 0, last: Double = 0
    var armed = false
    var ahead: Set<Int> = []
    var previousFront: Int32?, previousPosition: CGPoint = .zero
    var wasRaised = false, current = "setup"
    var lastPointerEvent = "none"
    var mouseDownRaises = 0
    var trace: [String] = []
    let target: Int, front: Int32?, position: CGPoint
    let timer = DispatchSource.makeTimerSource(queue: DispatchQueue(label: "tuka.red.monitor"))
    init(target: Int) {
        self.target = target; front = initialFront?.processIdentifier; position = initialCursor
        previousFront = front; previousPosition = position
        timer.schedule(deadline: .now(), repeating: .milliseconds(15))
        timer.setEventHandler { [weak self] in self?.sample() }
        timer.resume()
    }
    func order() -> [Int] {
        (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], 0) as? [[String: Any]] ?? [])
            .filter { ($0[kCGWindowLayer as String] as? Int) == 0 }
            .compactMap { $0[kCGWindowNumber as String] as? Int }
    }
    func arm() {
        lock.lock(); defer { lock.unlock() }
        let ids = order()
        if let i = ids.firstIndex(of: target) { ahead = Set(ids.prefix(i)) }
        armed = true; wasRaised = false
    }
    func disarm() { lock.lock(); armed = false; lock.unlock() }
    func label(_ value: String) { lock.lock(); current = value; lock.unlock() }
    func pointer(_ type: NSEvent.EventType) {
        lock.lock(); defer { lock.unlock() }
        switch type {
        case .leftMouseDown: lastPointerEvent = "leftMouseDown"
        case .leftMouseUp: lastPointerEvent = "leftMouseUp"
        case .rightMouseDown: lastPointerEvent = "rightMouseDown"
        case .rightMouseUp: lastPointerEvent = "rightMouseUp"
        default: break
        }
    }
    func sample() {
        lock.lock(); defer { lock.unlock() }
        let now = ProcessInfo.processInfo.systemUptime
        if last != 0 { maxGap = max(maxGap, now - last) }; last = now; samples += 1
        let nowFront = NSWorkspace.shared.frontmostApplication?.processIdentifier
        let nowPosition = CGEvent(source: nil)!.location
        if nowFront != previousFront {
            focus += 1
            if trace.count < 24 { trace.append("t=\(now-began) focus \(String(describing: previousFront))->\(String(describing: nowFront)) during \(current)") }
        }
        if nowPosition != previousPosition {
            cursor += 1
            if trace.count < 24 { trace.append("t=\(now-began) cursor \(previousPosition)->\(nowPosition) during \(current)") }
        }
        previousFront = nowFront; previousPosition = nowPosition
        if armed {
            let ids = order()
            if let i = ids.firstIndex(of: target) {
                let raised = !Set(ids.suffix(from: i + 1)).isDisjoint(with: ahead)
                if raised && !wasRaised {
                    z += 1
                    if lastPointerEvent == "leftMouseDown" || lastPointerEvent == "rightMouseDown" { mouseDownRaises += 1 }
                    if trace.count < 64 { trace.append("t=\(now-began) target raised after \(lastPointerEvent) during \(current)") }
                }
                wasRaised = raised
            }
        }
    }
    func counts() -> [Int] { lock.lock(); defer { lock.unlock() }; return [focus, cursor, z] }
    func finish() -> String {
        timer.cancel(); lock.lock(); defer { lock.unlock() }
        return "samples=\(samples) focus=\(focus) cursor=\(cursor) transientZOrder=\(z) raisesAfterMouseDown=\(mouseDownRaises) maxGapMs=\(Int(maxGap * 1000)) trace=\(trace)"
    }
}
coverTarget()
let monitor = Monitor(target: window.windowNumber)
activeMonitor = monitor
window.pointerEvent = { monitor.pointer($0) }
monitor.arm()
pump(0.2)
record("ENV", "startup preserves foreground", NSWorkspace.shared.frontmostApplication?.processIdentifier == initialFront?.processIdentifier && NSWorkspace.shared.frontmostApplication?.processIdentifier != getpid(),
       "initial=\(String(describing: initialFront?.processIdentifier)) current=\(String(describing: NSWorkspace.shared.frontmostApplication?.processIdentifier)) fixture=\(getpid())")
let cgWindows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], 0) as? [[String: Any]] ?? []
let orderedIds = cgWindows.compactMap { $0[kCGWindowNumber as String] as? Int }
let wi = orderedIds.firstIndex(of: window.windowNumber), ci = orderedIds.firstIndex(of: cover.windowNumber)
record("S1.3", "occlusion precondition", wi != nil && ci != nil && ci! < wi! && cover.frame.contains(window.frame) && initialFront?.processIdentifier != getpid(),
       "onscreen=\(wi != nil) opaqueCoverAhead=\(ci != nil && wi != nil && ci! < wi!) frontmostHost=\(initialFront?.processIdentifier == getpid()) window=\(window.frame)")
let environment = run(["doctor"])
record("ENV", "permissions", environment.0 == 0, environment.1)
let mos = NSWorkspace.shared.runningApplications.contains { $0.bundleURL?.lastPathComponent == "Mos.app" }
let natural = UserDefaults.standard.persistentDomain(forName: UserDefaults.globalDomain)?["com.apple.swipescrolldirection"] as? Bool
record("ENV", "Mos + Natural Scrolling", mos && natural == true, "Mos=\(mos), natural=\(String(describing: natural)); no preferences changed")

// S2.1: independent corner targets, real native buttons, asymmetric whole-window Y.
var root = content()
var buttons: [CountingButton] = []
for (name, x, y) in [("TL", 25.0, 335.0), ("TR", 450.0, 335.0), ("BL", 25.0, 35.0), ("BR", 450.0, 35.0)] {
    let b = CountingButton(frame: NSRect(x: x, y: y, width: 120, height: 32))
    b.title = name; b.bezelStyle = .rounded; b.target = b; b.action = #selector(CountingButton.pressed)
    root.addSubview(b); buttons.append(b)
}
pump(0.03)
for (i, b) in buttons.enumerated() {
    buttons.forEach { $0.presses = 0 }; window.events = []
    let p = point(b), r = action("click", p)
    let counts = buttons.map(\.presses)
    record("S2.1", b.title, r.0 == 0 && counts == (0..<4).map { $0 == i ? 1 : 0 },
           "request=\(p) counts=\(counts) defaultFirstMouse=\(b.acceptsFirstMouse(for: nil)) events=\(window.events) CLI=\(r.1)")
}

// S2.2: both first-mouse policies, a lying AXPress, table selection and click counts.
root = content()
let normal = Canvas(frame: NSRect(x: 20, y: 265, width: 150, height: 100))
let willing = FirstMouseCanvas(frame: NSRect(x: 215, y: 265, width: 150, height: 100))
let liar = LyingButton(frame: NSRect(x: 410, y: 290, width: 160, height: 40))
liar.title = "LyingAX"; liar.target = liar; liar.action = #selector(CountingButton.pressed)
root.addSubview(normal); root.addSubview(willing); root.addSubview(liar)
let table = NSTableView(frame: NSRect(x: 20, y: 25, width: 180, height: 170))
let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("rows")); column.width = 180
table.addTableColumn(column); table.headerView = nil; table.rowHeight = 32
let rows = Rows(); table.dataSource = rows; table.delegate = rows; root.addSubview(table); table.reloadData()
let field = NSTextField(frame: NSRect(x: 245, y: 130, width: 310, height: 30))
field.setAccessibilityTitle("RedInput"); root.addSubview(field)
pump(0.03)
for mode in ["background", "auto"] {
    for (name, c) in [("default-false", normal), ("first-mouse-true", willing)] {
        for (kind, flags) in [("single", [String]()), ("double", ["--double"]), ("right", ["--right"])] {
            c.downs = 0; c.ups = 0; c.rights = 0; c.clicks = []; window.events = []
            let r = action("click", point(c) + flags, mode: mode)
            let ok = kind == "right" ? c.rights == 1 : (c.downs == (kind == "double" ? 2 : 1) && c.ups == c.downs && c.clicks == (kind == "double" ? [1, 2] : [1]))
            record("S2.2", "\(name) \(kind) \(mode)", r.0 == 0 && ok,
                   "firstMouse=\(c.acceptsFirstMouse(for: nil)) down/up/right=\(c.downs)/\(c.ups)/\(c.rights) clicks=\(c.clicks) events=\(window.events) CLI=\(r.1)")
        }
    }
    table.deselectAll(nil)
    let rowRect = table.rect(ofRow: 1)
    let r = action("click", point(table, at: NSPoint(x: 70, y: rowRect.midY)), mode: mode)
    record("S2.2", "table row 2 \(mode)", r.0 == 0 && table.selectedRow == 1, "selectedRow=\(table.selectedRow) firstMouse=\(table.acceptsFirstMouse(for: nil)) CLI=\(r.1)")
}
monitor.disarm(); coverTarget(); monitor.arm()
let snap = run(["snapshot", "--window", String(window.windowNumber), "--bounds"])
record("S1.3", "snapshot occluded", snap.0 == 0 && snap.1.contains("RedInput") && snap.1.contains("LyingAX"), snap.1)
if let targetRef = ref(snap.1, containing: "LyingAX") {
    for mode in ["auto", "background"] {
        liar.presses = 0; liar.axPresses = 0
        let r = action("click", [targetRef], mode: mode)
        // Stateless AX success has no observable postcondition: retrying could
        // double-fire a real button. Explicit background must bypass that lie.
        let honest = mode == "background" ? liar.presses == 1 && liar.axPresses == 0
            : liar.presses == 0 && liar.axPresses == 1 && r.1.contains("[ax]")
        record("S2.2", "stateless lying AXPress \(mode)", r.0 == 0 && honest,
               "AXPress calls=\(liar.axPresses), actions=\(liar.presses) CLI=\(r.1)")
    }
} else { record("S2.2", "lying AXPress", false, "Missing AX ref: \(snap.1)") }

// Preserve the original stateless liar above; additionally test observable stateful AX lies.
let toggle = LyingToggle(frame: NSRect(x: 410, y: 210, width: 160, height: 32))
toggle.title = "LyingToggle"; toggle.target = toggle; toggle.action = #selector(CountingButton.pressed)
root.addSubview(toggle)
let toggleSnapshot = run(["snapshot", "--window", String(window.windowNumber)])
if let target = ref(toggleSnapshot.1, containing: "LyingToggle") {
    for mode in ["auto", "background"] {
        toggle.presses = 0; toggle.axPresses = 0
        let clicked = action("click", [target], mode: mode)
        record("S2.2", "stateful lying AXPress \(mode)", clicked.0 == 0 && toggle.presses == 1,
               "AX calls=\(toggle.axPresses) actions=\(toggle.presses) CLI=\(clicked.1)")
    }
} else { record("S2.2", "stateful lying AXPress", false, "missing ref") }
toggle.removeFromSuperview()

// Genuine AX buttons must execute once; successful checkbox AXPress must not be toggled twice.
for (label, style) in [("GenuineButton", NSButton.ButtonType.momentaryPushIn), ("GenuineCheckbox", .switch)] {
    let button = CountingButton(frame: NSRect(x: 410, y: 210, width: 160, height: 32))
    button.setButtonType(style); button.title = label
    button.target = button; button.action = #selector(CountingButton.pressed)
    root.addSubview(button)
    let snapshot = run(["snapshot", "--window", String(window.windowNumber)])
    if let target = ref(snapshot.1, containing: label) {
        let clicked = action("click", [target], mode: "auto")
        record("S2.2", "\(label) exactly once", clicked.0 == 0 && button.presses == 1 && clicked.1.contains("[ax]"),
               "actions=\(button.presses) state=\(button.state.rawValue) CLI=\(clicked.1)")
    } else { record("S2.2", label, false, "missing ref") }
    button.removeFromSuperview()
}
// Refresh the input reference after changing the accessibility tree.
let inputSnapshot = run(["snapshot", "--window", String(window.windowNumber)])

// S2.3: AX fill then real click/type/key. No activation, no global modifier synthesis.
if let inputRef = ref(inputSnapshot.1, containing: "RedInput") {
    field.stringValue = ""
    let r = action("fill", [inputRef, "filled"])
    record("S2.3", "fill NSTextField", r.0 == 0 && field.stringValue == "filled", "value=\(field.stringValue) CLI=\(r.1)")
} else { record("S2.3", "fill NSTextField", false, "Missing input ref") }
field.stringValue = ""
let textClick = action("click", point(field))
let textType = action("type", ["ab"])
let textKey = action("key", ["backspace"])
record("S2.3", "click/type/key NSTextField", textClick.0 == 0 && textType.0 == 0 && textKey.0 == 0 && field.stringValue == "a",
       "value=\(field.stringValue) keyWindow=\(window.isKeyWindow) responder=\(String(describing: window.firstResponder)) CLI=\([textClick.1, textType.1, textKey.1])")
willing.keys = []; window.events = []
let canvasClick = action("click", point(willing))
let canvasType = action("type", ["xy"])
let canvasKey = action("key", ["return"])
record("S2.3", "click/type/key canvas", canvasClick.0 == 0 && canvasType.0 == 0 && canvasKey.0 == 0 && willing.keys.joined() == "xy\r",
       "keys=\(willing.keys) keyWindow=\(window.isKeyWindow) events=\(window.events) CLI=\([canvasClick.1, canvasType.1, canvasKey.1])")
// Control experiment: even explicitly selecting a first responder must not turn silence into success.
window.makeFirstResponder(willing); willing.keys = []; window.events = []
let selectedType = action("type", ["q"]), selectedKey = action("key", ["return"])
record("S2.3", "selected responder without keyWindow", willing.keys.joined() == "q\r",
       "keys=\(willing.keys) events=\(window.events) CLI=\([selectedType.1, selectedKey.1])")

func png(_ name: String, retina: Bool) {
    if window.isVisible && !window.isMiniaturized && !app.isHidden {
        monitor.disarm(); coverTarget(); monitor.arm()
    }
    let out = scratch.appendingPathComponent("\(name).png")
    let r = run(["screenshot", "--window", String(window.windowNumber), "-o", out.path] + (retina ? ["--retina"] : []), timeout: 4)
    var dimensions = [Int]()
    if let src = CGImageSourceCreateWithURL(out as CFURL, nil), let img = CGImageSourceCreateImageAtIndex(src, 0, nil) {
        dimensions = [img.width, img.height]
    }
    let scale = retina ? 2 : 1
    record(retina ? "S2.4" : "S1.3", name, r.0 == 0 && dimensions == [600 * scale, 440 * scale], "PNG=\(dimensions) CLI=\(r.1)")
}
png("occluded-logical", retina: false)
png("occluded-retina", retina: true)

// S4.1: all pane positions, every direction/amount, all non-target panes checked.
root = content()
var panes: [Pane] = []
func freshPanes() {
    // A fresh native scroll view per case prevents a previous animation from
    // contaminating the next direction/other-pane assertion.
    root = content(); panes = []
    for (x, y) in [(0.0, 216.0), (310.0, 216.0), (0.0, 0.0), (310.0, 0.0)] {
        let p = Pane(frame: NSRect(x: x, y: y, width: 290, height: 190))
        p.hasVerticalScroller = true; p.hasHorizontalScroller = true
        p.documentView = Flipped(frame: NSRect(x: 0, y: 0, width: 8000, height: 8000))
        root.addSubview(p); panes.append(p)
        p.contentView.scroll(to: NSPoint(x: 3000, y: 3000))
    }
}
for target in [0, 3] {
    for direction in ["down", "up", "right", "left"] {
        // 300 is the user request; 400 additionally covers the original plan.
        for amount in [1, 5, 120, 300, 400] {
            freshPanes()
            let before = panes.map { $0.contentView.bounds.origin }
            let p = point(panes[target], at: NSPoint(x: 100, y: 130))
            let r = action("scroll", p + ["--direction", direction, "--amount", String(amount)])
            let after = panes.map { $0.contentView.bounds.origin }
            let horizontal = direction == "right" || direction == "left"
            let sign: CGFloat = direction == "down" || direction == "right" ? 1 : -1
            let delta = NSPoint(x: after[target].x - before[target].x, y: after[target].y - before[target].y)
            let movement = horizontal ? delta.x : delta.y, cross = horizontal ? delta.y : delta.x
            let events = panes[target].wheels
            let legacy = events.reduce(CGFloat(0)) { $0 + (horizontal ? $1.deltaX : $1.deltaY) }
            let delivered = events.reduce(CGFloat(0)) { $0 + (horizontal ? $1.scrollingDeltaX : $1.scrollingDeltaY) }
            let phases = events.map { $0.phase.rawValue }
            let other = panes.indices.filter { $0 != target }.allSatisfy { after[$0] == before[$0] && panes[$0].wheels.isEmpty }
            let precise = !events.isEmpty && events.allSatisfy(\.hasPreciseScrollingDeltas)
            let gesture = events.first?.phase == .began && events.last?.phase == .ended && events.dropFirst().dropLast().allSatisfy { $0.phase == .changed }
            let coords = events.allSatisfy { abs($0.locationInWindow.x - Double(p[0])!) < 0.1 && abs(window.frame.height - $0.locationInWindow.y - Double(p[1])!) < 0.1 }
            record("S4.1", "pane\(target) \(direction) \(amount)", r.0 == 0 && other && precise && gesture && coords && movement * sign > 0 && abs(cross) < 0.5 && abs(delivered + sign * CGFloat(amount)) < 0.01,
                   "request=\(p) move=\(delta) legacyDelta=\(legacy) delivered=\(delivered) phases=\(phases) precise=\(precise) exactCoords=\(coords) fields=\(panes[target].fields) othersStill=\(other) allMoves=\(zip(before,after).map { NSPoint(x: $1.x-$0.x,y: $1.y-$0.y) }) CLI=\(r.1)")
        }
    }
}
// S4.2: GPUI-equivalent consumers in opposite asymmetric quadrants.
root = content()
let gpuiTop = Canvas(frame: NSRect(x: 20, y: 260, width: 210, height: 120))
let gpuiBottom = Canvas(frame: NSRect(x: 350, y: 20, width: 220, height: 150))
root.addSubview(gpuiTop); root.addSubview(gpuiBottom)
for (name, c, other) in [("top", gpuiTop, gpuiBottom), ("bottom", gpuiBottom, gpuiTop)] {
    for direction in ["down", "up", "right", "left"] {
        c.wheels = []; other.wheels = []; window.events = []
        let p = point(c, at: NSPoint(x: 65, y: 55))
        let r = action("scroll", p + ["--direction", direction, "--amount", "120"])
        let dx = c.wheels.reduce(0.0) { $0 + ($1["dx"] as! Double) }, dy = c.wheels.reduce(0.0) { $0 + ($1["dy"] as! Double) }
        let expectedX = direction == "right" ? -120.0 : direction == "left" ? 120.0 : 0
        let expectedY = direction == "down" ? -120.0 : direction == "up" ? 120.0 : 0
        let coords = c.wheels.allSatisfy { abs(($0["x"] as! Double) - Double(p[0])!) < 0.1 && abs(($0["y"] as! Double) - Double(p[1])!) < 0.1 }
        let precise = c.wheels.allSatisfy { $0["precise"] as? Bool == true }
        let phases = c.wheels.compactMap { $0["phase"] as? UInt }
        let gesture = phases.first == NSEvent.Phase.began.rawValue && phases.last == NSEvent.Phase.ended.rawValue && phases.dropFirst().dropLast().allSatisfy { $0 == NSEvent.Phase.changed.rawValue }
        record("S4.2", "GPUI \(name) \(direction)", r.0 == 0 && !c.wheels.isEmpty && other.wheels.isEmpty && coords && precise && gesture && dx == expectedX && dy == expectedY,
               "request=\(p) delta=\(dx),\(dy) consumed=\(c.wheels) other=\(other.wheels.count) rawWindowEvents=\(window.events) CLI=\(r.1)")
    }
}

// S1.2: real lifecycle transitions, verified preconditions, explicit error required.
root = content()
let stateCanvas = FirstMouseCanvas(frame: NSRect(x: 0, y: 0, width: 600, height: 410))
root.addSubview(stateCanvas)
for state in ["minimized", "hidden", "offscreen"] {
    monitor.disarm()
    if state == "minimized" { window.miniaturize(nil) }
    if state == "hidden" { app.hide(nil) }
    if state == "offscreen" { window.orderOut(nil) }
    pump(0.24)
    let established = state == "minimized" ? window.isMiniaturized : state == "hidden" ? app.isHidden : !window.isVisible
    let listing = run(["windows", "--app", ProcessInfo.processInfo.processName])
    record("S1.2", "\(state) classification", established && listing.1.contains("[\(state)]"),
           "established=\(established) visible=\(window.isVisible) mini=\(window.isMiniaturized) hidden=\(app.isHidden) CLI=\(listing.1)")
    for (command, rest) in [("click", ["90", "90"]), ("scroll", ["90", "90", "--direction", "down", "--amount", "5"]), ("key", ["return"]), ("type", ["z"])] {
        stateCanvas.downs = 0; stateCanvas.wheels = []; stateCanvas.keys = []; window.events = []
        let r = action(command, rest)
        let explicit = ["window_not_visible", "window_minimized", "app_hidden", "window_offscreen", "window_not_found"].contains { r.1.contains($0) }
        record("S1.2", "\(state) \(command)", established && r.0 != 0 && explicit,
               "received clicks=\(stateCanvas.downs) scroll=\(stateCanvas.wheels.count) keys=\(stateCanvas.keys) rawEvents=\(window.events) CLI=\(r.1)")
    }
    if state == "offscreen" { png("offscreen-retina", retina: true) }
    let show = run(["show", "--window", String(window.windowNumber)])
    record("S1.2", "\(state) controller show", show.0 == 0 && window.isVisible && !window.isMiniaturized && !app.isHidden, show.1)
    coverTarget(); monitor.arm()
    stateCanvas.downs = 0
    let r = action("click", ["90", "90"])
    record("S1.2", "\(state) fixture-restored click", r.0 == 0 && stateCanvas.downs == 1, "clicks=\(stateCanvas.downs) CLI=\(r.1)")
}

// S1.1: genuinely windowless helper, then a separate closed-to-tray fixture.
let trayPath = scratch.appendingPathComponent("TukaRedTray")
try FileManager.default.copyItem(at: URL(fileURLWithPath: args[0]), to: trayPath)
let tray = Process(), trayReady = Pipe()
tray.executableURL = trayPath; tray.arguments = ["--tray-only"]
tray.standardOutput = trayReady; tray.standardError = FileHandle.nullDevice
children.append(tray); try tray.run()
let ready = trayReady.fileHandleForReading.availableData
pump(0.04)
let pureTrayListing = run(["windows", "--app", "TukaRedTray"])
record("S1.1", "zero-normal-window tray discovery", tray.isRunning && pureTrayListing.1.contains("pid=\(tray.processIdentifier)"), pureTrayListing.1)
let pureTrayRestore = run(["show", "--app", "TukaRedTray"])
record("S1.1", "zero-window controller restore", pureTrayRestore.0 == 0, pureTrayRestore.1)
tray.terminate(); tray.waitUntilExit()
// Close ALL fixture normal windows, leave only a real NSStatusItem.
monitor.disarm()
window.close(); cover.close()
statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
statusItem?.button?.title = "T"
statusItem?.button?.target = reopener; statusItem?.button?.action = #selector(Reopener.showWindow)
pump(0.06)
let trayList = run(["windows", "--app", ProcessInfo.processInfo.processName])
record("S1.1", "tray discovery", trayList.1.contains("pid=\(getpid())") && !trayList.1.contains("# 0 windows"), trayList.1)
let show = run(["show", "--app", ProcessInfo.processInfo.processName])
record("S1.1", "controller restore entry", show.0 == 0 && window.isVisible, show.1)
coverTarget(); monitor.arm()
stateCanvas.downs = 0
let restored = action("click", ["90", "90"])
record("S1.1", "fixture reopened operable", restored.0 == 0 && stateCanvas.downs == 1, "clicks=\(stateCanvas.downs) CLI=\(restored.1)")

// S3.2: actual overlay child; stdin is the documented event transport.
let overlay = Process(), overlayInput = Pipe(), overlayOutput = Pipe()
overlay.executableURL = URL(fileURLWithPath: executable)
overlay.arguments = ["overlay", "--idle-timeout", "5"]
overlay.standardInput = overlayInput; overlay.standardOutput = overlayOutput; overlay.standardError = overlayOutput
children.append(overlay)
monitor.disarm()
let overlayBefore = monitor.counts()
monitor.label("overlay startup and events")
do {
    try overlay.run(); pump(0.18)
    for (label, background) in [("click", true), ("click", false), ("scroll", true), ("status", true)] {
        let event: [String: Any] = ["action": label, "background": background, "x": 100, "y": 160, "label": "Tuka RED", "app": "Fixture"]
        var data = try JSONSerialization.data(withJSONObject: event); data.append(10)
        try overlayInput.fileHandleForWriting.write(contentsOf: data)
        pump(0.12)
        record("S3.2", "\(label) background=\(background)", overlay.isRunning && monitor.counts() == overlayBefore,
               "interruptions before=\(overlayBefore) now=\(monitor.counts())")
    }
    try overlayInput.fileHandleForWriting.close()
    let deadline = Date().addingTimeInterval(1)
    while overlay.isRunning && Date() < deadline { pump(0.01) }
    if overlay.isRunning { overlay.terminate() }
} catch { record("S3.2", "overlay process", false, "\(error)") }
let monitoring = monitor.finish()
record("S3.1", "continuous focus/cursor invariants", Array(monitor.counts().prefix(2)) == [0, 0], monitoring)
// Momentary AppKit mouse-down raises are reported, never erased or described as
// zero flicker. Strict restored ordering is asserted separately after EVERY click.
// S1.3 aggregates the seven actual operations while occluded, plus the invariants.
let applicable = results.filter { ["S2.1", "S2.2", "S2.3", "S4.1", "S4.2", "S3.1"].contains($0.scenario) }
record("S1.3", "all occluded operations", applicable.allSatisfy(\.pass), "\(applicable.filter { !$0.pass }.count) failed operation/invariance assertions (see individual records)")
cleanup()
let data = try JSONEncoder().encode(results)
try data.write(to: URL(fileURLWithPath: args[2]), options: .atomic)
print("Completed \(results.count) assertions in \(String(format: "%.2f", ProcessInfo.processInfo.systemUptime - began)) seconds")
exit(results.allSatisfy(\.pass) ? 0 : 1)
