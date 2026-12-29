use crate::contract::{extension, observe};
use crate::{
    Definition, Error, Hook, Outcome, Result, RunContext, Signal, ToolContext, ToolResult,
    async_trait,
    message::{Content, Message, MessageId, Output},
};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    panic::AssertUnwindSafe,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Effects are assigned by the host when registering a declaration. They
/// cannot be requested, downgraded or inferred from a model argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Read,
    Write,
    Command,
    Network,
    Interactive,
    Memory,
    Delegate,
    Control,
    Mcp,
}
pub trait Policy: Send + Sync {
    fn authorize(&self, context: &ToolContext<'_>, access: Access) -> Result<()>;
}

#[derive(Clone, Copy, Default)]
pub struct Permissions {
    pub write: bool,
    pub command: bool,
    pub network: bool,
    pub interactive: bool,
    pub delegate: bool,
    pub control: bool,
    pub mcp: bool,
    pub memory: bool,
}
impl Policy for Permissions {
    fn authorize(&self, _: &ToolContext<'_>, access: Access) -> Result<()> {
        if match access {
            Access::Read => true,
            Access::Write => self.write,
            Access::Command => self.command,
            Access::Network => self.network,
            Access::Interactive => self.interactive,
            Access::Delegate => self.delegate,
            Access::Control => self.control,
            Access::Mcp => self.mcp,
            Access::Memory => self.memory,
        } {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    /// Extra grants may be required for an argument (e.g. an image URL).
    /// The fixed registry grant is checked independently and cannot be waived.
    fn additional_access(&self, _context: &ToolContext<'_>) -> Option<Access> {
        None
    }
    /// A batch operation may span several independently authorized resources.
    fn authorize_arguments(&self, context: &ToolContext<'_>, policy: &dyn Policy) -> Result<()> {
        if let Some(access) = self.additional_access(context) {
            policy.authorize(context, access)?;
        }
        Ok(())
    }
    /// Commands must cooperate with cancellation and reap their process.
    /// Once an external effect is started, return an Interrupted outcome
    /// if it cannot be accounted for. Never ask the model to retry it.
    async fn invoke(&self, context: &ToolContext<'_>) -> ToolResult;
    /// Acknowledge a reserved result only after the containing batch commits.
    fn committed(&self, _run: &RunContext<'_>, _anchor: &MessageId, _output: &Output) {}
}

pub(crate) struct CompletedTool {
    pub output: Output,
    pub outcome: Outcome,
    pub files: Vec<crate::FileChange>,
}

/// Local scheduling only. This is never serialized into a tool definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchClass {
    Parallel,
    Serial,
    /// Dispatch the first interaction before slower siblings, on its own.
    InteractiveFirst,
}

struct Handler {
    access: Access,
    dispatch: DispatchClass,
    tool: Arc<dyn Tool>,
}

#[derive(Default)]
pub struct Registry {
    definitions: Vec<Definition>,
    handlers: HashMap<String, Handler>,
}

impl Registry {
    /// Parallelism is a host scheduling decision, independent of authorization.
    /// A parallel handler must coordinate any conflicting resources itself.
    pub fn register(
        &mut self,
        definition: Definition,
        access: Access,
        parallel: bool,
        tool: Arc<dyn Tool>,
    ) -> Result<()> {
        let dispatch = if parallel {
            DispatchClass::Parallel
        } else {
            DispatchClass::Serial
        };
        self.register_with_dispatch(definition, access, dispatch, tool)
    }

    pub fn register_with_dispatch(
        &mut self,
        definition: Definition,
        access: Access,
        dispatch: DispatchClass,
        tool: Arc<dyn Tool>,
    ) -> Result<()> {
        if definition.name.trim().is_empty()
            || definition.name.contains('\0')
            || !definition.parameters.is_object()
            || self.handlers.contains_key(&definition.name)
        {
            return Err(Error::Config);
        }
        self.handlers.insert(
            definition.name.clone(),
            Handler {
                access,
                dispatch,
                tool,
            },
        );
        self.definitions.push(definition);
        Ok(())
    }
    pub fn definitions(&self) -> &[Definition] {
        &self.definitions
    }
    pub(crate) fn dispatch(&self, name: &str) -> DispatchClass {
        self.handlers
            .get(name)
            .map_or(DispatchClass::Serial, |h| h.dispatch)
    }

    pub(crate) fn confirm(
        &self,
        ctx: &RunContext<'_>,
        anchor: &MessageId,
        message: &Message,
    ) -> Result<()> {
        let mut status = Ok(());
        for b in &message.blocks {
            if let Content::Result(o) = &b.content
                && !o.aborted
                && let Some(h) = self.handlers.get(&o.name)
            {
                let result = extension(|| h.tool.committed(ctx, anchor, o));
                status = status.and(result);
            }
        }
        status
    }
    pub(crate) async fn execute(
        &self,
        context: ToolContext<'_>,
        policy: &dyn Policy,
        hooks: &[Arc<dyn Hook>],
        interrupted: &AtomicBool,
    ) -> CompletedTool {
        let ToolContext { run, call, .. } = context;
        for hook in hooks {
            observe(hook.as_ref(), run, &Signal::ToolStarted(call));
        }
        let result = if run.cancel.is_cancelled() {
            ToolResult::error("cancelled before dispatch")
        } else if interrupted.load(Ordering::Relaxed) {
            // The harness requires a receipt for every granted slot. Drain running
            // work but do not launch queued effects after an unknown outcome.
            ToolResult::error("not started: earlier tool outcome unknown")
        } else if let Some(handler) = self.handlers.get(&call.name) {
            let auth = extension(|| {
                policy
                    .authorize(&context, handler.access)
                    .and_then(|_| handler.tool.authorize_arguments(&context, policy))
                    .and_then(|_| hooks.iter().try_for_each(|h| h.before_tool(&context)))
            })
            .unwrap_or(Err(Error::Denied));
            if let Err(e) = auth {
                ToolResult::error(e.to_string())
            } else if run.cancel.is_cancelled() {
                ToolResult::error("cancelled before dispatch")
            } else {
                AssertUnwindSafe(async { handler.tool.invoke(&context).await })
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| ToolResult {
                        outcome: Outcome::Interrupted,
                        ..ToolResult::error("tool interrupted; outcome unknown")
                    })
            }
        } else {
            ToolResult::error("tool unavailable")
        };
        if result.outcome == Outcome::Interrupted {
            interrupted.store(true, Ordering::Relaxed);
        }
        let output = Output {
            id: call.id.clone(),
            name: call.name.clone(),
            body: result.body.to_string(),
            media: result.media,
            aborted: result.outcome == Outcome::Interrupted,
        };
        for hook in hooks {
            observe(
                hook.as_ref(),
                run,
                &Signal::ToolFinished(&output, result.outcome),
            );
        }
        CompletedTool {
            output,
            outcome: result.outcome,
            files: result.files,
        }
    }
}
