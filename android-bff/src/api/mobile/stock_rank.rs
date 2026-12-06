use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::Json;
use serde_json::json;
use tracing::{info, warn};

use crate::app::error::{ApiError, AppResult};
use crate::app::state::AppState;
use crate::domain::stock_rank::{normalize_name_filter, parse_distinct_code, resolve_target_date};

pub async fn get_stock_rank(
    State(state): State<AppState>,
    Query(query_pairs): Query<HashMap<String, String>>,
) -> AppResult<Json<serde_json::Value>> {
    let date_raw = query_pairs.get("date").map(|s| s.as_str());
    let distinct_raw = query_pairs.get("distinctCode").map(|s| s.as_str());
    let name_raw = query_pairs.get("name").map(|s| s.as_str());

    let target_date = resolve_target_date(date_raw)?;
    let distinct_code = parse_distinct_code(distinct_raw);
    let name_filter = normalize_name_filter(name_raw)?;

    let rank = state
        .stock_rank_service
        .get_rank(target_date, distinct_code, name_filter.as_deref())
        .await
        .map_err(|e| {
            warn!(reason = %e.message, "mobile stock-rank query failed");
            ApiError::with_data(e.status, e.message, json!([]))
        })?;

    info!(
        date = %target_date,
        distinct_code,
        name = name_filter.as_deref().unwrap_or(""),
        size = rank.len(),
        "mobile stock-rank success"
    );
    Ok(Json(json!({ "ok": true, "data": rank })))
}
