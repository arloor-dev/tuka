use super::NAME;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use tuka_harness::Error as KernelError;
use tuka_runtime::{
    Change, Error, Report, Session, Stop, Usage,
    message::{Call, Content},
};

#[derive(Debug, Serialize, Deserialize)]
pub struct Verification {
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reconciled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Step {
    pub step: usize,
    pub action: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct CodingReport {
    pub summary: String,
    pub model: String,
    pub changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_checks: Vec<tuka_tools::FileCheck>,
    pub verification: Vec<Verification>,
    pub blockers: Vec<String>,
    pub steps: usize,
    pub step_records: Vec<Step>,
    pub partial: bool,
    pub stop_reason: String,
    pub run_id: String,
    pub subagent_app_name: String,
    pub subagent_session_id: String,
    pub usage: Value,
    pub compaction: Option<Value>,
}

impl Step {
    pub(crate) fn from_call(step: usize, call: &Call, args: &Value) -> Self {
        let raw = if call.name == "shell" {
            format!("shell: {}", args["command"].as_str().unwrap_or(""))
        } else {
            format!("{} {}", call.name, args["path"].as_str().unwrap_or(""))
        };
        let action = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut short: String = action.chars().take(200).collect();
        if short.len() < action.len() {
            short.push('…');
        }
        Self {
            step,
            action: short,
        }
    }
}

pub(crate) fn usage(usage: Usage) -> Value {
    let mut details = json!({});
    for (name, value) in [
        ("inputTokens", usage.input),
        ("outputTokens", usage.output),
        ("totalTokens", usage.total),
        ("thinkingTokens", usage.reasoning),
        ("cachedTokens", usage.cache_read),
        ("cacheHitInputTokens", usage.input),
        ("cacheHitCachedTokens", usage.cache_read),
    ] {
        if let Some(n) = value {
            details[name] = json!(n);
        }
    }
    details
}

impl CodingReport {
    pub(crate) async fn from_turn(
        session: &Session,
        start: usize,
        model: &str,
        required: &[String],
        report: Report,
        verifier: &tuka_tools::FileVerifier,
    ) -> Self {
        let records = &session.entries()[start..];
        let mut steps = vec![];
        let mut pending = HashMap::new();
        let mut verification: Vec<Verification> = vec![];
        let mut expected = BTreeMap::new();
        let mut stale_until = 0;
        let mut compactions = 0;
        let mut compaction = None;
        let mut files = vec![];
        let mut blockers = vec![];
        let mut add = |path: &Value| {
            if let Some(p) = path.as_str().filter(|s| !s.is_empty())
                && !files.iter().any(|f| f == p)
            {
                files.push(p.to_owned());
            }
        };
        for entry in records {
            match &entry.change {
                Change::Model { message, .. } => {
                    for b in &message.blocks {
                        if let Content::Call(call) = &b.content {
                            let args: Value =
                                serde_json::from_str(&call.arguments).unwrap_or_default();
                            steps.push(Step::from_call(steps.len() + 1, call, &args));
                            pending.insert(call.id.clone(), args);
                        }
                    }
                }
                Change::Summary { event_count, .. } => {
                    compactions += 1;
                    compaction = Some(
                        json!({"count":compactions,"status":"completed","eventCount":event_count}),
                    );
                }
                Change::Results { message, .. } | Change::Resolved { message, .. } => {
                    let mut edits = if let Change::Results { edits, .. } = &entry.change {
                        edits.iter().peekable()
                    } else {
                        [].iter().peekable()
                    };
                    for b in &message.blocks {
                        let Content::Result(output) = &b.content else {
                            continue;
                        };
                        if edits.peek().is_some_and(|e| e.call_id == output.id) {
                            for file in &edits.next().unwrap().files {
                                expected.insert(file.path.clone(), file.after);
                            }
                            stale_until = verification.len();
                        }
                        if output.aborted {
                            continue;
                        }
                        let result: Value = serde_json::from_str(&output.body).unwrap_or_default();
                        let args = pending.remove(&output.id).unwrap_or_default();
                        match output.name.as_str() {
                            "Write" | "Edit" if result["error"].is_null() => {
                                stale_until = verification.len();
                                add(&result["path"]);
                            }
                            "apply_patch" => {
                                if let Some(changes) = result["changes"].as_array() {
                                    for c in changes {
                                        stale_until = verification.len();
                                        add(&c["path"]);
                                        add(&c["move_to"]);
                                    }
                                }
                            }
                            "shell" => verification.push(Verification {
                                command: args["command"].as_str().unwrap_or("").into(),
                                exit_code: result["exit_code"].as_i64(),
                                timed_out: result["timed_out"] == true,
                                stale: false,
                                reconciled: matches!(entry.change, Change::Resolved { .. }),
                                error: result["error"].as_str().map(str::to_owned),
                            }),
                            _ => (),
                        }
                    }
                }
                _ => (),
            }
        }
        let file_checks = match verifier.check(expected).await {
            Ok(checks) => checks,
            Err(_) => {
                blockers.push("file verification unavailable".into());
                vec![]
            }
        };
        if file_checks.iter().any(|check| check.matches != Some(true)) {
            blockers.push("files no longer match recorded edits".into());
        }
        if !blockers.is_empty() {
            stale_until = verification.len();
        }
        for check in &mut verification[..stale_until] {
            check.stale = true;
        }
        for cmd in required {
            let last = verification.iter().rev().find(|v| &v.command == cmd);
            if !last.is_some_and(|v| {
                v.exit_code == Some(0)
                    && v.error.is_none()
                    && !v.timed_out
                    && !v.stale
                    && !v.reconciled
            }) {
                blockers.push(format!("verification incomplete: {cmd}"));
            }
        }
        let reason = match report.stop {
            Stop::Complete if report.answer.trim().is_empty() => "missing_report",
            Stop::Complete if !blockers.is_empty() => "verification_incomplete",
            Stop::Complete => "completed",
            Stop::Waiting => "waiting",
            Stop::Failed(Error::Engine(KernelError::Budget)) => "max_llm_calls",
            Stop::Failed(Error::Cancelled | Error::Engine(KernelError::Cancelled)) => "cancelled",
            Stop::Failed(Error::Timeout) => "timeout",
            Stop::Failed(Error::Unresolved | Error::Engine(KernelError::NeedReview)) => {
                "interrupted"
            }
            Stop::Failed(_) => "error",
        };
        if let Stop::Failed(error) = report.stop {
            blockers.push(error.to_string());
        }
        if !pending.is_empty() {
            blockers.push("unresolved tool receipts".to_owned());
        }
        let details = usage(report.usage);
        let id = session.scope().session.clone();
        Self {
            summary: report.answer,
            model: model.into(),
            steps: steps.len(),
            step_records: steps,
            changed_files: files,
            file_checks,
            verification,
            blockers,
            partial: reason != "completed",
            stop_reason: reason.into(),
            run_id: id.clone(),
            subagent_app_name: NAME.into(),
            subagent_session_id: id,
            usage: details,
            compaction,
        }
    }

    /// Main-model projection excludes commands, private traces and usage.
    pub fn for_parent(&self) -> Value {
        let mut value = json!({"summary":self.summary});
        if !self.changed_files.is_empty() {
            value["changed_files"] = json!(self.changed_files);
        }
        if !self.blockers.is_empty() {
            value["blockers"] = json!(
                self.blockers
                    .iter()
                    .map(|b| if b.starts_with("verification incomplete: ") {
                        "verification incomplete"
                    } else {
                        b.as_str()
                    })
                    .collect::<Vec<_>>()
            );
        }
        if self.partial {
            value["partial"] = json!(true);
            value["stop_reason"] = json!(self.stop_reason);
        }
        value
    }
}
