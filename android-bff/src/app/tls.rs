use std::fmt::{Display, Formatter};
use std::io::{Cursor, Error as IoError};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::OnceLock;

use axum::Router;
use axum_server::tls_rustls::RustlsConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};
use x509_parser::prelude::parse_x509_certificate;

use crate::app::error::TlsStartupErrorCode;

#[derive(Debug, Clone)]
pub struct TlsRuntimeConfig {
    pub enabled: bool,
    pub cert_path: Option<PathBuf>,
    pub key_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ValidatedTlsConfig {
    pub cert_path: PathBuf,
    pub key_path: PathBuf,
    pub fingerprint_sha256: String,
    pub not_after_unix: i64,
}

#[derive(Debug, Clone)]
pub struct TlsStartupError {
    pub code: TlsStartupErrorCode,
    pub detail: String,
}

impl TlsStartupError {
    pub fn new(code: TlsStartupErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

impl Display for TlsStartupError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.detail)
    }
}

impl std::error::Error for TlsStartupError {}

impl TlsRuntimeConfig {
    pub fn from_env() -> Result<Self, TlsStartupError> {
        let enabled = parse_tls_enabled(std::env::var("TLS_ENABLED").ok())?;
        let cert_path = std::env::var("TLS_CERT_PATH")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let key_path = std::env::var("TLS_KEY_PATH")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);

        Ok(Self {
            enabled,
            cert_path,
            key_path,
        })
    }

    pub fn mode_name(&self) -> &'static str {
        if self.enabled {
            "tls-enabled"
        } else {
            "compatibility"
        }
    }

    pub fn validate(&self) -> Result<Option<ValidatedTlsConfig>, TlsStartupError> {
        if !self.enabled {
            return Ok(None);
        }

        let cert_path = self.cert_path.clone().ok_or_else(|| {
            TlsStartupError::new(
                TlsStartupErrorCode::MissingCertPath,
                "TLS_CERT_PATH is required when TLS_ENABLED=true",
            )
        })?;
        let key_path = self.key_path.clone().ok_or_else(|| {
            TlsStartupError::new(
                TlsStartupErrorCode::MissingKeyPath,
                "TLS_KEY_PATH is required when TLS_ENABLED=true",
            )
        })?;

        let cert_bytes = std::fs::read(&cert_path).map_err(|e| {
            TlsStartupError::new(
                TlsStartupErrorCode::CertReadError,
                format!(
                    "failed reading certificate file {}: {e}",
                    cert_path.display()
                ),
            )
        })?;
        let key_bytes = std::fs::read(&key_path).map_err(|e| {
            TlsStartupError::new(
                TlsStartupErrorCode::KeyReadError,
                format!(
                    "failed reading private key file {}: {e}",
                    key_path.display()
                ),
            )
        })?;

        let cert_chain = parse_cert_chain(&cert_bytes)?;
        let private_key = parse_private_key(&key_bytes)?;
        ensure_crypto_provider()?;

        let _ = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(cert_chain.clone(), private_key.clone_key())
            .map_err(|e| {
                TlsStartupError::new(
                    TlsStartupErrorCode::CertKeyMismatch,
                    format!("certificate/private key mismatch: {e}"),
                )
            })?;

        let (fingerprint_sha256, not_after_unix) = validate_leaf_cert(&cert_chain[0])?;

        Ok(Some(ValidatedTlsConfig {
            cert_path,
            key_path,
            fingerprint_sha256,
            not_after_unix,
        }))
    }
}

pub async fn serve(
    addr: SocketAddr,
    app: Router,
    tls: Option<&ValidatedTlsConfig>,
) -> std::io::Result<()> {
    match tls {
        None => {
            let listener = tokio::net::TcpListener::bind(addr).await?;
            axum::serve(listener, app)
                .await
                .map_err(|e| IoError::other(format!("http server failed: {e}")))
        }
        Some(validated) => {
            ensure_crypto_provider()
                .map_err(|e| IoError::other(format!("configure crypto provider failed: {e}")))?;
            let rustls_config =
                RustlsConfig::from_pem_file(&validated.cert_path, &validated.key_path)
                    .await
                    .map_err(|e| IoError::other(format!("load rustls config failed: {e}")))?;
            axum_server::bind_rustls(addr, rustls_config)
                .serve(app.into_make_service())
                .await
                .map_err(|e| IoError::other(format!("https server failed: {e}")))
        }
    }
}

fn parse_tls_enabled(raw: Option<String>) -> Result<bool, TlsStartupError> {
    let Some(value) = raw else {
        return Ok(false);
    };
    let normalized = value.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Ok(false);
    }
    match normalized.as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(TlsStartupError::new(
            TlsStartupErrorCode::InvalidTlsEnabled,
            format!("unsupported TLS_ENABLED value: {value}"),
        )),
    }
}

fn parse_cert_chain(cert_bytes: &[u8]) -> Result<Vec<CertificateDer<'static>>, TlsStartupError> {
    let mut cert_reader = Cursor::new(cert_bytes);
    let cert_chain = rustls_pemfile::certs(&mut cert_reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            TlsStartupError::new(
                TlsStartupErrorCode::CertParseError,
                format!("parse certificate pem failed: {e}"),
            )
        })?;

    if cert_chain.is_empty() {
        return Err(TlsStartupError::new(
            TlsStartupErrorCode::CertParseError,
            "no certificate found in cert file",
        ));
    }
    Ok(cert_chain)
}

fn parse_private_key(key_bytes: &[u8]) -> Result<PrivateKeyDer<'static>, TlsStartupError> {
    let mut key_reader = Cursor::new(key_bytes);
    let private_key = rustls_pemfile::private_key(&mut key_reader)
        .map_err(|e| {
            TlsStartupError::new(
                TlsStartupErrorCode::KeyParseError,
                format!("parse private key pem failed: {e}"),
            )
        })?
        .ok_or_else(|| {
            TlsStartupError::new(
                TlsStartupErrorCode::KeyParseError,
                "no private key found in key file",
            )
        })?;
    Ok(private_key)
}

fn validate_leaf_cert(cert: &CertificateDer<'static>) -> Result<(String, i64), TlsStartupError> {
    let (_, parsed_cert) = parse_x509_certificate(cert.as_ref()).map_err(|e| {
        TlsStartupError::new(
            TlsStartupErrorCode::CertParseError,
            format!("decode x509 certificate failed: {e}"),
        )
    })?;
    let now_unix = chrono::Utc::now().timestamp();
    let not_after_unix = parsed_cert.validity().not_after.timestamp();
    if not_after_unix <= now_unix {
        return Err(TlsStartupError::new(
            TlsStartupErrorCode::CertExpired,
            format!("leaf certificate expired at unix={not_after_unix}"),
        ));
    }

    let fingerprint_sha256 = hex::encode(Sha256::digest(cert.as_ref()));
    Ok((fingerprint_sha256, not_after_unix))
}

fn ensure_crypto_provider() -> Result<(), TlsStartupError> {
    static INIT: OnceLock<()> = OnceLock::new();
    if INIT.get().is_some() {
        return Ok(());
    }

    if rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .is_err()
    {
        // A provider is already installed for this process. Reuse it.
    }

    let _ = INIT.set(());
    Ok(())
}
