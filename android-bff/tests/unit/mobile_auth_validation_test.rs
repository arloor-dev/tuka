use axum::http::HeaderMap;
use serde_json::json;
use android_bff::domain::auth::{extract_bearer_token, parse_login_request, parse_query_pairs};

#[test]
fn login_payload_requires_username_and_password() {
    let err = parse_login_request(json!({"username": ""})).expect_err("invalid payload");
    assert_eq!(err.status, axum::http::StatusCode::BAD_REQUEST);
}

#[test]
fn login_payload_parses_and_trims_username() {
    let req = parse_login_request(json!({"username": "  demo@example.com ", "password": "pwd"}))
        .expect("valid payload");
    assert_eq!(req.username, "demo@example.com");
    assert_eq!(req.password, "pwd");
}

#[test]
fn bearer_extraction_rejects_missing_header() {
    let headers = HeaderMap::new();
    let err = extract_bearer_token(&headers).expect_err("must fail");
    assert_eq!(err.status, axum::http::StatusCode::UNAUTHORIZED);
}

#[test]
fn query_parser_decodes_release_tag_build_metadata() {
    let query = parse_query_pairs(Some("tag=v1.1.20%2Bcode.118"));

    assert_eq!(
        query.get("tag").map(String::as_str),
        Some("v1.1.20+code.118")
    );
}
