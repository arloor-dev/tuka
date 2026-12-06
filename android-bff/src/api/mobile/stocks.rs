use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::Json;
use serde_json::json;
use tracing::{info, warn};

use crate::app::error::{ApiError, AppResult};
use crate::app::state::AppState;
use crate::domain::stocks::{validate_stocks, SaveStocksRequest};

pub async fn get_stocks(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Json<serde_json::Value>> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let stocks = state.stocks_service.get_stocks(&user.user_id).await?;
    info!(
        user_id = user.user_id,
        count = stocks.len(),
        "mobile get stocks success"
    );
    Ok(Json(json!({ "ok": true, "data": stocks })))
}

pub async fn save_stocks(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Json<serde_json::Value>> {
    let user = state.auth_service.authenticate_headers(request.headers())?;

    let body = to_bytes(request.into_body(), usize::MAX)
        .await
        .map_err(|_| ApiError::bad_request("Invalid JSON body"))?;
    let req: SaveStocksRequest =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("Invalid JSON body"))?;

    let normalized = validate_stocks(&req.stocks)?;
    let saved = state
        .stocks_service
        .save_stocks(&user.user_id, &normalized)
        .await?;
    info!(
        user_id = user.user_id,
        count = saved.len(),
        "mobile save stocks success"
    );
    Ok(Json(json!({ "ok": true, "data": saved })))
}

pub fn log_stock_error(user_id: &str, message: &str) {
    warn!(
        user_id = user_id,
        reason = message,
        "mobile stocks operation failed"
    );
}
