//! Recover a persisted question at its confirmed input barrier. Never retry
//! the tool batch which led to the question, even on a stale checkpoint.
use super::*;
use crate::legacy::handoff::{self, Confirmation, SavedOrigin};
use tuka_runtime::checkpoint::{Evidence, Recovery as Decision};
use tuka_runtime::message::CallId;

impl Queue {
    pub(super) fn pending_handoff(&self, tx: &Transaction<'_>) -> Result<()> {
        let mut stmt=tx.prepare("SELECT s.id,s.revision,q.id,q.orig_event,q.call_id,q.inv,q.origin,q.confirm_id,q.confirm_event,
            q.ready,q.visible,q.phase,coalesce(m.content,''),coalesce(c.content,''),s.session,q.answer,coalesce(c.long_running_tool_ids_json,'[]')
            FROM tuka_hitl_questions q JOIN scopes s ON q.app=s.app AND q.user=s.user AND q.sid=s.session
            JOIN tuka_history h ON h.scope=s.id AND h.imported=s.revision
            LEFT JOIN events m ON m.app_name=s.app AND m.user_id=s.user AND m.session_id=s.session AND m.id=q.orig_event AND m.invocation_id=q.inv AND m.author=s.agent
            LEFT JOIN events c ON c.app_name=s.app AND c.user_id=s.user AND c.session_id=s.session AND c.id=q.confirm_event AND c.invocation_id=q.inv AND c.author=s.agent
            WHERE q.app=?1 AND q.user=?2 AND s.agent=?3 AND q.phase IN ('collecting','accepted','resuming','stopping','delivered')
            AND NOT EXISTS(SELECT 1 FROM tuka_prior_wait p WHERE p.scope=s.id)").map_err(database)?;
        let mut rows = stmt
            .query(params![self.app, self.user, self.agent])
            .map_err(database)?;
        while let Some(r) = rows.next().map_err(database)? {
            let id: i64 = r.get(0).map_err(database)?;
            let rev: i64 = r.get(1).map_err(database)?;
            let mut lane = load(tx, id)?.ok_or(Error::Conflict)?;
            if lane.running() || lane.waiting.is_some() {
                continue;
            }
            let col = |i: usize| r.get::<_, String>(i).map_err(database);
            let (request, original, call, run, raw, confirmation, event) = (
                col(2)?,
                col(3)?,
                col(4)?,
                col(5)?,
                col(6)?,
                col(7)?,
                col(8)?,
            );
            let origin = SavedOrigin::read(&raw)?;
            let check = Confirmation {
                request: &request,
                call: &call,
                run: &run,
                confirmation: &confirmation,
            };
            let anchored: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM journal WHERE scope=? AND event=? AND run=?)",
                    params![id, event, run],
                    |r| r.get(0),
                )
                .map_err(database)?;
            let phase = col(11)?;
            let answered = !col(15)?.is_empty();
            let valid = anchored
                && r.get::<_, bool>(9).map_err(database)?
                && r.get::<_, bool>(10).map_err(database)?
                && check.matches(&col(12)?, &col(13)?, &col(16)?);
            let decision = if valid {
                let mut evidence = inspect(tx, id, &self.scope(&col(14)?), &original, &check)?;
                evidence.unknown_effect |= phase == "delivered" && evidence.result.is_none();
                evidence.recovery(&CallId(call.clone()), answered, true)
            } else {
                Decision::NeedsReview
            };
            if decision == Decision::Completed && origin.channel == "desktop" {
                tx.execute("UPDATE tuka_hitl_questions SET phase='closed',reason='completed' WHERE app=? AND user=? AND sid=? AND id=?",params![self.app,self.user,lane.session,request]).map_err(database)?;
                lane.gate = "ready".into();
                save(tx, id, &mut lane)?;
                continue;
            }
            if !matches!(
                decision,
                Decision::Wait | Decision::AppendInput | Decision::ResumeInput
            ) {
                // An incomplete admission or an answer already followed by
                // unknown execution cannot be replayed as a fresh question.
                tx.execute("UPDATE tuka_hitl_questions SET phase='needs_review',reason='execution_interrupted' WHERE app=? AND user=? AND sid=? AND id=?",params![self.app,self.user,lane.session,request]).map_err(database)?;
                lane.require_review("restart");
                save(tx, id, &mut lane)?;
                continue;
            }
            tx.execute("INSERT INTO tuka_prior_wait(scope,revision,request,original,call_id,origin) VALUES(?,?,?,?,?,?)",
                params![id,rev,request,original,call,raw]).map_err(database)?;
            let mut flight = Flight::resuming(tx, id, RunId(run))?;
            flight.item.channel = origin.route;
            flight.item.origin = origin.channel;
            flight.item.remote_lease = origin.origin.remote_lease;
            lane.park(flight, request);
            save(tx, id, &mut lane)?;
        }
        Ok(())
    }
}

