use axum::routing::get;
use axum::{Json, Router};

use crate::api::mobile;
use crate::app::state::AppState;

pub fn create_router(state: AppState) -> Router {
    Router::new()
        .route(
            "/healthz",
            get(|| async { Json(serde_json::json!({ "ok": true })) }),
        )
        .merge(mobile::routes())
        .with_state(state)
}
