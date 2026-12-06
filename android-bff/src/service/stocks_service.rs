use std::sync::Arc;

use crate::app::error::AppResult;
use crate::domain::stocks::StockEntry;
use crate::repository::user_stock_repo::UserStockRepository;

#[derive(Clone)]
pub struct StocksService {
    repo: Arc<dyn UserStockRepository>,
}

impl StocksService {
    pub fn new(repo: Arc<dyn UserStockRepository>) -> Self {
        Self { repo }
    }

    pub async fn get_stocks(&self, user_id: &str) -> AppResult<Vec<StockEntry>> {
        self.repo.get_user_stocks(user_id).await
    }

    pub async fn save_stocks(
        &self,
        user_id: &str,
        stocks: &[StockEntry],
    ) -> AppResult<Vec<StockEntry>> {
        self.repo.save_user_stocks(user_id, stocks).await
    }
}
