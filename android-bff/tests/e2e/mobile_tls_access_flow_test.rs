use reqwest::StatusCode;
use serde_json::Value;
use android_bff::app::router::create_router;
use android_bff::app::state::AppState;

use crate::common::tls::{spawn_tls_app, TlsFixture};

#[tokio::test]
async fn tls_e2e_https_access_succeeds_and_http_is_rejected() {
    let fixture = TlsFixture::valid("localhost");
    let app = create_router(AppState::test_default());
    let (addr, handle) = spawn_tls_app(app, &fixture).await;

    let https_client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .expect("build https client");
    let https_resp = https_client
        .get(format!("https://{addr}/healthz"))
        .send()
        .await
        .expect("https request");
    assert_eq!(https_resp.status(), StatusCode::OK);
    let body: Value = https_resp.json().await.expect("json body");
    assert_eq!(body["ok"], true);

    let http_client = reqwest::Client::new();
    let http_result = http_client
        .get(format!("http://{addr}/healthz"))
        .send()
        .await;
    assert!(
        http_result.is_err(),
        "plaintext HTTP should be rejected in TLS mode"
    );

    handle.abort();
}
