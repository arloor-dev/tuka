use super::*;
use crate::remote::{addr, field, lan, qr};
use std::time::Duration;

pub(super) fn routes() -> Router<Arc<Host>> {
    Router::new()
        .route("/remote/status", get(status))
        .route("/remote/devices", get(list))
        .route("/remote/devices/{id}", axum::routing::delete(revoke))
        .route("/remote/token/reveal", post(reveal))
        .route("/remote/token/rotate", post(rotate))
}
async fn list(State(h): App) -> Reply {
    let profiles = h.profiles();
    Ok(Json(h.remote.list(
        &profiles.settings.as_ref().ok_or(Error::Denied)?.dir,
        None,
    )?))
}
async fn revoke(State(h): App, Path(id): Path<String>) -> Reply {
    let profiles = h.profiles();
    Ok(Json(h.remote.list(
        &profiles.settings.as_ref().ok_or(Error::Denied)?.dir,
        Some(&id),
    )?))
}
async fn status(State(h): App) -> Json<Value> {
    Json(json!({"remote":h.remote.status()}))
}

#[derive(Deserialize)]
struct Options {
    ttl: Option<String>,
}
pub fn pairing_ttl(s: &str) -> Option<Duration> {
    let mut rest = s.strip_prefix('+').unwrap_or(s);
    let mut seconds = 0.0;
    while !rest.is_empty() {
        let end = rest.find(|ch: char| !ch.is_ascii_digit() && ch != '.')?;
        let n: f64 = rest[..end].parse().ok()?;
        let (unit, scale) = [
            ("ns", 1e-9),
            ("us", 1e-6),
            ("µs", 1e-6),
            ("μs", 1e-6),
            ("ms", 0.001),
            ("s", 1.),
            ("m", 60.),
            ("h", 3600.),
        ]
        .into_iter()
        .find(|(u, _)| rest[end..].starts_with(u))?;
        rest = &rest[end + unit.len()..];
        seconds += n * scale;
    }
    (60.0..=2592000.)
        .contains(&seconds)
        .then(|| Duration::from_secs_f64(seconds))
}
async fn reveal(State(h): App, Query(opts): Query<Options>) -> Reply {
    let ttl = pairing_ttl(opts.ttl.as_deref().unwrap_or("5m"))
        .ok_or(Failure(StatusCode::BAD_REQUEST, "invalid_ttl"))?;
    payload(&h, false, false, ttl).await
}
async fn rotate(State(h): App, Extension(c): Extension<Caller>) -> Reply {
    payload(&h, true, c.direct(), Duration::from_secs(300)).await
}
async fn payload(h: &Arc<Host>, rotate: bool, direct: bool, ttl: Duration) -> Reply {
    let _guard = h.settings_gate.lock().await;
    let config = token_config(h, rotate).await?;
    let token = field(&config, "token");
    if direct {
        return Ok(Json(json!({"token":token})));
    }
    let status = h.remote.status();
    let (lan_base, lan_url) = if status["state"] == "listening" {
        let base = lan(&config, &status);
        let link = qr(&base, token, false);
        (base, link)
    } else {
        Default::default()
    };
    let mut result = json!({"token":token,"addr":addr(&config),"publicBaseUrl":crate::remote::public_base(&config),
        "baseUrl":lan_base,"connectUrl":lan_url,"lanBaseUrl":lan_base,"lanConnectUrl":lan_url,
        "relayBaseUrl":"","relayConnectUrl":""});
    if let Ok((base, url)) = issue_pair(h, &config, ttl) {
        result["relayBaseUrl"] = json!(base);
        result["relayConnectUrl"] = json!(url);
        result["baseUrl"] = json!(base);
        result["connectUrl"] = json!(url);
    }
    Ok(Json(result))
}
// Caller holds settings_gate across publication, lease cancellation and grant cleanup.
async fn token_config(h: &Arc<Host>, rotate: bool) -> Result<Value> {
    let config = h.remote_token(rotate)?;
    h.start_remote().await?;
    if rotate {
        h.remote
            .clear(&h.profiles().settings.as_ref().ok_or(Error::Denied)?.dir)?;
    }
    Ok(config)
}
// Caller holds settings_gate; the tunnel status belongs to this exact configuration.
fn issue_pair(h: &Host, config: &Value, ttl: Duration) -> Reply<(String, String)> {
    let t = &config["tunnel"];
    let cfg = tunnel::Config::read(config).map_err(|_| Error::Conflict)?;
    let view = h.remote.status.read().unwrap();
    let live = &view["tunnel"];
    if t["enabled"] != true
        || live["state"] != "connected"
        || live["relayUrl"] != t["relayUrl"]
        || live["instanceId"] != t["instanceId"]
    {
        return Err(Error::Conflict.into());
    }
    let pair = h.remote.pair(&cfg.pin, ttl)?;
    let base = field(t, "publicBaseUrl");
    Ok((base.into(), qr(base, &pair, true)))
}
mod local;
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Restart {
    expected_boot_id: String,
    request_id: String,
}
pub(super) async fn restart(
    State(h): App,
    Json(input): Json<Restart>,
) -> Reply<(StatusCode, Json<Value>)> {
    let busy = || Failure(StatusCode::CONFLICT, "instance_busy");
    if !h.restart_enabled() {
        return Err(Error::Denied.into());
    }
    if !(1..=160).contains(&input.request_id.len())
        || !input
            .request_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@._:+-".contains(&b))
    {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_argument"));
    }
    let _gate = h.writes.try_write().map_err(|_| busy())?;
    if h.restarting.load(Ordering::Acquire) || input.expected_boot_id != h.runs.shared.boot {
        return Err(busy());
    }
    h.profiles()
        .settings
        .as_ref()
        .ok_or_else(busy)?
        .validate_disk()
        .map_err(|_| Failure(StatusCode::CONFLICT, "settings_invalid"))?;
    if h.local.controllers.runs().is_some_and(|r| r.busy()) {
        return Err(busy());
    }
    if h.runs.busy_for_restart()? {
        return Err(busy());
    }
    h.restarting.store(true, Ordering::Release);
    let owner = h.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        owner.stop();
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"bootId":h.runs.shared.boot,"requestId":input.request_id})),
    ))
}
