use android_bff::app::error::TlsStartupErrorCode;
use android_bff::app::tls::TlsRuntimeConfig;

#[test]
fn startup_failure_contract_has_reason_code_for_missing_paths() {
    let runtime = TlsRuntimeConfig {
        enabled: true,
        cert_path: None,
        key_path: None,
    };
    let err = runtime.validate().expect_err("missing paths must fail");
    assert_eq!(err.code, TlsStartupErrorCode::MissingCertPath);
}

#[test]
fn startup_failure_contract_has_reason_code_for_missing_files() {
    let runtime = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some("/tmp/not-exists-cert.crt".into()),
        key_path: Some("/tmp/not-exists-key.key".into()),
    };
    let err = runtime
        .validate()
        .expect_err("non-existing cert should fail");
    assert_eq!(err.code, TlsStartupErrorCode::CertReadError);
}

#[test]
fn startup_failure_contract_defines_reason_code_requirement() {
    let contract =
        include_str!("../../specs/002-tls-secret-support/contracts/tls-runtime-contract.yaml");
    assert!(contract.contains("includeReasonCodeOnFailure: true"));
    assert!(contract.contains("readiness: blocked"));
}
