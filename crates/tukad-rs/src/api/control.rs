use super::*;

fn receipt(h: &Host, r: Receipt, status: StatusCode) -> Reply<Response> {
    let mut body = json!(r);
    let ready = !r.session_id.is_empty()
        && r.state != "deleted"
        && h.runs.queue.session_ready(&r.session_id)?;
    body["sessionReady"] = json!(ready);
    // A short failure can predate the first stream subscription. Only attach
    // the explanation for this attempt, never one from a later submission.
    if matches!(r.state.as_str(), "blocked" | "error" | "needs_review")
        && !r.run_id.is_empty()
        && let Some(mut error) = h.runs.queue.lane(&r.session_id)?.last_run_error()
        && error["runId"] == r.run_id
    {
        describe_error(&mut error, r.state == "needs_review");
        body["error"] = error;
    }
    if !ready && matches!(r.state.as_str(), "accepted" | "queued" | "claimed") {
        body["state"] = json!("preparing");
    }
    Ok((status, Json(body)).into_response())
}
fn command(v: Value, epoch: bool) -> Result<Command> {
    if epoch && v["historyEpoch"].as_u64().is_none() {
        return Err(Error::Input);
    }
    serde_json::from_value(v).map_err(|_| Error::Input)
}

impl Caller {
    pub(super) fn run_queue(&self, h: &Host) -> Result<Queue> {
        let q = h.runs.queue.clone();
        if let Some(lease) = &self.lease {
            if lease.cancel.is_cancelled() {
                return Err(Error::Denied);
            }
            return Ok(q.with_remote_lease(lease.id));
        }
        if !self.local {
            return Err(Error::Denied);
        }
        let mcp = if self.mcp {
            h.live_local().mcp.authority()
        } else {
            None
        };
        Ok(q.with_mcp_authority(mcp))
    }
}
impl Host {
    pub(super) async fn admit(
        self: &Arc<Self>,
        mut input: Value,
        legacy: bool,
        caller: &Caller,
    ) -> Result<Receipt> {
        let sid = input["sessionId"].as_str().unwrap_or_default().to_owned();
        if let Some(v) = input.get("sessionId")
            && !v.is_string()
        {
            return Err(Error::Input);
        }
        let mut cmd = if legacy {
            let mut cmd = Command::fresh("legacy");
            if !sid.is_empty() {
                cmd.history_epoch = self.runs.queue.lane(&sid)?.epoch
            }
            cmd
        } else {
            let id = input["operationId"].as_str().ok_or(Error::Input)?;
            let issued = input["issuedAt"].as_u64().ok_or(Error::Input)?;
            let epoch = input["historyEpoch"].as_u64().ok_or(Error::Input)?;
            Command {
                action: "submit".into(),
                operation_id: id.into(),
                history_epoch: epoch,
                issued_at: issued,
                ..Default::default()
            }
        };
        let obj = input.as_object_mut().ok_or(Error::Input)?;
        for k in ["operationId", "issuedAt", "historyEpoch"] {
            obj.remove(k);
        }
        if obj.keys().any(|s| {
            !matches!(
                s.as_str(),
                "sessionId"
                    | "message"
                    | "model"
                    | "mode"
                    | "chatModel"
                    | "asyncTasksV1"
                    | "images"
                    | "files"
                    | "projectId"
            )
        }) {
            return Err(Error::Input);
        }
        if obj.get("asyncTasksV1").is_some_and(|v| !v.is_boolean()) {
            return Err(Error::Input);
        }
        if input.get("message").is_none() {
            input["message"] = json!("")
        }
        let message = input["message"].as_str().ok_or(Error::Input)?;
        if message.len() > 65536
            || message.contains('\0')
            || !matches!(
                input.get("mode").map(|v| v.as_str().unwrap_or("invalid")),
                None | Some("" | "auto" | "plan")
            )
        {
            return Err(Error::Input);
        }
        if !legacy
            && let Some(receipt) = self.runs.queue.replay_submission(&sid, &mut cmd, &input)?
        {
            return Ok(receipt);
        }
        let channel = !sid.is_empty() && self.runs.queue.channel_session(&sid)?;
        if channel
            && (input["mode"] == "plan" || message.split_whitespace().next() == Some("/plan"))
        {
            return Err(Error::Input);
        }
        let requested = input
            .get("model")
            .map(|v| v.as_str().ok_or(Error::Input))
            .transpose()?
            .unwrap_or_default();
        let mut id = "";
        let mut level = "";
        if !input["chatModel"].is_null() {
            let chat = input["chatModel"].as_object().ok_or(Error::Input)?;
            if chat
                .iter()
                .any(|(k, v)| (k != "id" && k != "thinkingLevel") || !v.is_string())
            {
                return Err(Error::Unsupported);
            }
            id = input["chatModel"]["id"].as_str().unwrap_or_default();
            level = input["chatModel"]["thinkingLevel"]
                .as_str()
                .unwrap_or_default();
        }
        let profiles = self.profiles();
        let selected = if sid.is_empty() {
            profiles.checked(requested, id, level, false).await?
        } else {
            let connection = self.connection_name(&sid)?;
            if !requested.is_empty() && requested != connection {
                return Err(Error::Conflict);
            }
            if !input["chatModel"].is_null() {
                profiles.checked(&connection, id, level, false).await?
            } else {
                self.selected(&sid)?
            }
        };
        let reset = id.is_empty() && level.is_empty();
        if sid.is_empty() && profiles.settings.is_some() {
            input["model"] = json!(selected.name);
        }
        if input.get("projectId").is_some_and(|v| !v.is_string()) {
            return Err(Error::Input);
        }
        if !input["chatModel"].is_null() {
            input["chatModel"] = if reset {
                json!({"id":"","thinkingLevel":""})
            } else {
                json!({"id":selected.model.route().model,"thinkingLevel":selected.local.thinking})
            };
        }
        if legacy
            && [
                ("images", selected.local.images),
                ("files", selected.local.files),
            ]
            .into_iter()
            .any(|(k, allowed)| !allowed && input[k].as_array().is_some_and(|a| !a.is_empty()))
        {
            return Err(Error::Unsupported);
        }
        let (input, bytes) = self.normalize_uploads(input, &selected.local).await?;
        cmd.media_bytes = bytes;
        let mut queue = caller.run_queue(self)?;
        if profiles.settings.is_some() {
            queue = queue.with_fallback_roots(&selected.local.sources.roots);
        }
        if legacy && caller.lease.is_some() && caller.mcp {
            queue = queue.with_mcp_authority(self.live_local().mcp.authority());
        }
        let queue = if channel {
            queue.with_mcp_authority(None)
        } else {
            queue
        };
        queue.submit(&sid, cmd, input)
    }
}
pub(super) async fn submit(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Json(input): Json<Value>,
) -> Reply<Response> {
    if !h.runs.queue.shared_runs() {
        return Err(Failure::disabled());
    }
    let r = h.admit(input, false, &caller).await?;
    if r.state == "accepted" {
        h.kick(&r.session_id)?
    }
    receipt(&h, r, StatusCode::ACCEPTED)
}
pub(super) async fn operation(State(h): App, Path(op): Path<String>) -> Reply<Response> {
    let r = h.runs.queue.lookup(&op)?.ok_or_else(Failure::missing)?;
    receipt(&h, r, StatusCode::OK)
}
pub(super) async fn pending(
    State(h): App,
    Extension(caller): Extension<Caller>,
) -> Reply<Response> {
    let mut out = vec![];
    for lane in h.runs.queue.uncreated()? {
        out.push(h.state(&lane, &caller)?)
    }
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(out)).into_response())
}
pub(super) async fn snapshot(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Path(sid): Path<String>,
    headers: axum::http::HeaderMap,
) -> Reply<Response> {
    let lane = h.lookup_lane(&sid)?;
    let state = h.state(&lane, &caller)?;
    // The action projection can change with the lease and the steering
    // window even when the persisted queue revision is unchanged.
    let payload = serde_json::to_vec(&state).map_err(|_| Error::Storage)?;
    let tag = format!(
        "\"{}:{}:{}:{:.16}\"",
        h.runs.shared.boot,
        lane.epoch,
        lane.revision,
        format!("{:x}", Sha256::digest(&payload))
    );
    let cached = headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .any(|s| s == "*" || s.strip_prefix("W/").unwrap_or(s) == tag);
    let response = if cached {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, "application/json")], payload).into_response()
    };
    Ok((
        [
            (header::CACHE_CONTROL, "private, no-cache"),
            (header::ETAG, tag.as_str()),
        ],
        response,
    )
        .into_response())
}
pub(super) async fn cancel_operation(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Path(op): Path<String>,
    Json(value): Json<Value>,
) -> Reply {
    let mut cmd = command(value, false)?;
    cmd.action = "cancel_operation".into();
    cmd.target_operation_id = op;
    apply(&h, &caller, "", cmd)
}
fn apply(host: &Arc<Host>, caller: &Caller, sid: &str, cmd: Command) -> Reply {
    let rec = caller.run_queue(host)?.act(sid, cmd)?;
    if !rec.session_id.is_empty() {
        if rec.state == "stopping" {
            host.runs.slot(&rec.session_id)?.cancel(&rec.run_id)?
        }
        host.kick(&rec.session_id)?;
    }
    Ok(Json(json!(rec)))
}
pub(super) async fn action(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Path(sid): Path<String>,
    Json(value): Json<Value>,
) -> Reply<Response> {
    let cmd = command(value, true)?;
    if !h.runs.queue.shared_runs()
        && !matches!(
            cmd.action.as_str(),
            "remove" | "stop" | "resolve_review" | "cancel_operation"
        )
    {
        return Err(Failure::disabled());
    }
    match cmd.action.as_str() {
        "steer" | "convert_to_steer" | "cancel_question" => target(&h, &caller, &sid, cmd).await,
        "cancel_operation" => Err(Error::Input.into()),
        _ => Ok(apply(&h, &caller, &sid, cmd)?.into_response()),
    }
}
pub(super) async fn steer(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Path(sid): Path<String>,
    Json(value): Json<Value>,
) -> Reply<Response> {
    let targeted = ["targetRunId", "operationId"]
        .iter()
        .any(|k| value[*k].as_str().is_some_and(|s| !s.is_empty()))
        || !value["historyEpoch"].is_null();
    let mut cmd = command(value, targeted)?;
    let text = cmd.message.trim();
    if (text.is_empty() && cmd.images.is_empty() && cmd.files.is_empty()) || text.len() > 65536 {
        return Err(Error::Input.into());
    }
    if matches!(
        text.split_whitespace().next(),
        Some("/plan" | "/approve" | "/keep")
    ) {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_work_command"));
    }
    if targeted {
        if !h.runs.queue.shared_runs() {
            return Err(Error::Input.into());
        }
        if cmd.target_run_id.is_empty() || cmd.operation_id.is_empty() {
            return Err(Error::Input.into());
        }
        cmd.action = "steer".into();
        return target(&h, &caller, &sid, cmd).await;
    }
    // The legacy client knows only the session ID. Bind the operation to
    // the observed attempt so a racing turn can never receive the message.
    let lane = h.lookup_lane(&sid)?;
    let Some(active) = &lane.active else {
        return Err(Failure(StatusCode::CONFLICT, "not_running"));
    };
    if active.kind == "manual_compaction" {
        return Err(Failure(StatusCode::CONFLICT, "compacting"));
    }
    let cmd = Command {
        message: text.to_owned(),
        images: cmd.images,
        files: cmd.files,
        history_epoch: lane.epoch,
        target_run_id: active.run.0.clone(),
        ..Command::fresh("steer")
    };
    target(&h, &caller, &sid, cmd).await.map_err(|e| match e.0 {
        StatusCode::CONFLICT => Failure(StatusCode::CONFLICT, "not_running"),
        StatusCode::TOO_MANY_REQUESTS => {
            Failure(StatusCode::TOO_MANY_REQUESTS, "too_many_requests")
        }
        _ => e,
    })
}
pub(super) async fn cancel(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Path(sid): Path<String>,
    body: axum::body::Bytes,
) -> Reply<Response> {
    if body.is_empty() {
        let lane = match h.runs.queue.lane(&sid) {
            Ok(lane) => lane,
            Err(Error::Input) => {
                h.runs.slot(&sid)?;
                return Ok(StatusCode::NO_CONTENT.into_response());
            }
            Err(e) => return Err(e.into()),
        };
        let mut cmd = Command::fresh("stop");
        cmd.history_epoch = lane.epoch;
        if let Some(active) = lane.active {
            cmd.target_run_id = active.run.0;
            match apply(&h, &caller, &sid, cmd) {
                Err(e) if e.0 != StatusCode::CONFLICT => return Err(e),
                _ => (),
            }
        } else if let Some(id) = lane.question() {
            cmd.action = "cancel_question".into();
            cmd.target_question_id = id.to_owned();
            target(&h, &caller, &sid, cmd).await?;
        }
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let mut cmd = command(
        serde_json::from_slice(&body).map_err(|_| Error::Input)?,
        true,
    )?;
    if !cmd.target_question_id.is_empty() {
        if !h.runs.queue.shared_runs() {
            return Err(Failure::disabled());
        }
        cmd.action = "cancel_question".into();
        return target(&h, &caller, &sid, cmd).await;
    }
    cmd.action = "stop".into();
    Ok(apply(&h, &caller, &sid, cmd)?.into_response())
}
async fn target(h: &Arc<Host>, caller: &Caller, sid: &str, cmd: Command) -> Reply<Response> {
    let slot = h.runs.slot(sid)?;
    let cancelling = cmd.action == "cancel_question";
    let (receipt, first) = caller.run_queue(h)?.reserve(sid, cmd.clone())?;
    if !first {
        if !matches!(
            receipt.state.as_str(),
            "cancelled" | "steered" | "stopping" | "needs_review" | "error"
        ) {
            return Err(Error::Conflict.into());
        }
        return Ok(Json(json!(receipt)).into_response());
    }
    // A question may already be visible while a sibling command holds the
    // gate. Stop that exact run and let its worker close the question.
    if receipt.state == "stopping" {
        slot.cancel(&receipt.run_id)?;
        h.kick(sid)?;
        return Ok(Json(json!(receipt)).into_response());
    }
    if cancelling {
        // The reservation is already durable. Disconnecting while we wait
        // for the worker must not strand a question in the stopping phase.
        let host = h.clone();
        let task = h.runs.shared.workers.spawn(async move {
            let _gate = slot.gate.lock().await;
            let sid = &receipt.session_id;
            let result = host.session(sid).and_then(|mut session| {
                host.cancel_waiting(&slot, &mut session, &cmd.target_question_id)
            });
            let settled = host.runs.queue.settle(&receipt, result.is_ok())?;
            host.kick(sid)?;
            result.map(|()| settled)
        });
        let receipt = task.await.map_err(|_| Error::Storage)??;
        return Ok(Json(json!(receipt)).into_response());
    }
    let delivered = (|| -> Result<_> {
        let lane = h.runs.queue.lane(sid)?;
        let active = lane
            .active
            .as_ref()
            .filter(|f| {
                f.source() == "client" && f.phase == "running" && f.run.0 == cmd.target_run_id
            })
            .ok_or(Error::Conflict)?;
        let direct;
        let (text, input) = if cmd.action == "convert_to_steer" {
            let input = lane.conversion_input(&cmd.item_id)?;
            (input["message"].as_str().unwrap_or_default(), input)
        } else {
            direct = json!({"images":cmd.images, "files":cmd.files});
            (cmd.message.as_str(), &direct)
        };
        if matches!(
            text.split_whitespace().next(),
            Some("/plan" | "/approve" | "/keep")
        ) {
            return Err(Error::Input);
        }
        let profile = slot.current()?.ok_or(Error::Conflict)?;
        // Resolve before interrupting. A rejected conversion must leave the
        // original FIFO item intact, not stop the worker and lose its files.
        let media = if ["images", "files"]
            .iter()
            .any(|k| input[*k].as_array().is_some_and(|items| !items.is_empty()))
        {
            h.resolve_attachments(input, &h.selected(sid)?.local, cmd.action == "steer")?
        } else {
            Vec::new()
        };
        profile
            .steering
            .enqueue_with_notice(&active.run, text, media, |msg| {
                h.runs
                    .publish("run_steered", json!({"sessionId":sid,"steer":msg}));
            })
    })();
    let receipt = h.runs.queue.settle(&receipt, delivered.is_ok())?;
    h.kick(sid)?;
    let steer = delivered?;
    if cmd.action == "steer" {
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({"receipt":receipt,"steer":steer})),
        )
            .into_response());
    }
    Ok(Json(json!(receipt)).into_response())
}
