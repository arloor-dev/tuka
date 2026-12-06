use android_bff::app::error::TlsStartupErrorCode;
use android_bff::app::tls::TlsRuntimeConfig;

use crate::common::tls::TlsFixture;

#[test]
fn missing_cert_or_key_path_fails_fast() {
    let missing_cert = TlsRuntimeConfig {
        enabled: true,
        cert_path: None,
        key_path: Some("tests/fixtures/tls/tls.key".into()),
    };
    let err = missing_cert
        .validate()
        .expect_err("missing cert path should fail");
    assert_eq!(err.code, TlsStartupErrorCode::MissingCertPath);

    let missing_key = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some("tests/fixtures/tls/tls.crt".into()),
        key_path: None,
    };
    let err = missing_key
        .validate()
        .expect_err("missing key path should fail");
    assert_eq!(err.code, TlsStartupErrorCode::MissingKeyPath);
}

#[test]
fn invalid_pem_and_mismatch_fail_with_reason_code() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cert_path = temp.path().join("tls.crt");
    let key_path = temp.path().join("tls.key");
    std::fs::write(&cert_path, b"not-a-pem-cert").expect("write cert");
    std::fs::write(&key_path, b"not-a-pem-key").expect("write key");

    let invalid = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some(cert_path),
        key_path: Some(key_path),
    };
    let err = invalid.validate().expect_err("invalid pem should fail");
    assert_eq!(err.code, TlsStartupErrorCode::CertParseError);

    let first = TlsFixture::valid("localhost");
    let second = TlsFixture::valid("localhost");
    let mismatch = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some(first.cert_path),
        key_path: Some(second.key_path),
    };
    let err = mismatch
        .validate()
        .expect_err("mismatched pair should fail");
    assert_eq!(err.code, TlsStartupErrorCode::CertKeyMismatch);
}

#[test]
fn expired_certificate_returns_expired_reason_code() {
    let fixture = TlsFixture::expired("localhost");
    let cfg = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some(fixture.cert_path),
        key_path: Some(fixture.key_path),
    };

    let err = cfg.validate().expect_err("expired cert should fail");
    assert_eq!(err.code, TlsStartupErrorCode::CertExpired);
}