pub(super) fn restore_wait(conn: &Connection, id: i64, entries: &mut [Entry]) -> Result<()> {
    let Some((rev, request, original, call, raw)) = conn
        .query_row(
            "SELECT revision,request,original,call_id,origin FROM tuka_prior_wait WHERE scope=?",
            [id],
            |r| {
                Ok((
                    r.get::<_, usize>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()
        .map_err(database)?
    else {
        return Ok(());
    };
    if let Some(origin) = handoff::restore_wait(entries, rev, request, original, call, &raw)? {
        origin.mcp_authority = conn
            .query_row("SELECT mcp FROM active_route WHERE scope=?", [id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(database)?
            .flatten();
    }
    Ok(())
}
fn inspect(
    tx: &Transaction<'_>,
    id: i64,
    s: &Scope,
    original: &str,
    check: &Confirmation<'_>,
) -> Result<Evidence> {
    let mut query=tx.prepare("SELECT e.id,e.author,e.invocation_id,e.content,e.turn_complete FROM tuka_event_links l JOIN events e
        ON e.app_name=?1 AND e.user_id=?2 AND e.session_id=?3 AND e.id=l.event
        WHERE l.scope=?4 AND l.revision>=(SELECT revision FROM tuka_event_links WHERE scope=?4 AND event=?5)
        AND ifnull(e.partial,0)=0 AND ifnull(e.branch,'')='' AND ifnull(e.isolation_scope,'')='' AND content IS NOT NULL
        ORDER BY l.revision").map_err(database)?;
    let mut rows = query
        .query(params![s.app, s.user, s.session, id, original])
        .map_err(database)?;
    check.inspect(&mut rows, &s.agent)
}

impl Queue {
    pub fn saved_answers(&self) -> Result<Vec<(String, String, Option<Value>)>> {
        if self.store.files.is_none() {
            return Ok(vec![]);
        }
        let conn = self.store.reader()?;
        let mut stmt=conn.prepare("SELECT q.sid,q.id,q.phase,q.answer FROM tuka_hitl_questions q JOIN scopes s
            ON s.app=q.app AND s.user=q.user AND s.session=q.sid JOIN lanes l ON s.id=l.scope
            WHERE q.app=? AND q.user=? AND s.agent=? AND q.phase IN ('accepted','resuming','stopping')
            AND json_extract(CAST(l.state AS TEXT),'$.waiting.target')=q.id").map_err(database)?;
        let mut rows = stmt
            .query(params![self.app, self.user, self.agent])
            .map_err(database)?;
        let mut out = vec![];
        while let Some(r) = rows.next().map_err(database)? {
            let phase: String = r.get(2).map_err(database)?;
            let raw: String = r.get(3).map_err(database)?;
            out.push((
                r.get(0).map_err(database)?,
                r.get(1).map_err(database)?,
                if phase == "stopping" {
                    None
                } else {
                    Some(serde_json::from_str(&raw).map_err(|_| Error::Storage)?)
                },
            ))
        }
        Ok(out)
    }
}
