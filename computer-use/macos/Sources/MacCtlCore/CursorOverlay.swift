import AppKit
import CoreGraphics
import Darwin
import Foundation
import QuartzCore

public struct OverlayEvent: Codable, Equatable, Sendable {
    public var action: String
    public var x: Double?
    public var y: Double?
    public var rect: RectDTO?
    public var app: String?
    public var label: String?
    public var background: Bool

    public init(
        action: String,
        x: Double? = nil,
        y: Double? = nil,
        rect: RectDTO? = nil,
        app: String? = nil,
        label: String? = nil,
        background: Bool = false
    ) {
        self.action = action
        self.x = x
        self.y = y
        self.rect = rect
        self.app = app
        self.label = label
        self.background = background
    }
}

public enum CursorOverlayClient {
    public static let envKey = "TUKA_COMPUTER_OVERLAY_ADDR"

    public static func configuredAddress(
        env: [String: String] = ProcessInfo.processInfo.environment
    ) -> String? {
        guard let raw = env[envKey]?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty
        else { return nil }
        return raw
    }

    public static func parseLoopbackEndpoint(_ raw: String) -> (host: String, port: UInt16)? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let colon = trimmed.lastIndex(of: ":") else { return nil }
        let host = String(trimmed[..<colon])
        let portStr = String(trimmed[trimmed.index(after: colon)...])
        guard let port = UInt16(portStr), port > 0 else { return nil }
        guard host == "127.0.0.1" || host == "localhost" else { return nil }
        return ("127.0.0.1", port)
    }

    /// Checks whether `window` is visibly exposed at logical screen point `(absX, absY)`
    /// (i.e. on-screen and not occluded by another normal-layer window in front of it).
    public static func isPointVisibleInWindow(
        window: WindowInfo,
        absX: Double,
        absY: Double
    ) -> Bool {
        guard window.isOnScreen else { return false }
        guard let rawList = CGWindowListCopyWindowInfo(
            [.optionOnScreenOnly, .excludeDesktopElements],
            kCGNullWindowID
        ) as? [[String: Any]] else {
            return window.isFrontmost
        }

        let pt = CGPoint(x: absX, y: absY)
        for entry in rawList {
            let layer = entry[kCGWindowLayer as String] as? Int ?? 0
            if layer != 0 { continue }
            if let alpha = entry[kCGWindowAlpha as String] as? Double, alpha <= 0.01 { continue }
            guard let wid = entry[kCGWindowNumber as String] as? UInt32 else { continue }
            if wid == window.windowId {
                return true
            }
            if let boundsDict = entry[kCGWindowBounds as String] as? [String: Any],
               let x = boundsDict["X"] as? Double,
               let y = boundsDict["Y"] as? Double,
               let w = boundsDict["Width"] as? Double,
               let h = boundsDict["Height"] as? Double
            {
                let rect = CGRect(x: x, y: y, width: w, height: h)
                if rect.contains(pt) {
                    return false
                }
            }
        }
        return false
    }

    public static func notify(_ event: OverlayEvent, leadMs: Int = 0) {
        guard let addr = configuredAddress(),
              let endpoint = parseLoopbackEndpoint(addr)
        else { return }
        guard let payload = try? JSONEncoder().encode(event) else { return }

        sendUDP(payload: payload, host: endpoint.host, port: endpoint.port)
        if leadMs > 0 {
            usleep(useconds_t(leadMs * 1000))
        }
    }

    public static func notifyClick(
        window: WindowInfo,
        rx: Double,
        ry: Double,
        targetRect: RectDTO? = nil,
        rightButton: Bool = false,
        doubleClick: Bool = false
    ) {
        guard configuredAddress() != nil else { return }
        let absX = window.bounds.x + rx
        let absY = window.bounds.y + ry
        let visible = isPointVisibleInWindow(window: window, absX: absX, absY: absY)
        let action = rightButton ? "right_click" : (doubleClick ? "double_click" : "click")
        let label = rightButton ? "右键" : (doubleClick ? "双击" : "点击")
        let absRect = targetRect.map {
            RectDTO(x: window.bounds.x + $0.x, y: window.bounds.y + $0.y, w: $0.w, h: $0.h)
        }
        notify(
            OverlayEvent(
                action: action,
                x: absX,
                y: absY,
                rect: absRect,
                app: window.appName,
                label: label,
                background: !visible
            ),
            leadMs: visible ? 110 : 0
        )
    }

    public static func notifyFill(
        window: WindowInfo,
        rx: Double,
        ry: Double,
        targetRect: RectDTO? = nil
    ) {
        guard configuredAddress() != nil else { return }
        let absX = window.bounds.x + rx
        let absY = window.bounds.y + ry
        let visible = isPointVisibleInWindow(window: window, absX: absX, absY: absY)
        let absRect = targetRect.map {
            RectDTO(x: window.bounds.x + $0.x, y: window.bounds.y + $0.y, w: $0.w, h: $0.h)
        }
        notify(
            OverlayEvent(
                action: "fill",
                x: absX,
                y: absY,
                rect: absRect,
                app: window.appName,
                label: "输入",
                background: !visible
            ),
            leadMs: visible ? 90 : 0
        )
    }

    public static func notifyScroll(
        window: WindowInfo,
        rx: Double,
        ry: Double,
        dx: Int32,
        dy: Int32
    ) {
        guard configuredAddress() != nil else { return }
        let absX = window.bounds.x + rx
        let absY = window.bounds.y + ry
        let visible = isPointVisibleInWindow(window: window, absX: absX, absY: absY)
        let dir: String
        if dy < 0 {
            dir = "向下滚动"
        } else if dy > 0 {
            dir = "向上滚动"
        } else if dx != 0 {
            dir = "横向滚动"
        } else {
            dir = "滚动"
        }
        notify(
            OverlayEvent(
                action: "scroll",
                x: absX,
                y: absY,
                app: window.appName,
                label: dir,
                background: !visible
            ),
            leadMs: visible ? 80 : 0
        )
    }

    public static func notifyKey(window: WindowInfo, combo: String) {
        guard configuredAddress() != nil else { return }
        let cx = window.bounds.x + window.bounds.w / 2.0
        let cy = window.bounds.y + window.bounds.h / 2.0
        let visible = isPointVisibleInWindow(window: window, absX: cx, absY: cy)
        notify(
            OverlayEvent(
                action: "key",
                x: visible ? cx : nil,
                y: visible ? cy : nil,
                app: window.appName,
                label: "按键 \(combo)",
                background: !visible
            ),
            leadMs: 0
        )
    }

    public static func notifyType(window: WindowInfo) {
        guard configuredAddress() != nil else { return }
        let cx = window.bounds.x + window.bounds.w / 2.0
        let cy = window.bounds.y + window.bounds.h / 2.0
        let visible = isPointVisibleInWindow(window: window, absX: cx, absY: cy)
        notify(
            OverlayEvent(
                action: "type",
                x: visible ? cx : nil,
                y: visible ? cy : nil,
                app: window.appName,
                label: "输入文本",
                background: !visible
            ),
            leadMs: 0
        )
    }

    private static func sendUDP(payload: Data, host: String, port: UInt16) {
        let fd = Darwin.socket(AF_INET, SOCK_DGRAM, 0)
        guard fd >= 0 else { return }
        defer { Darwin.close(fd) }

        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = port.bigEndian
        inet_pton(AF_INET, host, &addr.sin_addr)

        payload.withUnsafeBytes { rawBuf in
            guard let base = rawBuf.baseAddress else { return }
            withUnsafePointer(to: &addr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    _ = Darwin.sendto(
                        fd,
                        base,
                        payload.count,
                        0,
                        sa,
                        socklen_t(MemoryLayout<sockaddr_in>.size)
                    )
                }
            }
        }
    }
}

