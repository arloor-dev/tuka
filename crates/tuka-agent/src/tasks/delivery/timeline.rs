//! Read-only facts from committed history. They say nothing about whether a
//! worker is still running, claimed or expired. Check that on the live book.
use super::*;
use std::borrow::Cow;

struct Start<'a> {
    task: Cow<'a, str>,
    run: &'a RunId,
    tool: &'a str,
    position: usize,
}

#[derive(Default)]
struct Update<'a> {
    delivered: Option<usize>,
    checkpoint: Option<&'a str>,
    reminded: Option<&'a str>,
}

pub(super) struct Delivery<'a> {
    pub receipt: usize,
    pub delivered: Option<usize>,
    pub checkpoint: &'a str,
    pub reminded: &'a str,
}

#[derive(Default)]
pub(super) struct Timeline<'a> {
    starts: HashMap<(&'a MessageId, &'a CallId), Start<'a>>,
    updates: HashMap<Cow<'a, str>, Update<'a>>,
}

impl<'a> Timeline<'a> {
    pub(super) fn read(session: &'a Session, anchors: &HashSet<usize>) -> Result<Self> {
        let mut facts = Self::default();
        let events = session.context_records();
        #[cfg(test)]
        tests::scanned(events.len());
        for (position, e) in events {
            match &e.change {
                Change::Model { context, .. } => {
                    for meta in context.iter().filter_map(DeliveryRef::read) {
                        for id in meta.tasks() {
                            facts
                                .updates
                                .entry(Cow::Borrowed(id))
                                .or_default()
                                .checkpoint = Some(meta.checkpoint());
                        }
                        for id in meta.terminal() {
                            facts
                                .updates
                                .entry(Cow::Borrowed(id))
                                .or_default()
                                .delivered = Some(position);
                        }
                        for id in meta.reminded() {
                            facts.updates.entry(Cow::Borrowed(id)).or_default().reminded =
                                Some(meta.reminded_input());
                        }
                    }
                }
                Change::Results { message, .. } => {
                    // Validation binds each Results to the immediately preceding
                    // model and checks the identity and order of each call.
                    let anchor = &session.entries()[position - 1].id;
                    let creator = anchors.contains(&(position - 1));
                    for block in &message.blocks {
                        let Content::Result(out) = &block.content else {
                            continue;
                        };
                        if out.aborted
                            || (out.name != "await_task"
                                && (!creator
                                    || tuka_store::task_contract::is_external(&out.name).is_none()))
                        {
                            continue;
                        }
                        #[cfg(test)]
                        tests::parsed();
                        if out.name == "await_task" {
                            let body: Value =
                                serde_json::from_str(&out.body).map_err(|_| Error::Storage)?;
                            for id in AwaitReceipt::read(&body).results() {
                                facts
                                    .updates
                                    .entry(Cow::Owned(id.into()))
                                    .or_default()
                                    .delivered = Some(position);
                            }
                        } else if let Some(start) =
                            TaskStartReceipt::decode(&out.body).map_err(|_| Error::Storage)?
                        {
                            facts.starts.insert(
                                (anchor, &out.id),
                                Start {
                                    task: start.task_id,
                                    tool: &out.name,
                                    run: &e.run,
                                    position,
                                },
                            );
                        }
                    }
                }
                _ => (),
            }
        }
        Ok(facts)
    }

    pub(super) fn delivery<'b>(&'b self, session: &Session, job: &'b Job) -> Option<Delivery<'b>> {
        let id = job.view.task_id.0.as_str();
        let creator = &job.creator;
        let start = self
            .starts
            .get(&(&creator.anchor, &creator.call))
            .filter(|s| s.task == id && s.run == &creator.run && s.tool == job.view.tool);
        let saved = job.saved.as_ref();
        let update = self.updates.get(id);
        Some(Delivery {
            receipt: start
                .map(|s| s.position)
                .or_else(|| session.event_position(&saved?.receipt))?,
            delivered: update
                .and_then(|u| u.delivered)
                .or_else(|| session.event_position(&saved?.ack)),
            checkpoint: update
                .and_then(|u| u.checkpoint)
                .or_else(|| saved.map(|s| s.checkpoint.as_str()))
                .unwrap_or_default(),
            reminded: update
                .and_then(|u| u.reminded)
                .or_else(|| saved.map(|s| s.reminded.as_str()))
                .unwrap_or_default(),
        })
    }
}
