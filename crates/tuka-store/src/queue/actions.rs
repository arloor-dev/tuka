use super::*;

impl Queue {
    pub(super) fn find(&self, conn: &Connection, op: &str) -> Result<Option<(String, Receipt)>> {
        if self.store.files.is_some()
            && let Some(result) = self.client_receipt(conn, op)?
        {
            return Ok(Some(result));
        }
        let mut result = conn.query_row("SELECT fingerprint,session,item,run,state,revision FROM operations WHERE app=? AND user=? AND agent=? AND op=?",
            params![self.app,self.user,self.agent,op],|r|Ok((r.get(0)?,Receipt{operation_id:op.into(),session_id:r.get(1)?,item_id:r.get(2)?,run_id:r.get(3)?,state:r.get(4)?,revision:r.get(5)?}))).optional().map_err(database)?;
        // The standalone store has no public item table to join. In particular
        // a cancelled or blocked first input must not poll as preparing forever.
        if let Some((_, r)) = &mut result
            && r.state == "accepted"
            && let Some(id) = scope_id(conn, &self.scope(&r.session_id))?
            && let Some(lane) = load(conn, id)?
        {
            r.revision = lane.revision;
            let matches = |flight: &Flight| {
                flight.item.id == r.item_id || !r.run_id.is_empty() && flight.run.0 == r.run_id
            };
            r.state = if let Some(item) = lane.queue.iter().find(|i| i.id == r.item_id) {
                item.state.clone()
            } else if let Some(a) = lane.active.as_ref().filter(|a| matches(a)) {
                if a.event.is_some() {
                    "executing"
                } else {
                    "claimed"
                }
                .into()
            } else if lane.waiting.is_some_and(|w| matches(&w.flight)) {
                "waiting_for_user".into()
            } else if lane.last_error.is_some_and(|(run, _)| run.0 == r.run_id) {
                if lane.gate == "needs_review" {
                    "needs_review"
                } else {
                    "error"
                }
                .into()
            } else if !r.run_id.is_empty()
                && conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM journal WHERE scope=? AND run=?)",
                        params![id, r.run_id],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(database)?
            {
                "completed".into()
            } else {
                "cancelled".into()
            };
        }
        Ok(result)
    }
    pub fn lookup(&self, op: &str) -> Result<Option<Receipt>> {
        let conn = self.store.reader()?;
        Ok(self.find(&conn, op)?.map(|(_, r)| r))
    }
    pub(super) fn record(
        &self,
        tx: &Transaction<'_>,
        fingerprint: &str,
        at: u64,
        r: &Receipt,
    ) -> Result<()> {
        if self.store.files.is_some()
            && let Some(hash) = fingerprint
                .strip_prefix("client:")
                .or_else(|| (fingerprint == "cancelled").then_some(fingerprint))
        {
            tx.execute("INSERT INTO tuka_run_operations(app,user,namespace,op,digest,sid,item,run,result,issued) VALUES(?,?,'client',?,?,?,?,?,?,?)",
                params![self.app,self.user,r.operation_id,hash,r.session_id,r.item_id,r.run_id,r.state,at]).map_err(database)?;
        }
        tx.execute("INSERT INTO operations(app,user,agent,op,fingerprint,issued,session,item,run,state,revision) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
            params![self.app,self.user,self.agent,r.operation_id,fingerprint,at,r.session_id,r.item_id,r.run_id,r.state,r.revision]).map_err(database)?;
        Ok(())
    }
    /// Reserve the manual operation and its run in one transaction.
    /// A replay with no plan can only retrieve a matching old receipt.
    pub fn claim_compaction(
        &self,
        sid: &str,
        mut cmd: Command,
        run: Option<&RunId>,
    ) -> Result<(Receipt, Option<Flight>)> {
        cmd.action = "manual_compaction".into();
        let flight = run.cloned().map(Flight::manual);
        let (receipt, new) = self.apply(sid, cmd, None, flight.as_ref())?;
        Ok((receipt, flight.filter(|_| new)))
    }
    /// Explicitly continue the last safe model step. No tool dispatch or
    /// queue submission is reconstructed, including on operation retries.
    pub fn claim_resume(
        &self,
        sid: &str,
        mut cmd: Command,
        cursor: &tuka_runtime::Cursor,
        session: Option<&Session>,
    ) -> Result<(Receipt, Option<Flight>)> {
        if cursor.scope != self.scope(sid) {
            return Err(Error::Conflict);
        }
        cmd.action = "resume_turn".into();
        cmd.target_run_id = cursor.run.0.clone();
        cmd.target_event_id = cursor.target.0.clone();
        cmd.target_event_revision = cursor.revision;
        let flight = if let Some(session) = session {
            if !matches!(session.recovery()?, Recovery::Generate(tip) if cursor==tip) {
                return Err(Error::Conflict);
            }
            let event = session
                .entries()
                .iter()
                .rev()
                .find(|e| e.run == cursor.run && matches!(e.change, Change::User { .. }))
                .ok_or(Error::Conflict)?;
            Some(Flight {
                run: cursor.run.clone(),
                kind: "resume".into(),
                phase: "running".into(),
                event: Some(event.id.0.clone()),
                item: Item::default(),
            })
        } else {
            None
        };
        let (receipt, new) = self.apply(sid, cmd, None, flight.as_ref())?;
        Ok((receipt, flight.filter(|_| new)))
    }
    pub fn submit(&self, sid: &str, cmd: Command, input: Value) -> Result<Receipt> {
        if !matches!(cmd.action.as_str(), "submit" | "legacy")
            || !input.is_object()
            || serde_json::to_vec(&input).map_err(|_| Error::Input)?.len() > 128 << 10
        {
            return Err(Error::Input);
        }
        self.apply(sid, cmd, Some(input), None)
            .map(|(receipt, _)| receipt)
    }
    pub fn act(&self, sid: &str, cmd: Command) -> Result<Receipt> {
        if matches!(
            cmd.action.as_str(),
            "submit"
                | "legacy"
                | "manual_compaction"
                | "resume_turn"
                | "steer"
                | "convert_to_steer"
                | "cancel_question"
        ) {
            return Err(Error::Input);
        }
        self.apply(sid, cmd, None, None).map(|(receipt, _)| receipt)
    }
    /// Reserve before publishing ephemeral guidance. Retries must not enqueue twice.
    pub fn reserve(&self, sid: &str, cmd: Command) -> Result<(Receipt, bool)> {
        if !matches!(
            cmd.action.as_str(),
            "steer" | "convert_to_steer" | "cancel_question"
        ) {
            return Err(Error::Input);
        }
        self.apply(sid, cmd, None, None)
    }
    pub fn settle(&self, r: &Receipt, ok: bool) -> Result<Receipt> {
        self.store.write(|tx| {
            let (_, mut rec) = self.find(tx, &r.operation_id)?.ok_or(Error::Conflict)?;
            // Public receipts carry the live lane revision. A committed answer,
            // a concurrent submission or the worker itself may have advanced it.
            if rec.session_id != r.session_id || rec.run_id != r.run_id || rec.item_id != r.item_id {
                return Err(Error::Conflict);
            }
            if ok && r.state == "cancelling" && rec.state == "cancelled" {
                return Ok(rec);
            }
            if rec.state != r.state || !matches!(rec.state.as_str(), "steering" | "cancelling") {
                return Err(Error::Conflict);
            }
            let id = scope_id(tx, &self.scope(&r.session_id))?.ok_or(Error::Conflict)?;
            let mut lane = load(tx, id)?.ok_or(Error::Conflict)?;
            if !ok && rec.state == "cancelling"
                && let Some(w) = lane.waiting.as_mut()
                && w.flight.run.0 == rec.run_id && w.flight.phase == "stopping"
            {
                w.flight.phase = "running".into();
            }
            if rec.state == "steering" && !rec.item_id.is_empty() {
                let index = lane.queue.iter().position(|i| i.state == "converting" && i.id == rec.item_id)
                    .ok_or(Error::Conflict)?;
                if ok {
                    lane.remove_item(index);
                } else {
                    lane.queue[index].state = "queued".into();
                    lane.queue[index].version += 1;
                }
            }
            rec.state = match (ok, rec.state.as_str()) {
                (false, _) => "rejected",
                (true, "steering") => "steered",
                _ => "cancelled",
            }.into();
            save(tx, id, &mut lane)?;
            rec.revision = lane.revision;
            if self.store.files.is_some() {
                tx.execute(
                    "UPDATE tuka_run_operations SET result=?
                     WHERE app=? AND user=? AND namespace='client' AND op=?",
                    params![rec.state, self.app, self.user, rec.operation_id],
                ).map_err(database)?;
            }
            tx.execute(
                "UPDATE operations SET state=?,revision=? WHERE app=? AND user=? AND agent=? AND op=?",
                params![rec.state, rec.revision, self.app, self.user, self.agent, rec.operation_id],
            ).map_err(database)?;
            Ok(rec)
        })
    }
    fn apply(
        &self,
        sid: &str,
        cmd: Command,
        input: Option<Value>,
        scheduled: Option<&Flight>,
    ) -> Result<(Receipt, bool)> {
        self.store
            .write(|tx| self.apply_in(tx, sid, cmd, input, scheduled, ("", None)))
    }
    pub(super) fn apply_in(
        &self,
        tx: &Transaction<'_>,
        sid: &str,
        mut cmd: Command,
        input: Option<Value>,
        scheduled: Option<&Flight>,
        (origin, channel): (&str, Option<&channels::Route>),
    ) -> Result<(Receipt, bool)> {
        let native = cmd.fingerprint(sid, input.as_ref())?;
        let digest = if self.store.files.is_some()
            && origin.is_empty()
            && cmd.action != "legacy"
            && cmd.target_event_id.is_empty()
        {
            match &cmd.submission_digest {
                Some(key) if cmd.action == "submit" => key.clone(),
                _ => receipts::digest(sid, &cmd, input.as_ref())?,
            }
        } else {
            native.clone()
        };
        if let Some((d, r)) = self.find(tx, &cmd.operation_id)? {
            if d == digest || d == native || (d == "cancelled" && input.is_some()) {
                return Ok((r, false));
            }
            return Err(Error::Conflict);
        }
        let mut r = Receipt {
            operation_id: cmd.operation_id.clone(),
            session_id: sid.into(),
            item_id: cmd.item_id.clone(),
            run_id: String::new(),
            state: "ok".into(),
            revision: 0,
        };
        let cancelling = cmd.action == "cancel_operation";
        if cancelling {
            let target = &cmd.target_operation_id;
            if target.is_empty() || target.len() > 128 || target == &cmd.operation_id {
                return Err(Error::Input);
            }
            if let Some((_, receipt)) = self.find(tx, target)? {
                if receipt.item_id.is_empty() {
                    r.state = "already_terminal".into();
                    self.record(tx, &digest, cmd.issued_at, &r)?;
                    return Ok((r, true));
                }
                r.session_id = receipt.session_id;
                r.item_id = receipt.item_id;
                cmd.item_id = r.item_id.clone();
            } else {
                r.state = "cancelled".into();
                let tombstone = Receipt {
                    operation_id: target.clone(),
                    ..r.clone()
                };
                self.record(tx, "cancelled", cmd.issued_at, &tombstone)?;
                self.record(tx, &digest, cmd.issued_at, &r)?;
                return Ok((r, true));
            }
        }
        let new = r.session_id.is_empty() && input.is_some();
        if new {
            r.session_id = new_id();
        }
        let scope = self.scope(&r.session_id);
        let id = if new {
            ensure(tx, &scope)?
        } else {
            scope_id(tx, &scope)?.ok_or(Error::Input)?
        };
        let mut lane = load(tx, id)?.unwrap_or_else(|| Lane::empty(r.session_id.clone()));
        lane.expire();
        if lane.session != r.session_id || (!cancelling && lane.epoch != cmd.history_epoch) {
            return Err(Error::Conflict);
        }
        if matches!(cmd.action.as_str(), "manual_compaction" | "resume_turn") {
            let flight = scheduled.ok_or(Error::Conflict)?;
            flight.run.validate()?;
            if lane.running()
                || lane.gate != "ready"
                || cmd.expected_revision != 0 && cmd.expected_revision != lane.revision
            {
                return Err(Error::Conflict);
            }
            if cmd.action == "resume_turn" {
                let current:bool=tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM journal j JOIN scopes s ON s.id=j.scope AND s.revision=j.revision WHERE j.scope=? AND j.revision=? AND j.run=? AND j.event=?)",
                        params![id,cmd.target_event_revision,cmd.target_run_id,cmd.target_event_id],|r|r.get(0)).map_err(database)?;
                if !current {
                    return Err(Error::Conflict);
                }
                if lane.pending() == 0
                    && matches!(lane.pause.as_str(), "error" | "restart" | "stopped")
                {
                    lane.pause.clear()
                }
                lane.last_error = None;
            } else if lane.pending() != 0 && lane.pause.is_empty() {
                return Err(Error::Conflict);
            }
            r.run_id = flight.run.0.clone();
            r.item_id.clear();
            r.state = "started".into();
            lane.active = Some(flight.clone());
        } else if let Some(input) = input {
            self.bind_project(tx, id, new, &input)?;
            if new && !origin.is_empty() {
                tx.execute("INSERT INTO channel_sessions(scope) VALUES(?)", [id])
                    .map_err(database)?;
                tx.execute(
                    "INSERT INTO session_sources(scope,source) VALUES(?,?)",
                    params![id, origin],
                )
                .map_err(database)?;
            }
            if let Some(provider) = input.get("model") {
                let name = provider.as_str().ok_or(Error::Input)?;
                if !name.is_empty() {
                    if new {
                        tx.execute(
                            "INSERT INTO model_bindings(scope,connection) VALUES(?,?)",
                            params![id, name],
                        )
                        .map_err(database)?;
                    } else {
                        let bound: Option<String> = tx
                            .query_row(
                                "SELECT connection FROM model_bindings WHERE scope=?",
                                [id],
                                |r| r.get(0),
                            )
                            .optional()
                            .map_err(database)?;
                        if bound.as_deref().is_none_or(str::is_empty) {
                            tx.execute("INSERT INTO model_bindings(scope,connection) VALUES(?,?) ON CONFLICT(scope) DO UPDATE SET connection=excluded.connection",params![id,name]).map_err(database)?;
                        } else if bound.is_some_and(|old| old != name) {
                            return Err(Error::Conflict);
                        }
                    }
                }
            }
            if let Some(chat) = input.get("chatModel").filter(|v| !v.is_null()) {
                let model = chat["id"].as_str().ok_or(Error::Input)?;
                let thinking = chat["thinkingLevel"].as_str().ok_or(Error::Input)?;
                if new {
                    tx.execute(
                        "INSERT INTO chat_choices(scope,model,thinking) VALUES(?,?,?)",
                        params![id, model, thinking],
                    )
                    .map_err(database)?;
                }
            }
            // Never auto-resume a pre-existing queue. A previous failed
            // run without waiting items cannot strand all future turns.
            if !lane.running()
                && lane.pending() == 0
                && lane.gate == "ready"
                && matches!(lane.pause.as_str(), "error" | "restart" | "stopped")
            {
                lane.pause.clear();
            }
            if cmd.action == "legacy"
                && (lane.running()
                    || lane.pending() != 0
                    || lane.gate != "ready"
                    || !lane.pause.is_empty())
            {
                return Err(Error::Conflict);
            }
            if cmd.action == "legacy" {
                // Immediate SSE requests must never become FIFO work on
                // rejection or process recovery. Claim while the lane is idle.
                r.run_id = new_id();
                r.state = "started".into();
                lane.active = Some(Flight {
                    run: RunId(r.run_id.clone()),
                    kind: "legacy".into(),
                    phase: "claimed".into(),
                    event: None,
                    item: Item {
                        input,
                        mcp_authority: self.mcp_authority,
                        remote_lease: self.remote_lease,
                        ..Default::default()
                    },
                });
                save(tx, id, &mut lane)?;
                r.revision = lane.revision;
                return Ok((r, true));
            }
            let n:usize=tx.query_row("SELECT COALESCE(sum(l.pending),0) FROM lanes l JOIN scopes s ON s.id=l.scope WHERE s.app=? AND s.user=? AND s.agent=?",
                    params![self.app,self.user,self.agent],|r|r.get(0)).map_err(database)?;
            let queued_bytes: usize = if cmd.media_bytes == 0 {
                0
            } else if self.store.files.is_some() {
                tx.query_row("SELECT COALESCE(sum(media_bytes),0) FROM tuka_run_items WHERE app=? AND user=? AND state IN ('queued','editing','blocked','needs_review','converting')",
                    params![self.app,self.user],|r|r.get(0)).map_err(database)?
            } else {
                tx.query_row(
                    "SELECT COALESCE(sum(json_extract(i.value,'$.media_bytes')),0) FROM lanes l
                    JOIN scopes s ON l.scope=s.id, json_each(CAST(l.state AS TEXT),'$.queue') i
                    WHERE s.app=? AND s.user=? AND s.agent=? AND l.pending>0",
                    params![self.app, self.user, self.agent],
                    |r| r.get(0),
                )
                .map_err(database)?
            };
            if n >= 512
                || lane.pending() >= 64
                || queued_bytes.saturating_add(cmd.media_bytes) > MEDIA_BUDGET
            {
                return Err(tuka_runtime::Error::Engine(
                    tuka_runtime::KernelError::Overloaded,
                ));
            }
            lane.position += 1;
            r.item_id = new_id();
            r.state = "accepted".into();
            lane.queue.push(Item {
                origin: origin.into(),
                channel: channel.cloned(),
                id: r.item_id.clone(),
                position: lane.position,
                version: 1,
                state: "queued".into(),
                input,
                media_bytes: cmd.media_bytes,
                mcp_authority: self.mcp_authority,
                inherited_mcp: false,
                remote_lease: self.remote_lease,
                editor: String::new(),
                previous_model: String::new(),
                error: String::new(),
                expires: 0,
            });
        } else {
            let removing = matches!(
                cmd.action.as_str(),
                "remove" | "cancel_operation" | "resolve_review"
            ) && lane
                .queue
                .iter()
                .any(|i| i.id == cmd.item_id && i.origin == "schedule");
            lane.change(self, &cmd, &mut r)?;
            // Imported attempts may require the user to discard a queue item.
            // Never let that action settle an interrupted tool or a question.
            if cmd.action == "resolve_review" && lane.gate == "needs_review"
                && !lane.running() && lane.waiting.is_none()
                && !lane.queue.iter().any(|i| i.state == "needs_review")
                && !Session::restore(scope.clone(), Store::read_entries(tx, &scope, 0)?)?.unresolved()
                && !(self.store.files.is_some() && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM tuka_hitl_questions WHERE app=? AND user=? AND sid=? AND phase='needs_review')",
                    params![self.app,self.user,lane.session], |row| row.get::<_,bool>(0)).map_err(database)?)
            {
                lane.gate = "ready".into();
                lane.pause = if lane.pending() == 0 { String::new() } else { "manual".into() };
            }
            if removing {
                schedules::settle(tx, &self.user, &lane.session, "skipped", "")?;
            }
        }
        save(tx, id, &mut lane)?;
        r.revision = lane.revision;
        self.record(tx, &digest, cmd.issued_at, &r)?;
        Ok((r, true))
    }
}

