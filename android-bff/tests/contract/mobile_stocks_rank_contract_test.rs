use axum::http::{Method, StatusCode};
use serde_json::json;

use crate::common::{request_json, test_app};

async fn login_token(app: &axum::Router) -> String {
    let (_, body) = request_json(
        app,
        Method::POST,
        "/api/mobile/login",
        Some(json!({"username":"demo@example.com","password":"password123"})),
        None,
    )
    .await;
    body["token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn stocks_contract_get_and_post() {
    let app = test_app();
    let token = login_token(&app).await;

    let (status, body) =
        request_json(&app, Method::GET, "/api/mobile/stocks", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);

    let (status, body) = request_json(
        &app,
        Method::POST,
        "/api/mobile/stocks",
        Some(json!({"stocks":[{"code":"sz000001","count":10}]})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["data"][0]["code"], "sz000001");
}

#[tokio::test]
async fn stock_rank_contract_valid_and_invalid_date() {
    let app = test_app();

    let (ok_status, ok_body) = request_json(
        &app,
        Method::GET,
        "/api/mobile/stock-rank?date=2026-01-01&distinctCode=true",
        None,
        None,
    )
    .await;
    assert_eq!(ok_status, StatusCode::OK);
    assert_eq!(ok_body["ok"], true);

    let (bad_status, bad_body) = request_json(
        &app,
        Method::GET,
        "/api/mobile/stock-rank?date=2026/01/01",
        None,
        None,
    )
    .await;
    assert_eq!(bad_status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_body["ok"], false);
}

#[tokio::test]
async fn stock_rank_contract_filters_name_with_decoded_query() {
    let app = test_app();

    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/mobile/stock-rank?name=Ping",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["data"][0]["name"], "PingAn");

    let (_, empty_body) = request_json(
        &app,
        Method::GET,
        "/api/mobile/stock-rank?name=%E4%B8%8D%E5%AD%98%E5%9C%A8",
        None,
        None,
    )
    .await;
    assert_eq!(empty_body["data"].as_array().map(Vec::len), Some(0));
}
