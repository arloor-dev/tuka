use std::sync::Arc;

use sqlx::MySqlPool;

use crate::app::error::AppResult;
use crate::repository::db::create_mysql_pool_from_env;
use crate::repository::stock_rank_repo::{default_stock_rank_repository, StockRankRepository};
use crate::repository::user_stock_repo::{default_user_stock_repository, UserStockRepository};
use crate::repository::users_repo::{
    default_user_repository, runtime_user_repository, UserRepository,
};
use crate::service::auth_service::AuthService;
use crate::service::release_service::{
    MockReleaseProvider, ReleaseConfig, ReleaseProvider, ReleaseService,
};
use crate::service::stock_rank_service::StockRankService;
use crate::service::stocks_service::StocksService;
use crate::service::token_service::TokenService;

#[derive(Clone)]
pub struct AppState {
    pub auth_service: Arc<AuthService>,
    pub stocks_service: Arc<StocksService>,
    pub stock_rank_service: Arc<StockRankService>,
    pub release_provider: Arc<dyn ReleaseProvider>,
}

impl AppState {
    pub async fn from_env() -> AppResult<Self> {
        let pool = create_mysql_pool_from_env().await?;
        let pool_for_users = pool.clone();
        let pool_for_stocks = pool.clone();
        let pool_for_rank = pool;

        let users_repo = runtime_user_repository(pool_for_users);
        let user_stock_repo = default_user_stock_repository(pool_for_stocks);
        let stock_rank_repo = default_stock_rank_repository(pool_for_rank);

        let secret = std::env::var("MOBILE_API_SECRET")
            .ok()
            .or_else(|| std::env::var("SESSION_SECRET").ok())
            .unwrap_or_else(|| "fallback-secret".to_string());
        let token_service = Arc::new(TokenService::new(secret));
        let auth_service = Arc::new(AuthService::new(users_repo, token_service));
        let stocks_service = Arc::new(StocksService::new(user_stock_repo));
        let stock_rank_service = Arc::new(StockRankService::new(stock_rank_repo));
        let release_provider: Arc<dyn ReleaseProvider> =
            Arc::new(ReleaseService::new(ReleaseConfig::from_env()));

        Ok(Self {
            auth_service,
            stocks_service,
            stock_rank_service,
            release_provider,
        })
    }

    pub fn for_testing(
        users_repo: Arc<dyn UserRepository>,
        user_stock_repo: Arc<dyn UserStockRepository>,
        stock_rank_repo: Arc<dyn StockRankRepository>,
        release_provider: Arc<dyn ReleaseProvider>,
    ) -> Self {
        let token_service = Arc::new(TokenService::with_ttl(
            "test-secret".to_string(),
            60 * 60 * 24,
        ));
        let auth_service = Arc::new(AuthService::new(users_repo, token_service));
        let stocks_service = Arc::new(StocksService::new(user_stock_repo));
        let stock_rank_service = Arc::new(StockRankService::new(stock_rank_repo));

        Self {
            auth_service,
            stocks_service,
            stock_rank_service,
            release_provider,
        }
    }

    pub fn test_default() -> Self {
        let users_repo = default_user_repository(None::<MySqlPool>);
        let user_stock_repo = default_user_stock_repository(None::<MySqlPool>);
        let stock_rank_repo = default_stock_rank_repository(None::<MySqlPool>);
        let release_provider: Arc<dyn ReleaseProvider> =
            Arc::new(MockReleaseProvider::new_default());

        Self::for_testing(
            users_repo,
            user_stock_repo,
            stock_rank_repo,
            release_provider,
        )
    }
}
