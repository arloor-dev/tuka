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
        old.execute_batch(r#"INSERT INTO sessions VALUES('tuka','local','old','{"title":"old title","modelProvider":"gateway","chatModelId":"mock","future":{"x":123}}','2026-03-05 09:33:00+00:00','2026-03-05 09:33:10+00:00');
        INSERT INTO events(id,app_name,user_id,session_id,invocation_id,author,timestamp,content,actions,usage_metadata) VALUES
        ('a','tuka','local','old','turn','user','2026-03-05 09:33:00+00:00','{"role":"user","parts":[{"text":"first"}]}','{}',NULL),
        ('b','tuka','local','old','turn','tuka_general_agent','2026-03-05 09:33:10+00:00','{"role":"model","parts":[{"text":"hello"}]}','{}','{"totalTokenCount":17}');"#).unwrap();
    }
    let branch;
    {
        let db = Arc::new(Store::desktop(dir, &plain).unwrap());
        let q = Queue::new(db.clone(), "tuka", "local", agent).unwrap();
        q.bind_history(sid, "gateway", &route, "high").unwrap();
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
