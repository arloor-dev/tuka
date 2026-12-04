import AppKit
import CoreGraphics
import CoreText
import Foundation
import ImageIO
import ScreenCaptureKit
import UniformTypeIdentifiers

public enum ScreenCapture {
    /// Captures a window completely in the background using ScreenCaptureKit (occluded windows included).
    /// By default outputs 1x logical-point dimensions so screenshot pixels align 1:1 with relative click coordinates.
    public static func captureWindow(
        window: WindowInfo,
        outPath: String,
        retina: Bool = false,
        annotateNodes: [AxNode] = [],
        drawGrid: Bool = false
    ) async throws -> ScreenshotResult {
        try Permissions.requireScreenRecording()

        let outURL = URL(fileURLWithPath: outPath)
        try FileManager.default.createDirectory(
            at: outURL.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )

        var capturedImage: CGImage?
        var method = "screencapturekit"

        // Primary: ScreenCaptureKit single-window capture (with true non-blocking 1.5s timeout so idle occluded Metal windows never hang).
        do {
            capturedImage = try await withNonBlockingTimeout(seconds: 1.5) {
                try await captureViaScreenCaptureKit(window: window, retina: retina)
            }
        } catch {
            // Fallback to /usr/sbin/screencapture -l <windowId> (reads last committed WindowServer backing store instantly).
            method = "screencapture_cli"
            capturedImage = try captureViaCLI(windowId: window.windowId, targetSize: retina ? nil : window.bounds)
        }

        guard var image = capturedImage else {
            throw MacCtlError("capture_failed", "无法抓取窗口 windowId=\(window.windowId) 的图像。")
        }

        let shouldAnnotate = !annotateNodes.isEmpty
        if shouldAnnotate || drawGrid {
            image = renderOverlay(
                base: image,
                windowBounds: window.bounds,
                nodes: annotateNodes,
                drawGrid: drawGrid
            )
        }

        try writePNG(image: image, to: outURL)

        return ScreenshotResult(
            window: window,
            path: outURL.path,
            width: image.width,
            height: image.height,
            captureMethod: method,
            annotated: shouldAnnotate,
            grid: drawGrid,
            nodeCount: annotateNodes.count
        )
    }

    private final class OnceBox<T: Sendable>: @unchecked Sendable {
        private let lock = NSLock()
        private var done = false
        private let continuation: CheckedContinuation<T, Error>

        init(_ continuation: CheckedContinuation<T, Error>) {
            self.continuation = continuation
        }

        func resolve(_ result: Result<T, Error>) {
            lock.lock()
            defer { lock.unlock() }
            guard !done else { return }
            done = true
            continuation.resume(with: result)
        }
    }

