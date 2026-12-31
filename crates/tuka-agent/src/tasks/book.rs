//! One session's live handles, persistence and notifications. No caller
//! holds this lock across an await or across the activity callback.
use super::*;
pub(super) struct Book {
    pub(super) state: State,
    revision: u64,
    unavailable: bool,
    tokens: HashMap<TaskId, CancellationToken>,
    pub(super) logs: HashMap<TaskId, CommandLogs>,
    pub(super) inline: HashMap<TaskId, (View, CommandLogs)>,
    images: HashMap<TaskId, Vec<Selected>>,
    ready: Vec<(RunId, Selected)>,
    closed: bool,
}
/// Transient child activity. Preview deltas never advance a task's revision
/// and are not persisted in its report.
pub struct ChildActivity<'a> {
    pub task: View,
    pub signal: &'a Signal<'a>,
    pub child_revision: u64,
    pub compaction: Option<Value>,
    pub screenshot: Option<Value>,
}
type ActivityHandler = dyn Fn(ChildActivity<'_>) + Send + Sync;

pub struct TaskBook {
    pub(super) scope: Scope,
    book: Mutex<Book>,
    records: Option<Arc<dyn Documents>>,
    changed: watch::Sender<u64>,
    activity: OnceLock<Box<ActivityHandler>>,
}
impl TaskBook {
    pub(super) fn read<T>(&self, f: impl FnOnce(&Book) -> Result<T>) -> Result<T> {
        #[cfg(test)]
        let started = std::time::Instant::now();
        let book = self.book.lock().map_err(|_| Error::Storage)?;
        #[cfg(test)]
        let _hold = tests::Hold::acquired(started);
        if book.unavailable {
            return Err(Error::Storage);
        }
        f(&book)
    }
    /// Keep state, persistence and notification ordered. Failure to commit
    /// disables this owner until it is explicitly reopened and reconciled.
    pub(super) fn edit<T>(&self, f: impl FnOnce(&mut Book) -> Result<T>) -> Result<T> {
        #[cfg(test)]
        let started = std::time::Instant::now();
        let mut b = self.book.lock().map_err(|_| Error::Storage)?;
        #[cfg(test)]
        let _hold = tests::Hold::acquired(started);
        if b.unavailable {
            return Err(Error::Storage);
        }
        let value = f(&mut b)?;
        let committed = if let Some(documents) = &self.records {
            #[cfg(test)]
            let serializing = std::time::Instant::now();
            serde_json::to_vec(&b.state)
                .map_err(|_| Error::Storage)
                .and_then(|body| {
                    #[cfg(test)]
                    tests::serialized(serializing, body.len());
                    documents.put(&self.scope, KEY, b.revision, &body)
                })
        } else {
            Ok(b.revision + 1)
        };
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
        match committed {
            Ok(rev) => {
                b.revision = rev;
                Ok(value)
            }
            Err(e) => {
                b.unavailable = true;
                for token in b.tokens.values() {
                    token.cancel();
                }
                Err(e)
            }
        }
    }
}
impl Hook for TaskBook {
    fn observe(&self, ctx: &RunContext<'_>, signal: &Signal<'_>) {
        if ctx.scope.user != self.scope.user || ctx.scope.app != ctx.scope.agent {
            return;
        }
        let id = TaskId(ctx.scope.session.clone());
        let Ok(mut b) = self.book.lock() else { return };
        let Some(job) = b.state.jobs.get_mut(&id).filter(|j| j.active()) else {
            return;
        };
        if child_name(&job.view.tool) != Some(ctx.scope.agent.as_str()) {
            return;
        }
        let (changed, screenshot) = match signal {
            Signal::ToolFinished(output, _) => {
                let Some(progress) = job.finish_screenshot(output) else {
                    return;
                };
                (true, Some(progress))
            }
            _ => {
                let Some(changed) = job.progress(ctx, signal) else {
                    return;
                };
                (changed, None)
            }
        };
        if changed {
            job.view.revision += 1;
            self.changed.send_modify(|n| *n = n.wrapping_add(1));
        }
        if let Some(publish) = self.activity.get() {
            let activity = ChildActivity {
                task: job.view.clone(),
                child_revision: job.child_revision,
                screenshot,
                signal,
                compaction: job
                    .client_report
                    .as_ref()
                    .and_then(|c| c.get("compaction"))
                    .cloned(),
            };
            drop(b);
            publish(activity);
        }
    }
}

impl TaskBook {
    pub fn on_activity(
        &self,
        publish: impl Fn(ChildActivity<'_>) + Send + Sync + 'static,
    ) -> Result<()> {
        self.activity
            .set(Box::new(publish))
            .map_err(|_| Error::Conflict)
    }
    /// Reads never reconstruct executors or restart a persisted task.
    pub fn snapshot(scope: &Scope, records: Arc<dyn Documents>) -> Result<Arc<Self>> {
        Self::load(scope.clone(), Some(records))
    }
    pub(super) fn load(scope: Scope, records: Option<Arc<dyn Documents>>) -> Result<Arc<Self>> {
        let (state, revision) = match records
            .as_ref()
            .map(|d| d.get(&scope, KEY))
            .transpose()?
            .flatten()
        {
            Some(d) => (State::restore(&scope, &d.body)?, d.revision),
            None => (State::new(scope.clone()), 0),
        };
        let shared = Arc::new(Self {
            scope,
            book: Mutex::new(Book {
                state,
                revision,
                unavailable: false,
                tokens: HashMap::new(),
                logs: HashMap::new(),
                inline: HashMap::new(),
                images: HashMap::new(),
                ready: vec![],
                closed: false,
            }),
            records,
            changed: watch::channel(0).0,
            activity: OnceLock::new(),
        });
        Ok(shared)
    }
}
impl TaskBook {
    /// Prepare the task side of a leased history edit, without changing
    /// the in-memory book until the journal and task CAS have both committed.
    pub fn retirement(
        &self,
        entries: &[tuka_runtime::Entry],
    ) -> Result<Option<tuka_store::queue::Retirement>> {
        self.read(|b| {
            if !b.tokens.is_empty() || b.state.jobs.values().any(|j| j.active()) {
                return Err(Error::Conflict);
            }
            if b.revision == 0 {
                return Ok(None);
            }
            let runs = entries.iter().map(|e| &e.run).collect();
            let mut state = b.state.clone();
            let children = state.retain(&runs);
            let retained = serde_json::to_vec(&state).map_err(|_| Error::Storage)?;
            Ok(Some(tuka_store::queue::Retirement {
                name: KEY,
                revision: b.revision,
                retained,
                children,
            }))
        })
    }
    pub fn active(&self) -> Result<bool> {
        self.read(|b| Ok(!b.tokens.is_empty() || b.state.jobs.values().any(|j| j.active())))
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
    pub fn cancel(&self, id: &TaskId) -> Result<View> {
        self.edit(|b| {
            let job = b
                .state
                .jobs
                .get_mut(id)
                .filter(|j| j.background)
                .ok_or(Error::Denied)?;
            if let Some(token) = b.tokens.get(id)
                && job.active()
            {
                token.cancel();
                job.view.status = "cancelling".into();
                job.view.revision += 1;
            }
            Ok(job.view.clone())
        })
    }

    pub(super) fn can_rebind(&self, scope: &Scope, records: &Option<Arc<dyn Documents>>) -> bool {
        &self.scope == scope
            && matches!((&self.records,records),(Some(a),Some(b)) if Arc::ptr_eq(a,b))
    }
    pub(super) fn updates(&self) -> watch::Sender<u64> {
        self.changed.clone()
    }
    pub(super) fn release_handles(&self, id: &TaskId) {
        if let Ok(mut book) = self.book.lock() {
            book.tokens.remove(id);
            book.logs.remove(id);
            self.changed.send_modify(|n| *n = n.wrapping_add(1));
        }
    }
    pub(super) fn recover(&self, parent: &Session) -> Result<()> {
        let needs = self.read(|b| {
            Ok(b.state
                .jobs
                .values()
                .any(|j| j.active() || j.claim.is_some()))
        })?;
        if !needs {
            return Ok(());
        }
        self.edit(|b| b.state.recover(parent.entries()))
    }
    pub(super) async fn shutdown(&self) -> Result<()> {
        let mut updates = self.subscribe();
        {
            let mut book = self.book.lock().map_err(|_| Error::Storage)?;
            book.closed = true;
            for token in book.tokens.values() {
                token.cancel();
            }
        }
        while !self
            .book
            .lock()
            .map_err(|_| Error::Storage)?
            .tokens
            .is_empty()
        {
            updates.changed().await.map_err(|_| Error::Storage)?;
        }
        self.read(|_| Ok(()))
    }

    pub(super) fn claim(&self, ids: Vec<TaskId>, caller: Caller, expired: bool) -> Result<Value> {
        self.edit(|b| {
            let mut rows = vec![];
            let mut notices = vec![];
            for id in ids {
                let job = b.state.jobs.get_mut(&id).ok_or(Error::Conflict)?;
                rows.push(job.payload(&caller));
                if job.claim.as_ref() == Some(&caller) {
                    notices.push(job.notice().to_owned())
                }
            }
            Ok(AwaitReceipt::encode(rows, notices, expired))
        })
    }

    pub(super) fn acknowledge(&self, who: Caller) {
        if self
            .read(|b| {
                Ok(b.state
                    .jobs
                    .values()
                    .any(|j| j.claim.as_ref() == Some(&who)))
            })
            .unwrap_or(false)
        {
            let _ = self.edit(|b| {
                for (id, job) in &b.state.jobs {
                    if job.claim.as_ref() == Some(&who)
                        && let Some(images) = b.images.remove(id)
                    {
                        b.ready
                            .extend(images.into_iter().map(|img| (who.run.clone(), img)));
                    }
                }
                b.state.acknowledge(&who)
            });
        }
    }

    pub(super) fn request_images(
        &self,
        ctx: &RunContext<'_>,
        request: &Request<'_>,
    ) -> Result<Vec<tuka_runtime::message::Block>> {
        let mut book = self.book.lock().map_err(|_| Error::Storage)?;
        if book.unavailable {
            return Err(Error::Storage);
        }
        let mut blocks = vec![];
        for (_, image) in book
            .ready
            .drain(..)
            .filter(|(r, _)| r == ctx.run)
            .take(2usize.saturating_sub(request.temporary_images()))
        {
            blocks.push(Content::Text(image.header).into());
            blocks.push(Content::Media(image.media).into());
        }
        // Auto-delivered screenshots are ephemeral and become consumed only
        // by a committed model event. Failed attempts can offer them again.
        let capacity = 2usize.saturating_sub(request.temporary_images() + blocks.len() / 2);
        for image in request
            .context()
            .iter()
            .filter_map(DeliveryRef::read)
            .flat_map(DeliveryRef::terminal)
            .filter_map(|id| book.images.get(&TaskId(id.to_owned())))
            .flatten()
            .take(capacity)
        {
            blocks.push(Content::Text(image.header.clone()).into());
            blocks.push(Content::Media(image.media.clone()).into());
        }

        Ok(blocks)
    }
    pub(super) fn acknowledge_images(&self, context: &[tuka_runtime::ModelContext]) {
        if let Ok(mut b) = self.book.lock() {
            for id in context
                .iter()
                .filter_map(DeliveryRef::read)
                .flat_map(DeliveryRef::terminal)
            {
                b.images.remove(&TaskId(id.to_owned()));
            }
        }
    }
    pub(super) fn clear_ready(&self, run: &RunId) {
        if let Ok(mut book) = self.book.lock() {
            book.ready.retain(|(r, _)| r != run)
        }
    }
    pub(super) fn insert_inline(&self, view: View, logs: CommandLogs) -> Result<()> {
        {
            let mut b = self.book.lock().map_err(|_| Error::Storage)?;
            if b.closed
                || b.unavailable
                || b.inline.values().any(|(v, _)| {
                    v.invocation_id == view.invocation_id && v.call_id == view.call_id
                })
            {
                return Err(Error::Conflict);
            }
            b.inline.insert(view.task_id.clone(), (view, logs));
        }
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
        Ok(())
    }
    pub(super) fn remove_inline(&self, id: &TaskId) {
        if let Ok(mut b) = self.book.lock() {
            b.inline.remove(id);
        }
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }
    // Eviction uses a precomputed revision fence. Publish the replacement
    // only after the same CAS used by offline eviction has succeeded.
    pub(super) fn evict(
        &self,
        scope: &Scope,
        revision: u64,
        ids: &HashMap<TaskId, bool>,
        store: &dyn Documents,
    ) -> Result<()> {
        if &self.scope != scope {
            return Err(Error::Conflict);
        }
        let mut b = self.book.lock().map_err(|_| Error::Storage)?;
        if b.revision != revision || b.unavailable || b.tokens.keys().any(|id| ids.contains_key(id))
        {
            return Err(Error::Conflict);
        }
        let mut state = b.state.clone();
        b.revision = retention::persist_expiration(&mut state, ids, store, revision)?;
        b.state = state;
        b.images.retain(|id, _| !ids.contains_key(id));
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
        Ok(())
    }
}
impl Book {
    pub(super) fn track(&mut self, id: TaskId, token: CancellationToken) {
        self.tokens.insert(id, token);
    }
    pub(super) fn closed(&self) -> bool {
        self.closed
    }
    pub(super) fn keep_images(&mut self, id: TaskId, images: Vec<Selected>) {
        if self.images.len() >= 8
            && let Some(key) = self.images.keys().next().cloned()
        {
            self.images.remove(&key);
        }
        self.images.insert(id, images);
    }
}
