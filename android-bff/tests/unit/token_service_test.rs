use android_bff::domain::auth::MobileUser;
use android_bff::service::token_service::TokenService;

#[test]
fn issue_and_verify_token_success() {
    let service = TokenService::with_ttl("secret".to_string(), 3600);
    let user = MobileUser {
        id: "1".to_string(),
        user_id: "demo@example.com".to_string(),
        username: "demo".to_string(),
        email: "demo@example.com".to_string(),
    };

    let token = service.issue_token(&user).expect("issue token");
    let parsed = service.verify_token(&token).expect("verify token");
    assert_eq!(parsed.user_id, user.user_id);
}

#[test]
fn verify_invalid_token_fails() {
    let service = TokenService::with_ttl("secret".to_string(), 3600);
    let err = service.verify_token("not-a-token").expect_err("must fail");
    assert_eq!(err.status, axum::http::StatusCode::UNAUTHORIZED);
}
