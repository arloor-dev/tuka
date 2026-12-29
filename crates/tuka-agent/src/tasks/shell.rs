use super::*;
pub struct TaskOutput {
    pub logs: Option<LogInfo>,
    pub view: View,
    pub bytes: Vec<u8>,
    pub total: u64,
    pub result: Option<Value>,
}
impl TaskBook {
    /// Live bounded UTF-8 logs and their durable final snapshot share the
    /// session's access check. No model-supplied filesystem paths are opened.
    pub fn output(&self, id: &TaskId, stream: &str) -> Result<TaskOutput> {
        let stderr = match stream {
            "" | "stdout" => false,
            "stderr" => true,
            _ => return Err(Error::Input),
        };
        self.read(|b| {
            let job = b
                .state
                .jobs
                .get(id)
                .filter(|j| j.background)
                .ok_or(Error::Denied)?;
            let mut view = job.view.clone();
            if view.output_expired {
                return Ok(TaskOutput {
                    logs: None,
                    view,
                    bytes: vec![],
                    total: 0,
                    result: None,
                });
            }
            if view.tool != "shell" {
                if stderr {
                    return Err(Error::Input);
                }
                return Ok(TaskOutput {
                    logs: None,
                    view,
                    bytes: vec![],
                    total: 0,
                    result: Some(job.update()["result"].take()),
                });
            }
            let (bytes, total) = if let Some(logs) = b.logs.get(id) {
                [view.stdout_bytes, view.stderr_bytes] = logs.counts();
                logs.raw(stderr)
            } else {
                let key = if stderr { "stderr" } else { "stdout" };
                let bytes = if let Some(raw) = &job.binary[usize::from(stderr)] {
                    STANDARD.decode(raw).map_err(|_| Error::Storage)?
                } else {
                    job.result
                        .as_ref()
                        .and_then(|r| r[key].as_str())
                        .unwrap_or_default()
                        .as_bytes()
                        .to_vec()
                };
                let total = if stderr {
                    view.stderr_bytes
                } else {
                    view.stdout_bytes
                };
                (bytes, total)
            };
            Ok(TaskOutput {
                logs: job
                    .live_logs
                    .as_ref()
                    .map(Capture::info)
                    .or_else(|| job.logs.clone()),
                view,
                bytes,
                total,
                result: None,
            })
        })
    }
}
#[async_trait]
impl Background for Tasks {
    async fn inline(&self, ctx: &ToolContext<'_>, job: AuthorizedCommand) -> ToolResult {
        let Ok((_registration, logs)) = self.observe_inline(ctx, &job) else {
            return ToolResult::error("foreground command unavailable");
        };
        job.run_inline(ctx.run, logs).await
    }
    async fn dispatch(&self, ctx: &ToolContext<'_>, job: AuthorizedCommand) -> ToolResult {
        if ctx.call.name != "shell"
            || !ctx.run.origin.async_tasks
            || !self.options.permissions.command
        {
            return ToolResult::error("permission denied");
        }
        match self
            .launch(
                ctx,
                Work::Shell(
                    job,
                    CommandLogs::rolling().with_updates(self.shared.updates()),
                ),
                true,
            )
            .await
        {
            Ok(v) => ToolResult::json(v),
            Err(Error::Unresolved | Error::Storage) => ToolResult {
                outcome: Outcome::Interrupted,
                ..ToolResult::error("task outcome unknown")
            },
            Err(e) => ToolResult::error(e.to_string()),
        }
    }
    fn read_log(&self, scope: &Scope, path: &str) -> Option<String> {
        if scope != &self.shared.scope || !self.options.permissions.command {
            return None;
        }
        if !path.starts_with("tuka-task://") {
            use std::io::Read;
            let (id, stderr) = self
                .shared
                .read(|book| {
                    book.state
                        .jobs
                        .iter()
                        .find_map(|(id, j)| {
                            let info = j.logs.as_ref()?;
                            (!j.view.output_expired
                                && !info.logs_expired
                                && j.background
                                && j.view.tool == "shell"
                                && !path.is_empty()
                                && (info.stdout_path == path || info.stderr_path == path))
                                .then_some((id.clone(), info.stderr_path == path))
                        })
                        .ok_or(Error::Denied)
                })
                .ok()?;
            let mut bytes = vec![];
            self.options
                .logs
                .as_ref()?
                .file(&scope.session, &id.0, stderr)
                .ok()?
                .take(16 << 20)
                .read_to_end(&mut bytes)
                .ok()?;
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
        let (id, key) = path.strip_prefix("tuka-task://")?.split_once('/')?;
        if !matches!(key, "stdout" | "stderr") {
            return None;
        }
        let out = self.shared.output(&TaskId(id.into()), key).ok()?;
        (out.view.tool == "shell" && !out.view.output_expired)
            .then(|| String::from_utf8_lossy(&out.bytes).into_owned())
    }
}
