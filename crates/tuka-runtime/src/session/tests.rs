use super::*;
use crate::{ModelContext, Origin, user_message};

// Exercise the live append path rather than comparing two restores. The
// indexes are discardable and must always agree with a physical scan.
fn compare_reopened(live: &Session) {
    let raw = serde_json::to_vec(live.entries()).unwrap();
    let reopened =
        Session::restore(live.scope().clone(), serde_json::from_slice(&raw).unwrap()).unwrap();
    let route = Route {
        model: "mock".into(),
        provider: "fixture".into(),
        signed_parts: false,
    };
    assert_eq!(live.scope(), reopened.scope());
    assert_eq!(
        live.last().map(Entry::cursor),
        reopened.last().map(Entry::cursor)
    );
    assert!(live.recovery().unwrap() == reopened.recovery().unwrap());
    assert!(live.deferred == reopened.deferred);
    assert_eq!(live.prefix(), reopened.prefix());
    assert_eq!(live.snapshot_marker(), reopened.snapshot_marker());
    assert_eq!(live.declarations(), reopened.declarations());
    assert_eq!(live.through(), reopened.through());
    assert_eq!(
        live.history(&route).unwrap(),
        reopened.history(&route).unwrap()
    );
    assert_eq!(serde_json::to_vec(live.entries()).unwrap(), raw);

    let inherited = live
        .entries()
        .iter()
        .position(|e| e.inherited_from.is_some())
        .map_or(0, |i| i + 1);
    let local = &live.entries()[inherited..];
    let expected: Vec<_> = local
        .iter()
        .filter(|e| match &e.change {
            Change::Results { .. } => true,
            Change::Model { context, .. } => !context.is_empty(),
            _ => false,
        })
        .map(Entry::cursor)
        .collect();
    for s in [live, &reopened] {
        assert_eq!(
            s.context_records()
                .map(|(_, e)| e.cursor())
                .collect::<Vec<_>>(),
            expected
        );
        for (pos, e) in live.entries().iter().enumerate() {
            assert_eq!(s.event_position(&e.id.0), Some(pos));
            assert_eq!(
                s.local_input(&e.run).map(Entry::cursor),
                local
                    .iter()
                    .rev()
                    .find(|x| x.is_input() && x.run == e.run)
                    .map(Entry::cursor)
            );
        }
    }
}

#[test]
fn a_fork_advances_its_workspace_only_on_its_own_compaction() {
    let mut parent = Session::new(Scope {
        app: "agent".into(),
        user: "user".into(),
        session: "parent".into(),
        agent: "agent".into(),
    })
    .unwrap();
    let input = |steered| Change::User {
        model: "mock".into(),
        message: user_message("input"),
        origin: Origin {
            steered,
            ..Default::default()
        },
        prefix: "prefix".into(),
        declarations: "tools".into(),
        frozen: None,
        snapshots: vec![],
    };
    let summary = |through, live_head| Change::Summary {
        through,
        live_head,
        idle: None,
        budget_before: None,
        budget_after: None,
        event_count: through,
        message: user_message("summary"),
        usage: Usage::default(),
    };
    let answer = || Change::Model {
        context: vec![],
        message: Message {
            role: Role::Assistant,
            blocks: vec![Content::Text("done".into()).into()],
        },
        finish: Finish::Answer,
        usage: Usage::default(),
    };
    let first = RunId("first".into());
    parent.append(&first, input(false)).unwrap();
    parent.append(&first, answer()).unwrap();
    let a = parent
        .append(&RunId("manual".into()), summary(2, None))
        .unwrap()
        .id
        .clone();
    let run = RunId("live".into());
    parent.append(&run, input(false)).unwrap();
    let head = parent.append(&run, input(true)).unwrap().id.clone();
    let b = parent
        .append(&run, summary(5, Some(head)))
        .unwrap()
        .id
        .clone();
    assert_eq!(parent.snapshot_marker(), a.0);
    let mut child = parent.fork("during").unwrap();
    parent.append(&run, input(true)).unwrap();
    assert_eq!(parent.snapshot_marker(), a.0);
    parent.append(&run, answer()).unwrap();
    assert_eq!(parent.snapshot_marker(), b.0);
    assert_eq!(parent.fork("after").unwrap().snapshot_marker(), b.0);

    let own = RunId("child".into());
    child.append(&own, input(false)).unwrap();
    child.append(&own, answer()).unwrap();
    assert_eq!(child.snapshot_marker(), a.0);
    compare_reopened(&child);
    let next = RunId("next".into());
    let head = child.append(&next, input(false)).unwrap().id.clone();
    let c = child
        .append(&next, summary(child.revision(), Some(head)))
        .unwrap()
        .id
        .clone();
    assert_eq!(child.snapshot_marker(), a.0);
    child.append(&next, answer()).unwrap();
    assert_eq!(child.snapshot_marker(), c.0);
    compare_reopened(&child);
}

