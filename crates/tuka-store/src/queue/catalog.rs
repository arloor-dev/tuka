//! Small owner-scoped navigation records. The list query never reads
//! journal payloads or queued message bodies, even for encrypted histories.
use super::*;
use tuka_runtime::message::Content;

#[derive(Default)]
pub struct Navigation {
    pub pinned: Option<bool>,
    pub archived: Option<bool>,
    pub unread: Option<bool>,
    pub read_through: Option<i64>,
}

pub struct Position {
    pub pinned: bool,
    pub updated_ms: u64,
    pub id: String,
}
pub struct Listing {
    pub source: String,
    pub connection: Option<String>,
    pub project_id: String,
    pub position: Position,
    pub title: String,
    pub archived: bool,
    pub unread: bool,
    pub running: bool,
}
const LISTING: &str = "SELECT s.session,n.title,n.activity,n.pinned,n.archived,n.read_ms<n.activity,n.running,COALESCE(b.project,''),m.connection,COALESCE(src.source,'')
            FROM scopes s JOIN navigation n ON n.scope=s.id LEFT JOIN workspace_bindings b ON b.scope=s.id LEFT JOIN model_bindings m ON m.scope=s.id LEFT JOIN session_sources src ON src.scope=s.id WHERE s.app=?1 AND s.user=?2 AND s.agent=?3";
fn decode_listing(row: &rusqlite::Row<'_>) -> rusqlite::Result<Listing> {
    Ok(Listing {
        position: Position {
            id: row.get(0)?,
            updated_ms: row.get(2)?,
            pinned: row.get(3)?,
        },
        title: row.get(1)?,
        archived: row.get(4)?,
        unread: row.get(5)?,
        running: row.get(6)?,
        project_id: row.get(7)?,
        connection: row.get(8)?,
        source: row.get(9)?,
    })
}

#[derive(Default)]
pub struct Query {
    pub project_id: Option<String>,
    pub title: String,
    pub after: Option<Position>,
    pub pinned: Option<bool>,
    pub archived: bool,
    pub unread: bool,
    pub legacy: bool,
    pub limit: usize,
}

pub fn input_title(message: &str, files: bool) -> String {
    let value = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.is_empty() {
        return if files {
            "文件分析"
        } else {
            "图片分析"
        }
        .to_owned();
    }
    if value.chars().count() > 28 {
        return value.chars().take(27).chain(std::iter::once('…')).collect();
    }
    value
}
fn title(entry: &Entry) -> Option<String> {
    let Change::User { message, .. } = &entry.change else {
        return None;
    };
    let text = message
        .blocks
        .iter()
        .find_map(|b| match &b.content {
            Content::Text(t) if t != "/plan\n" && !t.trim().is_empty() => Some(t.as_str()),
            _ => None,
        })
        .unwrap_or_default();
    let files = message
        .blocks
        .iter()
        .any(|b| matches!(&b.content,Content::Media(m) if !m.mime.starts_with("image/")));
    Some(input_title(text, files))
}