// MARK: - Native Floating Virtual Cursor Overlay Host

private final class OverlayPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

public enum CursorOverlayHost {
    @MainActor
    public static func run(idleTimeoutSeconds: Double = 180.0) {
        let app = NSApplication.shared
        // Accessory/UIElement CLI processes can activate implicitly on app.run().
        // This display-only overlay must never become the user's foreground app.
        app.setActivationPolicy(.prohibited)

        let controller = OverlayWindowController(idleTimeoutSeconds: max(5.0, idleTimeoutSeconds))
        guard let boundPort = controller.startUDPServer() else {
            fputs("error [overlay_bind_failed]: failed to bind loopback UDP socket\n", stderr)
            exit(1)
        }

        controller.setupWindow()
        controller.startStdinWatcher()
        controller.startWatchdog()

        // Emit ready handshake so parent daemon learns the ephemeral loopback port.
        let readyLine = "READY 127.0.0.1:\(boundPort)\n"
        if let data = readyLine.data(using: .utf8) {
            FileHandle.standardOutput.write(data)
            fflush(stdout)
        }

        app.run()
    }
}

@MainActor
private final class OverlayWindowController: NSObject {
    private var panel: NSPanel?
    private var canvas: OverlayCanvasView?
    private var udpFd: Int32 = -1
    private var lastActivity = Date()
    private let idleTimeoutSeconds: Double
    private var watchdogTimer: Timer?
    private var screenObserver: NSObjectProtocol?

    init(idleTimeoutSeconds: Double) {
        self.idleTimeoutSeconds = idleTimeoutSeconds
        super.init()
    }

