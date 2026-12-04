// Diagnostic: identical events delivered directly to AppKit or through postToPid.
// No system preferences, global event taps, physical input or app activation.
import AppKit
import CoreGraphics
import Darwin

let arguments = CommandLine.arguments
let local = unsafeBitCast(dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGEventSetWindowLocation")!,
                         to: (@convention(c) (CGEvent, Double, Double) -> Void).self)
func gesture(_ amount: Int, variant: String, wid: Int, x: Double, y: Double) -> [CGEvent] {
    let steps = min(6, amount)
    return (0..<(steps + 2)).map { index in
        let delta = (1...steps).contains(index) ? -Int32(amount * index / steps - amount * (index - 1) / steps) : 0
        let event = CGEvent(scrollWheelEvent2Source: CGEventSource(stateID: .privateState), units: .pixel,
                            wheelCount: 2, wheel1: delta, wheel2: 0, wheel3: 0)!
        if variant == "lineZero" || variant == "bothZero" { event.setIntegerValueField(.scrollWheelEventDeltaAxis1, value: 0) }
        if variant == "fixedZero" || variant == "bothZero" { event.setDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1, value: 0) }
        if variant != "default" { event.setIntegerValueField(.scrollWheelEventPointDeltaAxis1, value: Int64(delta)) }
        event.flags = []
        event.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
        event.setIntegerValueField(.scrollWheelEventScrollPhase, value: index == 0 ? 1 : index == steps + 1 ? 4 : 2)
        event.setIntegerValueField(.scrollWheelEventMomentumPhase, value: 0)
        event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(wid))
        event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(wid))
        event.setIntegerValueField(CGEventField(rawValue: 51)!, value: Int64(wid))
        event.location = CGPoint(x: x + 100, y: y + 100)
        local(event, 100, 100)
        return event
    }
}
if arguments.count > 1 {
    let pid = Int32(arguments[1])!, wid = Int(arguments[2])!, amount = Int(arguments[3])!
    for event in gesture(amount, variant: arguments[4], wid: wid, x: Double(arguments[5])!, y: Double(arguments[6])!) {
        event.timestamp = DispatchTime.now().uptimeNanoseconds
        event.postToPid(pid)
        usleep(22_000)
    }
    exit(0)
}
class Flipped: NSView { override var isFlipped: Bool { true } }
class Pane: NSScrollView {
    var events: [NSEvent] = []
    override func scrollWheel(with event: NSEvent) { events.append(event); super.scrollWheel(with: event) }
}
let app = NSApplication.shared
app.setActivationPolicy(.prohibited); app.finishLaunching()
func pump(_ seconds: Double) {
    let deadline = Date().addingTimeInterval(seconds)
    repeat {
        if let event = app.nextEvent(matching: .any, until: Date().addingTimeInterval(0.001), inMode: .default, dequeue: true) { app.sendEvent(event) }
        RunLoop.current.run(until: Date().addingTimeInterval(0.001))
    } while Date() < deadline
}
let window = NSWindow(contentRect: NSRect(x: 100, y: 100, width: 300, height: 250), styleMask: .titled, backing: .buffered, defer: false)
let cover = NSWindow(contentRect: window.frame, styleMask: .borderless, backing: .buffered, defer: false)
cover.backgroundColor = .black; cover.isOpaque = true
window.orderBack(nil); cover.order(.above, relativeTo: window.windowNumber)
defer { window.orderOut(nil); cover.orderOut(nil) }
let raw = CGWindowListCopyWindowInfo(.optionAll, 0) as! [[String: Any]]
let bounds = raw.first { ($0[kCGWindowNumber as String] as? Int) == window.windowNumber }![kCGWindowBounds as String] as! [String: Double]
for delivery in ["direct", "pid"] {
    for variant in ["default", "lineZero", "fixedZero", "bothZero"] {
        for amount in [1, 300] {
            let pane = Pane(frame: NSRect(x: 0, y: 0, width: 300, height: 250))
            pane.documentView = Flipped(frame: NSRect(x: 0, y: 0, width: 8000, height: 8000))
            window.contentView = pane
            pump(0.03)
            pane.contentView.scroll(to: NSPoint(x: 3000, y: 3000))
            pump(0.03)
            let before = pane.contentView.bounds.origin
            if delivery == "direct" {
                for event in gesture(amount, variant: variant, wid: window.windowNumber, x: bounds["X"]!, y: bounds["Y"]!) {
                    event.timestamp = DispatchTime.now().uptimeNanoseconds
                    app.sendEvent(NSEvent(cgEvent: event)!)
                    pump(0.022)
                }
            } else {
                let child = Process()
                child.executableURL = URL(fileURLWithPath: arguments[0])
                child.arguments = [String(getpid()), String(window.windowNumber), String(amount), variant, String(bounds["X"]!), String(bounds["Y"]!)]
                try child.run()
                let deadline = Date().addingTimeInterval(2)
                while child.isRunning && Date() < deadline { pump(0.002) }
                if child.isRunning { child.terminate() }
                child.waitUntilExit()
            }
            pump(0.08)
            let received = pane.events.reduce(0.0) { $0 + $1.scrollingDeltaY }
            let fields = pane.events.filter { $0.scrollingDeltaY != 0 }.map { event -> String in
                let cg = event.cgEvent!
                return "line=\(cg.getIntegerValueField(.scrollWheelEventDeltaAxis1)),fixed=\(cg.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1)),point=\(cg.getIntegerValueField(.scrollWheelEventPointDeltaAxis1)),count=\(cg.getIntegerValueField(.scrollWheelEventScrollCount))"
            }
            print("\(delivery) \(variant) amount=\(amount) received=\(received) move=\(pane.contentView.bounds.origin.y - before.y) fields=\(fields)")
        }
    }
}
