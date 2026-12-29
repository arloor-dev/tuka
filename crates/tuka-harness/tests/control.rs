mod common;
use common::observe;
use serde_json::json;
use tuka_harness::{Engine, Error, control::*, state::*, tool::*};

#[test]
fn steer_race() {
    let mut c = Control::default();
    c.reserve("a".into()).unwrap();
    assert!(c.steer("late".into()).is_err());
    c.publish("a".into(), false).unwrap();
    assert!(c.steer("msg".into()).unwrap());
    assert!(!c.steer("msg".into()).unwrap());
    observe(
        "CTL-001",
        "reservation",
        json!({"interrupted":c.reserve("b".into())==Err(Error::Conflict)}),
    );
    assert_eq!(c.close(), Err(Error::Conflict));
    let drained = c.drain();
    observe(
        "CTL-001",
        "drain",
        json!({"count":drained.len(),"same":drained[0].0=="msg"}),
    );
    assert!(c.drain().is_empty());
    c.close().unwrap();
    assert!(c.steer("new".into()).is_err());
}

#[test]
fn question_and_wait_are_distinct() {
    let mut c = Control::default();
    let g = c.wait("j".into()).unwrap();
    c.steer("control".into()).unwrap();
    c.drain();
    c.reserve("q".into()).unwrap();
    c.publish("q".into(), true).unwrap();
    assert_eq!(c.wake("j".into(), g), Err(Error::Stale));
    assert_eq!(c.resume("wrong".into()), Err(Error::Stale));
    c.resume("q".into()).unwrap();
    let new = c.wait("j".into()).unwrap();
    assert!(g < new);
    c.stop();
    assert!(c.wake("j".into(), new).is_err());
}

fn chain(kinds: &[Finish], tool: bool) -> (u64, usize, &'static str) {
    let mut e = Engine::new("run".into(), 1, 0, 0).unwrap();
    let mut next = e.advance(&e.ticket().clone(), Input::Start).unwrap();
    let mut tools = 0;
    let mut iter = kinds.iter();
    loop {
        let input = match next.action {
            Action::Generate => {
                let mut completion = Completion::default();
                if tool && tools == 0 {
                    completion.calls.push(Invocation {
                        id: "check".into(),
                        parallel: false,
                    });
                } else {
                    completion.finish = iter.next().copied().unwrap_or(Finish::Answer);
                }
                Input::Model { completion }
            }
            Action::Persist { .. } => Input::Committed {
                revision: next.revision + 1,
            },
            Action::Dispatch { .. } => {
                tools += 1;
                Input::Returned {
                    id: "check".into(),
                    outcome: Outcome::Continue,
                }
            }
            Action::Finished => return (e.calls(), tools, "completed"),
            Action::Failed {
                error: Error::Exhausted,
            } => return (e.calls(), tools, "error"),
            _ => panic!(),
        };
        next = e.advance(&next.ticket, input).unwrap()
    }
}

#[test]
fn empty_retry() {
    for (side, empty) in [(false, 1), (true, 2), (false, 3), (true, 3)] {
        let (calls, tools, outcome) = chain(&vec![Finish::Empty; empty], true);
        observe(
            "LOOP-002",
            "empty",
            json!({"calls":calls,"tools":tools,"side":side,"empty":empty,"outcome":outcome}),
        );
    }
    for (name, kinds) in [
        ("queued-success", vec![Finish::Search; 2]),
        (
            "queued-search-then-empty",
            vec![Finish::Search, Finish::Empty],
        ),
        ("queued-error", vec![Finish::Search; 3]),
    ] {
        let (calls, _, outcome) = chain(&kinds, false);
        observe(
            "LOOP-002",
            "search",
            json!({"name":name,"calls":calls,"outcome":outcome}),
        );
    }
    assert_eq!(chain(&[], false), (1, 0, "completed"));
}
