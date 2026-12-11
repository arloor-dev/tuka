#!/usr/bin/env swift
import AppKit
import CoreGraphics
import Foundation

// Renders a crisp light-theme macOS DMG installer background at 1x (660x420)
// and 2x (1320x840) using native PingFang SC / SF Pro typography.

let canvasWidth: CGFloat = 660
let canvasHeight: CGFloat = 420

func usage() -> Never {
    fputs("Usage: render-macos-dmg-bg.swift <output-1x.png> <output-2x.png>\n", stderr)
    exit(2)
}

guard CommandLine.arguments.count == 3 else {
    usage()
}

let output1x = CommandLine.arguments[1]
let output2x = CommandLine.arguments[2]

func srgb(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat, _ a: CGFloat = 1.0) -> NSColor {
    NSColor(srgbRed: r / 255.0, green: g / 255.0, blue: b / 255.0, alpha: a)
}

func font(size: CGFloat, weight: NSFont.Weight) -> NSFont {
    let base = NSFont.systemFont(ofSize: size, weight: weight)
    let pingFangName: String
    switch weight {
    case .semibold, .bold, .heavy, .black:
        pingFangName = "PingFangSC-Semibold"
    case .medium:
        pingFangName = "PingFangSC-Medium"
    default:
        pingFangName = "PingFangSC-Regular"
    }
    return NSFont(name: pingFangName, size: size) ?? base
}

func makeHighlightedLine(
    segments: [(String, Bool)],
    size: CGFloat,
    regularColor: NSColor,
    boldColor: NSColor
) -> NSAttributedString {
    let result = NSMutableAttributedString()
    let regularFont = font(size: size, weight: .regular)
    let mediumFont = font(size: size, weight: .semibold)
    for (text, isBold) in segments {
        result.append(NSAttributedString(
            string: text,
            attributes: [
                .font: isBold ? mediumFont : regularFont,
                .foregroundColor: isBold ? boldColor : regularColor,
            ]
        ))
    }
    return result
}

func drawStepBadge(at origin: CGPoint, number: String) {
    let diameter: CGFloat = 20
    let rect = CGRect(x: origin.x, y: origin.y, width: diameter, height: diameter)
    let circle = NSBezierPath(ovalIn: rect)
    srgb(245, 158, 11, 0.16).setFill()
    circle.fill()
    srgb(217, 119, 6, 0.32).setStroke()
    circle.lineWidth = 1.0
    circle.stroke()

    let attrs: [NSAttributedString.Key: Any] = [
        .font: NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .semibold),
        .foregroundColor: srgb(180, 83, 9),
    ]
    let str = NSAttributedString(string: number, attributes: attrs)
    let sz = str.size()
    str.draw(at: CGPoint(
        x: rect.midX - sz.width / 2.0,
        y: rect.midY - sz.height / 2.0 - 0.5
    ))
}

func drawWarningBadge(at origin: CGPoint) {
    let size: CGFloat = 18
    let rect = CGRect(x: origin.x, y: origin.y, width: size, height: size)
    let circle = NSBezierPath(ovalIn: rect)
    srgb(217, 119, 6).setFill()
    circle.fill()

    // Exclamation mark inside circle (flipped coordinate system: y increases downward).
    let bar = NSBezierPath(roundedRect: CGRect(x: rect.midX - 1.15, y: rect.minY + 4.0, width: 2.3, height: 6.4), xRadius: 1.1, yRadius: 1.1)
    NSColor.white.setFill()
    bar.fill()

    let dot = NSBezierPath(ovalIn: CGRect(x: rect.midX - 1.25, y: rect.minY + 12.1, width: 2.5, height: 2.5))
    NSColor.white.setFill()
    dot.fill()
}

func drawDropSlot(center: CGPoint) {
    let slotW: CGFloat = 152
    let slotH: CGFloat = 166
    let rect = CGRect(
        x: center.x - slotW / 2.0,
        y: center.y - slotH / 2.0,
        width: slotW,
        height: slotH
    )
    let path = NSBezierPath(roundedRect: rect, xRadius: 24, yRadius: 24)
    srgb(255, 255, 255, 0.65).setFill()
    path.fill()
    srgb(148, 163, 184, 0.24).setStroke()
    path.lineWidth = 1.0
    path.stroke()
}

