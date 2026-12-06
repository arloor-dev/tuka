use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::app::error::{ApiError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StockEntry {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<i32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveStocksRequest {
    pub stocks: Vec<StockEntry>,
}

pub fn normalize_stock_code(raw: &str) -> String {
    raw.trim().to_lowercase()
}

pub fn validate_stocks(stocks: &[StockEntry]) -> AppResult<Vec<StockEntry>> {
    let pattern = Regex::new(r"^(sh|sz|bj|hk)[a-z0-9]+$").expect("valid regex");
    let mut normalized = Vec::with_capacity(stocks.len());
    for entry in stocks {
        let code = normalize_stock_code(&entry.code);
        if code.is_empty() {
            return Err(ApiError::bad_request("stock code is required"));
        }
        if !pattern.is_match(&code) {
            return Err(ApiError::bad_request(format!("invalid stock code: {code}")));
        }
        if let Some(count) = entry.count {
            if count < 0 {
                return Err(ApiError::bad_request(format!(
                    "invalid count for stock: {code}"
                )));
            }
        }
        normalized.push(StockEntry {
            code,
            count: entry.count,
        });
    }
    Ok(normalized)
}
