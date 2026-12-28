mod common;
use common::observe;
use serde_json::json;
use std::sync::mpsc::TrySendError;
use tuka_harness::{Engine, Error, runner::bounded, state::*, usage::Usage};

#[test]
fn retry_reset() {
    let mut e = Engine::new("run".into(), 1, 0, 0).unwrap();
    let first = e.advance(&e.ticket().clone(), Input::Start).unwrap().ticket;
    let mut t = first.clone();
    for (input, body) in [
        (Input::Preview, "discarded draft"),
        (Input::Retry, ""),
        (Input::Preview, "fresh answer"),
        (
            Input::Model {
                completion: Completion {
                    usage: Usage {
                        output: Some(4),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            },
            "fresh answer",
        ),
    ] {
        let step = e.advance(&t, input).unwrap();
        let kind = match step.action {
            Action::Preview => "preview",
            Action::Reset => "reset",
            Action::Persist {
                write: Write::Model,
            } => "answer",
            _ => panic!(),
        };
        observe(
            "LOOP-001",
            kind,
            json!({"same_response":t.effect==first.effect,"bytes":body.len()}),
        );
        t = step.ticket;
    }
    assert_eq!(e.advance(&first, Input::Preview), Err(Error::Stale));
    assert_eq!(t.attempt, 2);
    assert_eq!(
        e.advance(&t, Input::Committed { revision: 1 })
            .unwrap()
            .action,
        Action::Finished
    );
    assert_eq!(e.usage().output, Some(4));
}

#[test]
fn backpressure_and_abort() {
    let (tx, rx) = bounded(1);
    tx.send(Input::Preview).unwrap();
    let Err(TrySendError::Full(cancel)) = tx.try_send(Input::Cancel) else {
        panic!()
    };
    let mut e = Engine::new("run".into(), 1, 0, 0).unwrap();
    let t = e.advance(&e.ticket().clone(), Input::Start).unwrap().ticket;
    e.advance(&t, rx.recv().unwrap()).unwrap();
    tx.send(cancel).unwrap();
    let action = e.advance(&t, rx.recv().unwrap()).unwrap().action;
    observe(
        "LOOP-004",
        "cancel",
        json!({"calls":e.calls(),"cancelled":action==Action::Failed{error:Error::Cancelled}}),
    );
    assert!(e.advance(&t, Input::Retry).is_err());
}
