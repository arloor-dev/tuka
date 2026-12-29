use tuka_harness::{
    Engine, Error,
    message::Call,
    state::*,
    tool::{Invocation, Outcome},
};
#[test]
fn tool_batch() {
    let mut e = Engine::new("r".into(), 0, 0, 0).unwrap();
    let calls = vec![
        Invocation {
            id: "a".into(),
            parallel: true,
        },
        Invocation {
            id: "b".into(),
            parallel: true,
        },
        Invocation {
            id: "c".into(),
            parallel: false,
        },
    ];
    let start = e.advance(&e.ticket().clone(), Input::Start).unwrap();
    let p = e
        .advance(
            &start.ticket,
            Input::Model {
                completion: Completion {
                    calls,
                    ..Default::default()
                },
            },
        )
        .unwrap();
    let receipt = |id: &str| Input::Returned {
        id: id.into(),
        outcome: Outcome::Continue,
    };
    assert_eq!(e.advance(&p.ticket, receipt("a")), Err(Error::InvalidState));
    let t = e
        .advance(&p.ticket, Input::Committed { revision: 1 })
        .unwrap();
    assert_eq!(
        t.action,
        Action::Dispatch {
            indices: vec![0, 1]
        }
    );
    assert_eq!(e.advance(&t.ticket, receipt("c")), Err(Error::Stale));
    assert_eq!(
        e.advance(&t.ticket, receipt("b")).unwrap().action,
        Action::Collect
    );
    assert_eq!(e.advance(&t.ticket, receipt("b")), Err(Error::Stale));
    assert_eq!(
        e.advance(&t.ticket, receipt("a")).unwrap().action,
        Action::Dispatch { indices: vec![2] }
    );
    let p = e.advance(&t.ticket, receipt("c")).unwrap();
    assert_eq!(
        p.action,
        Action::Persist {
            write: Write::Results
        }
    );
    assert_eq!(e.calls(), 1);
    assert_eq!(
        e.advance(&p.ticket, Input::Committed { revision: 2 })
            .unwrap()
            .action,
        Action::Generate
    );
    assert_eq!(e.calls(), 2);
}

#[test]
fn bad_arguments_and_interrupted_writes() {
    let mut c = Call {
        id: "tool".into(),
        name: "checked".into(),
        arguments: "{".into(),
    };
    assert!(matches!(
        Invocation::checked(&c, false),
        Err(Error::InvalidArguments)
    ));
    c.arguments = "{}".into();
    let inv = Invocation::checked(&c, false).unwrap();
    let mut e = Engine::new("r".into(), 0, 0, 0).unwrap();
    let s = e.advance(&e.ticket().clone(), Input::Start).unwrap();
    let model = |calls| Input::Model {
        completion: Completion {
            calls,
            ..Default::default()
        },
    };
    assert_eq!(
        e.advance(&s.ticket, model(vec![inv.clone(), inv.clone()])),
        Err(Error::Duplicate)
    );
    let p = e
        .advance(
            &s.ticket,
            model(vec![
                inv,
                Invocation {
                    id: "later".into(),
                    parallel: false,
                },
            ]),
        )
        .unwrap();
    let t = e
        .advance(&p.ticket, Input::Committed { revision: 1 })
        .unwrap();
    let p = e
        .advance(
            &t.ticket,
            Input::Returned {
                id: c.id,
                outcome: Outcome::Interrupted,
            },
        )
        .unwrap();
    assert_eq!(
        p.action,
        Action::Persist {
            write: Write::Results
        }
    );
    assert_eq!(
        e.advance(&p.ticket, Input::Committed { revision: 2 })
            .unwrap()
            .action,
        Action::Failed {
            error: Error::NeedReview
        }
    );
}

#[test]
fn joined_wave_checks_all_receipts_before_mutation() {
    use tuka_harness::tool::Receipt;
    let mut e = Engine::new("joined".into(), 1, 0, 2).unwrap();
    let calls = ["a", "b", "c"]
        .into_iter()
        .map(|id| Invocation {
            id: id.into(),
            parallel: id != "c",
        })
        .collect();
    let dispatch = e
        .advance(&e.ticket().clone(), Input::Resume { calls })
        .unwrap();
    let wave = |ids: &[&str]| Input::ReturnedBatch {
        receipts: ids
            .iter()
            .map(|id| Receipt {
                id: (*id).into(),
                outcome: if *id == "a" {
                    Outcome::Question
                } else {
                    Outcome::Continue
                },
            })
            .collect(),
    };
    for ids in [
        &[][..],
        &["a"],
        &["b", "a"],
        &["a", "a"],
        &["a", "c"],
        &["a", "b", "c"],
    ] {
        assert_eq!(e.advance(&dispatch.ticket, wave(ids)), Err(Error::Stale));
    }
    let next = e.advance(&dispatch.ticket, wave(&["a", "b"])).unwrap();
    assert_eq!(next.action, Action::Dispatch { indices: vec![2] });
    assert_eq!(
        e.advance(&next.ticket, wave(&["a", "b"])),
        Err(Error::Stale)
    );
    let persisted = e.advance(&next.ticket, wave(&["c"])).unwrap();
    assert_eq!(
        persisted.action,
        Action::Persist {
            write: Write::Results
        }
    );
    let parked = e
        .advance(&persisted.ticket, Input::Committed { revision: 1 })
        .unwrap();
    assert_eq!(
        parked.action,
        Action::Persist {
            write: Write::Question
        }
    );
    assert_eq!(
        e.advance(&parked.ticket, Input::Committed { revision: 2 })
            .unwrap()
            .action,
        Action::Waiting
    );
    assert_eq!(e.calls(), 0);
}
