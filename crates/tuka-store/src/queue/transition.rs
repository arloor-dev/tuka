//! Only apply a gate once the caller has checked its evidence. Live finish,
//! crash recovery and legacy handoff use different pause and receipt rules.
use super::*;

impl Lane {
    pub(super) fn park(&mut self, flight: Flight, target: String) {
        self.gate = "waiting_for_user".into();
        self.waiting = Some(Wait { flight, target });
    }

    pub(super) fn take_wait(&mut self) -> Result<Flight> {
        let wait = self.waiting.take().ok_or(Error::Conflict)?;
        self.gate = "ready".into();
        Ok(wait.flight)
    }

    pub(super) fn require_review(&mut self, pause: &str) {
        self.gate = "needs_review".into();
        self.pause = pause.into();
    }

    pub(super) fn reviewed(&mut self) {
        self.gate = "ready".into();
        self.pause = if self.pending() == 0 {
            String::new()
        } else {
            "manual".into()
        };
    }

    pub(super) fn retain_early_answer(&mut self, run: &RunId) {
        if !self.early.as_ref().is_some_and(|q| {
            q.answer.is_some()
                && (self.question() == Some(&q.request) || self.gate == "needs_review")
                && q.run == *run
        }) {
            self.early = None;
        }
    }
}
