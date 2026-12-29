use super::*;
use tuka_agent::tasks::child_name;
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
    include_inherited: u8,
}
pub(super) async fn detail(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Path(sid): Path<String>,
    Query(q): Query<Filter>,
) -> Reply {
    let lane = h.lookup_lane(&sid)?;
    let session = h.session(&sid)?;
    let model = h.connection_name(&sid)?;
    let mut summary = h.summary(&session, &sid, &model)?;
    summary["title"] = json!(h.queue.title(&sid)?);
    let source = h.queue.source(&sid)?;
    if !source.is_empty() {
        summary["source"] = json!(source)
    }
    let mut events = Vec::new();
    let mut anchor = "";
    let mut profile = None;
    let fork = h.queue.inherited(&sid)?;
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
        if let Some(mut event) = view::event(entry) {
            if matches!(
                entry.change,
                tuka_runtime::Change::Results { .. } | tuka_runtime::Change::Saved(_)
            ) && event["parts"].as_array().is_some_and(|parts| {
                parts.iter().any(|p| {
                    p["type"] == "tool_result"
                        && (p["name"].as_str().and_then(child_name).is_some()
                            || h.local.exports.is_some() && p["name"] == "write_artifact")
                })
            }) {
                if profile.is_none() {
                    profile = Some(h.profile(&sid)?);
                }
                if let Some(main) = &profile {
                    view::project_tools(
                        &mut event,
                        anchor,
                        &main.work,
                        &main.tasks,
                        matches!(entry.change, tuka_runtime::Change::Saved(_)),
                    );
                }
            }
            if !caller.local {
                view::hide_work_paths(&mut event)
            }
            events.push(event);
        }
    }
    let total = events.len();
    summary["eventCount"] = json!(total);
    if q.tail.is_some() && q.before.is_some() || q.limit == Some(0) || q.tail == Some(0) {
        return Err(Error::Input.into());
    }
    let end = q.before.unwrap_or(total).min(total);
    let start = if let Some(n) = q.tail {
        total.saturating_sub(n.min(1000))
    } else if q.before.is_some() {
        end.saturating_sub(q.limit.unwrap_or(100).min(1000))
    } else {
        0
    };
    events.truncate(end);
    events.drain(..start);
    images::local_dimensions(&h.store, &mut events);
    // This is a history hint, independent of the queue. Admission checks
    // the live lane atomically when the caller actually requests compaction.
    let can_compact = session.can_compact()?;
    let mut body = json!({"session":summary,"events":events,"running":lane.running(),"canCompact":can_compact});
    if let Some(dims) = images::dimensions(&h.store, &events) {
        body["imageDimensions"] = dims
    }
    let choice = h.queue.session_model(&sid)?;
    if !choice.model.is_empty() {
        let profiles = h.profiles();
        body["chatModel"] = if profiles.entries.contains_key(&model) {
            profiles
                .choose(&model, &choice.model, &choice.thinking)?
                .info(&profiles)["chatModel"]
                .take()
        } else {
            json!({"id":choice.model,"thinkingLevel":choice.thinking,"catalogProvider":model})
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
        body["questionContinuation"] = json!({"status":"accepted","requestId":q.request});
    } else if let Some(question) = view::pending_question(&session, &lane) {
        body["questionContinuation"] =
            json!({"status":"collecting","requestId":question["requestId"],"question":question});
        body["pendingQuestion"] = question;
    }
    if !lane.running()
        && let Some(error) = h.state(&lane, &caller)?.get("lastRunError")
    {
        body["lastRunError"] = error.clone()
    }
    if let Some(active) = &lane.active {
        let slot = h.slot(&sid)?;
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
    for scope in h.queue.sessions()? {
        let lane = h.queue.lane(&scope.session)?;
        if (lane.question().is_some() || lane.early.is_some())
            && let Some(question) = view::pending_question(&h.session(&scope.session)?, &lane)
        {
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
    let status = if input.status.is_empty() {
        "answered".into()
    } else {
        input.status.clone()
    };
    if h.answer(&sid, &id, input).await? {
        h.publish(
            "user_question_resolved",
            json!({"sessionId":sid,"requestId":id,"status":status}),
        );
    }
    Ok(Json(json!({"ok":true})))
}
pub(super) async fn compact(
    State(h): App,
    Path(sid): Path<String>,
    body: axum::body::Bytes,
) -> Reply<Response> {
    let lane = h.lookup_lane(&sid)?;
    let cmd = if body.is_empty() || !h.queue.shared_runs() {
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
pub(super) struct SessionView {
    pub work: Arc<tuka_agent::work::Work>,
    pub tasks: Arc<tuka_agent::tasks::TaskBook>,
}
impl Host {
    pub(super) fn task_book(
        &self,
        slot: &Slot,
        session: &Session,
    ) -> Result<Arc<tuka_agent::tasks::TaskBook>> {
        if let Some(p) = slot.current()? {
            return Ok(p.tasks.book().clone());
        }
        tuka_agent::tasks::TaskBook::snapshot(session.scope(), self.store.clone())
    }
    pub(super) fn profile(&self, sid: &str) -> Reply<SessionView> {
        self.lookup_lane(sid)?;
        let slot = self.slot(sid)?;
        if let Some(p) = slot.current()? {
            return Ok(SessionView {
                work: p.work.clone(),
                tasks: p.tasks.book().clone(),
            });
        }
        let session = self.session(sid)?;
        let work = tuka_agent::work::Work::with_store(
            &session,
            self.local.exports.clone(),
            self.local.artifact_index.clone(),
            self.local.pause_artifact_writes,
        )?;
        Ok(SessionView {
            work,
            tasks: self.task_book(&slot, &session)?,
        })
    }
}
pub(super) async fn tasks(
    State(h): App,
    Path(sid): Path<String>,
    Query(q): Query<Filter>,
) -> Reply {
    let main = h.profile(&sid)?;
    if let Some(ids) = q.subagent_ids {
        let ids: Vec<_> = ids.split(',').map(|s| TaskId(s.to_owned())).collect();
        if ids.len() > 32
            || ids
                .iter()
                .any(|id| id.0.len() != 36 || Uuid::parse_str(&id.0).is_err())
        {
            return Err(Error::Input.into());
        }
        return Ok(Json(json!({"updates":main.tasks.subagent_updates(&ids)?})));
    }
    let tasks = main.tasks.list()?;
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
        .profile(&sid)?
        .tasks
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
        .profile(&sid)?
        .tasks
        .child(&TaskId(id.clone()))
        .map_err(|_| Failure::missing())?;
    let agent = child_name(&job.tool).ok_or_else(Failure::missing)?;
    let scope = Scope {
        app: agent.into(),
        agent: agent.into(),
        user: h.queue.scope(&sid).user,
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
        .child_info(&h.queue.scope(&sid), &session.scope().session)?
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
    let profile = h.profile(&sid)?;
    Ok(Json(
        json!({"sessionId":sid,"artifacts":profile.work.plans()?,"todos":profile.work.todos()?}),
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
    let slot = h.slot(&sid)?;
    let _gate = slot
        .gate
        .try_lock()
        .map_err(|_| Failure(StatusCode::CONFLICT, "session_busy"))?;
    let profile = h.profile(&sid)?;
    let path = profile
        .work
        .restore_copy(&input.id, &input.file, &input.content)
        .map_err(|_| Failure(StatusCode::CONFLICT, "artifact_unavailable"))?;
    Ok(Json(json!({"file_path":path})))
}
