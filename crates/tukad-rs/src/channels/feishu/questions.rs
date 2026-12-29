//! Question controls live on the last CardKit stream of the original turn.
//! Only the durable pending call owns the question IDs and choice labels.
use super::menus::{button, buttons, escape, md, plain};
use super::*;
use std::fmt::Write;
use tuka_channels::feishu::{Card, CardReceipt};
use tuka_runtime::Recovery;
use tuka_tools::questions::{Answer, Question, Resolution, questions};

const ELEMENT: &str = "ask_user";
const STALE: &str = "这张卡片已处理或失效，请查看最新消息。";

pub(super) struct Prompt {
    pub(super) request: String,
    items: Vec<Question>,
}

impl Prompt {
    pub(super) fn from_session(session: &Session) -> Result<Self> {
        let Recovery::Waiting(p) = session.recovery()? else {
            return Err(Error::Conflict);
        };
        Ok(Self {
            request: p.cursor.target.0.clone(),
            items: questions(p.calls.first().ok_or(Error::Conflict)?)?,
        })
    }

    // Keep the original questions legible in chat history. Do not echo user
    // input, which may have been supplied privately from another client.
    pub(super) fn summary(&self, status: &str) -> String {
        let mut text = format!("**{status}**");
        for q in &self.items {
            let _ = write!(text, "\n{}", escape(&q.question));
        }
        text
    }

    fn hint(&self) -> &'static str {
        if self.items.len() > 1 {
            "也可在聊天中逐行回复「题号: 答案」，如 1: 2、2: 自定义内容。回复「跳过」由助手决定，/stop 中止。"
        } else if self.items[0].options.is_empty() {
            "也可直接在聊天中回复。回复「跳过」由助手决定，/stop 中止。"
        } else if self.items[0].multi_select {
            "也可回复多个编号（如 1,2）或自定义内容。回复「跳过」由助手决定，/stop 中止。"
        } else {
            "也可回复选项编号或自定义内容。回复「跳过」由助手决定，/stop 中止。"
        }
    }

    fn description(&self, i: usize, q: &Question) -> String {
        let mut text = String::new();
        if self.items.len() > 1 {
            let _ = write!(text, "第 {} 题 · ", i + 1);
        }
        if !q.header.is_empty() {
            let _ = write!(text, "{} · ", escape(&q.header));
        }
        let _ = write!(text, "**{}**", escape(&q.question));
        if q.multi_select {
            text += "（多选）";
        }
        for (j, opt) in q.options.iter().enumerate() {
            let _ = write!(text, "\n{}) {}", j + 1, escape(&opt.label));
            if !opt.description.is_empty() {
                let _ = write!(text, " — {}", escape(&opt.description));
            }
        }
        text
    }

    // Install readable text before upgrading the card. A rejected or timed-out
    // form update must never strand the user with only “思考中”.
    pub(super) fn fallback(&self, body: &str) -> String {
        let mut text = String::from(body);
        if !text.is_empty() {
            text += "\n\n";
        }
        text += "**需要你的回复**";
        for (i, q) in self.items.iter().enumerate() {
            let _ = write!(text, "\n\n{}", self.description(i, q));
        }
        let _ = write!(text, "\n\n{}", self.hint());
        text
    }

    fn card(&self, route: &Route, sid: &str, body: &str) -> Value {
        let mut elements = vec![];
        if !body.trim().is_empty() {
            elements.push(md(body));
            elements.push(json!({"tag":"hr"}));
        }
        let mut fields = vec![md("**需要你的回复**")];
        for (i, q) in self.items.iter().enumerate() {
            if i > 0 {
                fields.push(json!({"tag":"hr"}));
            }
            fields.push(md(&self.description(i, q)));
            if !q.options.is_empty() {
                let options = q.options.iter().enumerate().map(|(j, opt)| {
                    json!({"text":plain(&format!("{}. {}",j+1,opt.label)),"value":(j+1).to_string()})
                }).collect::<Vec<_>>();
                let (tag, hint) = if q.multi_select {
                    ("multi_select_static", "请选择（可多选）")
                } else {
                    ("select_static", "请选择一项")
                };
                fields.push(
                    json!({"tag":tag,"name":format!("choice_{i}"),"width":"fill",
                    "placeholder":plain(hint),"required":false,"options":options}),
                );
            }
            let hint = if !q.placeholder.is_empty() {
                &q.placeholder
            } else if q.options.is_empty() {
                "请输入回答"
            } else {
                "其他回答或补充说明（选填）"
            };
            let mut input = json!({"tag":"input","name":format!("text_{i}"),"width":"fill",
                "placeholder":plain(hint),"required":false});
            if q.options.is_empty() {
                input["input_type"] = json!("multiline_text");
                input["rows"] = json!(2);
            }
            fields.push(input);
        }
        let submit = |name: &str, title: &str, style: &str| {
            let value = json!({"action":"ask_user","session_id":sid,"request_id":self.request,"intent":name});
            let mut b = button(route, title, style, value);
            b["name"] = json!(name);
            b["form_action_type"] = json!("submit");
            b["width"] = json!("fill");
            b
        };
        fields.push(buttons(
            submit("skip", "跳过", "default"),
            submit("answer", "提交回答", "primary_filled"),
        ));
        fields.push(json!({"tag":"markdown","text_size":"notation","content":self.hint()}));
        elements
            .push(json!({"tag":"form","element_id":ELEMENT,"name":"questions","elements":fields}));
        json!({"schema":"2.0","config":{"update_multi":true,"enable_forward":false,
            "summary":{"content":"Tuka · 提问"}},"body":{"elements":elements}})
    }

    pub(super) async fn install(
        &self,
        host: &Host,
        run: &RunId,
        route: &Route,
        sid: &str,
        card: Card,
        body: &str,
    ) -> Result<()> {
        let dest = destination(&self.request);
        host.runs.queue.delivery(run, &dest, 0, None)?;
        let receipt = match card.replace(self.card(route, sid, body)).await {
            Ok(receipt) => serde_json::to_string(&receipt).map_err(|_| Error::Storage)?,
            Err(e) => {
                log::warn!("feishu: question form unavailable, keeping text: {e}");
                "null".into()
            }
        };
        host.runs.queue.delivery(run, &dest, 0, Some(&receipt))
    }
}

