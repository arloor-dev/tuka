//! Desktop interrupts an active step and resumes with the user's raw message.
//! The non-interrupting hook only adds a temporary suffix for its invocation.
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use std::sync::Mutex;
use tuka_runtime::{
    Error, Hook, Request, Result, RunContext, Scope, Signal, Stop, Tail,
    message::{Media, RunId},
};
use uuid::Uuid;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Steer {
    pub id: String,
    pub session_id: String,
    pub user_id: String,
    pub text: String,
    // Notices carry only the count, never the internal media URI or bytes.
    #[serde(
        rename = "attachmentCount",
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "attachment_count"
    )]
    pub media: Vec<Media>,
    pub created_at: String,
}
fn attachment_count<S: serde::Serializer>(
    media: &[Media],
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_u64(media.len() as u64)
}
#[derive(Default)]
struct State {
    target: Option<RunId>,
    active: bool,
    interrupt: Option<tuka_runtime::CancellationToken>,
    closed: bool,
    queued: Vec<Steer>,
    applied: Vec<Steer>,
}
pub struct Steering {
    owner: Scope,
    inner: Mutex<State>,
}
impl Steering {
    pub fn new(owner: Scope) -> Self {
        Self {
            owner,
            inner: Mutex::default(),
        }
    }
    pub fn enqueue(&self, run: &RunId, text: &str) -> Result<Steer> {
        self.enqueue_with_notice(run, text, Vec::new(), |_| {})
    }
    pub fn enqueue_with_notice(
        &self,
        run: &RunId,
        text: &str,
        media: Vec<Media>,
        queued: impl FnOnce(&Steer),
    ) -> Result<Steer> {
        let mut state = self.inner.lock().map_err(|_| Error::Storage)?;
        if !state.active || state.closed || state.target.as_ref() != Some(run) {
            return Err(Error::Conflict);
        }
        let text = text.trim();
        // Shared queue conversion and both clients use the same UTF-8 byte limit.
        if (text.is_empty() && media.is_empty()) || text.len() > 65_536 || text.contains('\0') {
            return Err(Error::Input);
        }
        // Only interruptible runs resume with a full user message.
        if !media.is_empty() && state.interrupt.is_none() {
            return Err(Error::Unsupported);
        }
        if state.queued.len() >= 16 {
            return Err(Error::RateLimit(None));
        }
        let steer = Steer {
            id: Uuid::new_v4().to_string(),
            session_id: self.owner.session.clone(),
            user_id: self.owner.user.clone(),
            text: text.into(),
            media,
            created_at: Utc::now().to_rfc3339_opts(SecondsFormat::AutoSi, true),
        };
        state.queued.push(steer.clone());
        // Publish before the worker can drain this batch. The callback must
        // be nonblocking and must not re-enter the steering queue.
        queued(&steer);
        if let Some(token) = &state.interrupt {
            token.cancel();
        }
        Ok(steer)
    }
    /// Called only after Stop. Closing admission and draining use the same
    /// lock so a late steer cannot disappear into the following HTTP request.
    pub fn take_interrupt(&self, run: &RunId) -> Result<Option<Vec<Steer>>> {
        let mut state = self.inner.lock().map_err(|_| Error::Storage)?;
        if state.target.as_ref() != Some(run)
            || state.active
            || state.interrupt.is_none()
            || state.queued.is_empty()
        {
            return Ok(None);
        }
        Ok(Some(std::mem::take(&mut state.queued)))
    }
    pub fn pending(&self) -> Result<Vec<Steer>> {
        Ok(self
            .inner
            .lock()
            .map_err(|_| Error::Storage)?
            .queued
            .clone())
    }
    pub fn active(&self, run: &RunId) -> bool {
        self.inner
            .lock()
            .is_ok_and(|s| s.active && !s.closed && s.target.as_ref() == Some(run))
    }
}
impl Hook for Steering {
    fn before_run(&self, ctx: &RunContext<'_>, _: &tuka_runtime::Session) -> Result<()> {
        if ctx.scope != &self.owner {
            return Err(Error::Conflict);
        }
        let mut state = self.inner.lock().map_err(|_| Error::Storage)?;
        if state.active {
            return Err(Error::Conflict);
        }
        if state.target.as_ref() != Some(ctx.run) {
            *state = State {
                target: Some(ctx.run.clone()),
                ..State::default()
            };
        }
        state.interrupt = ctx.turn_cancel.map(|_| ctx.cancel.clone());
        state.active = true;
        state.closed = false;
        Ok(())
    }
    fn before_model(&self, ctx: &RunContext<'_>, _: &Request<'_>, tail: &mut Tail) -> Result<()> {
        let mut state = self.inner.lock().map_err(|_| Error::Storage)?;
        if state.target.as_ref() != Some(ctx.run) || ctx.scope != &self.owner {
            return Err(Error::Conflict);
        }
        if state.interrupt.is_some() {
            return Ok(());
        }
        let queued = std::mem::take(&mut state.queued);
        state.applied.extend(queued);
        if !state.applied.is_empty() {
            let mut prompt = String::from(
                "[用户实时补充引导 — 请立即优先按以下最新指示调整当前操作与后续步骤，不要重复此前已被纠正的做法]\n",
            );
            for (i, msg) in state.applied.iter().enumerate() {
                if i != 0 {
                    prompt.push('\n')
                }
                if state.applied.len() > 1 {
                    prompt += &format!("{}. ", i + 1)
                }
                prompt += &msg.text
            }
            tail.text(prompt)?;
        }
        Ok(())
    }
    fn observe(&self, ctx: &RunContext<'_>, signal: &Signal<'_>) {
        // An accepted steer wins before dispatch. Once a question can become
        // visible, its answer must pass the pending-question protocol instead.
        if matches!(signal,Signal::ToolStarted(c) if c.name=="ask_user")
            && let Ok(mut state) = self.inner.lock()
            && state.target.as_ref() == Some(ctx.run)
            && state.interrupt.is_some()
        {
            state.closed = true;
        }
        if let Signal::Stopped(report) = signal
            && ctx.scope == &self.owner
            && let Ok(mut state) = self.inner.lock()
            && state.target.as_ref() == Some(ctx.run)
        {
            state.active = false;
            if report.stop != Stop::Waiting {
                state.applied.clear()
            }
        }
    }
}
