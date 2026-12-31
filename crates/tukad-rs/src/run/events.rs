use super::RunCoordinator;
use crate::{Notice, tape, view};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::broadcast;
use tuka_runtime::Result;
use tuka_runtime::{
    Change, Hook, Outcome, RunContext, Signal,
    message::{Content, Output},
};
use tuka_store::queue::{Lane, Queue};
pub(super) fn publish_lane(
    queue: &Queue,
    events: &broadcast::Sender<Arc<Notice>>,
    boot: &str,
    lane: &Lane,
) {
    let mut value = json!({"sessionId":lane.session,"revision":lane.revision,"historyEpoch":lane.epoch,
       "queueDepth":lane.pending(),"bootId":boot});
    if let Ok(Some(fork)) = queue.inherited(&lane.session) {
        value["parentSessionId"] = json!(fork.parent_session_id)
    }
    if let Some(flight) = &lane.active {
        value["runId"] = json!(flight.run);
        value["kind"] = json!(flight.kind);
    }
    let _ = events.send(Arc::new(Notice {
        kind: "session_run_changed",
        value,
    }));
}
pub(super) struct Observer {
    pub tape: Arc<tape::Tape>,
    pub events: broadcast::Sender<Arc<Notice>>,
    pub boot: String,
    pub queue: Queue,
}
pub(crate) fn publish_question(
    queue: &Queue,
    events: &broadcast::Sender<Arc<Notice>>,
    tape: &tape::Tape,
    question: Value,
) {
    let (Some(sid), Some(id)) = (
        question["sessionId"].as_str(),
        question["requestId"].as_str(),
    ) else {
        return;
    };
    if !tape.first_question_notice(id) {
        return;
    }
    // Keep the flat fields for existing consumers. Both native clients and
    // the tray watcher deserialize the full pending card from payload.question.
    let mut value = question.clone();
    if let Ok(title) = queue.title(sid)
        && !title.trim().is_empty()
    {
        value["sessionTitle"] = json!(title);
    }
    if let Ok(Some(fork)) = queue.inherited(sid) {
        value["parentSessionId"] = json!(fork.parent_session_id);
    }
    value["question"] = question;
    let _ = events.send(Arc::new(Notice {
        kind: "user_question_requested",
        value,
    }));
}
// An early answer is durable before its tool batch closes. A parked answer
// is durable at Resolved, even if it came from IM or the HTTP caller left.
pub(crate) fn publish_answer(
    events: &broadcast::Sender<Arc<Notice>>,
    tape: &tape::Tape,
    sid: &str,
    request: &str,
    output: &Output,
) {
    if !tape.first_answer_notice(request) {
        return;
    }
    let status =
        if serde_json::from_str::<Value>(&output.body).is_ok_and(|v| v["status"] == "dismissed") {
            "dismissed"
        } else {
            "answered"
        };
    let _ = events.send(Arc::new(Notice {
        kind: "user_question_resolved",
        value: json!({"sessionId":sid,"requestId":request,"status":status}),
    }));
}
impl Hook for Observer {
    fn observe(&self, ctx: &RunContext<'_>, signal: &Signal<'_>) {
        if let Signal::QuestionReady(id, call) = signal {
            let q = tuka_store::queue::EarlyQuestion {
                run: ctx.run.clone(),
                request: id.0.clone(),
                call: (*call).clone(),
                created: tuka_store::queue::now_ms(),
                answer: None,
                closed: false,
            };
            if let Some(value) = view::early_question(ctx.scope, &q)
                && self.queue.open_question(&ctx.scope.session, q).is_ok()
            {
                publish_question(&self.queue, &self.events, &self.tape, value);
                if self.queue.shared_runs()
                    && let Ok(lane) = self.queue.lane(&ctx.scope.session)
                {
                    publish_lane(&self.queue, &self.events, &self.boot, &lane);
                }
                self.tape.changed();
            }
        }
        if let Signal::ToolFinished(output, Outcome::Continue | Outcome::Final) = signal {
            // Starting a background task does not complete its tool card.
            if (output.name == "shell" || tuka_agent::tasks::child_name(&output.name).is_some())
                && let Ok(result) = serde_json::from_str::<Value>(&output.body)
                && result["background"] == true
                && result["completed"] == false
            {
                return;
            }
            // Only expose completion metadata before the batch commits.
            let value = json!({"sessionId":ctx.scope.session,"invocationId":ctx.run,
                "callId":output.id,"name":output.name});
            self.tape.tool_completed(ctx.run, &value);
            let _ = self.events.send(Arc::new(Notice {
                kind: "tool_completed",
                value,
            }));
        }
        if let Signal::Committed(entry) = signal
            && let Change::Resolved {
                target,
                kind_of_reply: tuka_runtime::ReplyKind::Answer,
                message,
            } = &entry.change
            && let Some(Content::Result(output)) = message.blocks.first().map(|b| &b.content)
        {
            publish_answer(
                &self.events,
                &self.tape,
                &ctx.scope.session,
                &target.0,
                output,
            );
        }
        if self.queue.shared_runs()
            && let Signal::Committed(entry) = signal
            && matches!(entry.change, Change::User { .. } | Change::Resolved { .. })
            && let Ok(lane) = self.queue.lane(&ctx.scope.session)
        {
            publish_lane(&self.queue, &self.events, &self.boot, &lane)
        }
    }
}
// The task list coalesces updates and contains only background jobs.
// Foreground children and ordered coding events use the original signal.
fn publish_child(
    events: &broadcast::Sender<Arc<Notice>>,
    activity: tuka_agent::tasks::ChildActivity<'_>,
) {
    if events.receiver_count() == 0 {
        return;
    }
    let task = activity.task;
    let (progress, usage, compact) = match task.tool.as_str() {
        "coding_agent" => (
            "coding_agent_progress",
            "coding_agent_usage",
            "coding_agent_compaction",
        ),
        "browser_agent" => (
            "browser_agent_progress",
            "browser_agent_usage",
            "browser_agent_compaction",
        ),
        "computer_agent" => (
            "computer_agent_progress",
            "computer_agent_usage",
            "computer_agent_compaction",
        ),
        _ => return,
    };
    let send = |kind, mut value: Value| {
        value["sessionId"] = json!(task.session_id);
        value["invocationId"] = json!(task.invocation_id);
        value["callId"] = json!(task.call_id);
        value["subagentSessionId"] = json!(task.task_id);
        let _ = events.send(Arc::new(Notice { kind, value }));
    };
    match activity.signal {
        Signal::ToolStarted(_) => send(progress, json!({"step":task.step,"action":task.action})),
        Signal::ToolFinished(..) => {
            if let Some(shot) = activity.screenshot {
                send(progress, shot);
            }
        }
        Signal::Compacting { .. } | Signal::CompactionFailed(_) => {
            send(compact, json!({"compaction":activity.compaction}));
        }
        Signal::Committed(entry) => {
            if task.tool == "coding_agent"
                && let Some(event) = view::event(entry)
            {
                send("coding_agent_event", json!({"event":event}));
            }
            if matches!(entry.change, Change::Summary { .. }) {
                send(compact, json!({"compaction":activity.compaction}));
            }
            if matches!(entry.change, Change::Model { .. } | Change::Summary { .. }) {
                send(usage, json!({"usage":task.usage}));
            }
        }
        Signal::Preview(ticket, id, delta) => {
            if let Some(mut event) =
                view::preview(&ticket.run.0, activity.child_revision + 1, id, delta)
            {
                event["author"] = json!(tuka_agent::NAME);
                send("coding_agent_event", json!({"event":event}));
            }
        }
        _ => {}
    }
}

