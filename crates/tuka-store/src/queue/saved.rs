//! The public SQL tables remain authoritative across an offline handoff.
//! Index identities and timestamps only. Text and binary parts stay in events.
use super::*;
use crate::legacy::{Archive, Binding, timestamp};
use tuka_runtime::Route;

fn field<'a>(v: &'a Value, name: &str) -> &'a str {
    v[name].as_str().unwrap_or_default().trim()
}
impl Queue {
    // Only an indexed public session or an explicit queue tombstone can
    // disappear here. Pending first messages have no sessions row yet.
    fn retire_missing(&self, tx: &Transaction<'_>) -> Result<()> {
        let mut stmt=tx.prepare("SELECT s.id,s.app,s.agent,s.session FROM scopes s
            LEFT JOIN tuka_history h ON h.scope=s.id
            LEFT JOIN tuka_run_sessions r ON r.app=s.app AND r.user=s.user AND r.sid=s.session
            WHERE s.user=?2 AND ((s.app=?1 AND s.agent=?3) OR s.id IN(
              SELECT c.child FROM tuka_children c JOIN scopes p ON p.id=c.parent
              WHERE p.app=?1 AND p.user=?2 AND p.agent=?3))
            AND (h.scope IS NOT NULL OR r.gate='deleted')
            AND NOT EXISTS(SELECT 1 FROM sessions p WHERE p.app_name=s.app AND p.user_id=s.user AND p.id=s.session)").map_err(database)?;
        let missing = stmt
            .query_map(params![self.app, self.user, self.agent], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(database)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(database)?;
        drop(stmt);
        for (id, ..) in &missing {
            tx.execute("DELETE FROM side_chats WHERE scope=?1 OR parent=?1", [id])
                .map_err(database)?;
        }
        for (id, app, agent, sid) in missing {
            // Drop reverse-publish links first. The other writer already
            // owns the public deletion and any terminal queue receipts.
            tx.execute("DELETE FROM tuka_task_links WHERE scope=?", [id])
                .map_err(database)?;
            tx.execute("DELETE FROM tuka_run_sync WHERE scope=?", [id])
                .map_err(database)?;
            tx.execute("DELETE FROM tuka_history WHERE scope=?", [id])
                .map_err(database)?;
            super::history::delete_scope(tx, id)?;
            tx.execute("UPDATE operations SET state='deleted',item='',run='' WHERE app=? AND user=? AND agent=? AND session=?",
                params![app,self.user,agent,sid]).map_err(database)?;
        }
        Ok(())
    }
    pub(super) fn index_saved(&self) -> Result<()> {
        self.store.write(|tx|{
            self.retire_missing(tx)?;
            let mut links=vec![];
            let mut list=tx.prepare("SELECT s.id,COALESCE(s.state,'{}'),s.update_time,
                COALESCE(n.pinned,0),COALESCE(n.archived,0),COALESCE(n.read_ms,0),
                (SELECT count(*) FROM events e WHERE e.app_name=s.app_name AND e.user_id=s.user_id AND e.session_id=s.id),
                COALESCE((SELECT id FROM events e WHERE e.app_name=s.app_name AND e.user_id=s.user_id AND e.session_id=s.id ORDER BY timestamp DESC,id DESC LIMIT 1),'')
                FROM sessions s LEFT JOIN session_navigation n ON n.app_name=s.app_name AND n.user_id=s.user_id AND n.id=s.id
                WHERE s.app_name=? AND s.user_id=?").map_err(database)?;
            let mut rows=list.query(params![self.app,self.user]).map_err(database)?;
            while let Some(row)=rows.next().map_err(database)?{
                let sid:String=row.get(0).map_err(database)?;
                let scope=self.scope(&sid);
                let state:Value=serde_json::from_str(&row.get::<_,String>(1).map_err(database)?).map_err(|_|Error::Storage)?;
                let stamp:String=row.get(2).map_err(database)?;
                let count:i64=row.get(6).map_err(database)?;
                let tail:String=row.get(7).map_err(database)?;
                let id=ensure(tx,&scope)?;
                let old:Option<(i64,String,String)>=tx.query_row("SELECT total,tail,updated FROM tuka_history WHERE scope=?",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(database)?;
                let pinned:bool=row.get(3).map_err(database)?;
                let archived:bool=row.get(4).map_err(database)?;
                let read:i64=row.get(5).map_err(database)?;
                let title=field(&state,"title");
                if old.as_ref().is_some_and(|(n,last,when)|*n==count&&last==&tail&&when==&stamp){
                    // Both automatic titles and explicit Go renames update
                    // state in place without touching the history timestamp.
                    tx.execute("UPDATE navigation SET pinned=?2,archived=?3,read_ms=?4,
                        title=?5,renamed=CASE WHEN title!=?5 THEN ?6 ELSE renamed END
                        WHERE scope=?1 AND (pinned!=?2 OR archived!=?3 OR read_ms!=?4 OR title!=?5)",
                        params![id,pinned,archived,read,if title.is_empty(){"新会话"}else{title},!title.is_empty()]).map_err(database)?;
                    continue
                }
                let mut lane=load(tx,id)?.unwrap_or_else(||Lane::empty(sid.clone()));
                let new_records=old.as_ref().is_none_or(|(n,last,_)|*n!=count||last!=&tail);
                let updated=timestamp(&stamp)?.timestamp_millis().max(0) as u64;
                let activity=state["_tukeActivityAtUnixMilli"].as_u64().filter(|v|*v>0).unwrap_or(updated);
                if new_records{
                    if let Some(wait)=&lane.waiting{
                        let settled=tx.query_row("SELECT EXISTS(SELECT 1 FROM tuka_hitl_questions q JOIN events e
                            ON e.app_name=q.app AND e.user_id=q.user AND e.session_id=q.sid AND e.invocation_id=q.inv
                            WHERE q.app=? AND q.user=? AND q.sid=? AND q.id=? AND q.phase='closed'
                            AND EXISTS(SELECT 1 FROM json_each(e.content,'$.parts') p
                                WHERE json_extract(p.value,'$.functionResponse.id')=q.call_id AND json_extract(p.value,'$.functionResponse.name')='ask_user'
                                AND json_extract(p.value,'$.functionResponse.response.status') IN('answered','cancelled','dismissed')))",
                            params![self.app,self.user,sid,wait.target],|r|r.get::<_,bool>(0)).map_err(database)?;
                        let anchored=tx.query_row("SELECT EXISTS(SELECT 1 FROM tuka_hitl_questions WHERE app=? AND user=? AND sid=? AND id=? AND phase IN('resuming','stopping','delivered','accepted'))",
                            params![self.app,self.user,sid,wait.target],|r|r.get::<_,bool>(0)).map_err(database)?;
                        if settled||anchored{lane.gate="ready".into();lane.waiting=None;}
                    }
                    if old.is_some()&&(lane.running()||lane.waiting.is_some()||lane.gate=="needs_review"){
                        // Two writers disagree about an unfinished effect.
                        // Never drop its receipt to make a new attempt possible.
                        return Err(Error::Unresolved)
                    }
                    if old.is_some(){

                        // The other executable continued this prefix. Its public
                        // snapshot is authoritative, including any new checkpoint.
                        tx.execute("DELETE FROM documents WHERE scope=? AND (name IN ('workspace.v1','calendar.v1','launcher.v1') OR name LIKE 'workspace.v1/%')",[id]).map_err(database)?;
                        tx.execute("UPDATE tuka_task_links SET digest=X'',native=X'' WHERE scope=?",[id]).map_err(database)?;
                        lane.epoch+=1;
                    }
                    index_events(tx,id,&self.app,&self.user,&sid,count,updated)?;
                    lane.last_finish=updated;
                    save(tx,id,&mut lane)?;
                }
                tx.execute("INSERT INTO navigation(scope,title,renamed,activity,pinned,archived,read_ms,running) VALUES(?,?,?,?,?,?,?,0)
                    ON CONFLICT(scope) DO UPDATE SET title=excluded.title,renamed=excluded.renamed,activity=excluded.activity,pinned=excluded.pinned,archived=excluded.archived,read_ms=excluded.read_ms",
                    params![id,if title.is_empty(){"新会话"}else{title},!title.is_empty(),activity,pinned,archived,read]).map_err(database)?;
                let conn=field(&state,"modelProvider");
                tx.execute("INSERT INTO model_bindings(scope,connection) VALUES(?,?) ON CONFLICT(scope) DO UPDATE SET connection=excluded.connection",params![id,conn]).map_err(database)?;
                tx.execute("INSERT INTO chat_choices(scope,model,thinking) VALUES(?,?,?) ON CONFLICT(scope) DO UPDATE SET model=excluded.model,thinking=excluded.thinking",
                    params![id,field(&state,"chatModelId"),field(&state,"chatThinkingLevel")]).map_err(database)?;
                let roots=state["workspaceRoots"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>();
                let project=field(&state,"projectId");
                if !project.is_empty()||!roots.is_empty(){
                    tx.execute("INSERT INTO workspace_bindings(scope,project,roots) VALUES(?,?,?) ON CONFLICT(scope) DO UPDATE SET project=excluded.project,roots=excluded.roots",params![id,project,serde_json::to_vec(&roots).map_err(|_|Error::Storage)?]).map_err(database)?;
                }
                let source=field(&state,"source");
                if !source.is_empty(){
                    tx.execute("INSERT INTO session_sources(scope,source) VALUES(?,?) ON CONFLICT(scope) DO UPDATE SET source=excluded.source",params![id,source]).map_err(database)?;
                    if matches!(source,"feishu"|"weixin"|"schedule"){
                        tx.execute("INSERT OR IGNORE INTO channel_sessions(scope) VALUES(?)",[id]).map_err(database)?;
                    }
                }
                if state["side_chat"].is_object(){links.push((id,state["side_chat"].clone()))}
                tx.execute("INSERT INTO tuka_history(scope,imported,total,tail,updated) VALUES(?1,?2,?2,?3,?4)
                    ON CONFLICT(scope) DO UPDATE SET total=excluded.total,tail=excluded.tail,updated=excluded.updated,
                    imported=CASE WHEN ?5 THEN excluded.imported ELSE tuka_history.imported END",params![id,count,tail,stamp,new_records]).map_err(database)?;
            }
            drop(rows);
            for (id,link) in links{
                let parent=field(&link,"parentSessionId");
                if parent.is_empty(){continue}
                let Some(parent)=scope_id(tx,&self.scope(parent))? else{continue};
                let after=field(&link,"forkAfterEventId");
                let at:i64=tx.query_row("SELECT COALESCE(max(revision),0) FROM journal WHERE scope=? AND event=?",params![id,after],|r|r.get(0)).map_err(database)?;
                tx.execute("INSERT OR REPLACE INTO side_chats(scope,parent,boundary,event,turns) VALUES(?,?,?,?,?)",
                    params![id,parent,at,after,link["forkTurnCount"].as_u64().unwrap_or(0)]).map_err(database)?;
            }
            crate::desktop::tasks::index_children(tx,&self.app,&self.user,&self.agent)?;
            self.index_runs(tx)?;
            self.pending_handoff(tx)?;
            crate::desktop::discard_changes(tx)
        })
    }
    /// Trust continuation bytes only under the connection we first bound.
    /// A changed endpoint/account naturally loses access to earlier signatures.
    pub fn bind_history(
        &self,
        sid: &str,
        connection: &str,
        route: &Route,
        thinking: &str,
    ) -> Result<()> {
        if self.store.files.is_none() {
            return Ok(());
        }
        let mut conn = self.store.conn.lock().map_err(|_| Error::Storage)?;
        let Some(id) = scope_id(&conn, &self.scope(sid))? else {
            return Ok(());
        };
        if conn.query_row("SELECT EXISTS(SELECT 1 FROM active_route WHERE scope=? AND connection=? AND provider=? AND signed=? AND mcp IS ? AND model=? AND thinking=?)",params![id,connection,route.provider,route.signed_parts,self.mcp_authority,route.model,thinking],|r|r.get::<_,bool>(0)).map_err(database)?{return Ok(())}
        let tx = conn.transaction().map_err(database)?;
        tx.execute(
            "INSERT OR REPLACE INTO active_route(scope,connection,provider,signed,mcp,model,thinking) VALUES(?,?,?,?,?,?,?)",
            params![id, connection, route.provider, route.signed_parts,self.mcp_authority,route.model,thinking],
        )
        .map_err(database)?;
        tx.execute("UPDATE tuka_history SET provider=?2,signed=?3 WHERE scope=?1 AND imported>0 AND provider='' AND EXISTS(SELECT 1 FROM model_bindings WHERE scope=?1 AND connection=?4)",params![id,route.provider,route.signed_parts,connection]).map_err(database)?;
        tx.commit().map_err(database)
    }
}
pub(crate) fn entries(
    conn: &Connection,
    id: i64,
    scope: &Scope,
    covered: u64,
) -> Result<Vec<Entry>> {
    let (n, provider, signed): (i64, String, bool) = conn
        .query_row(
            "SELECT imported,provider,signed FROM tuka_history WHERE scope=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(database)?;
    let archive = Archive::load(conn, scope, n)?;
    if archive.len() != n as usize {
        return Err(Error::Conflict);
    }
    let state = archive.state()?;
    let connection = field(&state, "modelProvider");
    let route = Route {
        provider,
        model: field(&state, "chatModelId").to_owned(),
        signed_parts: signed,
    };
    let binding = Binding {
        connection,
        route: &route,
        backend: if signed { "gemini" } else { connection },
        title: "",
        context: None,
    };
    let mut entries = archive.timeline(
        (!route.provider.is_empty() && !connection.is_empty()).then_some(&binding),
        covered,
    )?;
    handoff::restore_wait(conn, id, &mut entries)?;
    Ok(entries)
}

pub(crate) fn index_events(
    tx: &Transaction<'_>,
    id: i64,
    app: &str,
    user: &str,
    sid: &str,
    count: i64,
    updated: u64,
) -> Result<()> {
    tx.execute("DELETE FROM journal WHERE scope=?", [id])
        .map_err(database)?;
    tx.execute("INSERT INTO journal(scope,revision,event,run,body)
                        SELECT ?1,row_number() OVER(ORDER BY timestamp,id),id,COALESCE(NULLIF(TRIM(invocation_id),''),'metadata-'||id),X''
                        FROM events WHERE app_name=?2 AND user_id=?3 AND session_id=?4",
                        params![id,app,user,sid]).map_err(database)?;
    tx.execute("INSERT INTO tuka_event_links(scope,revision,event,stamp)
                        SELECT ?1,row_number() OVER(ORDER BY timestamp,id),id,timestamp FROM events WHERE app_name=?2 AND user_id=?3 AND session_id=?4",params![id,app,user,sid]).map_err(database)?;
    tx.execute(
        "UPDATE scopes SET revision=?,updated_ms=? WHERE id=?",
        params![count, updated, id],
    )
    .map_err(database)?;
    Ok(())
}