    func startUDPServer() -> UInt16? {
        let fd = Darwin.socket(AF_INET, SOCK_DGRAM, 0)
        guard fd >= 0 else { return nil }

        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = 0
        inet_pton(AF_INET, "127.0.0.1", &addr.sin_addr)

        let bindRes = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.bind(fd, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard bindRes == 0 else {
            Darwin.close(fd)
            return nil
        }

        var boundAddr = sockaddr_in()
        var addrLen = socklen_t(MemoryLayout<sockaddr_in>.size)
        let nameRes = withUnsafeMutablePointer(to: &boundAddr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.getsockname(fd, sa, &addrLen)
            }
        }
        guard nameRes == 0 else {
            Darwin.close(fd)
            return nil
        }

        let port = UInt16(bigEndian: boundAddr.sin_port)
        self.udpFd = fd

        DispatchQueue.global(qos: .userInteractive).async { [weak self] in
            var buf = [UInt8](repeating: 0, count: 8192)
            while true {
                let n = Darwin.recv(fd, &buf, buf.count, 0)
                if n <= 0 { break }
                let data = Data(buf[0..<n])
                if let event = try? JSONDecoder().decode(OverlayEvent.self, from: data) {
                    DispatchQueue.main.async { [weak self] in
                        self?.handle(event: event)
                    }
                }
            }
        }

        return port
    }

    func setupWindow() {
        let unionFrame = Self.desktopUnionFrame()
        let p = OverlayPanel(
            contentRect: unionFrame,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        p.isOpaque = false
        p.backgroundColor = .clear
        p.hasShadow = false
        p.ignoresMouseEvents = true
        p.hidesOnDeactivate = false
        p.isFloatingPanel = true
        p.becomesKeyOnlyIfNeeded = true
        p.isExcludedFromWindowsMenu = true
        p.level = .screenSaver
        p.sharingType = .none
        p.collectionBehavior = [
            .canJoinAllSpaces,
            .fullScreenAuxiliary,
            .stationary,
            .ignoresCycle,
            .transient,
        ]

        let view = OverlayCanvasView(frame: CGRect(origin: .zero, size: unionFrame.size))
        view.updateDesktopMetrics(unionFrame: unionFrame, primaryHeight: Self.primaryScreenHeight(), primaryVisibleFrame: Self.primaryVisibleFrame())
        p.contentView = view
        p.orderFrontRegardless()

        self.panel = p
        self.canvas = view

        self.screenObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.relayoutForScreens()
            }
        }
    }

    private func relayoutForScreens() {
        let unionFrame = Self.desktopUnionFrame()
        panel?.setFrame(unionFrame, display: false)
        canvas?.frame = CGRect(origin: .zero, size: unionFrame.size)
        canvas?.updateDesktopMetrics(
            unionFrame: unionFrame,
            primaryHeight: Self.primaryScreenHeight(),
            primaryVisibleFrame: Self.primaryVisibleFrame()
        )
    }

    func startStdinWatcher() {
        DispatchQueue.global(qos: .utility).async { [weak self] in
            while let line = readLine(strippingNewline: true) {
                let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
                if trimmed.isEmpty { continue }
                if let data = trimmed.data(using: .utf8),
                   let event = try? JSONDecoder().decode(OverlayEvent.self, from: data)
                {
                    DispatchQueue.main.async { [weak self] in
                        self?.handle(event: event)
                    }
                }
            }
            // Stdin EOF means parent daemon closed the pipe or exited -> terminate cleanly.
            DispatchQueue.main.async { [weak self] in
                self?.shutdown()
            }
        }
    }

    func startWatchdog() {
        watchdogTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                let idle = Date().timeIntervalSince(self.lastActivity)
                if idle >= self.idleTimeoutSeconds {
                    self.shutdown()
                }
            }
        }
    }

    func handle(event: OverlayEvent) {
        lastActivity = Date()
        switch event.action.lowercased() {
        case "quit", "exit":
            shutdown()
        case "hide":
            canvas?.hideAll()
        case "idle":
            canvas?.enterIdle()
        default:
            canvas?.apply(event: event)
        }
    }

    private func shutdown() {
        watchdogTimer?.invalidate()
        watchdogTimer = nil
        if let obs = screenObserver {
            NotificationCenter.default.removeObserver(obs)
            screenObserver = nil
        }
        if udpFd >= 0 {
            Darwin.shutdown(udpFd, SHUT_RDWR)
            Darwin.close(udpFd)
            udpFd = -1
        }
        panel?.orderOut(nil)
        panel = nil
        NSApplication.shared.terminate(nil)
    }

    private static func desktopUnionFrame() -> CGRect {
        let screens = NSScreen.screens
        guard let first = screens.first else {
            return CGRect(x: 0, y: 0, width: 1920, height: 1080)
        }
        return screens.dropFirst().reduce(first.frame) { $0.union($1.frame) }
    }

    private static func primaryScreenHeight() -> CGFloat {
        if let primary = NSScreen.screens.first(where: { $0.frame.origin == .zero }) {
            return primary.frame.height
        }
        return NSScreen.screens.first?.frame.height ?? 1080
    }

    private static func primaryVisibleFrame() -> CGRect {
        if let primary = NSScreen.screens.first(where: { $0.frame.origin == .zero }) {
            return primary.visibleFrame
        }
        return NSScreen.screens.first?.visibleFrame ?? CGRect(x: 0, y: 0, width: 1920, height: 1080)
    }
}

