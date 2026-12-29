//! A model may repeat a call ID in a later batch. Only committed model
//! anchors and ordered receipts can identify the effect being reconciled.
use std::sync::{Arc, Mutex};
use tuka_runtime::{
    message::{Call, CallId, Content, MessageId, Output},
    *,
};

struct Script {
    route: Route,
    names: Vec<&'static str>,
    trace: Mutex<Vec<String>>,
}
impl Hook for Script {
    fn observe(&self, _: &RunContext<'_>, signal: &Signal<'_>) {
        let item = match signal {
            Signal::QuestionReady(id, call) => format!("ready:{}:{}", call.id.0, id.0),
            Signal::Committed(e) => format!("commit:{}", e.revision),
            Signal::ToolFinished(out, _) => format!("end:{}", out.id.0),
            _ => return,
        };
        self.trace.lock().unwrap().push(item);
    }
}
#[async_trait]
impl Model for Script {
    fn route(&self) -> &Route {
        &self.route
    }
    async fn generate(&self, r: &Request<'_>, _: &mut Stream<'_>) -> Result<Generation> {
        if r.history.len() == 1 {
            return Ok(Generation::answer(
                self.names
                    .iter()
                    .enumerate()
                    .map(|(i, name)| {
                        Content::Call(Call {
                            id: CallId(i.to_string()),
                            name: name.to_string(),
                            arguments: "{}".into(),
                        })
                        .into()
                    })
                    .collect(),
            ));
        }
        Ok(Generation::answer(vec![
            Content::Text("done".into()).into(),
        ]))
    }
}
#[async_trait]
impl Tool for Script {
    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        self.trace
            .lock()
            .unwrap()
            .push(format!("start:{}", ctx.call.id.0));
        let mut result = ToolResult::json(serde_json::json!({"id":ctx.call.id}));
        match ctx.call.name.as_str() {
            "ask_user" | "custom" => result.outcome = Outcome::Question,
            "finish" => result.outcome = Outcome::Final,
            "unknown" => panic!("simulated tool crash"),
            "edit" => result.files.push(FileChange {
                path: "fixture".into(),
                before: None,
                after: Some([3; 32]),
            }),
            _ => (),
        }
        result
    }
    fn committed(&self, _: &RunContext<'_>, _: &MessageId, o: &Output) {
        self.trace
            .lock()
            .unwrap()
            .push(format!("confirmed:{}", o.id.0));
    }
}

fn setup(names: Vec<&'static str>) -> (Agent, Arc<Script>, Scope) {
    setup_priority(names, "ask_user")
}
fn setup_priority(names: Vec<&'static str>, priority: &str) -> (Agent, Arc<Script>, Scope) {
    let script = Arc::new(Script {
        names,
        route: Route {
            provider: "local".into(),
            model: "mock".into(),
            signed_parts: false,
        },
        trace: Mutex::default(),
    });
    let mut registry = Registry::default();
    for name in ["edit", "ask_user", "unknown", "read", "custom", "finish"] {
        let definition = Definition {
            name: name.into(),
            description: "fixture".into(),
            parameters: serde_json::json!({}),
            strict: false,
        };
        if name == priority {
            registry
                .register_with_dispatch(
                    definition,
                    Access::Read,
                    DispatchClass::InteractiveFirst,
                    script.clone(),
                )
                .unwrap();
        } else {
            registry
                .register(definition, Access::Read, name == "read", script.clone())
                .unwrap();
        }
    }
    let agent = Agent::new(Config::new("fixture", vec![]), script.clone(), registry)
        .unwrap()
        .with_hook(script.clone());
    (
        agent,
        script,
        Scope {
            app: "test".into(),
            user: "u".into(),
            session: "s".into(),
            agent: "fixture".into(),
        },
    )
}

fn receipt(c: &Call) -> Output {
    Output {
        id: c.id.clone(),
        name: c.name.clone(),
        body: r#"{"ok":true}"#.into(),
        aborted: false,
        media: vec![],
    }
}

fn assert_replay(session: &Session, route: &Route) {
    let bytes = serde_json::to_vec(session.entries()).unwrap();
    let restored = Session::restore(
        session.scope().clone(),
        serde_json::from_slice(&bytes).unwrap(),
    )
    .unwrap();
    assert!(session.recovery().unwrap() == restored.recovery().unwrap());
    assert_eq!(
        session.last().map(Entry::cursor),
        restored.last().map(Entry::cursor)
    );
    assert_eq!(session.prefix(), restored.prefix());
    assert_eq!(session.declarations(), restored.declarations());
    assert_eq!(
        session.history(route).unwrap(),
        restored.history(route).unwrap()
    );
    assert_eq!(serde_json::to_vec(session.entries()).unwrap(), bytes);
}

