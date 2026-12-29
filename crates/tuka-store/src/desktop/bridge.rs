//! Publish changes to the established schema in the transaction which owns
//! the journal receipt. Triggers are private to this connection. A previous
//! version of the daemon will never execute a trigger or write our indexes.
use super::*;
use crate::legacy::{EVENT, interchange::append};
use serde_json::{Value, json};
use tuka_runtime::Change;

pub(super) fn observe(db: &Connection) -> Result<()> {
    db.execute_batch("
        CREATE TEMP TRIGGER retire_task_logs BEFORE DELETE ON main.tuka_async_tasks
        WHEN json_valid(OLD.owner) AND json_valid(CAST(OLD.body AS TEXT))
        AND json_extract(CAST(OLD.body AS TEXT),'$.tool')='shell'
        AND json_extract(CAST(OLD.body AS TEXT),'$.sessionId')=json_extract(OLD.owner,'$.Session')
        BEGIN
            INSERT OR IGNORE INTO tuka_log_gc(sid,task) VALUES(json_extract(OLD.owner,'$.Session'),OLD.id);
        END;
        CREATE TEMP TABLE changed_lane(scope INTEGER NOT NULL);
        CREATE TEMP TRIGGER add_lane AFTER INSERT ON main.lanes BEGIN
          INSERT INTO changed_lane VALUES(NEW.scope);
        END;
        CREATE TEMP TRIGGER change_lane AFTER UPDATE ON main.lanes BEGIN
          INSERT INTO changed_lane VALUES(NEW.scope);
        END;
        CREATE TEMP TABLE changed_scope(scope INTEGER NOT NULL,revision INTEGER);
        CREATE TEMP TABLE removed_event(scope INTEGER NOT NULL,event TEXT NOT NULL);
        CREATE TEMP TABLE active_route(scope INTEGER PRIMARY KEY,connection TEXT NOT NULL,provider TEXT NOT NULL,signed INTEGER NOT NULL,mcp BLOB,model TEXT NOT NULL,thinking TEXT NOT NULL);
        CREATE TEMP TRIGGER append_event AFTER INSERT ON main.journal WHEN length(NEW.body)>0 BEGIN
          INSERT INTO changed_scope VALUES(NEW.scope,NEW.revision);
        END;
        CREATE TEMP TRIGGER remove_event BEFORE DELETE ON main.journal BEGIN
          INSERT INTO removed_event SELECT scope,event FROM tuka_event_links
            WHERE scope=OLD.scope AND revision=OLD.revision;
          INSERT INTO changed_scope VALUES(OLD.scope,NULL);
        END;
        CREATE TEMP TRIGGER remove_session BEFORE DELETE ON main.scopes BEGIN
          DELETE FROM tuka_async_tasks WHERE id IN(SELECT task FROM tuka_task_links WHERE scope=OLD.id);
          DELETE FROM sessions WHERE app_name=OLD.app AND user_id=OLD.user AND id=OLD.session
            AND EXISTS(SELECT 1 FROM tuka_history WHERE scope=OLD.id);
          UPDATE tuka_run_sessions SET gate='deleted',pause='',active='',epoch=epoch+1,revision=revision+1
            WHERE app=OLD.app AND user=OLD.user AND sid=OLD.session AND gate!='deleted' AND EXISTS(SELECT 1 FROM tuka_run_sync WHERE scope=OLD.id);
          DELETE FROM tuka_run_deliveries WHERE run IN(SELECT run FROM tuka_run_attempts WHERE app=OLD.app AND user=OLD.user AND sid=OLD.session)
            AND EXISTS(SELECT 1 FROM tuka_run_sync WHERE scope=OLD.id);
          UPDATE tuka_run_items SET payload=NULL,state='deleted',authority='',editor='',version=version+1
            WHERE app=OLD.app AND user=OLD.user AND sid=OLD.session AND EXISTS(SELECT 1 FROM tuka_run_sync WHERE scope=OLD.id);
          DELETE FROM active_route WHERE scope=OLD.id;
        END;
        CREATE TEMP TRIGGER navigate_session AFTER UPDATE OF title,pinned,archived,read_ms,activity ON main.navigation BEGIN
          INSERT INTO changed_scope VALUES(NEW.scope,NULL);
        END;").map_err(database)?;
    for table in [
        "navigation",
        "chat_choices",
        "model_bindings",
        "workspace_bindings",
        "side_chats",
        "session_sources",
        "chat_turns",
    ] {
        for (op, row) in [("INSERT", "NEW"), ("UPDATE", "NEW"), ("DELETE", "OLD")] {
            if table == "navigation" && op != "INSERT" {
                continue;
            }
            db.execute_batch(&format!(
                "CREATE TEMP TRIGGER publish_{table}_{op} AFTER {op} ON main.{table}
                BEGIN INSERT INTO changed_scope VALUES({row}.scope,NULL); END;"
            ))
            .map_err(database)?;
        }
    }
    Ok(())
}

pub(crate) fn discard_changes(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "DELETE FROM changed_scope; DELETE FROM removed_event; DELETE FROM changed_lane;",
    )
    .map_err(database)
}

