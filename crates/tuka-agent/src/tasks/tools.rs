use super::*;
impl Tasks {
    pub(crate) fn register_devices(&self, registry: &mut Registry) -> Result<()> {
        if let Some(devices) = &self.devices {
            for d in [Device::Browser, Device::Computer] {
                if devices.configured.supports(d) {
                    registry.register(
                        declaration(d.parent())?,
                        Access::Control,
                        true,
                        Arc::new(self.clone()),
                    )?;
                }
            }
        }
        Ok(())
    }
    pub fn register_coding(&self, registry: &mut Registry) -> Result<()> {
        registry.register(
            declaration("coding_agent")?,
            Access::Delegate,
            true,
            Arc::new(self.clone()),
        )
    }
    pub fn register_controls(&self, registry: &mut Registry) -> Result<()> {
        for name in ["await_task", "cancel_task"] {
            registry.register(
                declaration(name)?,
                Access::Read,
                false,
                Arc::new(self.clone()),
            )?;
        }
        Ok(())
    }
    async fn start(&self, ctx: &ToolContext<'_>) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            task: String,
            plan_artifact_id: Option<String>,
            plan_revision: Option<i64>,
            scope_paths: Option<Vec<String>>,
            verify_commands: Option<Vec<String>>,
            background: Option<bool>,
        }
        if ctx.run.origin.plan || !ctx.run.origin.coding_requested {
            return Err(Error::Denied);
        }
        let input: Input = serde_json::from_str(&ctx.call.arguments).map_err(|_| Error::Input)?;
        if input.task.trim().is_empty() || input.plan_revision.is_some_and(|r| r < 0) {
            return Err(Error::Input);
        }
        let plan = match input.plan_artifact_id {
            Some(id) if !id.trim().is_empty() => Some(
                self.options
                    .plans
                    .as_ref()
                    .ok_or(Error::Denied)?
                    .read_plan(ctx.run.scope, &id, input.plan_revision)?,
            ),
            _ if input.plan_revision.is_some() => return Err(Error::Input),
            _ => None,
        };
        let task = Task {
            task: input.task,
            plan,
            scope_paths: input.scope_paths.unwrap_or_default(),
            verify_commands: input.verify_commands.unwrap_or_default(),
        };
        if input.background == Some(true) && !ctx.run.origin.async_tasks {
            return Err(Error::Denied);
        }
        self.launch(
            ctx,
            Work::Coding(task),
            input.background.unwrap_or(ctx.run.origin.async_tasks),
        )
        .await
    }

    async fn wait(&self, ctx: &ToolContext<'_>) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wait {
            task_ids: Vec<TaskId>,
            wait_for: Option<String>,
            timeout_seconds: Option<u64>,
        }
        let Wait {
            task_ids: ids,
            wait_for,
            timeout_seconds,
        } = serde_json::from_str(&ctx.call.arguments).map_err(|_| Error::Input)?;
        let all = match wait_for.as_deref().unwrap_or("") {
            "any" | "" => false,
            "all" => true,
            _ => return Err(Error::Input),
        };
        let seconds = timeout_seconds.unwrap_or(60);
        if !(1..=8).contains(&ids.len())
            || seconds > 300
            || ids.iter().collect::<HashSet<_>>().len() != ids.len()
        {
            return Err(Error::Input);
        }
        let mut watch = self.shared.subscribe();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
        let expired = loop {
            let ready = self.shared.read(|b| {
                let mut n = 0;
                for id in &ids {
                    let job = b
                        .state
                        .jobs
                        .get(id)
                        .filter(|j| j.background)
                        .ok_or(Error::Denied)?;
                    n += usize::from(!job.active());
                }
                Ok(n == ids.len() || (!all && n > 0))
            })?;
            if ready {
                break false;
            }
            if seconds == 0 {
                break true;
            }
            tokio::select! {
                biased;
                _=ctx.run.cancel.cancelled()=>return Err(Error::Cancelled),
                _=tokio::time::sleep_until(deadline)=>break true,
                result=watch.changed()=>result.map_err(|_|Error::Storage)?,
            }
        };
        let caller = Caller::new(ctx);
        self.shared.claim(ids, caller, expired)
    }
    async fn handle(&self, ctx: &ToolContext<'_>) -> Result<Value> {
        if ctx.run.scope != &self.shared.scope {
            return Err(Error::Denied);
        }
        match ctx.call.name.as_str() {
            "coding_agent" => self.start(ctx).await,
            name if Device::named(name).is_some() => {
                let mut job = self
                    .devices
                    .as_ref()
                    .ok_or(Error::Denied)?
                    .task(name, &ctx.call.arguments)?;
                job.trace["invocation_id"] = json!(ctx.run.run);
                job.trace["call_id"] = json!(ctx.call.id);
                let background = job.background;
                if background && !ctx.run.origin.async_tasks {
                    return Err(Error::Denied);
                }
                self.launch(ctx, Work::Control(job), background).await
            }
            "await_task" => self.wait(ctx).await,
            "cancel_task" if !ctx.run.origin.plan => {
                #[derive(Deserialize)]
                struct Cancel {
                    task_id: TaskId,
                }
                let c: Cancel =
                    serde_json::from_str(&ctx.call.arguments).map_err(|_| Error::Input)?;
                serde_json::to_value(self.shared.cancel(&c.task_id)?).map_err(|_| Error::Protocol)
            }
            _ => Err(Error::Denied),
        }
    }
}
#[async_trait]
impl Tool for Tasks {
    fn authorize_arguments(&self, ctx: &ToolContext<'_>, policy: &dyn Policy) -> Result<()> {
        if child_name(&ctx.call.name).is_some() {
            return Ok(());
        }
        if !ctx.run.origin.async_tasks || ctx.run.scope != &self.shared.scope {
            return Err(Error::Denied);
        }
        #[derive(Deserialize)]
        struct Ids {
            #[serde(default)]
            task_ids: Vec<TaskId>,
            task_id: Option<TaskId>,
        }
        let ids: Ids = serde_json::from_str(&ctx.call.arguments).map_err(|_| Error::Input)?;
        let ids = if ctx.call.name == "await_task" {
            ids.task_ids
        } else {
            vec![ids.task_id.ok_or(Error::Input)?]
        };
        if !(1..=8).contains(&ids.len()) {
            return Err(Error::Input);
        }
        let (commands, agents, devices) = self.shared.read(|b| {
            let (mut commands, mut agents, mut devices) = (false, false, false);
            for id in ids {
                let job = b
                    .state
                    .jobs
                    .get(&id)
                    .filter(|j| j.background)
                    .ok_or(Error::Denied)?;
                if job.view.tool == "shell" {
                    commands = true
                } else if Device::named(&job.view.tool).is_some() {
                    devices = true
                } else {
                    agents = true
                }
            }
            Ok((commands, agents, devices))
        })?;
        if commands {
            policy.authorize(ctx, Access::Command)?
        }
        if devices {
            policy.authorize(ctx, Access::Control)?
        }
        if agents {
            policy.authorize(ctx, Access::Delegate)?
        }
        Ok(())
    }

    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        match self.handle(ctx).await {
            Ok(value) => ToolResult::json(value),
            Err(Error::Unresolved | Error::Storage) => ToolResult {
                outcome: tuka_runtime::Outcome::Interrupted,
                ..ToolResult::error("task outcome unknown")
            },
            Err(e) => ToolResult::error(e.to_string()),
        }
    }
    fn committed(&self, run: &RunContext<'_>, anchor: &MessageId, output: &Output) {
        if run.scope != &self.shared.scope
            || (output.name != "await_task" && child_name(&output.name).is_none())
        {
            return;
        }
        let who = Caller {
            run: run.run.clone(),
            anchor: anchor.clone(),
            call: output.id.clone(),
        };
        self.shared.acknowledge(who);
    }
}
