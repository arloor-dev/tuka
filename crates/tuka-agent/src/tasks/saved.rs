//! Reconstitute finished work without resubmitting its invocation. The SQL
//! store has already bound each row to an owner, lineage and exact call.
use super::*;
use state::{Job, Saved, now};
use tuka_store::desktop::TaskHistory;

impl State {
    pub(super) fn adopt(&mut self, history: TaskHistory) -> Result<bool> {
        let mut changed = false;
        for id in &history.removed {
            self.jobs.remove(&TaskId(id.clone()));
            changed = true;
        }
        for row in history.tasks() {
            let mut view = View::deserialize(row.view).map_err(|_| Error::Storage)?;
            if view.session_id != self.owner.session {
                return Err(Error::Conflict);
            }
            if view.finished_at.is_none() || view.finished_at == Some(0) {
                view.status = "interrupted".into();
                view.stop_reason = "daemon_restarted".into();
                view.output_expired = true;
                view.finished_at = Some(now());
                view.revision += 1;
            }
            let creator = Caller {
                run: view.invocation_id.clone(),
                anchor: MessageId(row.anchor.into()),
                call: view.call_id.clone(),
            };
            let saved = Saved {
                receipt: row.receipt.into(),
                notice: row.notice.into(),
                ack: row.ack.into(),
                checkpoint: row.checkpoint.into(),
                reminded: row.reminded.into(),
            };
            let background = row.background;
            let mut job = Job {
                view,
                creator,
                background,
                remote: row.remote,
                claim: None,
                consumed: !background || !saved.ack.is_empty(),
                saved: Some(saved),
                logs: row.logs()?,
                live_logs: None,
                result: None,
                client_report: None,
                live_usage: Usage::default(),
                child_revision: 0,
                pending_shots: HashMap::new(),
                binary: Default::default(),
            };
            if !job.view.output_expired {
                if job.view.tool == "shell" {
                    let mut result = json!({"exit_code":job.view.exit_code,"timed_out":job.view.stop_reason=="timeout"});
                    for (i, key) in ["stdout", "stderr"].into_iter().enumerate() {
                        let (raw, total) = row.shell_output(i == 1)?;
                        if i == 0 {
                            job.view.stdout_bytes = job.view.stdout_bytes.max(total)
                        } else {
                            job.view.stderr_bytes = job.view.stderr_bytes.max(total)
                        }
                        if std::str::from_utf8(&raw).is_err() {
                            job.binary[i] = Some(STANDARD.encode(&raw))
                        }
                        result[key] = json!(String::from_utf8_lossy(&raw));
                    }
                    job.result = Some(result);
                } else {
                    job.result = row.export();
                    job.client_report = row.client_report(&job.view.summary);
                }
            }
            self.children.remove(&job.view.task_id);
            self.jobs.insert(job.view.task_id.clone(), job);
            changed = true;
        }
        for (id, raw) in history.child_views(&self.owner.session) {
            let id = TaskId(id.into());
            if self.jobs.contains_key(&id) || self.children.contains_key(&id) {
                continue;
            }
            let view: View = serde_json::from_value(raw).map_err(|_| Error::Storage)?;
            self.children.insert(id, view);
            changed = true;
        }
        Ok(changed)
    }
}
