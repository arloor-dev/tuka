//! A branch owns its own lane, cache identity and task book. Only immutable
//! history, workspace snapshots and the frozen calendar cross this boundary.
use super::*;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fork {
    pub parent_session_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fork_after_event_id: String,
    pub fork_turn_count: usize,
    #[serde(skip)]
    pub boundary: usize,
}

pub struct SideChat {
    pub fork: Fork,
    pub title: String,
    pub updated: u64,
    pub unread: bool,
    pub lane: Lane,
}

fn info(row: &rusqlite::Row<'_>) -> rusqlite::Result<Fork> {
    Ok(Fork {
        parent_session_id: row.get(0)?,
        fork_after_event_id: row.get(1)?,
        fork_turn_count: row.get(2)?,
        boundary: row.get(3)?,
    })
}

impl Queue {
    pub fn inherited(&self, sid: &str) -> Result<Option<Fork>> {
        let conn = self.store.conn.lock().map_err(|_| Error::Storage)?;
        let id = scope_id(&conn, &self.scope(sid))?.ok_or(Error::Input)?;
        conn.query_row(
            "SELECT p.session,b.event,b.turns,b.boundary FROM side_chats b
            JOIN scopes p ON p.id=b.parent WHERE b.scope=? AND p.app=? AND p.user=? AND p.agent=?",
            params![id, self.app, self.user, self.agent],
            info,
        )
        .optional()
        .map_err(database)
    }

