// AppKit receiver for CrossSpaceProbe. Only this process owns these controls.
import AppKit
import ApplicationServices
import Foundation

func writeJSON(_ value: Any, to url: URL) throws {
    try JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]).write(to: url, options: .atomic)
}

func readJSON(_ url: URL) -> [String: Any] {
    guard let data = try? Data(contentsOf: url),
          let value = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return [:] }
    return value
}

func xy(_ point: CGPoint) -> [Double] { [point.x, point.y] }

func eventRecord(_ event: NSEvent, view: NSView) -> [String: Any] {
    let point = event.locationInWindow
    var record: [String: Any] = [
        "type": event.type.rawValue, "wid": event.windowNumber,
        "windowXY": [point.x, (view.window?.frame.height ?? 0) - point.y],
        "viewXY": xy(view.convert(point, from: nil)),
    ]
    switch event.type {
    case .scrollWheel:
        record["phase"] = event.phase.rawValue
        record["momentum"] = event.momentumPhase.rawValue
        record["delta"] = [event.scrollingDeltaX, event.scrollingDeltaY]
        record["precise"] = event.hasPreciseScrollingDeltas
    case .leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp:
        record["clickCount"] = event.clickCount
    case .keyDown, .keyUp:
        record["keyCode"] = event.keyCode
        record["flags"] = event.modifierFlags.rawValue
        record["characters"] = event.characters ?? ""
    default: break
    }
    return record
}

final class CrossPointerView: NSView {
    let accepts: Bool
    var events: [[String: Any]] = []
    init(frame: NSRect, accepts: Bool) {
        self.accepts = accepts
        super.init(frame: frame)
    }
    required init?(coder: NSCoder) { fatalError() }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { accepts }
    override func mouseDown(with event: NSEvent) { record(event) }
    override func mouseUp(with event: NSEvent) { record(event) }
    override func rightMouseDown(with event: NSEvent) { record(event) }
    override func rightMouseUp(with event: NSEvent) { record(event) }
    private func record(_ event: NSEvent) { events.append(eventRecord(event, view: self)); needsDisplay = true }
    override func draw(_ dirtyRect: NSRect) {
        (events.count.isMultiple(of: 4) ? NSColor.systemBlue : .systemOrange).setFill()
        bounds.fill()
        NSString(string: "First mouse \(accepts) · \(events.count)").draw(at: CGPoint(x: 12, y: 20),
            withAttributes: [.foregroundColor: NSColor.white, .font: NSFont.systemFont(ofSize: 15)])
    }
}

final class CrossConsumerView: NSView {
    var events: [[String: Any]] = []
    var offset = CGPoint.zero
    override func scrollWheel(with event: NSEvent) {
        events.append(eventRecord(event, view: self))
        offset.x += event.scrollingDeltaX
        offset.y += event.scrollingDeltaY
        needsDisplay = true
    }
    override func draw(_ dirtyRect: NSRect) {
        NSColor.systemIndigo.setFill()
        bounds.fill()
        NSString(string: "Consumer \(Int(offset.x)), \(Int(offset.y)) · \(events.count)").draw(at: CGPoint(x: 12, y: 35),
            withAttributes: [.foregroundColor: NSColor.white, .font: NSFont.monospacedSystemFont(ofSize: 16, weight: .regular)])
    }
}

final class CrossScrollView: NSScrollView {
    var events: [[String: Any]] = []
    override func scrollWheel(with event: NSEvent) {
        events.append(eventRecord(event, view: self))
        super.scrollWheel(with: event)
    }
}

final class CrossWindow: NSWindow {
    var keys: [[String: Any]] = []
    var discardKeys = false
    override func sendEvent(_ event: NSEvent) {
        if (event.type == .keyDown || event.type == .keyUp), let contentView {
            keys.append(eventRecord(event, view: contentView))
            if discardKeys { return }
        }
        super.sendEvent(event)
    }
}

