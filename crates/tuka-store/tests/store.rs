use std::sync::Arc;
use tuka_runtime::{message::RunId, *};
use tuka_store::{Key, Store};

fn scope() -> Scope {
    Scope {
        app: "app".into(),
        user: "owner".into(),
        session: "local".into(),
        agent: "agent".into(),
    }
}
#[test]
fn encrypted_append_reopen_scope_and_compare_exchange() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state");
    let key = Key::new([0x76; 32]);
    let store = Arc::new(Store::open(&path, Some(&key)).unwrap());
    assert!(matches!(
        Store::open(&path, Some(&key)),
        Err(Error::Conflict)
    ));
    let e = Entry {
        inherited_from: None,
        scope: scope(),
        id: "one".into(),
        revision: 1,
        time_ms: 42,
        run: RunId("run".into()),
        change: Change::User {
            model: String::new(),
            message: user_message("test value"),
            frozen: None,
            prefix: "p".into(),
            declarations: "d".into(),
            origin: Origin::default(),
            snapshots: vec![],
        },
    };
    store.append(&scope(), &e).unwrap();
    store.append(&scope(), &e).unwrap();
    let mut stale = e.clone();
    stale.id = "two".into();
    assert_eq!(store.append(&scope(), &stale), Err(Error::Conflict));
    store.put(&scope(), "fixture", 0, b"one").unwrap();
    assert_eq!(
        store.put(&scope(), "fixture", 0, b"two"),
        Err(Error::Conflict)
    );
    store.checkpoint().unwrap();
    drop(store);
    assert!(
        !std::fs::read(path.join("runtime-v1.sqlite3"))
            .unwrap()
            .starts_with(b"SQLite format")
    );
    assert!(Store::open(&path, None).is_err());
    let reopened = Arc::new(Store::open(&path, Some(&key)).unwrap());
    assert_eq!(
        reopened.get(&scope(), "fixture").unwrap().unwrap().body,
        b"one"
    );
    assert_eq!(reopened.scopes("app", "owner", "agent").unwrap(), [scope()]);
    assert_eq!(reopened.scopes("app", "another", "agent").unwrap(), []);
    let session = Session::open(scope(), reopened).unwrap();
    assert_eq!(session.revision(), 1);
    assert!(matches!(session.recovery().unwrap(), Recovery::Generate(_)));
}
#[test]
fn refuses_unrelated_datadir() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("other.db"), b"untouched").unwrap();
    assert!(matches!(Store::open(tmp.path(), None), Err(Error::Denied)));
    assert_eq!(tmp.path().read_dir().unwrap().count(), 1);
}
#[test]
fn independent_archive_keeps_receipts_and_rejects_stale_extension() {
    use tuka_runtime::message::{Block, Call, Content, Message, Output, Replay, Role};
    use tuka_store::legacy::{Archive, Binding};
    let route = Route {
        provider: "local.slot".into(),
        model: "mock".into(),
        signed_parts: false,
    };
    let binding = Binding {
        route: &route,
        backend: "openai",
        connection: "local",
        title: "offline",
        context: None,
    };
    let prefix = Prefix::default();
    let user = Change::User {
        model: String::new(),
        message: user_message("read"),
        snapshots: vec![],
        origin: Default::default(),
        frozen: None,
        prefix: prefix.fingerprint().unwrap(),
        declarations: prefix.declarations_hash().unwrap(),
    };
    let model = |blocks: Vec<Block>| Change::Model {
        context: vec![],
        message: Message {
            role: Role::Assistant,
            blocks,
        },
        usage: Usage {
            input: Some(7),
            ..Default::default()
        },
        finish: Finish::Answer,
    };
    let call = Content::Call(Call {
        id: "c".into(),
        name: "Read".into(),
        arguments: "{}".into(),
    });
    let results = Change::Results {
        edits: vec![],
        message: Message {
            role: Role::Tool,
            blocks: vec![
                Content::Result(Output {
                    id: "c".into(),
                    name: "Read".into(),
                    body: r#"{"read":true}"#.into(),
                    media: vec![],
                    aborted: false,
                })
                .into(),
            ],
        },
        outcomes: vec![Outcome::Continue],
    };
    let mut entries: Vec<_> = [
        user.clone(),
        model(vec![call.into()]),
        results,
        model(vec![Content::Text("done".into()).into()]),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, change)| Entry {
        inherited_from: None,
        scope: scope(),
        id: format!("e{i}").as_str().into(),
        revision: i as u64 + 1,
        time_ms: 10,
        run: "a".into(),
        change,
    })
    .collect();
    let session = Session::restore(scope(), entries.clone()).unwrap();
    let plain = Archive::from_session(&session, &binding).unwrap();
    let public = plain.restore_public(&prefix).unwrap();
    assert_eq!(
        public.history(&route).unwrap(),
        session.history(&route).unwrap()
    );
    let summary = |through| Change::Summary {
        idle: None,
        budget_before: None,
        budget_after: None,
        message: user_message(format!("summary {through}")),
        usage: Default::default(),
        through,
        event_count: through,
        live_head: None,
    };
    let private = Block {
        citations: vec![],
        content: Content::Private,
        replay: Some(Replay {
            provider: route.provider.clone(),
            version: 1,
            bytes: br#"{"type":"reasoning","encrypted_content":"private"}"#.to_vec(),
        }),
    };
    for (run, change) in [
        ("first", summary(4)),
        ("b", user.clone()),
        ("b", model(vec![Content::Text("next".into()).into()])),
        ("second", summary(7)),
        ("c", user),
        (
            "c",
            model(vec![private, Content::Text("answer".into()).into()]),
        ),
    ] {
        let revision = entries.len() as u64 + 1;
        entries.push(Entry {
            inherited_from: None,
            scope: scope(),
            id: format!("n{revision}").as_str().into(),
            revision,
            time_ms: 10,
            run: run.into(),
            change,
        });
    }
    let session = Session::restore(scope(), entries).unwrap();
    let archive = Archive::from_session(&session, &binding).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new.db");
    let key = Key::new([0x7a; 32]);
    archive.write_new(&path, Some(&key)).unwrap();
    assert_eq!(archive.write_new(&path, None), Err(Error::Conflict));
    let read = Archive::read_copy(&path, &scope(), Some(&key)).unwrap();
    let native = read.restore_native().unwrap();
    assert_eq!(
        native.history(&route).unwrap(),
        session.history(&route).unwrap()
    );
    let projected = read.project(&route, "", "").unwrap();
    assert_eq!(projected.len(), 3);
    assert_eq!(projected[0], user_message("summary 7"));
    assert_eq!(projected[2].blocks.len(), 1);
    let bound = read.project_bound(&binding, "", "").unwrap();
    // Legacy envelopes are JSON objects. Their keys can be re-ordered when
    // decoded, unlike the byte-for-byte lossless native extension above.
    let mut expected = session.history(&route).unwrap();
    let replay = expected[2].blocks[0].replay.as_mut().unwrap();
    let value: serde_json::Value = serde_json::from_slice(&replay.bytes).unwrap();
    replay.bytes = serde_json::to_vec(&value).unwrap();
    assert_eq!(bound, expected);
    assert!(matches!(
        read.project_bound(
            &Binding {
                backend: "wrong",
                ..binding
            },
            "",
            ""
        ),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        read.project_bound(
            &Binding {
                connection: "wrong",
                ..binding
            },
            "",
            ""
        ),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        read.restore_public(&prefix),
        Err(Error::Unsupported)
    ));
    let copy = dir.path().join("unencrypted-fixture.db");
    plain.write_new(&copy, None).unwrap();
    rusqlite::Connection::open(&copy)
        .unwrap()
        .execute("DELETE FROM events WHERE id IN ('e2','e3')", [])
        .unwrap();
    let changed = Archive::read_copy(&copy, &scope(), None).unwrap();
    assert!(matches!(changed.restore_native(), Err(Error::Conflict)));
    assert!(matches!(
        changed.restore_public(&prefix).unwrap().recovery().unwrap(),
        Recovery::Review(_)
    ));
}
#[test]
fn desktop_media_and_remote_cache_reopen() {
    use sha2::{Digest, Sha256};
    use tuka_store::{
        desktop::Credentials,
        media::{Object, RemoteImage},
    };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let credentials = Credentials::new(None, "", "").unwrap();
    let store = Store::desktop(dir, &credentials).unwrap();
    let data=b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\xff\xff\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3b";
    let sha = format!("{:x}", Sha256::digest(data));
    let obj = store
        .save_media(
            "tuka",
            "local",
            Object {
                mime: "image/gif".into(),
                name: "demo.gif".into(),
                width: 1,
                height: 1,
                ..Default::default()
            },
            data,
        )
        .unwrap();
    assert_eq!(obj.id, sha);
    let path = dir.join(format!("media/blobs/{}/{sha}", &sha[..2]));
    assert_eq!(std::fs::read(&path).unwrap(), data);
    let url = "https://fixture.invalid/history.gif";
    store
        .cache_image(
            url,
            &RemoteImage {
                mime: obj.mime.clone(),
                sha: sha.clone(),
                width: 1,
                height: 1,
                bucket: 0,
                stale: false,
                bytes: data.to_vec(),
            },
        )
        .unwrap();
    drop(store);
    let store = Store::desktop(dir, &credentials).unwrap();
    assert_eq!(store.cached_image(url, 320).unwrap().unwrap().bytes, data);
    assert_eq!(
        store.image_dimensions(&[url.to_owned()]).unwrap()[url]["width"],
        1
    );
    let prior = store.media_info("tuka", "local", &sha).unwrap();
    assert_eq!(store.media_bytes("tuka", "local", &prior).unwrap(), data);
    std::fs::remove_file(&path).unwrap();
    assert!(matches!(
        store.media_info("tuka", "local", &sha),
        Err(Error::MediaMissing)
    ));
    let restored = store
        .save_media("tuka", "local", prior.clone(), data)
        .unwrap();
    assert_eq!(store.media_bytes("tuka", "local", &restored).unwrap(), data);
    std::fs::write(path, b"changed").unwrap();
    assert!(store.media_bytes("tuka", "local", &prior).is_err())
}

