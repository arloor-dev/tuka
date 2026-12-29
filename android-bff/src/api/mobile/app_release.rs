use axum::extract::{Request, State};
use axum::Json;
use serde_json::json;
use tracing::{info, warn};

use crate::app::error::{ApiError, AppResult};
use crate::app::state::AppState;
use crate::domain::auth::parse_query_pairs;
use crate::domain::release::UpdateChannel;

pub async fn check_app_release(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Json<serde_json::Value>> {
    let query_pairs = parse_query_pairs(request.uri().query());
    let channel = match query_pairs.get("channel").map(String::as_str) {
        None | Some("stable") => UpdateChannel::Stable,
        Some("alpha") => UpdateChannel::Alpha,
        _ => return Err(ApiError::bad_request("channel must be stable or alpha")),
    };
    let current_version = query_pairs
        .get("currentVersion")
        .map(|s| s.as_str())
        .unwrap_or("0.0.0");
    let current_version_code = query_pairs
        .get("currentVersionCode")
        .and_then(|value| value.parse::<u64>().ok());

    let request_url = request.uri().to_string();
    info!(
        current_version,
        current_version_code,
        request_url = %request_url,
        "mobile app-release request received"
    );

    let info_result = state
        .release_provider
        .check_release(
            channel,
            current_version,
            current_version_code,
            &format!("http://localhost{}", request_url),
        )
        .await;

    match info_result {
        Ok(data) => {
            info!(
                current_version = data.current_version,
                current_version_code = data.current_version_code,
                latest_version = data.latest_version,
                latest_version_code = data.latest_version_code,
                latest_tag_name = data.latest_tag_name,
                has_update = data.has_update,
                has_apk_asset = data.apk_asset.is_some(),
                "mobile app-release success"
            );
            Ok(Json(json!({ "ok": true, "data": data })))
        }
        Err(err) => {
            warn!(
                current_version,
                current_version_code,
                request_url = %request_url,
                reason = %err.message,
                "mobile app-release failed"
            );
            Err(err)
        }
    }
}
