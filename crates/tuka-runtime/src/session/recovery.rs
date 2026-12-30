//! Recovery facts depend only on committed entries. The active Engine may
//! still be executing calls which would need review after a crash.
use super::*;

#[derive(Default)]
struct BatchFacts {
    questions: Vec<Call>,
    uncertain: Vec<Call>,
    finished: bool,
}

impl BatchFacts {
    // A missing receipt and a recorded interruption both leave the
    // external effect unknown. Only a returned question can be deferred.
    fn read<'a>(calls: impl Iterator<Item = &'a Call>, outcomes: &[Outcome]) -> Self {
        let mut facts = Self::default();
        for (i, call) in calls.enumerate() {
            match outcomes.get(i) {
                Some(Outcome::Question) => facts.questions.push(call.clone()),
                Some(Outcome::Interrupted) | None => facts.uncertain.push(call.clone()),
                Some(Outcome::Final) => facts.finished = true,
                Some(Outcome::Continue) => (),
            }
        }
        facts
    }

    fn recovery(self, cursor: Cursor, deferred: &mut Vec<Call>) -> Recovery {
        if !self.uncertain.is_empty() {
            *deferred = self.questions;
            Recovery::Review(Pending {
                cursor,
                calls: self.uncertain,
            })
        } else if !self.questions.is_empty() {
            Recovery::Waiting(Pending {
                cursor,
                calls: self.questions,
            })
        } else if self.finished {
            Recovery::Complete
        } else {
            Recovery::Generate(cursor)
        }
    }
}

impl Entry {
    /// Only for the proven predecessor of a review receipt. A bare Model
    /// records no known questions, even if an interactive tool was requested.
    pub fn has_deferred_question_after_review(&self) -> bool {
        matches!(&self.change, Change::Results { outcomes, .. }
            if outcomes.contains(&Outcome::Question))
    }
}

impl Session {
    pub(super) fn accept(&mut self, entry: Entry) {
        let cursor = entry.cursor();
        if entry.checkpoint() {
            self.summary = Some(self.entries.len());
        }
        self.recovery = match &entry.change {
            Change::Saved(record) => match &record.waiting {
                Some(wait) => Recovery::Waiting(Pending {
                    cursor,
                    calls: vec![wait.call.clone()],
                }),
                None => Recovery::Complete,
            },
            Change::User {
                prefix,
                declarations,
                ..
            } => {
                self.declarations = Some(declarations.clone());
                self.prefix = Some(prefix.clone());
                Recovery::Generate(cursor)
            }
            Change::Model { finish, .. } => {
                let calls: Vec<_> = entry.calls().cloned().collect();
                if !calls.is_empty() {
                    Recovery::Review(Pending { cursor, calls })
                } else if matches!(finish, Finish::Answer | Finish::Interrupted) {
                    Recovery::Complete
                } else {
                    Recovery::Generate(cursor)
                }
            }
            Change::Results { outcomes, .. } => {
                let model = self
                    .entries
                    .last()
                    .expect("validated results follow a model");
                BatchFacts::read(model.calls(), outcomes).recovery(cursor, &mut self.deferred)
            }
            Change::Question { .. } => {
                let Recovery::Waiting(p) = &self.recovery else {
                    unreachable!()
                };
                Recovery::Waiting(Pending {
                    cursor,
                    calls: p.calls.clone(),
                })
            }
            Change::Resolved {
                kind_of_reply: ReplyKind::Cancelled,
                ..
            } => Recovery::Complete,
            Change::Resolved { message, .. } => {
                if let Recovery::Waiting(pending) = &self.recovery
                    && pending.calls.len() > message.blocks.len()
                    && let Content::Result(answer) = &message.blocks[0].content
                {
                    self.deferred
                        .extend(pending.calls.iter().filter(|c| c.id != answer.id).cloned());
                }
                if self.deferred.is_empty() {
                    Recovery::Generate(cursor)
                } else {
                    Recovery::Waiting(Pending {
                        cursor,
                        calls: std::mem::take(&mut self.deferred),
                    })
                }
            }
            Change::Summary { live_head, .. } => {
                if live_head.is_some() {
                    Recovery::Generate(cursor)
                } else {
                    self.prefix = None;
                    Recovery::Complete
                }
            }
        };
        // Finish the live turn with its original frozen workspace. Only a
        // subsequent turn may refresh the snapshot after foreground compaction.
        if matches!(self.recovery, Recovery::Complete)
            && self
                .summary
                .is_some_and(|i| self.entries.get(i).is_some_and(|e| e.run == entry.run))
        {
            self.prefix = None;
        }
        // Advance the workspace only when the frozen prefix is released.
        // A fork can inherit a live summary without ever seeing its owner's
        // final answer. Neither a child input nor a steer releases that prefix.
        if self.prefix.is_none() {
            self.workspace_summary = self.summary;
        }
        let pos = self.entries.len();
        if entry.is_input() {
            self.runs.insert(entry.run.clone(), pos);
        } else {
            self.runs.entry(entry.run.clone()).or_insert(pos);
        }
        self.ids.insert(entry.id.0.clone(), pos);
        if entry.inherited_from.is_some() {
            self.inherited = pos + 1;
            self.context_records.clear();
        } else if matches!(&entry.change, Change::Results { .. })
            || matches!(&entry.change,Change::Model{context,..} if !context.is_empty())
        {
            self.context_records.push(pos);
        }
        self.entries.push(entry);
    }