pub(crate) fn flush(tx: &Transaction<'_>) -> Result<()> {
    crate::queue::durable::flush(tx)?;
    let mut stmt = tx
        .prepare_cached(
            "SELECT c.scope,min(c.revision) FROM changed_scope c
        LEFT JOIN lanes l ON l.scope=c.scope LEFT JOIN tuka_children k ON k.child=c.scope
        WHERE l.scope IS NOT NULL OR k.child IS NOT NULL GROUP BY c.scope",
        )
        .map_err(database)?;
    let mut rows = stmt.query([]).map_err(database)?;
    let mut any = false;
    while let Some(row) = rows.next().map_err(database)? {
        publish(
            tx,
            row.get(0).map_err(database)?,
            row.get(1).map_err(database)?,
        )?;
        any = true;
    }
    if any
        || tx
            .query_row("SELECT EXISTS(SELECT 1 FROM changed_scope)", [], |r| {
                r.get::<_, bool>(0)
            })
            .map_err(database)?
    {
        discard_changes(tx)?;
    }
    Ok(())
}

struct Public {
    scope: Scope,
    rev: u64,
    state: String,
    title: String,
    activity: u64,
    source: String,
    connection: String,
    model: String,
    thinking: String,
    signed: bool,
    project: String,
    roots: Option<Vec<u8>>,
    parent: Option<i64>,
    parent_sid: String,
    boundary: String,
    turns: u64,
    present: bool,
    tracked: bool,
}

fn fields(tx: &Transaction<'_>, id: i64) -> Result<Public> {
    tx.query_row("SELECT s.app,s.user,s.session,s.agent,s.revision,COALESCE(o.state,'{}'),IFNULL(n.title,''),IFNULL(n.activity,s.updated_ms),
        IFNULL(v.source,''),COALESCE(NULLIF(m.connection,''),r.connection,''),COALESCE(t.model,c.model,''),COALESCE(t.thinking,c.thinking,''),
        COALESCE(r.signed,h.signed,0),IFNULL(w.project,''),w.roots,b.parent,IFNULL(p.session,''),IFNULL(b.event,''),IFNULL(b.turns,0),o.id IS NOT NULL,h.scope IS NOT NULL
        FROM scopes s LEFT JOIN navigation n ON n.scope=s.id
        LEFT JOIN sessions o ON o.app_name=s.app AND o.user_id=s.user AND o.id=s.session
        LEFT JOIN session_sources v ON v.scope=s.id LEFT JOIN model_bindings m ON m.scope=s.id
        LEFT JOIN chat_choices c ON c.scope=s.id LEFT JOIN workspace_bindings w ON w.scope=s.id
        LEFT JOIN chat_turns t ON t.scope=s.id AND t.revision=(SELECT max(revision) FROM chat_turns WHERE scope=s.id)
        LEFT JOIN side_chats b ON b.scope=s.id LEFT JOIN scopes p ON p.id=b.parent
        LEFT JOIN tuka_history h ON h.scope=s.id LEFT JOIN active_route r ON r.scope=s.id WHERE s.id=?",[id],|r| Ok(Public{
            scope:Scope{app:r.get(0)?,user:r.get(1)?,session:r.get(2)?,agent:r.get(3)?},
            rev:r.get(4)?,state:r.get(5)?,title:r.get(6)?,activity:r.get(7)?,source:r.get(8)?,connection:r.get(9)?,model:r.get(10)?,thinking:r.get(11)?,signed:r.get(12)?,project:r.get(13)?,roots:r.get(14)?,
            parent:r.get(15)?,parent_sid:r.get(16)?,boundary:r.get(17)?,turns:r.get(18)?,present:r.get(19)?,tracked:r.get(20)?
        })).map_err(database)
}

