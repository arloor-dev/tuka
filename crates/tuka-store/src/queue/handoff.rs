//! Recover a persisted question at its confirmed input barrier. Never retry
//! the tool batch which led to the question, even on a stale checkpoint.
use super::*;
use tuka_runtime::checkpoint::{Evidence, Recovery as Decision};
use tuka_runtime::message::CallId;
use tuka_runtime::{Origin, SavedWait, message::MessageId};

fn field(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_string()
}

fn channel(v: &Value) -> Option<channels::Route> {
    let platform = match v["Channel"].as_str()? {
        "feishu" => channels::Platform::Feishu,
        "weixin" => channels::Platform::Weixin,
        _ => return None,
    };
    Some(channels::Route {
        platform,
        account: field(v, "Account"),
        peer: field(v, "Peer"),
        chat: field(v, "Chat"),
        chat_type: field(v, "ChatType"),
        thread: field(v, "Thread"),
        source_id: field(v, "Message"),
        workspace_file: String::new(),
        file_digest: String::new(),
    })
}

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
            let origin: Value = serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
            let model: Value = serde_json::from_str(&col(12)?).unwrap_or_default();
            let control: Value = serde_json::from_str(&col(13)?).unwrap_or_default();
            let expected = model["parts"].as_array().and_then(|parts| {
                parts
                    .iter()
                    .map(|p| &p["functionCall"])
                    .find(|f| f["name"] == "ask_user" && f["id"] == call)
            });
            let anchored: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM journal WHERE scope=? AND event=? AND run=?)",
                    params![id, event, run],
                    |r| r.get(0),
                )
                .map_err(database)?;
            let long: Vec<String> = serde_json::from_str(&col(16)?).unwrap_or_default();
            let phase = col(11)?;
            let answered = !col(15)?.is_empty();
            let valid = anchored
                && long.contains(&confirmation)
                && r.get::<_, bool>(9).map_err(database)?
                && r.get::<_, bool>(10).map_err(database)?
                && expected.is_some_and(|input| {
                    control["parts"].as_array().is_some_and(|parts| {
                        parts.iter().any(|p| {
                            let c = &p["functionCall"];
                            c["id"] == confirmation
                                && c["name"] == "adk_request_confirmation"
                                && c["args"]["originalFunctionCall"] == *input
                                && c["args"]["toolConfirmation"]["payload"]["requestId"] == request
                        })
                    })
                });
            let decision = if valid {
                let mut evidence = inspect(
                    tx,
                    id,
                    &self.scope(&col(14)?),
                    &original,
                    &run,
                    &confirmation,
                    &call,
                )?;
                evidence.unknown_effect |= phase == "delivered" && evidence.result.is_none();
                evidence.recovery(&CallId(call.clone()), answered, true)
            } else {
                Decision::NeedsReview
            };
            if decision == Decision::Completed && origin["Channel"] == "desktop" {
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
                lane.gate = "needs_review".into();
                lane.pause = "restart".into();
                save(tx, id, &mut lane)?;
                continue;
            }
            tx.execute("INSERT INTO tuka_prior_wait(scope,revision,request,original,call_id,origin) VALUES(?,?,?,?,?,?)",
                params![id,rev,request,original,call,raw]).map_err(database)?;
            let mut flight = Flight::resuming(tx, id, RunId(run))?;
            flight.item.channel = channel(&origin);
            flight.item.origin = field(&origin, "Channel");
            if origin["Remote"] == true {
                flight.item.remote_lease = Some(
                    Uuid::parse_str(&field(&origin, "AsyncLease"))
                        .unwrap_or_else(|_| Uuid::nil())
                        .into_bytes(),
                );
            }
            lane.gate = "waiting_for_user".into();
            lane.waiting = Some(Wait {
                flight,
                target: request,
            });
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
    let call = entries
        .iter()
        .find(|e| e.id.0 == original)
        .and_then(|e| e.calls().find(|c| c.name == "ask_user" && c.id.0 == call))
        .cloned()
        .ok_or(Error::Conflict)?;
    let entry = entries
        .get_mut(rev.checked_sub(1).ok_or(Error::Conflict)?)
        .ok_or(Error::Conflict)?;
    let Change::Saved(saved) = &mut entry.change else {
        return Err(Error::Conflict);
    };
    let source: Value = serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
    let local =
        source["Remote"] != true && source["Channel"] == "desktop" && entry.scope.user == "local";
    let origin = Origin {
        async_tasks: source["Async"] == true,
        plan: source["Plan"] == true,
        mcp_authority: if local && source["LocalMCP"] == true {
            conn.query_row("SELECT mcp FROM active_route WHERE scope=?", [id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(database)?
            .flatten()
        } else {
            None
        },
        remote_lease: (source["Remote"] == true).then(|| {
            Uuid::parse_str(&field(&source, "AsyncLease"))
                .unwrap_or_else(|_| Uuid::nil())
                .into_bytes()
        }),
        ..Default::default()
    };
    saved.waiting = Some(SavedWait {
        request: MessageId(request),
        original: MessageId(original),
        call,
        origin,
    });
    saved.visible = false;
    Ok(())
}
fn inspect(
    tx: &Transaction<'_>,
    id: i64,
    s: &Scope,
    original: &str,
    run: &str,
    confirmation: &str,
    call: &str,
) -> Result<Evidence> {
    let mut query=tx.prepare("SELECT e.id,e.author,e.invocation_id,e.content,e.turn_complete FROM tuka_event_links l JOIN events e
        ON e.app_name=?1 AND e.user_id=?2 AND e.session_id=?3 AND e.id=l.event
        WHERE l.scope=?4 AND l.revision>=(SELECT revision FROM tuka_event_links WHERE scope=?4 AND event=?5)
        AND ifnull(e.partial,0)=0 AND ifnull(e.branch,'')='' AND ifnull(e.isolation_scope,'')='' AND content IS NOT NULL
        ORDER BY l.revision").map_err(database)?;
    let mut rows = query
        .query(params![s.app, s.user, s.session, id, original])
        .map_err(database)?;
    let mut open = std::collections::HashSet::new();
    let mut ev = Evidence::default();
    let mut last = None;
    while let Some(row) = rows.next().map_err(database)? {
        let eid: String = row.get(0).map_err(database)?;
        let author: String = row.get(1).map_err(database)?;
        let inv: String = row.get(2).map_err(database)?;
        let body: Value = serde_json::from_str(&row.get::<_, String>(3).map_err(database)?)
            .map_err(|_| Error::Storage)?;
        let mut input = false;
        for p in body["parts"].as_array().into_iter().flatten() {
            let res = &p["functionResponse"];
            if author == "user"
                && res["name"] == "adk_request_confirmation"
                && res["id"] == confirmation
            {
                ev.unknown_effect |= inv != run || ev.input.is_some() || ev.confirmation.is_none();
                ev.input = Some(MessageId(eid.clone()));
                input = true;
            }
            if inv != run || author != s.agent {
                continue;
            }
            let fc = &p["functionCall"];
            if let Some(key) = fc["id"].as_str() {
                if fc["name"] == "adk_request_confirmation" && key == confirmation {
                    ev.unknown_effect |= ev.confirmation.is_some();
                    ev.confirmation = Some(CallId(key.into()));
                } else if fc["name"] != "ask_user" && fc["name"] != "adk_request_confirmation" {
                    open.insert(key.to_owned());
                }
                if ev.input.is_some() {
                    ev.advanced = true;
                }
                ev.final_answer = false;
            }
            if let Some(key) = res["id"].as_str() {
                open.remove(key);
                if key == call
                    && res["name"] == "ask_user"
                    && matches!(
                        res["response"]["status"].as_str(),
                        Some("cancelled" | "answered" | "dismissed")
                    )
                {
                    ev.unknown_effect |= ev.input.is_none() || ev.result.is_some();
                    ev.result = Some(MessageId(eid.clone()))
                }
            }
            if ev.result.is_some()
                && p["thought"] != true
                && p["text"].as_str().is_some_and(|t| !t.is_empty())
                && row
                    .get::<_, Option<bool>>(4)
                    .map_err(database)?
                    .unwrap_or_default()
            {
                ev.final_answer = true;
            }
        }
        if author == "user" && !input && ev.result.is_none() {
            ev.advanced = true;
        }
        last = Some(MessageId(eid));
    }
    if ev.result.is_none() && ev.input.is_some() && ev.input != last {
        ev.unknown_effect = true
    }
    ev.unfinished = !open.is_empty();
    Ok(ev)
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