fn parallel_question(
    store: &Arc<Store>,
    answer: bool,
    sibling: Outcome,
) -> (
    tuka_store::queue::Queue,
    tuka_store::queue::Receipt,
    tuka_runtime::message::Call,
    tuka_runtime::message::Output,
) {
    use serde_json::json;
    use tuka_runtime::message::{Call, Content, Message, Output, Role};
    use tuka_store::queue::{Command, EarlyQuestion, Queue};

    let queue = Queue::new(store.clone(), "tuka", "local", "tuka_general_agent").unwrap();
    let submission = queue
        .submit("", Command::fresh("submit"), json!({"message":"test"}))
        .unwrap();
    let sid = submission.session_id.clone();
    let scope = queue.scope(&sid);
    let flight = queue.claim(&sid).unwrap().unwrap();
    let append = |revision, id: &str, change| {
        store
            .append(
                &scope,
                &Entry {
                    scope: scope.clone(),
                    run: flight.run.clone(),
                    id: id.into(),
                    revision,
                    time_ms: 42,
                    inherited_from: None,
                    change,
                },
            )
            .unwrap();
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
    let ask = Call {
        id: "ask".into(),
        name: "ask_user".into(),
        arguments: json!({"questions":[{"question":"Continue?"}]}).to_string(),
    };
    let slow = if sibling == Outcome::Question {
        Call {
            id: "second".into(),
            ..ask.clone()
        }
    } else {
        Call {
            id: "slow".into(),
            name: "shell".into(),
            arguments: "{}".into(),
        }
    };
    append(
        2,
        "model",
        Change::Model {
            message: Message {
                role: Role::Assistant,
                blocks: vec![
                    Content::Call(ask.clone()).into(),
                    Content::Call(slow.clone()).into(),
                ],
            },
            context: vec![],
            usage: Default::default(),
            finish: Finish::Answer,
        },
    );
    queue
        .open_question(
            &sid,
            EarlyQuestion {
                run: flight.run.clone(),
                request: "q".into(),
                call: ask.clone(),
                created: 42,
                answer: None,
                closed: false,
            },
        )
        .unwrap();
    let reply = |call: &Call, body: &str| Output {
        id: call.id.clone(),
        name: call.name.clone(),
        body: body.into(),
        media: vec![],
        aborted: call.id == slow.id && sibling == Outcome::Interrupted,
    };
    let out = reply(&ask, r#"{"status":"dismissed"}"#);
    if answer {
        assert!(queue.accept_early(&sid, "q", &out).unwrap());
        assert!(!queue.accept_early(&sid, "q", &out).unwrap());
        assert_eq!(
            queue.accept_early(&sid, "q", &reply(&ask, "{}")),
            Err(Error::Conflict)
        );
    }
    append(
        3,
        "results",
        Change::Results {
            edits: vec![],
            outcomes: vec![Outcome::Question, sibling],
            message: Message {
                role: Role::Tool,
                blocks: vec![
                    Content::Result(reply(&ask, r#"{"status":"waiting_for_user"}"#)).into(),
                    Content::Result(reply(
                        &slow,
                        if sibling == Outcome::Question {
                            r#"{"status":"waiting_for_user"}"#
                        } else {
                            "{}"
                        },
                    ))
                    .into(),
                ],
            },
        },
    );
    (queue, submission, ask, out)
}

#[test]
fn early_answer_survives_restart_at_results_barrier() {
    use tuka_store::queue::Queue;
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(root.path().join("state"), None).unwrap());
    let (queue, submission, ask, out) = parallel_question(&store, true, Outcome::Continue);
    let sid = submission.session_id;
    let scope = queue.scope(&sid);
    drop(queue);
    drop(store);
    let store = Arc::new(Store::open(root.path().join("state"), None).unwrap());
    let queue = Queue::new(store.clone(), "tuka", "local", "tuka_general_agent").unwrap();
    assert_eq!(queue.recover().unwrap(), 1);
    let lane = queue.lane(&sid).unwrap();
    assert_eq!(lane.question(), Some("q"));
    assert!(lane.early.unwrap().answer == Some(out));
    let session = Session::open(scope, store).unwrap();
    assert!(
        matches!(session.recovery().unwrap(),Recovery::Waiting(p) if p.cursor.target.0=="q" && p.calls==[ask])
    );
    assert_eq!(session.revision(), 4);
}

#[test]
fn stopping_an_uncertain_tool_requires_review_even_after_recovery() {
    use tuka_store::{desktop::Credentials, queue::Command};

    for (desktop, restart) in [(false, false), (false, true), (true, false), (true, true)] {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(if desktop {
            Store::desktop(root.path(), &Credentials::new(None, "", "").unwrap()).unwrap()
        } else {
            Store::open(root.path().join("state"), None).unwrap()
        });
        let (q, submission, _, _) = parallel_question(&store, false, Outcome::Interrupted);
        let sid = &submission.session_id;
        let mut stop = Command::fresh("cancel_question");
        stop.target_question_id = "q".into();
        let (receipt, first) = q.reserve(sid, stop.clone()).unwrap();
        assert!(first);
        assert_eq!(receipt.state, "stopping");
        if restart {
            q.recover().unwrap();
        } else {
            let session = Session::open(q.scope(sid), store.clone()).unwrap();
            q.finish(
                &session,
                &RunId(receipt.run_id),
                &Stop::Failed(Error::Cancelled),
            )
            .unwrap();
        }
        let lane = q.lane(sid).unwrap();
        assert_eq!(lane.gate, "needs_review");
        assert!(!lane.last_cancelled());
        assert!(!lane.running());
        assert!(lane.pending_question().is_none());
        assert_eq!(
            q.lookup(&receipt.operation_id).unwrap().unwrap().state,
            "needs_review"
        );
        let (replay, first) = q.reserve(sid, stop).unwrap();
        assert!(!first);
        assert_eq!(replay.state, "needs_review");
        assert!(q.claim(sid).unwrap().is_none());
        let original = || q.lookup(&submission.operation_id).unwrap().unwrap().state;
        assert_eq!(original(), "needs_review");
        let mut session = Session::open(q.scope(sid), store.clone()).unwrap();
        let Recovery::Review(review) = session.recovery().unwrap() else {
            panic!()
        };
        let cursor = review.cursor.clone();
        let call = &review.calls[0];
        let verified = tuka_runtime::message::Output {
            id: call.id.clone(),
            name: call.name.clone(),
            body: r#"{"status":"stopped"}"#.into(),
            aborted: false,
            media: vec![],
        };
        session.reconcile(&cursor, vec![verified]).unwrap();
        let Recovery::Waiting(wait) = session.recovery().unwrap() else {
            panic!()
        };
        let cursor = wait.cursor.clone();
        assert_ne!(cursor.target.0, "q");
        assert_eq!(original(), "waiting_for_user");
        session.cancel_question(&cursor).unwrap();
        assert_eq!(original(), "cancelled");
        assert_eq!(
            q.lookup(&receipt.operation_id).unwrap().unwrap().state,
            "needs_review"
        );
    }
}

#[test]
fn cancelling_a_parked_question_settles_both_receipts_despite_concurrent_queue_changes() {
    use tuka_store::{desktop::Credentials, queue::Command};
    for desktop in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(if desktop {
            Store::desktop(root.path(), &Credentials::new(None, "", "").unwrap()).unwrap()
        } else {
            Store::open(root.path().join("state"), None).unwrap()
        });
        let (queue, submission, _, answer) = parallel_question(&store, false, Outcome::Continue);
        assert!(queue.busy_for_restart().unwrap());
        let sid = &submission.session_id;
        let mut session = Session::open(queue.scope(sid), store.clone()).unwrap();
        session.record_question("q".into()).unwrap();
        let Recovery::Waiting(pending) = session.recovery().unwrap() else {
            panic!()
        };
        let cursor = pending.cursor.clone();
        queue.close_question(sid, pending).unwrap();
        assert_eq!(queue.lane(sid).unwrap().pending_question(), Some("q"));
        assert_eq!(queue.accept_early(sid, "q", &answer), Err(Error::Conflict));
        queue.finish(&session, &cursor.run, &Stop::Waiting).unwrap();
        let original = || queue.lookup(&submission.operation_id).unwrap().unwrap();
        assert_eq!(original().state, "waiting_for_user");
        assert!(queue.busy_for_restart().unwrap());
        let mut cancel = Command::fresh("cancel_question");
        cancel.target_question_id = "q".into();
        let (receipt, fresh) = queue.reserve(sid, cancel.clone()).unwrap();
        assert!(fresh);
        assert!(matches!(queue.claim_answer(sid, "q"), Err(Error::Conflict)));
        let later = queue
            .submit(
                sid,
                Command::fresh("submit"),
                serde_json::json!({"message":"later"}),
            )
            .unwrap();
        session.cancel_question(&cursor).unwrap();
        // A dropped HTTP connection or a restart after the journal commit
        // cannot leave either operation in a transitional state.
        assert_eq!(
            queue.lookup(&receipt.operation_id).unwrap().unwrap().state,
            "cancelled"
        );
        assert_eq!(queue.settle(&receipt, true).unwrap().state, "cancelled");
        let (again, fresh) = queue.reserve(sid, cancel).unwrap();
        assert!(!fresh);
        assert_eq!(again.state, "cancelled");
        assert_eq!(original().state, "cancelled");
        let lane = queue.lane(sid).unwrap();
        assert_eq!(lane.pause, "stopped");
        assert!(!queue.busy_for_restart().unwrap());
        let mut resume = Command::fresh("resume");
        resume.expected_revision = lane.revision;
        queue.act(sid, resume).unwrap();
        assert_eq!(queue.claim(sid).unwrap().unwrap().item_id(), later.item_id);
        assert_eq!(original().state, "cancelled");
    }
}

#[test]
fn cancelling_second_question_after_reopen_closes_the_original_submission() {
    use tuka_runtime::message::{Content, Message, Role};
    use tuka_store::{desktop::Credentials, queue::Queue};
    let root = tempfile::tempdir().unwrap();
    let open =
        || Arc::new(Store::desktop(root.path(), &Credentials::new(None, "", "").unwrap()).unwrap());
    let submission = {
        let store = open();
        let (q, submission, _, reply) = parallel_question(&store, false, Outcome::Question);
        let sid = &submission.session_id;
        let mut session = Session::open(q.scope(sid), store.clone()).unwrap();
        session.record_question("q".into()).unwrap();
        let run = session.last().unwrap().run.clone();
        q.finish(&session, &run, &Stop::Waiting).unwrap();
        q.claim_answer(sid, "q").unwrap();
        store
            .append(
                session.scope(),
                &Entry {
                    scope: session.scope().clone(),
                    revision: session.revision() + 1,
                    run: run.clone(),
                    id: "next".into(),
                    time_ms: tuka_store::queue::now_ms(),
                    inherited_from: None,
                    change: Change::Resolved {
                        target: "q".into(),
                        kind_of_reply: ReplyKind::Answer,
                        message: Message {
                            role: Role::Tool,
                            blocks: vec![Content::Result(reply).into()],
                        },
                    },
                },
            )
            .unwrap();
        let session = Session::open(q.scope(sid), store).unwrap();
        q.finish(&session, &run, &Stop::Waiting).unwrap();
        submission
    };
    let store = open();
    let q = Queue::new(store.clone(), "tuka", "local", "tuka_general_agent").unwrap();
    q.recover().unwrap();
    let mut session = Session::open(q.scope(&submission.session_id), store).unwrap();
    let Recovery::Waiting(p) = session.recovery().unwrap() else {
        panic!()
    };
    assert_eq!(p.calls[0].id.0, "second");
    let cursor = p.cursor.clone();
    session.cancel_question(&cursor).unwrap();
    assert_eq!(
        q.lookup(&submission.operation_id).unwrap().unwrap().state,
        "cancelled"
    );
    assert!(q.lane(&submission.session_id).unwrap().idle_ready());
}

#[test]
fn pending_items_and_empty_queues_across_both_stores() {
    use serde_json::json;
    use tuka_store::{
        desktop::Credentials,
        queue::{Command, Queue, catalog::Query},
    };
    for desktop in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(if desktop {
            Store::desktop(root.path(), &Credentials::new(None, "", "").unwrap()).unwrap()
        } else {
            Store::open(root.path().join("state"), None).unwrap()
        });
        let q = Queue::new(store.clone(), "tuka", "local", "tuka_general_agent").unwrap();
        let send = |id: &str| {
            q.submit(id, Command::fresh("submit"), json!({"message":"draft"}))
                .unwrap()
        };
        let first = send("");
        let sid = &first.session_id;
        let act = |action: &str, id: &str, version: u64| {
            let mut cmd = Command::fresh(action);
            cmd.item_id = id.into();
            cmd.item_version = version;
            cmd.expected_revision = q.lane(sid).unwrap().revision;
            q.act(sid, cmd).unwrap()
        };
        let list = || {
            q.list(Query {
                limit: 10,
                ..Default::default()
            })
            .unwrap()
        };
        assert!(
            list().is_empty(),
            "an allocation should not create a blank history row"
        );
        act("pause", "", 0);
        let second = send(sid);
        act("remove", &first.item_id, 1);
        assert_eq!(
            q.lookup(&first.operation_id).unwrap().unwrap().state,
            "cancelled"
        );
        assert!(q.claim(sid).unwrap().is_none());
        act("remove", &second.item_id, 1);
        assert!(q.lane(sid).unwrap().pause.is_empty());
        let third = send(sid);
        let flight = q.claim(sid).unwrap().unwrap();
        let session = Session::open(q.scope(sid), store.clone()).unwrap();
        q.finish(&session, &flight.run, &Stop::Failed(Error::Unsupported))
            .unwrap();
        assert_eq!(
            q.lookup(&third.operation_id).unwrap().unwrap().state,
            "blocked"
        );
        assert!(list().is_empty());
        let state = || q.lane(sid).unwrap().snapshot(&q, "boot", "instance", false);
        assert_eq!(state()["lastRunError"]["runId"], flight.run.0);
        let item = &state()["queue"][0];
        act(
            "retry_blocked",
            &third.item_id,
            item["itemVersion"].as_u64().unwrap(),
        );
        assert!(q.claim(sid).unwrap().is_none());
        let item = &state()["queue"][0];
        act(
            "send_now",
            &third.item_id,
            item["itemVersion"].as_u64().unwrap(),
        );
        let retry = q.claim(sid).unwrap().unwrap();
        assert_ne!(retry.run, flight.run);
        assert_eq!(state()["active"]["itemId"], third.item_id);
        assert!(state()["active"]["committedEventId"].is_null());
        assert!(state()["lastRunError"].is_null());
        assert!(q.lane(sid).unwrap().pause.is_empty());
        q.finish(&session, &retry.run, &Stop::Failed(Error::Cancelled))
            .unwrap();
        assert_eq!(
            q.lookup(&third.operation_id).unwrap().unwrap().state,
            "cancelled"
        );
        assert!(state()["pauseReason"].is_null());
        assert!(list().is_empty());
        let fourth = send(sid);
        let fourth_run = q.claim(sid).unwrap().unwrap();
        assert_eq!(fourth_run.item_id(), fourth.item_id);
        let mut stop = Command::fresh("stop");
        stop.target_run_id = fourth_run.run.0;
        assert_eq!(q.act(sid, stop.clone()).unwrap().state, "stopping");
        q.recover().unwrap();
        assert_eq!(q.act(sid, stop).unwrap().state, "cancelled");
        assert_eq!(
            q.lookup(&fourth.operation_id).unwrap().unwrap().state,
            "cancelled"
        );
        assert!(state()["pauseReason"].is_null());
        assert!(!q.lane(sid).unwrap().running());
        assert!(q.claim(sid).unwrap().is_none());
    }
}

#[test]
fn live_rollback_accepts_question_cleanup_but_not_concurrent_submissions() {
    use serde_json::json;
    use tuka_store::queue::{Command, HistoryEdit};

    for concurrent in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(root.path().join("state"), None).unwrap());
        let (q, submission, _, _) = parallel_question(&store, false, Outcome::Continue);
        let sid = &submission.session_id;
        let mut session = Session::open(q.scope(sid), store).unwrap();
        session.record_question("q".into()).unwrap();
        let Recovery::Waiting(p) = session.recovery().unwrap() else {
            panic!()
        };
        let mut cmd = Command::fresh("rollback");
        cmd.expected_revision = q.lane(sid).unwrap().revision;
        cmd.target_event_id = "input".into();
        let stop = q.stop_for_rollback(sid, &cmd).unwrap();
        assert_eq!(stop.run(), &p.cursor.run);
        if concurrent {
            q.submit(
                sid,
                Command::fresh("submit"),
                json!({"message":"not observed"}),
            )
            .unwrap();
        }
        q.finish(&session, &p.cursor.run, &Stop::Waiting).unwrap();
        let cursor = p.cursor.clone();
        session.cancel_question(&cursor).unwrap();
        let result = q.edit_history(
            sid,
            &cmd,
            Some(HistoryEdit {
                stopped: Some(stop),
                session: &session,
                keep: 0,
                retirement: None,
                branches: vec![],
            }),
        );
        let lane = q.lane(sid).unwrap();
        if concurrent {
            assert!(matches!(result, Err(Error::Conflict)));
            assert_eq!(lane.epoch, 0);
            assert_eq!(lane.pending(), 1);
            assert!(!lane.dispatchable());
        } else {
            assert_eq!(result.unwrap().state, "rolled_back");
            assert_eq!(lane.epoch, 1);
        }
    }
}

