use reqwest::StatusCode;
use android_bff::app::router::create_router;
use android_bff::app::state::AppState;
use android_bff::app::tls::TlsRuntimeConfig;

use crate::common::tls::{spawn_tls_app, TlsFixture};

#[tokio::test]
async fn tls_e2e_rotation_changes_fingerprint_and_keeps_service_available() {
    let first_fixture = TlsFixture::valid("localhost");
    let first_cfg = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some(first_fixture.cert_path.clone()),
        key_path: Some(first_fixture.key_path.clone()),
    };
    let first_fp = first_cfg
        .validate()
        .expect("validate first cfg")
        .expect("tls enabled")
        .fingerprint_sha256;

    let app = create_router(AppState::test_default());
    let (first_addr, first_handle) = spawn_tls_app(app, &first_fixture).await;
    let https_client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .expect("build client");
    let first_status = https_client
        .get(format!("https://{first_addr}/healthz"))
        .send()
        .await
        .expect("first https request")
        .status();
    assert_eq!(first_status, StatusCode::OK);
    first_handle.abort();

    let second_fixture = TlsFixture::valid("localhost");
    let second_cfg = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some(second_fixture.cert_path.clone()),
        key_path: Some(second_fixture.key_path.clone()),
    };
    let second_fp = second_cfg
        .validate()
        .expect("validate second cfg")
        .expect("tls enabled")
        .fingerprint_sha256;

    let rotated_app = create_router(AppState::test_default());
    let (second_addr, second_handle) = spawn_tls_app(rotated_app, &second_fixture).await;
    let second_status = https_client
        .get(format!("https://{second_addr}/healthz"))
        .send()
        .await
        .expect("second https request")
        .status();
    assert_eq!(second_status, StatusCode::OK);
    assert_ne!(
        first_fp, second_fp,
        "rotation should load a new certificate fingerprint"
    );

    second_handle.abort();
}
