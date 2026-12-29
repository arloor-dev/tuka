//! Session interchange only. No permission, task, credential, queue, media
//! payload or workspace file is imported into a running agent.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::SecondsFormat;
use serde_json::json;
use sha2::{Digest, Sha256};
use tuka_runtime::{
    Change, Entry, Finish, Outcome, Prefix, Recovery, Route, Session, Usage,
    message::{Content, Message, MessageId, Role, RunId},
};

/// Both names are supplied explicitly by the owner of the two connections.
/// A provider-private envelope may never be renamed by model name alone.
pub struct Binding<'a> {
    pub route: &'a Route,
    pub connection: &'a str,
    pub backend: &'a str,
    pub title: &'a str,
    pub context: Option<&'a Context>,
}

fn public_content(message: &Message, binding: &Binding<'_>) -> Result<Value> {
    let mut view = message.clone();
    let mut items = vec![];
    let mut sources = vec![];
    for block in &message.blocks {
        if let Content::SourceNote(note) = &block.content {
            let body = note
                .strip_prefix(tuka_runtime::SEARCH_SOURCES_PREFIX)
                .ok_or(Error::Protocol)?;
            let refs: Vec<Value> = serde_json::from_str(body).map_err(|_| Error::Protocol)?;
            sources.extend(refs);
        }
        if let Some(raw) = &block.replay {
            if raw.provider != binding.route.provider
                || raw.version != 1
                || message.role != Role::Assistant
            {
                return Err(Error::Conflict);
            }
            let item: Value = serde_json::from_slice(&raw.bytes).map_err(|_| Error::Protocol)?;
            if !item.is_object() {
                return Err(Error::Protocol);
            }
            items.push(if binding.route.signed_parts {
                json!({"kind":"gemini_part_v1","part":item})
            } else if let Content::Call(call) = &block.content {
                // ADK stores decoded arguments in the public functionCall.
                // The ordered continuation carries only position and gateway signatures.
                continuation::marker(&item, call)?
            } else {
                item
            });
        }
    }
    // The old bridge adds the source note itself when it consumes the signature.
    view.blocks
        .retain(|b| !matches!(b.content, Content::SourceNote(_)));
    let mut content = encode_content(&view)?;
    if !items.is_empty() || !sources.is_empty() {
        let mut signature = json!({"version":1,"provider":binding.backend});
        if !items.is_empty() {
            signature["items"] = json!(items)
        }
        if !sources.is_empty() {
            signature["sources"] = json!(sources)
        }
        let parts = content["parts"].as_array_mut().ok_or(Error::Protocol)?;
        if parts.is_empty() {
            parts.push(json!({"thought":true}))
        }
        parts[0]["thoughtSignature"] =
            json!(STANDARD.encode(format!("tuke-provider-continuation-v1:{signature}")));
    }
    Ok(content)
}

fn usage(value: &Usage) -> Value {
    let mut v = json!({});
    for (k, n) in [
        ("promptTokenCount", value.input),
        ("candidatesTokenCount", value.output),
        ("totalTokenCount", value.total),
        ("thoughtsTokenCount", value.reasoning),
        ("cachedContentTokenCount", value.cache_read),
    ] {
        if let Some(n) = n {
            v[k] = json!(i32::try_from(n).unwrap_or(i32::MAX))
        }
    }
    v
}
pub(super) fn read_usage(v: &Value) -> Usage {
    Usage {
        input: v["promptTokenCount"].as_u64(),
        output: v["candidatesTokenCount"].as_u64(),
        total: v["totalTokenCount"].as_u64(),
        reasoning: v["thoughtsTokenCount"].as_u64(),
        cache_read: v["cachedContentTokenCount"].as_u64(),
        ..Default::default()
    }
}
fn sql(time: DateTime<Utc>) -> String {
    time.format("%Y-%m-%d %H:%M:%S%.6f%:z").to_string()
}
fn iso(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Micros, true)
}

