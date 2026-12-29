use super::*;
use std::collections::VecDeque;
use tuka_agent::{
    tasks::{TaskBook, child_name},
    work::Work,
};
use tuka_runtime::message::TaskId;
use tuka_tools::questions::Resolution;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Filter {
    limit: Option<usize>,
    tail: Option<usize>,
    before: Option<usize>,
    offset: usize,
    subagent_ids: Option<String>,
    include_running: u8,
    pub(super) include_inherited: u8,
}
pub(super) async fn detail(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Path(sid): Path<String>,
    Query(q): Query<Filter>,
) -> Reply {
    if q.tail.is_some() && q.before.is_some() || q.limit == Some(0) || q.tail == Some(0) {
        return Err(Error::Input.into());
    }
    let lane = h.lookup_lane(&sid)?;
    let session = h.session(&sid)?;
    let model = h.connection_name(&sid)?;
    let mut summary = h.summary(&session, &sid, &model)?;
    let mut anchor = "";
    let mut profile = None;
    // Hidden results do not consume a cursor position. Keep only the requested
    // window and enrich its task/attachment metadata after the cut.
    let limit = q
        .tail
        .or_else(|| q.before.map(|_| q.limit.unwrap_or(100)))
        .map_or(usize::MAX, |n| n.min(1000));
    let before = q.before.unwrap_or(usize::MAX);
    let mut page = VecDeque::new();
    let mut total = 0usize;
    let fork = h.runs.queue.inherited(&sid)?;
    let skip = if q.include_inherited == 1 {
        0
    } else {
        fork.as_ref().map_or(0, |f| f.boundary)
    };
    for entry in session.entries().get(skip..).ok_or(Error::Conflict)? {
        if matches!(entry.change, tuka_runtime::Change::Model { .. })
            || entry.calls().next().is_some()
        {
            anchor = &entry.id.0;
        }
        if let Some(event) = view::event(entry) {
            if total < before {
                if page.len() == limit {
                    page.pop_front();
                }
                page.push_back((event, anchor, &entry.change));
            }
            total += 1;
        }
    }
    summary["eventCount"] = json!(total);
    let start = total.min(before) - page.len();
    let mut events = Vec::with_capacity(page.len());
    for (mut event, anchor, change) in page {
        if matches!(
            change,
            tuka_runtime::Change::Results { .. } | tuka_runtime::Change::Saved(_)
        ) && event["parts"].as_array().is_some_and(|parts| {
            parts.iter().any(|p| {
                p["type"] == "tool_result"
                    && (p["name"].as_str().and_then(child_name).is_some()
                        || h.local.exports.is_some() && p["name"] == "write_artifact")
            })
        }) {
            if profile.is_none() {
                let slot = h.runs.slot(&sid)?;
                profile = Some((
                    h.session_work(&slot, &sid, Some(&session))?,
                    h.task_book(&slot, session.scope())?,
                ));
            }
            if let Some((work, tasks)) = &profile {
                view::project_tools(
                    &mut event,
                    anchor,
                    work,
                    tasks,
                    matches!(change, tuka_runtime::Change::Saved(_)),
                );
            }
        }
        if !caller.local {
            view::hide_work_paths(&mut event)
        }
        events.push(event);
    }
    images::local_dimensions(&h.store, &mut events);
    // This is a history hint, independent of the queue. Admission checks
    // the live lane atomically when the caller actually requests compaction.
    let can_compact = session.can_compact()?;
    let mut body = json!({"session":summary,"running":lane.running(),"canCompact":can_compact});
    if let Some(dims) = images::dimensions(&h.store, &events) {
        body["imageDimensions"] = dims
    }
    body["events"] = Value::Array(events);
    let choice = h.runs.queue.session_model(&sid)?;
    if !choice.model.is_empty() {
        let profiles = h.profiles();
        // A retired model or thinking level must not make saved chats unreadable.
        body["chatModel"] = match profiles.choose(&model, &choice.model, &choice.thinking) {
            Ok(selected) => selected.info(&profiles)["chatModel"].take(),
            Err(Error::Unsupported | Error::Input | Error::Config) => {
                json!({"id":choice.model,"thinkingLevel":choice.thinking,"catalogProvider":model})
            }
            Err(e) => return Err(e.into()),
        };
    }
    if let Some(fork) = fork {
        body["sideChat"] = json!(fork)
    }
    if q.before.is_some() || q.tail.is_some() {
        body["totalEvents"] = json!(total);
        body["eventsOffset"] = json!(start);
        body["hasMoreEvents"] = json!(start > 0);
    }
    if let Some(q) = &lane.early
        && q.answer.is_some()
    {
        let status = if lane.gate == "needs_review" {
            "needs_review"
        } else {
            "accepted"
        };
        body["questionContinuation"] = json!({"status":status,"requestId":q.request});
    } else if let Some(question) = view::pending_question(&session, &lane) {
        body["questionContinuation"] =
            json!({"status":"collecting","requestId":question["requestId"],"question":question});
        body["pendingQuestion"] = question;
    }
    if !lane.running()
        && let Some(mut error) = lane.last_run_error()
    {
        describe_error(&mut error, lane.gate == "needs_review");
        body["lastRunError"] = error
    }
    if let Some(active) = &lane.active {
        let slot = h.runs.slot(&sid)?;
        body["earlyToolResults"] = json!(slot.tape.early_tools(&active.run)?);
        if let Some(p) = slot.current()? {
            body["pendingSteers"] = json!(p.steering.pending()?)
        }
    }
    Ok(Json(body))
}
pub(super) async fn questions(State(h): App, Query(q): Query<Filter>) -> Reply {
    let mut items = vec![];
    let mut running = vec![];
    for scope in h.runs.queue.sessions()? {
        let lane = h.runs.queue.lane(&scope.session)?;
        if let Some(question) = h.current_question(&lane)? {
            items.push(question)
        }
        if lane.running() {
            running.push(scope.session)
        }
    }
    let mut out = json!({"questions":items});
    if q.include_running == 1 {
        out["runningSessionIds"] = json!(running)
    }
    Ok(Json(out))
}
pub(super) async fn answer(
    State(h): App,
    Path((sid, id)): Path<(String, String)>,
    Json(input): Json<Resolution>,
) -> Reply {
    h.answer(&sid, &id, input).await?;
    Ok(Json(json!({"ok":true})))
}
pub(super) async fn compact(
    State(h): App,
    Path(sid): Path<String>,
    body: axum::body::Bytes,
) -> Reply<Response> {
    let lane = h.lookup_lane(&sid)?;
    let cmd = if body.is_empty() || !h.runs.queue.shared_runs() {
        let mut cmd = Command::fresh("manual_compaction");
        cmd.history_epoch = lane.epoch;
        cmd
    } else {
        if body.len() > 4096 {
            return Err(Error::Input.into());
        }
        serde_json::from_slice(&body).map_err(|_| Error::Input)?
    };
    let run = h
        .compact(&sid, cmd)
        .await
        .map_err(|e| match e {
            Error::Conflict | Error::Unresolved => Failure(StatusCode::CONFLICT, "session_busy"),
            e => e.into(),
        })?
        .ok_or(Failure(StatusCode::CONFLICT, "nothing_to_compact"))?;
    let mut response = json!({"ok":true,"sessionId":sid,"runId":run.run,"status":"compacting"});
    if run.count != 0 {
        response["eventCount"] = json!(run.count);
        response["budgetBefore"] = json!(run.budget.unwrap_or(0));
    }
    Ok((StatusCode::ACCEPTED, Json(response)).into_response())
}
impl Host {
    pub(super) fn current_question(&self, lane: &Lane) -> Result<Option<Value>> {
        if lane.pending_question().is_none() {
            return Ok(None);
        }
        // While sibling tools are still running, every update can wake the
        // stream. The durable early card already has its complete payload.
        if let Some(q) = &lane.early {
            return Ok(view::early_question(
                &self.runs.queue.scope(&lane.session),
                q,
            ));
        }
        Ok(view::pending_question(&self.session(&lane.session)?, lane))
    }
    pub(super) fn task_book(&self, slot: &Slot, scope: &Scope) -> Result<Arc<TaskBook>> {
        if let Some(p) = slot.current()? {
            return Ok(p.tasks.book().clone());
        }
        TaskBook::snapshot(scope, self.store.clone())
    }
    /// Output polling only needs the task document, even for a cold session.
    pub(super) fn session_tasks(&self, sid: &str) -> Reply<Arc<TaskBook>> {
        self.lookup_lane(sid)?;
        let slot = self.runs.slot(sid)?;
        Ok(self.task_book(&slot, &self.runs.queue.scope(sid))?)
    }
    fn session_work(&self, slot: &Slot, sid: &str, loaded: Option<&Session>) -> Result<Arc<Work>> {
        if let Some(p) = slot.current()? {
            return Ok(p.work.clone());
        }
        let cold;
        let session = match loaded {
            Some(session) => session,
            None => {
                cold = self.session(sid)?;
                &cold
            }
        };
        Work::with_store(
            session,
            self.local.exports.clone(),
            self.local.artifact_index.clone(),
            self.local.pause_artifact_writes,
        )
    }
}
pub(super) async fn tasks(
    State(h): App,
    Path(sid): Path<String>,
    Query(q): Query<Filter>,
) -> Reply {
    let book = h.session_tasks(&sid)?;
    if let Some(ids) = q.subagent_ids {
        let ids: Vec<_> = ids.split(',').map(|s| TaskId(s.to_owned())).collect();
        if ids.len() > 32
            || ids
                .iter()
                .any(|id| id.0.len() != 36 || Uuid::parse_str(&id.0).is_err())
        {
            return Err(Error::Input.into());
        }
        return Ok(Json(json!({"updates":book.subagent_updates(&ids)?})));
    }
    let tasks = book.list()?;
    let start = q.offset.min(tasks.len());
    let end = (start + q.limit.unwrap_or(64).min(64)).min(tasks.len());
    Ok(Json(
        json!({"tasks":tasks[start..end],"nextOffset":end,"hasMore":end<tasks.len()}),
    ))
}
pub(super) async fn cancel_task(
    State(h): App,
    Path((sid, id)): Path<(String, String)>,
) -> Reply<Response> {
    let task = h
        .session_tasks(&sid)?
        .cancel(&TaskId(id))
        .map_err(|_| Failure::missing())?;
    let status = if task.finished_at.is_none() {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(json!(task))).into_response())
}
pub(super) async fn child(State(h): App, Path((sid, id)): Path<(String, String)>) -> Reply {
    let job = h
        .session_tasks(&sid)?
        .child(&TaskId(id.clone()))
        .map_err(|_| Failure::missing())?;
    let agent = child_name(&job.tool).ok_or_else(Failure::missing)?;
    let scope = Scope {
        app: agent.into(),
        agent: agent.into(),
        user: h.runs.queue.scope(&sid).user,
        session: id,
    };
    let session = Session::open(scope, h.store.clone())?;
    let mut events = session
        .entries()
        .iter()
        .filter_map(view::event)
        .collect::<Vec<_>>();
    images::local_dimensions(&h.store, &mut events);
    let name = h.connection_name(&sid)?;
    let profiles = h.profiles();
    let local = profiles.entries.get(&name).map_or(&h.local, |c| &c.local);
    let child = match job.tool.as_str() {
        "coding_agent" => &local.coding,
        "browser_agent" => &local.browser,
        "computer_agent" => &local.computer,
        _ => return Err(Failure::missing()),
    };
    let connection = child
        .as_ref()
        .map_or(name.as_str(), |r| r.provider.as_str());
    let mut summary = h.summary(&session, &sid, connection)?;
    summary["eventCount"] = json!(events.len());
    let mut sub = json!({"parentSessionId":sid,"invocationId":job.invocation_id,"callId":job.call_id,"taskId":job.task_id,"tool":job.tool,
        "status":job.status,"stopReason":job.stop_reason,"subagentAppName":agent});
    if let Some(meta) = h
        .store
        .child_info(&h.runs.queue.scope(&sid), &session.scope().session)?
    {
        if let Some(task) = meta["task"].as_str() {
            summary["title"] = json!(task)
        }
        if let Some(model) = meta["model"].as_str().filter(|m| !m.is_empty()) {
            summary["model"] = json!(model)
        }
        if let Some(files) = meta["changed_files"].as_array() {
            sub["changedFiles"] = json!(files)
        }
        if let Some(task) = meta["task_id"].as_str() {
            sub["taskId"] = json!(task)
        }
    }
    Ok(Json(
        json!({"session":summary,"events":events,"usage":job.usage,"running":job.finished_at.is_none(),"subagent":sub}),
    ))
}
pub(super) async fn work(State(h): App, Path(sid): Path<String>) -> Reply {
    h.lookup_lane(&sid)?;
    let slot = h.runs.slot(&sid)?;
    let work = h.session_work(&slot, &sid, None)?;
    Ok(Json(
        json!({"sessionId":sid,"artifacts":work.plans()?,"todos":work.todos()?}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Restore {
    id: String,
    file: String,
    content: String,
}
pub(super) async fn restore(
    State(h): App,
    Path(sid): Path<String>,
    Json(input): Json<Restore>,
) -> Reply {
    if !h.local.managed || h.local.exports.is_none() {
        return Err(Error::Denied.into());
    }
    h.lookup_lane(&sid)?;
    let slot = h.runs.slot(&sid)?;
    let _gate = slot
        .control_gate()
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "session_busy"))?;
    let path = h
        .session_work(&slot, &sid, None)?
        .restore_copy(&input.id, &input.file, &input.content)
        .map_err(|_| Failure(StatusCode::CONFLICT, "artifact_unavailable"))?;
    Ok(Json(json!({"file_path":path})))
}
