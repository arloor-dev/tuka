use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionPane {
    Accessibility,
    ScreenRecording,
}

impl PermissionPane {
    pub const fn tcc_service(self) -> &'static str {
        match self {
            Self::Accessibility => "Accessibility",
            Self::ScreenRecording => "ScreenCapture",
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Accessibility => platform::accessibility_title(),
            Self::ScreenRecording => "屏幕录制",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MacOsPermissionStatus {
    pub supported: bool,
    pub accessibility: bool,
    pub screen_recording: bool,
    pub app_bundle_path: Option<PathBuf>,
}

impl MacOsPermissionStatus {
    pub fn is_pane_granted(&self, pane: PermissionPane) -> bool {
        !self.supported
            || match pane {
                PermissionPane::Accessibility => self.accessibility,
                PermissionPane::ScreenRecording => self.screen_recording,
            }
    }

    pub fn all_granted(&self) -> bool {
        !self.supported || (self.accessibility && self.screen_recording)
    }

    pub fn missing_count(&self) -> usize {
        if self.supported {
            usize::from(!self.accessibility) + usize::from(!self.screen_recording)
        } else {
            0
        }
    }
}

pub fn resolve_app_bundle_path_from_exe(exe: &Path) -> Option<PathBuf> {
    exe.ancestors()
        .skip(1)
        .find(|dir| {
            dir.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        })
        .map(Path::to_path_buf)
}

pub fn resolve_app_bundle_path() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| resolve_app_bundle_path_from_exe(&exe))
        .or_else(|| {
            let installed = PathBuf::from("/Applications/Tuka.app");
            installed.is_dir().then_some(installed)
        })
}

pub const DEFAULT_MACOS_BUNDLE_ID: &str = "com.arloor.tuka";
pub const LEGACY_MAC_CTL_BUNDLE_ID: &str = "com.arloor.tuka.mac-ctl";

fn tcc_reset_bundle_ids(main_bundle_id: Option<&str>) -> Vec<(String, bool)> {
    let primary = main_bundle_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(DEFAULT_MACOS_BUNDLE_ID);
    let mut bundle_ids: Vec<(String, bool)> = vec![(primary.to_owned(), true)];
    if primary != DEFAULT_MACOS_BUNDLE_ID {
        bundle_ids.push((DEFAULT_MACOS_BUNDLE_ID.to_owned(), true));
    }
    if primary != LEGACY_MAC_CTL_BUNDLE_ID {
        bundle_ids.push((LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false));
    }
    bundle_ids
}

pub fn tcc_reset_targets_for_pane(
    pane: PermissionPane,
    main_bundle_id: Option<&str>,
) -> Vec<(&'static str, String, bool)> {
    let service = pane.tcc_service();
    tcc_reset_bundle_ids(main_bundle_id)
        .into_iter()
        .map(|(bundle_id, required)| (service, bundle_id, required))
        .collect()
}

pub fn tcc_reset_targets(main_bundle_id: Option<&str>) -> Vec<(&'static str, String, bool)> {
    let bundle_ids = tcc_reset_bundle_ids(main_bundle_id);
    let mut targets = Vec::with_capacity(bundle_ids.len() * 2);
    for (bundle_id, required) in bundle_ids {
        targets.push((
            PermissionPane::Accessibility.tcc_service(),
            bundle_id.clone(),
            required,
        ));
        targets.push((
            PermissionPane::ScreenRecording.tcc_service(),
            bundle_id,
            required,
        ));
    }
    targets
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct TccSignatureState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_recording: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_signature: Option<String>,
}

impl TccSignatureState {
    pub fn for_pane(&self, pane: PermissionPane) -> Option<&str> {
        match pane {
            PermissionPane::Accessibility => self.accessibility.as_deref(),
            PermissionPane::ScreenRecording => self.screen_recording.as_deref(),
        }
    }