#[test]
fn rollback_invalidates_removed_submission_receipts_and_keeps_the_session() {
    use serde_json::json;
    use tuka_store::{
        desktop::Credentials,
        queue::{Command, HistoryEdit},
    };
    for desktop in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(if desktop {
            Store::desktop(root.path(), &Credentials::new(None, "", "").unwrap()).unwrap()
        } else {
            Store::open(root.path().join("state"), None).unwrap()
        });
        let (q, submission, _, _) = parallel_question(&store, false, Outcome::Continue);
        let sid = &submission.session_id;
        let mut session = Session::open(q.scope(sid), store).unwrap();
        session.record_question("q".into()).unwrap();
        let Recovery::Waiting(p) = session.recovery().unwrap() else {
            panic!()
        };
        q.finish(&session, &p.cursor.run, &Stop::Waiting).unwrap();
        let later = q
            .submit(sid, Command::fresh("submit"), json!({"message":"later"}))
            .unwrap();
        let mut rollback = Command::fresh("rollback");
        rollback.target_event_id = "input".into();
        rollback.expected_revision = q.lane(sid).unwrap().revision;
        q.edit_history(
            sid,
            &rollback,
            Some(HistoryEdit {
                stopped: None,
                session: &session,
                keep: 0,
                retirement: None,
                branches: vec![],
            }),
        )
        .unwrap();
        for receipt in [submission.clone(), later] {
            assert_eq!(
                q.lookup(&receipt.operation_id).unwrap().unwrap().state,
                "rolled_back"
            );
        }
        assert!(q.session_ready(sid).unwrap());
        let lane = q.lane(sid).unwrap();
        assert!(lane.idle_ready());
        assert_eq!(lane.epoch, 1);
    }
}