final class CrossFixture: NSObject, NSApplicationDelegate, NSTableViewDataSource, NSTableViewDelegate {
    let directory: URL
    let guardWindow: Bool
    let origin: CGPoint
    var window: CrossWindow!
    var cover: NSWindow?
    var timer: Timer?
    var guardMonitor: Any?
    var lastData: Data?
    var textCommits = 0
    var presses = 0
    var checkboxActions = 0
    var command = ""
    let button = NSButton(title: "Press counter", target: nil, action: nil)
    let checkbox = NSButton(checkboxWithTitle: "Cross checkbox", target: nil, action: nil)
    let field = NSTextField(string: "initial")
    let status = NSTextField(labelWithString: "")
    let table = NSTableView()
    let scroll = CrossScrollView()
    let yes = CrossPointerView(frame: NSRect(x: 20, y: 18, width: 160, height: 55), accepts: true)
    let no = CrossPointerView(frame: NSRect(x: 190, y: 18, width: 160, height: 55), accepts: false)
    let consumer = CrossConsumerView(frame: NSRect(x: 385, y: 18, width: 320, height: 85))
    var points: [String: [Double]] = [:]

    init(directory: URL, guardWindow: Bool, origin: CGPoint) {
        self.directory = directory
        self.guardWindow = guardWindow
        self.origin = origin
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        window = CrossWindow(contentRect: NSRect(origin: origin, size: NSSize(width: 725, height: 505)),
                           styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.title = guardWindow ? "Cross Space Key Guard" : "Cross Space AppKit Fixture"
        window.collectionBehavior = guardWindow ? .fullScreenPrimary : .fullScreenNone
        window.discardKeys = guardWindow
        if guardWindow {
            window.contentView = NSView(frame: NSRect(x: 0, y: 0, width: 725, height: 505))
            window.contentView?.addSubview(NSTextField(labelWithString: "Disposable full-screen keyboard sink"))
            guardMonitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp]) { [weak self] event in
                if let self, let content = self.window.contentView {
                    self.window.keys.append(eventRecord(event, view: content))
                }
                return nil
            }
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { self.window.toggleFullScreen(nil) }
        } else {
            configureControls()
            // A normal, nonactivating order call. Do not join all Spaces or request a fullscreen auxiliary window.
            window.orderFrontRegardless()
            let blocker = NSWindow(contentRect: NSRect(x: origin.x + 5, y: origin.y + 4, width: 150, height: 100),
                                   styleMask: [.titled], backing: .buffered, defer: false)
            blocker.isReleasedWhenClosed = false
            blocker.title = "Cross Space Cover"
            blocker.collectionBehavior = .fullScreenNone
            blocker.orderFrontRegardless()
            blocker.order(.above, relativeTo: window.windowNumber)
            cover = blocker
        }
        let timer = Timer(timeInterval: 0.012, repeats: true) { [weak self] _ in self?.tick() }
        self.timer = timer
        RunLoop.main.add(timer, forMode: .common)
        tick()
    }

    private func configureControls() {
        let view = NSView(frame: NSRect(x: 0, y: 0, width: 725, height: 505))
        window.contentView = view
        button.frame = NSRect(x: 20, y: 440, width: 160, height: 32)
        button.target = self
        button.action = #selector(pressed)
        checkbox.target = self
        checkbox.action = #selector(toggled)
        checkbox.frame = NSRect(x: 195, y: 444, width: 170, height: 25)
        field.frame = NSRect(x: 385, y: 442, width: 320, height: 27)
        field.target = self
        field.action = #selector(committed)
        status.frame = NSRect(x: 20, y: 478, width: 685, height: 19)
        status.font = NSFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        button.setAccessibilityIdentifier("probe-button")
        checkbox.setAccessibilityIdentifier("probe-check")
        field.setAccessibilityIdentifier("probe-field")
        status.setAccessibilityIdentifier("probe-status")

        let tableScroll = NSScrollView(frame: NSRect(x: 20, y: 115, width: 330, height: 314))
        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("cross-column"))
        column.title = "AppKit rows"
        column.width = 310
        table.addTableColumn(column)
        table.dataSource = self
        table.delegate = self
        table.rowHeight = 24
        table.allowsEmptySelection = true
        tableScroll.hasVerticalScroller = true
        tableScroll.documentView = table
        tableScroll.borderType = .lineBorder
        table.setAccessibilityIdentifier("probe-table")

        scroll.frame = NSRect(x: 385, y: 115, width: 320, height: 314)
        scroll.hasVerticalScroller = true
        scroll.hasHorizontalScroller = true
        scroll.scrollerStyle = .legacy
        scroll.borderType = .lineBorder
        scroll.setAccessibilityIdentifier("probe-scroll")
        let document = NSView(frame: NSRect(x: 0, y: 0, width: 1100, height: 1200))
        for index in 0..<22 {
            let label = NSTextField(labelWithString: "Scrollable item \(index)   ·   AppKit document")
            label.frame = NSRect(x: 12 + index * 9, y: 1145 - index * 51, width: 330, height: 22)
            document.addSubview(label)
        }
        scroll.documentView = document
        for control in [status, button, checkbox, field, tableScroll, scroll, yes, no, consumer] {
            view.addSubview(control)
        }
        scroll.contentView.scroll(to: CGPoint(x: 110, y: 680))
        scroll.reflectScrolledClipView(scroll.contentView)
        window.initialFirstResponder = field
        for (name, control) in [("button", button), ("field", field), ("check", checkbox),
                                ("table", tableScroll), ("native", scroll), ("yes", yes), ("no", no), ("consumer", consumer)] {
            let rect = control.convert(control.bounds, to: nil)
            points[name] = [rect.midX, window.frame.height - rect.midY]
        }
    }

    @objc private func pressed() { presses += 1 }
    @objc private func toggled() { checkboxActions += 1 }
    @objc private func committed() { textCommits += 1 }
    func numberOfRows(in tableView: NSTableView) -> Int { 10 }
    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        NSTextField(labelWithString: "Fixture row \(row)")
    }

    private func tick() {
        let request = readJSON(directory.appendingPathComponent("command.json"))
        if let token = request["token"] as? String, command != token {
            command = token
            switch request["action"] as? String {
            case "regular": NSApp.setActivationPolicy(.regular)
            case "activate":
                window.makeKeyAndOrderFront(nil)
                NSApp.activate(ignoringOtherApps: true)
            case "order-cover": cover?.order(.above, relativeTo: window.windowNumber)
            case "minimize": window.miniaturize(nil)
            case "hide": NSApp.hide(nil)
            case "field":
                window.makeFirstResponder(field)
                (window.firstResponder as? NSTextView)?.setSelectedRange(NSRange(location: 0, length: 0))
            default: break
            }
        }
        var state: [String: Any] = [
            "pid": getpid(), "wid": window.windowNumber, "cover": cover?.windowNumber ?? 0,
            "full": window.styleMask.contains(.fullScreen), "active": NSApp.isActive,
            "hidden": NSApp.isHidden, "minimized": window.isMiniaturized,
            "keyWindow": window.isKeyWindow, "keys": window.keys, "command": command, "points": points,
        ]
        if !guardWindow {
            let editor = window.firstResponder as? NSTextView
            let index = table.selectedRow
            let doc = xy(scroll.documentVisibleRect.origin)
            let summary = "Press \(presses)  Check \(checkbox.state.rawValue)  Row \(index)  Scroll \(Int(doc[0])),\(Int(doc[1]))"
            if status.stringValue != summary { status.stringValue = summary }
            state.merge([
                "button": presses, "check": checkbox.state.rawValue, "checkboxActions": checkboxActions, "text": field.stringValue,
                "editor": editor?.string ?? "", "hasEditor": editor != nil,
                "selection": editor.map { [$0.selectedRange().location, $0.selectedRange().length] } ?? [],
                "commits": textCommits, "row": index, "documentXY": doc,
                "scrollFrame": [scroll.documentVisibleRect.width, scroll.documentVisibleRect.height],
                "nativeEvents": scroll.events, "consumerEvents": consumer.events, "offset": xy(consumer.offset),
                "yesEvents": yes.events, "noEvents": no.events, "status": summary,
            ]) { _, new in new }
        }
        let url = directory.appendingPathComponent("state.json")
        if let data = try? JSONSerialization.data(withJSONObject: state, options: [.sortedKeys]), data != lastData {
            try? data.write(to: url, options: .atomic)
            lastData = data
        }
    }
}
