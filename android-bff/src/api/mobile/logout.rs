use axum::extract::{Request, State};
use axum::Json;
use tracing::info;

use crate::app::error::{ApiError, AppResult};
use crate::app::state::AppState;

pub async fn logout(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Json<crate::domain::auth::BasicResponse>> {
    let response = state.auth_service.logout(request.headers())?;
    info!("mobile logout success");
    Ok(Json(response))
}

pub async fn method_not_allowed() -> AppResult<Json<serde_json::Value>> {
    Err(ApiError::method_not_allowed())
}
