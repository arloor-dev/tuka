//! Durable task receipts shared by the product and compatibility adapters.
//! Read borrowed fields individually. Re-serializing a partial legacy row
//! would discard extensions and conflate missing, null and empty values.
use serde_json::{Value, json};
use std::borrow::Cow;
use tuka_runtime::ModelContext;

pub const DOCUMENT: &str = "coding-tasks.v1";
pub(crate) const ACK_SOURCE: &str = "tuka_async_ack";
pub const DELIVERY_SOURCE: &str = "tuka_async_delivery";
pub const CODING_AGENT: &str = "tuka_coding_subagent";
pub(crate) const CHILDREN: [(&str, &str); 3] = [
    ("coding_agent", CODING_AGENT),
    ("browser_agent", "tuka_browser_subagent"),
    ("computer_agent", "tuka_computer_subagent"),
];

pub fn child_name(tool: &str) -> Option<&'static str> {
    CHILDREN
        .iter()
        .find_map(|&(name, agent)| (name == tool).then_some(agent))
}

pub fn is_external(tool: &str) -> Option<bool> {
    if tool == "shell" {
        Some(true)
    } else {
        child_name(tool).map(|agent| agent != CODING_AGENT)
    }
}

pub struct DeliveryMetaV1<'a> {
    pub notices: &'a [&'a str],
    pub terminal: &'a [&'a str],
    pub tasks: &'a [&'a str],
    pub checkpoint: &'a str,
    pub reminded_input: &'a str,
    pub reminded_tasks: &'a [&'a str],
}
impl DeliveryMetaV1<'_> {
    pub fn encode(&self) -> Value {
        json!({
            (DELIVERY_SOURCE): self.notices,
            "terminal": self.terminal,
            "tasks": self.tasks,
            "checkpoint": self.checkpoint,
            "reminded_input": self.reminded_input,
            "reminded_tasks": self.reminded_tasks,
        })
    }
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}
#[derive(Clone, Copy)]
pub struct DeliveryRef<'a>(&'a Value);
impl<'a> DeliveryRef<'a> {
    pub fn read(note: &'a ModelContext) -> Option<Self> {
        (note.source == DELIVERY_SOURCE).then_some(Self(&note.metadata))
    }
    pub fn tasks(self) -> impl Iterator<Item = &'a str> {
        array(&self.0["tasks"]).iter().filter_map(Value::as_str)
    }
    pub fn terminal(self) -> impl Iterator<Item = &'a str> {
        array(&self.0["terminal"]).iter().filter_map(Value::as_str)
    }
    pub fn reminded(self) -> impl Iterator<Item = &'a str> {
        array(&self.0["reminded_tasks"])
            .iter()
            .filter_map(Value::as_str)
    }
    pub fn checkpoint(self) -> &'a str {
        self.0["checkpoint"].as_str().unwrap_or_default()
    }
    pub fn reminded_input(self) -> &'a str {
        self.reminder_value().as_str().unwrap_or_default()
    }

    pub(crate) fn reminder_value(self) -> &'a Value {
        &self.0["reminded_input"]
    }
    pub(crate) fn notices(self) -> &'a [Value] {
        array(&self.0[DELIVERY_SOURCE])
    }
    pub(crate) fn public_metadata(self) -> Value {
        let mut meta = self.0.clone();
        if let Some(fields) = meta.as_object_mut() {
            fields.remove("owner");
            fields.remove("terminal");
        }
        meta
    }
}

#[derive(serde::Deserialize)]
pub struct TaskStartReceipt<'a> {
    #[serde(borrow)]
    pub task_id: Cow<'a, str>,
    background: bool,
}
impl<'a> TaskStartReceipt<'a> {
    pub fn read(value: &'a Value) -> Option<Self> {
        if !value.is_object() {
            return None;
        }
        <Self as serde::Deserialize>::deserialize(value)
            .ok()
            .filter(|r| r.background)
    }
    /// Avoid materializing command logs or whole child reports while
    /// scanning. Keep Value's last-key-wins behavior on older duplicates.
    pub fn decode(body: &'a str) -> Result<Option<Self>, serde_json::Error> {
        if body.trim_start().starts_with('{')
            && let Ok(start) = serde_json::from_str::<Self>(body)
        {
            return Ok(start.background.then_some(start));
        }
        let value: Value = serde_json::from_str(body)?;
        Ok(TaskStartReceipt::read(&value).map(|r| Self {
            task_id: Cow::Owned(r.task_id.into_owned()),
            background: true,
        }))
    }
}

