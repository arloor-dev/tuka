use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use serde_json::Value;
use android_bff::app::router::create_router;
use android_bff::app::state::AppState;
use tower::ServiceExt;

pub mod tls;

#[allow(dead_code)]
pub fn test_app() -> axum::Router {
    create_router(AppState::test_default())
}

#[allow(dead_code)]
pub async fn request_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let payload = body
        .map(|v| serde_json::to_vec(&v).expect("serialize request body"))
        .unwrap_or_default();

    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");

    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }

    let response = app
        .clone()
        .oneshot(req.body(Body::from(payload)).expect("build request"))
        .await
        .expect("request should succeed");

    let status = response.status();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .expect("read body")
        .to_bytes();
    let body: Value = serde_json::from_slice(&bytes).expect("valid json response");
    (status, body)
}

#[allow(dead_code)]
pub async fn request_binary(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, Vec<u8>, axum::http::HeaderMap) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }

    let response = app
        .clone()
        .oneshot(req.body(Body::empty()).expect("build request"))
        .await
        .expect("request should succeed");

    let status = response.status();
    let headers = response.headers().clone();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .expect("read body")
        .to_bytes();

    (status, bytes.to_vec(), headers)
}
