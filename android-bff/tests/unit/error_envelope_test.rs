use axum::response::IntoResponse;
use http_body_util::BodyExt;
use android_bff::app::error::ApiError;

#[tokio::test]
async fn error_envelope_contains_ok_false() {
    let response = ApiError::bad_request("bad").into_response();
    assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);

    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect")
        .to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

    assert_eq!(body["ok"], false);
    assert_eq!(body["message"], "bad");
}
