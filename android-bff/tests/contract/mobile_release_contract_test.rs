use axum::http::{Method, StatusCode};

use crate::common::{request_binary, request_json, test_app};

#[tokio::test]
async fn app_release_contract_success() {
    let app = test_app();

    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/mobile/app-release?currentVersion=9.9.9&currentVersionCode=100",
        None,
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["data"]["latestChannel"], "stable");
    assert!(body["data"]["latestVersion"].is_string());
    assert_eq!(body["data"]["currentVersionCode"], 100);
    assert!(body["data"]["latestVersionCode"].is_number());
    assert_eq!(body["data"]["hasUpdate"], true);
}

#[tokio::test]
async fn app_release_contract_keeps_legacy_semver_compatibility() {
    let app = test_app();

    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/mobile/app-release?currentVersion=1.0.0",
        None,
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["currentVersionCode"], serde_json::Value::Null);
    assert_eq!(body["data"]["hasUpdate"], true);
}

#[tokio::test]
async fn app_release_apk_contract_binary_headers() {
    let app = test_app();

    let (status, bytes, headers) = request_binary(
        &app,
        Method::GET,
        "/api/mobile/app-release-apk?tag=v1.1.0%2Bcode.110",
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert!(!bytes.is_empty());
    assert!(headers
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .contains("release.apk"));
}

#[tokio::test]
async fn app_release_channel_contract() {
    let app = test_app();
    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/mobile/app-release?channel=alpha&currentVersion=1.1.0-alpha.3",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["currentVersion"], "1.1.0-alpha.3");
    assert_eq!(body["data"]["hasUpdate"], true);
    let (status, _) = request_json(
        &app,
        Method::GET,
        "/api/mobile/app-release?channel=beta",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
