use android_bff::app::tls::TlsRuntimeConfig;

use crate::common::tls::TlsFixture;

#[test]
fn same_certificate_keeps_same_fingerprint() {
    let fixture = TlsFixture::valid("localhost");
    let cfg = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some(fixture.cert_path.clone()),
        key_path: Some(fixture.key_path.clone()),
    };

    let first = cfg
        .validate()
        .expect("first validation")
        .expect("tls enabled");
    let second = cfg
        .validate()
        .expect("second validation")
        .expect("tls enabled");
    assert_eq!(first.fingerprint_sha256, second.fingerprint_sha256);
}

#[test]
fn rotated_certificate_changes_fingerprint() {
    let first = TlsFixture::valid("localhost");
    let second = TlsFixture::valid("localhost");

    let first_cfg = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some(first.cert_path),
        key_path: Some(first.key_path),
    };
    let second_cfg = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some(second.cert_path),
        key_path: Some(second.key_path),
    };

    let first_fp = first_cfg
        .validate()
        .expect("validate first cert")
        .expect("tls enabled")
        .fingerprint_sha256;
    let second_fp = second_cfg
        .validate()
        .expect("validate second cert")
        .expect("tls enabled")
        .fingerprint_sha256;
    assert_ne!(first_fp, second_fp);
}
