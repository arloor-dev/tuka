// White-box supplement to RedMatrix's real CLI overlay process.
// Runner concatenates the UNMODIFIED current Models.swift + CursorOverlay.swift
// and this file into a temporary compilation unit, making the private canvas
// testable without changing its production visibility or adding test hooks.
@MainActor
private extension OverlayCanvasView {
    static func verifyBackgroundRendering() -> Bool {
        let view = OverlayCanvasView(frame: NSRect(x: 0, y: 0, width: 800, height: 600))
        view.updateDesktopMetrics(unionFrame: view.frame, primaryHeight: 600, primaryVisibleFrame: view.frame)
        view.apply(event: OverlayEvent(action: "click", x: 100, y: 160, background: true))
        let noBackgroundPointer = view.cursorRoot.opacity == 0 && view.highlightLayer.opacity == 0
        let noBackgroundRipple = (view.rippleContainer.sublayers ?? []).isEmpty
        print("background click: cursor=\(view.cursorRoot.opacity) highlight=\(view.highlightLayer.opacity) ripples=\((view.rippleContainer.sublayers ?? []).count)")
        view.apply(event: OverlayEvent(action: "click", x: 100, y: 160, background: false))
        let visiblePointer = view.cursorRoot.opacity > 0
        let ripplesBefore = (view.rippleContainer.sublayers ?? []).count
        view.apply(event: OverlayEvent(action: "status", label: "Fixture", background: true))
        let statusHidesPointer = view.cursorRoot.opacity == 0 && view.highlightLayer.opacity == 0
        let noNewRipple = (view.rippleContainer.sublayers ?? []).count == ripplesBefore
        print("foreground click then background status: hadPointer=\(visiblePointer) cursor=\(view.cursorRoot.opacity) noNewRipple=\(noNewRipple)")
        return noBackgroundPointer && noBackgroundRipple && visiblePointer && statusHidesPointer && noNewRipple
    }
}
let probeApp = NSApplication.shared
probeApp.setActivationPolicy(.prohibited)
probeApp.finishLaunching()
let renderingOK = MainActor.assumeIsolated { OverlayCanvasView.verifyBackgroundRendering() }
print("\(renderingOK ? "PASS" : "FAIL") S3.2 overlay layer-state rendering")
exit(renderingOK ? 0 : 1)