// Go writes an owner marker on the content part. A side chat keeps the
// immutable model-visible text under its own scope, never the parent's ACKs.
pub(crate) fn owner_json(scope: &Scope) -> Result<String> {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "PascalCase")]
    struct Owner<'a> {
        app: &'a str,
        user: &'a str,
        session: &'a str,
        agent: &'a str,
        branch: &'a str,
        isolation_scope: &'a str,
    }
    let raw = serde_json::to_string(&Owner {
        app: &scope.app,
        user: &scope.user,
        session: &scope.session,
        agent: &scope.agent,
        branch: "",
        isolation_scope: "",
    })
    .map_err(|_| Error::Storage)?;
    // encoding/json escapes these characters by default.
    Ok(raw
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029"))
}
fn async_owner(scope: &Scope, first: &str) -> Result<String> {
    let mut bytes = owner_json(scope)?.into_bytes();
    bytes.extend_from_slice(first.as_bytes());
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

struct Writer<'a> {
    async_owner: String,
    inherited: usize,
    scope: &'a Scope,
    last: i64,
    rows: Vec<Vec<Field>>,
    first: Vec<DateTime<Utc>>,
    end: Vec<DateTime<Utc>>,
}

impl Writer<'_> {
    fn next(&mut self, e: &Entry) -> Result<DateTime<Utc>> {
        let clock = i64::try_from(e.time_ms)
            .ok()
            .and_then(|ms| ms.checked_mul(1000))
            .ok_or(Error::Input)?;
        self.last = clock.max(self.last.checked_add(1).ok_or(Error::Input)?);
        DateTime::from_timestamp_micros(self.last).ok_or(Error::Input)
    }
    fn event(&self, e: &Entry, at: DateTime<Utc>) -> Vec<Field> {
        let mut row = vec![Field::Null; 28];
        for (i, text) in [
            (0, &e.id.0),
            (1, &self.scope.app),
            (2, &self.scope.user),
            (3, &self.scope.session),
            (4, &e.run.0),
            (5, &self.scope.agent),
        ] {
            row[i] = Field::Text(text.clone())
        }
        row[6] = Field::Blob(br#"{"stateDelta":{},"artifactDelta":{}}"#.to_vec());
        row[12] = Field::Text(String::new());
        row[13] = Field::Text(String::new());
        row[14] = Field::Text(sql(at));
        for i in [23, 24, 27] {
            row[i] = Field::Integer(0)
        }
        row
    }
    fn push(
        &mut self,
        e: &Entry,
        binding: &Binding<'_>,
        closed: Option<Message>,
        range: Option<(DateTime<Utc>, DateTime<Utc>)>,
    ) -> Result<()> {
        let inherited = self.first.len() < self.inherited;
        let mut at = self.next(e)?;
        if let Change::User { snapshots, .. } = &e.change {
            for (index, snapshot) in snapshots.iter().enumerate() {
                let mut row = self.event(e, at);
                use tuka_runtime::SnapshotSource;
                let (label, marker) = match snapshot.source {
                    SnapshotSource::Memory => ("memory", "tuke_memory_invocation"),
                    SnapshotSource::Mcp => ("mcp", "tuka_mcp_invocation"),
                    SnapshotSource::SideChat => ("sidechat", "tuka_side_chat_boundary"),
                    SnapshotSource::Host => return Err(Error::Unsupported),
                };
                row[0] = Field::Text(format!("{label}-{}-{index}", e.id.0));
                row[4] = Field::Text(format!("metadata-{label}-{}", e.run.0));
                let mut body = encode_content(&snapshot.message)?;
                body["parts"][0]["partMetadata"] = json!({"tuka.turn.before_input.v1":e.run});
                row[15] = Field::Text(body.to_string());
                row[17] = Field::Text(json!({(marker):e.run}).to_string());
                self.rows.push(row);
                at = self.next(e)?;
            }
        }
        if let Change::Model { context, .. } = &e.change {
            for (i, note) in context.iter().enumerate() {
                if note.source != "tuka_async_delivery" {
                    return Err(Error::Unsupported);
                }
                let mut row = self.event(e, at);
                row[0] = Field::Text(format!("async-{}-{i}", e.id.0));
                row[4] = Field::Text(format!("metadata-async-{}", e.run.0));
                let mut body = encode_content(&note.message)?;
                body["parts"][0]["partMetadata"] = json!({"tuka_async_delivery":self.async_owner});
                row[15] = Field::Text(body.to_string());
                if !inherited {
                    let mut meta = note.metadata.clone();
                    if let Some(obj) = meta.as_object_mut() {
                        obj.remove("owner");
                        obj.remove("terminal");
                    }
                    row[17] = Field::Text(meta.to_string());
                }
                self.rows.push(row);
                at = self.next(e)?;
            }
        }
        self.first.push(at);
        self.end.push(at);
        let mut row = self.event(e, at);
        let mut actions = json!({"stateDelta":{},"artifactDelta":{}});
        let content = match &e.change {
            Change::Saved(_) => return Err(Error::Unsupported),
            Change::User {
                message, origin, ..
            } => {
                row[5] = Field::Text("user".into());
                if origin.plan {
                    actions["stateDelta"]["workTurnModeV1"] = json!("plan")
                }
                encode_content(message)?
            }
            Change::Model {
                message,
                usage: u,
                context,
                finish,
            } => {
                for note in context {
                    if !inherited
                        && *finish != Finish::Interrupted
                        && let Some(ack) = note.metadata.get("tuka_async_delivery")
                        && ack.as_array().is_some_and(|ids| !ids.is_empty())
                    {
                        row[17] = Field::Text(json!({"tuka_async_ack":ack}).to_string());
                    }
                }
                row[18] = Field::Text(usage(u).to_string());
                row[24] = Field::Integer(i64::from(
                    *finish == Finish::Answer && e.calls().next().is_none(),
                ));
                row[27] = Field::Integer(i64::from(*finish == Finish::Interrupted));
                let mut citations = vec![];
                let mut base = 0;
                for b in &message.blocks {
                    let Content::Text(t) = &b.content else {
                        continue;
                    };
                    let len = t.chars().count();
                    for mut c in b.citations.iter().cloned() {
                        if c.start_index < c.end_index && c.end_index <= len {
                            c.start_index += base;
                            c.end_index += base;
                            citations.push(c);
                        }
                    }
                    base += len;
                }
                if !citations.is_empty() {
                    row[19] = Field::Text(json!({"citations":citations}).to_string());
                }
                public_content(message, binding)?
            }
            Change::Results {
                message, outcomes, ..
            } => {
                for block in &message.blocks {
                    if let Content::Result(out) = &block.content
                        && out.name == "write_artifact"
                        && !out.aborted
                        && let Ok(v) = serde_json::from_str::<Value>(&out.body)
                        && v["type"] == "implementation_plan"
                        && v.get("error").is_none()
                        && let Some(id) = v["artifact_id"].as_str()
                        && uuid::Uuid::parse_str(id).is_ok()
                        && let Some(rev) = v["revision"].as_u64()
                    {
                        actions["artifactDelta"][format!("tuka-plan-{id}.md")] = json!(rev);
                    }
                }
                row[24] = Field::Integer(i64::from(outcomes.contains(&Outcome::Final)));
                encode_content(closed.as_ref().unwrap_or(message))?
            }
            Change::Resolved { .. } if closed.is_some() => {
                encode_content(&closed.ok_or(Error::Conflict)?)?
            }
            Change::Resolved { .. } | Change::Question { .. } => return Ok(()),
            Change::Summary {
                through,
                idle,
                budget_before,
                budget_after,
                message,
                usage: u,
                ..
            } => {
                let (start, end) = match range {
                    Some(pair) => pair,
                    None => (
                        timestamp(str_field(&self.rows.first().ok_or(Error::Conflict)?[14])?)?,
                        *self.end.get(*through as usize - 1).ok_or(Error::Conflict)?,
                    ),
                };
                let compacted = encode_content(message)?;
                actions["compaction"] = json!({"startTimestamp":iso(start),"endTimestamp":iso(end),
                    "compactedContent":compacted});
                row[18] = Field::Text(usage(u).to_string());
                if let Some(record) = idle {
                    row[17]=Field::Text(json!({"tuka.compaction.record":{"trigger":"idle","budget_before":record.budget_before,"budget_after":record.budget_after}}).to_string())
                } else if let Some(before) = budget_before {
                    let mut record = json!({"budget_before":before});
                    if let Some(after) = budget_after {
                        record["budget_after"] = json!(after);
                    }
                    row[17] = Field::Text(json!({"tuka.compaction.record":record}).to_string());
                }
                row[5] = Field::Text("model".into());
                compacted
            }
        };
        row[6] = Field::Blob(actions.to_string().into_bytes());
        row[15] = Field::Text(content.to_string());
        self.rows.push(row);
        Ok(())
    }
}

