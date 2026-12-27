use serde::Deserialize;
use std::collections::HashMap;
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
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
    pub queue: Vec<Item>,
}
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RunError {
    pub run_id: String,
    pub code: String,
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
