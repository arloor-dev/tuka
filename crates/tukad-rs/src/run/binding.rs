use super::{RunCoordinator, Slot, events::Observer};
use crate::connections::Selection;
use std::sync::{Arc, atomic::Ordering};
use tuka_agent::main_agent::{MainAgent, SideChat};
use tuka_runtime::{Result, Session};
use tuka_store::Store;

pub(crate) struct Binding {
    pub generation: u64,
    pub catalog: u64,
    pub selected: Selection,
}

impl Binding {
    pub(crate) fn reusable(&self, slot: &Slot, session: &Session, main: &MainAgent) -> bool {
        main.snapshot.checkpoint() == session.snapshot_marker()
            && slot.generation.load(Ordering::Relaxed) == self.generation
            && slot.catalog_generation.load(Ordering::Relaxed) == self.catalog
            && main.agent.route() == self.selected.model.route()
            && main.thinking == self.selected.local.thinking
    }

    /// Subscribe on first bind only. Replacements attach to the same book
    /// while already-running children retain their launching profile.
    pub(crate) fn bind(
        self,
        slot: &Slot,
        session: &Session,
        runs: &RunCoordinator,
        store: Arc<Store>,
        previous: Option<&MainAgent>,
    ) -> Result<Arc<MainAgent>> {
        let main = MainAgent::bind(
            session,
            store,
            self.selected.model,
            &self.selected.local,
            previous,
        )?
        .with_hook(slot.tape.clone())
        .with_hook(Arc::new(Observer {
            tape: slot.tape.clone(),
            events: runs.updates.clone(),
            boot: runs.shared.boot.clone(),
            queue: runs.queue.clone(),
        }));
        let main = match runs.queue.inherited(&session.scope().session)? {
            Some(info) => main.with_hook(Arc::new(SideChat(info))),
            None => main,
        };
        let main = Arc::new(main);
        slot.tape.bind(&main)?;
        if previous.is_none() {
            runs.task_events(main.tasks.book())?;
        }
        slot.generation.store(self.generation, Ordering::Relaxed);
        slot.catalog_generation
            .store(self.catalog, Ordering::Relaxed);
        Ok(main)
    }
}
