use super::*;
use chrono::Utc;
use tuka_store::queue::schedules::{Draft, Task};

pub(super) fn routes() -> Router<Arc<Host>> {
    Router::new()
        .route("/schedules", get(list).post(create))
        .route("/schedules/{id}", get(one).put(update).delete(delete))
        .route("/schedules/{id}/run", post(run))
        .layer(DefaultBodyLimit::max(16 << 10))
}
fn id(s: &str) -> Reply<i64> {
    s.parse::<i64>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or(Failure(StatusCode::BAD_REQUEST, "invalid_argument"))
}
fn missing(e: Error) -> Failure {
    if e == Error::Input {
        Failure::missing()
    } else {
        e.into()
    }
}
fn invalid(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"code":"invalid_argument","message":message})),
    )
        .into_response()
}
async fn list(State(h): App) -> Reply {
    Ok(Json(json!({"schedules":h.runs.queue.schedules()?})))
}
async fn one(State(h): App, Path(raw): Path<String>) -> Reply {
    Ok(Json(
        json!({"schedule":h.runs.queue.schedule(id(&raw)?).map_err(missing)?}),
    ))
}
async fn create(State(h): App, body: axum::body::Bytes) -> Reply<Response> {
    save(&h, None, &body)
}
async fn update(
    State(h): App,
    Path(raw): Path<String>,
    body: axum::body::Bytes,
) -> Reply<Response> {
    save(&h, Some(id(&raw)?), &body)
}
fn save(h: &Host, id: Option<i64>, raw: &[u8]) -> Reply<Response> {
    let Ok(mut draft) = serde_json::from_slice::<Draft>(raw) else {
        return Ok(invalid("请求必须是包含任务字段的 JSON"));
    };
    if let Err(message) = draft.normalize(id.is_none()) {
        return Ok(invalid(message));
    }
    let task = match h.runs.queue.save_schedule(id, draft) {
        Err(Error::Conflict) if id.is_none() => {
            return Ok(invalid("每个用户最多创建 20 个定时任务"));
        }
        other => other.map_err(missing)?,
    };
    let status = if id.is_none() {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(json!({"schedule":task}))).into_response())
}
async fn delete(State(h): App, Path(raw): Path<String>) -> Reply<StatusCode> {
    let cancelled = h.runs.queue.delete_schedule(id(&raw)?).map_err(missing)?;
    for sid in cancelled {
        if let Ok(lane) = h.runs.queue.lane(&sid) {
            h.runs.changed(&lane)
        }
    }
    Ok(StatusCode::NO_CONTENT)
}
async fn run(State(h): App, Path(raw): Path<String>) -> Reply<Response> {
    let mut tasks = match h.schedule_tick(Some(id(&raw)?)) {
        Err(Error::Conflict) => {
            return Ok((
                StatusCode::CONFLICT,
                Json(json!({"code":"already_running","message":"任务正在执行，请稍后再试"})),
            )
                .into_response());
        }
        result => result.map_err(missing)?,
    };
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"schedule":tasks.pop().ok_or_else(Failure::missing)?})),
    )
        .into_response())
}

impl Host {
    pub fn start_schedules(self: &Arc<Self>) {
        let h = self.clone();
        self.runs.shared.workers.spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {biased;_=h.runs.shared.shutdown.cancelled()=>break,_=ticker.tick()=>{}}
                if let Err(e) = h.schedule_tick(None) {
                    log::warn!("claim scheduled tasks failed: {}", code(e));
                }
            }
        });
    }
    fn schedule_tick(self: &Arc<Self>, manual: Option<i64>) -> Result<Vec<Task>> {
        if self.runs.shared.shutdown.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let profiles = self.profiles();
        let local = self.live_local();
        let queue = self
            .runs
            .queue
            .clone()
            .with_fallback_roots(&local.sources.roots)
            .with_mcp_authority(local.mcp.authority().filter(|_| local.permissions.mcp));
        let tasks = queue.claim_schedules(manual, Utc::now(), &profiles.default)?;
        for t in &tasks {
            for occurrence in &t.pending_occurrences {
                let sid = &occurrence.session_id;
                self.runs
                    .publish("session_updated", json!({"sessionId":sid}));
                if let Err(e) = self.kick(sid) {
                    self.runs
                        .publish("run_error", json!({"sessionId":sid,"code":code(e)}));
                }
            }
        }
        Ok(tasks)
    }
}
