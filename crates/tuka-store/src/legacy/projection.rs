//! Project from immutable rows, not from the already shortened previous
//! projection. A correction may expose an event the first marker covered.
use super::*;
use std::collections::{HashMap, HashSet};
use tuka_runtime::{
    Route,
    message::{Content, Message, Role, replay_owned},
};

struct Event<'a> {
    index: usize,
    run: &'a str,
    author: &'a str,
    branch: &'a str,
    at: DateTime<Utc>,
    message: Message,
    input: Option<String>,
    before: Option<String>,
    long: HashSet<String>,
    checkpoint: Option<Window>,
}
struct Window {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    holes: HashSet<(String, i64)>,
}

impl Window {
    fn parse(c: &Value, at: DateTime<Utc>) -> Result<Self> {
        let start = timestamp(c["startTimestamp"].as_str().ok_or(Error::Storage)?)?;
        let end = timestamp(c["endTimestamp"].as_str().ok_or(Error::Storage)?)?;
        if end < start || at < end {
            return Err(Error::Conflict);
        }
        let mut holes = HashSet::new();
        for skip in c["excludedEvents"].as_array().into_iter().flatten() {
            holes.insert((
                skip["invocationId"]
                    .as_str()
                    .ok_or(Error::Storage)?
                    .to_owned(),
                timestamp(skip["timestamp"].as_str().ok_or(Error::Storage)?)?.timestamp_micros(),
            ));
        }
        Ok(Self { start, end, holes })
    }
    fn covers(&self, e: &Event<'_>) -> bool {
        e.checkpoint.is_none()
            && e.at >= self.start
            && e.at <= self.end
            && !self
                .holes
                .contains(&(e.run.into(), e.at.timestamp_micros()))
    }
    fn same(&self, old: &Self) -> bool {
        self.start == old.start && self.end == old.end
    }
    fn replaces(&self, old: &Self) -> bool {
        self.same(old)
            || self.start <= old.start
                && self.end >= old.end
                && self.holes.iter().all(|hole| {
                    hole.1 < old.start.timestamp_micros()
                        || hole.1 > old.end.timestamp_micros()
                        || old.holes.contains(hole)
                })
    }
}

fn control(name: &str) -> bool {
    matches!(
        name,
        "adk_request_confirmation" | "adk_request_credential" | "adk_request_input"
    )
}
fn visible(branch: &str, parent: &str) -> bool {
    branch.is_empty()
        || parent.is_empty()
        || branch == parent
        || branch
            .strip_prefix(parent)
            .is_some_and(|suffix| suffix.starts_with('.'))
}
fn event<'a>(e: &'a [Field], branch: &str, isolation: &str) -> Result<Option<Event<'a>>> {
    let own = str_field(&e[12])?;
    if !visible(branch, own)
        || str_field(&e[13])? != isolation
        || matches!(e[23], Field::Integer(1))
    {
        return Ok(None);
    }
    let run = str_field(&e[4])?;
    let author = str_field(&e[5])?;
    let at = timestamp(str_field(&e[14])?)?;
    let actions = json_field(&e[6])?;
    let compact = &actions["compaction"];
    let content = json_field(&e[15])?;
    let checkpoint = if compact.is_object() {
        Some(Window::parse(compact, at)?)
    } else {
        None
    };
    let data = compact
        .get("compactedContent")
        .filter(|v| v.is_object())
        .unwrap_or(&content);
    if !data.is_object() && checkpoint.is_none() {
        return Ok(None);
    }
    if data["parts"].as_array().is_some_and(|parts| {
        parts.iter().any(|p| {
            ["functionCall", "functionResponse"]
                .iter()
                .any(|k| p[*k]["name"].as_str().is_some_and(control))
        })
    }) {
        return Ok(None);
    }
    let mut message = decode_content(data)?;
    continuation::project_results(&mut message)?;
    if checkpoint.is_some() {
        if message.blocks.is_empty() {
            return Err(Error::Storage);
        }
        message.role = Role::User;
    }
    if message.blocks.is_empty() {
        return Ok(None);
    }
    let long = json_field(&e[7])?
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect::<HashSet<_>>();
    for b in &mut message.blocks {
        if let Content::Result(o) = &mut b.content {
            // A pending receipt is superseded by the actual answer for the
            // same occurrence of the call. align() handles repeated IDs.
            o.aborted = actions["requestedToolConfirmations"].get(&o.id.0).is_some()
                || (o.name == "ask_user"
                    && serde_json::from_str::<Value>(&o.body)
                        .is_ok_and(|v| v["status"] == "waiting_for_user"))
                || long.contains(&o.id.0);
        }
    }
    let tag = |key: &str| {
        data["parts"][0]["partMetadata"][key]
            .as_str()
            .filter(|s| !s.is_empty() && data["role"] == "user")
            .map(str::to_string)
    };
    Ok(Some(Event {
        input: tag("tuka.turn.input.v1"),
        before: tag("tuka.turn.before_input.v1"),
        index: 0,
        run,
        author,
        branch: own,
        at,
        message,
        long,
        checkpoint,
    }))
}

