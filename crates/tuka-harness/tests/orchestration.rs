mod common;
#[path = "common/durable_group.rs"]
mod durable_group;
use common::observe;
use serde_json::json;
use tuka_harness::{
    Error,
    message::*,
    orchestration::{scope::*, *},
    usage::Usage,
};

fn grant() -> Grant {
    Grant {
        scope: Scope {
            reads: ["repo".into()].into(),
            writes: ["repo".into()].into(),
            exclusive: ["build".into()].into(),
        },
        concurrency: 2,
        budget: 12,
        allow_coding: true,
        allow_external: false,
    }
}
fn group() -> Group {
    Group::new("group".into(), "parent".into(), 1, grant()).unwrap()
}
fn spec(id: &str) -> TaskSpec {
    TaskSpec {
        id: id.into(),
        kind: Kind::Research,
        role: "investigator".into(),
        objective: "check contract".into(),
        session: Some(id.into()),
        scope: Scope {
            reads: ["repo/shared".into()].into(),
            ..Default::default()
        },
        lifetime: Lifetime::Attached,
        budget: 1,
        dependencies: vec![],
        requires_verification: false,
    }
}
fn running() -> Group {
    let mut g = group();
    for id in ["a", "b"] {
        g.spawn(&"parent".into(), spec(id)).unwrap();
        g.start(&id.into()).unwrap();
    }
    g
}
fn receipt(id: &str, status: Status) -> Envelope {
    Envelope {
        parent: "parent".into(),
        epoch: 1,
        task: id.into(),
        message: MessageId(format!("{id}-2")),
        attempt: 1,
        seq: 2,
        status,
        result: Some(MessageId(format!("{id}-result"))),
        usage: Usage {
            input: Some(5),
            ..Default::default()
        },
    }
}
fn send(g: &mut Group, id: &str, status: Status) {
    assert!(g.deliver(&id.into(), receipt(id, status)).unwrap());
}
fn join(g: &mut Group, p: Policy) -> u64 {
    g.join("wait".into(), vec!["a".into(), "b".into()], p)
        .unwrap()
}
fn seen(g: &Group, id: &str) -> Status {
    g.status(&id.into()).unwrap()
}

#[test]
fn parallel_research() {
    let mut g = running();
    let working = ["a", "b"]
        .iter()
        .filter(|id| seen(&g, id) == Status::Running)
        .count();
    let parent_work = working == 2 && !g.can_finish();
    send(&mut g, "b", Status::Succeeded);
    send(&mut g, "a", Status::Succeeded);
    observe(
        "ORCH-001",
        "settled",
        json!({"overlap":working,"parent":parent_work,"input":g.usage().input}),
    );
}

#[test]
fn no_poll_generation() {
    let mut g = running();
    let j = join(&mut g, Policy::All);
    let mut calls = 0;
    let mut progress = receipt("a", Status::Running);
    progress.seq = 1;
    progress.message = "progress".into();
    g.deliver(&"a".into(), progress).unwrap();
    for tick in 1..100 {
        if tick == 7 {
            send(&mut g, "b", Status::Succeeded)
        }
        if g.claim(j).unwrap().is_some() {
            calls += 1
        }
    }
    observe(
        "ORCH-002",
        "waiting",
        json!({"calls":calls,"pending":!g.can_finish()}),
    );
}

#[test]
fn early_completion() {
    let mut g = running();
    send(&mut g, "b", Status::Succeeded);
    send(&mut g, "a", Status::Succeeded);
    let j = join(&mut g, Policy::All);
    let members = g.claim(j).unwrap().unwrap();
    let result: Vec<_> = members.iter().map(|id| g.result(id).unwrap()).collect();
    observe("ORCH-003", "claimed", json!({"ordered":result}));
}

#[test]
fn contract_gate() {
    let mut g = group();
    let mut root = spec("contract");
    root.requires_verification = true;
    root.dependencies.push("contract".into());
    assert_eq!(
        g.spawn(&"parent".into(), root.clone()),
        Err(Error::Conflict)
    );
    root.dependencies.clear();
    g.spawn(&"parent".into(), root).unwrap();
    g.start(&"contract".into()).unwrap();
    send(&mut g, "contract", Status::Succeeded);
    let mut blocked = 0;
    for id in ["a", "b"] {
        let mut child = spec(id);
        child.dependencies.push("contract".into());
        g.spawn(&"parent".into(), child).unwrap();
        if g.start(&id.into()) == Err(Error::Conflict) {
            blocked += 1
        }
    }
    assert!(g.verify(&"contract".into(), &"other".into()).is_err());
    g.verify(&"contract".into(), &"contract-result".into())
        .unwrap();
    let ready = ["a", "b"]
        .iter()
        .filter(|id| g.start(&(**id).into()).is_ok())
        .count();
    observe(
        "ORCH-004",
        "released",
        json!({"blocked":blocked,"ready":ready}),
    );
}

