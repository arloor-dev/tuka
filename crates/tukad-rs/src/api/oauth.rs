//! Desktop-local OAuth and the authenticated relay of a remote Desktop's
//! loopback callback. Neither endpoint accepts an issuer or a token URL.
use super::*;
use axum::{extract::RawQuery, http::HeaderMap, response::Html};
use std::time::Duration;
use tokio::net::TcpListener;
use tuka_provider::oauth::{Accounts, Parameters};

pub(super) fn routes() -> Router<Arc<Host>> {
    Router::new()
        .route("/status", get(status))
        .route("/usage", get(usage))
        .route("/start", post(start))
        .route("/switch", post(switch))
        .route("/logout", post(logout))
        .route("/cancel", post(cancel))
        .layer(DefaultBodyLimit::max(4096))
        .route(
            "/complete",
            post(complete).layer(DefaultBodyLimit::max(16384)),
        )
}
impl Host {
    fn accounts(&self) -> Result<Arc<Accounts>> {
        self.profiles()
            .settings
            .as_ref()
            .map(|s| s.oauth.clone())
            .ok_or(Error::Denied)
    }
    async fn oauth_update(&self, activate: bool) -> Result<()> {
        let _guard = self.settings_gate.lock().await;
        let a = self.accounts()?;
        let enable = activate && a.credentials()?.is_some();
        let patch = if enable {
            json!({"openai":{"authMode":"chatgpt_oauth"}})
        } else {
            json!({})
        };
        self.edit_settings(&patch, "", false)?;
        self.runs.publish("oauth_callback", a.status()?);
        Ok(())
    }
    pub fn start_account_refresh(self: &Arc<Self>) -> Result<()> {
        let accounts = self.accounts()?;
        let h = self.clone();
        self.runs.shared.workers.spawn(async move {
            let mut timer = tokio::time::interval_at(
                tokio::time::Instant::now() + Duration::from_secs(15),
                Duration::from_secs(1800),
            );
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _=h.runs.shared.shutdown.cancelled()=>{let _=accounts.cancel();break},
                    _=accounts.changed()=>{let _=h.oauth_update(false).await;},
                    _=timer.tick()=>{let _=accounts.sweep().await;}
                }
            }
        });
        Ok(())
    }
    async fn complete_login(&self, id: &str, remote: bool, params: Parameters) -> Result<()> {
        let a = self.accounts()?;
        if let Err(e) = a.complete(id, remote, params).await {
            if let Ok(v) = a.status()
                && v["pending"] == false
            {
                self.runs.publish("oauth_callback", v);
            }
            return Err(e);
        }
        self.oauth_update(true).await
    }
}
fn usage_error(e: Error) -> Failure {
    if e == Error::Input {
        e.into()
    } else {
        Failure(StatusCode::BAD_GATEWAY, "unavailable")
    }
}
async fn usage(State(h): App) -> Reply {
    Ok(Json(
        h.accounts()?.codex_usage().await.map_err(usage_error)?,
    ))
}
pub(super) async fn opencode_usage(State(h): App) -> Reply {
    let profiles = h.profiles();
    let s = profiles.settings.as_ref().ok_or(Error::Denied)?;
    let cfg = s.provider_config("opencode-go");
    Ok(Json(
        s.oauth
            .opencode_usage(cfg["apiKey"].as_str().unwrap_or_default().trim())
            .await
            .map_err(usage_error)?,
    ))
}
async fn status(State(h): App) -> Reply {
    Ok(Json(json!({"status":h.accounts()?.status()?})))
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Input {
    account_id: String,
    callback_port: u16,
    add_account: bool,
    reset_client: bool,
}
async fn start(
    State(h): App,
    Extension(caller): Extension<Caller>,
    input: Option<Json<Input>>,
) -> Reply {
    let Json(req) = input.unwrap_or_default();
    if caller.direct() && req.callback_port < 1024 {
        return Err(Error::Input.into());
    }
    let a = h.accounts()?;
    let socket = if req.callback_port == 0 {
        Some(
            TcpListener::bind(("127.0.0.1", 0))
                .await
                .map_err(|_| Error::Transport)?,
        )
    } else {
        None
    };
    let port = if let Some(s) = &socket {
        s.local_addr().map_err(|_| Error::Transport)?.port()
    } else {
        req.callback_port
    };
    let (mut response, done) = a
        .start(
            port,
            socket.is_none(),
            req.add_account,
            req.account_id.trim(),
        )
        .await?;
    let id = response["flowId"]
        .as_str()
        .ok_or(Error::Storage)?
        .to_string();
    response["status"] = a.status()?;
    let host = h.clone();
    h.runs.shared.workers.spawn(async move {
        let end = async {
            tokio::select! {
              _=host.runs.shared.shutdown.cancelled()=>{let _=a.cancel();},
              _=done.cancelled()=>{},
              _=tokio::time::sleep(Duration::from_secs(300))=>{
                  let _=a.expire(&id);
                  if let Ok(v)=a.status(){host.runs.publish("oauth_callback",v)}
              }
            }
        };
        if let Some(socket) = socket {
            let app = Router::new()
                .route("/auth/callback", get(callback))
                .with_state((host.clone(), id.clone(), format!("127.0.0.1:{port}")));
            let close = done.clone();
            let mut server = Box::pin(async move {
                axum::serve(socket, app)
                    .with_graceful_shutdown(close.cancelled_owned())
                    .await
            });
            tokio::select! {
                _=&mut server=>{if !done.is_cancelled(){let _=a.expire(&id);}},
                _=end=>{let _=tokio::time::timeout(Duration::from_secs(10),server).await;}
            }
        } else {
            end.await
        }
    });
    Ok(Json(response))
}
async fn callback(
    State((h, id, host)): State<(Arc<Host>, String, String)>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let query = query.unwrap_or_default();
    if headers.get(header::HOST).and_then(|v| v.to_str().ok()) != Some(&host) || query.len() > 16384
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut params = Parameters::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        params
            .entry(k.into_owned())
            .or_default()
            .push(v.into_owned())
    }
    let (code, message) = match h.complete_login(&id, false, params).await {
        Ok(())
            if h.accounts()
                .and_then(|a| a.status())
                .is_ok_and(|v| v["planUsageGranted"] == true) =>
        {
            (
                StatusCode::OK,
                "已成功连接 ChatGPT 订阅额度，可以关闭此页面并返回 Tuka。",
            )
        }
        Ok(()) => (
            StatusCode::OK,
            "已完成 ChatGPT 登录，但未授予订阅额度权限。请返回 Tuka 点击「重新授权」并勾选允许使用订阅额度。",
        ),
        Err(Error::Input | Error::Denied) => (
            StatusCode::BAD_REQUEST,
            "回调参数无效，请回到 Tuka 重新登录。",
        ),
        Err(Error::Storage) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "保存本地凭据失败，请检查 Tuka 数据目录权限。",
        ),
        Err(_) => (StatusCode::OK, "授权未完成，请关闭此页面并返回 Tuka 重试。"),
    };
    (
        code,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'"),
        ],
        Html(format!(
            "<!doctype html><meta charset=utf-8><title>Tuka</title><p>{message}</p>"
        )),
    )
        .into_response()
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Completion {
    flow_id: String,
    params: Parameters,
}
async fn complete(State(h): App, Json(req): Json<Completion>) -> Reply {
    if req.flow_id.is_empty()
        || req.params.iter().any(|(k, v)| {
            !matches!(
                k.as_str(),
                "state" | "code" | "client_id" | "iss" | "error" | "error_description"
            ) || v.len() != 1
        })
    {
        return Err(Error::Input.into());
    }
    h.complete_login(&req.flow_id, true, req.params)
        .await
        .map_err(|e| {
            if e == Error::Conflict {
                Failure(StatusCode::GONE, "expired_flow")
            } else {
                e.into()
            }
        })?;
    status(State(h)).await
}
async fn cancel(State(h): App) -> Reply {
    let a = h.accounts()?;
    let cancelled = a.cancel()?;
    let status = a.status()?;
    if cancelled {
        h.runs.publish("oauth_callback", status.clone())
    }
    Ok(Json(json!({"status":status,"cancelled":cancelled})))
}
async fn switch(State(h): App, Json(req): Json<Input>) -> Reply {
    let a = h.accounts()?;
    a.switch(req.account_id.trim())?;
    h.oauth_update(true).await?;
    Ok(Json(json!({"status":a.status()?,"restartRequired":false})))
}
async fn logout(State(h): App, input: Option<Json<Input>>) -> Reply {
    let Json(req) = input.unwrap_or_default();
    let a = h.accounts()?;
    a.logout(req.account_id.trim(), req.reset_client).await?;
    h.oauth_update(false).await?;
    Ok(Json(json!({"status":a.status()?,"restartRequired":false})))
}
