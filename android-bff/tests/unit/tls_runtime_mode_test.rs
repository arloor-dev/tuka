use std::sync::{Mutex, OnceLock};

use android_bff::app::error::TlsStartupErrorCode;
use android_bff::app::tls::TlsRuntimeConfig;

use crate::common::tls::TlsFixture;

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[test]
fn tls_mode_defaults_to_compatibility() {
    let _guard = env_lock().lock().expect("lock env");
    std::env::remove_var("TLS_ENABLED");
    std::env::remove_var("TLS_CERT_PATH");
    std::env::remove_var("TLS_KEY_PATH");

    let cfg = TlsRuntimeConfig::from_env().expect("parse env");
    assert!(!cfg.enabled);
    assert_eq!(cfg.mode_name(), "compatibility");
}

#[test]
fn tls_mode_enabled_with_valid_fixture() {
    let fixture = TlsFixture::valid("localhost");

    let _guard = env_lock().lock().expect("lock env");
    std::env::set_var("TLS_ENABLED", "true");
    std::env::set_var("TLS_CERT_PATH", fixture.cert_path.as_os_str());
    std::env::set_var("TLS_KEY_PATH", fixture.key_path.as_os_str());

    let cfg = TlsRuntimeConfig::from_env().expect("parse env");
    assert!(cfg.enabled);
    assert_eq!(cfg.mode_name(), "tls-enabled");
    let validated = cfg.validate().expect("validate").expect("enabled config");
    assert!(!validated.fingerprint_sha256.is_empty());
}

#[test]
fn invalid_tls_enabled_value_returns_reason_code() {
    let _guard = env_lock().lock().expect("lock env");
    std::env::set_var("TLS_ENABLED", "not-a-bool");
    std::env::remove_var("TLS_CERT_PATH");
    std::env::remove_var("TLS_KEY_PATH");

    let err = TlsRuntimeConfig::from_env().expect_err("should fail for invalid value");
    assert_eq!(err.code, TlsStartupErrorCode::InvalidTlsEnabled);
}
