use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, NaiveDate, NaiveDateTime};
use sqlx::MySqlPool;
use tokio::sync::RwLock;

use crate::app::error::{ApiError, AppResult};
use crate::domain::stock_rank::{RealtimeData, StockRankItem};

#[async_trait]
pub trait StockRankRepository: Send + Sync {
    async fn query_stock_rank(
        &self,
        target_date: NaiveDate,
        distinct_code: bool,
        name_filter: Option<&str>,
    ) -> AppResult<Vec<StockRankItem>>;
}

#[derive(Debug, Clone)]
pub struct InMemoryStockRankRepository {
    data: Arc<RwLock<HashMap<String, Vec<StockRankItem>>>>,
}

impl InMemoryStockRankRepository {
    pub fn new_with_seed() -> Self {
        let mut data = HashMap::new();
        let today = (chrono::Utc::now() - Duration::hours(8))
            .date_naive()
            .format("%Y-%m-%d")
            .to_string();
        data.insert(
            today.clone(),
            vec![StockRankItem {
                market: "sz".to_string(),
                code: "000001".to_string(),
                name: "PingAn".to_string(),
                calc_time: format!("{} 10:00:00", today),
                current_rank: 1,
                ten_minute_change: Some(1.2),
                thirty_minute_change: Some(1.5),
                hour_change: Some(1.8),
                day_change: Some(2.0),
                realtime_data: Some(RealtimeData::default()),
                today_posts: Vec::new(),
                today_posts_fetch_err: None,
            }],
        );

        Self {
            data: Arc::new(RwLock::new(data)),
        }
    }
}

#[async_trait]
impl StockRankRepository for InMemoryStockRankRepository {
    async fn query_stock_rank(
        &self,
        target_date: NaiveDate,
        _distinct_code: bool,
        name_filter: Option<&str>,
    ) -> AppResult<Vec<StockRankItem>> {
        let key = target_date.format("%Y-%m-%d").to_string();
        let data = self.data.read().await;
        Ok(data
            .get(&key)
            .into_iter()
            .flatten()
            .filter(|item| name_filter.is_none_or(|name| item.name.contains(name)))
            .cloned()
            .collect())
    }
}

#[derive(Debug, Clone)]
pub struct MySqlStockRankRepository {
    pool: MySqlPool,
}

impl MySqlStockRankRepository {
    pub fn new(pool: MySqlPool) -> Self {
        Self { pool }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct StockRankRow {
    market: String,
    code: String,
    name: String,
    calc_time: Option<NaiveDateTime>,
    current_rank: i32,
    ten_minute_change: Option<i32>,
    thirty_minute_change: Option<i32>,
    hour_change: i32,
    day_change: i32,
    realtime_data: Option<String>,
    today_posts: Option<String>,
    today_posts_fetch_err: Option<String>,
    created_at: Option<NaiveDateTime>,
}

#[async_trait]
impl StockRankRepository for MySqlStockRankRepository {
    async fn query_stock_rank(
        &self,
        target_date: NaiveDate,
        distinct_code: bool,
        name_filter: Option<&str>,
    ) -> AppResult<Vec<StockRankItem>> {
        let start_time = target_date
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| ApiError::bad_request("Invalid target date"))?;
        let end_time = target_date
            .and_hms_opt(23, 59, 59)
            .ok_or_else(|| ApiError::bad_request("Invalid target date"))?;

        let normalized_name = name_filter.unwrap_or_default();
        let rows = if distinct_code {
            sqlx::query_as::<_, StockRankRow>(
                r#"
                SELECT market,
                       code,
                       name,
                       calc_time,
                       current_rank,
                       ten_minute_change,
                       thirty_minute_change,
                       hour_change,
                       day_change,
                       realtime_data,
                       today_posts,
                       today_posts_fetch_err,
                       created_at
                FROM (
                    SELECT market,
                           code,
                           name,
                           calc_time,
                           current_rank,
                           ten_minute_change,
                           thirty_minute_change,
                           hour_change,
                           day_change,
                           realtime_data,
                           today_posts,
                           today_posts_fetch_err,
                           created_at,
                           ROW_NUMBER() OVER (PARTITION BY code ORDER BY id DESC) AS row_num
                    FROM stock_rank_changes
                    WHERE created_at BETWEEN ? AND ?
                      AND LOCATE(?, name) > 0
                ) ranked
                WHERE row_num = 1
                ORDER BY created_at DESC
                "#,
            )
            .bind(start_time)
            .bind(end_time)
            .bind(normalized_name)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_as::<_, StockRankRow>(
                r#"
                SELECT market,
                       code,
                       name,
                       calc_time,
                       current_rank,
                       ten_minute_change,
                       thirty_minute_change,
                       hour_change,
                       day_change,
                       realtime_data,
                       today_posts,
                       today_posts_fetch_err,
                       created_at
                FROM stock_rank_changes
                WHERE created_at BETWEEN ? AND ?
                  AND LOCATE(?, name) > 0
                ORDER BY created_at DESC
                "#,
            )
            .bind(start_time)
            .bind(end_time)
            .bind(normalized_name)
            .fetch_all(&self.pool)
            .await?
        };

        let data = rows
            .into_iter()
            .map(|row| {
                let realtime_data = row
                    .realtime_data
                    .as_deref()
                    .and_then(|v| serde_json::from_str(v).ok());
                let today_posts = row
                    .today_posts
                    .as_deref()
                    .and_then(|v| serde_json::from_str(v).ok())
                    .unwrap_or_default();

                StockRankItem {
                    market: row.market,
                    code: row.code,
                    name: row.name,
                    calc_time: row
                        .calc_time
                        .or(row.created_at)
                        .unwrap_or(start_time)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string(),
                    current_rank: row.current_rank,
                    ten_minute_change: row.ten_minute_change.map(f64::from),
                    thirty_minute_change: row.thirty_minute_change.map(f64::from),
                    hour_change: Some(f64::from(row.hour_change)),
                    day_change: Some(f64::from(row.day_change)),
                    realtime_data,
                    today_posts,
                    today_posts_fetch_err: row.today_posts_fetch_err,
                }
            })
            .collect::<Vec<_>>();

        Ok(data)
    }
}

pub fn default_stock_rank_repository(pool: Option<MySqlPool>) -> Arc<dyn StockRankRepository> {
    match pool {
        Some(pool) => Arc::new(MySqlStockRankRepository::new(pool)),
        None => Arc::new(InMemoryStockRankRepository::new_with_seed()),
    }
}
