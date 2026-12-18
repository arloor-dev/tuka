use axum::extract::Request;
use axum::middleware::{from_fn, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use tracing::info;

use crate::app::error::next_request_id;
use crate::app::state::AppState;

pub mod app_release;
pub mod app_release_apk;
pub mod login;
pub mod logout;
pub mod me;
pub mod stock_rank;
pub mod stocks;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/mobile/login",
            post(login::login).get(login::method_not_allowed),
        )
        .route("/api/mobile/me", get(me::get_me))
        .route(
            "/api/mobile/logout",
            post(logout::logout).get(logout::method_not_allowed),
        )
        .route(
            "/api/mobile/stocks",
            get(stocks::get_stocks).post(stocks::save_stocks),
        )
        .route("/api/mobile/stock-rank", get(stock_rank::get_stock_rank))
        .route(
            "/api/mobile/app-release",
            get(app_release::check_app_release),
        )
        .route(
            "/api/mobile/app-release-apk",
            get(app_release_apk::download_apk),
        )
        .layer(from_fn(with_request_id))
}

async fn with_request_id(mut request: Request, next: Next) -> Response {
    let request_id = request
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned)
        .unwrap_or_else(next_request_id);

    let method = request.method().clone();
    let path = request.uri().path().to_string();

    if let Ok(value) = axum::http::HeaderValue::from_str(&request_id) {
        request.headers_mut().insert("x-request-id", value);
    }

    let mut response = next.run(request).await;

    if let Ok(value) = axum::http::HeaderValue::from_str(&request_id) {
        response.headers_mut().insert("x-request-id", value);
    }

    info!(
        request_id = %request_id,
        method = %method,
        path = %path,
        status = response.status().as_u16(),
        "mobile request completed"
    );

    response
}
