use std::sync::Arc;

use chrono::NaiveDate;

use crate::app::error::AppResult;
use crate::domain::stock_rank::StockRankItem;
use crate::repository::stock_rank_repo::StockRankRepository;

#[derive(Clone)]
pub struct StockRankService {
    repo: Arc<dyn StockRankRepository>,
}

impl StockRankService {
    pub fn new(repo: Arc<dyn StockRankRepository>) -> Self {
        Self { repo }
    }

    pub async fn get_rank(
        &self,
        date: NaiveDate,
        distinct_code: bool,
        name_filter: Option<&str>,
    ) -> AppResult<Vec<StockRankItem>> {
        self.repo
            .query_stock_rank(date, distinct_code, name_filter)
            .await
    }
}
