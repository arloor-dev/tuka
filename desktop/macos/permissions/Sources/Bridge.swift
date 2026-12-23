import AppKit
import PermissionFlow

private let locale = "zh-Hans"

// Return a +1 NSString; Rust caches the localized title for the process.
@_cdecl("tuka_accessibility_title")
public func accessibilityTitle() -> UnsafeMutableRawPointer {
    let title = PermissionFlowResources.localizedString(
        for: PermissionFlowResources.accessibilityName(),
        defaultValue: "辅助功能", localeIdentifier: locale
    )
    return Unmanaged.passRetained(title as NSString).toOpaque()
}

@MainActor
@_cdecl("tuka_permission_open")
public func openPermission(screenRecording: Bool, granted: Bool) -> UnsafeMutableRawPointer? {
    let pane: PermissionFlowPane = screenRecording ? .screenRecording : .accessibility
    let app = Bundle.main.bundleURL
    // A bare cargo binary must not offer a different, installed Tuka.app for authorization.
    guard !granted, app.pathExtension.lowercased() == "app" else {
        NSWorkspace.shared.open(pane.settingsURL)
        return nil
    }

    let controller = PermissionFlow.makeController(configuration: .init(
        requiredAppURLs: [app], promptForAccessibilityTrust: false, localeIdentifier: locale
    ))
    let mouse = NSEvent.mouseLocation
    controller.authorize(
        pane: pane,
        sourceFrameInScreen: CGRect(x: mouse.x - 16, y: mouse.y - 16, width: 32, height: 32)
    )
    return Unmanaged.passRetained(controller).toOpaque()
}

@MainActor
@_cdecl("tuka_permission_close")
public func closePermission(_ handle: UnsafeMutableRawPointer) {
    Unmanaged<PermissionFlowController>.fromOpaque(handle).takeRetainedValue().closePanel()
}
