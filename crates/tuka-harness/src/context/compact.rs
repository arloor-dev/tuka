use crate::{Error, Result, message::MessageId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Domain {
    pub session: String,
    pub epoch: u64,
    pub invocation: String,
    pub agent: String,
    pub branch: String,
    pub isolation: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub id: MessageId,
    pub revision: u64,
    pub branch: String,
    pub isolation: String,
    pub live: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    domain: Domain,
    covered: Vec<Fact>,
}

impl Window {
    pub fn ids(&self) -> impl Iterator<Item = &MessageId> {
        self.covered.iter().map(|f| &f.id)
    }
    fn select(domain: &Domain, facts: &[Fact]) -> Self {
        let covered = facts
            .iter()
            .filter(|e| e.branch == domain.branch && e.isolation == domain.isolation)
            .take_while(|e| !e.live)
            .cloned()
            .collect();
        Self {
            domain: domain.clone(),
            covered,
        }
    }
}

#[derive(Debug)]
enum Gate {
    Pending(Window),
    Validated(Window),
    Suppressed,
    Committed(MessageId),
}

/// One per invocation. The host holds the same session write fence during
/// validate, insert and commit. No fence is held while generating a summary.
#[derive(Default)]
pub struct Compaction(BTreeMap<Domain, Gate>);

impl Compaction {
    pub fn prepare(&mut self, domain: &Domain, facts: &[Fact]) -> Option<Window> {
        if self.0.contains_key(domain) {
            return None;
        }
        let w = Window::select(domain, facts);
        if w.covered.is_empty() {
            return None;
        }
        self.0.insert(domain.clone(), Gate::Pending(w.clone()));
        Some(w)
    }
    pub fn discard(&mut self, w: &Window) -> Result<()> {
        if !matches!(self.0.get(&w.domain),Some(Gate::Pending(p)|Gate::Validated(p)) if p==w) {
            return Err(Error::Stale);
        }
        self.0.insert(w.domain.clone(), Gate::Suppressed);
        Ok(())
    }
    pub fn validate(&mut self, w: &Window, current: &Domain, facts: &[Fact]) -> Result<()> {
        if !matches!(self.0.get(&w.domain),Some(Gate::Pending(p)) if p==w) {
            return Err(Error::Stale);
        }
        if current != &w.domain || Window::select(current, facts) != *w {
            self.discard(w)?;
            return Err(Error::Conflict);
        }
        self.0.insert(w.domain.clone(), Gate::Validated(w.clone()));
        Ok(())
    }

    /// A durable receipt survives an error in the subsequent refresh.
    pub fn commit(&mut self, w: &Window, summary: MessageId) -> Result<bool> {
        summary.validate()?;
        match self.0.get(&w.domain) {
            Some(Gate::Committed(id)) if *id == summary => return Ok(false),
            Some(Gate::Validated(p)) if p == w => (),
            _ => return Err(Error::Stale),
        }
        self.0.insert(w.domain.clone(), Gate::Committed(summary));
        Ok(true)
    }
    pub fn recovered(&mut self, domain: &Domain) {
        if matches!(self.0.get(domain), Some(Gate::Committed(_))) {
            self.0.remove(domain);
        }
    }
}

/// Foreground budget and commit arbitration per invocation, agent, branch
/// and isolation scope. The host selects a self-contained window via the
/// storage codec, runs the summarizer and rechecks that window before write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Progress {
    #[default]
    Ready,
    Summarizing,
    Writing,
    Recorded,
    Suppressed,
}

#[derive(Debug, Clone, Copy)]
pub enum Observation {
    AboveThreshold,
    BelowThreshold,
    NoWindow,
    Validated,
    Committed,
    Discarded,
}

impl Progress {
    pub fn next(self, input: Observation) -> Result<Self> {
        use Observation::*;
        use Progress::*;
        match (self, input) {
            (Ready, AboveThreshold) => Ok(Summarizing),
            (Summarizing, Validated) => Ok(Writing),
            (Writing, Committed) => Ok(Recorded),
            (Summarizing, NoWindow) | (Recorded, BelowThreshold) => Ok(Ready),
            (Summarizing | Writing | Recorded, Discarded) => Ok(Suppressed),
            _ => Err(Error::InvalidState),
        }
    }
}

/// Storage identity of one immutable event, in persisted chronological order.
/// Invocation and time alone are ambiguous for concurrent tool receipts.
#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct StoredRef {
    pub id: MessageId,
    pub invocation: String,
    pub branch: String,
    pub isolation: String,
    pub micros: i64,
}

/// A live model may still be appending events beyond the summary. Idle and
/// manual compaction require an unchanged session. Reject missing/reordered
/// records and additions on either inclusive time boundary.
pub fn unchanged_window(
    before: &[StoredRef],
    current: &[StoredRef],
    start: i64,
    end: i64,
    idle: bool,
) -> bool {
    if before.is_empty() || start > end || current.len() < before.len() {
        return false;
    }
    // The live session preserves insertion order. SQLite reloads timestamp
    // ties in event-ID order. Canonicalize only the comparison keys within
    // a tie; never reorder the history supplied to the summarizer.
    fn keys(events: &[StoredRef]) -> Vec<&StoredRef> {
        let mut result: Vec<_> = events.iter().collect();
        for group in result.chunk_by_mut(|a, b| a.micros == b.micros) {
            group.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        }
        result
    }
    let before = keys(before);
    let mut seen = std::collections::HashSet::with_capacity(current.len());
    let mut index = 0;
    for event in keys(current) {
        if event.id.validate().is_err() || !seen.insert(&event.id) {
            return false;
        }
        if before.get(index).copied() == Some(event) {
            index += 1;
        } else if idle || (start..=end).contains(&event.micros) {
            return false;
        }
    }
    index == before.len()
}