impl Lane {
    pub(super) fn stop_run(&mut self, run: &str) -> Result<()> {
        let active = self
            .active
            .as_mut()
            .filter(|a| a.run.0 == run)
            .ok_or(Error::Conflict)?;
        active.phase = "stopping".into();
        self.pause = "stopped".into();
        self.priority.clear();
        Ok(())
    }

    fn change(&mut self, q: &Queue, cmd: &Command, receipt: &mut Receipt) -> Result<()> {
        let cancelling = cmd.action == "cancel_operation";
        if cmd.action == "cancel_question" {
            if self.pending_question() != Some(cmd.target_question_id.as_str()) {
                return Err(Error::Conflict);
            }
            receipt.item_id.clear();
            let flight = if let Some(active) = self.active.as_mut() {
                receipt.state = "stopping".into();
                active
            } else {
                receipt.state = "cancelling".into();
                &mut self.waiting.as_mut().ok_or(Error::Conflict)?.flight
            };
            if !cmd.target_run_id.is_empty() && cmd.target_run_id != flight.run.0 {
                return Err(Error::Conflict);
            }
            receipt.run_id = flight.run.0.clone();
            flight.phase = "stopping".into();
            self.priority.clear();
            return Ok(());
        }
        if matches!(cmd.action.as_str(), "steer" | "convert_to_steer") {
            let active = self
                .active
                .as_ref()
                .filter(|f| {
                    f.run.0 == cmd.target_run_id
                        && f.phase == "running"
                        && f.kind != "manual_compaction"
                        && f.source() == "client"
                })
                .ok_or(Error::Conflict)?;
            if !active.permits_steering(q) {
                return Err(Error::Denied);
            }
            if cmd.action == "convert_to_steer" {
                let item = self
                    .queue
                    .iter_mut()
                    .find(|i| {
                        i.id == cmd.item_id && i.version == cmd.item_version && i.state == "queued"
                    })
                    .ok_or(Error::Conflict)?;
                if !item.owned_by(q) {
                    return Err(Error::Denied);
                }
                if !item.steerable() {
                    return Err(Error::Input);
                }
                item.state = "converting".into();
                item.version += 1;
            } else {
                receipt.item_id.clear();
            }
            receipt.run_id = active.run.0.clone();
            receipt.state = "steering".into();
            return Ok(());
        }
        if cmd.action == "stop"
            || cancelling
                && self
                    .active
                    .as_ref()
                    .is_some_and(|a| a.item.id == cmd.item_id)
        {
            receipt.run_id = if cancelling {
                self.active.as_ref().ok_or(Error::Conflict)?.run.0.clone()
            } else {
                cmd.target_run_id.clone()
            };
            self.stop_run(&receipt.run_id)?;
            receipt.state = "stopping".into();
            return Ok(());
        }
        if matches!(cmd.action.as_str(), "resume" | "pause") {
            if cmd.expected_revision != self.revision {
                return Err(Error::Conflict);
            }
            if cmd.action == "resume" {
                if self.gate != "ready" || self.queue.first().is_some_and(|i| i.state != "queued") {
                    return Err(Error::Unresolved);
                }
                self.pause.clear()
            } else {
                self.pause = "manual".into()
            }
            self.priority.clear();
            return Ok(());
        }
        let Some(index) = self.queue.iter().position(|item| item.id == cmd.item_id) else {
            if cancelling {
                receipt.state = "already_terminal".into();
                return Ok(());
            }
            return Err(Error::Conflict);
        };
        if !cancelling && self.queue[index].version != cmd.item_version {
            return Err(Error::Conflict);
        }
        if cmd.action == "send_now" {
            if cmd.expected_revision != self.revision
                || self.active.is_some()
                || !self.priority.is_empty()
                || self.gate != "ready"
                || self.queue[..=index].iter().any(|i| i.state != "queued")
            {
                return Err(Error::Conflict);
            }
            self.priority = cmd.item_id.clone();
            return Ok(());
        }
        let item = &mut self.queue[index];
        if !item.owned_by(q)
            && matches!(
                cmd.action.as_str(),
                "begin_edit" | "save_edit" | "abort_edit" | "retry_previous_model"
            )
        {
            return Err(Error::Denied);
        }
        if item.state == "editing" && !matches!(cmd.action.as_str(), "save_edit" | "abort_edit") {
            return Err(Error::Conflict);
        }
        if item.state == "converting" {
            return Err(Error::Conflict);
        }
        if item.state == "needs_review" {
            if cmd.action != "resolve_review" {
                return Err(Error::Unresolved);
            }
            self.remove_item(index);
            return Ok(());
        }
        if self.priority == cmd.item_id {
            self.priority.clear();
        }
        match cmd.action.as_str() {
            "remove" | "cancel_operation" => {
                self.remove_item(index);
                if cancelling {
                    receipt.state = "cancelled".into();
                }
                return Ok(());
            }
            "begin_edit" => {
                item.editor = cmd.operation_id.clone();
                item.expires = now_ms() + 900_000;
                item.state = "editing".into();
            }
            "save_edit" | "abort_edit" => {
                if item.state != "editing" || item.editor != cmd.edit_id || item.expires <= now_ms()
                {
                    return Err(Error::Conflict);
                }
                if cmd.action == "save_edit" {
                    if cmd.message.trim().is_empty()
                        || cmd.message.len() > 65536
                        || cmd.message.contains('\0')
                    {
                        return Err(Error::Input);
                    }
                    item.input["message"] = json!(cmd.message);
                    item.error.clear();
                    if item.input.to_string().len() > 128 << 10 {
                        return Err(Error::Input);
                    }
                }
                item.state = if item.error.is_empty() {
                    "queued"
                } else {
                    "blocked"
                }
                .into();
                item.editor.clear();
                item.expires = 0;
            }
            "retry_previous_model"
                if item.state == "blocked" && item.error == "model_switch_context_exceeded" =>
            {
                item.input
                    .as_object_mut()
                    .ok_or(Error::Input)?
                    .remove("chatModel");
                item.error.clear();
                item.state = "queued".into();
            }
            "retry_blocked" | "take_over" if item.state == "blocked" => {
                if item.error == "lease_expired" || cmd.action == "take_over" {
                    if item.error != "lease_expired"
                        || cmd.action != "take_over"
                        || !item.can_take_over(q)
                    {
                        return Err(Error::Denied);
                    }
                    item.remote_lease = q.remote_lease;
                    item.mcp_authority = None;
                    item.inherited_mcp = false;
                }
                item.state = "queued".into();
                item.error.clear();
            }
            _ => return Err(Error::Input),
        }
        item.version += 1;
        Ok(())
    }
}