pub(super) fn save_lane(tx: &Transaction<'_>, id: i64, lane: &Lane) -> Result<()> {
    tx.execute(
        "INSERT INTO navigation(scope,activity,running) VALUES(?,?,?)
       ON CONFLICT(scope) DO UPDATE SET running=excluded.running",
        params![id, now_ms(), lane.running()],
    )
    .map_err(database)?;
    Ok(())
}
pub(super) fn committed(tx: &Transaction<'_>, id: i64, e: &Entry) -> Result<()> {
    if matches!(e.change, Change::Summary { .. }) {
        return Ok(());
    }
    let title = if e.revision == 1 { title(e) } else { None };
    tx.execute(
        "UPDATE navigation SET activity=MAX(activity,?),
        title=CASE WHEN renamed THEN title ELSE COALESCE(?,title) END WHERE scope=?",
        params![e.time_ms, title, id],
    )
    .map_err(database)?;
    Ok(())
}
impl Queue {
    // Additive version-one upgrade for isolated directories created before
    // navigation was supported. At most the first event per missing row.
    pub(super) fn initialize_catalog(&self) -> Result<()> {
        self.store.write(|tx|{
            let mut stmt=tx.prepare("SELECT l.scope, l.state, COALESCE(NULLIF(s.updated_ms,0),l.updated_ms), j.body
                FROM lanes l JOIN scopes s ON s.id=l.scope
                LEFT JOIN journal j ON j.scope=l.scope AND j.revision=1
                WHERE s.app=? AND s.user=? AND s.agent=? AND NOT EXISTS(SELECT 1 FROM navigation n WHERE n.scope=l.scope)").map_err(database)?;
            let mut rows=stmt.query(params![self.app,self.user,self.agent]).map_err(database)?;
            while let Some(row)=rows.next().map_err(database)? {
                let id:i64=row.get(0).map_err(database)?;
                let lane:Lane=serde_json::from_slice(row.get_ref(1).map_err(database)?.as_blob().map_err(|_|Error::Storage)?).map_err(|_|Error::Storage)?;
                let time:u64=row.get(2).map_err(database)?;
                let first:Option<Vec<u8>>=row.get(3).map_err(database)?;
                let name=first.map(|data|serde_json::from_slice::<Entry>(&data).map_err(|_|Error::Storage)).transpose()?.as_ref().and_then(title);
                tx.execute("INSERT INTO navigation(scope,title,activity,running) VALUES(?,COALESCE(?,'新会话'),?,?)",params![id,name,time,lane.running()]).map_err(database)?;
            }
            Ok(())
        })
    }
    /// The detail view and sidebar share one activity/read cursor, including
    /// empty histories after rollback and branches with an inherited prefix.
    pub fn listing(&self, sid: &str) -> Result<Listing> {
        let db = self.store.conn.lock().map_err(|_| Error::Storage)?;
        db.query_row(
            &format!("{LISTING} AND s.session=?4"),
            params![self.app, self.user, self.agent, sid],
            decode_listing,
        )
        .map_err(database)
    }
    pub fn list(&self, q: Query) -> Result<Vec<Listing>> {
        self.list_filtered(q, None)
    }
    pub fn list_channels(&self, q: Query, source: &str) -> Result<Vec<Listing>> {
        self.list_filtered(q, Some(source))
    }
    fn list_filtered(&self, q: Query, source: Option<&str>) -> Result<Vec<Listing>> {
        let db = self.store.conn.lock().map_err(|_| Error::Storage)?;
        if !q.legacy && (!(1..=100).contains(&q.limit) || q.title.chars().count() > 100) {
            return Err(Error::Input);
        }
        let select = format!(
            "{LISTING} AND (s.revision>0 OR s.updated_ms>0 OR src.source IN ('feishu','weixin'))
            AND NOT EXISTS(SELECT 1 FROM side_chats b WHERE b.scope=s.id)"
        );
        if q.legacy {
            let mut stmt = db
                .prepare(&format!("{select} ORDER BY n.activity DESC,s.session DESC"))
                .map_err(database)?;
            return stmt
                .query_map(params![self.app, self.user, self.agent], decode_listing)
                .map_err(database)?
                .collect::<rusqlite::Result<_>>()
                .map_err(database);
        }
        let mut stmt = db
            .prepare(&format!(
                "{select}
            AND (?13 IS NULL OR (src.source IN ('feishu','weixin','schedule') AND (?13='' OR src.source=?13)))
            AND (?12 IS NULL OR COALESCE(b.project,'')=?12)
            AND n.archived=?4 AND (?5 IS NULL OR n.pinned=?5) AND (NOT ?6 OR n.read_ms<n.activity)
            AND (?7='' OR instr(lower(n.title),lower(?7))>0)
            AND (?8 IS NULL OR (n.pinned,n.activity,s.session)<(?8,?9,?10))
            ORDER BY n.pinned DESC,n.activity DESC,s.session DESC LIMIT ?11"
            ))
            .map_err(database)?;
        let after = q.after.as_ref();
        stmt.query_map(
            params![
                self.app,
                self.user,
                self.agent,
                q.archived,
                q.pinned,
                q.unread,
                q.title.trim(),
                after.map(|p| p.pinned),
                after.map(|p| p.updated_ms),
                after.map(|p| &p.id),
                q.limit + 1,
                q.project_id,
                source
            ],
            decode_listing,
        )
        .map_err(database)?
        .collect::<rusqlite::Result<_>>()
        .map_err(database)
    }
    pub fn session_model(&self, sid: &str) -> Result<SessionModel> {
        self.model_choice(sid, true)
    }

    /// The claimed item is only a proposal until its input is committed.
    pub fn previous_model(&self, session: &Session) -> Result<SessionModel> {
        let sid = &session.scope().session;
        if &self.scope(sid) != session.scope() {
            return Err(Error::Denied);
        }
        let mut choice = self.model_choice(sid, false)?;
        if choice.model.is_empty() {
            if let Some(Change::User { model, .. }) = session
                .entries()
                .iter()
                .rev()
                .find(|e| e.is_input())
                .map(|e| &e.change)
            {
                choice.model.clone_from(model)
            }
            if choice.model.is_empty() && self.store.files.is_some() {
                let conn = self.store.conn.lock().map_err(|_| Error::Storage)?;
                choice.model=conn.query_row("SELECT IFNULL(json_extract(CAST(state AS TEXT),'$.lastChatModel'),'') FROM sessions WHERE app_name=? AND user_id=? AND id=?",params![self.app,self.user,sid], |r|r.get(0)).optional().map_err(database)?.unwrap_or_default()
            }
        }
        Ok(choice)
    }
    fn model_choice(&self, sid: &str, proposed: bool) -> Result<SessionModel> {
        let conn = self.store.conn.lock().map_err(|_| Error::Storage)?;
        let id = scope_id(&conn, &self.scope(sid))?.ok_or(Error::Input)?;
        let mut selected=conn.query_row(
            "SELECT IFNULL(m.connection,''),COALESCE(t.model,c.model,''),COALESCE(t.thinking,c.thinking,'') FROM scopes s
             LEFT JOIN model_bindings m ON m.scope=s.id LEFT JOIN chat_choices c ON c.scope=s.id
             LEFT JOIN chat_turns t ON t.scope=s.id AND t.revision=(SELECT max(revision) FROM chat_turns WHERE scope=s.id)
             WHERE s.id=?",[id],|r|Ok(SessionModel{connection:r.get(0)?,model:r.get(1)?,thinking:r.get(2)?})).map_err(database)?;
        if !proposed {
            return Ok(selected);
        }
        let lane = load(&conn, id)?;
        if self.store.files.is_some() && let Some(lane)=&lane
            && (lane.waiting.is_some()||lane.active.as_ref().is_some_and(|a|a.kind=="resume"))
            && let Some(raw)=conn.query_row("SELECT origin FROM tuka_hitl_questions WHERE app=? AND user=? AND sid=? AND phase IN ('collecting','accepted','resuming','stopping')",
                params![self.app,self.user,sid],|r|r.get::<_,String>(0)).optional().map_err(database)?{
            let origin:Value=serde_json::from_str(&raw).map_err(|_|Error::Storage)?;
            if let Some(provider)=origin["Provider"].as_str().filter(|v|!v.is_empty()){
                if !selected.connection.is_empty()&&selected.connection!=provider{return Err(Error::Conflict)}
                selected.connection=provider.to_owned();
            }
            if let Some(model)=origin["Model"].as_str().filter(|v|!v.is_empty()){
                selected.model=model.to_owned();
                selected.thinking=origin["Thinking"].as_str().unwrap_or_default().to_owned();
            }
        }
        if let Some(active) = lane.and_then(|v| v.active)
            && active.phase == "claimed"
            && matches!(active.kind.as_str(), "message" | "legacy")
            && let Some(chat) = active.input().get("chatModel").filter(|v| !v.is_null())
        {
            selected.model = chat["id"].as_str().ok_or(Error::Storage)?.into();
            selected.thinking = chat["thinkingLevel"].as_str().ok_or(Error::Storage)?.into();
        }
        Ok(selected)
    }
    pub fn source(&self, sid: &str) -> Result<String> {
        let db = self.store.conn.lock().map_err(|_| Error::Storage)?;
        let Some(id) = scope_id(&db, &self.scope(sid))? else {
            return Ok(String::new());
        };
        Ok(db
            .query_row(
                "SELECT source FROM session_sources WHERE scope=?",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(database)?
            .unwrap_or_default())
    }
    pub fn title(&self, sid: &str) -> Result<String> {
        let db = self.store.conn.lock().map_err(|_| Error::Storage)?;
        let id = scope_id(&db, &self.scope(sid))?.ok_or(Error::Input)?;
        db.query_row("SELECT title FROM navigation WHERE scope=?", [id], |r| {
            r.get(0)
        })
        .optional()
        .map_err(database)?
        .ok_or(Error::Input)
    }
    /// A background title belongs to exactly one committed opening message.
    /// Never resurrect a removed session or overwrite an explicit rename.
    pub fn generated_title(
        &self,
        sid: &str,
        event: &str,
        expected: &str,
        title: &str,
    ) -> Result<bool> {
        if title.is_empty() || title.contains('\0') || title.chars().count() > 30 {
            return Err(Error::Input);
        }
        self.store.write(|tx| {
            let Some(id) = scope_id(tx, &self.scope(sid))? else {
                return Ok(false);
            };
            Ok(tx
                .execute(
                    "UPDATE navigation SET title=?1 WHERE scope=?2 AND title=?3 AND renamed=0
               AND EXISTS (SELECT 1 FROM journal WHERE scope=?2 AND revision=1 AND event=?4)",
                    params![title, id, expected, event],
                )
                .map_err(database)?
                == 1)
        })
    }
    pub fn rename(&self, sid: &str, name: &str) -> Result<String> {
        let title: String = name
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(100)
            .collect();
        if title.is_empty() || title.contains('\0') {
            return Err(Error::Input);
        }
        self.store.write(|tx| {
            let id = scope_id(tx, &self.scope(sid))?.ok_or(Error::Input)?;
            if tx
                .execute(
                    "UPDATE navigation SET title=?,renamed=1 WHERE scope=?",
                    params![title, id],
                )
                .map_err(database)?
                != 1
            {
                return Err(Error::Input);
            }
            Ok(title)
        })
    }
    /// Whether another client's list can now display a different state.
    pub fn navigate(&self, sid: &str, patch: Navigation) -> Result<bool> {
        if patch.unread.is_some() && patch.read_through.is_some()
            || patch.pinned.is_none()
                && patch.archived.is_none()
                && patch.read_through.is_none()
                && patch.unread.is_none()
        {
            return Err(Error::Input);
        }
        self.store.write(|tx| {
            let id = scope_id(tx, &self.scope(sid))?.ok_or(Error::Input)?;
            let (pinned, archived, read, activity): (bool, bool, i64, i64) = tx
                .query_row(
                    "SELECT pinned,archived,read_ms,activity FROM navigation WHERE scope=?",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(database)?
                .ok_or(Error::Input)?;
            let next_pinned = patch.pinned.unwrap_or(pinned);
            let next_archived = patch.archived.unwrap_or(archived);
            let next_read = match patch.unread {
                Some(true) => 0,
                Some(false) => activity,
                None => read.max(patch.read_through.unwrap_or(0).min(activity)),
            };
            let moved = next_pinned != pinned || next_archived != archived;
            if moved || read != next_read {
                tx.execute(
                    "UPDATE navigation SET pinned=?,archived=?,read_ms=? WHERE scope=?",
                    params![next_pinned, next_archived, next_read, id],
                )
                .map_err(database)?;
            }
            Ok(moved || (read < activity) != (next_read < activity))
        })
    }
}
/// A lightweight cursor for the idle worker. No messages, media or queued
/// inputs are deserialized during a scan.
#[derive(Clone)]
pub struct Candidate {
    pub session: String,
    pub activity: u64,
    pub queue_revision: u64,
    pub revision: u64,
}
impl Queue {
    pub fn idle_candidates(
        &self,
        earliest: u64,
        latest: u64,
        after: Option<&Candidate>,
    ) -> Result<Vec<Candidate>> {
        let db = self.store.conn.lock().map_err(|_| Error::Storage)?;
        let mut stmt = db
            .prepare(
                "SELECT s.session,n.activity,l.revision,s.revision
          FROM navigation n JOIN scopes s ON n.scope=s.id JOIN lanes l ON l.scope=s.id
          WHERE s.app=?1 AND s.user=?2 AND s.agent=?3 AND NOT n.running AND NOT n.archived
          AND l.pending=0 AND s.revision>=2 AND n.activity BETWEEN ?4 AND ?5
          AND (?6 IS NULL OR (n.activity,s.session)<(?6,?7))
          ORDER BY n.activity DESC,s.session DESC LIMIT 32",
            )
            .map_err(database)?;
        stmt.query_map(
            params![
                self.app,
                self.user,
                self.agent,
                earliest,
                latest,
                after.map(|c| c.activity),
                after.map(|c| &c.session)
            ],
            |r| {
                Ok(Candidate {
                    session: r.get(0)?,
                    activity: r.get(1)?,
                    queue_revision: r.get(2)?,
                    revision: r.get(3)?,
                })
            },
        )
        .map_err(database)?
        .collect::<rusqlite::Result<_>>()
        .map_err(database)
    }
}
pub struct SessionModel {
    pub connection: String,
    pub model: String,
    pub thinking: String,
}
