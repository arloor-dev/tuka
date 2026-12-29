use super::*;
use tuka_store::queue::SideChat;

fn item(s: SideChat, model: &str) -> Value {
    let lane = s.lane;
    json!({"id":lane.session,"parentSessionId":s.fork.parent_session_id,
        "forkAfterEventId":s.fork.fork_after_event_id,"forkTurnCount":s.fork.fork_turn_count,
        "updatedAt":view::stamp(s.updated),"model":model,"title":s.title,
        "unread":s.unread,"running":lane.running(),"queueDepth":lane.pending(),
        "pauseReason":lane.pause,"revision":lane.revision,"historyEpoch":lane.epoch})
}
pub(super) async fn list(State(h): App, Path(sid): Path<String>) -> Reply {
    h.lookup_lane(&sid)?;
    let model = h.connection_name(&sid)?;
    let chats = h
        .runs
        .queue
        .branches(&sid)?
        .into_iter()
        .map(|s| item(s, &model))
        .collect::<Vec<_>>();
    Ok(Json(json!({"sideChats":chats})))
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    title: String,
    operation_id: String,
    issued_at: Option<u64>,
    history_epoch: Option<u64>,
    expected_revision: Option<u64>,
}
pub(super) async fn create(
    State(h): App,
    Path(sid): Path<String>,
    body: axum::body::Bytes,
) -> Reply {
    let lane = h.lookup_lane(&sid)?;
    let input: Create = if body.is_empty() {
        Create::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| Error::Input)?
    };
    let mut cmd = Command::fresh("fork");
    if !input.operation_id.is_empty() {
        if !h.runs.queue.shared_runs() {
            return Err(Failure::disabled());
        }
        cmd.operation_id = input.operation_id;
        cmd.issued_at = input.issued_at.ok_or(Error::Input)?;
        cmd.history_epoch = input.history_epoch.ok_or(Error::Input)?;
    } else {
        cmd.history_epoch = input.history_epoch.unwrap_or(lane.epoch);
    }
    cmd.expected_revision = input.expected_revision.unwrap_or(0);
    let (id, new) = h.runs.queue.fork(&sid, cmd, &input.title)?;
    let child = h
        .runs
        .queue
        .branches(&sid)?
        .into_iter()
        .find(|s| s.lane.session == id)
        .ok_or(Error::Conflict)?;
    if new {
        h.runs.publish(
            "side_chat_created",
            json!({"sessionId":id,"parentSessionId":sid,"title":child.title}),
        )
    }
    Ok(Json(
        json!({"sideChat":item(child,&h.connection_name(&sid)?)}),
    ))
}
