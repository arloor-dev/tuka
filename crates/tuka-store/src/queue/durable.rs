//! The shared run tables describe the unfinished work independently of
//! which executable was last active. A committed input is not a new job.
use super::*;

fn decode_item(row: &rusqlite::Row<'_>) -> Result<Item> {
    let text = |i: usize| row.get::<_, String>(i).map_err(database);
    let mut state = text(3)?;
    let origin = text(4)?;
    let authority = text(5)?;
    let bytes: Option<Vec<u8>> = row.get(6).map_err(database)?;
    let mut input: Value = match bytes {
        Some(b) if !b.is_empty() => serde_json::from_slice(&b).map_err(|_| Error::Storage)?,
        _ => Value::Null,
    };
    let mut error = text(7)?;
    let mut version: u64 = row.get(1).map_err(database)?;
    let event = text(8)?;
    let phase = text(9)?;
    let next = match state.as_str() {
        "editing" => {
            if error.is_empty() {
                "queued"
            } else {
                "blocked"
            }
        }
        "converting" => "needs_review",
        "claimed" | "executing" if phase == "admitting" && event.is_empty() => "queued",
        "claimed" if phase == "stopping" && event.is_empty() => "cancelled",
        "claimed" | "executing" => "needs_review",
        _ => &state,
    };
    if next != state {
        version += 1;
        state = next.to_owned()
    }
    if !event.is_empty() || !input.is_object() {
        state = "needs_review".into();
        error = "interrupted".into();
        input = Value::Null;
    }
    let mut channel = None;
    if matches!(origin.as_str(), "feishu" | "weixin") {
        let get = |key: &str| input[key].as_str().unwrap_or_default().to_owned();
        channel = Some(channels::Route {
            platform: if origin == "feishu" {
                channels::Platform::Feishu
            } else {
                channels::Platform::Weixin
            },
            account: get("Account"),
            peer: get("Peer"),
            chat: get("Chat"),
            chat_type: get("ChatType"),
            thread: get("Thread"),
            source_id: get("SourceID"),
            workspace_file: get("WorkspaceFile"),
            file_digest: get("FileDigest"),
        });
        let images = input["Images"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| json!({"url":v["File"]["fileUri"],"mimeType":v["File"]["mimeType"]}))
            .collect::<Vec<_>>();
        input = json!({"message":input["message"],"images":images});
    }
    let lease = authority.strip_prefix("remote:").map(|token| {
        Uuid::parse_str(token)
            .unwrap_or_else(|_| Uuid::nil())
            .into_bytes()
    });
    if origin == "client" && !matches!(authority.as_str(), "local" | "local:mcp") && lease.is_none()
    {
        state = "blocked".into();
        error = "lease_expired".into();
    }
    Ok(Item {
        id: text(0)?,
        version,
        position: row.get(2).map_err(database)?,
        state,
        input,
        origin: if origin == "client" {
            String::new()
        } else {
            origin
        },
        channel,
        remote_lease: lease,
        media_bytes: row.get(10).map_err(database)?,
        previous_model: text(11)?,
        inherited_mcp: authority == "local:mcp",
        error,
        ..Default::default()
    })
}