@MainActor
private final class OverlayCanvasView: NSView {
    override var isFlipped: Bool { true }

    private var unionFrame = CGRect(x: 0, y: 0, width: 1920, height: 1080)
    private var primaryHeight: CGFloat = 1080
    private var primaryVisibleFrame = CGRect(x: 0, y: 0, width: 1920, height: 1080)

    private let highlightLayer = CAShapeLayer()
    private let rippleContainer = CALayer()
    private let cursorRoot = CALayer()
    private let haloLayer = CAGradientLayer()
    private let pointerLayer = CAShapeLayer()
    private let pillLayer = CALayer()
    private let pillDotLayer = CALayer()
    private let pillTextLayer = CATextLayer()

    private let bgBadgeLayer = CALayer()
    private let bgDotLayer = CALayer()
    private let bgIconLayer = CAShapeLayer()
    private let bgTextLayer = CATextLayer()

    private var hasCursorPosition = false
    private var currentPoint = CGPoint.zero
    private var idleWorkItem: DispatchWorkItem?
    private var hideCursorWorkItem: DispatchWorkItem?
    private var hideHighlightWorkItem: DispatchWorkItem?
    private var hideBgBadgeWorkItem: DispatchWorkItem?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer = CALayer()
        layer?.backgroundColor = NSColor.clear.cgColor
        setupLayers()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func updateDesktopMetrics(unionFrame: CGRect, primaryHeight: CGFloat, primaryVisibleFrame: CGRect) {
        self.unionFrame = unionFrame
        self.primaryHeight = primaryHeight
        self.primaryVisibleFrame = primaryVisibleFrame
        let scale = NSScreen.main?.backingScaleFactor ?? 2.0
        pillTextLayer.contentsScale = scale
        bgTextLayer.contentsScale = scale
        highlightLayer.contentsScale = scale
        pointerLayer.contentsScale = scale
        bgIconLayer.contentsScale = scale
        positionBackgroundBadge()
    }