fn publish(tx: &Transaction<'_>, id: i64, from: Option<u64>) -> Result<()> {
    let data = fields(tx, id)?;
    if data.rev == 0 && !data.present && data.parent.is_none() {
        return Ok(());
    }
    let s = &data.scope;
    let mut state: Value = serde_json::from_str(&data.state).map_err(|_| Error::Storage)?;
    if state.is_null() {
        state = json!({})
    }
    if !state.is_object() {
        return Err(Error::Storage);
    }
    if s.app != s.agent {
        state["title"] = json!(data.title);
    }
    state["_tukeActivityAtUnixMilli"] = json!(data.activity);
    for (k, v) in [
        ("modelProvider", &data.connection),
        ("chatModelId", &data.model),
        ("chatThinkingLevel", &data.thinking),
        ("source", &data.source),
        ("projectId", &data.project),
    ] {
        if !v.is_empty() || state.get(k).is_some() {
            state[k] = json!(v)
        }
    }
    if let Some(bytes) = data.roots {
        state["workspaceRoots"] = serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?
    }
    if data.parent.is_some() {
        let side = &mut state["side_chat"];
        side["parentSessionId"] = json!(data.parent_sid);
        side["forkAfterEventId"] = json!(data.boundary);
        side["forkTurnCount"] = json!(data.turns);
    }
    if !data.present {
        state["createdAt"] =
            json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
    }
    if from.is_some() || !data.tracked {
        let calendar: Option<String> = tx
            .query_row(
                "SELECT CAST(body AS TEXT) FROM documents WHERE scope=? AND name='calendar.v1'",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(database)?;
        if let Some(day) = calendar {
            state["_tukeCalendarContextV1"] = json!(day)
        }
        let workspace: Option<String> = tx
            .query_row(
                "SELECT json_extract(CAST(d.body AS TEXT),'$.public') FROM documents d
            LEFT JOIN journal j ON j.scope=d.scope AND d.name='workspace.v1/'||j.event
            WHERE d.scope=? AND (d.name='workspace.v1' OR j.event IS NOT NULL)
            ORDER BY IFNULL(j.revision,0) DESC LIMIT 1",
                [id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(database)?
            .flatten();
        if let Some(raw) = workspace {
            if state.get("_tukeWorkspaceRuntimeRootsV1").is_none() {
                let v: Value = serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
                state["_tukeWorkspaceRuntimeRootsV1"] =
                    json!(json!({"Active":v["boundRoots"],"Missing":null}).to_string());
            }
            state["_tukeWorkspaceContextV1"] = json!(raw);
        }
        // Publish the resolved default, including a reset from an explicit
        // override. An unrelated metadata write must never change this value.
        if let Some(start) = from {
            let model=tx.query_row(
                "SELECT json_extract(CAST(body AS TEXT),'$.change.model') FROM journal
                 WHERE scope=? AND revision>=? AND json_extract(CAST(body AS TEXT),'$.change.kind')='user'
                 ORDER BY revision DESC LIMIT 1",params![id,start],|r|r.get::<_,Option<String>>(0)
            ).optional().map_err(database)?.flatten();
            if let Some(model) = model.filter(|s| !s.is_empty()) {
                state["lastChatModel"] = json!(model)
            } else if !data.model.is_empty() {
                state["lastChatModel"] = json!(data.model)
            }
        }
    }
    let stamp = chrono::Local::now()
        .format("%Y-%m-%d %H:%M:%S%.6f%:z")
        .to_string();
    tx.execute("INSERT INTO sessions(app_name,user_id,id,state,create_time,update_time) VALUES(?1,?2,?3,?4,?5,?5)
        ON CONFLICT(app_name,user_id,id) DO UPDATE SET state=excluded.state,update_time=excluded.update_time",
        params![s.app,s.user,s.session,state.to_string(),stamp]).map_err(database)?;
    tx.execute("INSERT INTO session_navigation(app_name,user_id,id,pinned,archived,read_ms)
        SELECT ?1,?2,?3,pinned,archived,read_ms FROM navigation WHERE scope=?4
        ON CONFLICT(app_name,user_id,id) DO UPDATE SET pinned=excluded.pinned,archived=excluded.archived,read_ms=excluded.read_ms",
        params![s.app,s.user,s.session,id]).map_err(database)?;
    let removed=tx.execute("DELETE FROM events WHERE app_name=? AND user_id=? AND session_id=? AND id IN(SELECT event FROM removed_event WHERE scope=?)",
        params![s.app,s.user,s.session,id]).map_err(database)?;
    let start = if data.tracked { from } else { Some(1) };
    if let Some(start) = start {
        let mut stmt = tx
            .prepare_cached(
                "SELECT body FROM journal WHERE scope=? AND revision>=? ORDER BY revision",
            )
            .map_err(database)?;
        let mut rows = stmt.query(params![id, start]).map_err(database)?;
        while let Some(row) = rows.next().map_err(database)? {
            let e: Entry = serde_json::from_slice(
                row.get_ref(0)
                    .map_err(database)?
                    .as_blob()
                    .map_err(|_| Error::Storage)?,
            )
            .map_err(|_| Error::Storage)?;
            if &e.scope != s {
                return Err(Error::Conflict);
            }
            if matches!(e.change, Change::Saved(_)) {
                copy_inherited(tx, id, &e, data.parent.ok_or(Error::Conflict)?)?;
            } else {
                append(tx, id, &e, &data.connection, data.signed)?;
            }
        }
    }
    let added = if let Some(start) = start {
        tx.query_row(
            "SELECT count(*) FROM tuka_event_links WHERE scope=? AND revision>=?",
            params![id, start],
            |r| r.get::<_, i64>(0),
        )
        .map_err(database)?
    } else {
        0
    };
    tx.execute("INSERT INTO tuka_history(scope,total,updated,tail,provider,signed)
        VALUES(?1,?2,?3,IFNULL((SELECT event FROM tuka_event_links WHERE scope=?1 ORDER BY revision DESC,stamp DESC,event DESC LIMIT 1),''),
        COALESCE((SELECT provider FROM active_route WHERE scope=?1),(SELECT provider FROM tuka_history WHERE scope=?6),''),
        COALESCE((SELECT signed FROM active_route WHERE scope=?1),(SELECT signed FROM tuka_history WHERE scope=?6),0))
        ON CONFLICT(scope) DO UPDATE SET total=tuka_history.total+excluded.total-?4,tail=excluded.tail,updated=excluded.updated,
        imported=min(tuka_history.imported,?5)",params![id,added,stamp,removed,data.rev,data.parent]).map_err(database)?;
    Ok(())
}

// Unmodified provider payloads and model-visible text must survive a fork.
// Delivery receipts still belong only to the originating session.
fn copy_inherited(tx: &Transaction<'_>, id: i64, e: &Entry, parent: i64) -> Result<()> {
    use crate::task_contract::{ACK_SOURCE, DELIVERY_SOURCE};
    let cols = EVENT
        .split(',')
        .map(|name| match name {
            "session_id" => "?1",
            "custom_metadata" => {
                "CASE WHEN json_valid(custom_metadata) THEN
            json_remove(custom_metadata, '$.' || ?6, '$.' || ?7, '$.tuka_run_input_v1')
            ELSE custom_metadata END"
            }
            other => other,
        })
        .collect::<Vec<_>>()
        .join(",");
    let n = tx.execute(&format!("INSERT INTO events({EVENT}) SELECT {cols} FROM events WHERE app_name=?2 AND user_id=?3
        AND session_id=(SELECT session FROM scopes WHERE id=?4 AND app=?2 AND user=?3) AND id=?5"),
        params![e.scope.session,e.scope.app,e.scope.user,parent,e.id.0,ACK_SOURCE,DELIVERY_SOURCE]).map_err(database)?;
    if n != 1 {
        return Err(Error::Conflict);
    }
    tx.execute("INSERT INTO tuka_event_links(scope,revision,event,stamp) SELECT ?,?,event,stamp FROM tuka_event_links WHERE scope=? AND event=?",
        params![id,e.revision,parent,e.id.0]).map_err(database)?;
    Ok(())
}
