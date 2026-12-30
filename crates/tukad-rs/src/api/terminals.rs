use super::*;
use crate::terminal::{InputError, MAX_INPUT, MAX_LIVE};
use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, Method},
};
use tuka_pty::Size;

const PROTOCOL: &str = "x-terminal-protocol";
const GENERATION: &str = "x-terminal-generation";
const MIME: &str = "application/vnd.tuka.terminal-stream";
pub(super) fn routes(host: &Arc<Host>) -> Router<Arc<Host>> {
    Router::new()
        .route("/terminals", get(list).post(create))
        .route("/terminals/{id}", axum::routing::delete(remove))
        .route("/terminals/{id}/stream", get(stream))
        .route("/terminals/{id}/input", post(input))
        .route("/terminals/{id}/resize", post(resize))
        .route_layer(middleware::from_fn_with_state(host.clone(), check))
}
async fn check(State(h): App, req: Request, next: Next) -> Response {
    if !h.terminals.enabled() {
        return Failure(StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    let listing = req.uri().path().ends_with("/terminals")
        && matches!(req.method(), &Method::GET | &Method::HEAD);
    if !listing && !req.headers().get(PROTOCOL).is_some_and(|v| v == "2") {
        return Failure(StatusCode::UPGRADE_REQUIRED, "terminal_upgrade_required").into_response();
    }
    let mut res = next.run(req).await;
    res.headers_mut()
        .insert(PROTOCOL, HeaderValue::from_static("2"));
    res
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Open {
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    session_id: String,
    #[serde(flatten)]
    size: Dimensions,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Dimensions {
    rows: u16,
    cols: u16,
    #[serde(default)]
    pixel_width: u16,
    #[serde(default)]
    pixel_height: u16,
}
impl Dimensions {
    fn checked(&self) -> Reply<Size> {
        if !(2..=500).contains(&self.cols) || !(1..=200).contains(&self.rows) {
            return Err(invalid());
        }
        Ok(Size {
            cols: self.cols,
            rows: self.rows,
            pixel_width: self.pixel_width,
            pixel_height: self.pixel_height,
        })
    }
}
fn invalid() -> Failure {
    Failure(StatusCode::BAD_REQUEST, "invalid_argument")
}

async fn list(State(h): App) -> Json<Value> {
    Json(
        json!({"terminals":h.terminals.list(),"limits":{"maxLive":MAX_LIVE,"maxPerWorkspace":MAX_LIVE}}),
    )
}
async fn create(State(h): App, data: Bytes) -> Reply<(StatusCode, Json<Value>)> {
    if data.len() > 64 << 10 {
        return Err(invalid());
    }
    let open: Open = serde_json::from_slice(&data).map_err(|_| invalid())?;
    let size = open.size.checked()?;
    let sources = h.terminal_sources(open.project_id, open.session_id)?;
    let path = if open.cwd.is_empty() {
        sources.roots.first().ok_or_else(invalid)?.as_path()
    } else {
        std::path::Path::new(&open.cwd)
    };
    let cwd = sources.browse_root(path)?;
    if !sources
        .roots
        .iter()
        .any(|root| sources.browse_root(root).is_ok_and(|r| cwd.starts_with(r)))
    {
        return Err(Error::Denied.into());
    }
    let mgr = h.terminals.clone();
    // A dropped request cannot abort an already running spawn_blocking job.
    let cancelled = tokio_util::sync::CancellationToken::new();
    let _guard = cancelled.clone().drop_guard();
    let info = tokio::task::spawn_blocking(move || mgr.create(&cwd, size, cancelled))
        .await
        .map_err(|_| Error::Transport)?
        .map_err(|e| match e {
            Error::Unsupported => {
                Failure(StatusCode::FAILED_DEPENDENCY, "terminal_runtime_missing")
            }
            Error::RateLimit(_) => Failure(StatusCode::TOO_MANY_REQUESTS, "terminal_limit"),
            Error::Denied => Failure(StatusCode::FORBIDDEN, "forbidden"),
            Error::Input => Failure(StatusCode::BAD_REQUEST, "invalid_workspace"),
            _ => Failure(StatusCode::SERVICE_UNAVAILABLE, "terminal_unavailable"),
        })?;
    Ok((StatusCode::CREATED, Json(info)))
}
async fn resize(State(h): App, Path(id): Path<String>, data: Bytes) -> Reply<StatusCode> {
    let t = h.terminals.get(&id, false).ok_or_else(Failure::missing)?;
    if data.len() > 2048 {
        return Err(invalid());
    }
    let size: Dimensions = serde_json::from_slice(&data).map_err(|_| invalid())?;
    t.resize(size.checked()?)
        .map_err(|_| Failure(StatusCode::CONFLICT, "terminal_unavailable"))?;
    Ok(StatusCode::NO_CONTENT)
}
fn number(headers: &HeaderMap, name: &str) -> Reply<Option<u64>> {
    let mut values = headers.get_all(name).iter();
    let Some(head) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(invalid());
    }
    let text = head.to_str().map_err(|_| invalid())?;
    if !text.as_bytes().iter().all(u8::is_ascii_digit) {
        return Err(invalid());
    }
    Ok(Some(text.parse().map_err(|_| invalid())?))
}
async fn input(
    State(h): App,
    Path(id): Path<String>,
    headers: HeaderMap,
    data: Bytes,
) -> Reply<StatusCode> {
    let t = h.terminals.get(&id, false).ok_or_else(Failure::missing)?;
    let seq = number(&headers, "x-terminal-seq")?;
    let generation = number(&headers, GENERATION)?.ok_or_else(invalid)?;
    if data.len() > MAX_INPUT {
        return Err(Failure(StatusCode::PAYLOAD_TOO_LARGE, "input_too_large"));
    }
    t.input(data.to_vec(), seq, generation)
        .await
        .map_err(|e| match e {
            InputError::Generation => Failure(StatusCode::PRECONDITION_FAILED, "stale_input"),
            InputError::Size => Failure(StatusCode::PAYLOAD_TOO_LARGE, "input_too_large"),
            InputError::Sequence => Failure(StatusCode::CONFLICT, "invalid_sequence"),
            InputError::Timeout => Failure(StatusCode::GATEWAY_TIMEOUT, "timeout"),
            InputError::Closed => Failure(StatusCode::CONFLICT, "terminal_unavailable"),
        })?;
    Ok(StatusCode::NO_CONTENT)
}
async fn remove(
    State(h): App,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Reply<StatusCode> {
    let force = match q.get("force").map(String::as_str) {
        None | Some("" | "0") => false,
        Some("1") => true,
        _ => return Err(invalid()),
    };
    h.terminals
        .get(&id, false)
        .ok_or_else(Failure::missing)?
        .close(force);
    Ok(StatusCode::ACCEPTED)
}
#[derive(Deserialize)]
struct Cursor {
    #[serde(rename = "afterSeq", default)]
    after: u64,
}
async fn stream(
    State(h): App,
    Path(id): Path<String>,
    method: Method,
    Query(cursor): Query<Cursor>,
) -> Reply<Response> {
    let terminal = h.terminals.get(&id, true).ok_or_else(Failure::missing)?;
    let mut response = Response::builder().header(header::CONTENT_TYPE, MIME);
    if method == Method::HEAD {
        return Ok(response.body(Body::empty()).unwrap());
    }
    let mut sub = terminal
        .attach(cursor.after)
        .map_err(|_| Failure(StatusCode::CONFLICT, "invalid_sequence"))?;
    response = response
        .header("x-terminal-replay-end", sub.end)
        .header(GENERATION, sub.generation)
        .header("x-accel-buffering", "no");
    if let Some(replay) = sub.replay {
        response = response.header("x-terminal-replay", replay)
    }
    let stop = h.runs.shared.shutdown.clone();
    let frames = async_stream::stream! {
        loop{
            let frame=tokio::select!{biased;_=stop.cancelled()=>None,f=sub.next()=>f};
            let Some(frame)=frame else{break};
            let exit=frame.0==5;
            yield Ok::<_,std::convert::Infallible>(frame.encode());
            if exit{break}
        }
    };
    Ok(response.body(Body::from_stream(frames)).unwrap())
}
