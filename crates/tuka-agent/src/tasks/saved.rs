//! Reconstitute finished work without resubmitting its invocation. The SQL
//! store has already bound each row to an owner, lineage and exact call.
use super::*;
use state::{Job, Saved, now};
use tuka_store::desktop::TaskHistory;

fn text(v: &Value, name: &str) -> String {
    v[name].as_str().unwrap_or_default().to_owned()
}

impl State {
    pub(super) fn adopt(&mut self, history: TaskHistory) -> Result<bool> {
        let mut changed = false;
        for id in history.removed {
            self.jobs.remove(&TaskId(id));
            changed = true;
        }
        for v in history.jobs {
            let mut view: View = serde_json::from_value(v.clone()).map_err(|_| Error::Storage)?;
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
                anchor: MessageId(text(&v, "Anchor")),
                call: view.call_id.clone(),
            };
            let notice = v["Notices"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|n| n["kind"] == "terminal");
            let ack = notice
                .filter(|n| n["acked"] == true)
                .map(|n| text(n, "ackEvent"))
                .unwrap_or_default();
            let saved = Saved {
                receipt: text(&v, "Receipt"),
                notice: notice
                    .map(|n| text(n, "id"))
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| view.task_id.0.clone()),
                ack,
                checkpoint: text(&v, "Checkpoint"),
                reminded: text(&v, "remindedInput"),
            };
            let background = v["Background"] == true;
            let mut job = Job {
                view,
                creator,
                background,
                remote: v["Origin"]["Remote"] == true,
                claim: None,
                consumed: !background || !saved.ack.is_empty(),
                saved: Some(saved),
                logs: if v["stdoutPath"].is_string()
                    || v["stderrPath"].is_string()
                    || v["logsExpired"] == true
                {
                    Some(serde_json::from_value(v.clone()).map_err(|_| Error::Storage)?)
                } else {
                    None
                },
                live_logs: None,
                result: None,
                client_report: None,
                live_usage: Usage::default(),
                child_revision: 0,
                binary: Default::default(),
            };
            if !job.view.output_expired {
                if job.view.tool == "shell" {
                    let mut result = json!({"exit_code":job.view.exit_code,"timed_out":job.view.stop_reason=="timeout"});
                    for (i, key) in ["stdout", "stderr"].into_iter().enumerate() {
                        let buffer = &v["Saved"][i];
                        let mut raw = STANDARD
                            .decode(text(buffer, "Bytes"))
                            .map_err(|_| Error::Storage)?;
                        let head = buffer["Head"].as_u64().unwrap_or_default();
                        let total = buffer["Total"].as_u64().unwrap_or_default();
                        if head > raw.len() as u64 || total < raw.len() as u64 {
                            return Err(Error::Storage);
                        }
                        raw.rotate_left(head as usize);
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
                    job.result = v["Export"].is_object().then(|| v["Export"].clone());
                    let mut detail = v["uiResult"].clone();
                    for (k, name) in [
                        ("stepRecords", "step_records"),
                        ("compaction", "compaction"),
                        ("subagentSessionId", "subagent_session_id"),
                    ] {
                        if !v[k].is_null() && detail[name].is_null() {
                            detail[name] = v[k].clone()
                        }
                    }
                    if detail.is_object() {
                        if detail["summary"].is_null() {
                            detail["summary"] = json!(job.view.summary)
                        }
                        job.client_report = Some(detail)
                    }
                }
            }
            self.children.remove(&job.view.task_id);
            self.jobs.insert(job.view.task_id.clone(), job);
            changed = true;
        }
        for v in history.children {
            let id = TaskId(text(&v, "subagent_session_id"));
            if self.jobs.contains_key(&id) || self.children.contains_key(&id) {
                continue;
            }
            let view:View=serde_json::from_value(json!({
                "taskId":id,"sessionId":self.owner.session,"tool":v["tool"],"invocationId":text(&v,"parent_invocation_id"),
                "callId":text(&v,"parent_call_id"),"status":text(&v,"status"),"revision":1,"startedAt":0,
                "finishedAt":0,"stopReason":text(&v,"stop_reason"),"usage":v["usage"]
            })).map_err(|_|Error::Storage)?;
            self.children.insert(id, view);
            changed = true;
        }
        Ok(changed)
    }
}
