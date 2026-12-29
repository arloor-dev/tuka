use std::sync::{Arc, Mutex};
use tuka_runtime::{
    message::{Call, Content},
    *,
};

struct Probe {
    route: Route,
    events: Mutex<Vec<&'static str>>,
    preview_ids: Mutex<Vec<message::MessageId>>,
}

impl Hook for Probe {
    fn before_model(
        &self,
        _: &RunContext<'_>,
        request: &Request<'_>,
        tail: &mut Tail,
    ) -> Result<()> {
        if request.history.len() == 1 {
            tail.text("once")?;
        }
        Ok(())
    }
    fn observe(&self, _: &RunContext<'_>, s: &Signal<'_>) {
        if let Signal::Preview(_, id, _) = s {
            self.preview_ids.lock().unwrap().push((*id).clone());
        }
        let label = match s {
            Signal::Started => "start",
            Signal::Generating(_) => "attempt",
            Signal::Preview(_, _, Preview::Reset) => "reset",
            Signal::Preview(..) => "preview",
            Signal::ModelError(..) => "failure",
            Signal::Compacting { .. } => "compacting",
            Signal::CompactionFailed(_) => "discard",
            Signal::Generated(_) => "model",
            Signal::QuestionReady(..) => "question",
            Signal::ToolStarted(_) => "dispatch",
            Signal::ToolFinished(..) => "return",
            Signal::Committed(_) => "commit",
            Signal::Stopped(_) => "stop",
        };
        self.events.lock().unwrap().push(label);
    }
}

#[async_trait]
impl Model for Probe {
    fn route(&self) -> &Route {
        &self.route
    }
    async fn generate(
        &self,
        request: &Request<'_>,
        preview: &mut Stream<'_>,
    ) -> Result<Generation> {
        assert_eq!(request.prefix.tools[0].name, "Write");
        assert_eq!(request.cache_key, scope().cache_key("mock")?);
        if request.history.len() == 1 {
            assert_eq!(request.messages().count(), 2);
            if !self.events.lock().unwrap().contains(&"reset") {
                preview(Preview::Text("lost".into()))?;
                return Err(Error::RateLimit(Some(std::time::Duration::ZERO)));
            }
            preview(Preview::Reasoning("checking".into()))?;
            let call = Call {
                id: "id".into(),
                name: "Write".into(),
                arguments: r#"{"n":9007199254740993}"#.into(),
            };
            Ok(Generation::answer(vec![Content::Call(call).into()]))
        } else {
            assert_eq!(request.messages().count(), 3);
            let Content::Result(o) = &request.history[2].blocks[0].content else {
                panic!()
            };
            assert!(o.body.contains("denied"));
            preview(Preview::Text("done".into()))?;
            Ok(Generation::answer(vec![
                Content::Text("done".into()).into(),
            ]))
        }
    }
}

#[async_trait]
impl Tool for Probe {
    async fn invoke(&self, _: &ToolContext<'_>) -> ToolResult {
        self.events.lock().unwrap().push("effect");
        ToolResult::json(serde_json::json!({}))
    }
}

fn scope() -> Scope {
    Scope {
        app: "app".into(),
        user: "user".into(),
        session: "session".into(),
        agent: "test".into(),
    }
}
fn probe() -> (Agent, Arc<Probe>) {
    let probe = Arc::new(Probe {
        route: Route {
            provider: "local".into(),
            model: "mock".into(),
            signed_parts: false,
        },
        events: Mutex::default(),
        preview_ids: Mutex::default(),
    });
    let mut tools = Registry::default();
    tools
        .register(
            Definition {
                name: "Write".into(),
                description: "fixture".into(),
                parameters: serde_json::json!({}),
                strict: false,
            },
            Access::Write,
            false,
            probe.clone(),
        )
        .unwrap();
    let agent = Agent::new(Config::new("test", vec![]), probe.clone(), tools)
        .unwrap()
        .with_hook(probe.clone());
    (agent, probe)
}