pub struct AwaitReceipt<'a>(&'a Value);
impl<'a> AwaitReceipt<'a> {
    pub fn read(value: &'a Value) -> Self {
        Self(value)
    }
    pub fn notice_ids(&self) -> &'a [Value] {
        array(&self.0["notice_ids"])
    }
    pub fn results(&self) -> impl Iterator<Item = &'a str> {
        array(&self.0["tasks"]).iter().filter_map(|row| {
            row.get("result")?;
            row["task_id"].as_str()
        })
    }
    pub fn encode(rows: Vec<Value>, notices: Vec<String>, expired: bool) -> Value {
        json!({"tasks":rows,"notice_ids":notices,"timed_out":expired})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuka_runtime::user_message;
    #[test]
    fn delivery_wire_keys_and_unrecognized_extensions_round_trip() {
        let metadata = DeliveryMetaV1 {
            notices: &["notice"],
            terminal: &["task"],
            tasks: &["task"],
            checkpoint: "",
            reminded_input: "input",
            reminded_tasks: &[],
        }
        .encode();
        assert_eq!(
            metadata.to_string(),
            r#"{"checkpoint":"","reminded_input":"input","reminded_tasks":[],"tasks":["task"],"terminal":["task"],"tuka_async_delivery":["notice"]}"#
        );
        let mut note = ModelContext {
            source: "other".into(),
            message: user_message("data"),
            metadata,
        };
        assert!(DeliveryRef::read(&note).is_none());
        note.source = DELIVERY_SOURCE.into();
        note.metadata["owner"] = json!("private");
        note.metadata["extension"] = json!({"v":1});
        let m = DeliveryRef::read(&note).unwrap();
        assert!(m.terminal().eq(["task"]));
        let public = m.public_metadata();
        assert!(public.get("owner").is_none() && public.get("terminal").is_none());
        assert_eq!(public["extension"], note.metadata["extension"]);
        assert_eq!(note.metadata["owner"], "private");
    }
    #[test]
    fn selective_receipt_decode_matches_the_public_record() {
        for body in [
            r#"{"background":true,"task_id":"a","future":{"n":2}}"#,
            r#"{"task_id":"a\\b","background":true}"#,
            r#"{"task_id":"old","task_id":"new","background":true}"#,
            r#"{"background":true,"background":false,"task_id":"x"}"#,
            r#"["a",true]"#,
            r#"{"background":"true","task_id":"x"}"#,
            r#"{"background":false,"task_id":"x"}"#,
            "null",
        ] {
            let value: Value = serde_json::from_str(body).unwrap();
            let expected = (value["background"] == true)
                .then(|| value["task_id"].as_str())
                .flatten();
            let start = TaskStartReceipt::decode(body).unwrap();
            assert_eq!(start.as_ref().map(|v| v.task_id.as_ref()), expected);
            assert_eq!(
                TaskStartReceipt::read(&value)
                    .as_ref()
                    .map(|v| v.task_id.as_ref()),
                expected
            );
        }
        assert!(TaskStartReceipt::decode("{").is_err());
    }

    #[test]
    fn receipts_do_not_infer_missing_fields() {
        for row in [
            json!(null),
            json!({"task_id":"t"}),
            json!({"task_id":"t","background":"true"}),
            json!({"background":true,"task_id":7}),
        ] {
            assert!(TaskStartReceipt::read(&row).is_none());
        }
        let v = json!({"tasks":[{"task_id":"t","already_delivered":true},{"task_id":"u","result":null},{"task_id":3,"result":true}],"notice_ids":"oops"});
        let receipt = AwaitReceipt::read(&v);
        assert!(receipt.results().eq(["u"]));
        assert!(receipt.notice_ids().is_empty());
    }
}
