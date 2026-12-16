use std::sync::Arc;

use sqlx::MySqlPool;

use crate::app::error::AppResult;
use crate::repository::db::create_mysql_pool_from_env;
use crate::repository::stock_rank_repo::{default_stock_rank_repository, StockRankRepository};
use crate::repository::user_stock_repo::{default_user_stock_repository, UserStockRepository};
use crate::repository::users_repo::{
    default_user_repository, runtime_user_repository, UserRepository,
};
use crate::service::agent_service::{self, AgentService};
use crate::service::auth_service::AuthService;
use crate::service::release_service::{
    MockReleaseProvider, ReleaseConfig, ReleaseProvider, ReleaseService,
};
use crate::service::stock_rank_service::StockRankService;
use crate::service::stocks_service::StocksService;
use crate::service::token_service::TokenService;
use crate::service::tuka_proxy_service::TukaProxyService;

#[derive(Clone)]
pub struct AppState {
    pub auth_service: Arc<AuthService>,
    pub users_repo: Arc<dyn UserRepository>,
    pub stocks_service: Arc<StocksService>,
    pub stock_rank_service: Arc<StockRankService>,
    pub release_provider: Arc<dyn ReleaseProvider>,
    pub agent_service: Arc<AgentService>,
    pub tuka_proxy_service: Arc<TukaProxyService>,
}

impl AppState {
    pub async fn from_env() -> AppResult<Self> {
        let pool = create_mysql_pool_from_env().await?;
        let has_database = pool.is_some();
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
        let auth_service = Arc::new(AuthService::new(users_repo.clone(), token_service));
        let stocks_service = Arc::new(StocksService::new(user_stock_repo));
        let stock_rank_service = Arc::new(StockRankService::new(stock_rank_repo));
        let release_provider: Arc<dyn ReleaseProvider> =
            Arc::new(ReleaseService::new(ReleaseConfig::from_env()));
        let agent_service = Arc::new(AgentService::from_env()?);
        let tuka_proxy_service = Arc::new(TukaProxyService::from_env()?);
        TukaProxyService::validate_auth_backing(has_database, &tuka_proxy_service)?;

        Ok(Self {
            auth_service,
            users_repo,
            stocks_service,
            stock_rank_service,
            release_provider,
            agent_service,
            tuka_proxy_service,
        })
    }

    pub fn for_testing(
        users_repo: Arc<dyn UserRepository>,
        user_stock_repo: Arc<dyn UserStockRepository>,
        stock_rank_repo: Arc<dyn StockRankRepository>,
        release_provider: Arc<dyn ReleaseProvider>,
    ) -> Self {
        Self::for_testing_with_agent(
            users_repo,
            user_stock_repo,
            stock_rank_repo,
            release_provider,
            Arc::new(AgentService::new(
                agent_service::DEFAULT_LEGACY_AGENT_URL,
                "0123456789abcdef0123456789abcdef",
            )),
        )
    }

    pub fn for_testing_with_agent(
        users_repo: Arc<dyn UserRepository>,
        user_stock_repo: Arc<dyn UserStockRepository>,
        stock_rank_repo: Arc<dyn StockRankRepository>,
        release_provider: Arc<dyn ReleaseProvider>,
        agent_service: Arc<AgentService>,
    ) -> Self {
        let token_service = Arc::new(TokenService::with_ttl(
            "test-secret".to_string(),
            60 * 60 * 24,
        ));
        let auth_service = Arc::new(AuthService::new(users_repo.clone(), token_service));
        let stocks_service = Arc::new(StocksService::new(user_stock_repo));
        let stock_rank_service = Arc::new(StockRankService::new(stock_rank_repo));

        Self {
            auth_service,
            users_repo,
            stocks_service,
            stock_rank_service,
            release_provider,
            agent_service,
            tuka_proxy_service: Arc::new(TukaProxyService::unconfigured()),
        }
    }

    pub fn with_tuka_proxy(mut self, tuka_proxy_service: Arc<TukaProxyService>) -> Self {
        self.tuka_proxy_service = tuka_proxy_service;
        self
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

    pub fn test_default_with_agent(agent_service: Arc<AgentService>) -> Self {
        let users_repo = default_user_repository(None::<MySqlPool>);
        let user_stock_repo = default_user_stock_repository(None::<MySqlPool>);
        let stock_rank_repo = default_stock_rank_repository(None::<MySqlPool>);
        let release_provider: Arc<dyn ReleaseProvider> =
            Arc::new(MockReleaseProvider::new_default());

        Self::for_testing_with_agent(
            users_repo,
            user_stock_repo,
            stock_rank_repo,
            release_provider,
            agent_service,
        )
    }
}
