//! Synchronous shell observation is in memory only; it never creates a
//! background task or a second execution of the command.
use super::*;

pub(super) struct Registration<'a>(&'a TaskBook, TaskId);
impl Drop for Registration<'_> {
    fn drop(&mut self) {
        if let Ok(mut b) = self.0.book.lock() {
            b.inline.remove(&self.1);
        }
        self.0.changed.send_modify(|n| *n = n.wrapping_add(1));
    }
}

impl Tasks {
    pub(super) fn observe_inline(
        &self,
        ctx: &ToolContext<'_>,
        job: &AuthorizedCommand,
    ) -> Result<(Registration<'_>, CommandLogs)> {
        if ctx.call.name != "shell"
            || ctx.run.scope != &self.shared.scope
            || !self.options.permissions.command
        {
            return Err(Error::Denied);
        }
        let logs = CommandLogs::default().with_updates(self.shared.changed.clone());
        let id = TaskId(uuid::Uuid::new_v4().to_string());
        let (command, working_directory, timeout) = job.description();
        let view = View {
            task_id: id.clone(),
            session_id: self.shared.scope.session.clone(),
            invocation_id: ctx.run.run.clone(),
            call_id: ctx.call.id.clone(),
            tool: "shell".into(),
            command,
            working_directory,
            timeout_seconds: Some(timeout),
            exit_code: None,
            status: "running".into(),
            revision: 1,
            started_at: state::now(),
            finished_at: None,
            step: 0,
            action: String::new(),
            summary: String::new(),
            stop_reason: String::new(),
            usage: Value::Null,
            output_expired: false,
            stdout_bytes: 0,
            stderr_bytes: 0,
        };
        {
            let mut b = self.shared.book.lock().map_err(|_| Error::Storage)?;
            if b.closed
                || b.unavailable
                || b.inline.values().any(|(v, _)| {
                    v.invocation_id == view.invocation_id && v.call_id == view.call_id
                })
            {
                return Err(Error::Conflict);
            }
            b.inline.insert(id.clone(), (view, logs.clone()));
        }
        self.shared.changed.send_modify(|n| *n = n.wrapping_add(1));
        Ok((Registration(&self.shared, id), logs))
    }
}
impl super::TaskBook {
    pub fn inline_views(&self) -> Result<Vec<View>> {
        self.read(|b| {
            Ok(b.inline
                .values()
                .map(|(view, logs)| {
                    let mut view = view.clone();
                    [view.stdout_bytes, view.stderr_bytes] = logs.counts();
                    view
                })
                .collect())
        })
    }
    pub fn inline_output(&self, run: &str, call: &str, stream: &str) -> Result<(TaskOutput, bool)> {
        let stderr = match stream {
            "" | "stdout" => false,
            "stderr" => true,
            _ => return Err(Error::Input),
        };
        let same = |v: &View| v.tool == "shell" && v.invocation_id.0 == run && v.call_id.0 == call;
        let (inline, promoted) = self.read(|b| {
            if let Some((view, logs)) = b.inline.values().find(|(v, _)| same(v)) {
                let mut view = view.clone();
                let (bytes, total) = logs.inline_page(stderr);
                [view.stdout_bytes, view.stderr_bytes] = logs.counts();
                return Ok((
                    Some(TaskOutput {
                        logs: None,
                        view,
                        bytes,
                        total,
                        result: None,
                    }),
                    None,
                ));
            }
            let mut matching = b
                .state
                .jobs
                .iter()
                .filter(|(_, j)| j.background && same(&j.view));
            let id = matching
                .next()
                .map(|(id, _)| id.clone())
                .ok_or(Error::Denied)?;
            if matching.next().is_some() {
                return Err(Error::Conflict);
            }
            Ok((None, Some(id)))
        })?;
        if let Some(out) = inline {
            return Ok((out, false));
        }
        Ok((self.output(&promoted.ok_or(Error::Denied)?, stream)?, true))
    }
}