impl RunCoordinator {
    /// A watch receiver coalesces progress while the UI uses per-task
    /// revisions to reconcile a reconnect. It never owns the session.
    pub(super) fn task_events(&self, tasks: &Arc<tuka_agent::tasks::TaskBook>) -> Result<()> {
        let events = self.updates.clone();
        tasks.on_activity(move |activity| publish_child(&events, activity))?;
        let mut updates = tasks.subscribe();
        let mut seen = HashMap::new();
        let mut foreground = HashMap::new();
        for v in tasks.list()? {
            seen.insert(v.task_id, (v.revision, v.stdout_bytes, v.stderr_bytes));
        }
        let book = Arc::downgrade(tasks);
        let shutdown = self.shared.shutdown.clone();
        let out = self.updates.clone();
        self.shared.workers.spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    r = updates.changed() => if r.is_err() { break },
                }
                let Some(tasks) = book.upgrade() else { break };
                let Ok(inline) = tasks.inline_views() else {
                    break;
                };
                foreground.retain(|id, _| inline.iter().any(|task| &task.task_id == id));
                for task in inline {
                    let counts = (task.stdout_bytes, task.stderr_bytes);
                    if foreground.insert(task.task_id.clone(), counts) != Some(counts) {
                        let _ = out.send(Arc::new(Notice {
                            kind: "shell_task_output_available",
                            value: json!({
                                "sessionId": task.session_id,
                                "invocationId": task.invocation_id,
                                "callId": task.call_id,
                                "status": task.status,
                                "startedAt": task.started_at,
                                "stdoutBytes": task.stdout_bytes,
                                "stderrBytes": task.stderr_bytes
                            }),
                        }));
                    }
                }
                let Ok(views) = tasks.list() else { break };
                for mut task in views {
                    let key = (task.revision, task.stdout_bytes, task.stderr_bytes);
                    let previous = seen.insert(task.task_id.clone(), key);
                    if previous == Some(key) {
                        continue;
                    }
                    let revised = previous.is_none_or(|(rev, _, _)| rev != key.0);
                    let changed = previous
                        .is_none_or(|(_, stdout, stderr)| stdout != key.1 || stderr != key.2);
                    // Owners may query the command explicitly. Global
                    // invalidations must not include it or the working path.
                    task.command.clear();
                    task.working_directory.clear();
                    if changed && task.tool == "shell" && (key.1 > 0 || key.2 > 0) {
                        let _ = out.send(Arc::new(Notice {
                            kind: "async_task_output_available",
                            value: json!({"sessionId":task.session_id,"task":task}),
                        }));
                    }
                    if !revised {
                        continue;
                    }
                    let _ = out.send(Arc::new(Notice {
                        kind: "async_task_updated",
                        value: json!({"sessionId":task.session_id,"task":task}),
                    }));
                    if tuka_agent::tasks::child_name(&task.tool).is_some()
                        && let Ok(mut result) =
                            tasks.subagent_updates(std::slice::from_ref(&task.task_id))
                        && let Some(value) = result.pop()
                    {
                        let _ = out.send(Arc::new(Notice {
                            kind: "subagent_task_updated",
                            value,
                        }));
                    }
                }
            }
        });
        Ok(())
    }
}

impl RunCoordinator {
    pub(crate) fn changed(&self, lane: &Lane) {
        if self.queue.shared_runs() {
            publish_lane(&self.queue, &self.updates, &self.shared.boot, lane);
        }
        if let Ok(slot) = self.slot(&lane.session) {
            if let Ok(active) = slot.summary.lock()
                && let Some((revision, token)) = &*active
                && (*revision != lane.revision || !lane.idle_ready())
            {
                token.cancel()
            }
            slot.tape.changed()
        }
    }
    pub(crate) fn publish(&self, kind: &'static str, mut value: Value) {
        if kind == "run_finished"
            && value["source"] != "manual_compaction"
            && value["status"] != "cancelled"
            && let Some(sid) = value["sessionId"].as_str()
            && let Ok(title) = self.queue.title(sid)
            && !title.trim().is_empty()
        {
            value["sessionTitle"] = json!(title);
        }
        if matches!(kind, "session_updated" | "run_started" | "run_finished")
            && let Some(sid) = value["sessionId"].as_str()
            && let Ok(Some(side)) = self.queue.inherited(sid)
        {
            value["parentSessionId"] = json!(side.parent_session_id)
        }
        let _ = self.updates.send(Arc::new(Notice { kind, value }));
    }
}
