use super::*;
use tuka_agent::review::{self, Settlement};
use tuka_runtime::Cursor;

pub(super) async fn status(State(h): App, Path(sid): Path<String>) -> Reply {
    let slot = h.runs.slot(&sid)?;
    let _guard = slot.control_gate().await?;
    let lane = h.lookup_lane(&sid)?;
    if lane.running() {
        return Err(Error::Conflict.into());
    }
    let mut v = review::status(&h.session(&sid)?)?;
    v["historyEpoch"] = json!(lane.epoch);
    v["revision"] = json!(lane.revision);
    Ok(Json(v))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Review {
    history_epoch: u64,
    #[serde(flatten)]
    settlement: Settlement,
}

pub(super) async fn review(
    State(h): App,
    Path(sid): Path<String>,
    Json(input): Json<Review>,
) -> Reply {
    // Updating an unknown external effect is a local owner operation. The
    // ordinary ask_user answer route can never resolve an interrupted tool.
    if !h.local.managed {
        return Err(Error::Denied.into());
    }
    let slot = h.runs.slot(&sid)?;
    let _guard = slot.control_gate().await?;
    let lane = h.lookup_lane(&sid)?;
    if lane.epoch != input.history_epoch || lane.running() || lane.gate != "needs_review" {
        return Err(Error::Conflict.into());
    }
    let mut session = h.session(&sid)?;
    let mut v = input.settlement.commit(&mut session)?;
    let lane = h.runs.queue.lane(&sid)?;
    v["historyEpoch"] = json!(lane.epoch);
    v["revision"] = json!(lane.revision);
    h.runs.changed(&lane);
    if let Some(q) = view::question(&session) {
        run::events::publish_question(&h.runs.queue, &h.runs.updates, &slot.tape, q);
    }
    h.runs.publish("session_updated", json!({"sessionId":sid}));
    Ok(Json(v))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Resume {
    operation_id: String,
    issued_at: u64,
    history_epoch: u64,
    expected_revision: u64,
    cursor: Cursor,
}

pub(super) async fn resume(
    State(h): App,
    Path(sid): Path<String>,
    Json(input): Json<Resume>,
) -> Reply<Response> {
    if input.expected_revision == 0 {
        return Err(Error::Input.into());
    }
    let cmd = Command {
        operation_id: input.operation_id,
        issued_at: input.issued_at,
        history_epoch: input.history_epoch,
        expected_revision: input.expected_revision,
        ..Default::default()
    };
    let receipt = h.resume_turn(&sid, cmd, input.cursor).await?;
    Ok((StatusCode::ACCEPTED, Json(receipt)).into_response())
}
