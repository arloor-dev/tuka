//! Session-scoped background tasks. Bindings may change between turns.
//! The book and any workers launched by a previous binding live on.
mod book;
mod child;
mod executor;
mod projection;
mod shell;
mod tools;
use book::Book;
pub use book::{ChildActivity, TaskBook};
use executor::{Completed, Work};
pub use shell::TaskOutput;
mod delivery;
mod retention;
#[cfg(test)]
mod tests;
pub use retention::{Eviction, Retention};
mod inline;
mod saved;
mod state;
use base64::{Engine as _, engine::general_purpose::STANDARD};
pub use state::View;
use state::{Caller, State};
use tuka_store::desktop::logs::{Capture, LogInfo, TaskLogs};

use crate::{CodingAgent, CodingReport, NAME, Task};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::watch;
use tuka_runtime::{
    Access, CancellationToken, Change, Documents, Error, Hook, Journal, Permissions, Registry,
    Result, RunContext, Scope, Session, Signal, Tool, ToolContext, ToolResult, Usage, async_trait,
    message::{CallId, Content, MessageId, Output, RunId, TaskId},
};
use tuka_runtime::{Outcome, Policy};
use tuka_tools::{AuthorizedCommand, Background, CommandLogs, declaration};

use crate::device;
use tuka_runtime::{
    Request, Tail,
    message::{Message, Role},
};
pub use tuka_store::task_contract::child_name;
use tuka_store::task_contract::{AwaitReceipt, DOCUMENT as KEY, DeliveryRef};
use tuka_tools::control::{Device, Selected, step_action};

use uuid::Uuid;

/// The artifact service resolves exact plan revisions under the parent
/// identity. Paths or arbitrary plan text from a model are never accepted.
pub trait Plans: Send + Sync {
    fn read_plan(&self, scope: &Scope, id: &str, revision: Option<i64>) -> Result<String>;
}

#[derive(Default)]
pub struct Options {
    pub permissions: Permissions,
    pub sessions: Option<Arc<dyn Journal>>,
    pub records: Option<Arc<dyn Documents>>,
    pub logs: Option<Arc<TaskLogs>>,
    pub plans: Option<Arc<dyn Plans>>,
}

// Compatibility for clients using read APIs directly on Tasks.
impl std::ops::Deref for Tasks {
    type Target = TaskBook;
    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}
#[derive(Clone)]
pub struct Tasks {
    shared: Arc<TaskBook>,
    options: Arc<Options>,
    coding: Arc<CodingAgent>,
    devices: Option<Arc<device::Devices>>,
}
impl Tasks {
    pub fn open(parent: &Session, agent: CodingAgent, options: Options) -> Result<Self> {
        Self::bind(parent, agent, options, None)
    }
    pub fn book(&self) -> &Arc<TaskBook> {
        &self.shared
    }
    // Rebuilding model and tool bindings must not recover live workers as
    // crashed tasks. A task keeps the options under which it was launched.
    pub(crate) fn bind(
        parent: &Session,
        agent: CodingAgent,
        options: Options,
        previous: Option<&Tasks>,
    ) -> Result<Self> {
        let scope = parent.scope();
        if scope.agent == NAME || options.permissions.delegate {
            return Err(Error::Config);
        }
        let shared = if let Some(prior) = previous {
            if !prior.shared.can_rebind(scope, &options.records) {
                return Err(Error::Conflict);
            }
            prior.shared.clone()
        } else {
            TaskBook::load(scope.clone(), options.records.clone())?
        };
        let tasks = Self {
            coding: Arc::new(agent.with_hook(shared.clone())),
            shared,
            options: Arc::new(options),
            devices: None,
        };
        if previous.is_none() {
            tasks.shared.recover(parent)?;
        }
        Ok(tasks)
    }
    pub(crate) fn attach_devices(
        &mut self,
        local: &crate::main_agent::Local,
        model: Arc<dyn tuka_runtime::Model>,
    ) {
        if local.controllers.authority().is_some() || local.controllers.managed() {
            self.devices = Some(Arc::new(device::Devices::from_local(local, model)))
        }
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.shared.shutdown().await
    }
}