    private func setupLayers() {
        guard let root = layer else { return }
        let scale = NSScreen.main?.backingScaleFactor ?? 2.0

        // 1. Target control highlight box
        highlightLayer.fillColor = NSColor(calibratedRed: 0.39, green: 0.40, blue: 0.95, alpha: 0.10).cgColor
        highlightLayer.strokeColor = NSColor(calibratedRed: 0.39, green: 0.40, blue: 0.95, alpha: 0.82).cgColor
        highlightLayer.lineWidth = 1.75
        highlightLayer.shadowColor = NSColor(calibratedRed: 0.39, green: 0.40, blue: 0.95, alpha: 0.5).cgColor
        highlightLayer.shadowRadius = 6
        highlightLayer.shadowOpacity = 0.7
        highlightLayer.shadowOffset = .zero
        highlightLayer.opacity = 0
        highlightLayer.contentsScale = scale
        root.addSublayer(highlightLayer)

        // 2. Ripple container
        rippleContainer.frame = bounds
        root.addSublayer(rippleContainer)

        // 3. Virtual cursor assembly (anchor = tip at (0, 0))
        cursorRoot.bounds = CGRect(x: 0, y: 0, width: 1, height: 1)
        cursorRoot.anchorPoint = .zero
        cursorRoot.opacity = 0
        root.addSublayer(cursorRoot)

        // Soft indigo-violet radial ambient halo
        haloLayer.type = .radial
        haloLayer.frame = CGRect(x: -16, y: -16, width: 32, height: 32)
        haloLayer.cornerRadius = 16
        haloLayer.colors = [
            NSColor(calibratedRed: 0.39, green: 0.40, blue: 0.95, alpha: 0.36).cgColor,
            NSColor(calibratedRed: 0.49, green: 0.23, blue: 0.93, alpha: 0.12).cgColor,
            NSColor(calibratedRed: 0.49, green: 0.23, blue: 0.93, alpha: 0.0).cgColor,
        ]
        haloLayer.locations = [0.0, 0.55, 1.0]
        haloLayer.startPoint = CGPoint(x: 0.5, y: 0.5)
        haloLayer.endPoint = CGPoint(x: 1.0, y: 1.0)
        cursorRoot.addSublayer(haloLayer)

        // Crisp agent pointer arrow matching Tuka's cursor-overlay.js silhouette
        pointerLayer.path = makePointerPath(scale: 1.0)
        pointerLayer.fillColor = NSColor(calibratedRed: 0.31, green: 0.27, blue: 0.90, alpha: 1.0).cgColor
        pointerLayer.strokeColor = NSColor.white.cgColor
        pointerLayer.lineWidth = 1.8
        pointerLayer.lineJoin = .round
        pointerLayer.lineCap = .round
        pointerLayer.shadowColor = NSColor(calibratedRed: 0.06, green: 0.09, blue: 0.16, alpha: 0.55).cgColor
        pointerLayer.shadowOffset = CGSize(width: 0, height: 3)
        pointerLayer.shadowRadius = 5
        pointerLayer.shadowOpacity = 1.0
        pointerLayer.contentsScale = scale
        cursorRoot.addSublayer(pointerLayer)

        // Action pill beside cursor
        pillLayer.backgroundColor = NSColor(calibratedRed: 0.06, green: 0.09, blue: 0.16, alpha: 0.90).cgColor
        pillLayer.borderColor = NSColor(calibratedRed: 0.51, green: 0.55, blue: 0.97, alpha: 0.65).cgColor
        pillLayer.borderWidth = 1.0
        pillLayer.cornerRadius = 11
        pillLayer.shadowColor = NSColor.black.cgColor
        pillLayer.shadowOffset = CGSize(width: 0, height: 4)
        pillLayer.shadowRadius = 10
        pillLayer.shadowOpacity = 0.32
        cursorRoot.addSublayer(pillLayer)

        pillDotLayer.frame = CGRect(x: 8, y: 8, width: 6, height: 6)
        pillDotLayer.cornerRadius = 3
        pillDotLayer.backgroundColor = NSColor(calibratedRed: 0.51, green: 0.55, blue: 0.97, alpha: 1.0).cgColor
        pillDotLayer.shadowColor = NSColor(calibratedRed: 0.51, green: 0.55, blue: 0.97, alpha: 0.95).cgColor
        pillDotLayer.shadowRadius = 4
        pillDotLayer.shadowOpacity = 1.0
        pillDotLayer.shadowOffset = .zero
        pillLayer.addSublayer(pillDotLayer)

        pillTextLayer.font = NSFont.systemFont(ofSize: 11, weight: .semibold)
        pillTextLayer.fontSize = 11
        pillTextLayer.foregroundColor = NSColor(calibratedWhite: 0.98, alpha: 1.0).cgColor
        pillTextLayer.contentsScale = scale
        pillTextLayer.truncationMode = .end
        pillLayer.addSublayer(pillTextLayer)

        // 4. Bottom-right background status badge (Plan A for occluded / offscreen apps)
        bgBadgeLayer.backgroundColor = NSColor(calibratedRed: 0.06, green: 0.09, blue: 0.16, alpha: 0.92).cgColor
        bgBadgeLayer.borderColor = NSColor(calibratedRed: 0.51, green: 0.55, blue: 0.97, alpha: 0.62).cgColor
        bgBadgeLayer.borderWidth = 1.0
        bgBadgeLayer.cornerRadius = 16
        bgBadgeLayer.shadowColor = NSColor.black.cgColor
        bgBadgeLayer.shadowOffset = CGSize(width: 0, height: 6)
        bgBadgeLayer.shadowRadius = 14
        bgBadgeLayer.shadowOpacity = 0.36
        bgBadgeLayer.opacity = 0
        root.addSublayer(bgBadgeLayer)

        bgDotLayer.frame = CGRect(x: 12, y: 12, width: 8, height: 8)
        bgDotLayer.cornerRadius = 4
        bgDotLayer.backgroundColor = NSColor(calibratedRed: 0.20, green: 0.83, blue: 0.60, alpha: 1.0).cgColor
        bgDotLayer.shadowColor = NSColor(calibratedRed: 0.20, green: 0.83, blue: 0.60, alpha: 0.95).cgColor
        bgDotLayer.shadowRadius = 5
        bgDotLayer.shadowOpacity = 1.0
        bgDotLayer.shadowOffset = .zero
        bgBadgeLayer.addSublayer(bgDotLayer)

        bgIconLayer.path = makePointerPath(scale: 0.56)
        bgIconLayer.position = CGPoint(x: 26, y: 9)
        bgIconLayer.fillColor = NSColor.white.cgColor
        bgIconLayer.strokeColor = NSColor(calibratedRed: 0.31, green: 0.27, blue: 0.90, alpha: 1.0).cgColor
        bgIconLayer.lineWidth = 1.0
        bgIconLayer.lineJoin = .round
        bgIconLayer.contentsScale = scale
        bgBadgeLayer.addSublayer(bgIconLayer)

        bgTextLayer.font = NSFont.systemFont(ofSize: 12, weight: .semibold)
        bgTextLayer.fontSize = 12
        bgTextLayer.foregroundColor = NSColor(calibratedWhite: 0.98, alpha: 1.0).cgColor
        bgTextLayer.contentsScale = scale
        bgTextLayer.truncationMode = .end
        bgBadgeLayer.addSublayer(bgTextLayer)

        updatePillText("Tuka")
        updateBackgroundBadgeText("Tuka 后台操作中")
    }

