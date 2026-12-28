//! Synchronous, pull-driven host boundary. The host may use a bounded sender
//! to bridge an async producer. No next effect is authorized until its
//! predecessor has been consumed. Never translate UI disconnect to Cancel.
use crate::{
    Engine, Result,
    state::{Action, Input, Transition},
};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

pub fn bounded(capacity: usize) -> (SyncSender<Input>, Receiver<Input>) {
    sync_channel(capacity)
}

pub trait Host {
    /// Execute exactly this transition and return the corresponding receipt.
    /// A Dispatch may start several tools. Collect waits for the next one.
    fn execute(&mut self, ready: Transition) -> Result<Input>;
}

pub fn run(engine: &mut Engine, host: &mut impl Host) -> Result<Action> {
    let mut input = Input::Start;
    loop {
        let next = engine.advance(&engine.ticket().clone(), input)?;
        if matches!(
            next.action,
            Action::Finished | Action::Failed { .. } | Action::Waiting
        ) {
            return Ok(next.action);
        }
        input = match host.execute(next) {
            Ok(input) => input,
            Err(error) => Input::Failed { error },
        };
    }
}
