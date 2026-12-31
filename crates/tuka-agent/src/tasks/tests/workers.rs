use super::*;

#[test]
fn task_identity_matches_control_drivers() {
    for device in [Device::Browser, Device::Computer] {
        assert_eq!(child_name(device.parent()), Some(device.agent()));
        assert!(Device::named(device.parent()) == Some(device));
    }
    assert_eq!(child_name("coding_agent"), Some(NAME));
    assert_eq!(NAME, "tuka_coding_subagent");
    for tool in ["shell", "unknown", "Browser_agent", "await_task"] {
        assert_eq!(child_name(tool), None);
    }
}

#[test]
fn running_capture_results_patch_their_own_steps_only() {
    let book = TaskBook::load(scope(), None).unwrap();
    let id = book
        .edit(|b| {
            let id = reserve(&mut b.state, 0);
            b.state.jobs.get_mut(&id).unwrap().view.tool = "browser_agent".into();
            Ok(id)
        })
        .unwrap();
    let child = Scope {
        session: id.0.clone(),
        app: Device::Browser.agent().into(),
        agent: Device::Browser.agent().into(),
        ..scope()
    };
    let ctx = RunContext {
        scope: &child,
        origin: Origin::default(),
        run: &RunId("child".into()),
        cancel: &CancellationToken::new(),
        turn_cancel: None,
    };
    let snapshot = || {
        book.subagent_updates(std::slice::from_ref(&id))
            .unwrap()
            .remove(0)
    };
    for (key, action) in [
        ("a", "screenshot"),
        ("b", "screenshot"),
        ("c", "screenshot"),
        ("d", "eval"),
    ] {
        book.observe(
            &ctx,
            &Signal::ToolStarted(&Call {
                id: CallId(key.into()),
                name: "agent_browser".into(),
                arguments: json!({"args":[action,"private"]}).to_string(),
            }),
        );
    }
    let before = snapshot();
    let finish = |key: &str, aborted: bool, body: Value| {
        book.observe(
            &ctx,
            &Signal::ToolFinished(
                &Output {
                    id: CallId(key.into()),
                    name: "agent_browser".into(),
                    body: body.to_string(),
                    media: vec![],
                    aborted,
                },
                if aborted {
                    Outcome::Interrupted
                } else {
                    Outcome::Continue
                },
            ),
        );
    };
    let shot = json!({"screenshot_path":"/runs/shot-2.png","stdout":"private"});
    finish("b", false, shot.clone());
    finish("b", false, shot.clone());
    finish("c", true, shot.clone());
    finish("d", false, shot);
    finish("a", false, json!({"error":"failed"}));
    let after = snapshot();
    assert_eq!(after["completed"], false);
    assert_eq!(after["revision"], before["revision"].as_u64().unwrap() + 1);
    let result = &after["result"];
    assert_eq!(result["steps"], 4);
    assert_eq!(result["action"], "eval");
    assert_eq!(result["screenshots"], json!(["/runs/shot-2.png"]));
    assert_eq!(
        result["step_records"][1]["screenshot_path"],
        "/runs/shot-2.png"
    );
    assert!(!result.to_string().contains("private"));
    assert_eq!(
        book.client_result("run0", "model0", "call0")
            .unwrap()
            .as_ref(),
        Some(result)
    );
}