    private static func withNonBlockingTimeout<T: Sendable>(
        seconds: Double,
        operation: @escaping @Sendable () async throws -> T
    ) async throws -> T {
        try await withCheckedThrowingContinuation { cont in
            let box = OnceBox(cont)
            DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + seconds) {
                box.resolve(.failure(MacCtlError("capture_timeout", "ScreenCaptureKit 抓取超时，自动降级。")))
            }
            Task.detached(priority: .userInitiated) {
                do {
                    let val = try await operation()
                    box.resolve(.success(val))
                } catch {
                    box.resolve(.failure(error))
                }
            }
        }
    }

    private static func captureViaScreenCaptureKit(window: WindowInfo, retina: Bool) async throws -> CGImage {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        guard let scWin = content.windows.first(where: { $0.windowID == window.windowId }) else {
            throw MacCtlError("sc_window_missing", "ScreenCaptureKit 未列出窗口 \(window.windowId)")
        }

        let filter = SCContentFilter(desktopIndependentWindow: scWin)
        let config = SCStreamConfiguration()
        let scale: Double = retina ? 2.0 : 1.0
        config.width = max(1, Int((window.bounds.w * scale).rounded()))
        config.height = max(1, Int((window.bounds.h * scale).rounded()))
        config.scalesToFit = true
        config.showsCursor = false
        config.ignoreShadowsSingleWindow = true

        return try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
    }

    private static func captureViaCLI(windowId: UInt32, targetSize: RectDTO?) throws -> CGImage {
        let tmp = FileManager.default.temporaryDirectory
            .appendingPathComponent("mac-ctl-raw-\(UUID().uuidString).png")
        defer { try? FileManager.default.removeItem(at: tmp) }

        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
        proc.arguments = ["-x", "-o", "-l", String(windowId), tmp.path]
        let errPipe = Pipe()
        proc.standardError = errPipe
        try proc.run()
        proc.waitUntilExit()
        guard proc.terminationStatus == 0 else {
            let errData = errPipe.fileHandleForReading.readDataToEndOfFile()
            let errMsg = String(data: errData, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            throw MacCtlError("capture_failed", "screencapture 退出码 \(proc.terminationStatus): \(errMsg)")
        }

        return try decodeCapture(at: tmp, targetSize: targetSize)
    }

    static func decodeCapture(at url: URL, targetSize: RectDTO?) throws -> CGImage {
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
              let raw = CGImageSourceCreateImageAtIndex(source, 0, nil)
        else {
            throw MacCtlError("capture_decode_failed", "无法解码截屏 PNG。")
        }

        // CGImageSource is lazy: deleting tmp before the returned CGImage is
        // decoded leaves Retina encoding with a missing backing file. Logical
        // resizing happened to materialize it; Retina must own its pixels too.
        let width = targetSize.map { max(1, Int($0.w.rounded())) } ?? raw.width
        let height = targetSize.map { max(1, Int($0.h.rounded())) } ?? raw.height
        guard let owned = resizeImage(raw, width: width, height: height) else {
            throw MacCtlError("capture_decode_failed", "无法将截屏解码到独立的位图。")
        }
        return owned
    }

    private static func resizeImage(_ image: CGImage, width: Int, height: Int) -> CGImage? {
        let colorSpace = CGColorSpaceCreateDeviceRGB()
        guard let ctx = CGContext(
            data: nil,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else { return nil }
        ctx.interpolationQuality = .high
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
        return ctx.makeImage()
    }

    /// Renders Set-of-Mark (`@e1`, `@e2`...) bounding boxes and/or a 100px coordinate ruler grid onto the screenshot.
    private static func renderOverlay(
        base: CGImage,
        windowBounds: RectDTO,
        nodes: [AxNode],
        drawGrid: Bool
    ) -> CGImage {
        let w = base.width
        let h = base.height
        let scaleX = windowBounds.w > 0 ? Double(w) / windowBounds.w : 1.0
        let scaleY = windowBounds.h > 0 ? Double(h) / windowBounds.h : 1.0

        let colorSpace = CGColorSpaceCreateDeviceRGB()
        guard let ctx = CGContext(
            data: nil,
            width: w,
            height: h,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else { return base }

        // Draw original image in standard CG bottom-left coordinates.
        ctx.draw(base, in: CGRect(x: 0, y: 0, width: w, height: h))

        // Flip to top-left origin for intuitive UI rect & text drawing.
        ctx.saveGState()
        ctx.translateBy(x: 0, y: CGFloat(h))
        ctx.scaleBy(x: 1, y: -1)

        if drawGrid {
            drawCoordinateGrid(ctx: ctx, logicalW: windowBounds.w, logicalH: windowBounds.h, scaleX: scaleX, scaleY: scaleY)
        }

        if !nodes.isEmpty {
            let palette: [(CGFloat, CGFloat, CGFloat)] = [
                (0.95, 0.28, 0.25),
                (0.16, 0.65, 0.96),
                (0.18, 0.78, 0.45),
                (0.96, 0.62, 0.12),
                (0.68, 0.36, 0.95),
            ]
            for (idx, node) in nodes.enumerated() {
                let c = palette[idx % palette.count]
                let rect = CGRect(
                    x: node.frame.x * scaleX,
                    y: node.frame.y * scaleY,
                    width: max(4, node.frame.w * scaleX),
                    height: max(4, node.frame.h * scaleY)
                )
                ctx.setStrokeColor(red: c.0, green: c.1, blue: c.2, alpha: 0.92)
                ctx.setLineWidth(1.5)
                ctx.stroke(rect)

                // Draw @eN pill badge at top-left of box.
                let label = node.ref
                let pillW: CGFloat = CGFloat(label.count * 7 + 8)
                let pillH: CGFloat = 15
                let pillX = min(max(2, rect.origin.x), CGFloat(w) - pillW - 2)
                let pillY = min(max(2, rect.origin.y - pillH), CGFloat(h) - pillH - 2)
                let pillRect = CGRect(x: pillX, y: pillY, width: pillW, height: pillH)
                ctx.setFillColor(red: c.0, green: c.1, blue: c.2, alpha: 0.92)
                ctx.fill(pillRect)
                drawFlippedText(ctx: ctx, text: label, x: pillX + 3, y: pillY + 2, fontSize: 10, color: .white)
            }
        }

        ctx.restoreGState()
        return ctx.makeImage() ?? base
    }

    private static func drawCoordinateGrid(
        ctx: CGContext,
        logicalW: Double,
        logicalH: Double,
        scaleX: Double,
        scaleY: Double
    ) {
        let step = 100.0
        ctx.setStrokeColor(red: 0.2, green: 0.75, blue: 1.0, alpha: 0.22)
        ctx.setLineWidth(1.0)

        var x = step
        while x < logicalW {
            let px = CGFloat(x * scaleX)
            ctx.move(to: CGPoint(x: px, y: 0))
            ctx.addLine(to: CGPoint(x: px, y: CGFloat(logicalH * scaleY)))
            ctx.strokePath()
            ctx.setFillColor(red: 0.05, green: 0.1, blue: 0.18, alpha: 0.75)
            ctx.fill(CGRect(x: px + 2, y: 2, width: 28, height: 13))
            drawFlippedText(ctx: ctx, text: "\(Int(x))", x: px + 4, y: 3, fontSize: 9.5, color: .cyan)
            x += step
        }

        var y = step
        while y < logicalH {
            let py = CGFloat(y * scaleY)
            ctx.move(to: CGPoint(x: 0, y: py))
            ctx.addLine(to: CGPoint(x: CGFloat(logicalW * scaleX), y: py))
            ctx.strokePath()
            ctx.setFillColor(red: 0.05, green: 0.1, blue: 0.18, alpha: 0.75)
            ctx.fill(CGRect(x: 2, y: py + 2, width: 28, height: 13))
            drawFlippedText(ctx: ctx, text: "\(Int(y))", x: 4, y: py + 3, fontSize: 9.5, color: .cyan)
            y += step
        }
    }

    private static func drawFlippedText(
        ctx: CGContext,
        text: String,
        x: CGFloat,
        y: CGFloat,
        fontSize: CGFloat,
        color: NSColor
    ) {
        ctx.saveGState()
        // Un-flip text matrix locally so glyphs draw right-side up.
        ctx.textMatrix = CGAffineTransform(scaleX: 1, y: -1)
        let font = CTFontCreateWithName("Menlo-Bold" as CFString, fontSize, nil)
        let attrs: [NSAttributedString.Key: Any] = [
            .font: font,
            .foregroundColor: color,
        ]
        let attrStr = NSAttributedString(string: text, attributes: attrs)
        let line = CTLineCreateWithAttributedString(attrStr)
        ctx.textPosition = CGPoint(x: x, y: y + fontSize)
        CTLineDraw(line, ctx)
        ctx.restoreGState()
    }

    static func writePNG(image: CGImage, to url: URL) throws {
        guard let dest = CGImageDestinationCreateWithURL(
            url as CFURL,
            UTType.png.identifier as CFString,
            1,
            nil
        ) else {
            throw MacCtlError("write_png_failed", "无法创建输出文件：\(url.path)")
        }
        CGImageDestinationAddImage(dest, image, nil)
        guard CGImageDestinationFinalize(dest) else {
            throw MacCtlError("write_png_failed", "写入 PNG 失败：\(url.path)")
        }
    }
}
