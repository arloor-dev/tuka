use sqlx::mysql::MySqlPoolOptions;
use sqlx::MySqlPool;

use crate::app::error::{ApiError, AppResult};

pub async fn create_mysql_pool_from_env() -> AppResult<Option<MySqlPool>> {
    let url = std::env::var("DATABASE_URL").ok();
    let Some(url) = url else {
        return Ok(None);
    };

    let pool = MySqlPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .map_err(|e| ApiError::server_error(format!("Failed to connect database: {e}")))?;
    Ok(Some(pool))
}