    private func makePointerPath(scale s: CGFloat) -> CGPath {
        // Tip anchored exactly at (0, 0).
        let p = CGMutablePath()
        p.move(to: CGPoint(x: 0, y: 0))
        p.addLine(to: CGPoint(x: 0 * s, y: 19.5 * s))
        p.addLine(to: CGPoint(x: 4.8 * s, y: 15.0 * s))
        p.addLine(to: CGPoint(x: 8.6 * s, y: 22.0 * s))
        p.addLine(to: CGPoint(x: 11.4 * s, y: 20.6 * s))
        p.addLine(to: CGPoint(x: 7.7 * s, y: 13.6 * s))
        p.addLine(to: CGPoint(x: 14.0 * s, y: 13.4 * s))
        p.closeSubpath()
        return p
    }

    private func quartzToViewPoint(qx: Double, qy: Double) -> CGPoint {
        let topQuartz = primaryHeight - unionFrame.maxY
        return CGPoint(
            x: CGFloat(qx) - unionFrame.minX,
            y: CGFloat(qy) - topQuartz
        )
    }

    private func quartzToViewRect(_ r: RectDTO) -> CGRect {
        let origin = quartzToViewPoint(qx: r.x, qy: r.y)
        return CGRect(x: origin.x, y: origin.y, width: CGFloat(r.w), height: CGFloat(r.h))
    }

    func apply(event: OverlayEvent) {
        if event.background {
            showBackgroundBadge(app: event.app, label: event.label ?? defaultLabel(for: event.action))
            hideCursorImmediately()
            return
        }

        // Hide background badge when performing a visible on-screen action.
        hideBackgroundBadge()

        guard let qx = event.x, let qy = event.y else {
            showBackgroundBadge(app: event.app, label: event.label ?? defaultLabel(for: event.action))
            return
        }

        let targetPt = quartzToViewPoint(qx: qx, qy: qy)
        moveCursor(to: targetPt)

        let labelText: String
        if let app = event.app, !app.isEmpty, let lbl = event.label, !lbl.isEmpty {
            labelText = "Tuka · \(lbl)"
        } else if let lbl = event.label, !lbl.isEmpty {
            labelText = "Tuka · \(lbl)"
        } else {
            labelText = "Tuka · \(defaultLabel(for: event.action))"
        }
        updatePillText(labelText)
        layoutPill(forCursorAt: targetPt)

        if let rect = event.rect {
            showHighlight(rect: quartzToViewRect(rect))
        }

        switch event.action.lowercased() {
        case "click":
            playPressAnimation(at: targetPt, doubleRipple: false, accentEmerald: true)
        case "double_click":
            playPressAnimation(at: targetPt, doubleRipple: true, accentEmerald: true)
        case "right_click":
            playPressAnimation(at: targetPt, doubleRipple: false, accentEmerald: false)
        case "fill", "type":
            playRipple(at: targetPt, delay: 0, color: NSColor(calibratedRed: 0.20, green: 0.83, blue: 0.60, alpha: 0.9))
        case "scroll":
            playRipple(at: targetPt, delay: 0, color: NSColor(calibratedRed: 0.39, green: 0.40, blue: 0.95, alpha: 0.85))
        default:
            break
        }

        scheduleCursorAutoFade()
    }

    func enterIdle() {
        CATransaction.begin()
        CATransaction.setAnimationDuration(0.3)
        if cursorRoot.opacity > 0 {
            cursorRoot.opacity = 0.55
        }
        CATransaction.commit()
    }

    func hideAll() {
        idleWorkItem?.cancel()
        hideCursorWorkItem?.cancel()
        hideHighlightWorkItem?.cancel()
        hideBgBadgeWorkItem?.cancel()
        CATransaction.begin()
        CATransaction.setAnimationDuration(0.22)
        cursorRoot.opacity = 0
        highlightLayer.opacity = 0
        bgBadgeLayer.opacity = 0
        CATransaction.commit()
    }

    private func hideCursorImmediately() {
        idleWorkItem?.cancel()
        hideCursorWorkItem?.cancel()
        hideHighlightWorkItem?.cancel()
        CATransaction.begin()
        CATransaction.setAnimationDuration(0.18)
        cursorRoot.opacity = 0
        highlightLayer.opacity = 0
        CATransaction.commit()
    }

