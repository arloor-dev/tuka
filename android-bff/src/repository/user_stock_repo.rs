use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::MySqlPool;
use tokio::sync::RwLock;

use crate::app::error::{ApiError, AppResult};
use crate::domain::stocks::StockEntry;

#[async_trait]
pub trait UserStockRepository: Send + Sync {
    async fn get_user_stocks(&self, user_id: &str) -> AppResult<Vec<StockEntry>>;
    async fn save_user_stocks(
        &self,
        user_id: &str,
        stocks: &[StockEntry],
    ) -> AppResult<Vec<StockEntry>>;
}

#[derive(Debug, Clone)]
pub struct InMemoryUserStockRepository {
    data: Arc<RwLock<HashMap<String, Vec<StockEntry>>>>,
}

impl InMemoryUserStockRepository {
    pub fn new() -> Self {
        Self {
            data: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

impl Default for InMemoryUserStockRepository {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl UserStockRepository for InMemoryUserStockRepository {
    async fn get_user_stocks(&self, user_id: &str) -> AppResult<Vec<StockEntry>> {
        let data = self.data.read().await;
        Ok(data.get(user_id).cloned().unwrap_or_default())
    }

    async fn save_user_stocks(
        &self,
        user_id: &str,
        stocks: &[StockEntry],
    ) -> AppResult<Vec<StockEntry>> {
        let mut data = self.data.write().await;
        data.insert(user_id.to_string(), stocks.to_vec());
        Ok(stocks.to_vec())
    }
}

#[derive(Debug, Clone)]
pub struct MySqlUserStockRepository {
    pool: MySqlPool,
}

impl MySqlUserStockRepository {
    pub fn new(pool: MySqlPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl UserStockRepository for MySqlUserStockRepository {
    async fn get_user_stocks(&self, user_id: &str) -> AppResult<Vec<StockEntry>> {
        let row = sqlx::query!("SELECT stocks FROM user_stock WHERE email = ?", user_id)
            .fetch_optional(&self.pool)
            .await?;

        if let Some(row) = row {
            let parsed: Vec<StockEntry> = serde_json::from_str(&row.stocks)
                .map_err(|e| ApiError::server_error(format!("Invalid stored stocks json: {e}")))?;
            return Ok(parsed);
        }
        Ok(Vec::new())
    }

    async fn save_user_stocks(
        &self,
        user_id: &str,
        stocks: &[StockEntry],
    ) -> AppResult<Vec<StockEntry>> {
        let raw_json = serde_json::to_string(stocks)
            .map_err(|e| ApiError::server_error(format!("Unable to serialize stocks: {e}")))?;

        sqlx::query!(
            "INSERT INTO user_stock (email, stocks, update_time) VALUES (?, ?, NOW()) \
             ON DUPLICATE KEY UPDATE stocks = VALUES(stocks), update_time = NOW()",
            user_id,
            raw_json,
        )
        .execute(&self.pool)
        .await?;

        Ok(stocks.to_vec())
    }
}

pub fn default_user_stock_repository(pool: Option<MySqlPool>) -> Arc<dyn UserStockRepository> {
    match pool {
        Some(pool) => Arc::new(MySqlUserStockRepository::new(pool)),
        None => Arc::new(InMemoryUserStockRepository::new()),
    }
}