#[test]
fn scope_conflict() {
    let mut g = group();
    let mut blocked = 0;
    for (id, path) in [("a", "repo/a"), ("b", "repo/a/sub"), ("c", "repo/c")] {
        let mut child = spec(id);
        child.kind = Kind::Coding;
        child.scope.writes.insert(path.into());
        if id != "b" {
            child.scope.exclusive.insert("build".into());
        }
        g.spawn(&"parent".into(), child).unwrap();
        if g.start(&id.into()) == Err(Error::Conflict) {
            blocked += 1
        }
    }
    let mut alias = spec("alias");
    alias.kind = Kind::Coding;
    alias.scope.writes.insert("repo/b/../a".into());
    let rejected = g.spawn(&"parent".into(), alias).is_err();
    observe(
        "ORCH-005",
        "serialized",
        json!({"blocked":blocked,"alias":rejected}),
    );
}

#[test]
fn cancel_group() {
    let mut g = running();
    let j = join(&mut g, Policy::All);
    g.stop();
    assert_eq!(seen(&g, "a"), Status::Cancelling);
    send(&mut g, "a", Status::Succeeded);
    send(&mut g, "b", Status::Interrupted);
    observe(
        "ORCH-006",
        "stopped",
        json!({"woke":g.claim(j).is_ok(),"start":g.start(&"b".into()).is_ok(),"kept":g.result(&"a".into()).is_some()}),
    );
}

#[test]
fn detached_idle() {
    let mut g = group();
    let mut d = spec("legacy");
    d.lifetime = Lifetime::Detached;
    g.spawn(&"parent".into(), d).unwrap();
    g.start(&"legacy".into()).unwrap();
    assert!(g.can_finish());
    assert!(
        g.join("j".into(), vec!["legacy".into()], Policy::All)
            .is_err()
    );
    let mut calls = 2;
    let cards = usize::from(g.status(&"legacy".into()).is_some());
    observe(
        "ORCH-007",
        "receipt",
        json!({"calls":calls,"cards":cards,"finished":seen(&g,"legacy").terminal()}),
    );
    send(&mut g, "legacy", Status::Succeeded);
    if g.claim(1).is_ok() {
        calls += 1
    }
    observe(
        "ORCH-007",
        "idle",
        json!({"calls":calls,"cards":cards,"finished":seen(&g,"legacy").terminal(),"same":g.result(&"legacy".into()).is_some()}),
    );
    calls += 1;
    let notices = g.unread().count();
    let mut acks = 0;
    for (task, reference) in g
        .unread()
        .map(|(id, r)| (id.clone(), r.clone()))
        .collect::<Vec<_>>()
    {
        if g.ack_detached(&task, &reference).unwrap() {
            acks += 1
        }
        assert!(!g.ack_detached(&task, &reference).unwrap());
    }
    observe(
        "ORCH-007",
        "next",
        json!({"calls":calls,"acks":acks,"notices":notices}),
    );
}

#[test]
fn resume_once() {
    let mut g = running();
    let j = join(&mut g, Policy::Any);
    send(&mut g, "a", Status::Succeeded);
    assert!(
        !g.deliver(&"a".into(), receipt("a", Status::Succeeded))
            .unwrap()
    );
    assert!(
        g.deliver(&"b".into(), receipt("a", Status::Succeeded))
            .is_err()
    );
    assert!(g.claim(j + 1).is_err());
    let mut resumes = usize::from(g.claim(j).unwrap().is_some());
    let mut recovered = Group::restore(&g.snapshot().unwrap(), &"parent".into(), 1).unwrap();
    resumes += usize::from(recovered.claim(j).unwrap().is_some());
    send(&mut recovered, "b", Status::Succeeded);
    recovered.ack(j).unwrap();
    observe(
        "ORCH-008",
        "acked",
        json!({"resumes":resumes,"unread":recovered.unread().count(),"input":recovered.usage().input}),
    );
}

