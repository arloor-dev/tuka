//! Sessions own the transcript. A public task row is an observation of a
//! specific tool call, never permission to launch or repeat a worker.
use super::*;
use crate::legacy::interchange::owner_json;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::task_contract::{
    AwaitReceipt, CHILDREN, DeliveryRef, TaskStartReceipt, child_name as agent,
};
fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn decode(raw: &str) -> Result<Value> {
    serde_json::from_str(raw).map_err(|_| Error::Storage)
}

pub(crate) fn index_children(
    tx: &Transaction<'_>,
    app: &str,
    user: &str,
    primary: &str,
) -> Result<()> {
    // A foreground coding run has no async task row. Its parent binding
    // survives task expiry and is independent of which client shows it.
    let mut stmt=tx.prepare("SELECT s.app_name,s.id,json_extract(s.state,'$.subagent_run'),s.update_time,
        p.id,(SELECT count(*) FROM events e WHERE e.app_name=s.app_name AND e.user_id=s.user_id AND e.session_id=s.id),
        IFNULL((SELECT id FROM events e WHERE e.app_name=s.app_name AND e.user_id=s.user_id AND e.session_id=s.id ORDER BY timestamp DESC,id DESC LIMIT 1),'')
        FROM sessions s JOIN scopes p ON p.session=json_extract(s.state,'$.subagent_run.parent_session_id')
        AND p.user=s.user_id AND p.app=?1 AND p.agent=?3 JOIN lanes l ON l.scope=p.id
        WHERE s.user_id=?2 AND s.app_name IN (?4,?5,?6)
        AND IFNULL(json_extract(s.state,'$.subagent_run.parent_app_name'),?1)=?1
        AND json_extract(s.state,'$.subagent_run.parent_user_id')=?2").map_err(database)?;
    let mut rows = stmt
        .query(params![
            app,
            user,
            primary,
            CHILDREN[0].1,
            CHILDREN[1].1,
            CHILDREN[2].1
        ])
        .map_err(database)?;
    while let Some(row) = rows.next().map_err(database)? {
        let name: String = row.get(0).map_err(database)?;
        let sid: String = row.get(1).map_err(database)?;
        let meta = decode(&row.get::<_, String>(2).map_err(database)?)?;
        let when: String = row.get(3).map_err(database)?;
        let parent: i64 = row.get(4).map_err(database)?;
        let count: i64 = row.get(5).map_err(database)?;
        let tail: String = row.get(6).map_err(database)?;
        let tool = field(&meta, "tool");
        if agent(tool) != Some(name.as_str())
            || uuid::Uuid::parse_str(&sid).is_err()
            || meta["subagent_session_id"]
                .as_str()
                .is_some_and(|v| v != sid)
        {
            continue;
        }
        let child = ensure(
            tx,
            &Scope {
                app: name.clone(),
                agent: name.clone(),
                session: sid.clone(),
                user: user.into(),
            },
        )?;
        link_child(tx, child, parent, &meta)?;
        if meta["status"] == "running" {
            tx.execute("UPDATE sessions SET state=json_set(state,'$.subagent_run.status','interrupted',
                '$.subagent_run.stop_reason','daemon_restarted','$.subagent_run.finished_at',?) WHERE app_name=? AND user_id=? AND id=?",
                params![chrono::Utc::now().to_rfc3339(),name,user,sid]).map_err(database)?;
        }
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM tuka_history WHERE scope=? AND total=? AND tail=? AND updated=?)",
            params![child,count,tail,when],|r|r.get::<_,bool>(0)).map_err(database)?{continue}
        super::super::queue::saved::index_events(
            tx,
            child,
            &name,
            user,
            &sid,
            count,
            crate::legacy::timestamp(&when)?.timestamp_millis().max(0) as u64,
        )?;
        tx.execute("INSERT INTO tuka_history(scope,imported,total,tail,updated) VALUES(?1,?2,?2,?3,?4)
            ON CONFLICT(scope) DO UPDATE SET imported=excluded.imported,total=excluded.total,tail=excluded.tail,updated=excluded.updated",
            params![child,count,tail,when]).map_err(database)?;
    }
    Ok(())
}
fn link_child(tx: &Transaction<'_>, child: i64, parent: i64, meta: &Value) -> Result<()> {
    if tx
        .execute(
            "INSERT INTO tuka_children(child,parent,inv,call_id,tool) VALUES(?,?,?,?,?)
        ON CONFLICT(child) DO UPDATE SET parent=excluded.parent WHERE parent=excluded.parent
        AND inv=excluded.inv AND call_id=excluded.call_id AND tool=excluded.tool",
            params![
                child,
                parent,
                field(meta, "parent_invocation_id"),
                field(meta, "parent_call_id"),
                field(meta, "tool")
            ],
        )
        .map_err(database)?
        != 1
    {
        return Err(Error::Conflict);
    }
    Ok(())
}
impl Store {
    pub fn child_info(&self, parent: &Scope, id: &str) -> Result<Option<Value>> {
        if self.files.is_none() {
            return Ok(None);
        }
        let db = self.reader()?;
        let Some(p) = scope_id(&db, parent)? else {
            return Ok(None);
        };
        db.query_row("SELECT json_extract(s.state,'$.subagent_run') FROM tuka_children k
        JOIN scopes c ON c.id=k.child JOIN sessions s ON s.app_name=c.app AND s.user_id=c.user AND s.id=c.session
        WHERE k.parent=? AND c.session=? AND c.user=?",params![p,id,parent.user],|r|r.get::<_,String>(0)).optional().map_err(database)?
        .map(|raw|decode(&raw)).transpose()
    }
}
#[derive(Default)]
pub struct TaskHistory {
    pub jobs: Vec<Value>,
    pub children: Vec<Value>,
    pub removed: Vec<String>,
}
mod history;
pub use history::SavedTask;

fn first_input(db: &Connection, s: &Scope) -> Result<Option<String>> {
    db.query_row("SELECT id FROM events WHERE app_name=? AND user_id=? AND session_id=? AND author='user'
        AND IFNULL(partial,0)=0 AND IFNULL(branch,'')='' AND IFNULL(isolation_scope,'')='' AND invocation_id NOT LIKE 'metadata-%'
        AND json_type(content,'$.parts[0]')='object' AND json_type(content,'$.parts[0].functionResponse') IS NULL
        ORDER BY timestamp,id LIMIT 1",params![s.app,s.user,s.session],|r|r.get(0)).optional().map_err(database)
}
fn present(db: &Connection, s: &Scope, event: &str) -> Result<bool> {
    if event.is_empty() {
        return Ok(false);
    }
    db.query_row("SELECT EXISTS(SELECT 1 FROM events WHERE app_name=? AND user_id=? AND session_id=? AND id=?
        AND IFNULL(partial,0)=0 AND IFNULL(error_code,'')='' AND IFNULL(branch,'')='' AND IFNULL(isolation_scope,'')='')",
        params![s.app,s.user,s.session,event],|r|r.get(0)).map_err(database)
}
fn call(
    db: &Connection,
    s: &Scope,
    anchor: &str,
    inv: &str,
    id: &str,
    tool: &str,
) -> Result<Option<Value>> {
    db.query_row("SELECT json_extract(p.value,'$.functionCall.args') FROM events e, json_each(e.content,'$.parts') p
        WHERE e.app_name=? AND e.user_id=? AND e.session_id=? AND e.id=? AND e.author=? AND e.invocation_id=?
        AND IFNULL(partial,0)=0 AND IFNULL(error_code,'')='' AND IFNULL(branch,'')='' AND IFNULL(isolation_scope,'')=''
        AND json_extract(p.value,'$.functionCall.name')=? AND json_extract(p.value,'$.functionCall.id')=?",
        params![s.app,s.user,s.session,anchor,s.agent,inv,tool,id],|r|r.get::<_,Option<String>>(0)).optional().map_err(database)?
        .map(|x|decode(x.as_deref().unwrap_or("{}"))).transpose()
}
impl Store {
    pub fn task_history(&self, s: &Scope) -> Result<TaskHistory> {
        let mut out = TaskHistory::default();
        if self.files.is_none() {
            return Ok(out);
        }
        let db = self.reader()?;
        let db = &*db;
        let Some(id) = scope_id(db, s)? else {
            return Ok(out);
        };
        let mut stmt=db.prepare("SELECT c.session,json_extract(o.state,'$.subagent_run') FROM tuka_children k
            JOIN scopes c ON c.id=k.child JOIN sessions o ON o.app_name=c.app AND o.user_id=c.user AND o.id=c.session WHERE k.parent=?").map_err(database)?;
        let mut rows = stmt.query([id]).map_err(database)?;
        while let Some(row) = rows.next().map_err(database)? {
            let mut v = decode(&row.get::<_, String>(1).map_err(database)?)?;
            v["subagent_session_id"] = json!(row.get::<_, String>(0).map_err(database)?);
            out.children.push(v)
        }
        let owner = owner_json(s)?;
        let key = decode(&owner)?;
        let mut missing=db.prepare("SELECT task FROM tuka_task_links l WHERE scope=? AND NOT EXISTS(SELECT 1 FROM tuka_async_tasks a WHERE a.id=l.task AND a.owner=?)").map_err(database)?;
        out.removed = missing
            .query_map(params![id, owner], |r| r.get(0))
            .map_err(database)?
            .collect::<rusqlite::Result<_>>()
            .map_err(database)?;
        let Some(first) = first_input(db, s)? else {
            return Ok(out);
        };
        let mut stmt = db
            .prepare(
                "SELECT a.id,a.anchor,a.call_id,a.body,l.digest FROM tuka_async_tasks a
            LEFT JOIN tuka_task_links l ON l.scope=? AND l.task=a.id WHERE a.owner=?",
            )
            .map_err(database)?;
        let mut rows = stmt.query(params![id, owner]).map_err(database)?;
        while let Some(row) = rows.next().map_err(database)? {
            let task: String = row.get(0).map_err(database)?;
            let anchor: String = row.get(1).map_err(database)?;
            let call_id: String = row.get(2).map_err(database)?;
            let raw: Vec<u8> = row.get(3).map_err(database)?;
            let old: Option<Vec<u8>> = row.get(4).map_err(database)?;
            let mut v: Value = serde_json::from_slice(&raw).map_err(|_| Error::Storage)?;
            let tool = field(&v, "tool");
            if v["taskId"] != task
                || v["sessionId"] != s.session
                || v["Owner"] != key
                || v["Anchor"] != anchor
                || v["callId"] != call_id
                || v["Lineage"] != first
                || !present(db, s, field(&v, "UserEvent"))?
                || (tool != "shell" && agent(tool).is_none())
                || call(db, s, &anchor, field(&v, "invocationId"), &call_id, tool)?.is_none()
            {
                if old.is_some() {
                    out.removed.push(task)
                }
                continue;
            }
            if old.as_deref() == Some(&Sha256::digest(&raw)[..]) {
                continue;
            }
            for key in ["Receipt", "Checkpoint", "remindedInput"] {
                if !present(db, s, field(&v, key))? {
                    v[key] = json!("")
                }
            }
            for n in v["Notices"].as_array_mut().into_iter().flatten() {
                if !present(db, s, field(n, "delivery"))? || !present(db, s, field(n, "ackEvent"))?
                {
                    n["acked"] = json!(false)
                }
            }
            out.jobs.push(v);
        }
        Ok(out)
    }
}
// Mirror the exact field order of each public task input. Do not include
// inferred defaults (for example an absent shell timeout) in the digest.
fn fingerprint(tool: &str, args: &Value) -> Result<String> {
    let fields: &[&str] = match tool {
        "shell" => &[
            "background",
            "command",
            "working_directory",
            "timeout_seconds",
        ],
        "coding_agent" => &[
            "task",
            "plan_artifact_id",
            "plan_revision",
            "scope_paths",
            "verify_commands",
            "background",
        ],
        "browser_agent" => &[
            "task",
            "url",
            "tab_group",
            "headed",
            "browser",
            "profile",
            "require_live",
            "close_after",
            "background",
        ],
        "computer_agent" => &["task", "app", "title", "window_id", "background"],
        _ => return Err(Error::Input),
    };
    let mut pairs = vec![];
    for &key in fields {
        let v = &args[key];
        if v.is_null()
            || (v == "" && !matches!(key, "task" | "command"))
            || v.as_array().is_some_and(Vec::is_empty)
            || (v == false && key != "headed" && !(tool == "coding_agent" && key == "background"))
        {
            continue;
        }
        pairs.push(format!("\"{key}\":{v}"));
    }
    let bytes = format!("{{{}}}", pairs.join(","))
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
fn iso(ms: u64) -> Result<String> {
    chrono::DateTime::from_timestamp_millis(ms.try_into().map_err(|_| Error::Storage)?)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .ok_or(Error::Storage)
}
fn child(
    tx: &Transaction<'_>,
    id: i64,
    s: &Scope,
    job: &Value,
    args: &Value,
    name: &str,
) -> Result<()> {
    let v = &job["view"];
    let task = field(v, "taskId");
    let tool = field(v, "tool");
    let inv = field(v, "invocationId");
    let cid = field(v, "callId");
    let child = ensure(
        tx,
        &Scope {
            app: name.into(),
            agent: name.into(),
            session: task.into(),
            user: s.user.clone(),
        },
    )?;
    let raw: Option<String> = tx
        .query_row(
            "SELECT state FROM sessions WHERE app_name=? AND user_id=? AND id=?",
            params![name, s.user, task],
            |r| r.get(0),
        )
        .optional()
        .map_err(database)?;
    let mut state = match raw.as_deref() {
        Some(raw) => decode(raw)?,
        None => json!({}),
    };
    let meta = &mut state["subagent_run"];
    if !meta.is_null()
        && (meta["parent_user_id"] != s.user
            || meta["parent_session_id"] != s.session
            || meta["parent_app_name"].as_str().is_some_and(|a| a != s.app)
            || meta["tool"] != tool
            || meta["parent_call_id"] != cid)
    {
        return Err(Error::Conflict);
    }
    let (model,roots)=tx.query_row("SELECT IFNULL((SELECT model FROM active_route WHERE scope=?1),''),(SELECT roots FROM workspace_bindings WHERE scope=?1)",
        [id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<Vec<u8>>>(1)?))).map_err(database)?;
    if meta.is_null() {
        *meta = json!({"parent_app_name":s.app,"parent_user_id":s.user,"parent_session_id":s.session,
            "parent_invocation_id":inv,"parent_call_id":cid,"tool":tool,"subagent_app_name":name,
            "task_id":task,"subagent_session_id":task,"run_id":task,"task":args["task"],"model":model,
            "started_at":iso(v["startedAt"].as_u64().unwrap_or_default())?});
        link_child(tx, child, id, meta)?;
        tx.execute("INSERT OR IGNORE INTO active_route(scope,connection,provider,signed,mcp,model,thinking)
            SELECT ?,connection,provider,signed,NULL,model,thinking FROM active_route WHERE scope=?",params![child,id]).map_err(database)?;
    }
    if let Some(at) = v["finishedAt"].as_u64() {
        meta["finished_at"] = json!(iso(at)?);
        meta["status"] = v["status"].clone();
        meta["stop_reason"] = v["stopReason"].clone();
        meta["usage"] = v["usage"].clone();
    } else {
        meta["status"] = json!("running")
    }
    for key in [
        "model",
        "changed_files",
        "verification",
        "compaction",
        "trace_path",
    ] {
        if let Some(value) = job["client_report"].get(key) {
            meta[key] = value.clone()
        }
    }
    if state.get("workspaceRoots").is_none()
        && let Some(roots) = roots
    {
        state["workspaceRoots"] = serde_json::from_slice(&roots).map_err(|_| Error::Storage)?;
    }
    let stamp = chrono::Local::now()
        .format("%Y-%m-%d %H:%M:%S%.6f%:z")
        .to_string();
    if let Some(old) = raw.as_deref()
        && decode(old)? == state
    {
        return Ok(());
    }
    tx.execute("INSERT INTO sessions(app_name,user_id,id,state,create_time,update_time) VALUES(?1,?2,?3,?4,?5,?5)
        ON CONFLICT(app_name,user_id,id) DO UPDATE SET state=excluded.state,update_time=excluded.update_time",
        params![name,s.user,task,state.to_string(),stamp]).map_err(database)?;
    tx.execute(
        "UPDATE tuka_history SET updated=? WHERE scope=?",
        params![stamp, child],
    )
    .map_err(database)?;
    Ok(())
}
fn save(tx: &Transaction<'_>, scope: i64, owner: &str, body: &Value, native: &[u8]) -> Result<()> {
    let task = field(body, "taskId");
    let raw = serde_json::to_vec(body).map_err(|_| Error::Storage)?;
    let digest = Sha256::digest(&raw);
    let n=tx.execute("INSERT INTO tuka_async_tasks(id,owner,anchor,call_id,finished,body) VALUES(?,?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET finished=excluded.finished,body=excluded.body WHERE owner=excluded.owner
        AND anchor=excluded.anchor AND call_id=excluded.call_id",
        params![task,owner,field(body,"Anchor"),field(body,"callId"),body["finishedAt"].as_u64().unwrap_or_default(),raw]).map_err(database)?;
    if n != 1 {
        return Err(Error::Conflict);
    }
    if tx.execute("INSERT INTO tuka_task_links(scope,task,digest,native) VALUES(?,?,?,?)
        ON CONFLICT(task) DO UPDATE SET digest=excluded.digest,native=excluded.native WHERE scope=excluded.scope",
        params![scope,task,&digest[..],native]).map_err(database)?!=1{return Err(Error::Conflict)}
    Ok(())
}
fn record(
    tx: &Transaction<'_>,
    s: &Scope,
    id: i64,
    owner: &str,
    job: &Value,
    task: &str,
) -> Result<()> {
    let v = &job["view"];
    let inv = field(v, "invocationId");
    let cid = field(v, "callId");
    let tool = field(v, "tool");
    let anchor = field(&job["creator"], "anchor");
    if v["taskId"] != task
        || v["sessionId"] != s.session
        || job["creator"]["call"] != cid
        || job["creator"]["run"] != inv
    {
        return Err(Error::Conflict);
    }
    let hash = Sha256::digest(serde_json::to_vec(job).map_err(|_| Error::Storage)?);
    if tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tuka_task_links WHERE task=? AND scope=? AND native=?)",
            params![task, id, &hash[..]],
            |r| r.get::<_, bool>(0),
        )
        .map_err(database)?
    {
        return Ok(());
    }
    let archived = job.get("saved").is_some();
    let Some(mut args) = call(tx, s, anchor, inv, cid, tool)? else {
        // In early native stores task rows sometimes predate the public
        // projection. Do not bind them to an unverified call.
        return Ok(());
    };
    if tool == "shell" && !archived {
        // BeforeTool resolved cwd before marshaling the original input.
        // Keep this normalization out of the model's immutable call.
        let cwd = Path::new(field(v, "workingDirectory"))
            .components()
            .collect::<std::path::PathBuf>();
        if !cwd.as_os_str().is_empty() {
            args["working_directory"] = json!(cwd);
        }
    }
    if !archived && let Some(name) = agent(tool) {
        child(tx, id, s, job, &args, name)?
    }
    if job["background"] != true && !archived {
        return Ok(());
    }
    let old: Option<Vec<u8>> = tx
        .query_row(
            "SELECT body FROM tuka_async_tasks WHERE id=? AND owner=? AND anchor=? AND call_id=?",
            params![task, owner, anchor, cid],
            |r| r.get(0),
        )
        .optional()
        .map_err(database)?;
    let mut body = if let Some(old) = old {
        serde_json::from_slice::<Value>(&old).map_err(|_| Error::Storage)?
    } else {
        if archived {
            return Err(Error::Conflict);
        }
        let first = first_input(tx, s)?.ok_or(Error::Conflict)?;
        let input:String=tx.query_row("SELECT id FROM events WHERE app_name=? AND user_id=? AND session_id=? AND invocation_id=? AND author='user'
            AND json_type(content,'$.parts[0].functionResponse') IS NULL ORDER BY timestamp,id LIMIT 1",params![s.app,s.user,s.session,inv],|r|r.get(0)).map_err(database)?;
        let run:Option<String>=tx.query_row("SELECT run FROM tuka_run_attempts WHERE app=? AND user=? AND sid=? AND event=? ORDER BY epoch DESC LIMIT 1",
            params![s.app,s.user,s.session,input],|r|r.get(0)).optional().map_err(database)?;
        json!({"Owner":decode(owner)?,"Origin":{"Remote":job["remote"]==true},"Lineage":first,
            "RunID":run.as_deref().unwrap_or(inv),"UserEvent":input,"Anchor":anchor,"Receipt":"",
            "Fingerprint":fingerprint(tool,&args)?,"Background":true,"Notices":[],"Checkpoint":"",
            "Export":null,"Shots":null,"Saved":[{"Bytes":null,"Total":0},{"Bytes":null,"Total":0}]})
    };
    if body["taskId"].is_string() && body["taskId"] != task {
        return Err(Error::Conflict);
    }
    let object = body.as_object_mut().ok_or(Error::Storage)?;
    object.extend(v.as_object().ok_or(Error::Storage)?.clone());
    if !archived {
        if tool == "shell" {
            if body["logsExpired"] != true
                && let Some(logs) = job["logs"].as_object()
            {
                body.as_object_mut()
                    .ok_or(Error::Storage)?
                    .extend(logs.clone())
            }
            body["workingDirectory"] = args["working_directory"].clone();
            if args["timeout_seconds"].is_null() {
                body.as_object_mut().unwrap().remove("timeoutSeconds");
            }
            for (i, key) in ["stdout", "stderr"].into_iter().enumerate() {
                let total = &v[format!("{key}Bytes")];
                let bytes = job["binary"][i].as_str().map(str::to_owned).or_else(|| {
                    job["result"][key]
                        .as_str()
                        .map(|x| STANDARD.encode(x.as_bytes()))
                });
                body["Saved"][i] = json!({"Total":total,"Bytes":bytes})
            }
        } else {
            body["subagentSessionId"] = json!(task);
            body["uiResult"] = job["client_report"].clone();
            body["stepRecords"] = job["client_report"]["step_records"].clone();
            body["compaction"] = job["client_report"]["compaction"].clone();
            body["Export"] = job["result"].clone()
        }
    }
    if v["outputExpired"] == true {
        if tool == "shell" {
            tx.execute(
                "INSERT OR IGNORE INTO tuka_log_gc(sid,task) VALUES(?,?)",
                params![s.session, task],
            )
            .map_err(database)?;
        }
        for k in [
            "Shots",
            "uiResult",
            "stepRecords",
            "compaction",
            "Export",
            "stdoutPath",
            "stderrPath",
        ] {
            body.as_object_mut().unwrap().remove(k);
        }
        body["screenshotCount"] = json!(0);
        body["Saved"] = json!([{"Bytes":null,"Total":0},{"Bytes":null,"Total":0}]);
    }
    if job["background"] == true
        && v["finishedAt"].is_number()
        && !body["Notices"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|n| n["kind"] == "terminal")
    {
        if !body["Notices"].is_array() {
            body["Notices"] = json!([])
        }
        let notice = job["saved"]["notice"].as_str().unwrap_or(task);
        body["Notices"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":notice,"kind":"terminal"}))
    }
    save(tx, id, owner, &body, &hash)
}
pub(crate) fn sync(tx: &Transaction<'_>, id: i64, data: &[u8]) -> Result<()> {
    let state: Value = serde_json::from_slice(data).map_err(|_| Error::Storage)?;
    let s: Scope = serde_json::from_value(state["owner"].clone()).map_err(|_| Error::Storage)?;
    if scope_id(tx, &s)? != Some(id) {
        return Err(Error::Conflict);
    }
    let owner = owner_json(&s)?;
    let jobs = state["jobs"].as_object().ok_or(Error::Storage)?;
    let mut stmt = tx
        .prepare("SELECT task FROM tuka_task_links WHERE scope=?")
        .map_err(database)?;
    let old = stmt
        .query_map([id], |r| r.get::<_, String>(0))
        .map_err(database)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(database)?;
    for task in old.iter().filter(|t| !jobs.contains_key(*t)) {
        tx.execute(
            "DELETE FROM tuka_async_tasks WHERE id=? AND owner=?",
            params![task, owner],
        )
        .map_err(database)?;
        tx.execute(
            "DELETE FROM tuka_task_links WHERE task=? AND scope=?",
            params![task, id],
        )
        .map_err(database)?;
    }
    for (task, job) in jobs {
        record(tx, &s, id, &owner, job, task)?
    }
    Ok(())
}
// Move a notice with the same transaction as the event that carried it.
// The background worker may finish on either side of the initial receipt.
pub(crate) fn acknowledge(tx: &Transaction<'_>, scope: i64, entry: &Entry) -> Result<()> {
    use tuka_runtime::{Change, message::Content};
    let mut receipts = vec![];
    let mut waits = vec![];
    let context = match &entry.change {
        Change::Results { message, .. } => {
            for b in &message.blocks {
                let Content::Result(r) = &b.content else {
                    continue;
                };
                if r.aborted
                    || (!matches!(r.name.as_str(), "await_task" | "shell")
                        && agent(&r.name).is_none())
                {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(&r.body) else {
                    continue;
                };
                if let Some(start) = TaskStartReceipt::read(&value) {
                    receipts.push((start.task_id.into_owned(), r.name.as_str(), r.id.0.as_str()));
                }
                if r.name == "await_task" {
                    waits.extend_from_slice(AwaitReceipt::read(&value).notice_ids());
                }
            }
            if receipts.is_empty() && waits.is_empty() {
                return Ok(());
            }
            &[][..]
        }
        Change::Model { context, .. } if !context.is_empty() => context.as_slice(),
        _ => return Ok(()),
    };
    let owner = owner_json(&entry.scope)?;
    let mut stmt=tx.prepare_cached("SELECT a.body,l.native FROM tuka_async_tasks a JOIN tuka_task_links l ON l.task=a.id WHERE l.scope=? AND a.owner=?").map_err(database)?;
    let mut rows = stmt.query(params![scope, owner]).map_err(database)?;
    let mut changed = vec![];
    while let Some(row) = rows.next().map_err(database)? {
        let mut v: Value = serde_json::from_slice(&row.get::<_, Vec<u8>>(0).map_err(database)?)
            .map_err(|_| Error::Storage)?;
        let task = field(&v, "taskId").to_owned();
        let mut dirty = false;
        if field(&v, "Receipt").is_empty()
            && v["invocationId"] == entry.run.0
            && receipts
                .iter()
                .any(|(id, name, call)| id == &task && v["tool"] == *name && v["callId"] == *call)
        {
            v["Receipt"] = json!(entry.id);
            dirty = true;
        }
        for n in v["Notices"].as_array_mut().into_iter().flatten() {
            if waits.contains(&n["id"]) {
                n["delivery"] = json!(entry.id);
                dirty = true
            }
        }
        for (i, note) in context.iter().enumerate() {
            let Some(meta) = DeliveryRef::read(note) else {
                continue;
            };
            if meta.tasks().any(|id| id == task) && !meta.checkpoint().is_empty() {
                v["Checkpoint"] = json!(meta.checkpoint());
                dirty = true;
            }
            if meta.reminded().any(|id| id == task) {
                v["remindedInput"] = meta.reminder_value().clone();
                dirty = true;
            }
            for n in v["Notices"].as_array_mut().into_iter().flatten() {
                if n["acked"] == true || !meta.notices().contains(&n["id"]) {
                    continue;
                }
                n["delivery"] = json!(format!("async-{}-{i}", entry.id.0));
                if !matches!(
                    &entry.change,
                    Change::Model {
                        finish: tuka_runtime::Finish::Interrupted,
                        ..
                    }
                ) {
                    n["ackEvent"] = json!(entry.id);
                    n["acked"] = json!(true)
                }
                dirty = true;
            }
        }
        if dirty {
            changed.push((v, row.get::<_, Vec<u8>>(1).map_err(database)?))
        }
    }
    drop(rows);
    for (body, hash) in changed {
        save(tx, scope, &owner, &body, &hash)?
    }
    Ok(())
}

#[test]
fn public_fingerprints_preserve_argument_order_escaping_and_omitted_defaults() {
    // SHA-256 of the original public JSON, including Go's HTML escaping.
    for (tool, args, expected) in [
        (
            "shell",
            json!({"working_directory":"","command":"a < b && c > d","background":true}),
            "e7527bf07c6c94314e5f1949a11c867aae3777053812225de8050d94f0623919",
        ),
        (
            "coding_agent",
            json!({"scope_paths":[],"verify_commands":["test"],"plan_revision":3,"background":false,"task":"work"}),
            "2d468a834a5157aef360eed5eca435f37d2c542ddaecd0c5325383453b395f6b",
        ),
        (
            "browser_agent",
            json!({"profile":"local","headed":false,"close_after":false,"require_live":true,"task":"open","url":"about:blank"}),
            "228e627ad0af6e3a689d8a1583c9c5d3b0e2d9ab3720b88f092c7e66636e89b6",
        ),
        (
            "computer_agent",
            json!({"window_id":42,"title":"x","app":"app","task":"inspect","background":true}),
            "53dc1878198d23441126708a924c7635797f679cc0fea7532f393479d5b15625",
        ),
    ] {
        assert_eq!(fingerprint(tool, &args).unwrap(), expected, "{tool}");
    }
    assert!(matches!(
        fingerprint("unknown", &json!({})),
        Err(Error::Input)
    ));
}
