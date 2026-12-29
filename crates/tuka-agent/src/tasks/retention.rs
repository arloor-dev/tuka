//! Task details are a bounded cache. Session journals (including children)
//! and the model's immutable history have a separate, explicit lifetime.
use super::*;
use tuka_store::queue::Queue;

const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;
const USER_BYTES: usize = 32 << 20;

struct Item {
    id: TaskId,
    at: u64,
    bytes: usize,
    background: bool,
    expired: bool,
    unread: bool,
}

struct Inventory {
    revision: u64,
    items: Vec<Item>,
}

#[derive(Default)]
pub struct Retention {
    inventory: HashMap<Scope, Inventory>,
}

pub struct Eviction {
    scope: Scope,
    revision: u64,
    ids: HashMap<TaskId, bool>,
}

impl Inventory {
    fn read(scope: &Scope, documents: &dyn Documents) -> Result<Self> {
        let doc = documents.get(scope, KEY)?.ok_or(Error::Conflict)?;
        let state = State::restore(scope, &doc.body)?;
        Self::from_state(state, doc.revision)
    }
    fn from_state(state: State, revision: u64) -> Result<Self> {
        let mut items = vec![];
        for (id, job) in state.jobs {
            let Some(at) = job.view.finished_at else {
                continue;
            };
            if job.claim.is_some() {
                continue;
            }
            let bytes = if job.view.output_expired {
                0
            } else {
                serde_json::to_vec(&(&job.result, &job.client_report, &job.binary))
                    .map_err(|_| Error::Storage)?
                    .len()
                    + job.view.summary.len()
            };
            items.push(Item {
                id,
                at,
                bytes,
                background: job.background,
                expired: job.view.output_expired,
                unread: job.background && !job.consumed,
            });
        }
        Ok(Self { revision, items })
    }
}

impl Retention {
    /// Only before admitting work. No profile creation or provider access.
    pub fn recover(queue: &Queue, store: &tuka_store::Store) -> Result<Self> {
        let mut this = Self::default();
        for scope in queue.task_owners()? {
            let history = store.task_history(&scope)?;
            let doc = store.get(&scope, KEY)?;
            let (mut state, revision) = match doc {
                Some(d) => (State::restore(&scope, &d.body)?, d.revision),
                None => (State::new(scope.clone()), 0),
            };
            if state.adopt(history)? {
                store.put(
                    &scope,
                    KEY,
                    revision,
                    &serde_json::to_vec(&state).map_err(|_| Error::Storage)?,
                )?;
            }
        }
        for (scope, _) in queue.document_revisions(KEY)? {
            let doc = store.get(&scope, KEY)?.ok_or(Error::Conflict)?;
            let mut state = State::restore(&scope, &doc.body)?;
            let mut rev = doc.revision;
            if state.jobs.values().any(|j| j.active() || j.claim.is_some()) {
                state.recover(&store.read(&scope)?)?;
                rev = store.put(
                    &scope,
                    KEY,
                    doc.revision,
                    &serde_json::to_vec(&state).map_err(|_| Error::Storage)?,
                )?;
            }
            this.inventory
                .insert(scope, Inventory::from_state(state, rev)?);
        }
        Ok(this)
    }
    pub fn plan(
        &mut self,
        queue: &Queue,
        store: &tuka_store::Store,
        now: u64,
    ) -> Result<Vec<Eviction>> {
        let owners = queue.document_revisions(KEY)?;
        let existing: HashSet<_> = owners.iter().map(|(s, _)| s).collect();
        self.inventory.retain(|scope, _| existing.contains(scope));
        for (scope, rev) in owners {
            if self
                .inventory
                .get(&scope)
                .is_some_and(|inv| inv.revision == rev)
            {
                continue;
            }
            match Inventory::read(&scope, store) {
                Ok(inv) => {
                    self.inventory.insert(scope, inv);
                }
                Err(Error::Conflict) => {
                    self.inventory.remove(&scope);
                }
                Err(e) => return Err(e),
            }
        }
        self.allocate(store, now, USER_BYTES)
    }
    fn allocate(
        &self,
        journal: &dyn Journal,
        now: u64,
        mut remaining: usize,
    ) -> Result<Vec<Eviction>> {
        let mut edits = HashMap::new();
        let mut items = vec![];
        let mut total = 0usize;
        for (owner, inv) in &self.inventory {
            for item in &inv.items {
                let age = now.saturating_sub(item.at);
                let remove = age > if item.background { 7 * DAY } else { HOUR };
                if remove || age > DAY && !item.expired {
                    edits
                        .entry(owner)
                        .or_insert_with(HashMap::new)
                        .insert(item.id.clone(), remove);
                } else if !item.expired {
                    items.push((owner, item));
                    total = total.saturating_add(item.bytes);
                }
            }
        }
        if total > remaining {
            // Only under pressure, inspect committed ACKs. A UI read is
            // never grounds to evict an unseen result ahead of a seen one.
            let mut seen = HashSet::new();
            let owners: HashSet<_> = items
                .iter()
                .filter(|(_, v)| v.unread)
                .map(|(s, _)| *s)
                .collect();
            for owner in owners {
                for e in journal.read(owner)? {
                    if let Change::Model { context, .. } = e.change {
                        for id in context
                            .iter()
                            .filter_map(DeliveryRef::read)
                            .flat_map(DeliveryRef::terminal)
                        {
                            seen.insert((owner, TaskId(id.to_owned())));
                        }
                    }
                }
            }
            items.sort_unstable_by(|(a, x), (b, y)| {
                let rank =
                    |owner, v: &Item| (v.unread && !seen.contains(&(owner, v.id.clone())), v.at);
                rank(b, y).cmp(&rank(a, x)).then_with(|| x.id.cmp(&y.id))
            });
            for (owner, item) in items {
                if let Some(left) = remaining.checked_sub(item.bytes) {
                    remaining = left
                } else {
                    edits
                        .entry(owner)
                        .or_default()
                        .insert(item.id.clone(), false);
                }
            }
        }
        Ok(edits
            .into_iter()
            .map(|(owner, ids)| Eviction {
                scope: owner.clone(),
                revision: self.inventory[owner].revision,
                ids,
            })
            .collect())
    }
}
impl Eviction {
    pub fn session(&self) -> &str {
        &self.scope.session
    }

    /// Caller serializes a profile replacement while publishing the CAS.
    /// A competing task commit or rollback invalidates this plan.
    pub fn apply(self, store: &dyn Documents, live: Option<&Tasks>) -> Result<()> {
        if let Some(tasks) = live {
            return tasks
                .shared
                .evict(&self.scope, self.revision, &self.ids, store);
        }
        let d = store.get(&self.scope, KEY)?.ok_or(Error::Conflict)?;
        if d.revision != self.revision {
            return Err(Error::Conflict);
        }
        let mut state = State::restore(&self.scope, &d.body)?;
        persist_expiration(&mut state, &self.ids, store, self.revision)?;
        Ok(())
    }
}

pub(super) fn persist_expiration(
    state: &mut State,
    ids: &HashMap<TaskId, bool>,
    store: &dyn Documents,
    revision: u64,
) -> Result<u64> {
    state.expire(ids)?;
    let body = serde_json::to_vec(state).map_err(|_| Error::Storage)?;
    store.put(&state.owner, KEY, revision, &body)
}
