use axum::http::{Method, StatusCode};
use serde_json::json;

use crate::common::{request_json, test_app};

#[tokio::test]
async fn auth_e2e_login_me_logout_and_invalid_me() {
    let app = test_app();

    let (login_status, login_body) = request_json(
        &app,
        Method::POST,
        "/api/mobile/login",
        Some(json!({"username":"demo@example.com","password":"password123"})),
        None,
    )
    .await;
    assert_eq!(login_status, StatusCode::OK);

    let token = login_body["token"].as_str().expect("token");

    let (me_status, _) = request_json(&app, Method::GET, "/api/mobile/me", None, Some(token)).await;
    assert_eq!(me_status, StatusCode::OK);

    let (logout_status, _) =
        request_json(&app, Method::POST, "/api/mobile/logout", None, Some(token)).await;
    assert_eq!(logout_status, StatusCode::OK);

    let (bad_me_status, _) =
        request_json(&app, Method::GET, "/api/mobile/me", None, Some("bad-token")).await;
    assert_eq!(bad_me_status, StatusCode::UNAUTHORIZED);
}
