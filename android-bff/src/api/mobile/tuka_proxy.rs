use axum::extract::{Path, Request, State};
use axum::response::Response;

use crate::app::error::AppResult;
use crate::app::state::AppState;

/// Authenticated proxy from `/api/agent/tuka/*path` to the server-configured
/// cloud headless `tukad` daemon (`TUKA_DEFAULT_URL` + `TUKA_DEFAULT_TOKEN`).
///
/// Every path—including `healthz`—requires a valid mobile login token, and the
/// authenticated user's `user_id` is forwarded upstream via `X-Tuke-User-ID`.
pub async fn proxy_tuka(
    State(state): State<AppState>,
    Path(path): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;

    let method = request.method().clone();
    let query = request.uri().query().map(ToOwned::to_owned);
    let headers = request.headers().clone();
    let body = request.into_body();

    state
        .tuka_proxy_service
        .forward(
            method,
            &path,
            query.as_deref(),
            &user.user_id,
            &headers,
            body,
        )
        .await
}