#[tokio::test]
async fn review_precedes_questions_and_each_resolution_replaces_one_slot() {
    let (agent, script, scope) = setup(vec!["edit", "ask_user", "ask_user", "unknown", "read"]);
    let mut session = Session::new(scope.clone()).unwrap();
    let policy = Permissions::default();
    let report = agent
        .run(&mut session, Turn::new(user_message("go"), &policy))
        .await;
    assert_eq!(
        report.stop,
        Stop::Failed(Error::Engine(KernelError::NeedReview))
    );
    assert_eq!(report.tool_calls, 4);
    let entries = session.entries();
    for n in 0..=3 {
        let s = Session::restore(scope.clone(), entries[..n].to_vec()).unwrap();
        match (n, s.recovery().unwrap()) {
            (0, Recovery::Ready) => (),
            (1, Recovery::Generate(c)) => assert_eq!(*c, entries[0].cursor()),
            (2 | 3, Recovery::Review(p)) => {
                assert_eq!(p.cursor, entries[n - 1].cursor());
                assert!(
                    p.calls
                        .iter()
                        .eq(entries[1].calls().skip(if n == 2 { 0 } else { 3 }))
                );
            }
            _ => panic!("unexpected recovery at {n}"),
        }
        assert_replay(&s, &script.route);
    }
    let Change::Results {
        outcomes, edits, ..
    } = &entries[2].change
    else {
        panic!()
    };
    assert_eq!(
        outcomes,
        &[
            Outcome::Continue,
            Outcome::Question,
            Outcome::Question,
            Outcome::Interrupted
        ]
    );
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].call_id.0, "0");
    let mut broken = entries.to_vec();
    broken[2].id = broken[1].id.clone();
    assert!(matches!(
        Session::restore(scope, broken),
        Err(Error::Conflict)
    ));
    let Recovery::Review(p) = session.recovery().unwrap().clone() else {
        panic!()
    };
    let receipts = p.calls.iter().map(receipt).collect();
    session.reconcile(&p.cursor, receipts).unwrap();
    assert_replay(&session, &script.route);
    let Recovery::Waiting(first) = session.recovery().unwrap().clone() else {
        panic!()
    };
    assert_eq!(
        first
            .calls
            .iter()
            .map(|c| c.id.0.as_str())
            .collect::<Vec<_>>(),
        ["1", "2"]
    );
    let report = agent
        .run(
            &mut session,
            Turn::answer(&first, vec![receipt(&first.calls[1])], &policy),
        )
        .await;
    assert_eq!(report.stop, Stop::Waiting);
    assert_eq!((report.model_calls, report.tool_calls), (1, 4));
    assert_replay(&session, &script.route);
    let Recovery::Waiting(last) = session.recovery().unwrap().clone() else {
        panic!()
    };
    assert_eq!(last.calls.len(), 1);
    assert_eq!(last.calls[0].id.0, "1");
    assert!(matches!(
        session.cancel_question(&first.cursor),
        Err(Error::Conflict)
    ));
    session.cancel_question(&last.cursor).unwrap();
    assert_replay(&session, &script.route);
    let history = session.history(&script.route).unwrap();
    assert_eq!(history.len(), 3);
    for (i, b) in history[2].blocks.iter().enumerate() {
        let Content::Result(out) = &b.content else {
            panic!()
        };
        assert_eq!(out.id.0, i.to_string());
        assert_eq!(out.body.contains("cancelled"), i == 1);
        assert!(!out.aborted);
    }
    assert_eq!(history[2].blocks.len(), 5);
    assert_eq!(
        script
            .trace
            .lock()
            .unwrap()
            .iter()
            .filter(|i| i.starts_with("start:"))
            .count(),
        4
    );
}

#[tokio::test]
async fn priority_keeps_model_order_and_does_not_cross_an_interrupted_gap() {
    for names in [
        vec!["ask_user", "edit"],
        vec!["read", "ask_user", "edit"],
        vec!["edit", "read", "ask_user"],
        vec!["unknown", "edit", "ask_user"],
    ] {
        let (agent, script, scope) = setup(names.clone());
        let mut session = Session::new(scope).unwrap();
        let report = agent
            .run(
                &mut session,
                Turn::new(user_message("go"), &Permissions::default()),
            )
            .await;
        let ask = names.iter().position(|&n| n == "ask_user").unwrap();
        let trace = script.trace.lock().unwrap();
        assert_eq!(trace[2], format!("start:{ask}"));
        assert!(trace[4].starts_with(&format!("ready:{ask}:")));
        let model = &session.entries()[1];
        assert!(
            model
                .calls()
                .map(|c| c.name.as_str())
                .eq(names.iter().copied())
        );
        let results = &session.entries()[2];
        let blocks = &results.message().unwrap().blocks;
        if names[0] == "unknown" {
            assert_eq!(blocks.len(), 1);
            assert!(matches!(&blocks[0].content, Content::Result(o) if o.aborted && o.id.0=="0"));
            assert!(
                !trace
                    .iter()
                    .any(|s| s.starts_with("confirmed:") || s == "start:1")
            );
            assert!(matches!(session.recovery(),Ok(Recovery::Review(p)) if p.calls.len()==3));
        } else {
            assert_eq!(report.stop, Stop::Waiting);
            assert_eq!(blocks.len(), names.len());
            assert!(
                blocks
                    .iter()
                    .enumerate()
                    .all(|(i, b)| matches!(&b.content,Content::Result(o) if o.id.0==i.to_string()))
            );
            assert!(trace[4].ends_with(&session.last().unwrap().id.0));
        }
        assert_replay(&session, &script.route);
    }
}

