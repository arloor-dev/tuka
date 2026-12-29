use serde::Deserialize;
use std::collections::HashMap;
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    #[serde(default)]
    pub parent_session_id: String,
    #[serde(default)]
    pub allowed_actions: Vec<String>,
    pub session_id: String,
    pub instance_id: String,
    pub boot_id: String,
    pub history_epoch: u64,
    pub revision: u64,
    pub gate: String,
    pub question_id: Option<String>,
    #[serde(default)]
    pub pause_reason: String,
    pub active: Option<Attempt>,
    pub last_run_error: Option<RunError>,
    #[serde(default)]
    pub last_finish_at: u64,
    pub queue: Vec<Item>,
}
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RunError {
    pub run_id: String,
    pub code: String,
    #[serde(default)]
    pub message: String,
}
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    pub run_id: String,
    pub kind: String,
    pub phase: String,
    pub can_steer: bool,
}
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    #[serde(default)]
    pub allowed_actions: Vec<String>,
    pub item_id: String,
    pub item_version: u64,
    pub state: String,
    pub origin: String,
    #[serde(default)]
    pub input: serde_json::Value,
    #[serde(default)]
    pub error_code: String,
    #[serde(default)]
    pub previous_model: String,
}
impl Item {
    pub fn attachments(&self) -> usize {
        ["images", "files"]
            .iter()
            .map(|k| self.input[*k].as_array().map_or(0, Vec::len))
            .sum()
    }
}
impl Snapshot {
    pub fn can_steer(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.can_steer && a.kind != "manual_compaction" && a.phase != "stopping")
            && self.gate != "waiting_for_user"
            && self.question_id.is_none()
            && (self.allowed_actions.is_empty()
                || self.allowed_actions.iter().any(|a| a == "steer"))
    }

    pub fn queue_action(&self, action: &str) -> bool {
        if !self.allowed_actions.is_empty() {
            return self.allowed_actions.iter().any(|a| a == action);
        }
        match action {
            "pause" => {
                self.pause_reason.is_empty()
                    && !self.queue.is_empty()
                    && !matches!(self.gate.as_str(), "deleted" | "mutating")
            }
            "resume" => {
                !self.pause_reason.is_empty()
                    && self.gate == "ready"
                    && self.queue.first().is_some_and(|i| i.state == "queued")
            }
            _ => false,
        }
    }

    pub fn item_action(&self, index: usize, action: &str, enabled: bool, remote: bool) -> bool {
        let Some(item) = self.queue.get(index) else {
            return false;
        };
        if !enabled && !matches!(action, "remove" | "resolve_review") {
            return false;
        }
        if !item.allowed_actions.is_empty() {
            return item
                .allowed_actions
                .iter()
                .any(|a| a == action || action == "begin_edit" && a == "edit");
        }
        if matches!(self.gate.as_str(), "mutating" | "deleted") {
            return false;
        }
        let client = item.origin == "client" && !item.input.is_null();
        match (item.state.as_str(), action) {
            ("needs_review", "resolve_review") | ("queued" | "blocked", "remove") => true,
            ("queued" | "blocked", "begin_edit") => client,
            ("editing", "save_edit" | "abort_edit") => client && self.allowed_actions.is_empty(),
            ("queued", "send_now") => {
                self.gate == "ready"
                    && self.active.is_none()
                    && self.queue[..index].iter().all(|i| i.state == "queued")
            }
            ("queued", "convert_to_steer") => {
                client
                    && self.can_steer()
                    && item.input["mode"] != "plan"
                    && item.input["message"].as_str().is_some_and(|text| {
                        text.len() <= 65536
                            && !text.contains('\0')
                            && (!text.trim().is_empty() || item.attachments() > 0)
                            && !matches!(
                                text.split_whitespace().next(),
                                Some("/plan" | "/approve" | "/keep")
                            )
                    })
            }
            ("blocked", "take_over") => client && remote && item.error_code == "lease_expired",
            ("blocked", "retry_previous_model") => {
                client && item.error_code == "model_switch_context_exceeded"
            }
            ("blocked", "retry_blocked") => !matches!(
                item.error_code.as_str(),
                "lease_expired" | "model_switch_context_exceeded"
            ),
            _ => false,
        }
    }
}