fn destination(request: &str) -> String {
    format!("feishu:question:{request}")
}
fn receipt(queue: &Queue, run: &RunId, request: &str) -> Result<Option<CardReceipt>> {
    match queue.delivery_receipt(run, &destination(request), 0)? {
        None => Ok(None),
        Some(raw) => serde_json::from_str(&raw).map_err(|_| Error::Storage),
    }
}

fn resolution(items: &[Question], action: &Value) -> Result<Resolution> {
    let intent = field(&action["value"], "intent");
    if action["tag"] != "button" || field(action, "name") != intent {
        return Err(Error::Input);
    }
    if intent == "skip" {
        return Ok(Resolution {
            status: "dismissed".into(),
            ..Default::default()
        });
    }
    let form = &action["form_value"];
    if intent != "answer" || !form.is_object() {
        return Err(Error::Input);
    }
    let mut answers = vec![];
    for (i, q) in items.iter().enumerate() {
        let mut answer = Answer {
            question_id: q.id.clone(),
            ..Default::default()
        };
        let text = &form[format!("text_{i}")];
        if !text.is_null() {
            answer.custom_text = text.as_str().ok_or(Error::Input)?.trim().to_owned();
        }
        let mut select = |v: &Value| -> Result<()> {
            let n = v.as_str().ok_or(Error::Input)?;
            let opt = n
                .parse::<usize>()
                .ok()
                .and_then(|index| index.checked_sub(1))
                .and_then(|index| q.options.get(index))
                .ok_or(Error::Input)?;
            if !answer.selected.contains(&opt.label) {
                answer.selected.push(opt.label.clone());
            }
            Ok(())
        };
        match &form[format!("choice_{i}")] {
            Value::Null => (),
            Value::String(s) if s.is_empty() => (),
            Value::Array(values) if q.multi_select => {
                for v in values {
                    select(v)?;
                }
            }
            v if !q.multi_select => select(v)?,
            _ => return Err(Error::Input),
        }
        if !answer.selected.is_empty() || !answer.custom_text.is_empty() {
            answers.push(answer);
        }
    }
    if answers.is_empty() {
        return Err(Error::Input);
    }
    Ok(Resolution {
        status: "answered".into(),
        answers,
        ..Default::default()
    })
}

fn toast(kind: &str, content: &str) -> Value {
    json!({"toast":{"type":kind,"content":content}})
}

