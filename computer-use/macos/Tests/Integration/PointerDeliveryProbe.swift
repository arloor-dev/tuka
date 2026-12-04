// Empirical AppKit first-mouse / ordering diagnostics. Only touches its own windows.
// Command and click-count variants are deliberately NOT production workarounds.
import AppKit
import ApplicationServices
import Darwin
let args = CommandLine.arguments
let handle = UnsafeMutableRawPointer(bitPattern: -2)
if args.count > 1 {
    let pid = Int32(args[1])!, wid = UInt32(args[2])!, cover = UInt32(args[3])!
    let x = Double(args[4])!, y = Double(args[5])!, variant = args[6]
    let local = unsafeBitCast(dlsym(handle, "CGEventSetWindowLocation")!, to: (@convention(c) (CGEvent, Double, Double) -> Void).self)
    let connection = unsafeBitCast(dlsym(handle, "SLSMainConnectionID")!, to: (@convention(c) () -> Int32).self)()
    if variant == "tags" {
        let set = unsafeBitCast(dlsym(handle, "SLSSetWindowTags")!, to: (@convention(c) (Int32, UInt32, UnsafePointer<UInt32>, Int32) -> Int32).self)
        var tags: [UInt32] = [(1 << 19) | (1 << 20) | (1 << 21) | (1 << 16), 0]
        print("tags status=\(set(connection, wid, &tags, 64))")
    }
    if variant == "SLSOrderWindow" || variant == "CGSOrderWindow" {
        let order = unsafeBitCast(dlsym(handle, variant)!, to: (@convention(c) (Int32, UInt32, Int32, UInt32) -> Int32).self)
        print("\(variant) status=\(order(connection, wid, -1, cover))")
    }
    var coverAX: AXUIElement?
    if variant == "AXRaiseCover" {
        let application = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(application, 0.1)
        var value: CFTypeRef?
        _ = AXUIElementCopyAttributeValue(application, kAXWindowsAttribute as CFString, &value)
        let getID = unsafeBitCast(dlsym(handle, "_AXUIElementGetWindow")!, to: (@convention(c) (AXUIElement, UnsafeMutablePointer<UInt32>) -> Int32).self)
        print("AX windows=\((value as? [AXUIElement])?.count ?? 0)")
        coverAX = (value as? [AXUIElement])?.first { element in
            var id: UInt32 = 0
            if getID(element, &id) == 0 && id == cover { return true }
            var title: CFTypeRef?
            return AXUIElementCopyAttributeValue(element, kAXTitleAttribute as CFString, &title) == .success && (title as? String) == "Pointer probe cover"
        }
    }
    if variant == "AXRaiseCover", coverAX == nil { print("AXRaiseCover unavailable: provider did not expose the cover AXWindow") }
    let source = CGEventSource(stateID: .privateState)!
    for type in [CGEventType.mouseMoved, .leftMouseDown, .leftMouseUp] {
        let event = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: CGPoint(x: x + 50, y: y + 50), mouseButton: .left)!
        event.flags = variant == "command" ? .maskCommand : variant == "noncoalesced" ? .maskNonCoalesced : []
        event.setIntegerValueField(CGEventField(rawValue: 51)!, value: Int64(wid)); local(event, 50, 50)
        event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(wid))
        event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(wid))
        event.setIntegerValueField(.mouseEventNumber, value: Int64(getpid()))
        event.setIntegerValueField(.mouseEventClickState, value: variant == "click2" ? 2 : 1)
        if variant == "subtype3" { event.setIntegerValueField(.mouseEventSubtype, value: 3) }
        if variant == "instant" { event.setIntegerValueField(.mouseEventInstantMouser, value: 1) }
        event.postToPid(pid)
        if let coverAX { print("AXRaiseCover status=\(AXUIElementPerformAction(coverAX, kAXRaiseAction as CFString).rawValue)") }
        usleep(40_000)
    }
    exit(0)
}
final class View: NSView {
    var downs = 0, willing = false
    var flags: [UInt] = [], counts: [Int] = []
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { willing }
    override func mouseDown(with event: NSEvent) { downs += 1; flags.append(event.modifierFlags.rawValue); counts.append(event.clickCount) }
}
let app = NSApplication.shared
app.setActivationPolicy(.prohibited); app.finishLaunching()
let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
let cursor = CGEvent(source: nil)!.location
func pump() {
    if let event = app.nextEvent(matching: .any, until: Date().addingTimeInterval(0.001), inMode: .default, dequeue: true) { app.sendEvent(event) }
    RunLoop.current.run(until: Date().addingTimeInterval(0.001))
}
for willing in [false, true] {
    for variant in ["plain", "subtype3", "instant", "noncoalesced", "click2", "command", "tags", "SLSOrderWindow", "CGSOrderWindow", "AXRaiseCover"] {
        let window = NSWindow(contentRect: NSRect(x: 100, y: 100, width: 200, height: 200), styleMask: .titled, backing: .buffered, defer: false)
        let view = View(frame: NSRect(x: 0, y: 0, width: 200, height: 200)); view.willing = willing; window.contentView = view
        let cover = NSWindow(contentRect: window.frame, styleMask: .titled, backing: .buffered, defer: false)
        cover.title = "Pointer probe cover"; cover.backgroundColor = .black; cover.isOpaque = true
        window.orderBack(nil); cover.order(.above, relativeTo: window.windowNumber)
        let settle = Date().addingTimeInterval(0.04); while Date() < settle { pump() }
        let raw = CGWindowListCopyWindowInfo(.optionAll, 0) as! [[String: Any]]
        let rect = raw.first { ($0[kCGWindowNumber as String] as? Int) == window.windowNumber }![kCGWindowBounds as String] as! [String: Double]
        let child = Process(); child.executableURL = URL(fileURLWithPath: args[0])
        child.arguments = [String(getpid()), String(window.windowNumber), String(cover.windowNumber), String(rect["X"]!), String(rect["Y"]!), variant]
        try child.run()
        var raised = false
        let deadline = Date().addingTimeInterval(2)
        while child.isRunning && Date() < deadline {
            pump()
            let ids = (CGWindowListCopyWindowInfo(.optionOnScreenOnly, 0) as! [[String: Any]]).compactMap { $0[kCGWindowNumber as String] as? Int }
            if let a = ids.firstIndex(of: window.windowNumber), let b = ids.firstIndex(of: cover.windowNumber), a < b { raised = true }
        }
        if child.isRunning { child.terminate() }
        child.waitUntilExit()
        print("willing=\(willing) variant=\(variant) downs=\(view.downs) counts=\(view.counts) flags=\(view.flags) raised=\(raised)")
        window.orderOut(nil); cover.orderOut(nil)
    }
}
print("frontUnchanged=\(front == NSWorkspace.shared.frontmostApplication?.processIdentifier) cursorUnchanged=\(cursor == CGEvent(source: nil)!.location)")
