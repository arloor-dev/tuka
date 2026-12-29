use super::*;
pub(super) fn routes() -> Router<Arc<Host>> {
    Router::new()
        .route("/status", get(status))
        .route("/bind", get(bind).post(confirm).delete(unbind))
        .layer(DefaultBodyLimit::max(4096))
}
async fn status(State(h): App) -> Reply {
    Ok(Json(h.feishu_status()))
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Pair {
    token: String,
    code: String,
}
fn choose<'a>(first: &'a str, second: &'a str) -> &'a str {
    if first.trim().is_empty() {
        second.trim()
    } else {
        first.trim()
    }
}
async fn bind(State(h): App, Query(q): Query<Pair>) -> Reply {
    let code = choose(&q.token, &q.code);
    if code.is_empty() {
        return Ok(Json(h.runs.queue.feishu_status()?));
    }
    let v = h.runs.queue.feishu_code(code, false)?;
    Ok(Json(
        json!({"valid":v["valid"],"reason":v["reason"].as_str().unwrap_or_default(),
        "conflict":v["conflict"].as_str().unwrap_or_default(),"alreadyBound":v["alreadyBound"]==true,
        "bound":v["bound"]==true,"openId":v["openId"].as_str().unwrap_or_default()}),
    ))
}
async fn confirm(State(h): App, Json(q): Json<Pair>) -> Reply<Response> {
    let v = h.runs.queue.feishu_code(choose(&q.code, &q.token), true)?;
    if v["ok"] == true {
        return Ok(Json(v).into_response());
    }
    let (status, code, message) = if v["conflict"] == "open_id_taken" {
        (
            StatusCode::CONFLICT,
            "already_exists",
            "该飞书账号已绑定其他账号，请先在飞书发送 /unbind",
        )
    } else if v["conflict"] == "user_taken" {
        (
            StatusCode::CONFLICT,
            "already_exists",
            "当前本机已绑定其他飞书账号，请先解绑后再试",
        )
    } else if v["reason"] == "expired" {
        (
            StatusCode::BAD_REQUEST,
            "invalid_argument",
            "配对码已过期，请在飞书私聊重新发送 /bind",
        )
    } else {
        (
            StatusCode::BAD_REQUEST,
            "invalid_argument",
            "配对码无效，请在飞书私聊重新发送 /bind",
        )
    };
    Ok((status, Json(json!({"code":code,"message":message}))).into_response())
}
async fn unbind(State(h): App) -> Reply {
    Ok(Json(
        json!({"ok":true,"bound":false,"removed":h.runs.queue.feishu_unbind(None)?}),
    ))
}
