import CoreGraphics
import Foundation
import ImageIO
import Testing
@testable import MacCtlCore

@Test func cliCaptureOwnsRetinaPixelsAfterTemporaryFileRemoval() throws {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    let raw = dir.appendingPathComponent("raw.png")
    let context = try #require(CGContext(data: nil, width: 1200, height: 880,
        bitsPerComponent: 8, bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
    context.setFillColor(CGColor(red: 1, green: 0, blue: 0, alpha: 1))
    context.fill(CGRect(x: 0, y: 0, width: 1200, height: 880))
    for retina in [true, false] {
        try ScreenCapture.writePNG(image: #require(context.makeImage()), to: raw)
        let image = try ScreenCapture.decodeCapture(at: raw,
            targetSize: retina ? nil : RectDTO(x: 0, y: 0, w: 600, h: 440))
        try FileManager.default.removeItem(at: raw) // captureViaCLI's defer runs before writePNG.
        let out = dir.appendingPathComponent("encoded-\(retina).png")
        try ScreenCapture.writePNG(image: image, to: out)
        let source = try #require(CGImageSourceCreateWithURL(out as CFURL, nil))
        let decoded = try #require(CGImageSourceCreateImageAtIndex(source, 0, nil))
        #expect(decoded.width == (retina ? 1200 : 600))
        #expect(decoded.height == (retina ? 880 : 440))
    }
}
