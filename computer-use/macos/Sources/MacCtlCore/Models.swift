import Foundation

public struct RectDTO: Codable, Equatable, Sendable {
    public var x: Double
    public var y: Double
    public var w: Double
    public var h: Double

    public init(x: Double, y: Double, w: Double, h: Double) {
        self.x = (x * 10).rounded() / 10
        self.y = (y * 10).rounded() / 10
        self.w = (w * 10).rounded() / 10
        self.h = (h * 10).rounded() / 10
    }

    public var centerX: Double { x + w / 2.0 }
    public var centerY: Double { y + h / 2.0 }
}

public struct WindowInfo: Codable, Equatable, Sendable {
    public var windowId: UInt32
    public var pid: Int32
    public var appName: String
    public var bundleId: String
    public var title: String
    public var bounds: RectDTO
    public var isOnScreen: Bool
    public var isFrontmost: Bool

    public init(
        windowId: UInt32,
        pid: Int32,
        appName: String,
        bundleId: String,
        title: String,
        bounds: RectDTO,
        isOnScreen: Bool,
        isFrontmost: Bool
    ) {
        self.windowId = windowId
        self.pid = pid
        self.appName = appName
        self.bundleId = bundleId
        self.title = title
        self.bounds = bounds
        self.isOnScreen = isOnScreen
        self.isFrontmost = isFrontmost
    }
}

public struct DoctorResult: Codable, Equatable, Sendable {
    public var ok: Bool
    public var screenRecording: Bool
    public var accessibility: Bool
    public var macOSVersion: String
    public var hints: [String]

    public init(
        ok: Bool,
        screenRecording: Bool,
        accessibility: Bool,
        macOSVersion: String,
        hints: [String]
    ) {
        self.ok = ok
        self.screenRecording = screenRecording
        self.accessibility = accessibility
        self.macOSVersion = macOSVersion
        self.hints = hints
    }
}

public struct AxNode: Codable, Equatable, Sendable {
    public var ref: String
    public var role: String
    public var subrole: String?
    public var title: String?
    public var description: String?
    public var value: String?
    public var enabled: Bool
    public var focused: Bool
    public var actions: [String]
    /// Frame relative to the target window top-left corner (in logical points).
    public var frame: RectDTO
    /// Internal child-index path from the target AXWindow root for fast re-resolution.
    public var axPath: [Int]

    public init(
        ref: String,
        role: String,
        subrole: String? = nil,
        title: String? = nil,
        description: String? = nil,
        value: String? = nil,
        enabled: Bool = true,
        focused: Bool = false,
        actions: [String] = [],
        frame: RectDTO,
        axPath: [Int]
    ) {
        self.ref = ref
        self.role = role
        self.subrole = subrole
        self.title = title
        self.description = description
        self.value = value
        self.enabled = enabled
        self.focused = focused
        self.actions = actions
        self.frame = frame
        self.axPath = axPath
    }
}

public struct SnapshotResult: Codable, Equatable, Sendable {
    public var window: WindowInfo
    public var nodeCount: Int
    public var truncated: Bool
    public var nodes: [AxNode]
    public var note: String?

    public init(
        window: WindowInfo,
        nodeCount: Int,
        truncated: Bool,
        nodes: [AxNode],
        note: String? = nil
    ) {
        self.window = window
        self.nodeCount = nodeCount
        self.truncated = truncated
        self.nodes = nodes
        self.note = note
    }
}

public struct ScreenshotResult: Codable, Equatable, Sendable {
    public var window: WindowInfo
    public var path: String
    public var width: Int
    public var height: Int
    public var captureMethod: String
    public var annotated: Bool
    public var grid: Bool
    public var nodeCount: Int

    public init(
        window: WindowInfo,
        path: String,
        width: Int,
        height: Int,
        captureMethod: String,
        annotated: Bool,
        grid: Bool,
        nodeCount: Int
    ) {
        self.window = window
        self.path = path
        self.width = width
        self.height = height
        self.captureMethod = captureMethod
        self.annotated = annotated
        self.grid = grid
        self.nodeCount = nodeCount
    }
}

public enum ExecutionMode: String, Codable, Equatable, Sendable {
    case ax = "ax"
    case pidEvent = "pid_event"
    case activated = "activated"
}

public enum RequestedMode: String, Codable, Equatable, Sendable {
    case auto = "auto"
    case background = "background"
    case activate = "activate"
}

public struct ActionResult: Codable, Equatable, Sendable {
    public var ok: Bool
    public var action: String
    public var mode: ExecutionMode
    public var window: WindowInfo
    public var detail: String
    public var restoredFocus: Bool
    public var screenshotPath: String?

    public init(
        ok: Bool,
        action: String,
        mode: ExecutionMode,
        window: WindowInfo,
        detail: String,
        restoredFocus: Bool = false,
        screenshotPath: String? = nil
    ) {
        self.ok = ok
        self.action = action
        self.mode = mode
        self.window = window
        self.detail = detail
        self.restoredFocus = restoredFocus
        self.screenshotPath = screenshotPath
    }
}

public struct ErrorResponse: Codable, Equatable, Sendable {
    public var ok: Bool = false
    public var error: String
    public var code: String

    public init(code: String, error: String) {
        self.code = code
        self.error = error
    }
}

public struct MacCtlError: Error, LocalizedError, Equatable {
    public let code: String
    public let message: String

    public init(_ code: String, _ message: String) {
        self.code = code
        self.message = message
    }

    public var errorDescription: String? { message }
}

public enum JSONUtil {
    public static func encode<T: Encodable>(_ value: T, pretty: Bool = false) -> String {
        let encoder = JSONEncoder()
        if pretty {
            encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        } else {
            encoder.outputFormatting = [.sortedKeys]
        }
        guard let data = try? encoder.encode(value),
              let str = String(data: data, encoding: .utf8)
        else {
            return "{\"ok\":false,\"code\":\"encode_error\",\"error\":\"failed to serialize JSON\"}"
        }
        return str
    }
}