impl Host {
    pub(super) async fn question_action(
        self: &Arc<Self>,
        route: &Route,
        message: &str,
        action: &Value,
    ) -> Result<Value> {
        let sid = field(&action["value"], "session_id");
        let request = field(&action["value"], "request_id");
        let stale = || toast("warning", STALE);
        if sid.is_empty() || request.is_empty() || self.runs.queue.channel_seen(route)? {
            return Ok(stale());
        }
        let lane = match self.runs.queue.lane(sid) {
            Ok(lane)
                if lane.question() == Some(request) && lane.pending_question() == Some(request) =>
            {
                lane
            }
            Ok(_) | Err(Error::Input) => return Ok(stale()),
            Err(e) => return Err(e),
        };
        if !lane.waiting_channel().is_some_and(|r| r.matches(route)) {
            return Ok(toast("warning", "仅发起本次提问的用户可以回答。"));
        }
        let slot = self.runs.slot(sid)?;
        let Ok(guard) = slot.control_gate().await else {
            return Ok(toast("warning", "会话正在处理，请稍后重试。"));
        };
        let session = self.session(sid)?;
        let Recovery::Waiting(p) = session.recovery()? else {
            return Ok(stale());
        };
        if p.cursor.target.0 != request
            || !receipt(&self.runs.queue, &p.cursor.run, request)?
                .is_some_and(|r| r.message == message)
        {
            return Ok(stale());
        }
        let items = questions(p.calls.first().ok_or(Error::Conflict)?)?;
        let Ok(reply) = resolution(&items, action) else {
            return Ok(toast("warning", "请先选择选项或填写回答，再提交。"));
        };
        let skipped = reply.status == "dismissed";
        self.feishu_client(route)?;
        let (flight, output) =
            match self
                .runs
                .claim_parked_answer(&session, request, reply, Some(route))
            {
                Ok(v) => v,
                Err(Error::Conflict | Error::Denied) => return Ok(stale()),
                Err(e) => return Err(e),
            };
        self.resume_answer(sid, slot, guard, flight, output);
        Ok(toast(
            "success",
            if skipped {
                "已提交跳过请求"
            } else {
                "回答已提交"
            },
        ))
    }

