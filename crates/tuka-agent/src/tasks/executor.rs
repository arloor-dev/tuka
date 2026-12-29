//! Only a persisted reservation can launch a worker. The worker owns
//! its original authorization snapshot until its final receipt is stored.
use super::*;
pub(super) enum Work {
    Control(device::Job),
    Coding(Task),
    Shell(AuthorizedCommand, CommandLogs),
}
pub(super) enum Completed {
    Control(device::Response),
    Coding(Box<CodingReport>),
    Shell(Value),
}

impl Tasks {
    async fn worker(
        &self,
        id: &TaskId,
        task: Work,
        token: CancellationToken,
    ) -> Result<(Completed, Usage)> {
        if token.is_cancelled() {
            return Err(Error::Cancelled);
        }
        self.shared.edit(|b| b.state.begin(id))?;
        if let Work::Shell(job, logs) = task {
            let result = job.run(&token, logs).await;
            if result.outcome == Outcome::Interrupted && !token.is_cancelled() {
                return Err(Error::Unresolved);
            }
            if token.is_cancelled() {
                return Err(Error::Cancelled);
            }
            return Ok((Completed::Shell(result.body), Usage::default()));
        }
        self.run_child(id, task, token).await
    }
    pub(super) async fn launch(
        &self,
        ctx: &ToolContext<'_>,
        task: Work,
        background: bool,
    ) -> Result<Value> {
        if ctx.run.scope != &self.shared.scope
            || ctx.run.origin.plan
            || ctx.run.cancel.is_cancelled()
        {
            return Err(Error::Denied);
        }
        let caller = Caller::new(ctx);
        let id = TaskId(Uuid::new_v4().to_string());
        let token = ctx.run.cancel.child_token();
        let receipt = self
            .shared
            .edit(|b| {
                if b.closed() {
                    return Err(Error::Cancelled);
                }
                let mut receipt = b.state.reserve(
                    id.clone(),
                    caller.clone(),
                    background,
                    self.coding.max_calls,
                    &task,
                )?;
                b.state.jobs.get_mut(&id).ok_or(Error::Conflict)?.remote =
                    ctx.run.origin.remote_lease.is_some();
                if let Work::Shell(_, logs) = &task {
                    if let Some(root) = &self.options.logs
                        && let Ok((capture, pipes)) = root.start(&self.shared.scope.session, &id.0)
                    {
                        logs.attach(pipes);
                        let job = b.state.jobs.get_mut(&id).ok_or(Error::Conflict)?;
                        job.logs = Some(capture.info());
                        job.live_logs = Some(capture);
                        receipt = job.receipt();
                    }
                    b.logs.insert(id.clone(), logs.clone());
                }
                b.track(id.clone(), token.clone());
                Ok(receipt)
            })
            .inspect_err(|_| self.shared.release_handles(&id))?;
        let tasks = self.clone();
        let child = id.clone();
        let worker = tokio::spawn(async move {
            let result = AssertUnwindSafe(tasks.worker(&child, task, token))
                .catch_unwind()
                .await
                .unwrap_or(Err(Error::Unresolved));
            let (mut report, usage) = match result {
                Ok((r, u)) => (Ok(r), u),
                Err(e) => (Err(e), Usage::default()),
            };
            let saved = tasks.shared.edit(|b| {
                if let Some(logs) = b.logs.get(&child) {
                    let job = b.state.jobs.get_mut(&child).ok_or(Error::Conflict)?;
                    [job.view.stdout_bytes, job.view.stderr_bytes] = logs.counts();
                    if let Some(cap) = job.live_logs.take() {
                        job.logs = Some(cap.info());
                    }
                    for (i, value) in job.binary.iter_mut().enumerate() {
                        let (raw, _) = logs.raw(i == 1);
                        if std::str::from_utf8(&raw).is_err() {
                            *value = Some(STANDARD.encode(raw));
                        }
                    }
                    if report.is_err() {
                        job.result = Some(json!({
                            "stdout": logs.snapshot(false).0,
                            "stderr": logs.snapshot(true).0,
                            "partial": true
                        }));
                    }
                }
                if let Ok(Completed::Control(done)) = &mut report
                    && !done.images.is_empty()
                {
                    b.keep_images(child.clone(), std::mem::take(&mut done.images));
                }
                b.state.finish(&child, report, usage)
            });
            tasks.shared.release_handles(&child);
            saved
        });
        if background {
            return Ok(receipt);
        }
        worker
            .await
            .map_err(|_| Error::Unresolved)?
            .map_err(|_| Error::Unresolved)?;
        self.shared.edit(|b| {
            let job = b.state.jobs.get_mut(&id).ok_or(Error::Unresolved)?;
            Ok(job.payload(&caller)["result"].take())
        })
    }
}