#[test]
fn every_live_prefix_matches_reopen_including_steering_review_and_checkpoints() {
    let scope = Scope {
        app: "agent".into(),
        user: "user".into(),
        session: "s".into(),
        agent: "agent".into(),
    };
    let run = RunId("run".into());
    let mut live = Session::new(scope.clone()).unwrap();
    let user = |steered| Change::User {
        model: "mock".into(),
        message: user_message("input"),
        origin: Origin {
            steered,
            ..Default::default()
        },
        prefix: "frozen".into(),
        declarations: "tools".into(),
        frozen: None,
        snapshots: vec![],
    };
    let call = |id: &str, name: &str| Call {
        id: id.into(),
        name: name.into(),
        arguments: "{}".into(),
    };
    let calls = [
        call("1", "ask_user"),
        call("2", "ask_user"),
        call("3", "edit"),
        call("4", "read"),
    ];
    let output = |i: usize, aborted| Output {
        id: calls[i].id.clone(),
        name: calls[i].name.clone(),
        body: "{}".into(),
        aborted,
        media: vec![],
    };
    let model = Change::Model {
        context: vec![ModelContext {
            source: "fixture".into(),
            metadata: serde_json::json!({}),
            message: user_message("note"),
        }],
        message: Message {
            role: Role::Assistant,
            blocks: calls
                .iter()
                .map(|c| Content::Call(c.clone()).into())
                .collect(),
        },
        finish: Finish::Answer,
        usage: Usage::default(),
    };
    let results = Change::Results {
        message: Message {
            role: Role::Tool,
            blocks: (0..3)
                .map(|i| Content::Result(output(i, i == 2)).into())
                .collect(),
        },
        outcomes: vec![Outcome::Question, Outcome::Question, Outcome::Interrupted],
        edits: vec![],
    };
    compare_reopened(&live);
    for change in [user(false), user(true), model, results] {
        live.append(&run, change).unwrap();
        compare_reopened(&live);
    }
    let cursor = live.last().unwrap().cursor();
    live.reconcile(&cursor, vec![output(2, false), output(3, false)])
        .unwrap();
    compare_reopened(&live);
    let cursor = live.last().unwrap().cursor();
    live.resolve(&cursor, ReplyKind::Answer, vec![output(1, false)])
        .unwrap();
    compare_reopened(&live);
    let cursor = live.last().unwrap().cursor();
    live.cancel_question(&cursor).unwrap();
    compare_reopened(&live);
    let end = live.revision();
    live.append(
        &RunId("compact".into()),
        Change::Summary {
            through: end,
            idle: None,
            live_head: None,
            budget_before: None,
            budget_after: None,
            event_count: end,
            message: user_message("summary"),
            usage: Usage::default(),
        },
    )
    .unwrap();
    compare_reopened(&live);
    let mut fork = live.fork("branch").unwrap();
    fork.append(&RunId("local".into()), user(false)).unwrap();
    compare_reopened(&fork);
    assert_eq!(fork.context_records().len(), 0);

    let mut replacement = Session::restore(scope, live.entries()[..end as usize].to_vec()).unwrap();
    replacement
        .append(&RunId("other".into()), user(false))
        .unwrap();
    compare_reopened(&replacement);
    assert_eq!(replacement.revision(), live.revision());
    assert_eq!(replacement.event_position(&live.last().unwrap().id.0), None);
    assert_eq!(replacement.through(), 0);
}
