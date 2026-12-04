import ApplicationServices
import CoreGraphics
import Foundation

public enum Permissions {
    public static func hasScreenRecording() -> Bool {
        CGPreflightScreenCaptureAccess()
    }

    public static func hasAccessibility() -> Bool {
        AXIsProcessTrusted()
    }

    public static func doctor() -> DoctorResult {
        let screen = hasScreenRecording()
        let ax = hasAccessibility()
        var hints: [String] = []
        if !screen {
            hints.append("缺少屏幕录制权限：请在「系统设置 → 隐私与安全性 → 屏幕录制与系统录音」中授权当前宿主应用。")
        }
        if !ax {
            hints.append("缺少辅助功能权限：请在「系统设置 → 隐私与安全性 → 辅助功能」中授权当前宿主应用。")
        }
        let ver = ProcessInfo.processInfo.operatingSystemVersionString
        return DoctorResult(
            ok: screen && ax,
            screenRecording: screen,
            accessibility: ax,
            macOSVersion: ver,
            hints: hints
        )
    }

    public static func requireAccessibility() throws {
        if !hasAccessibility() {
            throw MacCtlError(
                "permission_denied",
                "缺少 macOS 辅助功能权限（AXIsProcessTrusted == false）。请在系统设置中授权后重试。"
            )
        }
    }

    public static func requireScreenRecording() throws {
        if !hasScreenRecording() {
            throw MacCtlError(
                "permission_denied",
                "缺少 macOS 屏幕录制权限（CGPreflightScreenCaptureAccess == false）。请在系统设置中授权后重试。"
            )
        }
    }
}