/// Collapse only receipts that the model could not yet have seen.
/// A reviewed call may have no original receipt at all.
fn closed_receipts(entries: &[Entry], index: usize) -> Result<Option<Message>> {
    let first = &entries[index];
    let mut out = match &first.change {
        Change::Results { message, .. } => message.clone(),
        Change::Resolved { message, .. }
            if index > 0 && matches!(entries[index - 1].change, Change::Model { .. }) =>
        {
            message.clone()
        }
        _ => return Ok(None),
    };
    for next in &entries[index + 1..] {
        match &next.change {
            Change::Question { .. } => continue,
            Change::Resolved { message, .. } => {
                for block in &message.blocks {
                    let Content::Result(reply) = &block.content else {
                        return Err(Error::Conflict);
                    };
                    let slot = out
                        .blocks
                        .iter_mut()
                        .find(|slot| matches!(&slot.content,Content::Result(r) if r.id==reply.id))
                        .ok_or(Error::Conflict)?;
                    *slot = block.clone();
                }
            }
            _ => break,
        }
    }
    Ok(Some(out))
}

impl Archive {
    /// Independently encode a completed native conversation. The standard
    /// tables suffice for display. Private native state remains in a versioned
    /// extension. There is deliberately no import into a live Store here.
    pub fn from_session(session: &Session, binding: &Binding<'_>) -> Result<Self> {
        if binding.backend.trim().is_empty()
            || binding.connection.trim().is_empty()
            || binding.route.provider.trim().is_empty()
        {
            return Err(Error::Config);
        }
        if !matches!(session.recovery()?, Recovery::Complete) {
            return Err(Error::Unresolved);
        }
        let scope = session.scope();
        let mut writer = Writer {
            scope,
            inherited: session
                .entries()
                .iter()
                .position(|e| e.inherited_from.is_some())
                .map_or(0, |i| i + 1),
            async_owner: async_owner(scope, &session.entries().first().ok_or(Error::Input)?.id.0)?,
            last: -1,
            rows: vec![],
            first: vec![],
            end: vec![],
        };
        let entries = session.entries();
        for (index, e) in entries.iter().enumerate() {
            writer.push(e, binding, closed_receipts(entries, index)?, None)?;
            if let Change::Summary {
                live_head: Some(head),
                through,
                ..
            } = &e.change
            {
                let pos = entries[..index]
                    .iter()
                    .rposition(|v| v.id == *head)
                    .ok_or(Error::Conflict)?;
                if pos < *through as usize {
                    let row = writer.rows.last_mut().ok_or(Error::Conflict)?;
                    let mut actions = json_field(&row[6])?;
                    actions["compaction"]["excludedEvents"] = json!([{"invocationId":entries[pos].run,"timestamp":iso(writer.first[pos])}]);
                    row[6] = Field::Blob(actions.to_string().into_bytes());
                }
            }
        }
        let first = writer.rows.first().ok_or(Error::Input)?[14].clone();
        let last = writer.rows.last().ok_or(Error::Input)?[14].clone();
        let activity = timestamp(str_field(&last)?)?.timestamp_millis();
        let mut state = json!({"modelProvider":binding.connection,"title":binding.title,"_tukeActivityAtUnixMilli":activity});
        state["chatModelId"] = json!(binding.route.model);
        if let Some(ctx) = binding.context {
            if !ctx.connection.is_empty() && ctx.connection != binding.connection {
                return Err(Error::Conflict);
            }
            if binding.title.is_empty() {
                state["title"] = json!(ctx.title)
            }
            if !ctx.project.is_empty() {
                state["projectId"] = json!(ctx.project)
            }
            if !ctx.roots.is_empty() {
                state["workspaceRoots"] = json!(ctx.roots)
            }
            if !ctx.thinking.is_empty() {
                state["chatThinkingLevel"] = json!(ctx.thinking)
            }
            if let Some(parent) = &ctx.empty_fork {
                state["side_chat"] = json!({"parentSessionId":parent,"forkTurnCount":0})
            }
        }
        if let Some((i, parent)) = entries
            .iter()
            .enumerate()
            .find_map(|(i, e)| e.inherited_from.as_ref().map(|p| (i, p)))
        {
            let turns = entries[..=i]
                .iter()
                .filter(|e| matches!(e.change, Change::User { .. }))
                .count();
            state["side_chat"] = json!({"parentSessionId":parent,"forkAfterEventId":entries[i].id,"forkTurnCount":turns});
        }
        let mut archive = Self {
            scope: scope.clone(),
            session: vec![
                scope.app.clone().into(),
                scope.user.clone().into(),
                scope.session.clone().into(),
                state.to_string().into(),
                first,
                last,
            ],
            events: writer.rows,
            native: None,
        };
        let body = serde_json::to_vec(entries).map_err(|_| Error::Storage)?;
        archive.native = Some((archive.seal(&body), body));
        Ok(archive)
    }

