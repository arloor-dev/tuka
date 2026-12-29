use super::*;

#[test]
fn automatic_delivery_preserves_identity_at_fork_checkpoint_and_rebind() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(tuka_store::Store::open(dir.path().join("store"), None).unwrap());
    for mode in ["new", "ack", "summary", "imported", "fork"] {
        let (state, s) = fixture(100, 17, mode);
        let opts = || Options {
            records: Some(db.clone()),
            ..Default::default()
        };
        let tasks = Tasks::open(&s, coding(&dir), opts()).unwrap();
        tasks
            .shared
            .edit(|b| {
                b.state = state;
                Ok(())
            })
            .unwrap();
        let rebound = Tasks::bind(&s, coding(&dir), opts(), Some(&tasks)).unwrap();
        assert!(Arc::ptr_eq(tasks.book(), rebound.book()));
        let first = delivery(&tasks, &s).unwrap();
        let next = delivery(&rebound, &s).unwrap();
        assert_eq!(
            serde_json::to_vec(&first).unwrap(),
            serde_json::to_vec(&next).unwrap()
        );
        if matches!(mode, "ack" | "fork") {
            assert!(first.is_none());
            continue;
        }
        let meta = first.unwrap().metadata;
        assert_eq!(meta["tasks"][0], "task16");
        assert_eq!(meta["terminal"], meta["tasks"]);
        assert_eq!(
            meta["tuka_async_delivery"][0],
            if mode == "imported" {
                "notice16"
            } else {
                "task16"
            }
        );
        assert_eq!(
            meta["checkpoint"],
            if mode == "summary" { "checkpoint" } else { "" }
        );
        for other in [
            Scope {
                user: "other".into(),
                ..scope()
            },
            Scope {
                session: "other".into(),
                ..scope()
            },
        ] {
            let other = Session::new(other).unwrap();
            assert!(matches!(
                Tasks::bind(&other, coding(&dir), opts(), Some(&tasks)),
                Err(Error::Conflict)
            ));
            assert!(matches!(delivery(&tasks, &other), Err(Error::Conflict)));
        }
        let separate = Options {
            records: Some(Arc::new(
                tuka_store::Store::open(dir.path().join("separate"), None).unwrap(),
            )),
            ..Default::default()
        };
        assert!(matches!(
            Tasks::bind(&s, coding(&dir), separate, Some(&tasks)),
            Err(Error::Conflict)
        ));
        assert!(matches!(
            Tasks::bind(&s, coding(&dir), Options::default(), Some(&tasks)),
            Err(Error::Conflict)
        ));
    }
}

#[test]
fn a_fast_worker_cannot_deliver_before_the_start_receipt_commits() {
    let root = tempfile::tempdir().unwrap();
    let (state, s) = fixture(4, 1, "new");
    let tasks = Tasks::open(&s, coding(&root), Options::default()).unwrap();
    tasks
        .shared
        .edit(|b| {
            b.state = state;
            Ok(())
        })
        .unwrap();
    let ctx = RunContext {
        scope: s.scope(),
        run: &caller(0).run,
        origin: Origin {
            async_tasks: true,
            ..Default::default()
        },
        cancel: &CancellationToken::new(),
        turn_cancel: None,
    };
    for cut in 1..=3 {
        let session = Session::restore(scope(), s.entries()[..cut].to_vec()).unwrap();
        let note = tasks.delivery(&ctx, &session, 8).unwrap();
        assert_eq!(note.is_some(), cut == 3);
    }
    let mut replaced = s.entries()[..3].to_vec();
    replaced[1].id = "other_anchor".into();
    let session = Session::restore(scope(), replaced).unwrap();
    assert!(tasks.delivery(&ctx, &session, 8).unwrap().is_none());
}