    pub fn open(scope: Scope, journal: Arc<dyn Journal>) -> Result<Self> {
        scope.validate()?;
        let entries = journal.read(&scope)?;
        let mut session = Self::restore(scope, entries)?;
        session.journal = Some(journal);
        Ok(session)
    }
    pub fn restore(scope: Scope, entries: Vec<Entry>) -> Result<Self> {
        let mut session = Self::new(scope)?;
        session.ids.reserve(entries.len());
        session.entries.reserve(entries.len());
        for entry in entries {
            session.check(&entry)?;
            let inherited = entry.inherited_from.as_ref();
            if let Some(parent) = inherited {
                if parent.trim().is_empty()
                    || parent.contains('\0')
                    || parent == &session.scope.session
                    || session.inherited != 0
                {
                    return Err(Error::Conflict);
                }
                session.accept(entry);
                if session.unresolved() {
                    return Err(Error::Unresolved);
                }
                session.recovery = Recovery::Complete;
            } else {
                session.accept(entry);
            }
        }
        Ok(session)
    }
    /// Copy only closed effects. A user message or a completed tool batch
    /// may predate the parent's next model step. A fork never owns that step.
    pub fn fork(&self, id: &str) -> Result<Self> {
        if id == self.scope.session || self.inherited != 0 {
            return Err(Error::Conflict);
        }
        let mut scope = self.scope.clone();
        scope.session = id.to_string();
        let end = match self.recovery()? {
            Recovery::Review(_) | Recovery::Waiting(_) => self
                .entries
                .iter()
                .rposition(|e| {
                    matches!(e.change, Change::Model { .. } | Change::Saved(_))
                        && e.calls().next().is_some()
                })
                .ok_or(Error::Conflict)?,
            _ => self.entries.len(),
        };
        let mut inherited = self.entries[..end].to_vec();
        for e in &mut inherited {
            e.scope = scope.clone();
        }
        if let Some(last) = inherited.last_mut() {
            last.inherited_from = Some(self.scope.session.clone())
        }
        Self::restore(scope, inherited)
    }
    pub fn recovery(&self) -> Result<&Recovery> {
        if self.stale {
            Err(Error::Conflict)
        } else {
            Ok(&self.recovery)
        }
    }
    pub fn unresolved(&self) -> bool {
        self.stale || matches!(self.recovery, Recovery::Review(_) | Recovery::Waiting(_))
    }
}
