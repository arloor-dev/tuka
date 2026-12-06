use axum::http::{Method, StatusCode};
use serde_json::json;

use crate::common::{request_json, test_app};

async fn token(app: &axum::Router) -> String {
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
async fn stocks_rank_e2e_flow() {
    let app = test_app();
    let tk = token(&app).await;

    let (get_status, _) =
        request_json(&app, Method::GET, "/api/mobile/stocks", None, Some(&tk)).await;
    assert_eq!(get_status, StatusCode::OK);

    let (save_status, save_body) = request_json(
        &app,
        Method::POST,
        "/api/mobile/stocks",
        Some(json!({"stocks":[{"code":"sh600000","count":20}]})),
        Some(&tk),
    )
    .await;
    assert_eq!(save_status, StatusCode::OK);
    assert_eq!(save_body["data"][0]["code"], "sh600000");

    let (rank_status, rank_body) = request_json(
        &app,
        Method::GET,
        "/api/mobile/stock-rank?date=2026-01-01&name=Ping",
        None,
        None,
    )
    .await;
    assert_eq!(rank_status, StatusCode::OK);
    assert_eq!(rank_body["ok"], true);
}
