use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::MySqlPool;
use tokio::sync::RwLock;

use crate::app::error::{ApiError, AppResult};
use crate::domain::auth::MobileUser;

#[async_trait]
pub trait UserRepository: Send + Sync {
    async fn validate_credentials(
        &self,
        username: &str,
        password: &str,
    ) -> AppResult<Option<MobileUser>>;

    async fn get_default_model(&self, user_id: &str) -> AppResult<String>;

    async fn set_default_model(&self, user_id: &str, model: &str) -> AppResult<()>;
}

#[derive(Debug, Clone)]
pub struct InMemoryUserRepository {
    users: Arc<RwLock<HashMap<String, (MobileUser, String)>>>,
    default_models: Arc<RwLock<HashMap<String, String>>>,
}

impl InMemoryUserRepository {
    /// Test-only helper that includes the `demo@example.com` fixture account.
    pub fn new_with_seed() -> Self {
        let mut users = HashMap::new();
        users.insert(
            "demo@example.com".to_string(),
            (
                MobileUser {
                    id: "1".to_string(),
                    user_id: "demo@example.com".to_string(),
                    username: "demo".to_string(),
                    email: "demo@example.com".to_string(),
                },
                "password123".to_string(),
            ),
        );
        Self::append_env_seed_users(&mut users);
        Self {
            users: Arc::new(RwLock::new(users)),
            default_models: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Runtime in-memory user store when `DATABASE_URL` is unset:
    /// never seeds a hardcoded public `demo@example.com` password; only accounts
    /// explicitly supplied via `MOBILE_API_SEED_USERS` are accepted.
    pub fn new_from_env_without_demo() -> Self {
        let mut users = HashMap::new();
        Self::append_env_seed_users(&mut users);
        Self {
            users: Arc::new(RwLock::new(users)),
            default_models: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn append_env_seed_users(users: &mut HashMap<String, (MobileUser, String)>) {
        // 本地开发可用 MOBILE_API_SEED_USERS="email:pass,email2:pass2" 配置临时账号，
        // 仅在未配置 DATABASE_URL 时生效（生产走 MySQL 不受影响）。
        if let Ok(extra) = std::env::var("MOBILE_API_SEED_USERS") {
            for (index, pair) in extra.split(',').enumerate() {
                let mut parts = pair.splitn(2, ':');
                let email = parts.next().unwrap_or_default().trim().to_lowercase();
                let password = parts.next().unwrap_or_default();
                if email.is_empty() || password.is_empty() {
                    continue;
                }
                let username = email.split('@').next().unwrap_or("seed").to_string();
                users.insert(
                    email.clone(),
                    (
                        MobileUser {
                            id: format!("seed-{}", index + 2),
                            user_id: email.clone(),
                            username,
                            email,
                        },
                        password.to_string(),
                    ),
                );
            }
        }
    }
}

#[async_trait]
impl UserRepository for InMemoryUserRepository {
    async fn validate_credentials(
        &self,
        username: &str,
        password: &str,
    ) -> AppResult<Option<MobileUser>> {
        let key = username.trim().to_lowercase();
        let users = self.users.read().await;
        let Some((user, expected_password)) = users.get(&key) else {
            return Ok(None);
        };
        if expected_password == password {
            return Ok(Some(user.clone()));
        }
        Ok(None)
    }

    async fn get_default_model(&self, user_id: &str) -> AppResult<String> {
        Ok(self
            .default_models
            .read()
            .await
            .get(&user_id.trim().to_lowercase())
            .cloned()
            .unwrap_or_else(|| "deepseek".to_string()))
    }

    async fn set_default_model(&self, user_id: &str, model: &str) -> AppResult<()> {
        let key = user_id.trim().to_lowercase();
        if !self.users.read().await.contains_key(&key) {
            return Err(ApiError::not_found("User not found"));
        }
        self.default_models
            .write()
            .await
            .insert(key, model.to_string());
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct MySqlUserRepository {
    pool: MySqlPool,
}

impl MySqlUserRepository {
    pub fn new(pool: MySqlPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl UserRepository for MySqlUserRepository {
    async fn validate_credentials(
        &self,
        username: &str,
        password: &str,
    ) -> AppResult<Option<MobileUser>> {
        let row = sqlx::query!(
            "SELECT id, username, email, password_hash FROM users WHERE email = ? and deleted = 0",
            username.trim(),
        )
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };
        let email = row
            .email
            .ok_or_else(|| ApiError::server_error("users.email should not be NULL for login"))?;

        let verified = bcrypt::verify(password, &row.password_hash).unwrap_or(false)
            || row.password_hash == password;
        if !verified {
            return Ok(None);
        }

        Ok(Some(MobileUser {
            id: row.id.to_string(),
            user_id: email.clone(),
            username: row.username,
            email,
        }))
    }

    async fn get_default_model(&self, user_id: &str) -> AppResult<String> {
        let model = sqlx::query_scalar::<_, String>(
            "SELECT default_model FROM users WHERE email = ? AND deleted = 0",
        )
        .bind(user_id.trim())
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
        // Raw stored value; callers clamp it onto tuke's live model catalog.
        Ok(model.trim().to_ascii_lowercase())
    }

    async fn set_default_model(&self, user_id: &str, model: &str) -> AppResult<()> {
        let result =
            sqlx::query("UPDATE users SET default_model = ? WHERE email = ? AND deleted = 0")
                .bind(model)
                .bind(user_id.trim())
                .execute(&self.pool)
                .await?;
        if result.rows_affected() == 0 {
            return Err(ApiError::not_found("User not found"));
        }
        Ok(())
    }
}

pub fn default_user_repository(pool: Option<MySqlPool>) -> Arc<dyn UserRepository> {
    match pool {
        Some(pool) => Arc::new(MySqlUserRepository::new(pool)),
        None => Arc::new(InMemoryUserRepository::new_with_seed()),
    }
}

pub fn runtime_user_repository(pool: Option<MySqlPool>) -> Arc<dyn UserRepository> {
    match pool {
        Some(pool) => Arc::new(MySqlUserRepository::new(pool)),
        None => Arc::new(InMemoryUserRepository::new_from_env_without_demo()),
    }
}

pub fn invalid_credentials_error() -> ApiError {
    ApiError::unauthorized("Invalid username/password")
}
