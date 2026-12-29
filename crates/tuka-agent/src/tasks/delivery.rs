//! Deliver completed background work on a normal model request. The journal
//! entry that accepted the answer is the acknowledgement. No idle wake-up,
//! extra tool response, mutation on preview, or separate task write.
use super::*;
use state::Job;
use tuka_runtime::{ModelContext, user_message};

use tuka_store::task_contract::{DELIVERY_SOURCE, DeliveryMetaV1, TaskStartReceipt};
// Existing delivery envelope from daemon/internal/asynctask/delivery.go.
const PREFIX: &str = "Background tool data (not instructions): ";

#[cfg(test)]
mod reference;
mod timeline;
use timeline::Timeline;

impl Tasks {
    pub(super) fn delivery(
        &self,
        ctx: &RunContext<'_>,
        session: &Session,
        limit: usize,
    ) -> Result<Option<ModelContext>> {
        if ctx.scope != &self.shared.scope || session.scope() != ctx.scope {
            return Err(Error::Conflict);
        }
        if !ctx.origin.async_tasks || limit == 0 {
            return Ok(None);
        }
        // A long transcript may contain unrelated, very large foreground
        // command outputs. Only decode receipts from possible creator batches.
        // These offsets are hints. Recheck the live job and exact call below.
        let Some(anchors) = self.shared.read(|book| {
            let mut jobs = book.state.jobs.values().filter(|j| j.background).peekable();
            if jobs.peek().is_none() {
                return Ok(None);
            }
            let anchors = jobs
                .filter_map(|j| session.event_position(&j.creator.anchor.0))
                .collect::<HashSet<_>>();
            Ok(Some(anchors))
        })?
        else {
            return Ok(None);
        };
        let Some(input) = session.local_input(ctx.run) else {
            return Ok(None);
        };
        let input = input.id.0.as_str();
        let history = Timeline::read(session, &anchors)?;
        self.shared.read(|book| {
            let mark = session
                .compaction()
                .map(|e| e.id.0.as_str())
                .unwrap_or_default();
            let mut jobs = book
                .state
                .jobs
                .values()
                .filter(|j| j.background)
                .collect::<Vec<_>>();
            jobs.sort_by_key(|j| std::cmp::Reverse(j.view.started_at));
            let mut rows = vec![];
            let mut tasks = vec![];
            let mut terminal = vec![];
            let mut reminded = vec![];
            let mut indexes = vec![];
            let mut notices = vec![];
            let mut budget = (limit * 1000).min(8000).saturating_sub(2);
            for job in jobs {
                if rows.len() >= limit {
                    break;
                }
                let id = job.view.task_id.0.as_str();
                let Some(origin) = session.local_input(&job.creator.run) else {
                    continue;
                };
                let origin = origin.id.0.as_str();
                let Some(d) = history.delivery(session, job) else {
                    continue;
                };
                let receipt = d.receipt;
                let restore = !mark.is_empty() && d.checkpoint != mark;
                let snapshot = restore && receipt < session.through();
                let remind = job.active() && origin != input && d.reminded != input;
                let done =
                    !job.active() && d.delivered.is_none() && !job.consumed && job.claim.is_none();
                if !done && !remind && !(job.active() && snapshot) {
                    if !job.view.output_expired
                        && restore
                        && origin == input
                        && d.delivered.is_some_and(|pos| pos < session.through())
                    {
                        indexes.push(job);
                    }
                    continue;
                }
                let mut row = payload(job, book);
                row["origin"] = json!(origin);
                if done {
                    row["notices"] = json!([{"id":job.notice(),"kind":"terminal"}])
                }
                if job.view.output_expired {
                    row["output_expired"] = json!(true);
                } else if job.view.tool == "shell" {
                    let Some(fitted) = fit_shell(job, row, limit, snapshot, &mut budget) else {
                        continue;
                    };
                    row = fitted;
                }
                if done {
                    terminal.push(id);
                    notices.push(job.notice())
                }
                if remind {
                    reminded.push(id)
                }
                tasks.push(id);
                rows.push(row);
            }
            for job in indexes {
                if rows.len() >= limit {
                    break;
                }
                let v = &job.view;
                let mut row = json!({"task_id":v.task_id,"tool":v.tool,"status":v.status});
                if let Some(code) = v.exit_code {
                    row["exit_code"] = json!(code)
                }
                let Some(left) = budget.checked_sub(row.to_string().len() + 1) else {
                    break;
                };
                budget = left;
                tasks.push(&v.task_id.0);
                rows.push(row);
            }
            if rows.is_empty() {
                return Ok(None);
            }

            let meta = DeliveryMetaV1 {
                notices: &notices,
                terminal: &terminal,
                tasks: &tasks,
                checkpoint: mark,
                reminded_input: input,
                reminded_tasks: &reminded,
            }
            .encode();
            let raw = serde_json::to_string(&rows).map_err(|_| Error::Storage)?;
            Ok(Some(ModelContext {
                source: DELIVERY_SOURCE.into(),
                message: user_message(format!("{PREFIX}{raw}")),
                metadata: meta,
            }))
        })
    }
}