    pub fn set_for_pane(&mut self, pane: PermissionPane, signature: String) {
        match pane {
            PermissionPane::Accessibility => self.accessibility = Some(signature),
            PermissionPane::ScreenRecording => self.screen_recording = Some(signature),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleTccDecision {
    ResetAfterSignatureChange,
    ResetInitialUntrusted,
    Keep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleTccCleanupOutcome {
    Unchanged,
    ClearedInitial,
    ClearedAfterSignatureChange,
}

pub fn parse_codesign_designated_requirement(output: &str) -> Option<String> {
    for raw_line in output.lines() {
        let line = raw_line.trim().trim_start_matches('#').trim();
        if let Some(requirement) = line.strip_prefix("designated =>") {
            let normalized = requirement.trim();
            if !normalized.is_empty() {
                return Some(normalized.to_owned());
            }
        }
    }
    None
}

pub fn evaluate_stale_tcc_before_open(
    state: &TccSignatureState,
    pane: PermissionPane,
    current_sig: &str,
    pane_granted: bool,
) -> StaleTccDecision {
    if pane_granted {
        return StaleTccDecision::Keep;
    }
    let pane_sig = state.for_pane(pane);
    if pane_sig.is_some_and(|saved| saved != current_sig)
        || (pane_sig.is_none()
            && state
                .last_signature
                .as_deref()
                .is_some_and(|saved| saved != current_sig))
    {
        return StaleTccDecision::ResetAfterSignatureChange;
    }
    if pane == PermissionPane::Accessibility && pane_sig.is_none() {
        return StaleTccDecision::ResetInitialUntrusted;
    }
    StaleTccDecision::Keep
}

pub fn apply_observed_permissions(
    state: &mut TccSignatureState,
    status: &MacOsPermissionStatus,
    current_sig: &str,
) -> bool {
    let before = state.clone();
    if status.accessibility {
        state.accessibility = Some(current_sig.to_owned());
    }
    if status.screen_recording {
        state.screen_recording = Some(current_sig.to_owned());
    }
    if state.last_signature.is_none()
        || (state.accessibility.as_deref() == Some(current_sig)
            && state.screen_recording.as_deref() == Some(current_sig))
    {
        state.last_signature = Some(current_sig.to_owned());
    }
    *state != before
}

pub fn apply_pane_cleaned(state: &mut TccSignatureState, pane: PermissionPane, current_sig: &str) {
    state.set_for_pane(pane, current_sig.to_owned());
    if state.accessibility.as_deref() == Some(current_sig)
        && state.screen_recording.as_deref() == Some(current_sig)
    {
        state.last_signature = Some(current_sig.to_owned());
    }
}

pub fn apply_all_reset(state: &mut TccSignatureState, current_sig: &str) {
    state.accessibility = Some(current_sig.to_owned());
    state.screen_recording = Some(current_sig.to_owned());
    state.last_signature = Some(current_sig.to_owned());
}

pub fn payload_indicates_macos_permission_error(text: &str) -> bool {
    [
        "AXIsProcessTrusted",
        "CGPreflightScreenCaptureAccess",
        "缺少 macOS 辅助功能权限",
        "缺少 macOS 屏幕录制权限",
    ]
    .iter()
    .any(|marker| text.contains(marker))
        || (text.contains("permission_denied")
            && ["辅助功能", "屏幕录制", "Accessibility", "Screen Recording"]
                .iter()
                .any(|permission| text.contains(permission)))
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use objc2::rc::Retained;
    use objc2_foundation::{MainThreadMarker, NSString};
    use std::ffi::c_void;
    use std::process::{Command, Stdio};
    use std::ptr::NonNull;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }

    unsafe extern "C" {
        fn tuka_accessibility_title() -> *mut NSString;
        fn tuka_permission_open(screen_recording: bool, granted: bool) -> *mut c_void;
        fn tuka_permission_close(handle: *mut c_void);
    }

    pub(super) fn accessibility_title() -> &'static str {
        static TITLE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        TITLE.get_or_init(|| {
            // SAFETY: the bridge transfers a retained NSString, not a borrowed UTF-8 buffer.
            let title = unsafe { Retained::from_raw(tuka_accessibility_title()) };
            title.expect("PermissionFlow title").to_string()
        })
    }

    pub struct PermissionGuide(NonNull<c_void>, MainThreadMarker);

    impl Drop for PermissionGuide {
        fn drop(&mut self) {
            // SAFETY: each window owns exactly one retained controller on the main thread.
            unsafe { tuka_permission_close(self.0.as_ptr()) };
        }
    }

    pub fn open_settings_pane(pane: PermissionPane, granted: bool) -> Option<PermissionGuide> {
        let mtm = MainThreadMarker::new()?;
        // SAFETY: the Swift @MainActor entry point runs on the GPUI main thread.
        let handle =
            unsafe { tuka_permission_open(pane == PermissionPane::ScreenRecording, granted) };
        NonNull::new(handle).map(|ptr| PermissionGuide(ptr, mtm))
    }

    pub fn check_permissions() -> MacOsPermissionStatus {
        // mac-ctl targets macOS 14. Don't probe TCC or offer grants for an
        // unavailable controller on Monterey and Ventura.
        if !objc2::available!(macos = 14.0) {
            return MacOsPermissionStatus::default();
        }
        MacOsPermissionStatus {
            supported: true,
            accessibility: unsafe { AXIsProcessTrusted() },
            screen_recording: unsafe { CGPreflightScreenCaptureAccess() },
            app_bundle_path: resolve_app_bundle_path(),
        }
    }

    pub fn relaunch_app(app_path: Option<&Path>) -> bool {
        let Some(target) = app_path
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_exe().ok())
        else {
            return false;
        };
        Command::new("/bin/sh")
            .args(["-c", "sleep 0.4; /usr/bin/open -n \"$1\"", "_"])
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    }

    fn tcc_signature_state_path() -> PathBuf {
        crate::instance::resolve_data_dir().join("macos-tcc-signatures.json")
    }

    fn load_tcc_signature_state() -> TccSignatureState {
        let path = tcc_signature_state_path();
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save_tcc_signature_state(state: &TccSignatureState) {
        let path = tcc_signature_state_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(state) {
            let tmp_path = path.with_extension("json.tmp");
            if std::fs::write(&tmp_path, json).is_ok() {
                let _ = std::fs::rename(tmp_path, path);
            }
        }
    }

    fn read_app_signing_requirement(app_path: &Path) -> Option<String> {
        let output = Command::new("/usr/bin/codesign")
            .args(["-d", "-r-"])
            .arg(app_path)
            .output()
            .ok()?;
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        parse_codesign_designated_requirement(&combined)
    }

    fn current_app_signing_requirement(app_path: Option<&Path>) -> Option<String> {
        static CACHED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        CACHED
            .get_or_init(|| {
                let target = app_path
                    .map(Path::to_path_buf)
                    .or_else(resolve_app_bundle_path)
                    .or_else(|| std::env::current_exe().ok())?;
                read_app_signing_requirement(&target)
            })
            .clone()
    }

    fn run_tcc_reset_targets(targets: &[(&'static str, String, bool)]) -> Result<(), String> {
        let mut errors = Vec::new();
        for (service, bundle_id, required) in targets {
            let output = Command::new("/usr/bin/tccutil")
                .args(["reset", service, bundle_id])
                .output();
            match output {
                Ok(out) if out.status.success() => {}
                Ok(out) if *required => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                    let detail = if stderr.is_empty() {
                        format!("exit {}", out.status)
                    } else {
                        stderr
                    };
                    errors.push(format!("{service} ({bundle_id}): {detail}"));
                }
                Err(err) if *required => {
                    errors.push(format!("{service} ({bundle_id}): {err}"));
                }
                _ => {}
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("；"))
        }
    }

    pub fn record_observed_permissions(status: &MacOsPermissionStatus) {
        if !status.supported {
            return;
        }
        let Some(current_sig) = current_app_signing_requirement(status.app_bundle_path.as_deref())
        else {
            return;
        };
        let mut state = load_tcc_signature_state();
        if apply_observed_permissions(&mut state, status, &current_sig) {
            save_tcc_signature_state(&state);
        }
    }

    pub fn prepare_ungranted_pane_before_open(
        pane: PermissionPane,
        app_path: Option<&Path>,
    ) -> Result<StaleTccCleanupOutcome, String> {
        let status = check_permissions();
        if !status.supported || status.is_pane_granted(pane) {
            return Ok(StaleTccCleanupOutcome::Unchanged);
        }
        let Some(current_sig) =
            current_app_signing_requirement(app_path.or(status.app_bundle_path.as_deref()))
        else {
            return Ok(StaleTccCleanupOutcome::Unchanged);
        };
        let mut state = load_tcc_signature_state();
        let decision = evaluate_stale_tcc_before_open(&state, pane, &current_sig, false);
        match decision {
            StaleTccDecision::Keep => Ok(StaleTccCleanupOutcome::Unchanged),
            StaleTccDecision::ResetInitialUntrusted => {
                let targets = tcc_reset_targets_for_pane(pane, Some(DEFAULT_MACOS_BUNDLE_ID));
                run_tcc_reset_targets(&targets)?;
                apply_pane_cleaned(&mut state, pane, &current_sig);
                save_tcc_signature_state(&state);
                Ok(StaleTccCleanupOutcome::ClearedInitial)
            }
            StaleTccDecision::ResetAfterSignatureChange => {
                let targets = tcc_reset_targets_for_pane(pane, Some(DEFAULT_MACOS_BUNDLE_ID));
                run_tcc_reset_targets(&targets)?;
                apply_pane_cleaned(&mut state, pane, &current_sig);
                save_tcc_signature_state(&state);
                Ok(StaleTccCleanupOutcome::ClearedAfterSignatureChange)
            }
        }
    }

    pub fn reset_stale_permissions() -> Result<(), String> {
        let targets = tcc_reset_targets(Some(DEFAULT_MACOS_BUNDLE_ID));
        run_tcc_reset_targets(&targets)?;
        if let Some(current_sig) = current_app_signing_requirement(None) {
            let mut state = load_tcc_signature_state();
            apply_all_reset(&mut state, &current_sig);
            save_tcc_signature_state(&state);
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;

    pub fn check_permissions() -> MacOsPermissionStatus {
        MacOsPermissionStatus {
            app_bundle_path: resolve_app_bundle_path(),
            ..Default::default()
        }
    }

    pub(super) fn accessibility_title() -> &'static str {
        "辅助功能"
    }

    pub struct PermissionGuide;
    pub fn open_settings_pane(_: PermissionPane, _: bool) -> Option<PermissionGuide> {
        None
    }
    pub fn relaunch_app(_: Option<&Path>) -> bool {
        false
    }
    pub fn record_observed_permissions(_: &MacOsPermissionStatus) {}
    pub fn prepare_ungranted_pane_before_open(
        _: PermissionPane,
        _: Option<&Path>,
    ) -> Result<StaleTccCleanupOutcome, String> {
        Ok(StaleTccCleanupOutcome::Unchanged)
    }
    pub fn reset_stale_permissions() -> Result<(), String> {
        Err("当前平台不支持撤销 macOS TCC 权限授权".into())
    }
}

pub use platform::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn permission_flow_resolves_a_localized_accessibility_title() {
        // Cargo can run tests from build/<package>/<hash>/out, not alongside
        // the executable and its staged resources.
        let exe = std::env::current_exe().unwrap();
        let bundle = "PermissionFlow_PermissionFlow.bundle";
        if let Some(build) = exe.ancestors().find(|p| p.ends_with("build")) {
            let link = exe.parent().unwrap().join(bundle);
            if !link.exists() {
                std::os::unix::fs::symlink(build.parent().unwrap().join(bundle), link).unwrap();
            }
        }
        let name = PermissionPane::Accessibility.label_zh();
        if objc2::available!(macos = 27.3) {
            assert_eq!(name, "系统与App保护覆盖");
        } else if objc2::available!(macos = 27.0) {
            assert_eq!(name, "设备控制和数据访问");
        } else {
            assert_eq!(name, "辅助功能");
        }
    }

    #[test]
    fn resolves_nearest_app_ancestor() {
        for (exe, bundle) in [
            (
                "/Applications/Tuka.app/Contents/MacOS/tuka",
                "/Applications/Tuka.app",
            ),
            (
                "/Users/me/My Apps/Tuka Preview.app/Contents/Helpers/bin",
                "/Users/me/My Apps/Tuka Preview.app",
            ),
            (
                "/Outer.app/Contents/Helpers/Inner.app/Contents/MacOS/bin",
                "/Outer.app/Contents/Helpers/Inner.app",
            ),
            ("Tuka.APP/Contents/MacOS/tuka", "Tuka.APP"),
        ] {
            assert_eq!(
                resolve_app_bundle_path_from_exe(Path::new(exe)),
                Some(PathBuf::from(bundle))
            );
        }
        for exe in [
            "/src/target/debug/tuka",
            "/tmp/Tuka.app.backup/Contents/bin",
            "/tmp/executable.app",
            "tuka",
        ] {
            assert_eq!(
                resolve_app_bundle_path_from_exe(Path::new(exe)),
                None,
                "{exe}"
            );
        }
    }

    #[test]
    fn reports_missing_permissions() {
        let unsupported = MacOsPermissionStatus::default();
        assert!(unsupported.all_granted());
        assert!(unsupported.is_pane_granted(PermissionPane::Accessibility));
        assert!(unsupported.is_pane_granted(PermissionPane::ScreenRecording));
        assert_eq!(unsupported.missing_count(), 0);

        for (accessibility, screen_recording, missing) in [
            (false, false, 2),
            (true, false, 1),
            (false, true, 1),
            (true, true, 0),
        ] {
            let status = MacOsPermissionStatus {
                supported: true,
                accessibility,
                screen_recording,
                app_bundle_path: Some(PathBuf::from("/tmp/Tuka Preview.app")),
            };
            assert_eq!(
                status.is_pane_granted(PermissionPane::Accessibility),
                accessibility
            );
            assert_eq!(
                status.is_pane_granted(PermissionPane::ScreenRecording),
                screen_recording
            );
            assert_eq!(status.all_granted(), missing == 0);
            assert_eq!(status.missing_count(), missing);
        }
    }

    #[test]
    fn detects_permission_errors_in_live_payloads() {
        for text in [
            "AXIsProcessTrusted() returned false",
            "CGPreflightScreenCaptureAccess failed",
            "缺少 macOS 辅助功能权限",
            "缺少 macOS 屏幕录制权限",
            r#"{"code":"permission_denied","reason":"Accessibility"}"#,
            r#"{"code":"permission_denied","reason":"Screen Recording"}"#,
            "permission_denied: 辅助功能",
            "permission_denied: 屏幕录制",
        ] {
            assert!(payload_indicates_macos_permission_error(text), "{text}");
        }
        for text in [
            "",
            "permission_denied: open file",
            "Accessibility enabled",
            "Screen Recording available",
            "辅助功能已授权",
            "屏幕录制已授权",
            "tool_completed: success",
        ] {
            assert!(!payload_indicates_macos_permission_error(text), "{text}");
        }
    }

    #[test]
    fn builds_tcc_reset_targets_with_primary_and_legacy_helper() {
        let targets = tcc_reset_targets(None);
        assert_eq!(
            targets,
            vec![
                ("Accessibility", DEFAULT_MACOS_BUNDLE_ID.to_owned(), true),
                ("ScreenCapture", DEFAULT_MACOS_BUNDLE_ID.to_owned(), true),
                ("Accessibility", LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false),
                ("ScreenCapture", LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false),
            ]
        );
        assert_eq!(
            tcc_reset_targets_for_pane(PermissionPane::Accessibility, None),
            vec![
                ("Accessibility", DEFAULT_MACOS_BUNDLE_ID.to_owned(), true),
                ("Accessibility", LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false),
            ]
        );
        assert_eq!(
            tcc_reset_targets_for_pane(PermissionPane::ScreenRecording, None),
            vec![
                ("ScreenCapture", DEFAULT_MACOS_BUNDLE_ID.to_owned(), true),
                ("ScreenCapture", LEGACY_MAC_CTL_BUNDLE_ID.to_owned(), false),
            ]
        );
    }

    #[test]
    fn parses_cert_signed_and_adhoc_codesign_designated_requirements() {
        let cert_output = "\
Executable=/Applications/Tuka.app/Contents/MacOS/tuka
designated => identifier \"com.arloor.tuka\" and certificate leaf = H\"11796c990561e6d5f1ccba07c8bbf9fb39419cea\"
";
        assert_eq!(
            parse_codesign_designated_requirement(cert_output).as_deref(),
            Some(
                "identifier \"com.arloor.tuka\" and certificate leaf = H\"11796c990561e6d5f1ccba07c8bbf9fb39419cea\""
            )
        );

        let adhoc_output = "\
Executable=/Users/arloor/tuka/desktop/target/release/tuka
# designated => cdhash H\"11b1753b3853663ce263a7f7312eeefc945577db\"
";
        assert_eq!(
            parse_codesign_designated_requirement(adhoc_output).as_deref(),
            Some("cdhash H\"11b1753b3853663ce263a7f7312eeefc945577db\"")
        );

        assert_eq!(
            parse_codesign_designated_requirement("Executable=/bin/ls"),
            None
        );
    }

    #[test]
    fn detects_signature_change_per_pane_without_wiping_fresh_screen_recording_grant() {
        let cert_a = "identifier \"com.arloor.tuka\" and certificate leaf = H\"aaaa\"";
        let cert_b = "identifier \"com.arloor.tuka\" and certificate leaf = H\"bbbb\"";

        // 1. Initial launch with cert A: both granted.
        let mut state = TccSignatureState::default();
        let granted_both = MacOsPermissionStatus {
            supported: true,
            accessibility: true,
            screen_recording: true,
            app_bundle_path: None,
        };
        assert!(apply_observed_permissions(
            &mut state,
            &granted_both,
            cert_a
        ));
        assert_eq!(state.accessibility.as_deref(), Some(cert_a));
        assert_eq!(state.screen_recording.as_deref(), Some(cert_a));
        assert_eq!(state.last_signature.as_deref(), Some(cert_a));

        // 2. Upgraded to cert B: neither is granted; observing must NOT erase cert A history.
        let ungranted_both = MacOsPermissionStatus {
            supported: true,
            accessibility: false,
            screen_recording: false,
            app_bundle_path: None,
        };
        assert!(!apply_observed_permissions(
            &mut state,
            &ungranted_both,
            cert_b
        ));
        assert_eq!(state.accessibility.as_deref(), Some(cert_a));
        assert_eq!(state.screen_recording.as_deref(), Some(cert_a));

        // 3. Clicking Accessibility detects signature change and cleans only Accessibility.
        assert_eq!(
            evaluate_stale_tcc_before_open(&state, PermissionPane::Accessibility, cert_b, false),
            StaleTccDecision::ResetAfterSignatureChange
        );
        apply_pane_cleaned(&mut state, PermissionPane::Accessibility, cert_b);
        assert_eq!(state.accessibility.as_deref(), Some(cert_b));
        assert_eq!(state.screen_recording.as_deref(), Some(cert_a));

        // 4. Clicking ScreenRecording next STILL detects signature change independently.
        assert_eq!(
            evaluate_stale_tcc_before_open(&state, PermissionPane::ScreenRecording, cert_b, false),
            StaleTccDecision::ResetAfterSignatureChange
        );
        apply_pane_cleaned(&mut state, PermissionPane::ScreenRecording, cert_b);
        assert_eq!(state.screen_recording.as_deref(), Some(cert_b));
        assert_eq!(state.last_signature.as_deref(), Some(cert_b));

        // 5. Clicking ScreenRecording again before restarting Tuka (still cached false) must NOT wipe fresh grant.
        assert_eq!(
            evaluate_stale_tcc_before_open(&state, PermissionPane::ScreenRecording, cert_b, false),
            StaleTccDecision::Keep
        );

        // 6. Already granted pane is never reset even if signatures differed.
        assert_eq!(
            evaluate_stale_tcc_before_open(&state, PermissionPane::Accessibility, cert_a, true),
            StaleTccDecision::Keep
        );

        // 7. Partial history (only Accessibility previously granted under cert A) still catches
        //    signature change on ScreenRecording via last_signature, while same-cert stays Keep.
        let mut partial = TccSignatureState::default();
        let only_ax = MacOsPermissionStatus {
            supported: true,
            accessibility: true,
            screen_recording: false,
            app_bundle_path: None,
        };
        apply_observed_permissions(&mut partial, &only_ax, cert_a);
        assert_eq!(
            evaluate_stale_tcc_before_open(
                &partial,
                PermissionPane::ScreenRecording,
                cert_a,
                false
            ),
            StaleTccDecision::Keep
        );
        assert_eq!(
            evaluate_stale_tcc_before_open(
                &partial,
                PermissionPane::ScreenRecording,
                cert_b,
                false
            ),
            StaleTccDecision::ResetAfterSignatureChange
        );

        // 8. Brand-new state with live-untrusted Accessibility clears silently once.
        assert_eq!(
            evaluate_stale_tcc_before_open(
                &TccSignatureState::default(),
                PermissionPane::Accessibility,
                cert_b,
                false
            ),
            StaleTccDecision::ResetInitialUntrusted
        );
    }
}