    private func moveCursor(to pt: CGPoint) {
        let timing = CAMediaTimingFunction(controlPoints: 0.22, 1.0, 0.36, 1.0)
        if !hasCursorPosition {
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            cursorRoot.position = pt
            CATransaction.commit()

            let fade = CABasicAnimation(keyPath: "opacity")
            fade.fromValue = 0.0
            fade.toValue = 1.0
            fade.duration = 0.16
            cursorRoot.opacity = 1.0
            cursorRoot.add(fade, forKey: "fadeIn")
            hasCursorPosition = true
        } else {
            let from = cursorRoot.presentation()?.position ?? currentPoint
            let move = CABasicAnimation(keyPath: "position")
            move.fromValue = from
            move.toValue = pt
            move.duration = 0.18
            move.timingFunction = timing
            cursorRoot.position = pt
            cursorRoot.add(move, forKey: "glide")

            if cursorRoot.opacity < 0.99 {
                let fade = CABasicAnimation(keyPath: "opacity")
                fade.fromValue = cursorRoot.opacity
                fade.toValue = 1.0
                fade.duration = 0.14
                cursorRoot.opacity = 1.0
                cursorRoot.add(fade, forKey: "wake")
            }
        }
        currentPoint = pt
    }

    private func playPressAnimation(at pt: CGPoint, doubleRipple: Bool, accentEmerald: Bool) {
        let press = CAKeyframeAnimation(keyPath: "transform.scale")
        press.values = [1.0, 0.82, 1.0]
        press.keyTimes = [0.0, 0.45, 1.0]
        press.duration = 0.18
        press.timingFunction = CAMediaTimingFunction(controlPoints: 0.22, 1.0, 0.36, 1.0)
        pointerLayer.add(press, forKey: "pressScale")

        let dotColor = accentEmerald
            ? NSColor(calibratedRed: 0.20, green: 0.83, blue: 0.60, alpha: 1.0).cgColor
            : NSColor(calibratedRed: 0.96, green: 0.62, blue: 0.04, alpha: 1.0).cgColor
        pillDotLayer.backgroundColor = dotColor
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self] in
            self?.pillDotLayer.backgroundColor = NSColor(calibratedRed: 0.51, green: 0.55, blue: 0.97, alpha: 1.0).cgColor
        }

        let ringColor = accentEmerald
            ? NSColor(calibratedRed: 0.39, green: 0.40, blue: 0.95, alpha: 0.95)
            : NSColor(calibratedRed: 0.96, green: 0.62, blue: 0.04, alpha: 0.95)
        playRipple(at: pt, delay: 0.0, color: ringColor)
        if doubleRipple {
            playRipple(at: pt, delay: 0.10, color: NSColor(calibratedRed: 0.49, green: 0.23, blue: 0.93, alpha: 0.90))
        }
    }

    private func playRipple(at pt: CGPoint, delay: CFTimeInterval, color: NSColor) {
        let ring = CAShapeLayer()
        let baseRadius: CGFloat = 9
        ring.bounds = CGRect(x: -baseRadius, y: -baseRadius, width: baseRadius * 2, height: baseRadius * 2)
        ring.position = pt
        ring.path = CGPath(ellipseIn: ring.bounds, transform: nil)
        ring.strokeColor = color.cgColor
        ring.fillColor = color.withAlphaComponent(0.16).cgColor
        ring.lineWidth = 2.0
        ring.opacity = 0
        ring.contentsScale = NSScreen.main?.backingScaleFactor ?? 2.0
        rippleContainer.addSublayer(ring)

        let scaleAnim = CABasicAnimation(keyPath: "transform.scale")
        scaleAnim.fromValue = 0.35
        scaleAnim.toValue = 2.85

        let opacityAnim = CABasicAnimation(keyPath: "opacity")
        opacityAnim.fromValue = 0.95
        opacityAnim.toValue = 0.0

        let group = CAAnimationGroup()
        group.animations = [scaleAnim, opacityAnim]
        group.duration = 0.48
        group.beginTime = CACurrentMediaTime() + delay
        group.timingFunction = CAMediaTimingFunction(controlPoints: 0.16, 1.0, 0.3, 1.0)
        group.fillMode = .forwards
        group.isRemovedOnCompletion = false
        ring.add(group, forKey: "ripple")

        DispatchQueue.main.asyncAfter(deadline: .now() + delay + 0.52) {
            ring.removeFromSuperlayer()
        }
    }

    private func showHighlight(rect: CGRect) {
        hideHighlightWorkItem?.cancel()
        let insetRect = rect.insetBy(dx: -2, dy: -2)
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        highlightLayer.path = CGPath(roundedRect: insetRect, cornerWidth: 6, cornerHeight: 6, transform: nil)
        CATransaction.commit()

        let fade = CABasicAnimation(keyPath: "opacity")
        fade.fromValue = highlightLayer.opacity
        fade.toValue = 1.0
        fade.duration = 0.14
        highlightLayer.opacity = 1.0
        highlightLayer.add(fade, forKey: "hlShow")

        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            CATransaction.begin()
            CATransaction.setAnimationDuration(0.32)
            self.highlightLayer.opacity = 0
            CATransaction.commit()
        }
        hideHighlightWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.65, execute: item)
    }

    private func updatePillText(_ text: String) {
        let clamped = text.count > 30 ? String(text.prefix(29)) + "…" : text
        pillTextLayer.string = clamped
        let attrs: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 11, weight: .semibold)]
        let textW = ceil((clamped as NSString).size(withAttributes: attrs).width)
        let pillW = max(56, textW + 28)
        pillLayer.bounds = CGRect(x: 0, y: 0, width: pillW, height: 22)
        pillLayer.anchorPoint = .zero
        pillTextLayer.frame = CGRect(x: 19, y: 4, width: textW + 4, height: 15)
    }

    private func layoutPill(forCursorAt pt: CGPoint) {
        let pillW = pillLayer.bounds.width
        let flipX = (pt.x + 18 + pillW) > (bounds.width - 12)
        let flipY = (pt.y + 44) > (bounds.height - 12)
        let px: CGFloat = flipX ? -(pillW + 10) : 16
        let py: CGFloat = flipY ? -28 : 20
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        pillLayer.position = CGPoint(x: px, y: py)
        CATransaction.commit()
    }

    private func showBackgroundBadge(app: String?, label: String) {
        hideBgBadgeWorkItem?.cancel()
        let text: String
        if let app, !app.isEmpty {
            text = "Tuka 后台操作 \(app) · \(label)"
        } else {
            text = "Tuka 后台操作 · \(label)"
        }
        updateBackgroundBadgeText(text)
        positionBackgroundBadge()

        CATransaction.begin()
        CATransaction.setAnimationDuration(0.18)
        bgBadgeLayer.opacity = 1.0
        CATransaction.commit()

        let item = DispatchWorkItem { [weak self] in
            self?.hideBackgroundBadge()
        }
        hideBgBadgeWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.8, execute: item)
    }

    private func hideBackgroundBadge() {
        hideBgBadgeWorkItem?.cancel()
        CATransaction.begin()
        CATransaction.setAnimationDuration(0.28)
        bgBadgeLayer.opacity = 0
        CATransaction.commit()
    }

    private func updateBackgroundBadgeText(_ text: String) {
        let clamped = text.count > 44 ? String(text.prefix(43)) + "…" : text
        bgTextLayer.string = clamped
        let attrs: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 12, weight: .semibold)]
        let textW = ceil((clamped as NSString).size(withAttributes: attrs).width)
        let badgeW = max(140, textW + 56)
        bgBadgeLayer.bounds = CGRect(x: 0, y: 0, width: badgeW, height: 32)
        bgBadgeLayer.anchorPoint = .zero
        bgTextLayer.frame = CGRect(x: 42, y: 8, width: textW + 4, height: 17)
    }

    private func positionBackgroundBadge() {
        // Place at bottom-right of primary visible screen (above Dock).
        let rightQuartz = Double(primaryVisibleFrame.maxX)
        let bottomQuartz = Double(primaryHeight - primaryVisibleFrame.minY)
        let bottomRight = quartzToViewPoint(qx: rightQuartz, qy: bottomQuartz)
        let margin: CGFloat = 20
        let x = bottomRight.x - bgBadgeLayer.bounds.width - margin
        let y = bottomRight.y - bgBadgeLayer.bounds.height - margin
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        bgBadgeLayer.position = CGPoint(x: max(12, x), y: max(12, y))
        CATransaction.commit()
    }

    private func scheduleCursorAutoFade() {
        idleWorkItem?.cancel()
        hideCursorWorkItem?.cancel()

        let idleItem = DispatchWorkItem { [weak self] in
            self?.enterIdle()
        }
        idleWorkItem = idleItem
        DispatchQueue.main.asyncAfter(deadline: .now() + 4.0, execute: idleItem)

        let hideItem = DispatchWorkItem { [weak self] in
            guard let self else { return }
            CATransaction.begin()
            CATransaction.setAnimationDuration(0.35)
            self.cursorRoot.opacity = 0
            CATransaction.commit()
        }
        hideCursorWorkItem = hideItem
        DispatchQueue.main.asyncAfter(deadline: .now() + 9.0, execute: hideItem)
    }

    private func defaultLabel(for action: String) -> String {
        switch action.lowercased() {
        case "click": return "点击"
        case "double_click": return "双击"
        case "right_click": return "右键"
        case "fill": return "输入"
        case "type": return "输入文本"
        case "scroll": return "滚动"
        case "key": return "按键"
        case "move": return "移动"
        default: return "操作中"
        }
    }
}