func drawDragArrow(center: CGPoint) {
    // Subtle pill container around the arrow for clear visual rhythm.
    let pillW: CGFloat = 78
    let pillH: CGFloat = 34
    let pillRect = CGRect(
        x: center.x - pillW / 2.0,
        y: center.y - pillH / 2.0,
        width: pillW,
        height: pillH
    )
    let pill = NSBezierPath(roundedRect: pillRect, xRadius: pillH / 2.0, yRadius: pillH / 2.0)
    srgb(255, 255, 255, 0.85).setFill()
    pill.fill()
    srgb(148, 163, 184, 0.28).setStroke()
    pill.lineWidth = 1.0
    pill.stroke()

    // Crisp right-pointing vector arrow inside the pill.
    let strokeColor = srgb(71, 85, 105)
    strokeColor.setStroke()

    let shaft = NSBezierPath()
    shaft.lineWidth = 2.6
    shaft.lineCapStyle = .round
    shaft.move(to: CGPoint(x: center.x - 16, y: center.y))
    shaft.line(to: CGPoint(x: center.x + 14, y: center.y))
    shaft.stroke()

    let head = NSBezierPath()
    head.lineWidth = 2.6
    head.lineCapStyle = .round
    head.lineJoinStyle = .round
    head.move(to: CGPoint(x: center.x + 6, y: center.y - 8))
    head.line(to: CGPoint(x: center.x + 15, y: center.y))
    head.line(to: CGPoint(x: center.x + 6, y: center.y + 8))
    head.stroke()

    // Subtle caption beneath arrow.
    let caption = NSAttributedString(
        string: "拖入右侧文件夹安装",
        attributes: [
            .font: font(size: 11.5, weight: .medium),
            .foregroundColor: srgb(100, 116, 139),
        ]
    )
    let capSize = caption.size()
    caption.draw(at: CGPoint(x: center.x - capSize.width / 2.0, y: center.y + 26))
}