#[test]
fn review_is_bound_to_the_committed_predecessor_and_owner() {
    use tuka_runtime::message::{Content, Message, Output, Role};
    use tuka_store::desktop::Credentials;
    for desktop in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(if desktop {
            Store::desktop(tmp.path(), &Credentials::new(None, "", "").unwrap()).unwrap()
        } else {
            Store::open(tmp.path().join("db"), None).unwrap()
        });
        let (q, receipt, _, _) = parallel_question(&store, false, Outcome::Interrupted);
        let sid = &receipt.session_id;
        let scope = q.scope(sid);
        q.recover().unwrap();
        let lane = q.lane(sid).unwrap();
        let entries = store.read(&scope).unwrap();
        assert_eq!(lane.gate, "needs_review");
        let mut review = Entry {
            revision: 4,
            id: "verified".into(),
            change: Change::Resolved {
                target: "old-branch".into(),
                kind_of_reply: ReplyKind::Review,
                message: Message {
                    role: Role::Tool,
                    blocks: vec![
                        Content::Result(Output {
                            id: "slow".into(),
                            name: "shell".into(),
                            body: "{}".into(),
                            media: vec![],
                            aborted: false,
                        })
                        .into(),
                    ],
                },
            },
            ..entries[2].clone()
        };
        // Direct Journal append reaches the transactional queue check.
        assert_eq!(store.append(&scope, &review), Err(Error::Conflict));
        assert_eq!(store.read(&scope).unwrap().len(), 3);
        assert_eq!(q.lane(sid).unwrap().revision, lane.revision);
        let Change::Resolved { target, .. } = &mut review.change else {
            unreachable!()
        };
        *target = entries[2].id.clone();
        assert_eq!(
            store.append_after(&scope, &review, Some(&"old-branch".into())),
            Err(Error::Conflict)
        );
        for _ in 0..2 {
            store
                .append_after(&scope, &review, Some(&entries[2].id))
                .unwrap();
        }
        assert_eq!(q.lane(sid).unwrap().question(), Some("verified"));
        assert_eq!(store.read(&scope).unwrap().len(), 4);
        let other = Scope {
            user: "another".into(),
            ..scope
        };
        assert!(store.read(&other).unwrap().is_empty());
    }
}
