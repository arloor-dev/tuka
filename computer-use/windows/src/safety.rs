use crate::models::{CtlError, CtlResult, WindowInfo};

const BLOCKED_BUNDLE_PREFIXES: &[&str] = &[
    // Windows security, settings & credential hosts
    "systemsettings",
    "sechealthui",
    "credentialuibroker",
    "consent",
    "lsass",
    "mmcsnapin",
    // Cross-platform password managers
    "1password",
    "bitwarden",
    "keepassxc",
    "keepass",
    "lastpass",
    "dashlane",
    "enpass",
    "roboform",
    // macOS identifiers kept for parity
    "com.apple.keychainaccess",
    "com.apple.systempreferences",
    "com.apple.settings",
    "com.apple.securityagent",
    "com.apple.coreauthui",
    "com.apple.passwords",
    "com.agilebits.onepassword",
    "com.bitwarden.",
    "org.keepassxc.",
    "com.lastpass.",
    "com.dashlane.",
];

const BLOCKED_APP_NAMES: &[&str] = &[
    "systemsettings",
    "system settings",
    "system preferences",
    "windows security",
    "windows 安全中心",
    "系统设置",
    "系统偏好设置",
    "设置",
    "settings",
    "keychain access",
    "钥匙串访问",
    "passwords",
    "密码",
    "1password",
    "bitwarden",
    "keepassxc",
    "keepass",
    "lastpass",
    "dashlane",
    "securityagent",
    "coreauthui",
    "credentialuibroker",
    "sechealthui",
    "consent",
];

#[cfg(test)]
pub fn is_sensitive(window: &WindowInfo) -> bool {
    is_sensitive_app(&window.app_name, &window.bundle_id)
}

fn is_sensitive_app(app_name: &str, bundle_id: &str) -> bool {
    let bid = bundle_id.trim().to_ascii_lowercase();
    let bid_stem = bid.strip_suffix(".exe").unwrap_or(&bid);
    for prefix in BLOCKED_BUNDLE_PREFIXES {
        if bid == *prefix
            || bid.starts_with(prefix)
            || bid_stem == *prefix
            || bid_stem.starts_with(prefix)
        {
            return true;
        }
    }

    let app = app_name.trim().to_ascii_lowercase();
    let app_stem = app.strip_suffix(".exe").unwrap_or(&app);
    for blocked in BLOCKED_APP_NAMES {
        if app == *blocked || app_stem == *blocked {
            return true;
        }
    }
    false
}

pub fn check_allowed(window: &WindowInfo, allow_sensitive: bool) -> CtlResult<()> {
    check_allowed_app(&window.app_name, &window.bundle_id, allow_sensitive)
}

pub(crate) fn check_allowed_app(
    app_name: &str,
    bundle_id: &str,
    allow_sensitive: bool,
) -> CtlResult<()> {
    if !allow_sensitive && is_sensitive_app(app_name, bundle_id) {
        return Err(CtlError::new(
            "blocked_sensitive_app",
            format!(
                "出于安全策略，默认禁止操作敏感系统/密码应用：{} ({})。如确需操作请显式传入 --allow-sensitive。",
                app_name, bundle_id
            ),
        ));
    }
    Ok(())
}
