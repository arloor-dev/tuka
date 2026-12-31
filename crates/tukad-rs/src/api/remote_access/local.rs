//! Private loopback CLI listener. No business routes, CORS, proxy identity,
//! ambient profile URL, or credential shared with any other listener.
use super::*;
use crate::discovery::Endpoint;
use std::path::Path as FsPath;

impl Host {
    pub async fn start_relay_control(self: &Arc<Self>, dir: &FsPath) -> Result<Endpoint> {
        if !self.headless()
            || self
                .profiles()
                .settings
                .as_ref()
                .is_none_or(|s| s.dir != dir)
        {
            return Err(Error::Denied);
        }
        let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| Error::Transport)?;
        let token = zeroize::Zeroizing::new(crate::remote::token()?);
        let key: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        let app = Router::new()
            .route("/status", get(local_status))
            .route("/relay", post(configure))
            .route("/pair", post(pair))
            .route("/devices", get(list))
            .route("/devices/{id}", post(revoke))
            .route("/lan/pair", post(lan_pair))
            .route("/lan/rotate", post(lan_rotate))
            .layer(DefaultBodyLimit::max(16384))
            .layer(middleware::from_fn_with_state(
                (self.clone(), key),
                authorize,
            ))
            .with_state(self.clone());
        let endpoint = Endpoint::publish(
            dir,
            socket.local_addr().map_err(|_| Error::Transport)?,
            &token,
            self,
            true,
        )?;
        let stop = self.runs.shared.shutdown.child_token();
        self.runs.shared.workers.spawn(async move {
            let _ = crate::http::serve(socket, app, stop, Duration::from_secs(3)).await;
        });
        Ok(endpoint)
    }
}
async fn authorize(
    State((h, key)): State<(Arc<Host>, [u8; 32])>,
    req: Request,
    next: Next,
) -> Response {
    let headers = req.headers();
    let one = |name: &str| {
        let mut v = headers.get_all(name).iter();
        let s = v.next()?.to_str().ok()?;
        v.next().is_none().then_some(s)
    };
    let mut response = if req.uri().query().is_some()
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key("x-tuka-user-id")
        || !one("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|s| bool::from(key.ct_eq(Sha256::digest(s.as_bytes()).as_slice())))
    {
        StatusCode::UNAUTHORIZED.into_response()
    } else if one("tuka-expected-instance") != Some(h.instance_id())
        || one("tuka-expected-boot") != Some(h.boot_id())
        || one("tuka-expected-pid") != Some(std::process::id().to_string().as_str())
    {
        StatusCode::CONFLICT.into_response()
    } else if req.method() == axum::http::Method::GET {
        next.run(req).await
    } else if let Ok(_write) = h.writes.try_read() {
        if h.restarting.load(Ordering::Acquire) || h.runs.shared.shutdown.is_cancelled() {
            StatusCode::CONFLICT.into_response()
        } else {
            next.run(req).await
        }
    } else {
        StatusCode::CONFLICT.into_response()
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}
async fn local_status(State(h): App) -> Reply {
    let _g = h.settings_gate.lock().await;
    let profiles = h.profiles();
    let settings = profiles.settings.as_ref().ok_or(Error::Denied)?;
    Ok(Json(json!({
        "remote": h.remote.status(),
        "revision": settings.revision()
    })))
}
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Patch {
    enabled: bool,
    relay_url: Option<String>,
    access_token: Option<String>,
    clear_access_token: Option<bool>,
}
async fn configure(State(h): App, headers: header::HeaderMap, Json(p): Json<Patch>) -> Reply {
    if p.access_token.is_some() && p.clear_access_token == Some(true) {
        return Err(Error::Input.into());
    }
    let rev = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let _g = h.settings_gate.lock().await;
    h.edit_settings(&json!({"remoteAccess":{"tunnel":p}}), rev, true)?;
    h.start_remote().await?;
    Ok(Json(json!({"saved":true})))
}
async fn pair(State(h): App, Json(opts): Json<Options>) -> Reply {
    let ttl = pairing_ttl(opts.ttl.as_deref().unwrap_or("4h")).ok_or(Error::Input)?;
    let _g = h.settings_gate.lock().await;
    let c = h
        .profiles()
        .settings
        .as_ref()
        .ok_or(Error::Denied)?
        .remote_config();
    let (base, link) = issue_pair(&h, &c, ttl)?;
    Ok(Json(
        json!({"relayConnectUrl":link,"publicBaseUrl":base,"instanceId":c["tunnel"]["instanceId"]}),
    ))
}
async fn lan_pair(State(h): App) -> Reply {
    let _g = h.settings_gate.lock().await;
    let status = h.remote.status();
    if status["state"] != "listening" {
        return Err(Error::Conflict.into());
    }
    let c = h.remote_token(false)?;
    Ok(Json(
        json!({"link":qr(&lan(&c,&status),field(&c,"token"),false)}),
    ))
}
async fn lan_rotate(State(h): App) -> Reply {
    let _g = h.settings_gate.lock().await;
    token_config(&h, true).await?;
    Ok(Json(json!({"rotated":true})))
}
