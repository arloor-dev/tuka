//! The only SQLite host for Attached tasks is this disposable fault fixture.
//! It uses a real WAL, no timer polling and no user database or command.
use super::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write as _},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};
use tuka_harness::{Engine, state::*};

const CUT: &str = "TUKA_TEST_JOIN_CUT";
const OWNER: &str = "app/user-one/sid";

fn barrier(step: &str) {
    if std::env::var(CUT).as_deref() == Ok(step) {
        println!("REACHED {step}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
}

fn load(db: &Connection, owner: &str) -> Option<(u64, Group)> {
    let row: Option<(i64, Vec<u8>)> = db
        .query_row(
            "SELECT rev, snapshot FROM groups WHERE owner=? AND gid='group' AND epoch=1",
            [owner],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap();
    row.map(|(rev, bytes)| {
        (
            u64::try_from(rev).unwrap(),
            Group::restore_authorized(&bytes, &"group".into(), &"parent".into(), 1, &grant())
                .unwrap(),
        )
    })
}

fn save(db: &Connection, rev: u64, group: &Group) -> usize {
    db.execute("UPDATE groups SET rev=rev+1,snapshot=? WHERE owner=? AND gid='group' AND epoch=1 AND rev=?",
        params![group.snapshot().unwrap(), OWNER, i64::try_from(rev).unwrap()]).unwrap()
}

fn phase(db: &Connection) -> Option<String> {
    db.query_row("SELECT phase FROM segments WHERE owner=? AND parent='parent' AND epoch=1 AND jid='wait' AND generation=1",
        [OWNER], |r| r.get(0)).optional().unwrap()
}

// The external result notification is durable before the inbox update.
// It is safe to redeliver the notification, never the operation.
fn drive(dir: &Path, db: &mut Connection) {
    let (mut rev, mut group) = load(db, OWNER).unwrap();
    assert!(load(db, "app/user-two/sid").is_none());
    if group.can_downgrade() {
        assert_eq!(phase(db).as_deref(), Some("ack"));
        return;
    }
    assert!(!group.can_finish()); // ordinary FIFO remains fenced
    if group
        .deliver(&"a".into(), receipt("a", Status::Succeeded))
        .unwrap()
    {
        let tx = db.transaction().unwrap();
        assert_eq!(save(&tx, rev, &group), 1);
        barrier("uncommitted");
        tx.commit().unwrap();
        rev += 1;
        barrier("result");
    }
    if group.claim(1).unwrap().is_some() {
        assert_eq!(save(db, rev, &group), 1);
        assert_eq!(save(db, rev, &group), 0);
        rev += 1;
        barrier("claim");
    }
    let (join, delivered) = group.pending_claim().unwrap();
    assert_eq!(delivered, join.members);
    let input: Vec<_> = delivered
        .iter()
        .map(|id| group.result(id).unwrap())
        .collect();
    assert_eq!(
        input,
        [&MessageId::from("a-result"), &MessageId::from("b-result")]
    );
    let bytes = serde_json::to_vec(&input).unwrap();
    db.execute(
        "INSERT OR IGNORE INTO segments VALUES(?,'parent',1,?,?,?,'ready',NULL)",
        params![
            OWNER,
            join.id.0,
            i64::try_from(join.generation).unwrap(),
            bytes
        ],
    )
    .unwrap();
    let stored: Vec<u8> = db
        .query_row("SELECT input FROM segments WHERE owner=?", [OWNER], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stored, bytes);
    barrier("input");
    match phase(db).unwrap().as_str() {
        "ready" => {
            assert_eq!(
                db.execute(
                    "UPDATE segments SET phase='executing' WHERE owner=? AND phase='ready'",
                    [OWNER]
                )
                .unwrap(),
                1
            );
            let mut engine = Engine::new("parent".into(), 1, rev, 1).unwrap();
            let start = engine
                .advance(&engine.ticket().clone(), Input::Start)
                .unwrap();
            assert_eq!(start.action, Action::Generate);
            let mut calls = OpenOptions::new()
                .append(true)
                .create(true)
                .open(dir.join("calls"))
                .unwrap();
            calls.write_all(b"1").unwrap();
            calls.sync_all().unwrap();
            barrier("unknown");
            let output = engine
                .advance(
                    &start.ticket,
                    Input::Model {
                        completion: Completion::default(),
                    },
                )
                .unwrap();
            assert_eq!(
                output.action,
                Action::Persist {
                    write: Write::Model
                }
            );
            assert_eq!(db.execute("UPDATE segments SET phase='output',output='answer' WHERE owner=? AND phase='executing'",[OWNER]).unwrap(),1);
            barrier("output");
            assert_eq!(
                engine
                    .advance(&output.ticket, Input::Committed { revision: rev + 1 })
                    .unwrap()
                    .action,
                Action::Finished
            );
        }
        "executing" => {
            assert_eq!(
                db.execute(
                    "UPDATE segments SET phase='review' WHERE owner=? AND phase='executing'",
                    [OWNER]
                )
                .unwrap(),
                1
            );
            return;
        }
        "review" => return,
        "output" => (),
        other => panic!("unexpected segment phase {other}"),
    }
    let tx = db.transaction().unwrap();
    assert_eq!(
        tx.execute(
            "UPDATE segments SET phase='ack' WHERE owner=? AND phase='output' AND output='answer'",
            [OWNER]
        )
        .unwrap(),
        1
    );
    group.ack(1).unwrap();
    assert_eq!(save(&tx, rev, &group), 1);
    barrier("ack_rollback");
    tx.commit().unwrap();
    barrier("ack");
}

#[test]
fn join_crash() {
    if let Ok(step) = std::env::var(CUT) {
        let dir = std::env::current_dir().unwrap();
        assert_eq!(fs::read_to_string(dir.join(".synthetic")).unwrap(), step);
        let mut db = Connection::open(dir.join("wal.db")).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
          CREATE TABLE groups(owner, gid, epoch, rev, snapshot, PRIMARY KEY(owner,gid,epoch));
          CREATE TABLE segments(owner, parent, epoch, jid, generation, input, phase, output,
             PRIMARY KEY(owner,parent,epoch,jid,generation));",
        )
        .unwrap();
        let mut g = running();
        send(&mut g, "b", Status::Succeeded);
        assert_eq!(join(&mut g, Policy::All), 1);
        assert!(g.claim(1).unwrap().is_none());
        db.execute(
            "INSERT INTO groups VALUES(?,'group',1,0,?)",
            params![OWNER, g.snapshot().unwrap()],
        )
        .unwrap();
        drive(&dir, &mut db);
        panic!("did not reach barrier");
    }
    for step in [
        "uncommitted",
        "result",
        "claim",
        "input",
        "unknown",
        "output",
        "ack_rollback",
        "ack",
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".synthetic"), step).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "durable_group::join_crash", "--nocapture"])
            .env(CUT, step)
            .current_dir(dir.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stream = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                if line.contains(&format!("REACHED {step}")) {
                    let _ = tx.send(());
                    break;
                }
            }
        });
        let reached = rx.recv_timeout(Duration::from_secs(15));
        let killed = child.kill();
        let status = child.wait().unwrap();
        reader.join().unwrap();
        assert!(
            reached.is_ok() && killed.is_ok() && !status.success(),
            "{step} {status}"
        );
        let review = step == "unknown";
        for _ in 0..2 {
            let mut db = Connection::open(dir.path().join("wal.db")).unwrap();
            drive(dir.path(), &mut db);
            let (_, g) = load(&db, OWNER).unwrap();
            assert_eq!(phase(&db).unwrap(), if review { "review" } else { "ack" });
            assert_eq!(g.can_downgrade(), !review);
            assert_eq!(g.can_finish(), !review);
            assert_eq!(g.pending_claim().is_some(), review);
            assert_eq!(g.unread().count(), if review { 2 } else { 0 });
            assert_eq!(g.usage().input, Some(10));
            assert_eq!(fs::read(dir.path().join("calls")).unwrap(), b"1", "{step}");
        }
    }
}
