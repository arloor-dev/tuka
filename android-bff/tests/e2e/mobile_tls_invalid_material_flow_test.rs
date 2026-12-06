use android_bff::app::error::TlsStartupErrorCode;
use android_bff::app::tls::TlsRuntimeConfig;

#[tokio::test]
async fn tls_e2e_invalid_material_blocks_startup() {
    let runtime = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some("/tmp/invalid-cert.crt".into()),
        key_path: Some("/tmp/invalid-key.key".into()),
    };

    let err = runtime
        .validate()
        .expect_err("invalid TLS material should fail");
    assert_eq!(err.code, TlsStartupErrorCode::CertReadError);
}