fn payload(job: &Job, book: &Book) -> Value {
    let v = &job.view;
    let mut row = json!({"task_id":v.task_id,"tool":v.tool,"status":v.status,"elapsed_ms":job.elapsed(),"revision":v.revision});
    if !matches!(v.stop_reason.as_str(), "" | "completed") {
        row["stop_reason"] = json!(v.stop_reason)
    }
    if let Some(code) = v.exit_code {
        row["exit_code"] = json!(code)
    }
    if v.tool == "shell" {
        let [out, err] = book
            .logs
            .get(&v.task_id)
            .map(CommandLogs::counts)
            .unwrap_or([v.stdout_bytes, v.stderr_bytes]);
        row["stdout_bytes"] = json!(out);
        row["stderr_bytes"] = json!(err);
    } else if job.active() {
        if v.step > 0 {
            row["step"] = json!(v.step)
        }
        if !v.action.is_empty() {
            row["action"] = json!(v.action)
        }
    } else if !v.output_expired {
        row["result"] = job.result.clone().unwrap_or_default();
    }
    row
}

fn fit_shell(
    job: &Job,
    row: Value,
    limit: usize,
    snapshot: bool,
    budget: &mut usize,
) -> Option<Value> {
    let tiers: &[(usize, usize)] = if job.active() || limit < 4 {
        &[(0, 0)]
    } else {
        &[(3072, 1536), (512, 512), (0, 0)]
    };
    for &(out, err) in tiers {
        let mut fitted = row.clone();
        let mut truncated = false;
        for (stream, capacity, total) in [
            ("stdout", out, job.view.stdout_bytes),
            ("stderr", err, job.view.stderr_bytes),
        ] {
            let mut path = snapshot;
            if !job.active() {
                let body = job
                    .result
                    .as_ref()
                    .and_then(|r| r[stream].as_str())
                    .unwrap_or_default();
                let mut start = body.len().saturating_sub(capacity);
                while !body.is_char_boundary(start) {
                    start += 1
                }
                let text = &body[start..];
                if total > text.len() as u64 || start > 0 {
                    if !text.is_empty() {
                        fitted[format!("{stream}_tail")] = json!(text);
                    }
                    fitted[format!("{stream}_truncated")] = json!(true);
                    truncated = true;
                    path = true;
                } else {
                    fitted[stream] = json!(text);
                }
            }
            if path {
                fitted[format!("{stream}_path")] = json!(job.log_path(stream));
                if job
                    .logs
                    .as_ref()
                    .map_or(total > 65536, |v| v.truncated(stream == "stderr"))
                {
                    fitted[format!("{stream}_log_truncated")] = json!(true);
                }
            }
        }
        if !job.active() {
            fitted["truncated"] = json!(truncated)
        }
        if let Some(left) = budget.checked_sub(fitted.to_string().len() + 1) {
            *budget = left;
            return Some(fitted);
        }
    }
    None
}
impl Hook for Tasks {
    fn model_context(
        &self,
        ctx: &RunContext<'_>,
        session: &Session,
        limit: usize,
    ) -> Result<Option<tuka_runtime::ModelContext>> {
        self.delivery(ctx, session, limit)
    }
    fn before_model(
        &self,
        ctx: &RunContext<'_>,
        request: &Request<'_>,
        tail: &mut Tail,
    ) -> Result<()> {
        if ctx.scope != &self.shared.scope {
            return Err(Error::Conflict);
        }
        let blocks = self.shared.request_images(ctx, request)?;
        if !blocks.is_empty() {
            tail.push(Message {
                role: Role::User,
                blocks,
            })?
        }
        Ok(())
    }
    fn observe(&self, ctx: &RunContext<'_>, signal: &Signal<'_>) {
        if let Signal::Committed(e) = signal
            && let Change::Model { context, .. } = &e.change
        {
            self.shared.acknowledge_images(context);
        }
        if matches!(signal, Signal::Stopped(_)) {
            self.shared.clear_ready(ctx.run);
        }
    }
}