#[derive(Default)]
pub struct Projections(pub HashMap<String, Snapshot>);
impl Projections {
    pub fn apply(&mut self, s: Snapshot, instance: &str, boot: &str) -> bool {
        if (!instance.is_empty() && s.instance_id != instance)
            || (!boot.is_empty() && s.boot_id != boot)
        {
            return false;
        }
        if let Some(old) = self.0.get(&s.session_id)
            && old.instance_id == s.instance_id
            && (old.history_epoch > s.history_epoch || old.revision > s.revision || old == &s)
        {
            return false;
        }
        self.0.insert(s.session_id.clone(), s);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn allowed_actions_override_legacy_rules_and_freeze_limits_cleanup() {
        let mut s: Snapshot = serde_json::from_value(serde_json::json!({
            "sessionId":"s","instanceId":"i","bootId":"b","historyEpoch":1,"revision":3,
            "gate":"ready","allowedActions":["pause"],"queue":[
                {"itemId":"one","itemVersion":1,"state":"queued","origin":"client","input":{"message":"a"},"allowedActions":["remove"]},
                {"itemId":"two","itemVersion":1,"state":"queued","origin":"client","input":{"message":"b"},"allowedActions":["edit","send_now"]}
            ]
        })).unwrap();
        assert!(s.parent_session_id.is_empty());
        assert!(s.queue_action("pause") && !s.queue_action("resume"));
        assert!(!s.item_action(0, "begin_edit", true, false));
        assert!(
            s.item_action(1, "begin_edit", true, false)
                && s.item_action(1, "send_now", true, false)
        );
        assert!(
            s.item_action(0, "remove", false, false) && !s.item_action(1, "send_now", false, false)
        );
        s.allowed_actions.clear();
        s.queue[1].allowed_actions.clear();
        s.pause_reason = "manual".into();
        assert!(s.queue_action("resume") && s.item_action(1, "send_now", true, false));
        s.queue[0].state = "blocked".into();
        assert!(!s.queue_action("resume") && !s.item_action(1, "send_now", true, false));
        s.queue[0].state = "queued".into();
        s.gate = "waiting_for_user".into();
        assert!(!s.queue_action("resume") && !s.item_action(1, "send_now", true, false));
        s.active = Some(Attempt {
            run_id: "r".into(),
            kind: "message".into(),
            phase: "running".into(),
            can_steer: true,
        });
        assert!(!s.item_action(1, "convert_to_steer", true, false));
        s.gate = "ready".into();
        assert!(s.item_action(1, "convert_to_steer", true, false));
        s.queue[1].input["images"] = serde_json::json!([{}]);
        assert!(s.item_action(1, "convert_to_steer", true, false));
        s.queue[1].input["message"] = serde_json::json!("");
        assert!(s.item_action(1, "convert_to_steer", true, false));
        s.queue[1].input["mode"] = serde_json::json!("plan");
        assert!(!s.item_action(1, "convert_to_steer", true, false));
        s.queue[1].origin = "feishu".into();
        assert!(!s.item_action(1, "begin_edit", true, false));
    }

    #[test]
    fn session_run_frame_contract() {
        let frames: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../../testdata/session-runs/v1/cases/events.json"
        ))
        .unwrap();
        let mut cursor = 0;
        let mut accepted = 0;
        for f in frames {
            if f["bootId"] == "boot" && f["runId"] == "run" && f["cursor"] == cursor {
                cursor = f["nextCursor"].as_u64().unwrap();
                accepted += 1;
            }
        }
        assert_eq!((cursor, accepted), (1, 1));
    }
    #[test]
    fn session_run_contract() {
        let snapshots: Vec<Snapshot> = serde_json::from_str(include_str!(
            "../../../testdata/session-runs/v1/cases/snapshots.json"
        ))
        .unwrap();
        let expected: Snapshot = serde_json::from_str(include_str!(
            "../../../testdata/session-runs/v1/expected/snapshot.json"
        ))
        .unwrap();
        assert_eq!(expected.parent_session_id, "main");
        assert!(
            expected.allowed_actions.is_empty() && expected.queue[0].allowed_actions.is_empty()
        );
        let mut p = Projections::default();
        for (idx, s) in snapshots.into_iter().enumerate() {
            assert_eq!(p.apply(s, "fixture", "boot"), idx < 2);
        }
        assert_eq!(p.0["side"], expected);
        let error = p.0["side"].last_run_error.as_ref().unwrap();
        assert_eq!(
            (error.run_id.as_str(), error.code.as_str()),
            ("run", "interrupted")
        );
        let mut recovered = expected.clone();
        recovered.revision += 1;
        recovered.last_run_error = None;
        assert!(p.apply(recovered, "fixture", "boot"));
        assert!(!p.apply(expected, "fixture", "boot"));
        assert!(p.0["side"].last_run_error.is_none());
    }
}