#[test]
fn failed_branch() {
    let mut g = running();
    let mut child = spec("dependent");
    child.dependencies.push("a".into());
    g.spawn(&"parent".into(), child).unwrap();
    let j = join(&mut g, Policy::FirstSuccess);
    send(&mut g, "a", Status::Failed);
    assert!(g.claim(j).unwrap().is_none());
    send(&mut g, "b", Status::Failed);
    observe(
        "ORCH-009",
        "failed",
        json!({"results":g.claim(j).unwrap().unwrap().len(),"blocked":seen(&g,"dependent")==Status::Blocked}),
    );
}

#[test]
fn steer_during_join() {
    let mut g = running();
    let j = join(&mut g, Policy::All);
    g.steer().unwrap();
    send(&mut g, "b", Status::Succeeded);
    let new = join(&mut g, Policy::Any);
    observe(
        "ORCH-010",
        "steered",
        json!({"stale":g.claim(j).is_err(),"unread":g.unread().count(),"claimed":g.claim(new).unwrap().is_some()}),
    );
}

#[test]
fn review_revision() {
    let before = Review {
        plan: "v1".into(),
        contract: "v2".into(),
        files: [("a".into(), "1".into())].into(),
    };
    let mut after = before.clone();
    after.files.insert("b".into(), "changed".into());
    let unrelated = before.current(&after);
    after.files.insert("a".into(), "changed".into());
    observe(
        "ORCH-011",
        "review",
        json!({"unrelated":unrelated,"stale":!before.current(&after)}),
    );
}

#[test]
fn external_change() {
    let me = TaskId::from("a");
    let origins = [
        origin(&me, true, None, false),
        origin(&me, false, Some(&me), false),
        origin(&me, false, Some(&"b".into()), false),
        origin(&me, false, None, true),
        origin(&me, false, None, false),
    ];
    observe(
        "ORCH-012",
        "classified",
        json!({"origins":origins.map(|o|format!("{o:?}"))}),
    );
}

#[test]
fn compact_group() {
    let mut g = running();
    let j = join(&mut g, Policy::All);
    send(&mut g, "a", Status::Succeeded);
    let snapshot = g.snapshot().unwrap();
    assert!(Group::restore(&snapshot, &"parent".into(), 2).is_err());
    let mut g = Group::restore(&snapshot, &"parent".into(), 1).unwrap();
    let dispatched = g.start(&"b".into()).is_ok();
    send(&mut g, "b", Status::Succeeded);
    observe(
        "ORCH-013",
        "restored",
        json!({"redispatched":dispatched,"count":g.unread().count(),"claim":g.claim(j).unwrap().is_some()}),
    );
}

#[test]
fn deny_escalation() {
    let mut g = group();
    let mut write = spec("write");
    write.scope.writes.insert("repo/a".into());
    let mut costly = spec("costly");
    costly.budget = 100;
    let denied = [
        g.spawn(&"parent".into(), write),
        g.spawn(&"other".into(), spec("recursive")),
        g.spawn(&"parent".into(), costly),
    ]
    .into_iter()
    .filter(Result::is_err)
    .count();
    observe(
        "ORCH-014",
        "denied",
        json!({"denied":denied,"executed":g.start(&"write".into()).is_ok()}),
    );
}

#[test]
fn finish_fence() {
    let mut g = running();
    let j = join(&mut g, Policy::FirstSuccess);
    send(&mut g, "a", Status::Succeeded);
    g.claim(j).unwrap().unwrap();
    g.ack(j).unwrap();
    let early = g.can_finish();
    g.cancel(&"b".into()).unwrap();
    let cancelling = g.can_finish();
    send(&mut g, "b", Status::Cancelled);
    observe(
        "ORCH-015",
        "finished",
        json!({"early":early,"cancelling":cancelling,"clean":g.can_finish()}),
    );
}

