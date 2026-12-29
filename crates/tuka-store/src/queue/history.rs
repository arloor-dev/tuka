//! Atomic history edits. The caller holds the session lease and validates
//! the surviving runtime prefix. No external files or user memory are undone.
use super::*;

/// Prepared by the task owner for this exact journal boundary. Competing
/// progress invalidates the write rather than dropping a task update.
pub struct Retirement {
    pub name: &'static str,
    pub revision: u64,
    pub retained: Vec<u8>,
    pub children: Vec<Scope>,
}

pub(super) fn delete_scope(tx: &Transaction<'_>, id: i64) -> Result<()> {
    tx.execute("DELETE FROM documents WHERE scope=?", [id])
        .map_err(database)?;
    tx.execute("DELETE FROM journal WHERE scope=?", [id])
        .map_err(database)?;
    tx.execute("DELETE FROM lanes WHERE scope=?", [id])
        .map_err(database)?;
    tx.execute("DELETE FROM scopes WHERE id=?", [id])
        .map_err(database)?;
    Ok(())
}

pub struct HistoryEdit<'a> {
    pub session: &'a Session,
    pub keep: usize,
    pub retirement: Option<Retirement>,
    pub branches: Vec<(Session, Option<Retirement>)>,
    pub stopped: Option<RollbackStop>,
}

/// Proof that this exact edit stopped a particular worker. Keep the original
/// command intact: its digest must still match retries after the epoch changes.
pub struct RollbackStop {
    digest: String,
    run: RunId,
    journal_revision: u64,
    revision: u64,
}

impl RollbackStop {
    pub fn run(&self) -> &RunId {
        &self.run
    }

    fn matches(&self, session: &Session, lane: &Lane, digest: &str) -> bool {
        // finish_run saves once. A live ask_user can park at the cancellation
        // barrier, in which case cancel_waiting commits one more lane change.
        let closed_question = session.last().is_some_and(|e| {
            e.revision > self.journal_revision
                && e.run == self.run
                && matches!(
                    e.change,
                    Change::Resolved {
                        kind_of_reply: tuka_runtime::ReplyKind::Cancelled,
                        ..
                    }
                )
        });
        self.digest == digest
            && lane.last_cancelled()
            && lane.revision == self.revision + 1 + u64::from(closed_question)
    }
}
impl Queue {
    pub fn stop_for_rollback(&self, sid: &str, cmd: &Command) -> Result<RollbackStop> {
        if cmd.action != "rollback" || cmd.target_event_id.is_empty() {
            return Err(Error::Input);
        }
        let digest = cmd.fingerprint(sid, None)?;
        self.update_in(sid, |tx, lane| {
            if lane.epoch != cmd.history_epoch
                || lane.revision != cmd.expected_revision
                || self.find(tx, &cmd.operation_id)?.is_some()
            {
                return Err(Error::Conflict);
            }
            let id = scope_id(tx, &self.scope(sid))?.ok_or(Error::Conflict)?;
            let journal_revision = tx
                .query_row("SELECT revision FROM scopes WHERE id=?", [id], |row| {
                    row.get(0)
                })
                .map_err(database)?;
            let active = lane.active.as_ref().ok_or(Error::Conflict)?;
            if active.kind == "manual_compaction" {
                return Err(Error::Conflict);
            }
            let run = active.run.clone();
            lane.stop_run(&run.0)?;
            Ok(RollbackStop {
                digest,
                run,
                journal_revision,
                revision: lane.revision + 1,
            })
        })
    }

