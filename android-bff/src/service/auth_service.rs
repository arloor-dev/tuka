use std::sync::Arc;

use axum::http::HeaderMap;

use crate::app::error::{ApiError, AppResult};
use crate::domain::auth::{
    extract_bearer_token, BasicResponse, LoginResponse, MeResponse, MobileUser,
};
use crate::repository::users_repo::{invalid_credentials_error, UserRepository};

use super::token_service::TokenService;

#[derive(Clone)]
pub struct AuthService {
    users_repo: Arc<dyn UserRepository>,
    token_service: Arc<TokenService>,
}

impl AuthService {
    pub fn new(users_repo: Arc<dyn UserRepository>, token_service: Arc<TokenService>) -> Self {
        Self {
            users_repo,
            token_service,
        }
    }

    pub async fn login(&self, username: &str, password: &str) -> AppResult<LoginResponse> {
        let maybe_user = self
            .users_repo
            .validate_credentials(username, password)
            .await?;
        let Some(user) = maybe_user else {
            return Err(invalid_credentials_error());
        };

        let token = self.token_service.issue_token(&user)?;
        Ok(LoginResponse {
            ok: true,
            token,
            user,
        })
    }

    pub fn authenticate_headers(&self, headers: &HeaderMap) -> AppResult<MobileUser> {
        let token = extract_bearer_token(headers)?;
        self.token_service.verify_token(&token)
    }

    pub fn me(&self, headers: &HeaderMap) -> AppResult<MeResponse> {
        let user = self.authenticate_headers(headers)?;
        // Renew only after normal signature and expiry validation succeeds.
        let token = self.token_service.issue_token(&user)?;
        Ok(MeResponse {
            ok: true,
            user,
            token,
        })
    }

    pub fn logout(&self, headers: &HeaderMap) -> AppResult<BasicResponse> {
        let _ = self.authenticate_headers(headers)?;
        Ok(BasicResponse {
            ok: true,
            message: None,
        })
    }

    pub fn token_service(&self) -> &TokenService {
        &self.token_service
    }

    pub fn unauthorized_error(&self, message: impl Into<String>) -> ApiError {
        ApiError::unauthorized(message)
    }
}
