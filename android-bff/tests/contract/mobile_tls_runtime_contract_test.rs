use android_bff::app::tls::TlsRuntimeConfig;

use crate::common::tls::TlsFixture;

#[test]
fn tls_runtime_contract_defines_required_modes_and_envs() {
    let contract =
        include_str!("../../specs/002-tls-secret-support/contracts/tls-runtime-contract.yaml");
    assert!(contract.contains("name: compatibility"));
    assert!(contract.contains("name: tls-enabled"));
    assert!(contract.contains("certPathEnv: TLS_CERT_PATH"));
    assert!(contract.contains("keyPathEnv: TLS_KEY_PATH"));
    assert!(contract.contains("tls_startup_validated"));
    assert!(contract.contains("tls_startup_failed"));
}

#[test]
fn tls_enabled_runtime_accepts_valid_secret_material_paths() {
    let fixture = TlsFixture::valid("localhost");
    let runtime = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some(fixture.cert_path),
        key_path: Some(fixture.key_path),
    };
    let validated = runtime.validate().expect("validate runtime");
    assert!(validated.is_some());
}