#[test]
fn only_one_claim_wins_and_recovery_requires_the_committed_anchor() {
    let (state, session) = fixture(6, 1, "new");
    let book = TaskBook::load(scope(), None).unwrap();
    book.edit(|b| {
        b.state = state;
        Ok(())
    })
    .unwrap();
    let gate = Barrier::new(2);
    let winners = std::thread::scope(|threads| {
        let jobs = [0, 1].map(|i| {
            threads.spawn({
                let book = &book;
                let gate = &gate;
                move || {
                    gate.wait();
                    let who = Caller {
                        anchor: MessageId(format!("claim{i}")),
                        ..caller(0)
                    };
                    book.edit(|b| {
                        Ok(b.state
                            .jobs
                            .values_mut()
                            .next()
                            .unwrap()
                            .payload(&who)
                            .get("result")
                            .map(|_| who))
                    })
                    .unwrap()
                }
            })
        });
        jobs.into_iter()
            .filter_map(|j| j.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(winners.len(), 1);
    let bytes = book
        .read(|b| Ok(serde_json::to_vec(&b.state).unwrap()))
        .unwrap();
    let winner = &winners[0];
    let row = book
        .edit(|b| Ok(b.state.jobs.values_mut().next().unwrap().payload(winner)))
        .unwrap();
    let receipt = AwaitReceipt::encode(vec![row], vec![], false).to_string();
    for (scenario, committed) in [
        ("launch_only", false),
        ("model_only", false),
        ("other_anchor", false),
        ("aborted", false),
        ("committed", true),
    ] {
        let mut entries = session.entries()[..3].to_vec();
        // Reuse the launch call ID in the same run. The await must have
        // both its own model anchor and its own committed, non-aborted result.
        if scenario != "launch_only" {
            let mut model = entries[1].clone();
            model.revision = 4;
            model.id = if scenario == "other_anchor" {
                "another".into()
            } else {
                winner.anchor.clone()
            };
            let Change::Model { message, .. } = &mut model.change else {
                unreachable!()
            };
            message.blocks = vec![
                Content::Call(Call {
                    id: winner.call.clone(),
                    name: "await_task".into(),
                    arguments: r#"{"task_ids":["task0"]}"#.into(),
                })
                .into(),
            ];
            entries.push(model);
        }
        if !matches!(scenario, "launch_only" | "model_only") {
            let aborted = scenario == "aborted";
            let mut result = entries[2].clone();
            result.revision = 5;
            result.id = "await_receipt".into();
            let Change::Results {
                message, outcomes, ..
            } = &mut result.change
            else {
                unreachable!()
            };
            message.blocks = vec![
                Content::Result(Output {
                    id: winner.call.clone(),
                    name: "await_task".into(),
                    body: receipt.clone(),
                    aborted,
                    media: vec![],
                })
                .into(),
            ];
            outcomes[0] = if aborted {
                Outcome::Interrupted
            } else {
                Outcome::Continue
            };
            entries.push(result);
        }
        let reopened = Session::restore(scope(), entries).unwrap();
        let mut state = State::restore(&scope(), &bytes).unwrap();
        state.recover(reopened.entries()).unwrap();
        let job = state.jobs.values().next().unwrap();
        assert_eq!(job.consumed, committed, "{scenario}");
        assert!(job.claim.is_none());
        let row = state.jobs.values_mut().next().unwrap().payload(winner);
        assert_eq!(row.get("result").is_none(), committed, "{scenario}");
    }
}

#[test]
fn delivery_matches_full_scan_on_reused_ids_rollbacks_and_branches() {
    let dir = tempfile::tempdir().unwrap();
    let tasks = Tasks::open(
        &Session::new(scope()).unwrap(),
        coding(&dir),
        Options::default(),
    )
    .unwrap();
    let mut seed = 0x763b_caa1_u64;
    let mut random = |bound| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) as usize % bound
    };
    for round in 0..128 {
        let mode = ["new", "ack", "imported", "summary", "fork"][round % 5];
        let (mut state, s) = fixture(32, 33, mode);
        let mut entries = s.entries().to_vec();
        for i in 0..33 {
            let job = state.jobs.get_mut(&TaskId(format!("task{i}"))).unwrap();
            match random(9) {
                // Give active jobs a deterministic, zero elapsed time in both projections.
                0 => {
                    job.view.finished_at = None;
                    job.view.status = "running".into();
                    job.view.started_at = u64::MAX - i;
                    job.result = None;
                }
                1 => job.view.output_expired = true,
                2 => job.consumed = true,
                3 => job.claim = Some(caller(i as usize)),
                4 => job.creator.anchor = "replaced".into(),
                5 => job.background = false,
                _ => (),
            }
            if let Some(saved) = job.saved.as_mut()
                && random(2) == 1
            {
                saved.ack = "done0".into();
                saved.reminded = "input".into();
            }
        }
        for e in &mut entries {
            match &mut e.change {
                Change::Model { context, .. } if random(3) == 0 => {
                    let ids = (0..random(9))
                        .map(|_| format!("task{}", random(37)))
                        .collect::<Vec<_>>();
                    context.push(ModelContext{source:if random(4)==0{"other"}else{"tuka_async_delivery"}.into(),
                        message:user_message("context"),metadata:json!({"tasks":ids,"terminal":ids,
                        "checkpoint":if random(2)==0{"checkpoint"}else{""},"reminded_tasks":ids,"reminded_input":"input"})});
                }
                Change::Results { message, .. } => {
                    for block in &mut message.blocks {
                        let Content::Result(o) = &mut block.content else {
                            unreachable!()
                        };
                        match random(11) {
                            0 => o.body = "{}".into(),
                            1 => o.body =
                                json!({"background":true,"task_id":format!("task{}",random(33))})
                                    .to_string(),
                            2 => {
                                o.body = json!({"background":"true","task_id":"task1"}).to_string()
                            }
                            _ => (),
                        }
                    }
                }
                _ => (),
            }
        }
        // Reuse a closed call ID and append a genuine explicit claim.
        let mut append = |id: &str, change: Change| {
            let revision = entries.len() as u64 + 1;
            entries.push(Entry {
                scope: scope(),
                revision,
                time_ms: revision,
                id: id.into(),
                run: "current".into(),
                change,
                inherited_from: None,
            });
        };
        append(
            "await",
            Change::Model {
                message: Message {
                    role: Role::Assistant,
                    blocks: vec![
                        Content::Call(Call {
                            id: "call0".into(),
                            name: "await_task".into(),
                            arguments: "{}".into(),
                        })
                        .into(),
                    ],
                },
                finish: Finish::Answer,
                context: vec![],
                usage: Usage::default(),
            },
        );
        let body = json!({"tasks":[{"task_id":format!("task{}",random(33)),"result":{"same":"body"}},{"task_id":"task0","already_delivered":true}]});
        append(
            "ack",
            Change::Results {
                message: Message {
                    role: Role::Tool,
                    blocks: vec![
                        Content::Result(Output {
                            id: "call0".into(),
                            name: "await_task".into(),
                            body: body.to_string(),
                            media: vec![],
                            aborted: false,
                        })
                        .into(),
                    ],
                },
                edits: vec![],
                outcomes: vec![Outcome::Continue],
            },
        );
        tasks
            .shared
            .edit(|b| {
                b.state = state;
                Ok(())
            })
            .unwrap();
        let end = entries.len();
        // Advance, roll back, then replace an event at the same revision.
        for len in [end - 2, end - 1, end, 3 + random(8), end] {
            if len == end {
                entries[end - 1].id = MessageId(format!("ack-{round}-{}", random(1000)));
            }
            let current = Session::restore(scope(), entries[..len].to_vec()).unwrap();
            let ctx = RunContext {
                scope: current.scope(),
                run: &current.last().unwrap().run,
                origin: Origin {
                    async_tasks: true,
                    ..Default::default()
                },
                cancel: &CancellationToken::new(),
                turn_cancel: None,
            };
            for limit in [1, 8] {
                let expected = tasks.reference_delivery(&ctx, &current, limit).unwrap();
                let actual = tasks.delivery(&ctx, &current, limit).unwrap();
                assert_eq!(
                    serde_json::to_value(expected).unwrap(),
                    serde_json::to_value(actual).unwrap(),
                    "{round} {mode} len={len} limit={limit}"
                );
            }
        }
    }
}

#[test]
fn unrelated_large_foreground_outputs_are_not_decoded_as_task_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let (mut state, history) = fixture(12, 17, "new");
    let tasks = Tasks::open(&history, coding(&dir), Options::default()).unwrap();
    state.jobs.retain(|id, _| id.0 == "task16");
    tasks
        .shared
        .edit(|b| {
            b.state = state;
            Ok(())
        })
        .unwrap();
    let mut entries = history.entries().to_vec();
    let Change::Model { message, .. } = &mut entries[1].change else {
        unreachable!()
    };
    for b in &mut message.blocks {
        let Content::Call(c) = &mut b.content else {
            unreachable!()
        };
        c.name = "shell".into();
    }
    let Change::Results { message, .. } = &mut entries[2].change else {
        unreachable!()
    };
    for b in &mut message.blocks {
        let Content::Result(o) = &mut b.content else {
            unreachable!()
        };
        o.name = "shell".into();
        o.body = json!({"exit_code":0,"stdout":"x".repeat(65536)}).to_string();
    }
    let s = Session::restore(scope(), entries).unwrap();
    SAMPLE.take();
    let note = delivery(&tasks, &s).unwrap().unwrap();
    let sample = SAMPLE.take();
    assert_eq!(sample.parsed, 1);
    assert_eq!(note.metadata["tasks"], json!(["task16"]));
}