    // Replace controls only after the actual answer/cancellation is committed,
    // including text replies and answers originating in a native client.
    pub(crate) fn finish_feishu_question(
        &self,
        route: &Route,
        run: &RunId,
        request: &str,
        status: &str,
    ) {
        if route.platform != Platform::Feishu {
            return;
        }
        let Ok(Some(card)) = receipt(&self.runs.queue, run, request) else {
            return;
        };
        let Ok(client) = self.feishu_client(route) else {
            return;
        };
        let element = md(status);
        self.runs.shared.workers.spawn(async move {
            if let Err(e) = client.replace_element(&card, ELEMENT, element).await {
                log::warn!("feishu: could not close question form: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuka_runtime::{
        Change, Entry, Finish, Journal, Outcome, Stop,
        message::{Call, Content, Message, Output, Role},
        user_message,
    };

    fn route() -> Route {
        Route {
            platform: Platform::Feishu,
            account: "app".into(),
            peer: "owner".into(),
            chat: "chat".into(),
            chat_type: "group".into(),
            thread: "topic".into(),
            source_id: "source".into(),
            workspace_file: String::new(),
            file_digest: String::new(),
        }
    }
    fn call() -> Call {
        Call { id:"call".into(), name:"ask_user".into(), arguments:json!({"questions":[
            {"id":"language","header":"语言","question":"用什么？","options":[{"label":"Rust","description":"推荐"},{"label":"Go"}]},
            {"id":"platform","question":"目标平台？","multi_select":true,"options":[{"label":"Mac"},{"label":"Windows"}]},
            {"question":"补充要求？","placeholder":"请输入备注"}
        ]}).to_string() }
    }
    fn submit(form: Value) -> Value {
        json!({"tag":"button","name":"answer","value":{"intent":"answer"},"form_value":form})
    }

    #[test]
    fn form_preserves_stream_and_round_trips_normalized_answers() {
        let prompt = Prompt {
            request: "request".into(),
            items: questions(&call()).unwrap(),
        };
        let body = "已分析\n![截图](img_key)";
        let card = prompt.card(&route(), "sid", body);
        assert_eq!(card["config"]["enable_forward"], false);
        assert_eq!(card["body"]["elements"][0]["content"], body);
        let form = &card["body"]["elements"][2];
        assert_eq!(form["tag"], "form");
        assert_eq!(form["element_id"], ELEMENT);
        let fields = form["elements"].as_array().unwrap();
        let named = |name: &str| fields.iter().find(|v| v["name"] == name).unwrap();
        assert_eq!(named("choice_0")["tag"], "select_static");
        assert_eq!(named("choice_1")["tag"], "multi_select_static");
        assert_eq!(named("choice_1")["required"], false);
        assert_eq!(named("text_2")["placeholder"]["content"], "请输入备注");
        let row = fields.iter().find(|v| v["tag"] == "column_set").unwrap();
        for (i, name) in ["skip", "answer"].iter().enumerate() {
            let b = &row["columns"][i]["elements"][0];
            assert_eq!(b["form_action_type"], "submit");
            let action = &b["behaviors"][0]["value"];
            assert_eq!(action["intent"], *name);
            assert_eq!(action["scope_kind"], "topic");
            assert_eq!(action["thread_id"], "topic");
            assert_eq!(action["session_id"], "sid");
            assert_eq!(action["request_id"], "request");
            let mut event = submit(
                json!({"choice_0":"2","text_0":" 补充 ","choice_1":["1","2","1"],"text_2":"一\n二"}),
            );
            event["value"] = action.clone();
            event["name"] = b["name"].clone();
            let reply = resolution(&prompt.items, &event).unwrap();
            let out = tuka_tools::questions::resolve(&call(), reply).unwrap();
            let result: Value = serde_json::from_str(&out.body).unwrap();
            if i == 0 {
                assert_eq!(result["status"], "dismissed");
                assert!(result["answers"].is_null());
            } else {
                assert_eq!(result["answers"][0]["question_id"], "language");
                assert_eq!(result["answers"][0]["selected"], json!(["Go"]));
                assert_eq!(result["answers"][0]["custom_text"], "补充");
                assert_eq!(result["answers"][1]["selected"], json!(["Mac", "Windows"]));
                assert_eq!(result["answers"][2]["question_id"], "q3");
                assert_eq!(result["answers"][2]["custom_text"], "一\n二");
            }
        }
        let text = prompt.fallback(body);
        for part in [body, "推荐", "Windows", "逐行", "跳过", "/stop"] {
            assert!(text.contains(part));
        }
    }

    #[test]
    fn private_free_text_has_no_selector_and_keeps_answer_private() {
        let mut r = route();
        r.chat_type = "p2p".into();
        r.thread.clear();
        let prompt = Prompt {
            request: "request".into(),
            items: vec![questions(&call()).unwrap().pop().unwrap()],
        };
        let card = prompt.card(&r, "sid", "");
        let fields = card["body"]["elements"][0]["elements"].as_array().unwrap();
        assert!(!fields.iter().any(|v| v["options"].is_array()));
        let input = fields.iter().find(|v| v["name"] == "text_0").unwrap();
        assert_eq!(input["input_type"], "multiline_text");
        let row = fields.iter().find(|v| v["tag"] == "column_set").unwrap();
        let value = &row["columns"][1]["elements"][0]["behaviors"][0]["value"];
        assert_eq!(value["scope_kind"], "private");
        assert!(value.get("thread_id").is_none());
        assert!(prompt.fallback("").contains("直接在聊天中回复"));
        assert_eq!(prompt.summary("已回答"), "**已回答**\n补充要求？");
    }

    #[test]
    fn rejects_invalid_choices_but_allows_custom_or_partial_answers() {
        let qs = questions(&call()).unwrap();
        for invalid in [
            json!({}),
            json!({"text_0":"  "}),
            json!({"choice_0":["1","2"]}),
            json!({"choice_1":["1","3"]}),
            json!({"choice_0":"Go"}),
            json!({"choice_2":"1"}),
            json!({"text_0":true}),
        ] {
            assert!(resolution(&qs, &submit(invalid)).is_err());
        }
        let r = resolution(
            &qs,
            &submit(json!({"choice_0":"","choice_1":[],"text_1":"Linux"})),
        )
        .unwrap();
        assert_eq!(r.answers.len(), 1);
        assert_eq!(r.answers[0].question_id, "platform");
        assert_eq!(r.answers[0].custom_text, "Linux");
    }

    #[tokio::test]
    async fn original_card_only_claims_its_own_question_once_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            json!({"feishu":{"appId":"app","appSecret":"fixture","allowedGroupChatIds":["chat"]}})
                .to_string(),
        )
        .unwrap();
        let open = || {
            let store = Store::desktop(
                &dir.path().canonicalize().unwrap(),
                &tuka_store::desktop::Credentials::new(None, "", "").unwrap(),
            )
            .unwrap();
            let cfg = settings::Settings::load(dir.path(), Some(work.path().into()), None).unwrap();
            let host = Host::desktop(Arc::new(store), cfg, &"x".repeat(40)).unwrap();
            let client = Client::new(host.feishu_config()).unwrap();
            host.channels.fs.lock().unwrap().current = Some(client.clone());
            let (user, key) = host.feishu_scope(&route()).unwrap();
            (host.owner_host(&user).unwrap(), client, key)
        };
        let sid = {
            let (host, _, key) = open();
            let queue = &host.runs.queue;
            let sid = queue
                .submit_channel(&key, "", &route(), json!({"message":"test"}))
                .unwrap()
                .unwrap()
                .session_id;
            let scope = queue.scope(&sid);
            let run = queue.claim(&sid).unwrap().unwrap().run;
            let append = |revision, id: &str, change| {
                host.store
                    .append(
                        &scope,
                        &Entry {
                            scope: scope.clone(),
                            run: run.clone(),
                            id: id.into(),
                            revision,
                            time_ms: 42,
                            inherited_from: None,
                            change,
                        },
                    )
                    .unwrap()
            };
            append(
                1,
                "input",
                Change::User {
                    model: "mock".into(),
                    message: user_message("test"),
                    prefix: "p".into(),
                    declarations: "d".into(),
                    origin: Default::default(),
                    frozen: None,
                    snapshots: vec![],
                },
            );
            append(
                2,
                "model",
                Change::Model {
                    message: Message {
                        role: Role::Assistant,
                        blocks: vec![Content::Call(call()).into()],
                    },
                    context: vec![],
                    usage: Default::default(),
                    finish: Finish::Answer,
                },
            );
            append(
                3,
                "request",
                Change::Results {
                    edits: vec![],
                    outcomes: vec![Outcome::Question],
                    message: Message {
                        role: Role::Tool,
                        blocks: vec![
                            Content::Result(Output {
                                id: call().id,
                                name: "ask_user".into(),
                                body: json!({"status":"waiting_for_user"}).to_string(),
                                media: vec![],
                                aborted: false,
                            })
                            .into(),
                        ],
                    },
                },
            );
            let dest = destination("request");
            queue.delivery(&run, &dest, 0, None).unwrap();
            assert!(receipt(queue, &run, "request").unwrap().is_none());
            queue
                .delivery(
                    &run,
                    &dest,
                    0,
                    Some(&json!({"message":"card_message","id":"1234","sequence":4}).to_string()),
                )
                .unwrap();
            queue
                .finish(&host.session(&sid).unwrap(), &run, &Stop::Waiting)
                .unwrap();
            queue.select_channel(Platform::Feishu, &key, "").unwrap();
            sid
        };
        let (host, client, key) = open();
        // Keep the resumed worker offline; this test stops at the durable claim.
        host.runs.shared.capacity.close();
        let mut event = json!({"operator":{"open_id":"owner"},"context":{"open_chat_id":"chat","open_message_id":"card_message"},
            "action":{"tag":"button","name":"answer","form_value":{"choice_0":"1"},"value":{
                "action":"ask_user","intent":"answer","scope_kind":"topic","thread_id":"topic","session_id":sid,"request_id":"request"}}});
        let head = json!({"event_id":"one"});
        for (pointer, bad) in [
            ("/operator/open_id", "other"),
            ("/context/open_message_id", "other"),
            ("/action/value/request_id", "old"),
            ("/action/form_value/choice_0", "9"),
        ] {
            let mut wrong = event.clone();
            *wrong.pointer_mut(pointer).unwrap() = json!(bad);
            assert_eq!(
                host.card_action(&client, &head, &wrong)
                    .await
                    .unwrap()
                    .unwrap()["toast"]["type"],
                "warning"
            );
            assert_eq!(
                host.runs.queue.lane(&sid).unwrap().question(),
                Some("request")
            );
        }
        assert_eq!(
            host.card_action(&client, &head, &event)
                .await
                .unwrap()
                .unwrap()["toast"]["type"],
            "success"
        );
        assert!(host.runs.queue.lane(&sid).unwrap().running());
        assert!(
            host.runs
                .queue
                .selected_channel(Platform::Feishu, &key)
                .unwrap()
                .is_none()
        );
        event["action"]["form_value"]["choice_0"] = json!("2");
        for id in ["one", "two"] {
            assert_eq!(
                host.card_action(&client, &json!({"event_id":id}), &event)
                    .await
                    .unwrap()
                    .unwrap()["toast"]["type"],
                "warning"
            );
        }
    }
}
