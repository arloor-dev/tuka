use chrono::{Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::app::error::{ApiError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RealtimeData {
    pub price: Option<f64>,
    pub highest: Option<f64>,
    pub lowest: Option<f64>,
    pub opening: Option<f64>,
    #[serde(rename = "trading_volume")]
    pub trading_volume: Option<f64>,
    #[serde(rename = "yesterday_close")]
    pub yesterday_close: Option<f64>,
    #[serde(rename = "unix_timestamp_sec")]
    pub unix_timestamp_sec: Option<i64>,
    #[serde(rename = "data_time")]
    pub data_time: Option<String>,
    #[serde(rename = "total_market_capitalization")]
    pub total_market_capitalization: Option<f64>,
    #[serde(rename = "float_market_capitalization")]
    pub float_market_capitalization: Option<f64>,
    pub bankuai: Option<String>,
    pub region: Option<String>,
    #[serde(rename = "pe_ratio")]
    pub pe_ratio: Option<f64>,
    #[serde(rename = "pb_ratio")]
    pub pb_ratio: Option<f64>,
    #[serde(rename = "turnover_rate")]
    pub turnover_rate: Option<f64>,
    #[serde(rename = "price_change")]
    pub price_change: Option<f64>,
    #[serde(rename = "price_change_rate")]
    pub price_change_rate: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Post {
    #[serde(rename = "post_id")]
    pub post_id: serde_json::Value,
    #[serde(rename = "post_title")]
    pub post_title: String,
    #[serde(rename = "stockbar_code")]
    pub stockbar_code: String,
    #[serde(rename = "user_nickname")]
    pub user_nickname: String,
    #[serde(rename = "post_click_count")]
    pub post_click_count: i32,
    #[serde(rename = "post_forward_count")]
    pub post_forward_count: i32,
    #[serde(rename = "post_comment_count")]
    pub post_comment_count: i32,
    #[serde(rename = "post_publish_time")]
    pub post_publish_time: String,
    #[serde(rename = "post_last_time")]
    pub post_last_time: String,
    #[serde(rename = "post_type")]
    pub post_type: i32,
    #[serde(rename = "notice_type")]
    pub notice_type: Option<String>,
    #[serde(rename = "post_display_time")]
    pub post_display_time: String,
    pub url: Option<String>,
    #[serde(rename = "post_url")]
    pub post_url: Option<String>,
    #[serde(rename = "share_url")]
    pub share_url: Option<String>,
    #[serde(rename = "post_link")]
    pub post_link: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StockRankItem {
    pub market: String,
    pub code: String,
    pub name: String,
    #[serde(rename = "calc_time")]
    pub calc_time: String,
    #[serde(rename = "current_rank")]
    pub current_rank: i32,
    #[serde(rename = "ten_minute_change")]
    pub ten_minute_change: Option<f64>,
    #[serde(rename = "thirty_minute_change")]
    pub thirty_minute_change: Option<f64>,
    #[serde(rename = "hour_change")]
    pub hour_change: Option<f64>,
    #[serde(rename = "day_change")]
    pub day_change: Option<f64>,
    #[serde(rename = "realtime_data")]
    pub realtime_data: Option<RealtimeData>,
    #[serde(rename = "today_posts", default)]
    pub today_posts: Vec<Post>,
    #[serde(rename = "today_posts_fetch_err")]
    pub today_posts_fetch_err: Option<String>,
}

pub fn resolve_target_date(date_param: Option<&str>) -> AppResult<NaiveDate> {
    if let Some(raw) = date_param {
        if raw.trim().is_empty() {
            return Ok(default_target_date());
        }
        NaiveDate::parse_from_str(raw, "%Y-%m-%d")
            .map_err(|_| ApiError::bad_request("Invalid date, expected format: YYYY-MM-DD"))
    } else {
        Ok(default_target_date())
    }
}

fn default_target_date() -> NaiveDate {
    (Utc::now() - Duration::hours(8)).date_naive()
}

pub fn parse_distinct_code(value: Option<&str>) -> bool {
    !matches!(value, Some("false"))
}

pub fn normalize_name_filter(value: Option<&str>) -> AppResult<Option<String>> {
    let normalized = value.map(str::trim).unwrap_or_default();
    if normalized.chars().count() > 50 {
        return Err(ApiError::bad_request(
            "Stock name filter must not exceed 50 characters",
        ));
    }

    Ok((!normalized.is_empty()).then(|| normalized.to_string()))
}
