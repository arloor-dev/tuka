//! Physical journal fences and effective summary windows. Saved records can
//! have a different model order, including overlapping legacy checkpoints.
use super::*;
use tuka_harness::context::compact::Fact;

impl Session {
    pub fn compaction(&self) -> Option<&Entry> {
        self.summary.map(|i| &self.entries[i])
    }
    // ADK markers may follow excluded events and can overlap. Only native
    // summaries replace one contiguous range of physical journal rows.
    pub(super) fn native_start(&self) -> usize {
        match self.compaction().map(|e| &e.change) {
            Some(Change::Summary { through, .. }) => *through as usize,
            _ => 0,
        }
    }
    pub fn through(&self) -> usize {
        if matches!(self.compaction().map(|e| &e.change), Some(Change::Saved(_))) {
            return self
                .entries
                .iter()
                .position(|e| {
                    !matches!(&e.change,
                        Change::Saved(s) if s.order.is_none() || s.checkpoint.is_some()
                    )
                })
                .unwrap_or(self.entries.len());
        }
        self.native_start()
    }

    pub(crate) fn compactable_range(&self, through: usize, head: Option<&MessageId>) -> bool {
        let continuing = head.is_some() || self.live_head().is_some();
        self.entries[self.through()..through]
            .iter()
            .any(|e| Some(&e.id) != head && e.original() && (continuing || e.is_input()))
    }

    pub fn can_compact(&self) -> Result<bool> {
        Ok(
            matches!(self.recovery()?, Recovery::Complete | Recovery::Generate(_))
                && self.compactable_range(self.entries.len(), None),
        )
    }

    /// A shortened summary may end only at a completed turn or after an
    /// entire tool batch. Never split confirmations, answers or a call chain.
    pub(super) fn compact_boundary(&self, cutoff: usize, foreground: bool) -> bool {
        if cutoff <= self.native_start() || cutoff > self.entries.len() {
            return false;
        }
        if cutoff == self.entries.len() {
            return true;
        }
        if self.entries[cutoff].is_input() && self.entries[cutoff].original() {
            // A physical cut must also be a prefix of the ADK projection.
            if let Change::Saved(s) = &self.entries[cutoff].change {
                let order = s.order.unwrap();
                return !self.entries[self.native_start()..cutoff].iter().any(|e|
                    matches!(&e.change, Change::Saved(r) if r.order.is_some_and(|o| o >= order)))
                    && !self.entries[cutoff..].iter().any(|e|
                    matches!(&e.change, Change::Saved(r) if r.order.is_some_and(|o| o < order)));
            }
            return true;
        }
        if !foreground {
            return false;
        }
        match &self.entries[cutoff - 1].change {
            Change::Results { outcomes, .. } => outcomes
                .iter()
                .all(|o| matches!(o, Outcome::Continue | Outcome::Final)),
            Change::Resolved { .. } => !matches!(
                self.entries[cutoff].change,
                Change::Resolved { .. } | Change::Question { .. }
            ),
            _ => false,
        }
    }

    pub fn live_head(&self) -> Option<&Entry> {
        let Change::Summary {
            live_head: Some(id),
            ..
        } = &self.compaction()?.change
        else {
            return None;
        };
        self.entries[..self.through()]
            .iter()
            .rev()
            .find(|e| &e.id == id)
    }

    /// The snapshot for an unfinished turn is the generation at its input,
    /// even if that run already published a foreground summary.
    pub fn snapshot_marker(&self) -> &str {
        let end = if self.prefix.is_some() {
            self.entries
                .iter()
                .rposition(|e| matches!(e.change, Change::User { .. }))
                .unwrap_or_default()
        } else {
            self.entries.len()
        };
        self.entries[..end]
            .iter()
            .rev()
            // Imported history owns the initial workspace.v1 document,
            // including its public ADK compaction marker.
            .find(|e| matches!(e.change, Change::Summary { .. }))
            .map_or("", |e| e.id.0.as_str())
    }
    pub fn saved_snapshot(&self, source: SnapshotSource) -> bool {
        self.entries[self.through()..].iter().take_while(|e|matches!(e.change,Change::Saved(_)))
            .any(|e|matches!(&e.change, Change::Saved(r) if r.order.is_some()&&r.snapshot==Some(source)))
    }
    pub(crate) fn summary_facts(&self, through: usize, head: Option<&MessageId>) -> Vec<Fact> {
        let entries = Session::effective(&self.entries()[self.native_start()..through])
            .filter(|e| Some(&e.id) != head);
        self.compaction()
            .filter(|e| matches!(e.change, Change::Summary { .. }))
            .into_iter()
            .chain(entries)
            .map(|e| Fact {
                id: e.id.clone(),
                revision: e.revision,
                branch: String::new(),
                isolation: self.scope().user.clone(),
                live: false,
            })
            .collect()
    }

    pub(crate) fn summary_cutoff(
        &self,
        retain_turns: usize,
        live_head: Option<&MessageId>,
    ) -> Option<usize> {
        let mut from_end = self
            .entries()
            .iter()
            .enumerate()
            .skip(self.through())
            .rev()
            .filter_map(|(i, e)| (e.original() && e.is_input()).then_some(i));
        let mut through = self.entries().len();
        for _ in 0..retain_turns {
            through = from_end.next()?;
        }
        if !self.compactable_range(through, live_head)
            || !self.compact_boundary(through, live_head.is_some())
        {
            return None;
        }

        Some(through)
    }
    pub(crate) fn summary_boundaries(&self, through: usize, foreground: bool) -> Vec<usize> {
        (self.through() + 1..through)
            .filter(|&i| self.compact_boundary(i, foreground))
            .collect()
    }
    pub(crate) fn has_idle_content(&self) -> bool {
        !(matches!(self.last().map(|e| &e.change), Some(Change::Summary { .. }))
            || self.entries()[self.through()..]
                .iter()
                .filter(|e| e.original())
                .take(2)
                .count()
                < 2)
    }
    pub(crate) fn checkpoint_messages(&self) -> Vec<Message> {
        match self.compaction().map(|e| &e.change) {
            Some(Change::Summary { message, .. }) => vec![message.clone()],
            Some(Change::Saved(_)) => Session::effective(self.entries())
                .filter_map(|e| {
                    let Change::Saved(r) = &e.change else {
                        return None;
                    };
                    r.checkpoint.as_ref()?;
                    r.projected.as_ref().or(r.message.as_ref()).cloned()
                })
                .collect(),
            _ => vec![],
        }
    }
}
