use rusqlite::Connection;
use std::{fs, sync::Arc};
use tuka_store::{
    Key, Store,
    desktop::{Credentials, Database},
    queue::Queue,
};

#[test]
fn desktop_vault_preserves_original_tables_and_identity() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let sessions = dir.join("sessions");
    fs::create_dir(&sessions).unwrap();
    let path = sessions.join("tuka.db");
    let plain = Credentials::new(None, "", "").unwrap();
    let vault = Credentials::new(
        Some(Key::new([19; 32])),
        "0123456789abcdef0123456789abcdef",
        "external",
    )
    .unwrap();
    {
        let old = Connection::open(&path).unwrap();
        old.execute_batch(include_str!("../src/legacy.sql"))
            .unwrap();
        old.execute_batch(r#"PRAGMA user_version=42;
        CREATE TABLE projects (id TEXT PRIMARY KEY,user_id TEXT NOT NULL,name TEXT NOT NULL,roots TEXT NOT NULL,updated_at TEXT NOT NULL);
        INSERT INTO projects VALUES('fixture','local','Before','["/test"]','2026-12-18T00:00:00.123456789Z');"#).unwrap();
    }
    {
        let dispatcher = fs::File::create(sessions.join("tuka.db.runner.lock")).unwrap();
        dispatcher.try_lock().unwrap();
        assert!(Store::desktop(dir, &plain).is_err());
        dispatcher.unlock().unwrap();
        let db = Arc::new(Store::desktop(dir, &plain).unwrap());
        assert!(dispatcher.try_lock().is_err());
        assert!(Database::lock(dir).is_err());
        let q = Queue::new(db.clone(), "tuka", "local", "tuka_general_agent").unwrap();
        let p = q.project("fixture").unwrap().unwrap();
        assert_eq!(p.name, "Before");
        q.save_project(Some(&p.id), "After", p.roots).unwrap();
        db.save_settings(&[("synthetic", "quoted \" value")])
            .unwrap();
    }
    {
        let lock = Database::lock(dir).unwrap();
        lock.convert(&vault, true).unwrap();
        lock.verify(&vault).unwrap();
        let wrong = Credentials::new(
            Some(Key::new([18; 32])),
            "0123456789abcdef0123456789abcdef",
            "external",
        )
        .unwrap();
        assert!(lock.verify(&wrong).is_err());
        assert!(lock.convert(&wrong, false).is_err());
        assert!(lock.convert(&plain, false).is_err());
    }
    {
        let db = Arc::new(Store::desktop(dir, &vault).unwrap());
        assert_eq!(
            db.app_setting("synthetic").unwrap().as_deref(),
            Some("quoted \" value")
        );
        assert_eq!(
            Queue::new(db, "tuka", "local", "tuka_general_agent")
                .unwrap()
                .projects()
                .unwrap()[0]
                .name,
            "After"
        );
    }
    {
        let lock = Database::lock(dir).unwrap();
        lock.convert(&vault, false).unwrap();
        lock.verify(&plain).unwrap();
    }
    assert_eq!(Database::status(dir).unwrap().format, "plain");
    let old = Connection::open(&path).unwrap();
    assert_eq!(
        old.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .unwrap(),
        42
    );
    assert_eq!(old.query_row("SELECT name FROM projects WHERE id='fixture' AND user_id='local' AND typeof(roots)='text'",[],|r|r.get::<_,String>(0)).unwrap(),"After");
    assert!(!sessions.join("migration.json").exists());
    assert!(!sessions.join("tuka.db.pre-migration").exists());
}
#[test]
fn desktop_interrupted_switch_restores_the_previous_file() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let sessions = dir.join("sessions");
    let path = sessions.join("tuka.db");
    let c = Credentials::new(None, "", "").unwrap();
    let store = Store::desktop(dir, &c).unwrap();
    store.save_settings(&[("sample", "original")]).unwrap();
    drop(store);
    fs::rename(&path, sessions.join("tuka.db.pre-migration")).unwrap();
    fs::write(&path, b"unverified replacement").unwrap();
    fs::write(sessions.join("migration.json"),br#"{"phase":"validating","before":{"version":1,"format":"plain"},"after":{"version":1,"format":"sqlcipher4","databaseId":"1234567890abcdef1234567890abcdef","keyProvider":"external"}}"#).unwrap();
    let store = Store::desktop(dir, &c).unwrap();
    assert_eq!(
        store.app_setting("sample").unwrap().as_deref(),
        Some("original")
    );
    assert!(!sessions.join("migration.json").exists());
}
#[test]
fn saved_desktop_continues_and_rolls_back_through_the_public_tables() {
    use serde_json::json;
    use tuka_runtime::{
        message::{Content, Message, Role},
        *,
    };
    use tuka_store::queue::{Command, HistoryEdit, now_ms};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("sessions")).unwrap();
    let path = dir.join("sessions/tuka.db");
    let plain = Credentials::new(None, "", "").unwrap();
    let agent = "tuka_general_agent";
    let sid = "old";
    let route = Route {
        provider: "trusted".into(),
        model: "mock".into(),
        signed_parts: false,
    };
    {
        let old = Connection::open(&path).unwrap();
        old.execute_batch(include_str!("../src/legacy.sql"))
            .unwrap();
        old.execute_batch(r#"INSERT INTO sessions VALUES('tuka','local','old','{"title":"old title","modelProvider":"gateway","chatModelId":"mock","future":{"x":123},"_tukeWorkspaceContextV1":"frozen rules","_tukeCalendarContextV1":"old date"}','2026-03-05 09:33:00+00:00','2026-03-05 09:33:10+00:00');
        INSERT INTO events(id,app_name,user_id,session_id,invocation_id,author,timestamp,content,actions,usage_metadata) VALUES
        ('a','tuka','local','old','turn','user','2026-03-05 09:33:00+00:00','{"role":"user","parts":[{"text":"first"}]}','{}',NULL),
        ('b','tuka','local','old','turn','tuka_general_agent','2026-03-05 09:33:10+00:00','{"role":"model","parts":[{"text":"hello"}]}','{}','{"totalTokenCount":17}');"#).unwrap();
    }
    let metadata = json!({
        "tuka_async_ack":["n"],
        "tuka_async_delivery":{"task":"parent"},
        "tuka_run_input_v1":{"owner":"parent"},
        "future":{"keep":true}
    });
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE events SET custom_metadata=? WHERE id='b'",
            [metadata.to_string()],
        )
        .unwrap();
    let branch;
    {
        let db = Arc::new(Store::desktop(dir, &plain).unwrap());
        let q = Queue::new(db.clone(), "tuka", "local", agent).unwrap();
        q.bind_history(sid, "gateway", &route, "high").unwrap();
        use tuka_runtime::Documents;
        for (key, expected) in [
            ("workspace.saved", "frozen rules"),
            ("calendar.saved", "old date"),
        ] {
            let frozen = db.get(&q.scope(sid), key).unwrap().unwrap();
            assert_eq!(frozen.revision, 1);
            assert_eq!(frozen.body, expected.as_bytes());
        }
        let session = Session::open(q.scope(sid), db.clone()).unwrap();
        assert_eq!(session.history(&route).unwrap().len(), 2);
        assert!(
            matches!(&session.last().unwrap().change,Change::Saved(v) if v.usage.total==Some(17))
        );
        branch = q.fork(sid, Command::fresh("fork"), "side").unwrap().0;
        q.submit(sid,Command::fresh("submit"),json!({"message":"next","model":"gateway","chatModel":{"id":"new","thinkingLevel":"high"}})).unwrap();
        let flight = q.claim(sid).unwrap().unwrap();
        let mut entry = Entry {
            inherited_from: None,
            scope: q.scope(sid),
            id: "c".into(),
            revision: 3,
            time_ms: now_ms(),
            run: flight.run.clone(),
            change: Change::User {
                model: String::new(),
                message: user_message("next"),
                origin: Default::default(),
                snapshots: vec![],
                frozen: None,
                prefix: "p".into(),
                declarations: "d".into(),
            },
        };
        db.append(&entry.scope, &entry).unwrap();
        entry.revision = 4;
        entry.id = "d".into();
        entry.change = Change::Model {
            context: vec![],
            message: Message {
                role: Role::Assistant,
                blocks: vec![Content::Text("done".into()).into()],
            },
            finish: Finish::Answer,
            usage: Default::default(),
        };
        db.append(&entry.scope, &entry).unwrap();
        let current = Session::open(q.scope(sid), db.clone()).unwrap();
        q.finish(&current, &flight.run, &Stop::Complete).unwrap();
        q.rename(sid, "continued").unwrap();
        assert_eq!(current.history(&route).unwrap().len(), 4);
    }
    {
        let sql = Connection::open(&path).unwrap();
        assert_eq!(
            sql.query_row(
                "SELECT count(*) FROM events WHERE session_id='old'",
                [],
                |r| r.get::<_, u32>(0)
            )
            .unwrap(),
            4
        );
        assert_eq!(sql.query_row("SELECT json_extract(content,'$.parts[0].text') FROM events WHERE session_id='old' AND id='d'",[],|r|r.get::<_,String>(0)).unwrap(),"done");
        let state: serde_json::Value = serde_json::from_str(
            &sql.query_row("SELECT state FROM sessions WHERE id='old'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(state["future"]["x"], 123);
        assert_eq!(state["chatModelId"], "new");
        assert_eq!(state["title"], "continued");
    }
    {
        let db = Arc::new(Store::desktop(dir, &plain).unwrap());
        let q = Queue::new(db.clone(), "tuka", "local", agent).unwrap();
        let current = Session::open(q.scope(sid), db.clone()).unwrap();
        assert!(matches!(
            &current.last().unwrap().change,
            Change::Model { .. }
        ));
        assert_eq!(
            Session::open(q.scope(&branch), db)
                .unwrap()
                .history(&route)
                .unwrap()
                .len(),
            2
        );
        let mut cmd = Command::fresh("rollback");
        cmd.target_event_id = "c".into();
        cmd.expected_revision = q.lane(sid).unwrap().revision;
        q.edit_history(
            sid,
            &cmd,
            Some(HistoryEdit {
                stopped: None,
                session: &current,
                keep: 2,
                retirement: None,
                branches: vec![],
            }),
        )
        .unwrap();
        assert_eq!(q.session_model(sid).unwrap().model, "mock");
    }
    let sql = Connection::open(&path).unwrap();
    for (owner, expected) in [
        (sid, metadata),
        (branch.as_str(), json!({"future":{"keep":true}})),
    ] {
        let raw: String = sql
            .query_row(
                "SELECT custom_metadata FROM events WHERE id='b' AND session_id=?",
                [owner],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&raw).unwrap(),
            expected
        );
    }
    assert_eq!(
        sql.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        4
    );
    assert_eq!(
        sql.query_row(
            "SELECT count(*) FROM events WHERE id IN ('c','d')",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
}
#[test]
fn retired_desktop_log_is_removed_only_after_commit() {
    use std::io::Write;
    let temp = tempfile::tempdir().unwrap();
    let creds = Credentials::new(None, "", "").unwrap();
    let sid = "sessionA";
    let id = "9d74a70b-b46b-4ac7-a695-b451587c028c";
    {
        let store = Store::desktop(temp.path(), &creds).unwrap();
        let root = store.task_logs().unwrap();
        let (_, mut out) = root.start(sid, id).unwrap();
        out[0].write_all(b"retained").unwrap();
        assert!(root.start("..", id).is_err());
    }
    let db = Connection::open(temp.path().join("sessions/tuka.db")).unwrap();
    db.execute_batch("BEGIN;INSERT INTO tuka_log_gc VALUES('sessionA','9d74a70b-b46b-4ac7-a695-b451587c028c');ROLLBACK;").unwrap();
    drop(db);
    {
        let store = Store::desktop(temp.path(), &creds).unwrap();
        store.prune_task_logs().unwrap();
        assert_eq!(
            store
                .task_logs()
                .unwrap()
                .file(sid, id, false)
                .unwrap()
                .metadata()
                .unwrap()
                .len(),
            8
        );
    }
    let db = Connection::open(temp.path().join("sessions/tuka.db")).unwrap();
    db.execute("INSERT INTO tuka_log_gc VALUES(?,?)", [sid, id])
        .unwrap();
    drop(db);
    let store = Store::desktop(temp.path(), &creds).unwrap();
    store.prune_task_logs().unwrap();
    assert!(store.task_logs().unwrap().file(sid, id, false).is_err());
}
#[test]
fn reviewing_an_imported_queue_item_leaves_the_tail_paused_and_resumable() {
    use serde_json::json;
    use tuka_store::queue::Command;
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        let store = Store::desktop(dir.path(), &Credentials::new(None, "", "").unwrap()).unwrap();
        Queue::new(Arc::new(store), "tuka", "local", "tuka_general_agent").unwrap()
    };
    let queue = open();
    let head = queue
        .submit("", Command::fresh("submit"), json!({"message":"uncertain"}))
        .unwrap();
    let sid = &head.session_id;
    let tail = queue
        .submit(sid, Command::fresh("submit"), json!({"message":"later"}))
        .unwrap();
    drop(queue);
    {
        let db = Connection::open(dir.path().join("sessions/tuka.db")).unwrap();
        db.execute(
            "UPDATE tuka_run_items SET state='converting' WHERE item=?",
            [&head.item_id],
        )
        .unwrap();
        db.execute(
            "UPDATE tuka_run_sessions SET revision=revision+1 WHERE sid=?",
            [sid],
        )
        .unwrap();
    }
    let queue = open();
    let snapshot = queue
        .lane(sid)
        .unwrap()
        .snapshot(&queue, "boot", "instance", false);
    assert_eq!(snapshot["queue"][0]["state"], "needs_review");
    let mut drop_head = Command::fresh("resolve_review");
    drop_head.item_id = head.item_id;
    drop_head.item_version = snapshot["queue"][0]["itemVersion"].as_u64().unwrap();
    queue.act(sid, drop_head).unwrap();
    let lane = queue.lane(sid).unwrap();
    assert_eq!(lane.gate, "ready");
    assert!(!lane.pause.is_empty());
    assert!(queue.claim(sid).unwrap().is_none());
    let mut resume = Command::fresh("resume");
    resume.expected_revision = lane.revision;
    queue.act(sid, resume).unwrap();
    assert_eq!(queue.claim(sid).unwrap().unwrap().item_id(), tail.item_id);
}
#[test]
fn expired_remote_item_never_becomes_local() {
    use serde_json::json;
    use tuka_runtime::{Error, Session, Stop};
    use tuka_store::queue::Command;
    let dir = tempfile::tempdir().unwrap();
    let db =
        Arc::new(Store::desktop(dir.path(), &Credentials::new(None, "", "").unwrap()).unwrap());
    let local = Queue::new(db.clone(), "tuka", "local", "tuka_general_agent").unwrap();
    let first = local.clone().with_remote_lease([1; 16]);
    let another = local.clone().with_remote_lease([2; 16]);
    let r = first
        .submit("", Command::fresh("submit"), json!({"message":"original"}))
        .unwrap();
    let sid = &r.session_id;
    assert!(!local.session_ready(sid).unwrap());
    let mut cmd = Command::fresh("begin_edit");
    cmd.item_id = r.item_id;
    cmd.item_version = 1;
    assert!(matches!(local.act(sid, cmd.clone()), Err(Error::Denied)));
    assert!(matches!(another.act(sid, cmd.clone()), Err(Error::Denied)));
    let attempt = local.claim(sid).unwrap().unwrap();
    let session = Session::open(local.scope(sid), db).unwrap();
    local
        .finish_run(
            &session,
            &attempt.run,
            &Stop::Failed(Error::Denied),
            true,
            Some(&json!({"code":"permission_denied","message":"provider"})),
        )
        .unwrap();
    let lane = local.lane(sid).unwrap();
    let state = lane.snapshot(&another, "boot", "instance", false);
    assert_eq!(state["lastRunError"]["code"], "lease_expired");
    assert!(state["lastRunError"]["message"].is_null());
    let item = &state["queue"][0];
    assert_eq!(item["errorCode"], "lease_expired");
    assert_eq!(item["allowedActions"], json!(["remove", "take_over"]));
    cmd.item_version = item["itemVersion"].as_u64().unwrap();
    cmd.action = "take_over".into();
    assert!(matches!(local.act(sid, cmd.clone()), Err(Error::Denied)));
    another.act(sid, cmd).unwrap();
    let mut resume = Command::fresh("resume");
    resume.expected_revision = local.lane(sid).unwrap().revision;
    local.act(sid, resume).unwrap();
    let retry = local.claim(sid).unwrap().unwrap();
    assert_eq!(retry.remote_lease(), Some([2; 16]));
    assert!(retry.mcp_authority().is_none());
    assert_eq!(retry.input()["message"], "original");
}
#[test]
fn offline_public_edits_retire_indexes_without_losing_new_queued_messages() {
    use tuka_store::queue::Command;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("sessions")).unwrap();
    let path = dir.join("sessions/tuka.db");
    let plain = Credentials::new(None, "", "").unwrap();
    let open = || {
        Queue::new(
            Arc::new(Store::desktop(dir, &plain).unwrap()),
            "tuka",
            "local",
            "tuka_general_agent",
        )
        .unwrap()
    };
    {
        let sql = Connection::open(&path).unwrap();
        sql.execute_batch(include_str!("../src/legacy.sql"))
            .unwrap();
        sql.execute_batch(r#"
            INSERT INTO sessions VALUES('tuka','local','session','{"title":"initial","modelProvider":"local"}','2026-01-01 00:00:00+00:00','2026-01-01 00:00:00+00:00');
            INSERT INTO events(id,app_name,user_id,session_id,invocation_id,author,timestamp,content,actions)
            VALUES('a','tuka','local','session','turn','user','2026-01-01 00:00:00+00:00','{"role":"user","parts":[{"text":"hello"}]}','{}');
        "#).unwrap();
    }
    let pending;
    {
        let q = open();
        assert_eq!(q.title("session").unwrap(), "initial");
        pending = q
            .submit(
                "",
                Command::fresh("submit"),
                serde_json::json!({"message":"keep pending","model":"local"}),
            )
            .unwrap()
            .session_id;
    }
    {
        let sql = Connection::open(&path).unwrap();
        sql.execute(
            "UPDATE sessions SET state=json_set(state,'$.title','offline') WHERE id='session'",
            [],
        )
        .unwrap();
    }
    {
        let q = open();
        assert_eq!(q.title("session").unwrap(), "offline");
        assert!(
            !q.generated_title("session", "a", "initial", "stale")
                .unwrap()
        );
        assert_eq!(q.lane(&pending).unwrap().pending(), 1);
    }
    {
        let sql = Connection::open(&path).unwrap();
        sql.execute_batch("INSERT INTO tuka_run_sessions(app,user,sid,gate) VALUES('tuka','local','session','mutating') ON CONFLICT(app,user,sid) DO UPDATE SET gate='mutating'; DELETE FROM events WHERE session_id='session'; DELETE FROM sessions WHERE id='session';").unwrap();
    }
    {
        let q = open();
        assert!(q.lane("session").is_err());
        assert_eq!(q.lane(&pending).unwrap().pending(), 1);
        assert!(
            !q.generated_title("session", "a", "offline", "resurrected")
                .unwrap()
        );
    }
    let sql = Connection::open(&path).unwrap();
    assert_eq!(
        sql.query_row("SELECT count(*) FROM sessions", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        sql.query_row(
            "SELECT gate FROM tuka_run_sessions WHERE sid='session'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "deleted"
    );
}

#[test]
fn public_confirmation_requires_the_original_call_and_a_closed_batch() {
    use rusqlite::params;
    use serde_json::json;
    use tuka_runtime::{
        Change, Entry, Error, Finish, Journal, Recovery, ReplyKind, Route, Session, Stop,
        message::{Content, Message, Output, Role},
    };
    for case in ["accepted", "mismatch", "unfinished", "missing", "remote"] {
        let root = tempfile::tempdir().unwrap();
        let creds = Credentials::new(None, "", "").unwrap();
        drop(Store::desktop(root.path(), &creds).unwrap());
        let path = root.path().join("sessions/tuka.db");
        let agent = "tuka_general_agent";
        let route = Route {
            provider: "first".into(),
            model: "mock".into(),
            signed_parts: false,
        };
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(r#"INSERT INTO sessions VALUES('tuka','local','old','{"modelProvider":"gateway","chatModelId":"mock"}','2026-03-05 09:33:00+00:00','2026-03-05 09:33:10+00:00')"#).unwrap();
            let call = json!({"name":"ask_user","id":"ask","args":{"questions":[{"question":"Proceed?"}]}});
            let mut model = json!({"role":"model","parts":[{"functionCall":call}]});
            if case == "unfinished" {
                model["parts"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"functionCall":{"name":"shell","id":"unknown","args":{}}}));
            }
            let mut control = json!({"role":"model","parts":[{"functionCall":{"name":"adk_request_confirmation","id":"confirm","args":{"originalFunctionCall":call,"toolConfirmation":{"payload":{"requestId":"question"}}}}}]});
            if case == "mismatch" {
                control["parts"][0]["functionCall"]["args"]["originalFunctionCall"]["args"] =
                    json!({});
            }
            for (i, (event, author, body)) in [
                (
                    "input",
                    "user",
                    json!({"role":"user","parts":[{"text":"question"}]}),
                ),
                ("call", agent, model),
                ("control", agent, control),
            ]
            .into_iter()
            .enumerate()
            {
                db.execute("INSERT INTO events(id,app_name,user_id,session_id,invocation_id,author,timestamp,content,actions,long_running_tool_ids_json)
                    VALUES(?1,'tuka','local','old','turn',?2,?3,?4,'{}',?5)",
                    params![event,author,format!("2026-03-05 09:33:0{i}+00:00"),body.to_string(),if i==2 && case!="missing"{r#"["confirm"]"#}else{"[]"}]).unwrap();
            }
            let origin = json!({"Channel":"desktop","Plan":true,"Async":true,"LocalMCP":true,"Remote":case=="remote","AsyncLease":"malformed"});
            db.execute("INSERT INTO tuka_hitl_questions(app,user,sid,id,orig_event,call_id,inv,question,origin,answer,phase,confirm_id,confirm_event,ready,visible) VALUES('tuka','local','old','question','call','ask','turn','{}',?1,?2,'accepted','confirm','control',1,1)",
                params![origin.to_string(),r#"{"status":"dismissed"}"#]).unwrap();
        }
        {
            let db = Arc::new(Store::desktop(root.path(), &creds).unwrap());
            let q = Queue::new(db.clone(), "tuka", "local", agent)
                .unwrap()
                .with_mcp_authority(Some([19; 32]));
            q.bind_history("old", "gateway", &route, "high").unwrap();
            let lane = q.lane("old").unwrap();
            if !matches!(case, "accepted" | "remote") {
                assert_eq!(lane.gate, "needs_review", "case {case}");
                assert!(q.saved_answers().unwrap().is_empty());
                assert!(matches!(
                    q.claim_answer("old", "question"),
                    Err(Error::Conflict)
                ));
                continue;
            }
            assert_eq!(lane.question(), Some("question"));
            assert_eq!(q.saved_answers().unwrap().len(), 1);
            let scope = q.scope("old");
            let session = Session::open(scope.clone(), db.clone()).unwrap();
            let Recovery::Waiting(p) = session.recovery().unwrap() else {
                panic!("question not restored")
            };
            assert_eq!(p.calls.len(), 1);
            assert_eq!(p.cursor.target.0, "question");
            assert_eq!(p.calls[0].id.0, "ask");
            let origin = session.origin(&p.cursor.run).unwrap();
            assert!(origin.plan && origin.async_tasks);
            if case == "remote" {
                assert_eq!(origin.remote_lease, Some([0; 16]));
                assert!(origin.mcp_authority.is_none());
                continue;
            }
            assert_eq!(origin.mcp_authority, Some([19; 32]));
            assert!(matches!(
                q.claim_answer("old", "other"),
                Err(Error::Conflict)
            ));
            let flight = q.claim_answer("old", "question").unwrap();
            assert!(matches!(
                q.claim_answer("old", "question"),
                Err(Error::Conflict)
            ));
            let mut e = Entry {
                scope: scope.clone(),
                run: flight.run.clone(),
                revision: 4,
                inherited_from: None,
                id: "resolved".into(),
                time_ms: tuka_store::queue::now_ms(),
                change: Change::Resolved {
                    target: "question".into(),
                    kind_of_reply: ReplyKind::Answer,
                    message: Message {
                        role: Role::Tool,
                        blocks: vec![
                            Content::Result(Output {
                                id: "ask".into(),
                                name: "ask_user".into(),
                                body: r#"{"status":"dismissed"}"#.into(),
                                media: vec![],
                                aborted: false,
                            })
                            .into(),
                        ],
                    },
                },
            };
            db.append_after(&scope, &e, Some(&"control".into()))
                .unwrap();
            e.id = "done".into();
            e.revision += 1;
            e.change = Change::Model {
                message: Message {
                    role: Role::Assistant,
                    blocks: vec![Content::Text("done".into()).into()],
                },
                finish: Finish::Answer,
                usage: Default::default(),
                context: vec![],
            };
            db.append_after(&scope, &e, Some(&"resolved".into()))
                .unwrap();
            let saved = Session::open(scope, db.clone()).unwrap();
            q.finish(&saved, &flight.run, &Stop::Complete).unwrap();
        }
        let db = Arc::new(Store::desktop(root.path(), &creds).unwrap());
        let q = Queue::new(db.clone(), "tuka", "local", agent).unwrap();
        let current = Session::open(q.scope("old"), db).unwrap();
        assert!(q.saved_answers().unwrap().is_empty());
        assert!(matches!(current.recovery(), Ok(Recovery::Complete)));
        let history = current.history(&route).unwrap();
        assert_eq!(
            history
                .iter()
                .flat_map(|m| &m.blocks)
                .filter(|b| matches!(&b.content,Content::Result(o) if o.id.0=="ask" && !o.aborted))
                .count(),
            1
        );
        let public = Connection::open(&path).unwrap();
        let count:usize=public.query_row("SELECT count(*) FROM events WHERE json_extract(content,'$.parts[0].functionResponse.id')='confirm'",[],|r|r.get(0)).unwrap();
        assert_eq!(count, 1);
    }
}

#[test]
fn public_tasks_bind_to_owner_lineage_and_live_acknowledgements() {
    use rusqlite::params;
    use serde_json::{Value, json};
    let root = tempfile::tempdir().unwrap();
    let creds = Credentials::new(None, "", "").unwrap();
    drop(Store::desktop(root.path(), &creds).unwrap());
    let path = root.path().join("sessions/tuka.db");
    let children = [
        ("coding_agent", "tuka_coding_subagent", "local", true),
        ("computer_agent", "tuka_computer_subagent", "local", true),
        ("browser_agent", "tuka_browser_subagent", "local", true),
        ("computer_agent", "tuka_browser_subagent", "local", false),
        ("shell", "tuka_coding_subagent", "local", false),
        (
            "browser_agent",
            "tuka_browser_subagent",
            "someone_else",
            false,
        ),
    ];
    let child_id = |i: usize| format!("01234567-89ab-4def-8abc-{i:012}");
    let owner = r#"{"App":"tuka","User":"local","Session":"old","Agent":"main","Branch":"","IsolationScope":""}"#;
    {
        let sql = Connection::open(&path).unwrap();
        sql.execute_batch(r#"INSERT INTO sessions VALUES('tuka','local','old','{}','2026-03-05 09:33:00+00:00','2026-03-05 09:33:10+00:00');
        INSERT INTO events(id,app_name,user_id,session_id,invocation_id,author,timestamp,content,actions) VALUES
        ('user','tuka','local','old','turn','user','2026-03-05 09:33:00+00:00','{"role":"user","parts":[{"text":"work"}]}','{}'),
        ('batch','tuka','local','old','turn','main','2026-03-05 09:33:01+00:00','{"role":"model","parts":[{"functionCall":{"id":"a","name":"shell","args":{"command":"fixture"}}},{"functionCall":{"id":"b","name":"shell","args":{"command":"fixture"}}}]}','{}'),
        ('receipt','tuka','local','old','turn','main','2026-03-05 09:33:02+00:00','{"role":"tool","parts":[{"functionResponse":{"id":"a","name":"shell","response":{"task_id":"task-a","background":true}}}]}','{}'),
        ('answer','tuka','local','old','turn','main','2026-03-05 09:33:03+00:00','{"role":"model","parts":[{"text":"done"}]}','{}')"#).unwrap();
        for (i, (tool, app, user, _)) in children.iter().enumerate() {
            let id = child_id(i);
            let meta = json!({"subagent_run":{
                "parent_session_id":"old","parent_app_name":"tuka","parent_user_id":user,
                "parent_invocation_id":"turn","parent_call_id":format!("child-{i}"),
                "subagent_session_id":id,"tool":tool,"status":"running"
            }});
            sql.execute("INSERT INTO sessions VALUES(?1,'local',?2,?3,'2026-03-05 09:33:00+00:00','2026-03-05 09:33:10+00:00')",
                params![app, id, meta.to_string()]).unwrap();
        }
        for (id, call, lineage) in [
            ("task-a", "a", "user"),
            ("task-b", "b", "wrong"),
            ("task-c", "c", "user"),
        ] {
            let record = json!({"taskId":id,"sessionId":"old","tool":"shell","invocationId":"turn","callId":call,
                "status":"succeeded","revision":2,"startedAt":1,"finishedAt":2,
                "Origin":{"Remote":true},"Background":true,"Owner":serde_json::from_str::<Value>(owner).unwrap(),
                "Anchor":"batch","Lineage":lineage,"Receipt":"receipt","UserEvent":"user",
                "Notices":[{"id":"first","kind":"progress"},{"id":"terminal","kind":"terminal","acked":true,"delivery":"answer","ackEvent":"answer"}],
                "futureData":{"value":"v"},"Saved":[{"Total":8,"Bytes":"YWJj","Head":1},{"Bytes":null,"Total":0}]});
            sql.execute("INSERT INTO tuka_async_tasks(id,owner,anchor,call_id,finished,body) VALUES(?1,?2,'batch',?3,2,?4)",
                params![id,owner,call,serde_json::to_vec(&record).unwrap()]).unwrap();
        }
    }
    for valid in [true, false] {
        if !valid {
            let db = Connection::open(&path).unwrap();
            db.execute(
                "UPDATE events SET isolation_scope='other' WHERE id='answer'",
                [],
            )
            .unwrap();
        }
        let db = Arc::new(Store::desktop(root.path(), &creds).unwrap());
        let queue = Queue::new(db.clone(), "tuka", "local", "main").unwrap();
        let scope = queue.scope("old");
        for (i, (tool, _, _, linked)) in children.iter().enumerate() {
            let child = db.child_info(&scope, &child_id(i)).unwrap();
            assert_eq!(child.is_some(), *linked, "child {i}");
            if let Some(child) = child {
                assert_eq!(child["tool"], *tool);
                assert_eq!(child["status"], "interrupted");
                assert_eq!(child["stop_reason"], "daemon_restarted");
            }
        }
        assert_eq!(queue.task_owners().unwrap(), vec![scope.clone()]);
        let history = db.task_history(&scope).unwrap();
        assert_eq!(history.jobs.len(), 1);
        let task = history.tasks().next().unwrap();
        assert_eq!(task.view["futureData"]["value"], "v");
        assert!(task.background && task.remote);
        assert_eq!(
            (task.anchor, task.receipt, task.notice),
            ("batch", "receipt", "terminal")
        );
        assert_eq!(task.ack, if valid { "answer" } else { "" });
        assert_eq!(task.shell_output(false).unwrap(), (b"bca".to_vec(), 8));
        assert_eq!(task.shell_output(true).unwrap(), (vec![], 0));
        assert!(
            db.task_history(&tuka_runtime::Scope {
                user: "other".into(),
                ..scope
            })
            .unwrap()
            .jobs
            .is_empty()
        );
    }
}

#[test]
fn an_unconfirmed_channel_send_is_never_reissued_after_a_restart() {
    use serde_json::json;
    use tuka_runtime::{Error, Journal};
    use tuka_store::queue::channels::{Platform, Route};

    for platform in [Platform::Feishu, Platform::Weixin] {
        let root = tempfile::tempdir().unwrap();
        let open = || {
            let db = Arc::new(
                Store::desktop(root.path(), &Credentials::new(None, "", "").unwrap()).unwrap(),
            );
            let queue = Queue::new(db.clone(), "tuka", "local", "main").unwrap();
            (db, queue)
        };
        let first = Route {
            platform,
            account: "mock".into(),
            peer: "sender".into(),
            chat: "room".into(),
            chat_type: "p2p".into(),
            thread: "topic".into(),
            source_id: "one".into(),
            workspace_file: String::new(),
            file_digest: String::new(),
        };
        let second = Route {
            source_id: "two".into(),
            ..first.clone()
        };
        let input = json!({"message":"fixture"});
        let (sid, run) = {
            let (_db, queue) = open();
            let sid = queue
                .submit_channel("key", "", &first, input.clone())
                .unwrap()
                .unwrap()
                .session_id;
            let flight = queue.claim(&sid).unwrap().unwrap();
            assert!(flight.channel().unwrap().matches(&first));
            queue
                .submit_channel("key", &sid, &second, input.clone())
                .unwrap()
                .unwrap();
            queue.delivery(&flight.run, "room", 0, None).unwrap();
            queue
                .delivery(&flight.run, "room", 0, Some("sent"))
                .unwrap();
            // Crash after starting a second external part and before its ACK.
            queue.delivery(&flight.run, "room", 1, None).unwrap();
            (sid, flight.run)
        };
        for _ in 0..2 {
            let (db, queue) = open();
            queue.recover().unwrap();
            let lane = queue.lane(&sid).unwrap();
            assert_eq!(lane.last_error_code(), Some("delivery_unknown"));
            assert_eq!(lane.pending(), 1);
            assert_eq!(lane.pause, "restart");
            assert!(!lane.running() && !lane.dispatchable());
            assert!(queue.claim(&sid).unwrap().is_none());
            assert!(db.read(&queue.scope(&sid)).unwrap().is_empty());
            assert!(
                queue
                    .submit_channel("key", &sid, &first, input.clone())
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                queue.delivery_receipt(&run, "room", 0).unwrap().as_deref(),
                Some("sent")
            );
            assert_eq!(queue.delivery_receipt(&run, "room", 1).unwrap(), None);
            assert!(matches!(
                queue.delivery(&run, "room", 1, None),
                Err(Error::Unresolved)
            ));
            assert!(matches!(
                queue.delivery(&run, "room", 1, Some("late")),
                Err(Error::Unresolved)
            ));
        }
    }
}