#[test]
fn saved_tasks_keep_expiration_ack_and_private_details_separate() {
    use tuka_store::desktop::TaskHistory;
    let mut rows = TaskHistory::default();
    for (id, tool) in [
        ("shell", "shell"),
        ("child", "computer_agent"),
        ("lost", "browser_agent"),
    ] {
        rows.jobs.push(json!({
            "taskId":id,"sessionId":scope().session,"invocationId":"run","callId":id,"tool":tool,
            "status":"succeeded","revision":1,"startedAt":10,"finishedAt":if id=="lost"{0}else{42},
            "summary":"public","Anchor":"anchor","Receipt":"receipt","Background":true,"Origin":{"Remote":true},
            "Notices":[{"kind":"terminal","acked":id=="shell","ackEvent":"ack","id":"notice"}],
            "Saved":[{"Bytes":"YWI=","Total":9,"Head":1},{"Bytes":"/w==","Total":1,"Head":0}],
            "Export":{"summary":"for parent"},"uiResult":{"local":"only"},
            "stepRecords":[{"step":1}],"subagentSessionId":id
        }));
    }
    rows.children.push(json!({"subagent_session_id":"archived","tool":"coding_agent","parent_invocation_id":"run","parent_call_id":"call","status":"succeeded"}));
    let mut state = State::new(scope());
    assert!(state.adopt(rows).unwrap());
    let shell = &state.jobs[&"shell".into()];
    assert!(shell.remote && shell.consumed);
    assert_eq!(shell.result.as_ref().unwrap()["stdout"], "ba");
    assert_eq!(shell.binary[1].as_deref(), Some("/w=="));
    assert_eq!(shell.view.stdout_bytes, 9);
    let child = &state.jobs[&"child".into()];
    assert!(!child.consumed);
    assert_eq!(
        child.result.as_ref().unwrap(),
        &json!({"summary":"for parent"})
    );
    let detail = child.client_report.as_ref().unwrap();
    assert_eq!(detail["local"], "only");
    assert_eq!(detail["step_records"][0]["step"], 1);
    assert_eq!(detail["summary"], "public");
    let lost = &state.jobs[&"lost".into()];
    assert!(lost.view.output_expired && !lost.active() && lost.result.is_none());
    assert_eq!(lost.view.stop_reason, "daemon_restarted");
    assert!(state.children.contains_key(&TaskId("archived".into())));
    state
        .expire(&HashMap::from([(TaskId("child".into()), false)]))
        .unwrap();
    let saved = State::restore(&scope(), &serde_json::to_vec(&state).unwrap()).unwrap();
    let child = &saved.jobs[&TaskId("child".into())];
    assert!(child.view.output_expired && child.result.is_none() && child.client_report.is_none());
    let mut malformed = TaskHistory::default();
    malformed.jobs.push(
        json!({"taskId":"bad","sessionId":"s","invocationId":"run","callId":"id","tool":"shell",
        "status":"succeeded","revision":1,"startedAt":1,"finishedAt":42,
        "Saved":[{"Bytes":"YWI=","Total":1,"Head":3}]}),
    );
    assert_eq!(state.adopt(malformed), Err(Error::Storage));
}