    // Detect stale extensions when the old application changes the public
    // rows. This is a consistency check, not authentication of untrusted input.
    fn seal(&self, body: &[u8]) -> Vec<u8> {
        let mut hash = Sha256::new();
        hash.update(b"tuka_runtime_v1\0");
        hash.update((body.len() as u64).to_le_bytes());
        hash.update(body);
        for field in self.session.iter().chain(self.events.iter().flatten()) {
            match field {
                Field::Null => hash.update([0]),
                Field::Integer(v) => {
                    hash.update([1]);
                    hash.update(v.to_le_bytes())
                }
                Field::Real(v) => {
                    hash.update([2]);
                    hash.update(v.to_le_bytes())
                }
                Field::Text(s) => {
                    hash.update([3]);
                    hash.update((s.len() as u64).to_le_bytes());
                    hash.update(s.as_bytes())
                }
                Field::Blob(b) => {
                    hash.update([4]);
                    hash.update((b.len() as u64).to_le_bytes());
                    hash.update(b)
                }
            }
        }
        hash.finalize().to_vec()
    }

    pub fn restore_native(&self) -> Result<Session> {
        let (seal, body) = self.native.as_ref().ok_or(Error::Unsupported)?;
        if *seal != self.seal(body) {
            return Err(Error::Conflict);
        }
        let entries: Vec<Entry> = serde_json::from_slice(body).map_err(|_| Error::Storage)?;
        Session::restore(self.scope.clone(), entries)
    }

