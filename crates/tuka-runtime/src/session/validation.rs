//! Validate against the current immutable tip before the journal CAS.
use super::*;
impl Session {
    pub(super) fn check(&self, next: &Entry) -> Result<()> {
        if self.stale
            || next.scope != self.scope
            || next.revision != self.revision() + 1
            || self.ids.contains_key(&next.id.0)
        {
            return Err(Error::Conflict);
        }
        next.id.validate()?;
        next.run.validate()?;
        if let Some(message) = next.message() {
            message.validate()?;
        }
        let last = self.last();
        let same_run = last.is_some_and(|e| e.run == next.run);
        match &next.change {
            Change::Saved(record) => {
                if last.is_some_and(|e| !matches!(e.change, Change::Saved(_))) {
                    return Err(Error::Conflict);
                }
                if let Some(wait) = &record.waiting {
                    wait.request.validate()?;
                    if wait.call.name != "ask_user"
                        || !self.entries.iter().rev().any(|e| {
                            e.run == next.run
                                && e.id == wait.original
                                && e.calls().any(|c| c == &wait.call)
                        })
                    {
                        return Err(Error::Conflict);
                    }
                }
                if let Some(m) = &record.projected {
                    m.validate()?
                }
            }
            Change::User {
                message,
                prefix,
                frozen,
                declarations,
                snapshots,
                origin,
                ..
            } => {
                validate_user(message)?;
                if origin.steered {
                    let mut prior = self.origin(&next.run).ok_or(Error::Conflict)?;
                    prior.steered = true;
                    if !same_run
                        || &prior != origin
                        || !snapshots.is_empty()
                        // validate_user already restricts blocks to text and media.
                        // Steering only accepts saved references, never inline data.
                        || message.blocks.iter().any(|b| {
                            matches!(&b.content, Content::Media(m) if !m.uri.starts_with("tuka-media://") || !m.bytes.is_empty())
                        })
                    {
                        return Err(Error::Conflict);
                    }
                }
                // Per-input snapshots (e.g. a fork boundary or first authorized
                // MCP discovery) are append-only. Frozen declarations and
                // system messages are still checked by their fingerprints.
                for s in snapshots {
                    validate_user(&s.message)?;
                }
                if self.unresolved() {
                    return Err(Error::Unresolved);
                }
                if let Some(PrefixSnapshot::V1(p)) = frozen
                    && (p.fingerprint()? != *prefix || p.declarations_hash()? != *declarations)
                {
                    return Err(Error::Conflict);
                }
                if prefix.is_empty()
                    || declarations.is_empty()
                    || self.declarations().is_some_and(|d| d != declarations)
                    || self.has_run(&next.run) != origin.steered
                    || self.prefix().is_some_and(|p| p != prefix)
                {
                    return Err(Error::Conflict);
                }
            }
            Change::Model {
                message,
                context,
                finish,
                ..
            } => {
                for note in context {
                    note.validate()?;
                }
                if !same_run
                    || !matches!(self.recovery, Recovery::Generate(_))
                    || message.role != Role::Assistant
                    || (*finish == Finish::Answer && message.blocks.is_empty())
                    || message.blocks.iter().any(|b| {
                        matches!(b.content, Content::Result(_) | Content::HistoricalResult(_))
                    })
                {
                    return Err(Error::Conflict);
                }
                let mut ids = HashSet::new();
                for call in next.calls() {
                    if *finish != Finish::Answer || !ids.insert(&call.id) {
                        return Err(Error::Protocol);
                    }
                }
            }
            Change::Results {
                message,
                outcomes,
                edits,
            } => {
                let model = last
                    .filter(|e| matches!(e.change, Change::Model { .. }))
                    .ok_or(Error::Conflict)?;
                if !same_run || message.blocks.len() != outcomes.len() {
                    return Err(Error::Conflict);
                }
                validate_outputs(message, model.calls(), Some(outcomes))?;
                // Receipts must be an ordered subsequence of this result batch.
                let mut outputs = message.blocks.iter();
                for edit in edits {
                    if edit.files.is_empty()
                        || edit
                            .files
                            .iter()
                            .any(|f| f.path.is_empty() || (f.before.is_none() && f.after.is_none()))
                        || !outputs.any(
                            |b| matches!(&b.content,Content::Result(o) if o.id == edit.call_id),
                        )
                    {
                        return Err(Error::Conflict);
                    }
                }
            }
            Change::Question { calls } => {
                let Recovery::Waiting(pending) = &self.recovery else {
                    return Err(Error::Conflict);
                };
                if !same_run
                    || !matches!(last.map(|e| &e.change), Some(Change::Results { .. }))
                    || pending.calls.iter().map(|c| &c.id).ne(calls)
                {
                    return Err(Error::Conflict);
                }
            }
            Change::Resolved {
                target,
                kind_of_reply,
                message,
            } => {
                let pending = match (kind_of_reply, &self.recovery) {
                    (ReplyKind::Review, Recovery::Review(p))
                    | (ReplyKind::Answer | ReplyKind::Cancelled, Recovery::Waiting(p)) => p,
                    _ => return Err(Error::Unresolved),
                };
                if !same_run || &pending.cursor.target != target {
                    return Err(Error::Conflict);
                }
                if *kind_of_reply == ReplyKind::Answer && message.blocks.len() == 1 {
                    let Content::Result(output) = &message.blocks[0].content else {
                        return Err(Error::Conflict);
                    };
                    let call = pending
                        .calls
                        .iter()
                        .find(|c| c.id == output.id)
                        .ok_or(Error::Conflict)?;
                    validate_outputs(message, std::iter::once(call), None)?;
                } else {
                    validate_outputs(message, pending.calls.iter(), None)?;
                }
            }
            Change::Summary {
                through,
                message,
                live_head,
                idle,
                ..
            } => {
                if idle.is_some_and(|record| {
                    live_head.is_some() || !record.useful() || *through != self.revision()
                }) {
                    return Err(Error::Conflict);
                }
                // Old Rust builds could append a redundant summary over a
                // fully covered ADK window. Validate its original physical
                // fence on replay. New plans require effective content.
                if self.unresolved()
                    || *through <= self.native_start() as u64
                    || *through > self.revision()
                {
                    return Err(Error::Conflict);
                }
                validate_user(message)?;
                let cutoff = *through as usize;
                if let Some(id) = live_head {
                    if !same_run
                        || !self.compact_boundary(cutoff, true)
                        || !matches!(self.recovery, Recovery::Generate(_))
                        || !self
                            .entries
                            .iter()
                            .rev()
                            .take_while(|e| e.run == next.run)
                            .find(|e| matches!(e.change, Change::User { .. }))
                            .is_some_and(|head| &head.id == id)
                        || !self.entries[self.native_start()..cutoff]
                            .iter()
                            .any(|e| e.id != *id && !matches!(e.change, Change::Summary { .. }))
                    {
                        return Err(Error::Conflict);
                    }
                    return Ok(());
                }
                if self.has_run(&next.run)
                    || (idle.is_some() && !matches!(self.recovery, Recovery::Complete))
                {
                    return Err(Error::Conflict);
                }
                if !self.compact_boundary(cutoff, false) {
                    return Err(Error::Conflict);
                }
                if self.live_head().is_none()
                    && !self.entries[self.native_start()..cutoff]
                        .iter()
                        .any(Entry::is_input)
                {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(())
    }
}
fn validate_outputs<'a>(
    message: &Message,
    mut calls: impl Iterator<Item = &'a Call>,
    outcomes: Option<&[Outcome]>,
) -> Result<()> {
    if message.role != Role::Tool || message.blocks.is_empty() {
        return Err(Error::Conflict);
    }
    for (i, block) in message.blocks.iter().enumerate() {
        let Content::Result(o) = &block.content else {
            return Err(Error::Conflict);
        };
        if block.replay.is_some()
            || !calls
                .next()
                .is_some_and(|c| c.id == o.id && c.name == o.name)
            || o.aborted != outcomes.is_some_and(|v| v[i] == Outcome::Interrupted)
            || serde_json::from_str::<serde_json::Value>(&o.body).is_err()
        {
            return Err(Error::Conflict);
        }
    }
    if calls.next().is_some() && !outcomes.is_some_and(|v| v.contains(&Outcome::Interrupted)) {
        return Err(Error::Unresolved);
    }
    Ok(())
}
