use super::*;

impl Writer<'_> {
    fn confirm(
        &mut self,
        tx: &rusqlite::Transaction<'_>,
        entry: &Entry,
        request: &str,
        message: &Message,
        cancelled: bool,
    ) -> Result<()> {
        let s = self.scope;
        // A batch can contain several ask_user calls. Only the first has a
        // legacy confirmation row. Each later question is anchored to the
        // preceding resolution, but still belongs to this submission.
        if cancelled {
            tx.execute("UPDATE tuka_run_attempts SET outcome='cancelled',finished=?
                WHERE app=? AND user=? AND sid=? AND run=? AND phase='terminal' AND outcome='waiting_for_user'",
                params![entry.time_ms,s.app,s.user,s.session,entry.run.0]).map_err(database)?;
            tx.execute(
                "UPDATE tuka_run_items SET state='cancelled',version=version+1
                WHERE app=? AND user=? AND sid=? AND state='waiting_for_user'
                AND item=(SELECT item FROM tuka_run_attempts WHERE run=?)",
                params![s.app, s.user, s.session, entry.run.0],
            )
            .map_err(database)?;
        }
        let Some((confirm_id,call))=tx.query_row("SELECT confirm_id,call_id FROM tuka_hitl_questions
            WHERE app=? AND user=? AND sid=? AND id=? AND inv=? AND phase IN ('collecting','accepted','resuming','stopping')",
            params![s.app,s.user,s.session,request,entry.run.0],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional().map_err(database)? else{return Ok(())};
        let mut result = message
            .blocks
            .iter()
            .find_map(|b| match &b.content {
                Content::Result(reply) if reply.name == "ask_user" && reply.id.0 == call => {
                    serde_json::from_str::<Value>(&reply.body).ok()
                }
                _ => None,
            })
            .ok_or(Error::Conflict)?;
        if let Some(answers) = result["answers"].as_array_mut() {
            for obj in answers.iter_mut().filter_map(Value::as_object_mut) {
                for (from, to) in [("question_id", "questionId"), ("custom_text", "customText")] {
                    if let Some(value) = obj.remove(from) {
                        obj.insert(to.into(), value);
                    }
                }
            }
        }
        if let Some(obj) = result.as_object_mut()
            && let Some(reason) = obj.remove("note")
        {
            obj.insert("reason".into(), reason);
        }
        let exists=tx.query_row("SELECT EXISTS(SELECT 1 FROM events WHERE app_name=? AND user_id=? AND session_id=? AND invocation_id=?
            AND author='user' AND json_extract(content,'$.parts[0].functionResponse.id')=?)",
            params![s.app,s.user,s.session,entry.run.0,confirm_id],|r|r.get::<_,bool>(0)).map_err(database)?;
        if !exists {
            let at = self.next(entry)?;
            let mut row = self.event(entry, at);
            row[0] = Field::Text(uuid::Uuid::new_v4().to_string());
            row[5] = Field::Text("user".into());
            let response = if cancelled {
                json!({"confirmed":false})
            } else {
                json!({"confirmed":true,"payload":{"type":"tuka.ask_user.v1","requestId":request}})
            };
            row[15]=Field::Text(json!({"role":"user","parts":[{"functionResponse":{"id":confirm_id,"name":"adk_request_confirmation","response":response}}]}).to_string());
            self.rows.push(row);
        }
        tx.execute("UPDATE tuka_hitl_questions SET phase='closed',answer=?,reason=? WHERE app=? AND user=? AND sid=? AND id=?",
            params![result.to_string(),if cancelled{"cancelled"}else{""},s.app,s.user,s.session,request]).map_err(database)?;
        tx.execute("UPDATE tuka_run_sessions SET gate='ready',revision=revision+1 WHERE app=? AND user=? AND sid=? AND gate='waiting_for_user'",
            params![s.app,s.user,s.session]).map_err(database)?;
        tx.execute("UPDATE tuka_run_items SET state=? WHERE app=? AND user=? AND sid=? AND state='waiting_for_user' AND event IN
            (SELECT id FROM events WHERE app_name=? AND user_id=? AND session_id=? AND invocation_id=? AND author='user')",
            params![if cancelled{"cancelled"}else{"completed"},s.app,s.user,s.session,s.app,s.user,s.session,entry.run.0]).map_err(database)?;
        Ok(())
    }
}