    fn removable(
        &self,
        tx: &Transaction<'_>,
        session: &Session,
        checked: bool,
    ) -> Result<(i64, Lane)> {
        if !checked && matches!(session.recovery()?, Recovery::Review(_)) {
            return Err(Error::Conflict);
        }
        let id = scope_id(tx, session.scope())?.ok_or(Error::Conflict)?;
        let lane = load(tx, id)?.ok_or(Error::Conflict)?;
        if lane.session != session.scope().session
            || lane.running()
            || !checked && (lane.pending() > 0 || lane.gate == "needs_review")
            || matches!(lane.gate.as_str(), "deleted" | "mutating")
        {
            return Err(Error::Conflict);
        }
        let (rev,tip):(u64,Option<String>)=tx.query_row(
            "SELECT s.revision,j.event FROM scopes s LEFT JOIN journal j ON j.scope=s.id AND j.revision=s.revision WHERE s.id=?",
            [id],|r|Ok((r.get(0)?,r.get(1)?))).map_err(database)?;
        if rev != session.revision() || tip.as_deref() != session.last().map(|e| e.id.0.as_str()) {
            return Err(Error::Conflict);
        }
        Ok((id, lane))
    }
    fn retire(&self, tx: &Transaction<'_>, id: i64, retirement: Option<Retirement>) -> Result<()> {
        if let Some(tasks) = retirement {
            let n=tx.execute("UPDATE documents SET revision=revision+1,body=? WHERE scope=? AND name=? AND revision=?",
                  params![tasks.retained,id,tasks.name,tasks.revision]).map_err(database)?;
            if n != 1 {
                return Err(Error::Conflict);
            }
            if self.store.files.is_some() && tasks.name == crate::task_contract::DOCUMENT {
                crate::desktop::tasks::sync(tx, id, &tasks.retained)?;
            }
            for child in tasks.children {
                if child.user != self.user
                    || child.app != child.agent
                    || child.app == self.app
                    || Uuid::parse_str(&child.session).is_err()
                {
                    return Err(Error::Conflict);
                }
                if let Some(child_id) = scope_id(tx, &child)? {
                    if load(tx, child_id)?.is_some() {
                        return Err(Error::Conflict);
                    }
                    delete_scope(tx, child_id)?;
                }
            }
        }

        Ok(())
    }
    fn delete(&self, tx: &Transaction<'_>, id: i64, sid: &str) -> Result<()> {
        // A new branch created while the leases were being gathered aborts
        // the entire deletion, including already retired child records.
        if tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM side_chats WHERE parent=?)",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(database)?
        {
            return Err(Error::Conflict);
        }
        delete_scope(tx, id)?;
        tx.execute("UPDATE operations SET state='deleted',item='',run='' WHERE app=? AND user=? AND agent=? AND session=?",
            params![self.app,self.user,self.agent,sid]).map_err(database)?;
        Ok(())
    }

    /// If input is omitted, only replaying a known operation is allowed.
    pub fn edit_history(
        &self,
        sid: &str,
        cmd: &Command,
        input: Option<HistoryEdit<'_>>,
    ) -> Result<Receipt> {
        let delete = match cmd.action.as_str() {
            "delete" => true,
            "rollback" => false,
            _ => return Err(Error::Input),
        };
        let native = cmd.fingerprint(sid, None)?;
        let digest = if self.store.files.is_some() {
            receipts::digest(sid, cmd, None)?
        } else {
            native.clone()
        };
        self.store.write(|tx|{
            if let Some((d,r))=self.find(tx,&cmd.operation_id)?{
                if d==digest || d==native {return Ok(r)}
                return Err(Error::Conflict)
            }
            let HistoryEdit{session,keep,retirement,branches,stopped}=input.ok_or(Error::Conflict)?;
            if session.scope()!=&self.scope(sid) {return Err(Error::Conflict)}
            let (id,mut lane)=self.removable(tx,session,true)?;
            let current = match stopped {
                Some(stop) => !delete && stop.matches(session, &lane, &native),
                None => lane.revision == cmd.expected_revision,
            };
            if !current || lane.epoch!=cmd.history_epoch {
                return Err(Error::Conflict)
            }
            if !delete && tx.query_row("SELECT EXISTS(SELECT 1 FROM side_chats WHERE scope=? AND boundary>?)",
                params![id,keep],|r|r.get::<_,bool>(0)).map_err(database)?{
                return Err(Error::Conflict)
            }
            if delete {
                if keep!=0 || !cmd.target_event_id.is_empty(){return Err(Error::Input)}
            } else if !session.entries().get(keep).is_some_and(|e|e.id.0==cmd.target_event_id && e.is_input()){
                return Err(Error::Input)
            }
            if lane.queue.iter().any(|i|i.origin=="schedule"){
                schedules::settle(tx,&self.user,sid,"skipped","")?;
            }
            self.retire(tx,id,retirement)?;
            if !delete && !branches.is_empty(){return Err(Error::Input)}
            for (child,book) in branches{
                let name=&child.scope().session;
                if child.scope()!=&self.scope(name){return Err(Error::Conflict)}
                let (child_id,_)=self.removable(tx,&child,false)?;
                let belongs:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM side_chats WHERE scope=? AND parent=?)",
                    params![child_id,id],|r|r.get(0)).map_err(database)?;
                if !belongs{return Err(Error::Conflict)}
                self.retire(tx,child_id,book)?;
                self.delete(tx,child_id,name)?;
            }
            let receipt=Receipt{operation_id:cmd.operation_id.clone(),session_id:sid.into(),
                item_id:String::new(),run_id:String::new(),state:if delete{"deleted"}else{"rolled_back"}.into(),revision:lane.revision+1};
            if delete {
                self.delete(tx,id,sid)?;
            } else {
                // A retry must report that the input was rolled back even
                // after its journal entries and the queue have gone away.
                let queued=lane.queue.iter().map(|i|&i.id).collect::<Vec<_>>();
                tx.execute("UPDATE operations SET state='rolled_back',revision=?1
                    WHERE app=?2 AND user=?3 AND agent=?4 AND session=?5 AND item!=''
                    AND state IN ('accepted','completed','error','cancelled','needs_review')
                    AND (item IN (SELECT value FROM json_each(?6)) OR run IN
                        (SELECT run FROM journal WHERE scope=?7 GROUP BY run HAVING min(revision)>?8))",
                    params![receipt.revision,self.app,self.user,self.agent,sid,json!(queued).to_string(),id,keep]).map_err(database)?;
                tx.execute("DELETE FROM documents WHERE scope=?1 AND name IN (SELECT 'workspace.v1/' || event FROM journal WHERE scope=?1 AND revision>?2)",params![id,keep]).map_err(database)?;
                tx.execute("DELETE FROM journal WHERE scope=? AND revision>?",params![id,keep]).map_err(database)?;
                let updated=session.entries()[..keep].last().map_or_else(now_ms,|e|e.time_ms);
                tx.execute("UPDATE scopes SET revision=?,updated_ms=? WHERE id=?",params![keep,updated,id]).map_err(database)?;
                tx.execute("UPDATE navigation SET activity=?1,read_ms=min(?1,read_ms),title=CASE WHEN ?2=0 AND NOT renamed THEN '新会话' ELSE title END WHERE scope=?3",
                    params![updated,keep,id]).map_err(database)?;
                if self.store.files.is_some(){
                    tx.execute("UPDATE tuka_run_items SET state='rolled_back',payload=NULL,editor='' WHERE app=? AND user=? AND sid=?
                        AND (state IN ('queued','editing','blocked','needs_review','converting','claimed','executing','waiting_for_user') OR event IN (SELECT event FROM removed_event WHERE scope=?))",
                        params![self.app,self.user,sid,id]).map_err(database)?;
                }
                lane.queue.clear();
                lane.epoch+=1;
                lane.gate="ready".into();
                lane.pause.clear();
                lane.waiting=None;
                lane.early=None;
                lane.last_error=None;
                lane.last_cancelled=false;
                lane.priority.clear();
                save(tx,id,&mut lane)?;
            }
            self.record(tx,&digest,cmd.issued_at,&receipt)?;
            Ok(receipt)
        })
    }
}
// The host may own far more sessions than fit in its cache. Inspect only
// revision numbers on a normal sweep, never load every transcript or profile.
impl Queue {
    pub fn document_revisions(&self, name: &str) -> Result<Vec<(Scope, u64)>> {
        let conn = self.store.reader()?;
        let mut stmt = conn
            .prepare(
                "SELECT s.session,d.revision FROM scopes s JOIN documents d ON d.scope=s.id
            WHERE s.app=? AND s.user=? AND s.agent=? AND d.name=? ORDER BY s.id",
            )
            .map_err(database)?;
        stmt.query_map(params![self.app, self.user, self.agent, name], |r| {
            Ok((self.scope(&r.get::<_, String>(0)?), r.get(1)?))
        })
        .map_err(database)?
        .collect::<rusqlite::Result<_>>()
        .map_err(database)
    }
}
impl Queue {
    /// Only read public task bodies for owners that have a mailbox or a
    /// detached child transcript, once while the scheduler is stopped.
    pub fn task_owners(&self) -> Result<Vec<Scope>> {
        if self.store.files.is_none() {
            return Ok(vec![]);
        }
        let db = self.store.reader()?;
        let mut s=db.prepare("SELECT DISTINCT p.session FROM scopes p JOIN lanes l ON l.scope=p.id
            WHERE p.app=?1 AND p.user=?2 AND p.agent=?3 AND
            (p.id IN(SELECT parent FROM tuka_children UNION SELECT scope FROM tuka_task_links)
            OR p.session IN(SELECT json_extract(owner,'$.Session') FROM tuka_async_tasks
            WHERE json_valid(owner) AND json_extract(owner,'$.App')=?1 AND json_extract(owner,'$.User')=?2 AND json_extract(owner,'$.Agent')=?3))").map_err(database)?;
        s.query_map(params![self.app, self.user, self.agent], |r| {
            Ok(self.scope(&r.get::<_, String>(0)?))
        })
        .map_err(database)?
        .collect::<rusqlite::Result<_>>()
        .map_err(database)
    }
}
