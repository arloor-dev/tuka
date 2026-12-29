//! A mutation is idempotent at the queue operation boundary. A rollback
//! can stop its observed run, but never undoes tools.
use super::*;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Edit {
    operation_id: String,
    issued_at: Option<u64>,
    history_epoch: Option<u64>,
    expected_revision: Option<u64>,
    event_id: String,
}
impl Host {
    async fn edit_history(&self, sid: &str, edit: Edit, delete: bool) -> Reply<()> {
        let action = if delete { "delete" } else { "rollback" };
        if delete != edit.event_id.is_empty() {
            return Err(Error::Input.into());
        }
        let mut cmd = Command::fresh(action);
        cmd.target_event_id = edit.event_id;
        if !edit.operation_id.is_empty() {
            if !self.queue.shared_runs() && delete {
                return Err(Failure::disabled());
            }
            cmd.operation_id = edit.operation_id;
            cmd.issued_at = edit.issued_at.ok_or(Error::Input)?;
            cmd.history_epoch = edit.history_epoch.ok_or(Error::Input)?;
            cmd.expected_revision = edit.expected_revision.ok_or(Error::Input)?;
            if self.queue.lookup(&cmd.operation_id)?.is_some() {
                let old = self.queue.edit_history(sid, &cmd, None)?;
                if old.state != if delete { "deleted" } else { "rolled_back" } {
                    return Err(Error::Conflict.into());
                }
                return Ok(());
            }
        } else {
            if delete && edit.expected_revision.is_some() {
                return Err(Error::Input.into());
            }
            let lane = self.lookup_lane(sid)?;
            cmd.history_epoch = edit.history_epoch.unwrap_or(lane.epoch);
            cmd.expected_revision = edit.expected_revision.unwrap_or(lane.revision);
        }
        let lane = self.lookup_lane(sid)?;
        // A client without a queue snapshot cannot discard unseen work. For
        // explicit mutations, the store compares revision and epoch atomically.
        if (delete && lane.running())
            || (edit.expected_revision.is_none()
                && (lane.pending() > 0 || lane.gate == "needs_review"))
        {
            return Err(Failure(StatusCode::CONFLICT, "session_busy"));
        }
        let slot = self.slot(sid)?;
        let busy = || Failure(StatusCode::CONFLICT, "session_busy");
        let guard = if lane.running() {
            None
        } else {
            Some(slot.control_gate().await.map_err(|_| busy())?)
        };
        let mut session = self.session(sid)?;
        let inherited = self.queue.inherited(sid)?;
        let keep = if delete {
            0
        } else {
            session
                .entries()
                .iter()
                .position(|e| e.id.0 == cmd.target_event_id && e.is_input())
                .ok_or(Error::Input)?
        };
        if !delete {
            if inherited.as_ref().is_some_and(|fork| keep < fork.boundary) {
                return Err(Error::Conflict.into());
            }
            // Refuse to switch to a generation we cannot reconstruct.
            let prefix =
                Session::restore(session.scope().clone(), session.entries()[..keep].to_vec())?;
            if prefix.prefix().is_some() {
                self.for_session(sid, self.live_local())?
                    .sources
                    .persisted(&prefix, self.store.as_ref())?;
            }
            tuka_agent::work::Work::with_store(
                &prefix,
                self.local.exports.clone(),
                self.local.artifact_index.clone(),
                self.local.pause_artifact_writes,
            )?;
        }
        // Validate the target before interrupting anything. Only the observed
        // worker can be stopped; no database transaction spans the wait.
        let (_guard, stopped) = if let Some(guard) = guard {
            (guard, None)
        } else {
            let stop = self.queue.stop_for_rollback(sid, &cmd)?;
            slot.cancel(&stop.run().0)?;
            self.changed(&self.queue.lane(sid)?);
            let guard = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                slot.gate.clone().lock_owned(),
            )
            .await
            .map_err(|_| busy())?;
            session = self.session(sid)?;
            if !session
                .entries()
                .get(keep)
                .is_some_and(|e| e.id.0 == cmd.target_event_id)
            {
                return Err(Error::Conflict.into());
            }
            (guard, Some(stop))
        };
        let children = if delete {
            self.queue.branches(sid)?
        } else {
            vec![]
        };
        let slots = children
            .iter()
            .map(|s| self.slot(&s.lane.session))
            .collect::<Result<Vec<_>>>()?;
        let mut locks = Vec::new();
        let mut branches = Vec::new();
        for (s, child) in slots.iter().zip(&children) {
            locks.push(
                s.control_gate()
                    .await
                    .map_err(|_| Failure(StatusCode::CONFLICT, "session_busy"))?,
            );
            if child.lane.running() || child.lane.pending() > 0 {
                return Err(Failure(StatusCode::CONFLICT, "session_busy"));
            }
            let fork = self.session(&child.lane.session)?;
            let book = self.task_book(s, fork.scope())?.retirement(&[])?;
            branches.push((fork, book))
        }
        let retirement = self
            .task_book(&slot, session.scope())?
            .retirement(&session.entries()[..keep])?;
        self.queue.edit_history(
            sid,
            &cmd,
            Some(tuka_store::queue::HistoryEdit {
                stopped,
                session: &session,
                keep,
                retirement,
                branches,
            }),
        )?;
        for (s, child) in slots.iter().zip(children) {
            *s.profile.lock().map_err(|_| Error::Storage)? = None;
            s.tape.reset()?;
            self.publish(
                "session_deleted",
                json!({"sessionId":child.lane.session,"parentSessionId":sid}),
            );
        }
        *slot.profile.lock().map_err(|_| Error::Storage)? = None;
        slot.tape.reset()?;
        if delete {
            let mut payload = json!({"sessionId":sid});
            if let Some(info) = inherited {
                payload["parentSessionId"] = json!(info.parent_session_id)
            }
            self.publish("session_deleted", payload);
        } else {
            if !lane.running()
                && let Some(request) = lane.pending_question()
            {
                self.publish(
                    "user_question_resolved",
                    json!({
                        "sessionId":sid,"requestId":request,"status":"cancelled"
                    }),
                );
            }
            self.changed(&self.queue.lane(sid)?);
            self.publish("session_updated", json!({"sessionId":sid}));
        }
        Ok(())
    }
}
pub(super) async fn rollback(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Path(sid): Path<String>,
    Json(edit): Json<Edit>,
) -> Reply {
    h.edit_history(&sid, edit, false).await?;
    sessions::detail(
        State(h),
        Extension(caller),
        Path(sid),
        Query(sessions::Filter::default()),
    )
    .await
}
pub(super) async fn delete(
    State(h): App,
    Path(sid): Path<String>,
    Query(edit): Query<Edit>,
) -> Reply<StatusCode> {
    h.edit_history(&sid, edit, true).await?;
    Ok(StatusCode::NO_CONTENT)
}
