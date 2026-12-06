use axum::extract::DefaultBodyLimit;
use axum::extract::Request;
use axum::middleware::{from_fn, Next};
use axum::response::Response;
use axum::routing::{any, get, post};
use axum::Router;
use tracing::info;

use crate::app::error::next_request_id;
use crate::app::state::AppState;

pub mod agent;
pub mod app_release;
pub mod app_release_apk;
pub mod login;
pub mod logout;
pub mod me;
pub mod stock_rank;
pub mod stocks;
pub mod tuka_proxy;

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
        .route("/api/agent/sessions", get(agent::list_sessions))
        .route(
            "/api/agent/settings",
            get(agent::get_settings).patch(agent::update_settings),
        )
        .route(
            "/api/agent/sessions/:session_id",
            get(agent::get_session)
                .patch(agent::rename_session)
                .delete(agent::delete_session),
        )
        .route(
            "/api/agent/sessions/:session_id/rollback",
            post(agent::rollback_session),
        )
        .route(
            "/api/agent/sessions/:session_id/cancel",
            post(agent::cancel_run),
        )
        .route(
            "/api/agent/sessions/:session_id/share",
            post(agent::share_session).delete(agent::unshare_session),
        )
        .route(
            "/api/agent/sessions/:session_id/run_events",
            get(agent::get_run_events),
        )
        .route("/api/agent/skills", get(agent::list_skills))
        .route("/api/agent/skills/:name", get(agent::get_skill))
        .route(
            "/api/agent/feishu/bind",
            get(agent::get_feishu_bind).delete(agent::delete_feishu_bind),
        )
        .route(
            "/api/agent/schedules",
            get(agent::list_schedules).post(agent::create_schedule),
        )
        .route(
            "/api/agent/schedules/:id",
            get(agent::get_schedule)
                .put(agent::update_schedule)
                .delete(agent::delete_schedule),
        )
        .route("/api/agent/schedules/:id/run", post(agent::run_schedule))
        .route("/api/agent/memories", get(agent::list_memories))
        .route(
            "/api/agent/memories/files/*path",
            get(agent::get_memory_file)
                .put(agent::put_memory_file)
                .delete(agent::delete_memory_file),
        )
        .route("/api/agent/run_sse", post(agent::run_sse))
        .route("/api/agent/image_proxy", get(agent::image_proxy))
        .route(
            "/api/agent/media",
            post(agent::upload_media).layer(DefaultBodyLimit::max(11 * 1024 * 1024)),
        )
        .route(
            "/api/agent/tuka/*path",
            any(tuka_proxy::proxy_tuka).layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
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
