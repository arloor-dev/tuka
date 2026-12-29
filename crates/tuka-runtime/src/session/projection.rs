//! Materialize a temporary model view. Never patch a journal message in place.
use super::*;
impl Session {
    /// Saved records can be reordered, hidden or covered by overlapping
    /// windows. The model projection and the compaction fence use one order.
    pub(super) fn effective(entries: &[Entry]) -> impl Iterator<Item = &Entry> {
        let saved = entries.partition_point(|e| matches!(e.change, Change::Saved(_)));
        let mut ordered = entries[..saved]
            .iter()
            .filter_map(|e| {
                let Change::Saved(r) = &e.change else {
                    return None;
                };
                Some((r.order?, e))
            })
            .collect::<Vec<_>>();
        ordered.sort_by_key(|(order, _)| *order);
        ordered.into_iter().map(|(_, e)| e).chain(
            entries[saved..]
                .iter()
                .filter(|e| !matches!(e.change, Change::Summary { .. })),
        )
    }

    pub fn history(&self, route: &Route) -> Result<Vec<Message>> {
        let mut view = self.project(route, self.entries.len())?;
        self.hydrate(&mut view)?;
        Ok(view)
    }

    pub(crate) fn project(&self, route: &Route, end: usize) -> Result<Vec<Message>> {
        let mut history = Vec::new();
        if let Some(Entry {
            change: Change::Summary { message, .. },
            ..
        }) = self.compaction()
        {
            history.push(message.clone());
            if let Some(head) = self.live_head() {
                history.push(head.message().ok_or(Error::Conflict)?.clone());
            }
        }
        self.project_range(route, self.native_start(), end, history)
    }

    pub(crate) fn project_range(
        &self,
        route: &Route,
        start: usize,
        end: usize,
        mut history: Vec<Message>,
    ) -> Result<Vec<Message>> {
        for e in Self::effective(self.entries.get(start..end).ok_or(Error::Conflict)?) {
            match &e.change {
                Change::User {
                    snapshots, message, ..
                } => {
                    history.extend(snapshots.iter().map(|s| s.message.clone()));
                    history.push(message.clone());
                }
                Change::Model {
                    context, message, ..
                } => {
                    history.extend(context.iter().map(|item| item.message.clone()));
                    history.push(message.clone());
                }
                Change::Saved(r) => {
                    if let Some(m) = r.projected.as_ref().or(r.message.as_ref()) {
                        history.push(m.clone())
                    }
                }
                Change::Question { .. } | Change::Summary { .. } => (),
                Change::Resolved { message, .. } => {
                    // A waiting batch was never sent to the model. Materialize
                    // its final results once, in the model's original order.
                    if let Some(last) = history.last_mut().filter(|m| m.role == Role::Tool) {
                        for b in &message.blocks {
                            let Content::Result(reply) = &b.content else {
                                return Err(Error::Conflict);
                            };
                            if let Some(slot) = last
                                .blocks
                                .iter_mut()
                                .find(|o| matches!(&o.content,Content::Result(r) if r.id==reply.id))
                            {
                                *slot = b.clone();
                            } else {
                                last.blocks.push(b.clone());
                            }
                        }
                    } else {
                        history.push(message.clone());
                    }
                }
                _ => history.push(e.message().ok_or(Error::Conflict)?.clone()),
            }
        }
        Ok(replay_owned(
            history,
            &route.provider,
            route.replay_policy(),
        )?)
    }

    /// Hooks inspect stable references. Only the provider projection needs
    /// bytes, and a prefix may fit even when the full conversation does not.
    pub(crate) fn hydrate(&self, view: &mut [Message]) -> Result<()> {
        let mut remaining = self
            .journal
            .as_ref()
            .map_or(0, |store| store.media_budget());
        for message in view {
            if message.role != Role::User {
                continue;
            }
            for b in &mut message.blocks {
                if let Content::Media(m) = &mut b.content
                    && m.uri.starts_with("tuka-media://")
                {
                    if !m.bytes.is_empty() {
                        return Err(Error::Conflict);
                    }
                    m.bytes = self.journal.as_ref().ok_or(Error::Storage)?.resolve_media(
                        &self.scope,
                        m,
                        remaining,
                    )?;
                    remaining = remaining
                        .checked_sub(m.bytes.len())
                        .ok_or(Error::ContextLimit)?;
                }
            }
        }
        Ok(())
    }
}