#[tokio::test]
async fn running_coding_siblings_overlap_and_survive_rebind_and_unrelated_stop() {
    use tokio::sync::{mpsc, oneshot};
    use tuka_runtime::{Generation, Route, Stream};
    struct Paused {
        route: Route,
        entered: mpsc::UnboundedSender<(String, oneshot::Sender<()>)>,
    }
    #[async_trait]
    impl Model for Paused {
        fn route(&self) -> &Route {
            &self.route
        }
        async fn generate(&self, r: &Request<'_>, _: &mut Stream<'_>) -> Result<Generation> {
            let (send, release) = oneshot::channel();
            self.entered.send((r.cache_key.into(), send)).unwrap();
            release.await.map_err(|_| Error::Cancelled)?;
            Ok(Generation {
                blocks: vec![Content::Text("child complete".into()).into()],
                usage: Usage::default(),
                finish: Finish::Answer,
                continuation: Tail::default(),
            })
        }
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        let root = tempfile::tempdir().unwrap();
        let db = Arc::new(tuka_store::Store::open(root.path().join("sessions"), None).unwrap());
        let parent = Session::new(scope()).unwrap();
        let opts = || Options {
            sessions: Some(db.clone()),
            records: Some(db.clone()),
            ..Default::default()
        };
        let (entered, mut entries) = mpsc::unbounded_channel();
        let model = Arc::new(Paused {
            route: Route {
                provider: "first".into(),
                model: "child".into(),
                signed_parts: false,
            },
            entered,
        });
        let tasks = Tasks::open(&parent, coding_with(&root, model), opts()).unwrap();
        let token = CancellationToken::new();
        let ctx = RunContext {
            scope: parent.scope(),
            run: &"parent".into(),
            origin: Origin {
                coding_requested: true,
                async_tasks: true,
                ..Default::default()
            },
            cancel: &token,
            turn_cancel: None,
        };
        let mut children = vec![];
        for call in ["one", "two"] {
            let result = tasks
                .invoke(&ToolContext {
                    anchor: &"batch".into(),
                    input: &"input".into(),
                    run: &ctx,
                    call: &Call {
                        id: call.into(),
                        name: "coding_agent".into(),
                        arguments: json!({"task":call}).to_string(),
                    },
                })
                .await;
            assert_eq!(result.body["background"], true);
            let id: TaskId = serde_json::from_value(result.body["task_id"].clone()).unwrap();
            let s = Scope {
                app: NAME.into(),
                agent: NAME.into(),
                user: scope().user,
                session: id.0.clone(),
            };
            children.push((id, s));
        }
        let mut active = HashMap::new();
        for _ in 0..2 {
            let (key, release) = entries.recv().await.unwrap();
            assert_ne!(key, parent.scope().cache_key("child").unwrap());
            assert!(active.insert(key, release).is_none());
        }
        let rebound = Tasks::bind(&parent, coding(&root), opts(), Some(&tasks)).unwrap();
        assert!(Arc::ptr_eq(tasks.book(), rebound.book()));
        let mut changed = rebound.subscribe();
        let (a, b) = (&children[0], &children[1]);
        let stopped = active.remove(&a.1.cache_key("child").unwrap()).unwrap();
        let sibling = active.remove(&b.1.cache_key("child").unwrap()).unwrap();
        assert_eq!(rebound.cancel(&a.0).unwrap().status, "cancelling");
        while !rebound
            .list()
            .unwrap()
            .iter()
            .any(|v| v.task_id == a.0 && v.status == "cancelled")
        {
            changed.changed().await.unwrap();
        }
        assert!(stopped.is_closed());
        assert!(!sibling.is_closed());
        assert!(!token.is_cancelled());
        sibling.send(()).unwrap();
        while tasks.active().unwrap() {
            changed.changed().await.unwrap();
        }
        let saved = TaskBook::snapshot(parent.scope(), db.clone())
            .unwrap()
            .list()
            .unwrap();
        assert_eq!(saved.len(), 2);
        for ((id, scope), status, call) in [(a, "cancelled", "one"), (b, "succeeded", "two")] {
            let view = saved.iter().find(|v| &v.task_id == id).unwrap();
            assert_eq!(view.status, status);
            assert_eq!(view.call_id.0, call);
            let s = Session::open(scope.clone(), db.clone()).unwrap();
            assert!(matches!(&s.entries()[0].change,Change::User{model,..} if model=="child"));
            assert_eq!(s.revision(), if id == &a.0 { 1 } else { 2 });
        }
        rebound.shutdown().await.unwrap();
    })
    .await
    .expect("children failed to overlap or release on cancellation");
}

#[test]
fn stale_book_never_publishes_an_uncommitted_task_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let db = Arc::new(tuka_store::Store::open(root.path().join("records"), None).unwrap());
    let winner = TaskBook::snapshot(&scope(), db.clone()).unwrap();
    let stale = TaskBook::snapshot(&scope(), db.clone()).unwrap();
    let token = CancellationToken::new();
    let mut changes = stale.subscribe();
    winner.edit(|b| Ok(reserve(&mut b.state, 0))).unwrap();
    let result = stale.edit(|b| {
        let id = reserve(&mut b.state, 1);
        b.track(id, token.clone());
        Ok(())
    });
    assert_eq!(result, Err(Error::Conflict));
    assert!(token.is_cancelled());
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    assert!(matches!(stale.list(), Err(Error::Storage)));
    assert_eq!(stale.edit(|_| Ok(())), Err(Error::Storage));
    assert!(!changes.has_changed().unwrap());
    let fresh = TaskBook::snapshot(&scope(), db).unwrap().list().unwrap();
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].task_id.0, "task0");
}
