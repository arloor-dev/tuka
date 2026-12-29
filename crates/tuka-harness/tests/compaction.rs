mod common;
use common::observe;
use serde_json::json;
use tuka_harness::{Error, context::compact::*};

fn domain(branch: &str) -> Domain {
    Domain {
        session: "s".into(),
        epoch: 1,
        invocation: "run".into(),
        agent: "agent".into(),
        branch: branch.into(),
        isolation: "scope".into(),
    }
}
fn fact(id: &str, branch: &str) -> Fact {
    Fact {
        id: id.into(),
        revision: 1,
        branch: branch.into(),
        isolation: "scope".into(),
        live: id == "live",
    }
}

#[test]
fn conflicting_summary() {
    let dom = domain("main");
    let mut facts = vec![fact("old", "main"), fact("live", "main")];
    let mut c = Compaction::default();
    assert!(c.prepare(&dom, &[]).is_none());
    let pending = c.prepare(&dom, &facts).unwrap();
    assert_eq!(c.commit(&pending, "premature".into()), Err(Error::Stale));
    facts.insert(1, fact("same timestamp", "main"));
    assert_eq!(c.validate(&pending, &dom, &facts), Err(Error::Conflict));
    assert_eq!(c.commit(&pending, "bad".into()), Err(Error::Stale));
    c.recovered(&dom);
    assert!(c.prepare(&dom, &facts).is_none());
    let next = Domain {
        invocation: "next".into(),
        ..dom
    };
    let w = c.prepare(&next, &facts).unwrap();
    c.validate(&w, &next, &facts).unwrap();
    let mut writes = 0;
    let mut callbacks = 0;
    let mut error = None;
    for _ in 0..2 {
        if c.commit(&w, "summary".into()).unwrap() {
            writes += 1;
            callbacks += 1;
            error = Some(Error::Conflict);
        }
    }
    observe(
        "CTX-003",
        "reload",
        json!({"calls":1,"checkpoints":writes,"callback":callbacks,"error":error.is_some()}),
    );
    assert!(!c.commit(&w, "summary".into()).unwrap());
    assert!(c.commit(&w, "other".into()).is_err());
    c.recovered(&next);
    let w = c.prepare(&next, &facts).unwrap();
    facts[0].revision += 1;
    assert!(c.validate(&w, &next, &facts).is_err());
}

#[test]
fn branch_budget() {
    for branch in ["parent", "parent.child"] {
        let sibling = if branch == "parent" {
            "parent.child"
        } else {
            "parent"
        };
        let mut c = Compaction::default();
        let facts = vec![
            fact("selected", branch),
            fact("sibling", sibling),
            fact("live", branch),
        ];
        let w = c.prepare(&domain(branch), &facts).unwrap();
        let ids = w.ids().map(|x| x.0.as_str()).collect::<Vec<_>>();
        assert_eq!(ids, ["selected"]);
        observe(
            "CTX-004",
            "branch",
            json!({"branch":branch,"live":ids.contains(&"live"),"sibling":ids.contains(&"sibling")}),
        );
        let other = Domain {
            isolation: "other".into(),
            ..domain(branch)
        };
        assert_eq!(c.validate(&w, &other, &facts), Err(Error::Conflict));
        let mut idle = facts.clone();
        idle[2].live = false;
        assert_eq!(
            Compaction::default()
                .prepare(&domain(branch), &idle)
                .unwrap()
                .ids()
                .count(),
            2
        );
    }
}

#[test]
fn only_committed_compaction_rearms_after_a_budget_drop() {
    use Observation::*;
    let mut gate = Progress::default();
    assert!(gate.next(Committed).is_err());
    assert!(gate.next(Validated).is_err());
    gate = gate.next(AboveThreshold).unwrap();
    assert!(gate.next(AboveThreshold).is_err());
    assert!(gate.next(BelowThreshold).is_err());
    assert_eq!(gate.next(NoWindow), Ok(Progress::Ready));
    assert!(gate.next(Committed).is_err());
    let writing = gate.next(Validated).unwrap();
    assert!(writing.next(Validated).is_err());
    let recorded = writing.next(Committed).unwrap();
    assert!(recorded.next(AboveThreshold).is_err());
    assert_eq!(recorded.next(BelowThreshold), Ok(Progress::Ready));
    for stage in [gate, writing, recorded] {
        let failed = stage.next(Discarded).unwrap();
        for obs in [
            AboveThreshold,
            BelowThreshold,
            NoWindow,
            Validated,
            Committed,
            Discarded,
        ] {
            assert!(failed.next(obs).is_err());
        }
    }
}

#[test]
fn persisted_window_uses_event_ids_at_timestamp_ties() {
    fn item(id: &str, micros: i64) -> StoredRef {
        StoredRef {
            id: id.into(),
            micros,
            invocation: "i".into(),
            branch: "b".into(),
            isolation: "s".into(),
        }
    }
    let inserted = [item("b", 1), item("a", 1)];
    let reloaded = [item("a", 1), item("b", 1)];
    assert!(unchanged_window(&inserted, &reloaded, 1, 1, true));
    assert!(unchanged_window(&inserted, &reloaded, 1, 1, false));
    assert!(!unchanged_window(
        &inserted,
        &[item("b", 1), item("c", 1)],
        1,
        1,
        false
    ));
    let before = [item("a", 1), item("b", 2)];
    assert!(unchanged_window(&before, &before, 1, 2, true));
    assert!(!unchanged_window(&before, &before, 2, 1, false));
    let append = [item("a", 1), item("b", 2), item("c", 3)];
    assert!(unchanged_window(&before, &append, 1, 2, false));
    assert!(!unchanged_window(&before, &append, 1, 2, true));
    for after in [
        vec![item("a", 1), item("c", 1), item("b", 2)],
        vec![item("a", 1), item("b", 2), item("c", 2)],
        vec![item("a", 1), item("b", 2), item("a", 3)],
        vec![item("b", 2), item("a", 1)],
        vec![item("x", 1), item("b", 2)],
        vec![item("a", 1)],
        vec![
            item("a", 1),
            StoredRef {
                branch: "sibling".into(),
                ..item("b", 2)
            },
        ],
    ] {
        assert!(!unchanged_window(&before, &after, 1, 2, false));
    }
}
