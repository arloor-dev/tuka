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

    public static func isScreenLocked() -> Bool {
        let session = CGSessionCopyCurrentDictionary() as? [String: Any]
        let locked = session?["CGSSessionScreenIsLocked"]
        return (locked as? Bool) ?? (locked as? NSNumber)?.boolValue ?? false
    }

    public static func requireUnlockedSession() throws {
        if isScreenLocked() {
            throw MacCtlError("screen_locked", "当前 macOS 屏幕已锁定，无法读取窗口控件或投递输入；请先解锁屏幕后重试。")
        }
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
        screenLocked: Bool = isScreenLocked(),
        macOSVersion: String = ProcessInfo.processInfo.operatingSystemVersionString
    ) -> DoctorResult {
        var hints: [String] = []
        if screenLocked {
            hints.append("当前 macOS 屏幕已锁定（CGSSessionScreenIsLocked=1），辅助功能与输入投递不可用，请先解锁屏幕。")
        }
        if !screenRecording {
            hints.append("缺少屏幕录制权限：请在「系统设置 → 隐私与安全性」中为当前宿主应用开启录屏。使用 Tuka 时可点击权限面板中的「打开设置」。")
        }
        if !accessibility {
            hints.append("缺少辅助功能权限：请在「系统设置 → 隐私与安全性」中授权当前宿主应用。使用 Tuka 时可点击权限面板中的「打开设置」直达对应页面。")
        }
        if !screenRecording || !accessibility {
            hints.append("若系统设置中宿主应用开关已开启但仍报无权限，通常是重编译打包导致 ad-hoc 签名变化使旧 TCC 授权失效：请选中该应用点「-」移除后重新「+」添加（或使用固定代码签名证书重新打包）并重启应用。")
        }
        return DoctorResult(
            ok: screenRecording && accessibility && !screenLocked,
            screenRecording: screenRecording,
            accessibility: accessibility,
            macOSVersion: macOSVersion,
            hints: hints,
            screenLocked: screenLocked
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