#[tokio::test]
async fn retry_tail_denial_and_commit_order() {
    let (agent, probe) = probe();
    let mut session = Session::new(scope()).unwrap();
    let result = agent
        .run(
            &mut session,
            Turn::new(user_message("task"), &Permissions::default()),
        )
        .await;
    assert_eq!(result.stop, Stop::Complete);
    assert_eq!(result.answer, "done");
    assert_eq!(result.model_calls, 2);
    assert_eq!(session.revision(), 4);
    assert_eq!(
        *probe.events.lock().unwrap(),
        [
            "start", "commit", "attempt", "preview", "failure", "reset", "attempt", "preview",
            "model", "commit", "dispatch", "return", "commit", "attempt", "preview", "model",
            "commit", "stop"
        ]
    );
    let first = &session.entries()[1].id;
    let second = &session.entries()[3].id;
    assert_ne!(first, second);
    // Failed draft, reset and retry share the first committed ID.
    assert_eq!(
        *probe.preview_ids.lock().unwrap(),
        [first.clone(), first.clone(), first.clone(), second.clone()]
    );
    let restored = Session::restore(scope(), session.entries().to_vec()).unwrap();
    assert_eq!(restored.history(&probe.route).unwrap().len(), 4);
}

struct FailOnModel;
impl Journal for FailOnModel {
    fn read(&self, _: &Scope) -> Result<Vec<Entry>> {
        Ok(vec![])
    }
    fn append(&self, _: &Scope, e: &Entry) -> Result<()> {
        if e.revision == 2 {
            Err(Error::Storage)
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn failed_model_write_blocks_tool_and_stale_session() {
    let (agent, probe) = probe();
    let mut session = Session::open(scope(), Arc::new(FailOnModel)).unwrap();
    let permissions = Permissions {
        write: true,
        ..Permissions::default()
    };
    let report = agent
        .run(&mut session, Turn::new(user_message("task"), &permissions))
        .await;
    assert_eq!(report.stop, Stop::Failed(Error::Storage));
    assert!(session.unresolved());
    assert!(!probe.events.lock().unwrap().contains(&"dispatch"));
}
// Each attachment fits by itself. The store refuses the second one in a
// single projection, exercising the byte gate without large fixture files.
struct MediaRoute(Route);
impl Journal for MediaRoute {
    fn read(&self, _: &Scope) -> Result<Vec<Entry>> {
        Ok(vec![])
    }
    fn append(&self, _: &Scope, _: &Entry) -> Result<()> {
        Ok(())
    }
    fn resolve_media(&self, _: &Scope, m: &message::Media, remaining: usize) -> Result<Vec<u8>> {
        if remaining < 64 << 20 {
            return Err(Error::ContextLimit);
        }
        Ok(m.name.as_bytes().to_vec())
    }
}
#[async_trait]
impl Model for MediaRoute {
    fn route(&self) -> &Route {
        &self.0
    }
    async fn generate(&self, r: &Request<'_>, _: &mut Stream<'_>) -> Result<Generation> {
        let media: Vec<_> = r
            .history
            .iter()
            .flat_map(|m| &m.blocks)
            .filter_map(|b| match &b.content {
                Content::Media(m) => Some(m.bytes.as_slice()),
                _ => None,
            })
            .collect();
        if r.purpose == Purpose::Summarize || r.history.len() == 1 {
            assert_eq!(media, [b"old"]);
        } else {
            assert_eq!(media, [b"new"]);
        }
        Ok(Generation::answer(vec![Content::Text("ok".into()).into()]))
    }
}
#[tokio::test]
async fn oversized_media_history_compacts_a_hydrated_prefix() {
    let model = Arc::new(MediaRoute(Route {
        provider: "local".into(),
        model: "test".into(),
        signed_parts: false,
    }));
    let mut config = Config::new("test", vec![]);
    config.foreground = Some(SummaryPolicy {
        directive: "summary",
        header: "test",
        retain_turns: 0,
        timeout: std::time::Duration::from_secs(3),
    });
    let agent = Agent::new(config, model.clone(), Registry::default()).unwrap();
    let mut session = Session::open(scope(), model).unwrap();
    for name in ["old", "new"] {
        let mut message = user_message(name);
        message.blocks.push(
            Content::Media(message::Media {
                mime: "text/plain".into(),
                uri: format!("tuka-media://{name}"),
                name: name.into(),
                bytes: vec![],
                processing: None,
            })
            .into(),
        );
        let report = agent
            .run(&mut session, Turn::new(message, &Permissions::default()))
            .await;
        assert_eq!(report.stop, Stop::Complete);
    }
    assert_eq!(session.through(), 2);
}
#[tokio::test]
async fn hook_failure_denies_effect_without_losing_receipts() {
    struct Broken;
    impl Hook for Broken {
        fn before_tool(&self, _: &ToolContext<'_>) -> Result<()> {
            panic!("private policy detail")
        }
        fn observe(&self, _: &RunContext<'_>, s: &Signal<'_>) {
            if matches!(s, Signal::Committed(_)) {
                panic!("private observer detail")
            }
        }
    }
    let (agent, probe) = probe();
    struct Observer(Arc<Probe>);
    impl Hook for Observer {
        fn observe(&self, c: &RunContext<'_>, s: &Signal<'_>) {
            self.0.observe(c, s)
        }
    }
    let next = Arc::new(Probe {
        route: probe.route.clone(),
        events: Mutex::default(),
        preview_ids: Mutex::default(),
    });
    let mut session = Session::new(scope()).unwrap();
    let policy = Permissions {
        write: true,
        ..Default::default()
    };
    let report = agent
        .with_hook(Arc::new(Broken))
        .with_hook(Arc::new(Observer(next.clone())))
        .run(&mut session, Turn::new(user_message("task"), &policy))
        .await;
    assert_eq!(report.stop, Stop::Complete);
    assert!(!probe.events.lock().unwrap().contains(&"effect"));
    assert_eq!(*next.events.lock().unwrap(), *probe.events.lock().unwrap());
    assert!(
        !serde_json::to_string(session.entries())
            .unwrap()
            .contains("private")
    );
    assert_eq!(session.revision(), 4);
}

struct BudgetModel {
    route: Route,
    after: usize,
}
#[async_trait]
impl Model for BudgetModel {
    fn route(&self) -> &Route {
        &self.route
    }
    fn budget(&self, req: &Request<'_>) -> Result<Option<InputBudget>> {
        let size = req
            .history
            .iter()
            .flat_map(|m| &m.blocks)
            .map(|b| match &b.content {
                Content::Text(s) => s.len(),
                _ => 0,
            })
            .sum::<usize>();
        Ok(Some(InputBudget::new(size as u64, 10000, 1.0)?))
    }
    async fn generate(&self, req: &Request<'_>, _: &mut Stream<'_>) -> Result<Generation> {
        if req.prefix.instruction != ["original"] || req.prefix.tools[0].description != "fixture" {
            return Err(Error::Conflict);
        }
        if req.purpose == Purpose::Generate {
            return Err(Error::Rejected);
        }
        Ok(Generation::answer(vec![
            Content::Text("x".repeat(self.after - 1)).into(),
        ]))
    }
}

#[tokio::test]
async fn strict_prefix_recovery_and_manual_savings_with_retained_suffix() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../testdata/harness/migration.json")).unwrap();
    for case in fixture["manual"].as_array().unwrap() {
        let (_, probe) = probe();
        let model = Arc::new(BudgetModel {
            route: probe.route.clone(),
            after: case["after"].as_u64().unwrap() as usize,
        });
        let agent = |instruction: &str, desc: &str| {
            let mut registry = Registry::default();
            registry
                .register(
                    Definition {
                        name: "tool".into(),
                        description: desc.into(),
                        parameters: serde_json::json!({}),
                        strict: false,
                    },
                    Access::Read,
                    false,
                    probe.clone(),
                )
                .unwrap();
            Agent::new(
                Config::new("test", vec![instruction.into()]),
                model.clone(),
                registry,
            )
            .unwrap()
        };
        let mut s = Session::new(scope()).unwrap();
        let policy = Permissions::default();
        let old = agent("original", "fixture");
        let input = "a".repeat(case["before"].as_u64().unwrap() as usize);
        assert_eq!(
            old.run(&mut s, Turn::new(user_message(input.clone()), &policy))
                .await
                .stop,
            Stop::Failed(Error::Rejected)
        );
        let mut entries = s.entries().to_vec();
        let bytes = serde_json::to_vec(&entries).unwrap();
        let mut s = Session::restore(scope(), serde_json::from_slice(&bytes).unwrap()).unwrap();
        let upgraded = agent("new", "changed");
        assert_eq!(
            upgraded
                .run(&mut s, Turn::new(user_message("suffix"), &policy))
                .await
                .stop,
            Stop::Failed(Error::Rejected)
        );
        assert!(s.can_compact().unwrap());
        let options = SummaryPolicy {
            directive: "directive",
            header: "#",
            retain_turns: 1,
            timeout: std::time::Duration::from_secs(1),
        };
        let result = upgraded
            .compact(&mut s, options, CancellationToken::new())
            .await;
        let history = s.history(&probe.route).unwrap();
        assert_eq!(history[1], user_message("suffix"));
        if case["result"] == "completed" {
            assert!(result.unwrap().is_some());
            assert_eq!(s.through(), 1);
        } else {
            assert_eq!(result, Err(Error::NoCompactionSavings));
            assert_eq!(history[0], user_message(input));
            assert_eq!(s.revision(), 2);
        }
        let Change::User {
            frozen: Some(PrefixSnapshot::V1(snapshot)),
            ..
        } = &mut entries[0].change
        else {
            panic!()
        };
        snapshot.tools.clear();
        assert!(matches!(
            Session::restore(scope(), entries.clone()),
            Err(Error::Conflict)
        ));
        let Change::User { frozen, .. } = &mut entries[0].change else {
            panic!()
        };
        *frozen = None;
        let legacy = Session::restore(scope(), entries).unwrap();
        assert!(matches!(
            upgraded.prepare_summary(&legacy, options),
            Err(Error::Conflict)
        ));
    }
}

struct Wave {
    route: Route,
    first_eight: tokio::sync::Barrier,
    release: tokio::sync::Notify,
    started: Mutex<Vec<String>>,
    interrupt: bool,
}
#[async_trait]
impl Model for Wave {
    fn route(&self) -> &Route {
        &self.route
    }
    async fn generate(&self, r: &Request<'_>, _: &mut Stream<'_>) -> Result<Generation> {
        if r.history.len() == 1 {
            return Ok(Generation::answer(
                (0..9)
                    .map(|i| {
                        Content::Call(Call {
                            id: message::CallId(i.to_string()),
                            name: "Write".into(),
                            arguments: "{}".into(),
                        })
                        .into()
                    })
                    .collect(),
            ));
        }
        let results = &r.history[2].blocks;
        assert_eq!(results.len(), 9);
        for (i, block) in results.iter().enumerate() {
            let Content::Result(o) = &block.content else {
                panic!()
            };
            assert_eq!(o.id.0, i.to_string());
            assert_eq!(o.body, serde_json::json!({"slot":i}).to_string());
        }
        Ok(Generation::answer(vec![
            Content::Text("done".into()).into(),
        ]))
    }
}
#[async_trait]
impl Tool for Wave {
    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        let slot: usize = ctx.call.id.0.parse().unwrap();
        self.started.lock().unwrap().push(ctx.call.id.0.clone());
        if self.interrupt {
            return ToolResult {
                outcome: Outcome::Interrupted,
                ..ToolResult::error("unknown")
            };
        }
        if slot < 8 {
            self.first_eight.wait().await;
        }
        // Slot 0 cannot complete until a different slot has been refilled.
        if slot == 0 {
            self.release.notified().await;
        }
        if slot == 8 {
            self.release.notify_one();
        }
        ToolResult::json(serde_json::json!({"slot":slot}))
    }
}
#[tokio::test]
async fn parallel_writes_refill_on_completion_but_commit_in_order() {
    for interrupt in [false, true] {
        let probe = Arc::new(Wave {
            route: Route {
                provider: "local".into(),
                model: "test".into(),
                signed_parts: false,
            },
            first_eight: tokio::sync::Barrier::new(8),
            release: Default::default(),
            started: Default::default(),
            interrupt,
        });
        let mut tools = Registry::default();
        tools
            .register(
                Definition {
                    name: "Write".into(),
                    description: "fixture".into(),
                    parameters: serde_json::json!({}),
                    strict: false,
                },
                Access::Write,
                true,
                probe.clone(),
            )
            .unwrap();
        let agent = Agent::new(Config::new("test", vec![]), probe.clone(), tools).unwrap();
        let permissions = Permissions {
            write: true,
            ..Default::default()
        };
        let mut session = Session::new(scope()).unwrap();
        let report = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            agent.run(&mut session, Turn::new(user_message("task"), &permissions)),
        )
        .await
        .expect("head-of-line blocking");
        if interrupt {
            assert!(matches!(
                report.stop,
                Stop::Failed(Error::Engine(tuka_harness::Error::NeedReview))
            ));
            assert_eq!(*probe.started.lock().unwrap(), ["0"]);
        } else {
            assert_eq!(report.stop, Stop::Complete);
            assert_eq!(report.answer, "done");
        }
    }
}
