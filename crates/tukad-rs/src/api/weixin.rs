use super::*;
pub(super) fn routes() -> Router<Arc<Host>> {
    Router::new()
        .route("/status", get(status))
        .route("/login/start", post(start))
        .route("/login/status", get(login))
        .route("/login/verify", post(verify))
        .route("/reconnect", post(reconnect))
        .route("/account", axum::routing::delete(remove))
}
async fn status(State(h): App) -> Reply {
    Ok(Json(h.weixin_status()?))
}
async fn start(State(h): App) -> Reply {
    h.weixin_start()
        .await
        .map(Json)
        .map_err(|_| Failure(StatusCode::BAD_GATEWAY, "unavailable"))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Login {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    code: String,
}
async fn login(State(h): App, Query(q): Query<Login>) -> Reply {
    Ok(Json(h.weixin_login(q.session_id.trim(), None)?))
}
async fn verify(State(h): App, Json(q): Json<Login>) -> Reply {
    h.weixin_login(q.session_id.trim(), Some(q.code.trim()))
        .map(Json)
        .map_err(|_| Failure(StatusCode::BAD_REQUEST, "invalid_argument"))
}
async fn reconnect(State(h): App) -> Reply {
    h.weixin_reconnect()?;
    status(State(h)).await
}
async fn remove(State(h): App) -> Reply {
    let removed = h.weixin_remove(None).await?;
    Ok(Json(
        json!({"ok":true,"removed":removed,"status":h.weixin_status()?}),
    ))
}