struct FailResults;
impl Journal for FailResults {
    fn read(&self, _: &Scope) -> Result<Vec<Entry>> {
        Ok(vec![])
    }
    fn append(&self, _: &Scope, e: &Entry) -> Result<()> {
        if matches!(e.change, Change::Results { .. }) {
            Err(Error::Storage)
        } else {
            Ok(())
        }
    }
}
#[tokio::test]
async fn failed_results_never_confirm_or_reuse_stale_session() {
    let (agent, script, scope) = setup(vec!["edit"]);
    let mut session = Session::open(scope, Arc::new(FailResults)).unwrap();
    for expected in [Error::Storage, Error::Unresolved] {
        let report = agent
            .run(
                &mut session,
                Turn::new(user_message("go"), &Permissions::default()),
            )
            .await;
        assert_eq!(report.stop, Stop::Failed(expected));
    }
    assert!(matches!(session.recovery(), Err(Error::Conflict)));
    assert_eq!(
        script.trace.lock().unwrap().as_slice(),
        ["commit:1", "commit:2", "start:0", "end:0"]
    );
}

#[tokio::test]
async fn registration_controls_priority_without_changing_the_prefix() {
    let names = vec!["edit", "ask_user", "custom", "custom"];
    let (agent, script, scope) = setup_priority(names.clone(), "custom");
    assert!(agent.prefix() == setup(names).0.prefix());
    let mut session = Session::new(scope).unwrap();
    let report = agent
        .run(
            &mut session,
            Turn::new(user_message("go"), &Permissions::default()),
        )
        .await;
    assert_eq!(report.stop, Stop::Waiting);
    let events = script.trace.lock().unwrap();
    let starts = events
        .iter()
        .filter_map(|e| e.strip_prefix("start:"))
        .collect::<Vec<_>>();
    assert_eq!(starts, ["2", "0", "1", "3"]);
    assert!(events[4].starts_with("ready:2:"));
    let Recovery::Waiting(p) = session.recovery().unwrap() else {
        panic!()
    };
    assert_eq!(
        p.calls.iter().map(|c| c.id.0.as_str()).collect::<Vec<_>>(),
        ["1", "2", "3"]
    );
}

#[tokio::test]
async fn incompatible_switch_does_not_publish_an_input() {
    let (agent, script, scope) = setup(vec![]);
    let mut session = Session::new(scope).unwrap();
    let mut input = user_message("image");
    input.blocks.push(
        Content::Media(message::Media {
            name: "icon".into(),
            mime: "image/png".into(),
            bytes: vec![1],
            uri: String::new(),
            processing: None,
        })
        .into(),
    );
    let policy = Permissions::default();
    let mut turn = Turn::new(input, &policy);
    turn.model_switch = Some(ModelSwitch {
        text_only: true,
        previous_limit: None,
    });
    let report = agent.run(&mut session, turn).await;
    assert_eq!(report.stop, Stop::Failed(Error::ModelSwitch(None)));
    assert!(session.entries().is_empty());
    assert!(script.trace.lock().unwrap().is_empty());
}

#[tokio::test]
async fn final_receipt_does_not_override_an_open_question_or_unknown_effect() {
    for (names, expected) in [
        (vec!["finish"], Stop::Complete),
        (vec!["finish", "read"], Stop::Complete),
        (vec!["finish", "ask_user"], Stop::Waiting),
        (
            vec!["finish", "ask_user", "unknown"],
            Stop::Failed(Error::Engine(KernelError::NeedReview)),
        ),
    ] {
        let (agent, script, scope) = setup(names);
        let mut session = Session::new(scope).unwrap();
        let report = agent
            .run(
                &mut session,
                Turn::new(user_message("go"), &Permissions::default()),
            )
            .await;
        assert_eq!(report.model_calls, 1);
        assert_eq!(report.stop, expected);
        assert_replay(&session, &script.route);
        match (report.stop, session.recovery().unwrap()) {
            (Stop::Complete, Recovery::Complete) => (),
            (Stop::Waiting, Recovery::Waiting(p)) => assert_eq!(p.calls[0].id.0, "1"),
            (Stop::Failed(_), Recovery::Review(p)) => {
                assert_eq!(p.calls.len(), 1);
                assert_eq!(p.calls[0].id.0, "2");
                let cursor = p.cursor.clone();
                let resolved = receipt(&p.calls[0]);
                session.reconcile(&cursor, vec![resolved]).unwrap();
                assert!(
                    matches!(session.recovery(),Ok(Recovery::Waiting(p)) if p.calls.len()==1 && p.calls[0].id.0=="1")
                );
                assert_replay(&session, &script.route);
            }
            _ => panic!("driver and recovered session disagree"),
        }
    }
}
