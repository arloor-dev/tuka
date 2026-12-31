//! Keep the client progress card separate from the smaller model receipt.
use super::state::Job;
use super::*;

impl Job {
    pub(super) fn progress(&mut self, ctx: &RunContext<'_>, signal: &Signal<'_>) -> Option<bool> {
        let id = &self.view.task_id;
        let client = self.client_report.get_or_insert_with(
            || json!({"subagent_session_id":id,"subagent_app_name":ctx.scope.agent,"step_records":[]}),
        );
        let mut changed = true;
        match signal {
            Signal::ToolStarted(call) => {
                self.view.step += 1;
                let args: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
                self.view.action = step_action(&call.name, &args).to_owned();
                if let Some(records) = client["step_records"].as_array_mut() {
                    // Only controller output can supply a screenshot path, never the command arguments.
                    if matches!(self.view.tool.as_str(), "browser_agent" | "computer_agent")
                        && matches!(
                            call.name.as_str(),
                            "agent_browser" | "computer_ctl" | "crop_screenshot"
                        )
                        && matches!(
                            self.view.action.as_str(),
                            "screenshot" | "capture" | "crop_screenshot"
                        )
                    {
                        self.pending_shots.insert(call.id.clone(), self.view.step);
                    }
                    let record = if self.view.tool == "coding_agent" {
                        crate::Step::from_call(self.view.step, call, &args)
                    } else {
                        crate::Step {
                            step: self.view.step,
                            action: self.view.action.clone(),
                        }
                    };
                    records.push(json!(record));
                }
            }
            Signal::Compacting { count, measured } => {
                let n = client["compaction"]["count"].as_u64().unwrap_or_default();
                client["compaction"] = json!({"status":"compacting","count":n,"eventCount":count});
                if let Some(value) = measured {
                    client["compaction"]["budgetBefore"] = json!(value);
                }
            }
            Signal::CompactionFailed(e) => {
                client["compaction"]["status"] = json!("failed");
                client["compaction"]["error"] = json!(e.to_string());
            }
            Signal::Committed(e) => {
                self.child_revision = e.revision;
                match e.change {
                    Change::Summary {
                        usage, event_count, ..
                    } => {
                        let n = client["compaction"]["count"].as_u64().unwrap_or_default() + 1;
                        client["compaction"] =
                            json!({"count":n,"status":"completed","eventCount":event_count});
                        self.live_usage.add(usage);
                    }
                    Change::Model { usage, .. } => self.live_usage.add(usage),
                    _ => changed = false,
                }
                if changed {
                    self.view.usage = crate::report::usage(self.live_usage);
                }
            }
            Signal::Preview(..) if self.view.tool == "coding_agent" => changed = false,
            _ => return None,
        }
        Some(changed)
    }
    /// Patch the original step without moving the running task's latest action backwards.
    pub(super) fn finish_screenshot(&mut self, output: &Output) -> Option<Value> {
        let step = self.pending_shots.remove(&output.id)?;
        if output.aborted {
            return None;
        }
        let result: Value = serde_json::from_str(&output.body).ok()?;
        if result.get("error").is_some() || result["exit_code"].as_i64().is_some_and(|v| v != 0) {
            return None;
        }
        let key = match output.name.as_str() {
            "crop_screenshot" => "crop_path",
            "agent_browser" | "computer_ctl" => "screenshot_path",
            _ => return None,
        };
        let path = result[key].as_str().filter(|p| !p.trim().is_empty())?;
        let client = self.client_report.as_mut()?;
        let record = client["step_records"].get_mut(step - 1)?;
        record["screenshot_path"] = json!(path);
        let progress = json!({"step":step,"action":record["action"],"screenshotPath":path});
        if client["screenshots"].is_null() {
            client["screenshots"] = json!([]);
        }
        client["screenshots"].as_array_mut()?.push(json!(path));
        Some(progress)
    }
    pub fn receipt(&self) -> Value {
        let mut value = json!({
            "task_id":self.view.task_id,
            "status":self.view.status,"background":true,"completed":false,"reason":"background",
            "elapsed_ms":self.elapsed(),"revision":self.view.revision
        });
        if self.view.tool == "shell" {
            value["stdout_path"] = json!(self.log_path("stdout"));
            value["stderr_path"] = json!(self.log_path("stderr"));
            value["stdout_bytes"] = json!(self.view.stdout_bytes);
            value["stderr_bytes"] = json!(self.view.stderr_bytes);
        } else {
            value["subagent_session_id"] = json!(self.view.task_id);
        }
        if self.view.step > 0 {
            value["step"] = json!(self.view.step);
        }
        if !self.view.action.is_empty() {
            value["action"] = json!(self.view.action);
        }
        value
    }
    pub fn update(&self) -> Value {
        let v = &self.view;
        let completed = !self.active();
        let mut result = self
            .client_report
            .clone()
            .or_else(|| self.result.clone())
            .unwrap_or_else(|| json!({}));
        result["task_id"] = json!(v.task_id);
        result["subagent_session_id"] = json!(v.task_id);
        result["status"] = json!(v.status);
        result["background"] = json!(true);
        result["completed"] = json!(completed);
        result["revision"] = json!(v.revision);
        if v.output_expired {
            result["output_expired"] = json!(true);
        }
        if !v.stop_reason.is_empty() && v.stop_reason != "completed" {
            result["partial"] = json!(true);
            result["stop_reason"] = json!(v.stop_reason);
        }
        if !v.action.is_empty() {
            result["action"] = json!(v.action);
        }
        if v.step > 0 {
            result["steps"] = json!(v.step);
        }
        if !v.usage.is_null() {
            result["usage"] = v.usage.clone();
        }
        json!({"sessionId":v.session_id,"invocationId":v.invocation_id,"callId":v.call_id,
             "tool":v.tool,"taskId":v.task_id,"subagentSessionId":v.task_id,
             "status":v.status,"completed":completed,"revision":v.revision,"result":result})
    }
    pub(super) fn project_report(&mut self, report: Result<Completed>, usage: Usage) -> Result<()> {
        match report {
            Ok(Completed::Control(r)) => {
                self.view.summary = r.body["summary"].as_str().unwrap_or_default().to_owned();
                self.view.usage = crate::report::usage(usage);
                let mut detail = r.body.clone();
                if let Some(progress) = self.client_report.take() {
                    for key in ["step_records", "screenshots", "compaction"] {
                        if let Some(v) = progress.get(key)
                            && detail.get(key).is_none()
                        {
                            detail[key] = v.clone()
                        }
                    }
                }
                detail["usage"] = self.view.usage.clone();
                self.client_report = Some(detail);
                let mut result = r.body;
                if let Some(obj) = result.as_object_mut() {
                    for k in [
                        "steps",
                        "step",
                        "action",
                        "step_records",
                        "verification",
                        "usage",
                        "compaction",
                        "run_id",
                        "subagent_app_name",
                        "subagent_session_id",
                        "model",
                        "trace_path",
                        "profile",
                        "mode",
                        "browser",
                        "platform",
                        "screenshots",
                    ] {
                        obj.remove(k);
                    }
                }
                self.result = Some(result)
            }
            Ok(Completed::Coding(r)) => {
                self.client_report = Some(serde_json::to_value(&r).map_err(|_| Error::Storage)?);
                self.result = Some(r.for_parent());
                self.view.summary = r.summary;
                self.view.usage = r.usage;
            }
            Ok(Completed::Shell(v)) => {
                self.view.exit_code = v["exit_code"].as_i64();
                self.result = Some(v)
            }
            Err(_) => {
                let v = self.result.get_or_insert_with(|| json!({"partial":true}));
                v["stop_reason"] = json!(self.view.stop_reason);
            }
        }
        Ok(())
    }
}
impl TaskBook {
    pub fn list(&self) -> Result<Vec<View>> {
        self.read(|b| {
            let mut views = b
                .state
                .jobs
                .values()
                .filter(|j| j.background)
                .map(|j| {
                    let mut view = j.view.clone();
                    if let Some(logs) = b.logs.get(&view.task_id) {
                        [view.stdout_bytes, view.stderr_bytes] = logs.counts();
                    }
                    view
                })
                .collect::<Vec<_>>();
            views.sort_by_key(|j| j.started_at);
            Ok(views)
        })
    }
    /// Client snapshots are independent of result delivery to the model.
    /// Unknown IDs and IDs belonging to other sessions look identical.
    pub fn subagent_updates(&self, ids: &[TaskId]) -> Result<Vec<Value>> {
        self.read(|b| {
            Ok(ids
                .iter()
                .map(|id| {
                    if let Some(job) = b
                        .state
                        .jobs
                        .get(id)
                        .filter(|j| j.background && child_name(&j.view.tool).is_some())
                    {
                        job.update()
                    } else {
                        json!({
                            "sessionId": self.scope.session, "taskId": id, "status": "expired",
                            "completed": true,
                            "result": {
                                "task_id": id, "background": true, "completed": true,
                                "status": "expired", "summary": "后台子代理执行记录已过期。"
                            }
                        })
                    }
                })
                .collect())
        })
    }
    /// Resolve the exact occurrence. Providers may reuse call IDs across
    /// model requests in the same invocation.
    pub fn client_result(&self, run: &str, anchor: &str, call: &str) -> Result<Option<Value>> {
        self.read(|b| {
            Ok(b.state
                .jobs
                .values()
                .find(|j| {
                    child_name(&j.view.tool).is_some()
                        && j.creator.run.0 == run
                        && j.creator.anchor.0 == anchor
                        && j.creator.call.0 == call
                })
                .and_then(|job| {
                    if job.background {
                        Some(job.update()["result"].take())
                    } else {
                        job.client_report.clone()
                    }
                }))
        })
    }
    pub fn child(&self, id: &TaskId) -> Result<View> {
        self.read(|b| {
            b.state
                .jobs
                .get(id)
                .filter(|j| child_name(&j.view.tool).is_some())
                .map(|j| j.view.clone())
                .or_else(|| b.state.children.get(id).cloned())
                .ok_or(Error::Denied)
        })
    }
}
