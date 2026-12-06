use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use tracing::{info, warn};

use crate::app::error::{ApiError, AppResult};
use crate::app::state::AppState;
use crate::domain::auth::parse_query_pairs;

pub async fn download_apk(State(state): State<AppState>, request: Request) -> AppResult<Response> {
    let query_pairs = parse_query_pairs(request.uri().query());
    let tag = query_pairs.get("tag").map(|s| s.as_str());
    let request_url = request.uri().to_string();

    info!(
        request_url = %request_url,
        requested_tag = tag.unwrap_or("<latest>"),
        "mobile app-release-apk request received"
    );

    let binary = match state.release_provider.fetch_apk(tag).await {
        Ok(binary) => binary,
        Err(err) => {
            warn!(
                request_url = %request_url,
                requested_tag = tag.unwrap_or("<latest>"),
                reason = %err.message,
                "mobile app-release-apk failed"
            );
            return Err(err);
        }
    };

    let file_name = binary.filename.clone();
    let content_type = binary.content_type.clone();
    let bytes_len = binary.bytes.len();

    let mut response = Response::new(axum::body::Body::from(binary.bytes));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_str(&content_type)
            .map_err(|_| ApiError::server_error("invalid content type header"))?,
    );
    response.headers_mut().insert(
        axum::http::header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{}\"", file_name))
            .map_err(|_| ApiError::server_error("invalid content disposition header"))?,
    );
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );

    info!(
        request_url = %request_url,
        requested_tag = tag.unwrap_or("<latest>"),
        filename = %file_name,
        content_type = %content_type,
        bytes_len,
        "mobile app-release-apk success"
    );
    Ok(response)
}
