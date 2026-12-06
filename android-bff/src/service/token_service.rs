use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::app::error::{ApiError, AppResult};
use crate::domain::auth::{MobileUser, TokenPayload};

type HmacSha256 = Hmac<Sha256>;

const TOKEN_VERSION: &str = "v1";
const DEFAULT_TTL_SECONDS: i64 = 60 * 60 * 24 * 30;

#[derive(Debug, Clone)]
pub struct TokenService {
    secret: String,
    ttl_seconds: i64,
}

impl TokenService {
    pub fn new(secret: String) -> Self {
        Self {
            secret,
            ttl_seconds: DEFAULT_TTL_SECONDS,
        }
    }

    pub fn with_ttl(secret: String, ttl_seconds: i64) -> Self {
        Self {
            secret,
            ttl_seconds,
        }
    }

    pub fn issue_token(&self, user: &MobileUser) -> AppResult<String> {
        let now = now_ts()?;
        let payload = TokenPayload {
            id: user.id.clone(),
            user_id: user.user_id.clone(),
            username: user.username.clone(),
            email: user.email.clone(),
            exp: now + self.ttl_seconds,
        };

        let payload_json = serde_json::to_string(&payload)
            .map_err(|e| ApiError::server_error(format!("Cannot encode token payload: {e}")))?;
        let payload_base64 = URL_SAFE_NO_PAD.encode(payload_json.as_bytes());
        let signature = self.sign(payload_base64.as_bytes())?;
        Ok(format!("{TOKEN_VERSION}.{payload_base64}.{signature}"))
    }

    pub fn verify_token(&self, token: &str) -> AppResult<MobileUser> {
        let mut parts = token.split('.');
        let version = parts.next().unwrap_or_default();
        let payload_part = parts.next().unwrap_or_default();
        let signature_part = parts.next().unwrap_or_default();

        if version != TOKEN_VERSION
            || payload_part.is_empty()
            || signature_part.is_empty()
            || parts.next().is_some()
        {
            return Err(ApiError::unauthorized("Invalid token"));
        }

        self.verify_signature(payload_part.as_bytes(), signature_part)?;

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(payload_part)
            .map_err(|_| ApiError::unauthorized("Invalid token"))?;
        let payload: TokenPayload = serde_json::from_slice(&payload_bytes)
            .map_err(|_| ApiError::unauthorized("Invalid token"))?;

        let now = now_ts()?;
        if payload.exp < now {
            return Err(ApiError::unauthorized("Invalid token"));
        }

        Ok(MobileUser::from(payload))
    }

    fn sign(&self, payload: &[u8]) -> AppResult<String> {
        let mut mac = HmacSha256::new_from_slice(self.secret.as_bytes())
            .map_err(|e| ApiError::server_error(format!("Cannot initialize token signer: {e}")))?;
        mac.update(payload);
        let sig = mac.finalize().into_bytes();
        Ok(URL_SAFE_NO_PAD.encode(sig))
    }

    fn verify_signature(&self, payload: &[u8], signature_b64: &str) -> AppResult<()> {
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(signature_b64)
            .map_err(|_| ApiError::unauthorized("Invalid token"))?;

        let mut mac = HmacSha256::new_from_slice(self.secret.as_bytes()).map_err(|e| {
            ApiError::server_error(format!("Cannot initialize token verifier: {e}"))
        })?;
        mac.update(payload);
        mac.verify_slice(&sig_bytes)
            .map_err(|_| ApiError::unauthorized("Invalid token"))
    }
}

fn now_ts() -> AppResult<i64> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| ApiError::server_error(format!("Clock error: {e}")))?;
    Ok(now.as_secs() as i64)
}
