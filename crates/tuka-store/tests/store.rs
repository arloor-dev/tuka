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
    std::fs::write(path, b"changed").unwrap();
    assert!(store.media_bytes("tuka", "local", &prior).is_err())
}

#[test]
fn early_answer_survives_restart_at_results_barrier() {
    use serde_json::json;
    use tuka_runtime::message::{Call, Content, Message, Output, Role};
    use tuka_store::queue::{Command, EarlyQuestion, Queue};

    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(root.path().join("state"), None).unwrap());
    let queue = Queue::new(store.clone(), "app", "owner", "agent").unwrap();
    let sid = queue
        .submit("", Command::fresh("submit"), json!({"message":"test"}))
        .unwrap()
        .session_id;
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
    let slow = Call {
        id: "slow".into(),
        name: "shell".into(),
        arguments: "{}".into(),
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
            },
        )
        .unwrap();
    let reply = |call: &Call, body: &str| Output {
        id: call.id.clone(),
        name: call.name.clone(),
        body: body.into(),
        media: vec![],
        aborted: false,
    };
    let out = reply(&ask, r#"{"status":"dismissed"}"#);
    assert!(queue.accept_early(&sid, "q", &out).unwrap());
    assert!(!queue.accept_early(&sid, "q", &out).unwrap());
    assert_eq!(
        queue.accept_early(&sid, "q", &reply(&ask, "{}")),
        Err(Error::Conflict)
    );
    append(
        3,
        "results",
        Change::Results {
            edits: vec![],
            outcomes: vec![Outcome::Question, Outcome::Continue],
            message: Message {
                role: Role::Tool,
                blocks: vec![
                    Content::Result(reply(&ask, r#"{"status":"waiting_for_user"}"#)).into(),
                    Content::Result(reply(&slow, "{}")).into(),
                ],
            },
        },
    );
    drop(queue);
    drop(store);
    let store = Arc::new(Store::open(root.path().join("state"), None).unwrap());
    let queue = Queue::new(store.clone(), "app", "owner", "agent").unwrap();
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