#[test]
fn reconnect_task_tree_and_cancel_one() {
    let mut g = running();
    let mut view = g.project(1, true).unwrap();
    assert!(g.project(1, false).is_none());
    assert!(
        !serde_json::to_string(&view)
            .unwrap()
            .contains("check contract")
    );
    let first = view.clone();
    send(&mut g, "b", Status::Succeeded);
    g.spawn(&"parent".into(), spec("c")).unwrap();
    g.start(&"c".into()).unwrap();
    let j = g
        .join(
            "wait".into(),
            vec!["a".into(), "b".into(), "c".into()],
            Policy::All,
        )
        .unwrap();
    send(&mut g, "a", Status::Succeeded);
    assert!(view.replace(g.project(6, true).unwrap()).unwrap());
    assert!(view.waiting.is_some());
    assert_eq!(view.cards.iter().filter(|c| c.status.terminal()).count(), 2);
    assert!(!view.replace(first.clone()).unwrap());
    assert!(!view.replace(view.clone()).unwrap());
    let mut wrong = view.clone();
    wrong.stopped = true;
    assert_eq!(view.replace(wrong), Err(Error::Conflict));
    assert_eq!(g.cancel_from(&first, 6, &"a".into()), Err(Error::Stale));
    let mut wrong_epoch = view.clone();
    wrong_epoch.epoch += 1;
    let mut wrong_parent = view.clone();
    wrong_parent.parent = "other".into();
    let mut wrong_group = view.clone();
    wrong_group.group = "other".into();
    for stale in [wrong_epoch, wrong_parent, wrong_group] {
        assert_eq!(g.cancel_from(&stale, 6, &"c".into()), Err(Error::Stale));
        assert_eq!(view.replace(stale), Err(Error::Stale));
    }
    assert!(g.claim(j).unwrap().is_none());
    g.cancel_from(&view, 6, &"c".into()).unwrap();
    assert_eq!(seen(&g, "c"), Status::Cancelling);
    assert!(g.claim(j).unwrap().is_none());
    send(&mut g, "c", Status::Cancelled);
    assert!(view.replace(g.project(8, true).unwrap()).unwrap());
    assert!(
        !g.deliver(&"c".into(), receipt("c", Status::Cancelled))
            .unwrap()
    );
    assert_eq!(g.claim(j).unwrap().unwrap().len(), 3);
    g.ack(j).unwrap();
    assert!(view.replace(g.project(9, true).unwrap()).unwrap());
    assert!(view.waiting.is_none());
    assert_eq!(
        view.cards.iter().map(|c| c.status).collect::<Vec<_>>(),
        [Status::Succeeded, Status::Succeeded, Status::Cancelled]
    );
    let mut g = running();
    g.cancel_from(&g.project(3, true).unwrap(), 3, &"a".into())
        .unwrap();
    assert_eq!(seen(&g, "b"), Status::Running);
}

#[test]
fn restored_graph_requires_host_grant_and_valid_evidence() {
    let mut g = running();
    let j = join(&mut g, Policy::All);
    send(&mut g, "b", Status::Succeeded);
    send(&mut g, "a", Status::Succeeded);
    assert!(g.claim(j).unwrap().is_some());
    let saved = g.snapshot().unwrap();
    let restore = |data: &[u8]| {
        Group::restore_authorized(data, &"group".into(), &"parent".into(), 1, &grant())
    };
    assert!(restore(&saved).is_ok());
    for (path, corruption) in [
        ("/grant/allow_external", json!(true)),
        ("/version", json!(2)),
        ("/id", json!("another-group")),
        ("/parent", json!("another-run")),
        ("/tasks/a/spec/id", json!("b")),
        ("/tasks/a/spec/session", json!("b")),
        ("/tasks/a/spec/scope/reads", json!(["elsewhere"])),
        ("/tasks/b/spec/dependencies", json!(["b"])),
        ("/tasks/a/attempt", json!(0)),
        ("/tasks/b/seq", json!(0)),
        ("/tasks/a/result", json!(null)),
        ("/tasks/a/status", json!("Blocked")),
        ("/unread", json!(["missing"])),
        ("/wait/join/generation", json!(0)),
        ("/wait/delivered", json!(["b", "b"])),
        ("/wait/delivered", json!(["a", "missing"])),
        ("/wait/claimed", json!(false)),
    ] {
        let mut snapshot: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        *snapshot.pointer_mut(path).unwrap() = corruption;
        assert!(
            restore(&serde_json::to_vec(&snapshot).unwrap()).is_err(),
            "{path}"
        );
    }
    let mut active: serde_json::Value =
        serde_json::from_slice(&running().snapshot().unwrap()).unwrap();
    active["tasks"]["a"]["spec"]["dependencies"] = json!(["b"]);
    assert!(restore(&serde_json::to_vec(&active).unwrap()).is_err());
}