// Live writes use the same wire encoding as offline exports. No scan of
// previous message bodies, including for a checkpoint on a long session.
pub(crate) fn append(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    entry: &Entry,
    connection: &str,
    signed: bool,
) -> Result<()> {
    let stamp = |sql: &str, hi: u64| -> Result<Option<DateTime<Utc>>> {
        tx.query_row(sql, params![id, hi], |row| row.get::<_, String>(0))
            .optional()
            .map_err(database)?
            .as_deref()
            .map(timestamp)
            .transpose()
    };
    let last = |hi| {
        stamp(
            "SELECT stamp FROM tuka_event_links WHERE scope=? AND revision<=? ORDER BY revision DESC,stamp DESC LIMIT 1",
            hi,
        )
    };
    let first = tx
        .query_row(
            "SELECT event FROM tuka_event_links WHERE scope=? ORDER BY revision,stamp LIMIT 1",
            [id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(database)?;
    // SQLite orders the Go driver's DATETIME text lexicographically. Continue
    // its numeric offset for this session, even across a local zone change.
    let previous:Option<String>=tx.query_row("SELECT stamp FROM tuka_event_links WHERE scope=? ORDER BY revision DESC,stamp DESC LIMIT 1",[id],|r|r.get(0)).optional().map_err(database)?;
    let zone = previous
        .as_deref()
        .and_then(|last| DateTime::parse_from_str(last, "%Y-%m-%d %H:%M:%S%.f%:z").ok())
        .map(|v| *v.offset())
        .unwrap_or_else(|| *chrono::Local::now().offset());
    let mut writer = Writer {
        scope: &entry.scope,
        inherited: 0,
        first: vec![],
        end: vec![],
        rows: vec![],
        last: previous
            .as_deref()
            .map(timestamp)
            .transpose()?
            .map_or(-1, |dt| dt.timestamp_micros()),
        async_owner: async_owner(&entry.scope, first.as_deref().unwrap_or(&entry.id.0))?,
    };
    let range = if let Change::Summary { through, .. } = &entry.change {
        Some((stamp("SELECT stamp FROM tuka_event_links WHERE scope=? AND revision<=? ORDER BY revision,stamp LIMIT 1",*through)?.ok_or(Error::Conflict)?,
              last(*through)?.ok_or(Error::Conflict)?))
    } else {
        None
    };
    let provider = entry
        .message()
        .and_then(|m| m.blocks.iter().find_map(|b| b.replay.as_ref()))
        .map(|r| r.provider.clone())
        .unwrap_or_default();
    let route = Route {
        provider,
        model: String::new(),
        signed_parts: signed,
    };
    let binding = Binding {
        connection,
        route: &route,
        backend: if signed { "gemini" } else { connection },
        title: "",
        context: None,
    };
    let resolved = if let Change::Resolved { message, .. } = &entry.change {
        Some(message.clone())
    } else {
        None
    };
    if let Change::Resolved {
        target,
        message,
        kind_of_reply,
        ..
    } = &entry.change
    {
        writer.confirm(
            tx,
            entry,
            &target.0,
            message,
            *kind_of_reply == tuka_runtime::ReplyKind::Cancelled,
        )?;
    }
    writer.push(entry, &binding, resolved, range)?;
    writer.mark_input(tx, entry)?;
    writer.question(tx, id, entry, connection)?;
    let Some(row) = writer.rows.last_mut() else {
        return Ok(());
    };
    match &entry.change {
        Change::Model { .. } => {
            let mut m = json_field(&row[17])?;
            m["response_id"] = json!(format!("{}:{}", entry.run.0, entry.revision));
            row[17] = Field::Text(m.to_string());
        }
        Change::Results {
            message, outcomes, ..
        } => {
            let waiting: Vec<_> = message
                .blocks
                .iter()
                .filter_map(|b| match &b.content {
                    Content::Result(reply) => Some(&reply.id),
                    _ => None,
                })
                .zip(outcomes)
                .filter_map(|(id, v)| (*v == Outcome::Question).then_some(id))
                .collect();
            if !waiting.is_empty() {
                row[7] = Field::Text(json!(waiting).to_string())
            }
        }
        Change::Summary {
            through,
            event_count,
            live_head,
            idle,
            ..
        } => {
            let mut m = json_field(&row[17])?;
            let record = &mut m["tuka.compaction.record"];
            record["trigger"] = json!(if idle.is_some() {
                "idle"
            } else if live_head.is_some() {
                "threshold"
            } else {
                "manual"
            });
            record["event_count"] = json!(if *event_count > 0 {
                event_count
            } else {
                through
            });
            row[17] = Field::Text(m.to_string());
            if let Some(head)=live_head
                && let Some((run,stamp))=tx.query_row("SELECT j.run,l.stamp FROM tuka_event_links l JOIN journal j USING(scope,revision)
                    WHERE l.scope=? AND l.event=? AND l.revision<=?",params![id,head.0,through],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional().map_err(database)?{
                let mut actions=json_field(&row[6])?;
                actions["compaction"]["excludedEvents"]=json!([{"invocationId":run,"timestamp":iso(timestamp(&stamp)?)}]);
                row[6]=Field::Blob(actions.to_string().into_bytes());
            }
        }
        _ => (),
    }
    let mut insert = tx
        .prepare_cached(&format!(
            "INSERT INTO events({EVENT}) VALUES({})",
            vec!["?"; EVENT.split(',').count()].join(",")
        ))
        .map_err(database)?;
    for mut row in writer.rows {
        let at = timestamp(str_field(&row[14])?)?;
        row[14] = Field::Text(
            at.with_timezone(&zone)
                .format("%Y-%m-%d %H:%M:%S%.6f%:z")
                .to_string(),
        );
        insert.execute(params_from_iter(&row)).map_err(database)?;
        tx.execute(
            "INSERT INTO tuka_event_links(scope,revision,event,stamp) VALUES(?,?,?,?)",
            params![id, entry.revision, row[0], row[14]],
        )
        .map_err(database)?;
    }
    crate::desktop::tasks::acknowledge(tx, id, entry)
}
impl Writer<'_> {
    fn question(
        &mut self,
        tx: &rusqlite::Transaction<'_>,
        scope: i64,
        e: &Entry,
        connection: &str,
    ) -> Result<()> {
        let Change::Question { calls } = &e.change else {
            return Ok(());
        };
        let Some(target) = calls.first() else {
            return Err(Error::Conflict);
        };
        let mut input = None;
        let mut original = None;
        let mut stmt=tx.prepare("SELECT body FROM journal WHERE scope=? AND run=? AND revision<? ORDER BY revision DESC").map_err(database)?;
        let mut prior = stmt
            .query(params![scope, e.run.0, e.revision])
            .map_err(database)?;
        while let Some(row) = prior.next().map_err(database)? {
            let bytes: Vec<u8> = row.get(0).map_err(database)?;
            if bytes.is_empty() {
                continue;
            }
            let entry: Entry = serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?;
            if let Change::User { origin, .. } = entry.change {
                input = Some(origin);
                break;
            }
            if original.is_none()
                && matches!(entry.change, Change::Model { .. })
                && let Some(call) = entry.calls().find(|c| c.id == *target)
            {
                original = Some((entry.id.clone(), call.clone()));
            }
        }
        let (anchor, call) = original.ok_or(Error::Conflict)?;
        let input = input.ok_or(Error::Conflict)?;
        let s = self.scope;
        let at = self.next(e)?;
        let mut row = self.event(e, at);
        let id = format!("adk-{}", uuid::Uuid::new_v4());
        let prompt = json!({"hint":"Answer the pending question","confirmed":false,"payload":{"requestId":e.id,"type":"tuka.ask_user.v1"}});
        let original = json!({"name":call.name,"args":serde_json::from_str::<Value>(&call.arguments).map_err(|_|Error::Protocol)?,"id":call.id});
        let control = json!({"id":id,"name":"adk_request_confirmation","args":{"toolConfirmation":prompt,"originalFunctionCall":original}});
        row[7] = Field::Text(json!([id]).to_string());
        row[15] =
            Field::Text(json!({"role":"model","parts":[{"functionCall":control}]}).to_string());
        let questions = tuka_runtime::question::questions(&call)?;
        let question = json!({"requestId":e.id,"sessionId":s.session,"userId":s.user,"invocationId":e.run,"callId":call.id,"questions":questions,"createdAt":iso(at)});
        let (state,selected,thinking):(String,String,String)=tx.query_row("SELECT state,coalesce(r.model,''),coalesce(r.thinking,'') FROM sessions LEFT JOIN active_route r ON r.scope=? WHERE app_name=? AND user_id=? AND id=?",
            params![scope,s.app,s.user,s.session],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(database)?;
        let state: Value = serde_json::from_str(&state).map_err(|_| Error::Storage)?;
        let mut source = json!({"Async":input.async_tasks,"Plan":input.plan,"Remote":input.remote_lease.is_some(),
            "Provider":connection,"Channel":"desktop","Model":if !selected.is_empty(){selected.as_str()}else{state["chatModelId"].as_str().unwrap_or_default()},
            "Thinking":if !thinking.is_empty(){thinking.as_str()}else{state["chatThinkingLevel"].as_str().unwrap_or_default()},"LocalAdmin":input.remote_lease.is_none()&&s.user=="local",
            "LocalMCP":input.mcp_authority.is_some()});
        if let Some(lease) = input.remote_lease {
            source["AsyncLease"] = json!(uuid::Uuid::from_bytes(lease).to_string())
        }
        if let Some(route) = crate::queue::question_route(tx, scope)? {
            source["LocalAdmin"] = json!(false);
            source["LocalMCP"] = json!(false);
            source["Channel"] = json!(route.platform.name());
            source["Account"] = json!(route.account);
            source["Peer"] = json!(route.peer);
            source["Chat"] = json!(route.chat);
            source["ChatType"] = json!(route.chat_type);
            source["Thread"] = json!(route.thread);
            source["Message"] = json!(route.source_id);
        }
        tx.execute("UPDATE events SET long_running_tool_ids_json=NULL,actions=CAST(json_set(CAST(actions AS TEXT),'$.requestedToolConfirmations',json(?1),'$.skipSummarization',json('true')) AS BLOB)
            WHERE app_name=?2 AND user_id=?3 AND session_id=?4 AND id=(SELECT event FROM journal WHERE scope=?5 AND revision=?6)",
            params![json!({(call.id.0.clone()):prompt}).to_string(),s.app,s.user,s.session,scope,e.revision-1]).map_err(database)?;
        tx.execute("INSERT INTO tuka_hitl_questions(app,user,sid,id,orig_event,call_id,inv,question,origin,confirm_id,confirm_event,ready,visible)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,1,1)",params![s.app,s.user,s.session,e.id.0,anchor.0,call.id.0,e.run.0,question.to_string(),source.to_string(),id,e.id.0]).map_err(database)?;
        self.rows.push(row);
        Ok(())
    }

    fn mark_input(&mut self, tx: &rusqlite::Transaction<'_>, e: &Entry) -> Result<()> {
        if !e.is_input() {
            return Ok(());
        }
        let mut user = self.rows.pop().ok_or(Error::Storage)?;
        let mut body = json_field(&user[15])?;
        body["parts"][0]["partMetadata"]["tuka.turn.input.v1"] = json!(e.run);
        user[15] = Field::Text(body.to_string());
        if !matches!(&e.change,Change::User{origin,..} if origin.steered) && let Some((item,epoch))=tx.query_row("SELECT item,epoch FROM tuka_run_attempts WHERE app=? AND user=? AND sid=? AND run=?",
            params![self.scope.app,self.scope.user,self.scope.session,e.run.0],|r|Ok((r.get::<_,String>(0)?,r.get::<_,u64>(1)?))).optional().map_err(database)?{
            user[17]=Field::Text(json!({"tuka_run_input_v1":{"item":item,"epoch":epoch,"run":e.run,"sid":self.scope.session}}).to_string());
        }
        // Original storage order is input followed by marked snapshots.
        // The model projection rotates these rows, leaving timestamps intact.
        let mut when = user[14].clone();
        for snapshot in self.rows.iter_mut().rev() {
            std::mem::swap(&mut when, &mut snapshot[14])
        }
        user[14] = when;
        self.rows.insert(0, user);
        Ok(())
    }
}
