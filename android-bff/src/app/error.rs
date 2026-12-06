use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};

pub type AppResult<T> = Result<T, ApiError>;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
    pub data: Option<Value>,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(status: StatusCode, message: impl Into<String>, data: Value) -> Self {
        Self {
            status,
            message: message.into(),
            data: Some(data),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    pub fn method_not_allowed() -> Self {
        Self::new(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
    }

    pub fn server_error(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }

    pub fn upstream_error(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, message)
    }
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    ok: bool,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorBody {
            ok: false,
            message: self.message,
            data: self.data,
        };
        (self.status, Json(body)).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(value: sqlx::Error) -> Self {
        Self::server_error(format!("Database error: {value}"))
    }
}

impl From<reqwest::Error> for ApiError {
    fn from(value: reqwest::Error) -> Self {
        Self::upstream_error(format!("Upstream request failed: {value}"))
    }
}

impl From<std::num::ParseIntError> for ApiError {
    fn from(value: std::num::ParseIntError) -> Self {
        Self::bad_request(format!("Invalid integer: {value}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsStartupErrorCode {
    InvalidTlsEnabled,
    MissingCertPath,
    MissingKeyPath,
    CertReadError,
    KeyReadError,
    CryptoProviderError,
    CertParseError,
    KeyParseError,
    CertKeyMismatch,
    CertExpired,
}

impl TlsStartupErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidTlsEnabled => "tls_invalid_enabled_value",
            Self::MissingCertPath => "tls_missing_cert_path",
            Self::MissingKeyPath => "tls_missing_key_path",
            Self::CertReadError => "tls_cert_read_error",
            Self::KeyReadError => "tls_key_read_error",
            Self::CryptoProviderError => "tls_crypto_provider_error",
            Self::CertParseError => "tls_cert_parse_error",
            Self::KeyParseError => "tls_key_parse_error",
            Self::CertKeyMismatch => "tls_cert_key_mismatch",
            Self::CertExpired => "tls_cert_expired",
        }
    }
}

pub fn ok_envelope<T: Serialize>(data: T) -> Json<Value> {
    Json(json!({ "ok": true, "data": data }))
}

static REQUEST_ID_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn next_request_id() -> String {
    let id = REQUEST_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("req-{id:010}")
}
