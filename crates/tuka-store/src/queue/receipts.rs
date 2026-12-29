//! The client's operation ID is stable across reconnects and daemon
//! replacement. Hash the wire input before resolving defaults or media.
use super::*;

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Chat {
    id: String,
    thinking_level: String,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Image {
    name: String,
    mime_type: String,
    data: String,
    url: String,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct File {
    name: String,
    mime_type: String,
    url: String,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Input {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    async_tasks_v1: bool,
    session_id: String,
    project_id: String,
    message: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    mode: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    chat_model: Option<Chat>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    images: Vec<Image>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    files: Vec<File>,
}

// Declaration order and empty values are part of the stored digest format.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Operation<'a> {
    #[serde(skip_serializing_if = "str::is_empty")]
    edit_id: &'a str,
    operation_id: &'a str,
    issued_at: u64,
    history_epoch: u64,
    expected_revision: u64,
    action: &'a str,
    item_id: &'a str,
    item_version: u64,
    target_question_id: &'a str,
    target_run_id: &'a str,
    target_operation_id: &'a str,
    message: &'a str,
    #[serde(skip_serializing_if = "<[Value]>::is_empty")]
    images: &'a [Value],
    #[serde(skip_serializing_if = "<[Value]>::is_empty")]
    files: &'a [Value],
}

#[derive(Serialize)]
struct Submission<'a> {
    #[serde(flatten)]
    command: Operation<'a>,
    #[serde(rename = "Payload")]
    payload: Option<Input>,
    #[serde(rename = "Origin")]
    origin: &'a str,
    #[serde(rename = "New")]
    new: bool,
}

pub(super) fn digest(sid: &str, c: &Command, input: Option<&Value>) -> Result<String> {
    let payload = input
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .map_err(|_| Error::Input)?;
    let request = Operation {
        edit_id: &c.edit_id,
        operation_id: &c.operation_id,
        issued_at: c.issued_at,
        history_epoch: c.history_epoch,
        expected_revision: c.expected_revision,
        action: &c.action,
        item_id: &c.item_id,
        item_version: c.item_version,
        target_question_id: &c.target_question_id,
        target_run_id: &c.target_run_id,
        target_operation_id: &c.target_operation_id,
        message: if c.action == "rollback" {
            &c.target_event_id
        } else {
            &c.message
        },
        images: &c.images,
        files: &c.files,
    };
    let reserved = matches!(
        c.action.as_str(),
        "steer"
            | "convert_to_steer"
            | "cancel_question"
            | "manual_compaction"
            | "delete"
            | "rollback"
    );
    let raw = if reserved {
        serde_json::to_string(&request)
    } else {
        serde_json::to_string(&Submission {
            command: request,
            payload,
            origin: if input.is_some() { "client" } else { "" },
            new: input.is_some() && sid.is_empty(),
        })
    }
    .map_err(|_| Error::Input)?
    .replace('&', "\\u0026")
    .replace('<', "\\u003c")
    .replace('>', "\\u003e")
    .replace('\u{2028}', "\\u2028")
    .replace('\u{2029}', "\\u2029");
    let mut hash = Sha256::new();
    hash.update(sid.as_bytes());
    hash.update([0]);
    hash.update(raw);
    if reserved {
        Ok(format!("client:{}:{:x}", c.action, hash.finalize()))
    } else {
        Ok(format!("client:{:x}", hash.finalize()))
    }
}

impl Queue {
    pub(super) fn client_receipt(
        &self,
        conn: &Connection,
        op: &str,
    ) -> Result<Option<(String, Receipt)>> {
        conn.query_row("SELECT o.digest,o.sid,o.item,o.run,CASE
            WHEN o.result='accepted' AND i.state='error' AND i.error='interrupted' AND s.gate='needs_review' THEN 'needs_review'
            WHEN o.result='accepted' THEN coalesce(i.state,o.result) ELSE o.result END,coalesce(s.revision,0)
            FROM tuka_run_operations o LEFT JOIN tuka_run_items i ON i.app=o.app AND i.user=o.user AND i.sid=o.sid AND i.item=o.item
            LEFT JOIN tuka_run_sessions s ON s.app=o.app AND s.user=o.user AND s.sid=o.sid
            WHERE o.app=? AND o.user=? AND o.namespace='client' AND o.op=?",params![self.app,self.user,op],|r|{
                let digest:String=r.get(0)?;
                Ok((if digest=="cancelled"{digest}else{format!("client:{digest}")},Receipt{operation_id:op.into(),session_id:r.get(1)?,item_id:r.get(2)?,run_id:r.get(3)?,state:r.get(4)?,revision:r.get(5)?}))
            }).optional().map_err(database)
    }
    // On a miss, the submission transaction checks the same ID again.
    pub fn replay_submission(
        &self,
        sid: &str,
        c: &mut Command,
        input: &Value,
    ) -> Result<Option<Receipt>> {
        if self.store.files.is_none() {
            return Ok(None);
        }
        c.fingerprint(sid, Some(input))?;
        let original = digest(sid, c, Some(input))?;
        let db = self.store.reader()?;
        if let Some((stored, r)) = self.client_receipt(&db, &c.operation_id)? {
            return if stored == original || stored == "cancelled" {
                Ok(Some(r))
            } else {
                Err(Error::Conflict)
            };
        }
        c.submission_digest = Some(original);
        Ok(None)
    }
}

#[test]
fn desktop_steer_digest_binds_media_references() {
    let mut cmd = Command::fresh("steer");
    cmd.message = "review".into();
    let text = digest("sid", &cmd, None).unwrap();
    cmd.files.push(json!({"url":"first"}));
    let first = digest("sid", &cmd, None).unwrap();
    assert_ne!(text, first);
    cmd.files[0]["url"] = json!("second");
    assert_ne!(first, digest("sid", &cmd, None).unwrap());
}

#[test]
fn queued_desktop_submission_digest() {
    let sid = "ccc13bc0-9911-46e1-9410-8bd1d96002b8";
    let cmd = Command {
        operation_id: "c40c8cb70f606bf9fcf065610f720e49".into(),
        issued_at: 1798461339210,
        action: "submit".into(),
        ..Default::default()
    };
    let input = json!({"asyncTasksV1":true,"sessionId":sid,"projectId":"","message":"TEST-next queued during work","chatModel":{"id":"","thinkingLevel":""}});
    assert_eq!(
        digest(sid, &cmd, Some(&input)).unwrap(),
        "client:e9ae1ca8783a0b465bd3196ddd9d5fb0cba6724bd65312e6b93deb9b0e9fa165"
    );
}