    /// Strict visible-only reconstruction of ordinary public turns. No
    /// inference of live approvals, permissions or raw provider signatures.
    pub fn restore_public(&self, prefix: &Prefix) -> Result<Session> {
        let mut entries = Vec::new();
        let fingerprint = prefix.fingerprint()?;
        let declarations = prefix.declarations_hash()?;
        for row in &self.events {
            let author = str_field(&row[5])?;
            let actions = json_field(&row[6])?;
            if !matches!(author, "user") && author != self.scope.agent
                || !str_field(&row[12])?.is_empty()
                || !str_field(&row[13])?.is_empty()
                || [23, 27]
                    .iter()
                    .any(|i| matches!(row[*i], Field::Integer(1)))
                || [7, 8, 9, 10, 11, 25, 26].iter().any(|i| {
                    !str_field(&row[*i]).is_ok_and(|s| matches!(s, "" | "[]" | "{}" | "null"))
                })
                || !actions.as_object().is_some_and(|m| {
                    m.keys()
                        .all(|k| matches!(k.as_str(), "stateDelta" | "artifactDelta"))
                })
            {
                return Err(Error::Unsupported);
            }
            let value = json_field(&row[15])?;
            if value["parts"]
                .as_array()
                .is_some_and(|p| p.iter().any(|v| v.get("thoughtSignature").is_some()))
            {
                return Err(Error::Unsupported);
            }
            let mut message = decode_content(&value)?;
            continuation::project_results(&mut message)?;
            let change = match message.role {
                Role::User if author == "user" => Change::User {
                    model: actions["stateDelta"]["lastChatModel"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    message,
                    frozen: None,
                    prefix: fingerprint.clone(),
                    declarations: declarations.clone(),
                    origin: tuka_runtime::Origin {
                        plan: actions["stateDelta"]["workTurnModeV1"] == "plan",
                        ..Default::default()
                    },
                    snapshots: vec![],
                },
                Role::Assistant if author == self.scope.agent => Change::Model {
                    context: vec![],
                    message,
                    usage: read_usage(&json_field(&row[18])?),
                    finish: Finish::Answer,
                },
                Role::Tool if author == self.scope.agent => {
                    if message.blocks.iter().any(|b| !matches!(&b.content,Content::Result(o) if o.name!="ask_user" && !o.aborted)){
                        return Err(Error::Unsupported)
                    }
                    let outcomes = vec![Outcome::Continue; message.blocks.len()];
                    Change::Results {
                        message,
                        outcomes,
                        edits: vec![],
                    }
                }
                _ => return Err(Error::Unsupported),
            };
            entries.push(Entry {
                inherited_from: None,
                scope: self.scope.clone(),
                id: MessageId(str_field(&row[0])?.into()),
                run: RunId(str_field(&row[4])?.into()),
                time_ms: timestamp(str_field(&row[14])?)?
                    .timestamp_millis()
                    .try_into()
                    .map_err(|_| Error::Storage)?,
                revision: entries.len() as u64 + 1,
                change,
            })
        }
        Session::restore(self.scope.clone(), entries)
    }
}
/// Additional catalog details in the isolated runtime. Read optional
/// tables without initializing a queue or upgrading a checkpointed copy.
#[derive(Default)]
pub struct Context {
    pub project: String,
    pub roots: Vec<std::path::PathBuf>,
    pub title: String,
    pub connection: String,
    pub model: String,
    pub thinking: String,
    pub empty_fork: Option<String>,
}
impl crate::Store {
    pub fn archive_context(&self, scope: &Scope) -> Result<Context> {
        let conn = self.conn.lock().map_err(|_| Error::Storage)?;
        let id = crate::scope_id(&conn, scope)?.ok_or(Error::Input)?;
        let has = |table: &str| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
                [table],
                |r| r.get::<_, bool>(0),
            )
            .map_err(database)
        };
        let mut context = Context::default();
        if has("workspace_bindings")?
            && let Some((project, data)) = conn
                .query_row(
                    "SELECT project,roots FROM workspace_bindings WHERE scope=?",
                    [id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
                )
                .optional()
                .map_err(database)?
        {
            context.project = project;
            context.roots = serde_json::from_slice(&data).map_err(|_| Error::Storage)?;
        }
        if has("model_bindings")? {
            context.connection = conn
                .query_row(
                    "SELECT connection FROM model_bindings WHERE scope=?",
                    [id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(database)?
                .unwrap_or_default();
        }
        if has("chat_choices")?
            && let Some((model, thinking)) = conn
                .query_row(
                    "SELECT model,thinking FROM chat_choices WHERE scope=?",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(database)?
        {
            context.model = model;
            context.thinking = thinking;
        }
        if has("navigation")? {
            context.title = conn
                .query_row("SELECT title FROM navigation WHERE scope=?", [id], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(database)?
                .unwrap_or_default();
        }
        if has("side_chats")? {
            context.empty_fork=conn.query_row("SELECT s.session FROM side_chats b JOIN scopes s ON s.id=b.parent WHERE b.scope=? AND b.boundary=0",[id],|r|r.get(0)).optional().map_err(database)?;
        }
        Ok(context)
    }
}
mod desktop;
pub(crate) use desktop::append;
