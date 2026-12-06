use axum::extract::{Request, State};
use axum::Json;
use tracing::info;

use crate::app::error::AppResult;
use crate::app::state::AppState;

pub async fn get_me(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Json<crate::domain::auth::MeResponse>> {
    let response = state.auth_service.me(request.headers())?;
    info!(user_id = response.user.user_id, "mobile me success");
    Ok(Json(response))
}