#[tokio::test]
async fn transient_images_retry_until_the_model_event_commits_and_never_enter_history() {
    use tuka_runtime::{Agent, Generation, Route, Stop, Stream, Turn, message::Media};
    struct ModelProbe {
        route: Route,
        requests: Mutex<Vec<(usize, Vec<u8>)>>,
    }
    #[async_trait]
    impl Model for ModelProbe {
        fn route(&self) -> &Route {
            &self.route
        }
        async fn generate(&self, request: &Request<'_>, _: &mut Stream<'_>) -> Result<Generation> {
            let mut requests = self.requests.lock().unwrap();
            let images = request
                .messages()
                .flat_map(|m| &m.blocks)
                .filter_map(|b| match &b.content {
                    Content::Media(m) => Some(m.bytes[0]),
                    _ => None,
                })
                .collect();
            requests.push((request.context().len(), images));
            let mut reply = Generation::answer(vec![Content::Text("done".into()).into()]);
            match requests.len() {
                1 => return Err(Error::Transport),
                2 => reply.finish = Finish::Interrupted,
                _ => (),
            }
            Ok(reply)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let (state, original) = fixture(6, 1, "new");
    let tasks = Tasks::open(&original, coding(&dir), Options::default()).unwrap();
    tasks
        .shared
        .edit(|b| {
            b.state = state;
            b.keep_images(
                TaskId("task0".into()),
                (1..=3)
                    .map(|n| Selected {
                        header: format!("temporary fixture {n}"),
                        media: Media {
                            name: "shot".into(),
                            mime: "image/png".into(),
                            uri: String::new(),
                            processing: None,
                            bytes: vec![n],
                        },
                    })
                    .collect(),
            );
            Ok(())
        })
        .unwrap();
    let model = Arc::new(ModelProbe {
        route: provider().route().clone(),
        requests: Mutex::default(),
    });
    let mut config = tuka_runtime::Config::new("main", vec![]);
    config.retries = 0;
    let agent = Agent::new(config, model.clone(), Registry::default())
        .unwrap()
        .with_hook(Arc::new(tasks));
    let mut entries = original.entries().to_vec();
    for entry in &mut entries {
        if let Change::User {
            prefix,
            declarations,
            ..
        } = &mut entry.change
        {
            *prefix = agent.prefix().fingerprint().unwrap();
            *declarations = agent.prefix().declarations_hash().unwrap();
        }
    }
    let mut session = Session::restore(scope(), entries).unwrap();
    let policy = Permissions::default();
    let tip = session.last().unwrap().cursor();
    let failed = agent.run(&mut session, Turn::resume(&tip, &policy)).await;
    assert_eq!(failed.stop, Stop::Failed(Error::Transport));
    assert_eq!(session.last().unwrap().cursor(), tip);
    let interrupted = agent.run(&mut session, Turn::resume(&tip, &policy)).await;
    assert!(matches!(interrupted.stop, Stop::Failed(_)));
    assert!(
        matches!(&session.last().unwrap().change, Change::Model{context,finish:Finish::Interrupted,..} if context.is_empty())
    );
    for _ in 0..2 {
        let mut turn = Turn::new(user_message("continue"), &policy);
        turn.origin.async_tasks = true;
        assert_eq!(agent.run(&mut session, turn).await.stop, Stop::Complete);
    }
    assert_eq!(
        *model.requests.lock().unwrap(),
        [
            (1, vec![1, 2]),
            (1, vec![1, 2]),
            (1, vec![1, 2]),
            (0, vec![])
        ]
    );
    let raw = serde_json::to_string(session.entries()).unwrap();
    assert!(!raw.contains("temporary fixture"));
    assert!(!raw.contains("image/png"));
    assert_eq!(
        session
            .entries()
            .iter()
            .filter(|e| matches!(&e.change,Change::Model{context,..} if !context.is_empty()))
            .count(),
        1
    );
}
