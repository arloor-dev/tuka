use std::net::SocketAddr;

use android_bff::app::router::create_router;
use android_bff::app::state::AppState;
use android_bff::app::tls::TlsRuntimeConfig;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();

    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let port: u16 = std::env::var("PORT")
        .unwrap_or_else(|_| "3000".to_string())
        .parse()
        .unwrap_or(3000);
    let addr: SocketAddr = format!("{}:{}", host, port).parse()?;

    let state = AppState::from_env()
        .await
        .map_err(|e| std::io::Error::other(format!("state init failed: {}", e.message)))?;
    let app = create_router(state);
    let tls_runtime = TlsRuntimeConfig::from_env()
        .map_err(|e| std::io::Error::other(format!("tls config parse failed: {e}")))?;
    let validated_tls = tls_runtime.validate().map_err(|e| {
        tracing::error!(
            event = "tls_startup_failed",
            reason_code = e.code.as_str(),
            detail = %e.detail,
            "TLS startup validation failed"
        );
        std::io::Error::other(format!("tls startup failed: {e}"))
    })?;

    if let Some(tls) = validated_tls.as_ref() {
        tracing::info!(
            event = "tls_startup_validated",
            mode = tls_runtime.mode_name(),
            reason_code = "ok",
            cert_fingerprint_sha256 = %tls.fingerprint_sha256,
            cert_not_after_unix = tls.not_after_unix,
            cert_path = %tls.cert_path.display(),
            key_path = %tls.key_path.display(),
            "TLS startup validated"
        );
        tracing::info!(
            event = "tls_rotation_applied",
            cert_fingerprint_sha256 = %tls.fingerprint_sha256,
            cert_not_after_unix = tls.not_after_unix,
            "TLS certificate active at startup"
        );
    } else {
        tracing::info!(
            event = "tls_startup_validated",
            mode = tls_runtime.mode_name(),
            reason_code = "compatibility_mode",
            "TLS is disabled; starting compatibility mode"
        );
    }

    tracing::info!(mode = tls_runtime.mode_name(), addr = %addr, "listening");
    android_bff::app::tls::serve(addr, app, validated_tls.as_ref()).await?;

    Ok(())
}
