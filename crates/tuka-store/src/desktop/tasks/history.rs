//! Borrow only from rows whose owner, lineage, call and event references
//! were checked by Store::task_history. The raw table stays lossless.
use super::{TaskHistory, field};
use crate::desktop::logs::LogInfo;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use tuka_runtime::{Error, Result};

pub struct SavedTask<'a> {
    pub view: &'a Value,
    pub anchor: &'a str,
    pub receipt: &'a str,
    pub notice: &'a str,
    pub ack: &'a str,
    pub checkpoint: &'a str,
    pub reminded: &'a str,
    pub background: bool,
    pub remote: bool,
}

impl TaskHistory {
    pub fn tasks(&self) -> impl Iterator<Item = SavedTask<'_>> {
        self.jobs.iter().map(|v| {
            let terminal = v["Notices"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|n| n["kind"] == "terminal");
            SavedTask {
                view: v,
                anchor: field(v, "Anchor"),
                receipt: field(v, "Receipt"),
                notice: terminal
                    .map(|n| field(n, "id"))
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| field(v, "taskId")),
                ack: terminal
                    .filter(|n| n["acked"] == true)
                    .map(|n| field(n, "ackEvent"))
                    .unwrap_or_default(),
                checkpoint: field(v, "Checkpoint"),
                reminded: field(v, "remindedInput"),
                background: v["Background"] == true,
                remote: v["Origin"]["Remote"] == true,
            }
        })
    }

    pub fn child_views<'a>(&'a self, session: &'a str) -> impl Iterator<Item = (&'a str, Value)> {
        self.children.iter().map(move |v|{
            let id=field(v,"subagent_session_id");
            (id,json!({
                "taskId":id,"sessionId":session,"tool":v["tool"],"invocationId":field(v,"parent_invocation_id"),
                "callId":field(v,"parent_call_id"),"status":field(v,"status"),"revision":1,"startedAt":0,
                "finishedAt":0,"stopReason":field(v,"stop_reason"),"usage":v["usage"]
            }))
        })
    }
}

impl SavedTask<'_> {
    pub fn logs(&self) -> Result<Option<LogInfo>> {
        let v = self.view;
        if v["stdoutPath"].is_string() || v["stderrPath"].is_string() || v["logsExpired"] == true {
            Ok(Some(LogInfo::deserialize(v).map_err(|_| Error::Storage)?))
        } else {
            Ok(None)
        }
    }

    /// Old shells kept the tail as a circular buffer with a byte offset.
    pub fn shell_output(&self, stderr: bool) -> Result<(Vec<u8>, u64)> {
        let buffer = &self.view["Saved"][usize::from(stderr)];
        let mut raw = STANDARD
            .decode(field(buffer, "Bytes"))
            .map_err(|_| Error::Storage)?;
        let head = buffer["Head"].as_u64().unwrap_or_default();
        let total = buffer["Total"].as_u64().unwrap_or_default();
        if head > raw.len() as u64 || total < raw.len() as u64 {
            return Err(Error::Storage);
        }
        raw.rotate_left(head as usize);
        Ok((raw, total))
    }
    pub fn export(&self) -> Option<Value> {
        self.view["Export"]
            .is_object()
            .then(|| self.view["Export"].clone())
    }
    pub fn client_report(&self, summary: &str) -> Option<Value> {
        let v = self.view;
        let mut detail = v["uiResult"].clone();
        for (k, name) in [
            ("stepRecords", "step_records"),
            ("compaction", "compaction"),
            ("subagentSessionId", "subagent_session_id"),
        ] {
            if !v[k].is_null() && detail[name].is_null() {
                detail[name] = v[k].clone();
            }
        }
        if !detail.is_object() {
            return None;
        }
        if detail["summary"].is_null() {
            detail["summary"] = json!(summary)
        }
        Some(detail)
    }
}
