import Foundation

/// Direction describes the content to reveal, independently of wheel preferences.
public enum ScrollDirection: String, CaseIterable, Sendable {
    case up, down, left, right
}

public struct ScrollInput: Equatable, Sendable {
    public let dx: Int32
    public let dy: Int32
    public let direction: ScrollDirection
    public let amount: Int32

    public init(direction: ScrollDirection, amount: Int32 = 120) throws {
        guard amount > 0 else {
            throw MacCtlError("invalid_argument", "amount 必须是正整数。")
        }
        self.direction = direction
        self.amount = amount
        // Quartz deltas describe content motion: revealing lower/right content
        // moves that content up/left. Phased events avoid mouse-wheel remapping.
        dx = direction == .left ? amount : (direction == .right ? -amount : 0)
        dy = direction == .up ? amount : (direction == .down ? -amount : 0)
    }

    /// Shared CLI/MCP validation, performed before resolving or interacting with a window.
    public static func parse(direction: String?, amount: String?) throws -> ScrollInput {
        guard let direction, let parsed = ScrollDirection(rawValue: direction) else {
            throw MacCtlError("invalid_argument", "需要 direction：up、down、left 或 right。")
        }
        let pixels: Int32
        if let amount {
            guard let value = Int32(amount) else {
                throw MacCtlError("invalid_argument", "amount 必须是 32 位正整数。")
            }
            pixels = value
        } else {
            pixels = 120
        }
        return try ScrollInput(direction: parsed, amount: pixels)
    }
}
