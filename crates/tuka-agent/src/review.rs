//! Explicit, offline verification of unknown tool effects. Inspecting or
//! recording a receipt never calls a provider and never dispatches a tool.
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tuka_runtime::{
    Cursor, Error, Recovery, Result, Session,
    message::{CallId, Output},
};

pub fn status(session: &Session) -> Result<Value> {
    let mut v = json!({"sessionId":session.scope().session});
    match session.recovery()? {
        Recovery::Review(p) => {
            v["state"] = json!("needs_review");
            v["cursor"] = json!(p.cursor);
            v["calls"] = Value::Array(p.calls.iter().map(|call| {
                json!({"callId":call.id,"name":call.name,"args":tuka_tools::mcp::display_args(&call.name, &call.arguments)})
            }).collect());
        }
        Recovery::Generate(c) => {
            v["state"] = json!("resumable");
            v["cursor"] = json!(c);
        }
        Recovery::Waiting(p) => {
            v["state"] = json!("waiting_for_user");
            v["cursor"] = json!(p.cursor);
        }
        Recovery::Complete => v["state"] = json!("completed"),
        Recovery::Ready => v["state"] = json!("ready"),
    }
    Ok(v)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Receipt {
    call_id: CallId,
    name: String,
    result: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settlement {
    cursor: Cursor,
    receipts: Vec<Receipt>,
}
impl Settlement {
    pub fn commit(self, session: &mut Session) -> Result<Value> {
        let Recovery::Review(p) = session.recovery()? else {
            return Err(Error::Conflict);
        };
        if self.cursor != p.cursor || self.receipts.len() != p.calls.len() {
            return Err(Error::Conflict);
        }
        let mut outputs = Vec::with_capacity(self.receipts.len());
        for (call, receipt) in p.calls.iter().zip(self.receipts) {
            if receipt.call_id != call.id || receipt.name != call.name || receipt.result.is_empty()
            {
                return Err(Error::Input);
            }
            let body = Value::Object(receipt.result).to_string();
            if body.len() > 64 << 10 {
                return Err(Error::Input);
            }
            outputs.push(Output {
                id: receipt.call_id,
                name: receipt.name,
                body,
                media: vec![],
                aborted: false,
            });
        }
        session.reconcile(&self.cursor, outputs)?;
        status(session)
    }
}
