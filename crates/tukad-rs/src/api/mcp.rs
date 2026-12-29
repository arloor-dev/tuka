use super::*;
use axum::{
    body::Bytes,
    http::{HeaderMap, Method},
};
use tuka_tools::mcp::Administration;

pub(super) fn routes() -> Router<Arc<Host>> {
    Router::new()
        .route("/servers", get(list))
        .route("/servers/import", post(import))
        .route("/servers/{id}", get(view).put(edit).delete(remove))
        .route("/servers/{id}/{action}", get(page).post(change).put(change))
        .layer(DefaultBodyLimit::max(1 << 20))
}
impl Host {
    fn admin_mcp(&self) -> Reply<Arc<Administration>> {
        let profiles = self.profiles();
        let settings = profiles.settings.as_ref().ok_or(Error::Denied)?;
        settings
            .mcp
            .clone()
            .ok_or(Failure(StatusCode::INTERNAL_SERVER_ERROR, "mcp_store"))
    }
}
fn result(v: Result<Value>) -> Reply {
    v.map(Json).map_err(|e| match e {
        Error::Unsupported => Failure::missing(),
        Error::Conflict => Failure(StatusCode::CONFLICT, "conflict"),
        Error::Storage => Failure(StatusCode::INTERNAL_SERVER_ERROR, "mcp_store"),
        _ => Failure(StatusCode::BAD_REQUEST, "invalid_argument"),
    })
}
fn revision(headers: &HeaderMap) -> &str {
    headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .trim_matches('"')
}
async fn list(State(h): App) -> Reply {
    result(h.admin_mcp()?.list())
}
async fn view(State(h): App, Path(id): Path<String>) -> Reply {
    result(h.admin_mcp()?.view(&id))
}
async fn import(State(h): App, body: Bytes) -> Reply {
    result(h.admin_mcp()?.import(None, &body))
}
async fn edit(State(h): App, Path(id): Path<String>, headers: HeaderMap, body: Bytes) -> Reply {
    result(
        h.admin_mcp()?
            .import(Some((&id, revision(&headers))), &body),
    )
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Filter {
    offset: usize,
}
async fn page(
    State(h): App,
    Path((id, op)): Path<(String, String)>,
    Query(q): Query<Filter>,
) -> Reply {
    if op != "tools" {
        return Err(Failure::missing());
    }
    result(h.admin_mcp()?.page(&id, q.offset))
}
async fn remove(State(h): App, Path(id): Path<String>, headers: HeaderMap, body: Bytes) -> Reply {
    result(
        h.admin_mcp()?
            .change(&id, revision(&headers), "delete", &body)
            .await,
    )
}
async fn change(
    State(h): App,
    Path((id, op)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    if !matches!(
        (method, op.as_str()),
        (Method::PUT, "disabled-tools") | (Method::POST, "enable" | "test" | "disable" | "refresh")
    ) {
        return Err(Failure::missing());
    }
    result(
        h.admin_mcp()?
            .change(&id, revision(&headers), &op, &body)
            .await,
    )
}