fn effective(events: &[Event<'_>]) -> Vec<usize> {
    let mut records: Vec<(usize, usize, &Window)> = vec![];
    for (index, e) in events.iter().enumerate() {
        let Some(c) = &e.checkpoint else { continue };
        let mut before = index;
        records.retain(|&(i, limit, old)| {
            if !c.replaces(old) {
                return true;
            }
            if c.same(old) && e.message == events[i].message {
                before = limit
            }
            false
        });
        records.push((index, before, c));
    }
    let mut omit = vec![false; events.len()];
    let mut insert = HashMap::<usize, Vec<usize>>::new();
    for (index, before, c) in records {
        let mut at = before;
        for (i, e) in events[..before].iter().enumerate() {
            if c.covers(e) {
                omit[i] = true;
                at = at.min(i)
            }
        }
        insert.entry(at).or_default().push(index)
    }
    let mut output = vec![];
    let mut reopened = HashSet::new();
    let mut calls = HashMap::new();
    let mut siblings = HashMap::<usize, Vec<usize>>::new();
    for (index, e) in events.iter().enumerate() {
        if let Some(markers) = insert.remove(&index) {
            output.extend(markers)
        }
        if e.checkpoint.is_some() {
            continue;
        }
        for block in &e.message.blocks {
            match &block.content {
                Content::Call(c) => {
                    calls.insert(&c.id, index);
                }
                Content::Result(r) => {
                    let Some(&batch) = calls.get(&r.id) else {
                        continue;
                    };
                    if omit[index] {
                        siblings.entry(batch).or_default().push(index);
                    } else if omit[batch]
                        && events[batch].long.contains(&r.id.0)
                        && reopened.insert(batch)
                    {
                        output.push(batch);
                        for i in siblings.remove(&batch).unwrap_or_default() {
                            if reopened.insert(i) {
                                output.push(i)
                            }
                        }
                    }
                }
                _ => (),
            }
        }
        if !omit[index] {
            output.push(index)
        }
    }
    output
}

// Verbatim framing from adkcontextcompact/adapter/history.go. Never expose
// another agent's calls as the selected agent's own executable history.
fn context(e: &Event<'_>) -> Option<Message> {
    let mut blocks = vec![Content::Text("For context:".into()).into()];
    let author = e.author;
    for b in &e.message.blocks {
        let line = match &b.content {
            Content::Text(t) if !t.is_empty() => format!("[{author}] said: {t}"),
            Content::Call(c) => format!(
                "[{author}] called tool `{}` with parameters: {}",
                c.name, c.arguments
            ),
            Content::Result(r) => {
                format!("[{author}] `{}` tool returned result: {}", r.name, r.body)
            }
            Content::Media(_) => {
                blocks.push(b.clone());
                continue;
            }
            _ => continue,
        };
        blocks.push(Content::Text(line).into());
    }
    (blocks.len() > 1).then_some(Message {
        role: Role::User,
        blocks,
    })
}

impl Archive {
    /// Inspect the public, model-visible history. Provider-private payloads
    /// stay opaque. No approvals or executable invocations are restored.
    pub fn project(&self, route: &Route, branch: &str, isolation: &str) -> Result<Vec<Message>> {
        self.project_inner(route, branch, isolation, None)
    }
    /// Restore a model-facing view only for an explicitly bound legacy
    /// connection and backend. Does not restore any runtime authorization.
    pub fn project_bound(
        &self,
        binding: &Binding<'_>,
        branch: &str,
        isolation: &str,
    ) -> Result<Vec<Message>> {
        let state = self.state()?;
        if binding.backend.trim().is_empty()
            || binding.connection.trim().is_empty()
            || binding.route.provider.trim().is_empty()
            || state["modelProvider"] != binding.connection
            || state["chatModelId"] != binding.route.model
        {
            return Err(Error::Conflict);
        }
        self.project_inner(binding.route, branch, isolation, Some(binding))
    }
    fn project_inner(
        &self,
        route: &Route,
        branch: &str,
        isolation: &str,
        binding: Option<&Binding<'_>>,
    ) -> Result<Vec<Message>> {
        let messages = self
            .project_items(branch, isolation, binding, 0)?
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>();
        replay_owned(messages, &route.provider, route.replay_policy()).map_err(Into::into)
    }
    fn project_items(
        &self,
        branch: &str,
        isolation: &str,
        binding: Option<&Binding<'_>>,
        covered: u64,
    ) -> Result<Vec<(usize, Message)>> {
        let mut events = vec![];
        for (index, e) in self.events.iter().enumerate() {
            if let Some(mut e) = event(e, branch, isolation)? {
                e.index = index;
                events.push(e)
            }
        }
        if branch.is_empty() {
            let ids = events
                .iter()
                .flat_map(|e| &e.message.blocks)
                .filter_map(|b| {
                    if let Content::Call(c) = &b.content {
                        Some(c.id.0.clone())
                    } else {
                        None
                    }
                })
                .collect::<HashSet<_>>();
            events.retain(|e| {
                !e.branch.split('.').any(|part| {
                    part.rsplit_once('@')
                        .is_some_and(|(name, id)| name != self.scope.agent && ids.contains(id))
                })
            });
        }
        let mut messages = vec![];
        let mut other = HashSet::new();
        // The persisted user row precedes its BeforeRun snapshots. Rotate
        // only contiguous pairs marked with exactly this invocation ID.
        let mut ordered = effective(&events);
        let mut pos = 0;
        while pos < ordered.len() {
            let first = ordered[pos];
            if let Some(invocation) = events[first].input.clone() {
                let mut end = pos;
                while let Some(&idx) = ordered.get(end + 1) {
                    if events[idx].before.as_ref() != Some(&invocation) {
                        break;
                    }
                    if events[idx].message.blocks.len() > 1 {
                        let tail = events[idx].message.blocks.split_off(1);
                        events[first].message.blocks.extend(tail);
                    }
                    end += 1;
                }
                ordered[pos..=end].rotate_left(1);
                pos = end;
            }
            pos += 1;
        }
        for i in ordered {
            let e = &mut events[i];
            // Decode private continuations only for surviving owner events.
            // Reopened long-running calls must pass the same checks.
            if let Some(binding) = binding
                && e.index as u64 >= covered
                && e.author == self.scope.agent
                && e.checkpoint.is_none()
                && e.message.role == Role::Assistant
            {
                continuation::restore(
                    &json_field(&self.events[e.index][15])?,
                    binding,
                    &mut e.message,
                )?;
            }
            let foreign =
                e.checkpoint.is_none() && e.author != "user" && e.author != self.scope.agent
                    || e.message
                        .blocks
                        .iter()
                        .any(|b| matches!(&b.content,Content::Result(r) if other.contains(&r.id)));
            for b in &e.message.blocks {
                if let Content::Call(c) = &b.content {
                    if foreign {
                        other.insert(c.id.clone());
                    } else {
                        other.remove(&c.id);
                    }
                }
            }
            if foreign {
                if let Some(c) = context(e) {
                    messages.push((e.index, c))
                }
            } else {
                messages.push((e.index, e.message.clone()))
            }
        }
        Ok(messages)
    }
}
impl Archive {
    /// Do not synthesize runtime actions from already executed function calls.
    /// Build the client record and its optional request position separately.
    pub(crate) fn timeline(
        &self,
        binding: Option<&Binding<'_>>,
        covered: u64,
    ) -> Result<Vec<tuka_runtime::Entry>> {
        use tuka_runtime::{
            Change, Entry, SavedCheckpoint, SavedEvent,
            message::{MessageId, RunId},
        };
        let state = self.state()?;
        let mut positions = HashMap::new();
        for (order, (index, request)) in self
            .project_items("", "", binding, covered)?
            .into_iter()
            .enumerate()
        {
            positions.insert(index, (order, request));
        }
        let parent = state["side_chat"]["parentSessionId"].as_str();
        let boundary = state["side_chat"]["forkAfterEventId"].as_str();
        let mut out = Vec::with_capacity(self.events.len());
        for (i, row) in self.events.iter().enumerate() {
            let id = str_field(&row[0])?;
            let run = str_field(&row[4])?;
            let author = str_field(&row[5])?;
            let actions = json_field(&row[6])?;
            let meta = json_field(&row[17])?;
            let compact = &actions["compaction"];
            let mut message = None;
            let checkpoint = if compact.is_object() {
                let report = &meta["tuka.compaction.record"];
                let mut m = decode_content(&compact["compactedContent"])?;
                m.role = Role::User;
                message = Some(m);
                Some(SavedCheckpoint {
                    trigger: report["trigger"].as_str().unwrap_or("threshold").into(),
                    count: report["event_count"].as_u64().unwrap_or(i as u64),
                    before: report["budget_before"].as_u64().unwrap_or_default(),
                    after: report["budget_after"].as_u64().unwrap_or_default(),
                })
            } else {
                None
            };
            let hidden = run.starts_with("metadata-")
                || matches!(row[23], Field::Integer(1))
                || !str_field(&row[13])?.is_empty()
                || !str_field(&row[12])?.is_empty();
            if message.is_none() && !hidden {
                let content = json_field(&row[15])?;
                if content["parts"].is_array()
                    && !content["parts"].as_array().is_some_and(|parts| {
                        parts.iter().any(|p| {
                            ["functionCall", "functionResponse"]
                                .iter()
                                .any(|k| p[*k]["name"].as_str().is_some_and(control))
                        })
                    })
                {
                    let m = decode_content(&content)?;
                    if !m.blocks.is_empty() {
                        message = Some(m)
                    }
                }
            }
            if let Some(m) = &mut message
                && m.role == Role::Assistant
                && let Ok(meta) = json_field(&row[19])
            {
                let mut base = 0;
                for b in &mut m.blocks {
                    let Content::Text(t) = &b.content else {
                        continue;
                    };
                    let limit = base + t.chars().count();
                    for raw in meta["citations"].as_array().into_iter().flatten().take(128) {
                        if let Ok(mut c) =
                            serde_json::from_value::<tuka_runtime::message::Citation>(raw.clone())
                            && base <= c.start_index
                            && c.start_index < c.end_index
                            && c.end_index <= limit
                        {
                            c.start_index -= base;
                            c.end_index -= base;
                            b.citations.push(c);
                        }
                    }
                    base = limit;
                }
            }
            let input = !hidden
                && checkpoint.is_none()
                && author == "user"
                && message.as_ref().is_some_and(|m| m.role == Role::User);
            let (order, projected) = match positions.remove(&i) {
                Some((n, m)) if message.as_ref() == Some(&m) => (Some(n), None),
                Some((n, m)) => (Some(n), Some(m)),
                None => (None, None),
            };
            out.push(Entry {
                scope: self.scope.clone(),
                id: MessageId(id.into()),
                run: RunId(if run.trim().is_empty() {
                    format!("metadata-{id}")
                } else {
                    run.into()
                }),
                time_ms: timestamp(str_field(&row[14])?)?.timestamp_millis().max(0) as u64,
                revision: i as u64 + 1,
                inherited_from: parent.filter(|_| boundary == Some(id)).map(str::to_owned),
                change: Change::Saved(Box::new(SavedEvent {
                    author: author.into(),
                    message,
                    input,
                    visible: !hidden || checkpoint.is_some(),
                    waiting: None,
                    snapshot: if run.starts_with("metadata-memory-")
                        || meta.get("tuke_memory_invocation").is_some()
                    {
                        Some(tuka_runtime::SnapshotSource::Memory)
                    } else if run.starts_with("metadata-mcp-")
                        || meta.get("tuka_mcp_invocation").is_some()
                    {
                        Some(tuka_runtime::SnapshotSource::Mcp)
                    } else if meta.get("tuka_side_chat_boundary").is_some() {
                        Some(tuka_runtime::SnapshotSource::SideChat)
                    } else {
                        None
                    },
                    order,
                    projected,
                    checkpoint,
                    plan: actions["stateDelta"]["workTurnModeV1"] == "plan",
                    usage: interchange::read_usage(&json_field(&row[18])?),
                    response_id: meta["response_id"].as_str().unwrap_or_default().into(),
                })),
            })
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::json;
    use tuka_runtime::{Session, user_message};

    #[test]
    fn signed_empty_call_and_adk_effective_window() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../../testdata/harness/migration.json"))
                .unwrap();
        let call = &fixture["gemini"]["call"];
        let route = Route {
            provider: "connection".into(),
            model: "mock".into(),
            signed_parts: true,
        };
        let binding = Binding {
            route: &route,
            connection: "local",
            backend: "gemini",
            title: "",
            context: None,
        };
        let scope = Scope {
            app: "app".into(),
            user: "user".into(),
            agent: "agent".into(),
            session: "test".into(),
        };
        let mut archive = Archive {
            scope: scope.clone(),
            session: vec![Field::Null; 4],
            events: vec![],
            native: None,
        };
        let time = |n| format!("2026-01-01T00:00:0{n}Z");
        for (i,content) in [
            json!({"role":"user","parts":[{"text":"original"}]}),
            json!({"role":"model","parts":[{"functionCall":call}]}),
            json!({"role":"user","parts":[{"functionResponse":{"id":"clock","name":"current_time","response":{"hour":3}}}]}),
            json!({"role":"model","parts":[{"text":"answer"}]}),
            json!({"role":"user","parts":[{"text":"retained"}]}),
        ].into_iter().enumerate(){
            let mut row=vec![Field::Null;28];
            row[0]=format!("id{i}").into();
            row[4]=format!("run{i}").into();
            row[5]=String::from(if i==0||i==4 {"user"} else {"agent"}).into();
            row[14]=time(i).into();
            row[15]=content.to_string().into();
            archive.events.push(row);
        }
        let restore = |a: &Archive| Session::restore(scope.clone(), a.timeline(Some(&binding), 0)?);
        for args in [
            None,
            Some(Value::Null),
            Some(json!({})),
            Some(fixture["gemini"]["mismatch"].clone()),
        ] {
            let mut signed = call.clone();
            if let Some(args) = &args {
                signed["args"] = args.clone()
            }
            let envelope = json!({"version":1,"provider":"gemini","items":[{"kind":"gemini_part_v1","part":{"functionCall":signed}}]});
            let sig = STANDARD.encode(format!("tuke-provider-continuation-v1:{envelope}"));
            archive.events[1][15] =
                json!({"role":"model","parts":[{"functionCall":call,"thoughtSignature":sig}]})
                    .to_string()
                    .into();
            if args.as_ref() == Some(&fixture["gemini"]["mismatch"]) {
                assert!(matches!(restore(&archive), Err(Error::Conflict)));
            } else {
                let s = restore(&archive).unwrap();
                assert_eq!(s.history(&route).unwrap().len(), 5);
                assert_eq!(s.entries()[1].calls().next().unwrap().arguments, "{}");
            }
        }
        assert!(archive.timeline(Some(&binding), 2).is_ok());
        assert!(matches!(
            archive.timeline(Some(&binding), 1),
            Err(Error::Conflict)
        ));
        let mut marker = archive.events[4].clone();
        marker[0] = String::from("checkpoint").into();
        marker[14] = time(5).into();
        let mut action = json!({"compaction":{"startTimestamp":time(0),"endTimestamp":time(4),
            "compactedContent":{"role":"user","parts":[{"text":"summary"}]}}});
        marker[6] = action.to_string().into();
        archive.events.push(marker);
        let s = restore(&archive).unwrap();
        assert_eq!(s.history(&route).unwrap(), vec![user_message("summary")]);
        assert_eq!(s.through(), 6);
        assert!(!s.can_compact().unwrap());
        action["compaction"]["excludedEvents"] =
            json!([{"invocationId":"run4","timestamp":time(4)}]);
        archive.events[5][6] = action.to_string().into();
        let s = restore(&archive).unwrap();
        assert_eq!(
            s.history(&route).unwrap(),
            vec![user_message("summary"), user_message("retained")]
        );
        assert_eq!(s.through(), 4);
        assert!(s.can_compact().unwrap());
    }
}
