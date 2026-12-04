// Opt-in UI regression check. No screenshots, permission prompts, or activation.
// Keep the mouse still while it runs (about 6 seconds).
// swift BackgroundScroll.swift /absolute/path/to/mac-ctl
import AppKit
import ApplicationServices
import Darwin

guard CommandLine.arguments.count == 2, AXIsProcessTrusted() else {
    fputs("Usage: swift BackgroundScroll.swift /path/to/mac-ctl (Accessibility required)\n", stderr)
    exit(2)
}
let executable = URL(fileURLWithPath: CommandLine.arguments[1])
let app = NSApplication.shared
// AppKit otherwise activates an accessory CLI when its event loop starts.
app.setActivationPolicy(.prohibited)
let window = NSWindow(
    contentRect: NSRect(x: 300, y: 200, width: 600, height: 400),
    styleMask: [.titled], backing: .buffered, defer: false
)
window.title = "Tuka background scroll regression"
let container = NSView(frame: NSRect(x: 0, y: 0, width: 600, height: 400))
window.contentView = container
final class Content: NSView {
    override var isFlipped: Bool { true }
}
final class ScrollPane: NSScrollView {
    var phases: [NSEvent.Phase] = []
    var delta = NSPoint.zero
    var timestamps: [TimeInterval] = []
    override func scrollWheel(with event: NSEvent) {
        phases.append(event.phase)
        timestamps.append(event.timestamp)
        delta.x += event.scrollingDeltaX
        delta.y += event.scrollingDeltaY
        super.scrollWheel(with: event)
    }
}
var panes: [ScrollPane] = []
for x in [0, 300] {
    let pane = ScrollPane(frame: NSRect(x: x, y: 0, width: 300, height: 400))
    pane.hasVerticalScroller = true
    pane.hasHorizontalScroller = true
    pane.documentView = Content(frame: NSRect(x: 0, y: 0, width: 4000, height: 4000))
    container.addSubview(pane)
    pane.contentView.scroll(to: NSPoint(x: 1800, y: 1800))
    panes.append(pane)
}
window.orderBack(nil)
let windowNumber = window.windowNumber
let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
let cursor = CGEvent(source: nil)?.location
let initial = panes.map { $0.contentView.bounds.origin }
let directions = ["down", "up", "right", "left", "down", "up"]
let amounts = [120, 120, 125, 125, 1, 1]
var previous = initial[1]
var step = 0
var process: Process?
var started: TimeInterval = 0
var failure: String?
let deadline = ProcessInfo.processInfo.systemUptime + 12

@MainActor func send() {
    panes[1].phases.removeAll()
    panes[1].delta = .zero
    panes[1].timestamps.removeAll()
    let command = Process()
    command.executableURL = executable
    // Right pane, well away from its scrollbar and either title bar.
    command.arguments = ["scroll", "--window", String(windowNumber),
                         "450", "220", "--direction", directions[step], "--amount", String(amounts[step]), "--mode", "background"]
    var environment = ProcessInfo.processInfo.environment
    environment.removeValue(forKey: "TUKA_COMPUTER_OVERLAY_ADDR")
    command.environment = environment
    do {
        try command.run()
        process = command
        started = ProcessInfo.processInfo.systemUptime
    } catch {
        failure = "Could not run controller: \(error)"
    }
}

let timer = Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { timer in
    MainActor.assumeIsolated {
        if ProcessInfo.processInfo.systemUptime > deadline {
            failure = "Timed out waiting for scroll delivery."
        }
        if NSWorkspace.shared.frontmostApplication?.processIdentifier != front || front == getpid() {
            failure = "Focus changed during the check; rerun without interacting with the desktop."
        }
        if CGEvent(source: nil)?.location != cursor {
            failure = "Cursor moved during the check; rerun with the mouse still."
        }
        if failure == nil, process == nil {
            send()
        } else if let command = process, !command.isRunning {
            if command.terminationStatus != 0 {
                failure = "Controller exited with \(command.terminationStatus)."
            } else if ProcessInfo.processInfo.systemUptime - started > 0.8 {
                let positions = panes.map { $0.contentView.bounds.origin }
                let actual = positions[1]
                let direction = directions[step]
                let horizontal = direction == "left" || direction == "right"
                let sign: CGFloat = direction == "down" || direction == "right" ? 1 : -1
                let movement = horizontal ? actual.x - previous.x : actual.y - previous.y
                let otherMovement = horizontal ? actual.y - previous.y : actual.x - previous.x
                let delta = panes[1].delta
                let delivered = horizontal ? delta.x : delta.y
                let phases = panes[1].phases
                let timestamps = panes[1].timestamps
                if positions[0] != initial[0] || !panes[0].phases.isEmpty {
                    failure = "Scroll reached the wrong pane."
                } else if movement * sign <= 0 || abs(otherMovement) > 0.5 {
                    failure = "\(direction) \(amounts[step]): wrong movement \(previous) → \(actual); delivered=\(delta)."
                } else if abs(delivered + sign * CGFloat(amounts[step])) > 0.01 {
                    failure = "Expected signed delta \(-sign * CGFloat(amounts[step])), received \(delivered)."
                } else if !zip(timestamps, timestamps.dropFirst()).allSatisfy({ $1 - $0 >= 0.01 }) {
                    failure = "Gesture timestamps do not reflect delivery intervals: \(timestamps)."
                } else if phases.first != .began || phases.last != .ended || !phases.dropFirst().dropLast().allSatisfy({ $0 == .changed }) {
                    failure = "Incomplete gesture received: \(phases.map { $0.rawValue })."
                } else {
                    print("PASS: \(directions[step]) \(amounts[step]) → \(actual); received delta=\(delta), complete gesture.")
                    previous = actual
                    step += 1
                    if step == directions.count {
                        print("PASS: all four directions, remainder and one-pixel movement; left pane, focus and cursor unchanged.")
                        timer.invalidate()
                        window.orderOut(nil)
                        exit(0)
                    }
                    send()
                }
            }
        }
        if let failure {
            fputs("FAIL: \(failure)\n", stderr)
            if let process, process.isRunning { process.terminate() }
            timer.invalidate()
            window.orderOut(nil)
            exit(1)
        }
    }
}
app.run()
