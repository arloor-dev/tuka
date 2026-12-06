use axum::http::{Method, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::json;
use android_bff::domain::auth::{MobileUser, TokenPayload};
use android_bff::service::token_service::TokenService;

use crate::common::{request_json, test_app};

#[tokio::test]
async fn login_contract_success_and_me_logout_contract() {
    let app = test_app();

    let (status, login_body) = request_json(
        &app,
        Method::POST,
        "/api/mobile/login",
        Some(json!({"username":"demo@example.com","password":"password123"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(login_body["ok"], true);

    let token = login_body["token"].as_str().expect("token exists");

    let (me_status, me_body) =
        request_json(&app, Method::GET, "/api/mobile/me", None, Some(token)).await;
    assert_eq!(me_status, StatusCode::OK);
    assert_eq!(me_body["ok"], true);
    assert!(me_body["user"]["userId"].is_string());
    let renewed_token = me_body["token"].as_str().expect("renewed token");
    let (renewed_status, _) = request_json(
        &app,
        Method::GET,
        "/api/mobile/me",
        None,
        Some(renewed_token),
    )
    .await;
    assert_eq!(renewed_status, StatusCode::OK);

    let (logout_status, logout_body) =
        request_json(&app, Method::POST, "/api/mobile/logout", None, Some(token)).await;
    assert_eq!(logout_status, StatusCode::OK);
    assert_eq!(logout_body["ok"], true);
}

#[tokio::test]
async fn login_get_returns_405_and_invalid_credentials_401() {
    let app = test_app();

    let (status, body) = request_json(&app, Method::GET, "/api/mobile/login", None, None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(body["ok"], false);

    let (status, body) = request_json(
        &app,
        Method::POST,
        "/api/mobile/login",
        Some(json!({"username":"demo@example.com","password":"wrong"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["ok"], false);
}

#[tokio::test]
async fn me_renews_valid_sessions_but_rejects_expired_or_forged_tokens() {
    let app = test_app();
    let user = MobileUser {
        id: "1".into(),
        user_id: "demo@example.com".into(),
        username: "demo".into(),
        email: "demo@example.com".into(),
    };
    let short_lived = TokenService::with_ttl("test-secret".into(), 60)
        .issue_token(&user)
        .unwrap();
    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/mobile/me",
        None,
        Some(&short_lived),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let decode = |token: &str| -> TokenPayload {
        serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(token.split('.').nth(1).unwrap())
                .unwrap(),
        )
        .unwrap()
    };
    let renewed = body["token"].as_str().unwrap();
    assert!(decode(renewed).exp > decode(&short_lived).exp + 23 * 60 * 60);
    assert_eq!(
        TokenService::new("test-secret".into())
            .verify_token(renewed)
            .unwrap(),
        user
    );

    for (secret, ttl) in [("test-secret", -60), ("wrong-secret", 60)] {
        let invalid = TokenService::with_ttl(secret.into(), ttl)
            .issue_token(&user)
            .unwrap();
        let (status, body) =
            request_json(&app, Method::GET, "/api/mobile/me", None, Some(&invalid)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body.get("token").is_none());
    }
}
