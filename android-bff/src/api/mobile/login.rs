use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::Json;
use tracing::{info, warn};

use crate::app::error::{ApiError, AppResult};
use crate::app::state::AppState;
use crate::domain::auth::parse_login_request;

pub async fn login(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Json<crate::domain::auth::LoginResponse>> {
    let body = to_bytes(request.into_body(), usize::MAX)
        .await
        .map_err(|_| ApiError::bad_request("Invalid JSON body"))?;

    let json_value: serde_json::Value =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("Invalid JSON body"))?;

    let payload = parse_login_request(json_value)?;

    let result = state
        .auth_service
        .login(&payload.username, &payload.password)
        .await;
    match result {
        Ok(response) => {
            info!(username = payload.username, "mobile login success");
            Ok(Json(response))
        }
        Err(err) => {
            warn!(username = payload.username, reason = %err.message, "mobile login failed");
            Err(err)
        }
    }
}

pub async fn method_not_allowed() -> AppResult<Json<serde_json::Value>> {
    Err(ApiError::method_not_allowed())
}