    pub fn branches(&self, sid: &str) -> Result<Vec<SideChat>> {
        let conn = self.store.conn.lock().map_err(|_| Error::Storage)?;
        let id = scope_id(&conn, &self.scope(sid))?.ok_or(Error::Input)?;
        let mut stmt=conn.prepare("SELECT ?1,b.event,b.turns,b.boundary,n.title,n.activity,n.read_ms<n.activity,s.session,s.id
            FROM side_chats b JOIN scopes s ON s.id=b.scope JOIN navigation n ON s.id=n.scope
            WHERE b.parent=?2 AND s.app=?3 AND s.user=?4 AND s.agent=?5 ORDER BY n.activity DESC,s.session DESC").map_err(database)?;
        let mut rows = stmt
            .query(params![sid, id, self.app, self.user, self.agent])
            .map_err(database)?;
        let mut list = Vec::new();
        while let Some(row) = rows.next().map_err(database)? {
            let lane = load(&conn, row.get(8).map_err(database)?)?.ok_or(Error::Storage)?;
            if lane.session != row.get::<_, String>(7).map_err(database)? {
                return Err(Error::Storage);
            }
            list.push(SideChat {
                fork: info(row).map_err(database)?,
                title: row.get(4).map_err(database)?,
                updated: row.get(5).map_err(database)?,
                unread: row.get(6).map_err(database)?,
                lane,
            })
        }
        Ok(list)
    }

    /// Read the parent and publish the child in the same transaction.
    /// An in-flight parent can continue immediately after the snapshot.
    pub fn fork(&self, sid: &str, mut cmd: Command, title: &str) -> Result<(String, bool)> {
        // Clients retry a fork with the same operation ID and a fresh issuedAt.
        // Bind the original (possibly empty) title, before presentation defaults.
        let digest = format!(
            "client:fork:{:x}",
            Sha256::digest(format!("{sid}\0{title}"))
        );
        let title = title.trim();
        if title.chars().count() > 200 || title.chars().any(char::is_control) {
            return Err(Error::Input);
        }
        let title = if title.is_empty() {
            "侧边会话"
        } else {
            title
        };
        cmd.action = "fork".into();
        let prior = cmd.fingerprint(sid, Some(&json!(title)))?;
        self.store.write(|tx| {
            let scope = self.scope(sid);
            let parent = scope_id(tx, &scope)?.ok_or(Error::Input)?;
            if let Some((d, r)) = self.find(tx, &cmd.operation_id)? {
                if !((r.state=="fork" && d==digest) || (r.state=="forked" && d==prior)) {
                    return Err(Error::Conflict);
                }
                let child = scope_id(tx, &self.scope(&r.session_id))?.ok_or(Error::Conflict)?;
                let matches: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM side_chats WHERE scope=? AND parent=?)",
                        params![child, parent],
                        |r| r.get(0),
                    )
                    .map_err(database)?;
                if !matches {
                    return Err(Error::Conflict);
                }
                return Ok((r.session_id, false));
            }
            let nested: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM side_chats WHERE scope=?)",
                    [parent],
                    |r| r.get(0),
                )
                .map_err(database)?;
            if nested {
                return Err(Error::Input);
            }
            let lane = load(tx, parent)?.ok_or(Error::Input)?;
            if lane.epoch != cmd.history_epoch
                || cmd.expected_revision != 0 && cmd.expected_revision != lane.revision
                || lane.session != sid
            {
                return Err(Error::Conflict);
            }
            let id = new_id();
            let source = Session::restore(scope.clone(), Store::read_entries(tx, &scope, 0)?)?;
            let branch = source.fork(&id)?;
            if scope_id(tx, branch.scope())?.is_some() {
                return Err(Error::Conflict);
            }
            let target = ensure(tx, branch.scope())?;
            let mut turns = 0;
            {
                let mut insert = tx
                    .prepare("INSERT INTO journal(scope,revision,event,run,body) VALUES(?,?,?,?,?)")
                    .map_err(database)?;
                for e in branch.entries() {
                    if e.is_input() {
                        turns += 1
                    }
                    let bytes = serde_json::to_vec(e).map_err(|_| Error::Storage)?;
                    insert
                        .execute(params![target, e.revision, e.id.0, e.run.0, bytes])
                        .map_err(database)?;
                }
            }
            let now = now_ms();
            tx.execute(
                "UPDATE scopes SET revision=?,updated_ms=? WHERE id=?",
                params![branch.revision(), now, target],
            )
            .map_err(database)?;
            tx.execute("INSERT INTO workspace_bindings(scope,project,roots) SELECT ?,project,roots FROM workspace_bindings WHERE scope=?",
                params![target,parent]).map_err(database)?;
            tx.execute("INSERT INTO model_bindings(scope,connection) SELECT ?,connection FROM model_bindings WHERE scope=?",params![target,parent]).map_err(database)?;
            tx.execute("INSERT INTO chat_choices(scope,model,thinking) SELECT ?,model,thinking FROM chat_choices WHERE scope=?",params![target,parent]).map_err(database)?;
            tx.execute("INSERT INTO chat_turns(scope,revision,model,thinking) SELECT ?,revision,model,thinking FROM chat_turns WHERE scope=? AND revision IN (SELECT revision FROM journal WHERE scope=?)", params![target,parent,target]).map_err(database)?;
            // No pending questions, grants, queued inputs, detached jobs or
            // progress subscriptions are copied. Work derives from receipts.
            tx.execute(
                "INSERT INTO documents(scope,name,revision,body)
                SELECT ?1,name,revision,body FROM documents WHERE scope=?2 AND
                (name IN ('calendar.v1','workspace.v1','launcher.v1','hosted.v1') OR name IN
                 (SELECT 'workspace.v1/' || event FROM journal WHERE scope=?1))",
                params![target, parent],
            )
            .map_err(database)?;
            let last = branch.last().map_or("", |e| e.id.0.as_str());
            tx.execute(
                "INSERT INTO side_chats(scope,parent,boundary,event,turns) VALUES(?,?,?,?,?)",
                params![target, parent, branch.revision(), last, turns],
            )
            .map_err(database)?;
            let mut child = Lane::empty(id.clone());
            save(tx, target, &mut child)?;
            tx.execute(
                "UPDATE navigation SET title=?1,renamed=1,activity=?2,read_ms=?2 WHERE scope=?3",
                params![title, now, target],
            )
            .map_err(database)?;
            self.record(
                tx,
                &digest,
                cmd.issued_at,
                &Receipt {
                    operation_id: cmd.operation_id,
                    session_id: id.clone(),
                    item_id: String::new(),
                    run_id: String::new(),
                    state: "fork".into(),
                    revision: child.revision,
                },
            )?;
            Ok((id, true))
        })
    }
}