func render(scale: Int, to path: String) throws {
    let pixelW = Int(canvasWidth) * scale
    let pixelH = Int(canvasHeight) * scale

    guard let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil,
        pixelsWide: pixelW,
        pixelsHigh: pixelH,
        bitsPerSample: 8,
        samplesPerPixel: 4,
        hasAlpha: true,
        isPlanar: false,
        colorSpaceName: .calibratedRGB,
        bytesPerRow: 0,
        bitsPerPixel: 0
    ) else {
        throw NSError(domain: "render-dmg-bg", code: 1, userInfo: [NSLocalizedDescriptionKey: "Failed to allocate bitmap"])
    }
    rep.size = NSSize(width: canvasWidth, height: canvasHeight)

    guard let nsCtx = NSGraphicsContext(bitmapImageRep: rep) else {
        throw NSError(domain: "render-dmg-bg", code: 2, userInfo: [NSLocalizedDescriptionKey: "Failed to create NSGraphicsContext"])
    }

    NSGraphicsContext.saveGraphicsState()
    let cg = nsCtx.cgContext
    cg.setShouldAntialias(true)
    cg.setAllowsAntialiasing(true)
    cg.setShouldSmoothFonts(true)

    // Flip coordinate system to top-left origin and inform AppKit so text draws upright.
    cg.translateBy(x: 0, y: canvasHeight)
    cg.scaleBy(x: 1, y: -1)
    NSGraphicsContext.current = NSGraphicsContext(cgContext: cg, flipped: true)

    // 1. Clean macOS neutral light backdrop gradient.
    let bgGradient = NSGradient(starting: srgb(248, 250, 252), ending: srgb(238, 242, 247))!
    bgGradient.draw(in: CGRect(x: 0, y: 0, width: canvasWidth, height: canvasHeight), angle: 90)

    // Subtle top accent hairline.
    srgb(255, 255, 255, 0.9).setFill()
    NSBezierPath(rect: CGRect(x: 0, y: 0, width: canvasWidth, height: 1)).fill()

    // 2. Upper drop zone: Tuka.app (185, 102) -> Applications (475, 102).
    // Slots cover both the 112pt icon and its filename label below.
    drawDropSlot(center: CGPoint(x: 185, y: 114))
    drawDropSlot(center: CGPoint(x: 475, y: 114))
    drawDragArrow(center: CGPoint(x: 330, y: 106))

    // 3. Lower prominent first-launch guidance card.
    let cardRect = CGRect(x: 32, y: 232, width: canvasWidth - 64, height: 156)
    let cardPath = NSBezierPath(roundedRect: cardRect, xRadius: 14, yRadius: 14)

    NSGraphicsContext.saveGraphicsState()
    let shadow = NSShadow()
    shadow.shadowColor = srgb(15, 23, 42, 0.06)
    shadow.shadowBlurRadius = 10
    shadow.shadowOffset = NSSize(width: 0, height: -2)
    shadow.set()
    srgb(255, 251, 238).setFill()
    cardPath.fill()
    NSGraphicsContext.restoreGraphicsState()

    // Left warm-amber accent bar clipped inside the rounded card.
    NSGraphicsContext.saveGraphicsState()
    cardPath.addClip()
    srgb(245, 158, 11).setFill()
    NSBezierPath(rect: CGRect(x: cardRect.minX, y: cardRect.minY, width: 4.5, height: cardRect.height)).fill()
    NSGraphicsContext.restoreGraphicsState()

    // Card border.
    srgb(217, 119, 6, 0.28).setStroke()
    cardPath.lineWidth = 1.0
    cardPath.stroke()

    // Card title row.
    let contentLeft = cardRect.minX + 24
    let titleY = cardRect.minY + 20
    drawWarningBadge(at: CGPoint(x: contentLeft, y: titleY + 1))

    let titleStr = NSAttributedString(
        string: "首次打开提示（未公证签名）",
        attributes: [
            .font: font(size: 14.0, weight: .semibold),
            .foregroundColor: srgb(120, 53, 15),
        ]
    )
    titleStr.draw(at: CGPoint(x: contentLeft + 26, y: titleY))

    // Step 1.
    let textColor = srgb(51, 65, 85)
    let strongColor = srgb(15, 23, 42)
    let step1Y = titleY + 34
    drawStepBadge(at: CGPoint(x: contentLeft, y: step1Y), number: "1")
    let step1 = makeHighlightedLine(
        segments: [
            ("拖入 ", false),
            ("Applications", true),
            (" 后打开，若提示无法验证请点", false),
            ("「完成」", true),
        ],
        size: 13.0,
        regularColor: textColor,
        boldColor: strongColor
    )
    step1.draw(at: CGPoint(x: contentLeft + 28, y: step1Y + 1))

    // Step 2.
    let step2Y = step1Y + 31
    drawStepBadge(at: CGPoint(x: contentLeft, y: step2Y), number: "2")
    let step2 = makeHighlightedLine(
        segments: [
            ("前往", false),
            ("「系统设置 → 隐私与安全性」", true),
            ("底部点击", false),
            ("「仍要打开」", true),
        ],
        size: 13.0,
        regularColor: textColor,
        boldColor: strongColor
    )
    step2.draw(at: CGPoint(x: contentLeft + 28, y: step2Y + 1))

    // Subtle footer note.
    let footerY = step2Y + 33
    let footer = NSAttributedString(
        string: "首次成功打开后 Tuka 会自动解除隔离属性，之后可直接双击启动。",
        attributes: [
            .font: font(size: 11.5, weight: .regular),
            .foregroundColor: srgb(100, 116, 139),
        ]
    )
    footer.draw(at: CGPoint(x: contentLeft + 28, y: footerY))

    NSGraphicsContext.restoreGraphicsState()

    guard let pngData = rep.representation(using: .png, properties: [:]) else {
        throw NSError(domain: "render-dmg-bg", code: 3, userInfo: [NSLocalizedDescriptionKey: "Failed to encode PNG"])
    }
    try pngData.write(to: URL(fileURLWithPath: path))
}

do {
    try render(scale: 1, to: output1x)
    try render(scale: 2, to: output2x)
} catch {
    fputs("Error: \(error.localizedDescription)\n", stderr)
    exit(1)
}
