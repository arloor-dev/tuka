use std::collections::HashMap;

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::app::error::{ApiError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MobileUser {
    pub id: String,
    #[serde(rename = "userId")]
    pub user_id: String,
    pub username: String,
    pub email: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoginResponse {
    pub ok: bool,
    pub token: String,
    pub user: MobileUser,
}

#[derive(Debug, Clone, Serialize)]
pub struct MeResponse {
    pub ok: bool,
    pub user: MobileUser,
    pub token: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BasicResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenPayload {
    pub id: String,
    #[serde(rename = "userId")]
    pub user_id: String,
    pub username: String,
    pub email: String,
    pub exp: i64,
}

impl From<TokenPayload> for MobileUser {
    fn from(value: TokenPayload) -> Self {
        Self {
            id: value.id,
            user_id: value.user_id,
            username: value.username,
            email: value.email,
        }
    }
}

impl From<MobileUser> for TokenPayload {
    fn from(value: MobileUser) -> Self {
        Self {
            id: value.id,
            user_id: value.user_id,
            username: value.username,
            email: value.email,
            exp: 0,
        }
    }
}

pub fn extract_bearer_token(headers: &HeaderMap) -> AppResult<String> {
    let Some(raw) = headers.get(axum::http::header::AUTHORIZATION) else {
        return Err(ApiError::unauthorized("Missing Authorization token"));
    };
    let raw = raw
        .to_str()
        .map_err(|_| ApiError::unauthorized("Invalid Authorization header"))?;
    let mut parts = raw.split_whitespace();
    let scheme = parts.next().unwrap_or_default();
    let token = parts.next().unwrap_or_default();
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() || parts.next().is_some() {
        return Err(ApiError::unauthorized("Invalid token"));
    }
    Ok(token.to_string())
}

pub fn parse_login_request(value: serde_json::Value) -> AppResult<LoginRequest> {
    let obj = value
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Invalid JSON body"))?;

    let username = obj
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    let password = obj
        .get("password")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    if username.is_empty() || password.is_empty() {
        return Err(ApiError::bad_request("username and password are required"));
    }

    Ok(LoginRequest { username, password })
}

pub fn parse_query_pairs(raw_query: Option<&str>) -> HashMap<String, String> {
    raw_query
        .map(|raw| {
            url::form_urlencoded::parse(raw.as_bytes())
                .filter(|(key, _)| !key.is_empty())
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect()
        })
        .unwrap_or_default()
}
