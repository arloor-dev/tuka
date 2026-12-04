// Opt-in UI regression: swift BackgroundClick.swift /absolute/path/to/mac-ctl
// Keep the mouse still. No screenshots, permission prompts, or app activation.
import AppKit
import ApplicationServices
import Darwin

guard CommandLine.arguments.count == 2, AXIsProcessTrusted() else { exit(2) }
class ProbeButton: NSButton {
    var presses = 0
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    // Reproduce a custom control that acknowledges AXPress without acting.
    override func accessibilityPerformPress() -> Bool { true }
    @objc func pressed() { presses += 1 }
}
let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
let window = NSWindow(contentRect: NSRect(x: 300, y: 200, width: 600, height: 400),
                      styleMask: [.titled], backing: .buffered, defer: false)
window.title = "Tuka background click regression"
var buttons: [ProbeButton] = []
for x in [80, 380] {
    let button = ProbeButton(frame: NSRect(x: x, y: 180, width: 140, height: 40))
    button.title = "Target \(x)"
    button.target = button
    button.action = #selector(ProbeButton.pressed)
    window.contentView!.addSubview(button)
    buttons.append(button)
}
window.orderBack(nil)
let focus = NSWorkspace.shared.frontmostApplication?.processIdentifier
let cursor = CGEvent(source: nil)?.location
let command = Process()
command.executableURL = URL(fileURLWithPath: CommandLine.arguments[1])
// Right button; the window's 28-point titlebar is included in relative y.
command.arguments = ["click", "--window", String(window.windowNumber), "450", "228", "--mode", "background"]
var environment = ProcessInfo.processInfo.environment
environment.removeValue(forKey: "TUKA_COMPUTER_OVERLAY_ADDR")
command.environment = environment
let deadline = ProcessInfo.processInfo.systemUptime + 5
var started = false
let timer = Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { _ in
    var failure: String?
    if NSWorkspace.shared.frontmostApplication?.processIdentifier != focus || focus == getpid() {
        failure = "Focus changed during the check."
    }
    if CGEvent(source: nil)?.location != cursor { failure = "Cursor moved during the check." }
    if !started, failure == nil {
        do { try command.run(); started = true }
        catch { failure = "Controller could not start: \(error)" }
    }
    if started, !command.isRunning, failure == nil {
        if command.terminationStatus == 0, buttons[0].presses == 0, buttons[1].presses == 1 {
            print("PASS: exactly one right-button press; left button, focus and cursor unchanged; ineffective AXPress bypassed.")
            exit(0)
        }
        failure = "Expected one right-button press; got \(buttons.map { $0.presses }), exit=\(command.terminationStatus)."
    }
    if ProcessInfo.processInfo.systemUptime > deadline { failure = "Timed out." }
    if let failure {
        fputs("FAIL: \(failure)\n", stderr)
        if started, command.isRunning { command.terminate() }
        exit(1)
    }
}
app.run()
