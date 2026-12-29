//! Frozen full scan from before the delivery optimization. Test-only oracle
//! for journal identities, acknowledgement and notification ordering.
use super::*;
#[derive(Default)]
struct Delivery {
    receipt: Option<usize>,
    delivered: Option<usize>,
    checkpoint: String,
    reminded: String,
}
impl Tasks {
    pub(in crate::tasks) fn reference_delivery(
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
        self.shared.read(|book| {
            let mut state = book
                .state
                .jobs
                .iter()
                .filter(|(_, v)| v.background)
                .map(|(id, _)| (id.0.as_str(), Delivery::default()))
                .collect::<HashMap<_, _>>();
            if state.is_empty() {
                return Ok(None);
            }
            if book.state.jobs.values().any(|j| j.saved.is_some()) {
                let positions = session
                    .entries()
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.id.0.as_str(), i))
                    .collect::<HashMap<_, _>>();
                for j in book.state.jobs.values().filter(|j| j.background) {
                    let Some(old) = &j.saved else { continue };
                    if let Some(d) = state.get_mut(j.view.task_id.0.as_str()) {
                        d.receipt = positions.get(old.receipt.as_str()).copied();
                        d.delivered = positions.get(old.ack.as_str()).copied();
                        d.checkpoint.clone_from(&old.checkpoint);
                        d.reminded.clone_from(&old.reminded);
                    }
                }
            }
            let creators = book
                .state
                .jobs
                .values()
                .filter(|j| j.background)
                .map(|j| ((&j.creator.run, &j.creator.anchor, &j.creator.call), j))
                .collect::<HashMap<_, _>>();
            let mut users = HashMap::new();
            let mut anchor = None;
            let inherited = session
                .entries()
                .iter()
                .position(|e| e.inherited_from.is_some())
                .map_or(0, |i| i + 1);

            for (i, e) in session.entries().iter().enumerate().skip(inherited) {
                match &e.change {
                    _ if e.is_input() => {
                        users.insert(&e.run, &e.id.0);
                    }
                    Change::Model { context, .. } => {
                        anchor = Some(&e.id);
                        for meta in context.iter().filter_map(DeliveryRef::read) {
                            for id in meta.tasks() {
                                if let Some(d) = state.get_mut(id) {
                                    d.checkpoint = meta.checkpoint().to_owned();
                                }
                            }
                            for id in meta.terminal() {
                                if let Some(d) = state.get_mut(id) {
                                    d.delivered = Some(i);
                                }
                            }
                            for id in meta.reminded() {
                                if let Some(d) = state.get_mut(id) {
                                    d.reminded = meta.reminded_input().to_owned();
                                }
                            }
                        }
                    }
                    Change::Results { message, .. } => {
                        for b in &message.blocks {
                            let Content::Result(out) = &b.content else {
                                continue;
                            };
                            if out.aborted {
                                continue;
                            }
                            let Some(parent) = anchor else { continue };
                            let creator = creators.get(&(&e.run, parent, &out.id));
                            if out.name != "await_task"
                                && !creator.is_some_and(|j| j.view.tool == out.name)
                            {
                                continue;
                            }

                            let body: Value =
                                serde_json::from_str(&out.body).map_err(|_| Error::Storage)?;
                            if out.name == "await_task" {
                                for id in AwaitReceipt::read(&body).results() {
                                    if let Some(d) = state.get_mut(id) {
                                        d.delivered = Some(i);
                                    }
                                }
                            } else if body["background"] == true
                                && let Some(id) = body["task_id"].as_str()
                                && let Some(d) = state.get_mut(id)
                                && creator.is_some_and(|j| j.view.task_id.0 == id)
                            {
                                d.receipt = Some(i)
                            }
                        }
                    }
                    _ => (),
                }
            }
            let Some(input) = users.get(ctx.run) else {
                return Ok(None);
            };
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
            let (mut rows, mut tasks, mut terminal, mut reminded, mut indexes) =
                (vec![], vec![], vec![], vec![], vec![]);
            let mut budget = (limit * 1000).min(8000).saturating_sub(2);
            for job in jobs {
                if rows.len() >= limit {
                    break;
                }
                let id = job.view.task_id.0.as_str();
                let Some(d) = state.get(id) else { continue };
                let Some(receipt) = d.receipt else { continue };
                let Some(origin) = users.get(&job.creator.run) else {
                    continue;
                };
                let restore = !mark.is_empty() && d.checkpoint != mark;
                let snapshot = restore && receipt < session.through();
                let remind = job.active() && origin != input && &d.reminded != *input;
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
                    terminal.push(id)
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
            let notices = terminal
                .iter()
                .filter_map(|id| {
                    book.state
                        .jobs
                        .get(&TaskId((*id).to_owned()))
                        .map(Job::notice)
                })
                .collect::<Vec<_>>();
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
