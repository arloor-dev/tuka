mod common;
use common::observe;
use serde_json::json;
use tuka_harness::{Engine, Error, state::*, tool::Invocation, usage::Usage};

#[test]
fn text_and_hosted_only_do_not_dispatch() {
    let mut e = Engine::new("turn".into(), 2, 4, 0).unwrap();
    let start = e.advance(&e.ticket().clone(), Input::Start).unwrap();
    let complete = e
        .advance(
            &start.ticket,
            Input::Model {
                completion: Completion {
                    usage: Usage {
                        input: Some(10),
                        output: Some(3),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            },
        )
        .unwrap();
    assert_eq!(
        complete.action,
        Action::Persist {
            write: Write::Model
        }
    );
    assert_eq!(e.usage().input, None);
    let final_event = e
        .advance(&complete.ticket, Input::Committed { revision: 5 })
        .unwrap();
    assert_eq!(e.usage().total, Some(13));
    assert_eq!(final_event.action, Action::Finished);
    assert_eq!(
        e.advance(&complete.ticket, Input::Committed { revision: 5 }),
        Err(Error::InvalidState)
    );
    let trace = [start.action, complete.action, final_event.action];
    let body = "done";
    observe(
        "LOOP-003",
        "answer",
        json!({"bytes":body.len(),"calls":e.calls(),"finals":trace.iter().filter(|a|**a==Action::Finished).count(),"tool_calls":trace.iter().filter(|a|matches!(a,Action::Dispatch{..})).count()}),
    );
}

#[test]
fn stale_ack_and_uncertain_write() {
    let mut e = Engine::new("run".into(), 8, 0, 0).unwrap();
    let generation = e.advance(&e.ticket().clone(), Input::Start).unwrap();
    let call = Invocation {
        id: "effect".into(),
        parallel: false,
    };
    let p = e
        .advance(
            &generation.ticket,
            Input::Model {
                completion: Completion {
                    calls: vec![call],
                    ..Default::default()
                },
            },
        )
        .unwrap();
    for t in [
        Ticket {
            run: "other".into(),
            ..p.ticket.clone()
        },
        Ticket {
            epoch: 7,
            ..p.ticket.clone()
        },
        generation.ticket,
        Ticket {
            attempt: 2,
            ..p.ticket.clone()
        },
    ] {
        assert_eq!(
            e.advance(&t, Input::Committed { revision: 1 }),
            Err(Error::Stale)
        );
    }
    assert_eq!(
        e.advance(&p.ticket, Input::Committed { revision: 0 }),
        Err(Error::Conflict)
    );
    assert_eq!(
        e.advance(&p.ticket, Input::Uncertain).unwrap().action,
        Action::Reconcile
    );
    let dispatched = e
        .advance(&p.ticket, Input::Committed { revision: 1 })
        .unwrap();
    assert_eq!(dispatched.action, Action::Dispatch { indices: vec![0] });
    assert_eq!(
        e.advance(&p.ticket, Input::Committed { revision: 1 }),
        Err(Error::Stale)
    );
    assert_eq!(
        e.advance(&dispatched.ticket, Input::Cancel).unwrap().action,
        Action::Failed {
            error: Error::Cancelled
        }
    );
    assert!(
        e.advance(
            &dispatched.ticket,
            Input::Returned {
                id: "effect".into(),
                outcome: Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn explicit_limit_only() {
    for max in [0, 1, 12] {
        let mut e = Engine::new("run".into(), 1, 0, max).unwrap();
        let mut step = e.advance(&e.ticket().clone(), Input::Start).unwrap();
        for rev in 1..=10 {
            let p = e
                .advance(
                    &step.ticket,
                    Input::Model {
                        completion: Completion {
                            finish: Finish::Thought,
                            ..Default::default()
                        },
                    },
                )
                .unwrap();
            step = e
                .advance(&p.ticket, Input::Committed { revision: rev })
                .unwrap();
            if step.action != Action::Generate {
                break;
            }
        }
        assert_eq!(e.calls(), if max == 1 { 1 } else { 10 });
        assert_eq!(
            step.action,
            if max == 1 {
                Action::Failed {
                    error: Error::Budget,
                }
            } else {
                Action::Finished
            }
        );
    }
}

#[test]
fn resumed_question_consumes_no_model_call_until_receipt_is_durable() {
    let mut engine = Engine::new("resume".into(), 1, 8, 1).unwrap();
    let call = Invocation {
        id: "question".into(),
        parallel: false,
    };
    let initial = engine.ticket().clone();
    assert_eq!(
        engine.advance(&initial, Input::Resume { calls: vec![] }),
        Err(Error::Malformed)
    );
    assert_eq!(
        engine.advance(
            &initial,
            Input::Resume {
                calls: vec![call.clone(), call.clone()]
            }
        ),
        Err(Error::Duplicate)
    );
    let dispatch = engine
        .advance(
            &initial,
            Input::Resume {
                calls: vec![call.clone()],
            },
        )
        .unwrap();
    assert_eq!(dispatch.action, Action::Dispatch { indices: vec![0] });
    assert_eq!(engine.calls(), 0);
    assert_eq!(
        engine.advance(
            &initial,
            Input::Resume {
                calls: vec![call.clone()]
            }
        ),
        Err(Error::Stale)
    );
    let pending = engine
        .advance(
            &dispatch.ticket,
            Input::Returned {
                id: call.id,
                outcome: tuka_harness::tool::Outcome::Continue,
            },
        )
        .unwrap();
    assert_eq!(
        pending.action,
        Action::Persist {
            write: Write::Results
        }
    );
    assert_eq!(engine.calls(), 0);
    assert_eq!(
        engine
            .advance(&pending.ticket, Input::Committed { revision: 9 })
            .unwrap()
            .action,
        Action::Generate
    );
    assert_eq!(engine.calls(), 1);
}