impl Queue {
    pub(super) fn index_runs(&self, tx: &Transaction<'_>) -> Result<()> {
        let mut list=tx.prepare("SELECT r.sid,r.epoch,r.revision,r.position,r.gate,r.pause,r.last_finish,r.active,
            EXISTS(SELECT 1 FROM tuka_run_items i WHERE i.app=r.app AND i.user=r.user AND i.sid=r.sid
            AND i.state IN ('queued','editing','blocked','needs_review','converting','claimed','executing'))
            FROM tuka_run_sessions r LEFT JOIN scopes s ON s.app=r.app AND s.user=r.user AND s.session=r.sid AND s.agent=?3
            LEFT JOIN tuka_run_sync n ON n.scope=s.id
            WHERE r.app=?1 AND r.user=?2 AND (n.revision IS NULL OR r.revision!=n.revision)").map_err(database)?;
        let mut rows = list
            .query(params![self.app, self.user, self.agent])
            .map_err(database)?;
        while let Some(row) = rows.next().map_err(database)? {
            let sid: String = row.get(0).map_err(database)?;
            let scope = self.scope(&sid);
            let gate: String = row.get(4).map_err(database)?;
            let pending: bool = row.get(8).map_err(database)?;
            if gate == "deleted" || (!pending && scope_id(tx, &scope)?.is_none()) {
                continue;
            }
            let id = ensure(tx, &scope)?;
            let mut lane = load(tx, id)?.unwrap_or_else(|| Lane::empty(sid.clone()));
            if lane.running() {
                continue;
            }
            let revision: u64 = row.get(2).map_err(database)?;
            lane.epoch = row.get(1).map_err(database)?;
            lane.revision = lane.revision.max(revision);
            lane.position = row.get(3).map_err(database)?;
            lane.gate = if gate == "mutating" {
                "ready".into()
            } else {
                gate
            };
            lane.pause = row.get(5).map_err(database)?;
            lane.last_finish = row
                .get::<_, Option<u64>>(6)
                .map_err(database)?
                .unwrap_or(0)
                .max(lane.last_finish);
            lane.priority.clear();
            lane.queue.clear();
            let mut work=tx.prepare("SELECT i.item,i.version,i.position,i.state,i.origin,i.authority,i.payload,coalesce(i.error,''),coalesce(i.event,''),coalesce(a.phase,''),coalesce(i.media_bytes,0),coalesce(i.previous_model,'')
                FROM tuka_run_items i LEFT JOIN tuka_run_attempts a ON i.item=a.item AND a.phase!='terminal'
                WHERE i.app=? AND i.user=? AND i.sid=? AND i.state IN ('queued','editing','blocked','needs_review','converting','claimed','executing')
                ORDER BY i.position").map_err(database)?;
            let mut items = work
                .query(params![scope.app, scope.user, sid])
                .map_err(database)?;
            while let Some(r) = items.next().map_err(database)? {
                let item = decode_item(r)?;
                if item.state == "cancelled" {
                    continue;
                }
                if item.state == "needs_review" {
                    lane.gate = "needs_review".into()
                }
                if lane.queue.is_empty() && item.input.is_object() {
                    if let Some(model) = item.input["model"].as_str().filter(|m| !m.is_empty()) {
                        tx.execute(
                            "INSERT OR IGNORE INTO model_bindings(scope,connection) VALUES(?,?)",
                            params![id, model],
                        )
                        .map_err(database)?;
                    }
                    if let Some(chat) = item.input.get("chatModel").filter(|v| v.is_object()) {
                        tx.execute("INSERT OR IGNORE INTO chat_choices(scope,model,thinking) VALUES(?,?,?)",
                            params![id,chat["id"].as_str().unwrap_or_default(),chat["thinkingLevel"].as_str().unwrap_or_default()]).map_err(database)?;
                    }
                    if let Some(project) =
                        item.input["projectId"].as_str().filter(|p| !p.is_empty())
                        && self.store.desktop_projects
                    {
                        tx.execute("INSERT OR IGNORE INTO workspace_bindings(scope,project,roots) SELECT ?,id,CAST(roots AS BLOB) FROM projects WHERE id=? AND user_id=?",
                            params![id,project,scope.user]).map_err(database)?;
                    }
                }
                lane.queue.push(item);
            }
            if !lane.queue.is_empty() && lane.pause.is_empty() {
                lane.pause = "restart".into()
            }
            let active: String = row.get(7).map_err(database)?;
            if !active.is_empty() {
                lane.last_error = Some((RunId(active), "interrupted".into()));
                lane.last_error_detail = None;
                lane.last_cancelled = false;
                if lane.pause.is_empty() {
                    lane.pause = "restart".into()
                }
            }
            if lane.gate=="waiting_for_user"&&lane.waiting.is_none()&& !tx.query_row("SELECT EXISTS(SELECT 1 FROM tuka_hitl_questions WHERE app=? AND user=? AND sid=? AND phase IN ('collecting','accepted','resuming','stopping','delivered'))",
                params![scope.app,scope.user,sid],|r|r.get::<_,bool>(0)).map_err(database)?{lane.gate="ready".into();}
            tx.execute("INSERT INTO lanes(scope,state,revision,pending,updated_ms) VALUES(?,?,?,?,?)
                ON CONFLICT(scope) DO UPDATE SET state=excluded.state,revision=excluded.revision,pending=excluded.pending,updated_ms=excluded.updated_ms",
                params![id,serde_json::to_vec(&lane).map_err(|_|Error::Storage)?,lane.revision,lane.pending(),now_ms()]).map_err(database)?;
            catalog::save_lane(tx, id, &lane)?;
            tx.execute(
                "INSERT OR REPLACE INTO tuka_run_sync(scope,revision) VALUES(?,?)",
                params![id, revision],
            )
            .map_err(database)?;
            if !row.get::<_, String>(7).map_err(database)?.is_empty() || pending {
                tx.execute("UPDATE tuka_run_attempts SET phase='terminal',outcome='interrupted',finished=? WHERE app=? AND user=? AND sid=? AND phase!='terminal'",
                    params![now_ms(),scope.app,scope.user,sid]).map_err(database)?;
                lane.revision += 1;
                publish(tx, id, &scope, &lane)?;
                tx.execute(
                    "UPDATE lanes SET revision=?,state=? WHERE scope=?",
                    params![
                        lane.revision,
                        serde_json::to_vec(&lane).map_err(|_| Error::Storage)?,
                        id
                    ],
                )
                .map_err(database)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn flush(tx: &Transaction<'_>) -> Result<()> {
    let mut list=tx.prepare_cached("SELECT DISTINCT s.id,s.app,s.user,s.session,s.agent FROM changed_lane d JOIN scopes s ON s.id=d.scope").map_err(database)?;
    let mut rows = list.query([]).map_err(database)?;
    let mut changed = false;
    while let Some(row) = rows.next().map_err(database)? {
        changed = true;
        let id = row.get(0).map_err(database)?;
        let s = Scope {
            app: row.get(1).map_err(database)?,
            user: row.get(2).map_err(database)?,
            session: row.get(3).map_err(database)?,
            agent: row.get(4).map_err(database)?,
        };
        if let Some(lane) = load(tx, id)? {
            publish(tx, id, &s, &lane)?
        }
    }
    if changed {
        tx.execute("DELETE FROM changed_lane", [])
            .map_err(database)?;
    }
    Ok(())
}
fn item(tx: &Transaction<'_>, s: &Scope, i: &Item, phase: &str, event: &str) -> Result<()> {
    if i.id.is_empty() {
        return Ok(());
    }
    let mut payload = i.input.clone();
    let authority = if let Some(route) = &i.channel {
        let images=i.input["images"].as_array().into_iter().flatten()
            .map(|v|json!({"File":{"fileUri":v["url"],"mimeType":v["mimeType"]},"Width":v["width"],"Height":v["height"]})).collect::<Vec<_>>();
        payload = json!({"message":i.input["message"],"Account":route.account,"Peer":route.peer,"Chat":route.chat,
            "ChatType":route.chat_type,"Thread":route.thread,"SourceID":route.source_id,"WorkspaceFile":route.workspace_file,
            "FileDigest":route.file_digest,"Images":images});
        format!(
            "{:x}",
            Sha256::digest(
                json!([
                    i.origin,
                    route.account,
                    route.peer,
                    route.chat,
                    route.thread
                ])
                .to_string()
            )
        )
    } else if let Some(lease) = i.remote_lease {
        format!("remote:{}", Uuid::from_bytes(lease))
    } else if i.origin == "schedule" {
        "schedule".into()
    } else if i.mcp_authority.is_some() || i.inherited_mcp {
        "local:mcp".into()
    } else {
        "local".into()
    };
    let bytes = if phase == "waiting_for_user" || payload.is_null() {
        None
    } else {
        Some(serde_json::to_vec(&payload).map_err(|_| Error::Storage)?)
    };
    let origin = if i.origin.is_empty() {
        "client"
    } else {
        &i.origin
    };
    let new_session = i.position == 1 && i.input["sessionId"].as_str().is_none_or(str::is_empty);
    let updated=tx.execute("INSERT INTO tuka_run_items(app,user,sid,item,position,version,state,payload,origin,authority,is_new,media_bytes,event,error,editor,expiry,queued_at,previous_model)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(item) DO UPDATE SET version=max(version,excluded.version),position=excluded.position,state=excluded.state,
        payload=excluded.payload,error=excluded.error,previous_model=excluded.previous_model,editor=excluded.editor,expiry=excluded.expiry,
        event=CASE WHEN excluded.event='' THEN event ELSE excluded.event END,authority=excluded.authority
        WHERE app=excluded.app AND user=excluded.user AND sid=excluded.sid",
        params![s.app,s.user,s.session,i.id,i.position,i.version,phase,bytes,origin,authority,new_session,i.media_bytes,event,i.error,i.editor,i.expires,now_ms(),i.previous_model]).map_err(database)?;
    if updated != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn publish(tx: &Transaction<'_>, id: i64, s: &Scope, l: &Lane) -> Result<()> {
    let active = l.active.as_ref().map_or("", |a| a.run.0.as_str());
    let now = now_ms();
    let old = tx
        .query_row(
            "SELECT active FROM tuka_run_sessions WHERE app=? AND user=? AND sid=?",
            params![s.app, s.user, s.session],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(database)?
        .unwrap_or_default();
    if !old.is_empty() && active != old {
        let error = l
            .last_error
            .as_ref()
            .filter(|(r, _)| r.0 == old)
            .map_or("", |(_, e)| e.as_str());
        let outcome = if l.waiting.is_some() {
            "waiting_for_user"
        } else if !error.is_empty() {
            "error"
        } else if l.last_cancelled {
            "cancelled"
        } else {
            "completed"
        };
        tx.execute("UPDATE tuka_run_attempts SET phase='terminal',outcome=?,error=?,finished=? WHERE app=? AND user=? AND sid=? AND run=? AND phase!='terminal'",
            params![outcome,error,now,s.app,s.user,s.session,old]).map_err(database)?;
        tx.execute("UPDATE tuka_run_items SET state=?,version=version+1,payload=NULL,error=?,previous_model='' WHERE app=? AND user=? AND sid=? AND item=(SELECT item FROM tuka_run_attempts WHERE run=?) AND state IN ('claimed','executing')",
            params![outcome,error,s.app,s.user,s.session,old]).map_err(database)?;
    }
    // On the actual user INSERT the shared evidence trigger owns the
    // transition from an empty attempt.event to the committed ID and advances
    // the public revision exactly once. Do not pre-claim the receipt here.
    let admitting = if let Some(a) = &l.active
        && (!a.item.id.is_empty() || a.kind == "legacy")
        && let Some(event) = &a.event
    {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM changed_scope d JOIN journal j USING(scope,revision)
            WHERE d.scope=? AND j.event=? AND j.run=?)",
            params![id, event, active],
            |r| r.get::<_, bool>(0),
        )
        .map_err(database)?
    } else {
        false
    };
    let revision = l
        .revision
        .checked_sub(u64::from(admitting))
        .ok_or(Error::Conflict)?;
    tx.execute("INSERT INTO tuka_run_sessions(app,user,sid,revision,epoch,position,gate,pause,active,priority,updated,last_finish,served)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(app,user,sid) DO UPDATE SET revision=excluded.revision,epoch=excluded.epoch,position=excluded.position,gate=excluded.gate,
        pause=excluded.pause,active=excluded.active,priority=excluded.priority,updated=excluded.updated,last_finish=excluded.last_finish,
        served=CASE WHEN excluded.active!='' THEN excluded.served ELSE served END",
        params![s.app,s.user,s.session,revision,l.epoch,l.position,l.gate,l.pause,active,l.priority,now,l.last_finish,now]).map_err(database)?;
    if let Some(a) = &l.active {
        let phase = if a.phase == "claimed" {
            "admitting"
        } else {
            &a.phase
        };
        let event = if admitting {
            ""
        } else {
            a.event.as_deref().unwrap_or_default()
        };
        item(
            tx,
            s,
            &a.item,
            if event.is_empty() {
                "claimed"
            } else {
                "executing"
            },
            event,
        )?;
        let changed=tx.execute("INSERT INTO tuka_run_attempts(app,user,sid,run,item,epoch,kind,phase,boot,started,finished,outcome,error,event,committed_at)
            VALUES(?,?,?,?,?,?,?,?,'rust',?,0,'','',?,?)
            ON CONFLICT(run) DO UPDATE SET phase=excluded.phase,event=excluded.event,
            committed_at=CASE WHEN committed_at=0 THEN excluded.committed_at ELSE committed_at END,finished=0,outcome='',error=''
            WHERE app=excluded.app AND user=excluded.user AND sid=excluded.sid",
            params![s.app,s.user,s.session,active,a.item.id,l.epoch,a.kind,phase,now,event,if event.is_empty(){0}else{now}]).map_err(database)?;
        if changed != 1 {
            return Err(Error::Conflict);
        }
        if !a.item.id.is_empty() {
            tx.execute("UPDATE tuka_run_operations SET run=? WHERE app=? AND user=? AND sid=? AND item=? AND result='accepted'",
                params![active,s.app,s.user,s.session,a.item.id]).map_err(database)?;
        }
    }
    if let Some(w) = &l.waiting {
        item(
            tx,
            s,
            &w.flight.item,
            "waiting_for_user",
            w.flight.event.as_deref().unwrap_or_default(),
        )?;
    }
    // A manual settlement may expose a question from the interrupted tool
    // batch. Link it to the existing attempt, without recreating a FIFO item.
    if let Some(flight) = l
        .active
        .as_ref()
        .or_else(|| l.waiting.as_ref().map(|w| &w.flight))
        && flight.kind == "resume"
        && flight.item.id.is_empty()
    {
        let state = if l.running() {
            "executing"
        } else {
            "waiting_for_user"
        };
        tx.execute(
            "UPDATE tuka_run_items SET state=?,version=version+1,error=''
             WHERE app=? AND user=? AND sid=? AND item=(SELECT item FROM tuka_run_attempts WHERE run=?)
             AND state IN ('error','waiting_for_user','executing') AND state!=?",
            params![state, s.app, s.user, s.session, flight.run.0, state],
        ).map_err(database)?;
        if !l.running() {
            tx.execute(
                "UPDATE tuka_run_attempts SET outcome='waiting_for_user',error=''
                 WHERE app=? AND user=? AND sid=? AND run=? AND outcome='error'",
                params![s.app, s.user, s.session, flight.run.0],
            )
            .map_err(database)?;
        }
    }
    for entry in &l.queue {
        item(tx, s, entry, &entry.state, "")?
    }
    let ids = l
        .queue
        .iter()
        .map(|i| &i.id)
        .chain(l.active.iter().map(|a| &a.item.id))
        .collect::<Vec<_>>();
    tx.execute("UPDATE tuka_run_items SET state='cancelled',version=version+1,payload=NULL WHERE app=? AND user=? AND sid=?
        AND state IN ('queued','editing','blocked','needs_review','converting','claimed','executing')
        AND item NOT IN(SELECT value FROM json_each(?))
        AND item NOT IN(SELECT item FROM tuka_run_attempts WHERE run=? AND phase!='terminal')",
        params![s.app,s.user,s.session,json!(ids).to_string(),active]).map_err(database)?;
    tx.execute(
        "INSERT OR REPLACE INTO tuka_run_sync(scope,revision) VALUES(?,?)",
        params![id, l.revision],
    )
    .map_err(database)?;
    Ok(())
}
