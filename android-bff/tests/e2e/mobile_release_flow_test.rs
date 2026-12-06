use axum::http::{Method, StatusCode};

use crate::common::{request_binary, request_json, test_app};

#[tokio::test]
async fn release_e2e_check_and_download() {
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
    assert_eq!(body["data"]["hasUpdate"], true);

    let (apk_status, bytes, _) = request_binary(
        &app,
        Method::GET,
        "/api/mobile/app-release-apk?tag=v1.1.0%2Bcode.110",
        None,
    )
    .await;
    assert_eq!(apk_status, StatusCode::OK);
    assert!(!bytes.is_empty());
}
