//! Decode public question control records. The queue still verifies the
//! journal anchor, owner, phase and lease in its current transaction.
use crate::{database, queue::channels};
use serde_json::Value;
use tuka_runtime::{
    Change, Entry, Error, Origin, Result, SavedWait,
    checkpoint::Evidence,
    message::{CallId, MessageId},
};
use uuid::Uuid;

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

pub(crate) struct SavedOrigin {
    pub channel: String,
    pub route: Option<channels::Route>,
    pub origin: Origin,
    local_mcp: bool,
}
impl SavedOrigin {
    pub fn read(raw: &str) -> Result<Self> {
        let v: Value = serde_json::from_str(raw).map_err(|_| Error::Storage)?;
        let remote_lease = (v["Remote"] == true).then(|| {
            Uuid::parse_str(&field(&v, "AsyncLease"))
                .unwrap_or_else(|_| Uuid::nil())
                .into_bytes()
        });
        Ok(Self {
            channel: field(&v, "Channel"),
            route: channel(&v),
            origin: Origin {
                async_tasks: v["Async"] == true,
                plan: v["Plan"] == true,
                remote_lease,
                ..Default::default()
            },
            local_mcp: remote_lease.is_none() && v["Channel"] == "desktop" && v["LocalMCP"] == true,
        })
    }
}

/// Return an authority slot only for a local desktop request. Caller reads
/// the current binding from the same connection, never from a stored payload.
pub(crate) fn restore_wait<'a>(
    entries: &'a mut [Entry],
    rev: usize,
    request: String,
    original: String,
    call: String,
    raw: &str,
) -> Result<Option<&'a mut Origin>> {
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
    let source = SavedOrigin::read(raw)?;
    let local_mcp = source.local_mcp && entry.scope.user == "local";
    saved.waiting = Some(SavedWait {
        request: MessageId(request),
        original: MessageId(original),
        call,
        origin: source.origin,
    });
    saved.visible = false;
    Ok(saved
        .waiting
        .as_mut()
        .filter(|_| local_mcp)
        .map(|w| &mut w.origin))
}

pub(crate) struct Confirmation<'a> {
    pub request: &'a str,
    pub run: &'a str,
    pub call: &'a str,
    pub confirmation: &'a str,
}
impl Confirmation<'_> {
    pub fn matches(&self, model: &str, control: &str, long: &str) -> bool {
        let model: Value = serde_json::from_str(model).unwrap_or_default();
        let control: Value = serde_json::from_str(control).unwrap_or_default();
        let long: Vec<String> = serde_json::from_str(long).unwrap_or_default();
        let Some(input) = model["parts"].as_array().and_then(|parts| {
            parts
                .iter()
                .map(|p| &p["functionCall"])
                .find(|f| f["name"] == "ask_user" && f["id"] == self.call)
        }) else {
            return false;
        };
        long.iter().any(|id| id == self.confirmation)
            && control["parts"].as_array().is_some_and(|parts| {
                parts.iter().any(|p| {
                    let c = &p["functionCall"];
                    c["id"] == self.confirmation
                        && c["name"] == "adk_request_confirmation"
                        && c["args"]["originalFunctionCall"] == *input
                        && c["args"]["toolConfirmation"]["payload"]["requestId"] == self.request
                })
            })
    }

    /// Stream the already scoped, ordered rows. Never replay an open call.
    pub fn inspect(&self, rows: &mut rusqlite::Rows<'_>, agent: &str) -> Result<Evidence> {
        let Self {
            run,
            call,
            confirmation,
            ..
        } = *self;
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
                    ev.unknown_effect |=
                        inv != run || ev.input.is_some() || ev.confirmation.is_none();
                    ev.input = Some(MessageId(eid.clone()));
                    input = true;
                }
                if inv != run || author != agent {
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
}
