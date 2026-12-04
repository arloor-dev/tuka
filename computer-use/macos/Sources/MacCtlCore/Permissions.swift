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
        doctor(
            screenRecording: hasScreenRecording(),
            accessibility: hasAccessibility()
        )
    }

    public static func doctor(
        screenRecording: Bool,
        accessibility: Bool,
        macOSVersion: String = ProcessInfo.processInfo.operatingSystemVersionString
    ) -> DoctorResult {
        var hints: [String] = []
        if !screenRecording {
            hints.append("缺少屏幕录制权限：请在「系统设置 → 隐私与安全性 → 屏幕录制与系统录音」中授权当前宿主应用。")
        }
        if !accessibility {
            hints.append("缺少辅助功能权限：请在「系统设置 → 隐私与安全性 → 辅助功能」中授权当前宿主应用。")
        }
        if !screenRecording || !accessibility {
            hints.append("若系统设置中宿主应用开关已开启但仍报无权限，通常是重编译打包导致 ad-hoc 签名变化使旧 TCC 授权失效：请选中该应用点「-」移除后重新「+」添加（或使用固定代码签名证书重新打包）并重启应用。")
        }
        return DoctorResult(
            ok: screenRecording && accessibility,
            screenRecording: screenRecording,
            accessibility: accessibility,
            macOSVersion: macOSVersion,
            hints: hints
        )
    }

    public static func requireAccessibility() throws {
        if !hasAccessibility() {
            throw MacCtlError(
                "permission_denied",
                "缺少 macOS 辅助功能权限（AXIsProcessTrusted == false）。请在系统设置中授权后重试；若开关已开启仍报错，请先点「-」移除旧授权记录后重新添加并重启宿主应用。"
            )
        }
    }

    public static func requireScreenRecording() throws {
        if !hasScreenRecording() {
            throw MacCtlError(
                "permission_denied",
                "缺少 macOS 屏幕录制权限（CGPreflightScreenCaptureAccess == false）。请在系统设置中授权后重试；若开关已开启仍报错，请先点「-」移除旧授权记录后重新添加并重启宿主应用。"
            )
        }
    }
}
