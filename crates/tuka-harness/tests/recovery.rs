mod common;
use common::observe;
use serde_json::json;
use tuka_harness::{Engine, Error, checkpoint::*, state::*, tool::*};

fn anchor() -> Anchor {
    Anchor {
        run: "run".into(),
        epoch: 1,
        request: "q".into(),
        call: "ask".into(),
        original: "origin".into(),
    }
}

#[test]
fn early_answer() {
    for parallel in [false, true] {
        let mut pending: Option<Vec<u8>> = None;
        for round in 0..3 {
            let a = anchor();
            let mut resumed = 0;
            if let Some(bytes) = pending.take() {
                let old: Checkpoint = serde_json::from_slice(&bytes).unwrap();
                let mut ev = Evidence {
                    confirmation: Some("confirmation".into()),
                    ..Default::default()
                };
                assert_eq!(old.recover(&a, &ev, true).unwrap(), Recovery::AppendInput);
                ev.input = Some("input".into());
                if old.recover(&a, &ev, true).unwrap() == Recovery::ResumeInput {
                    resumed += 1
                }
                ev.result = Some("result".into());
                assert_eq!(old.recover(&a, &ev, true).unwrap(), Recovery::NeedsReview);
            }
            let mut e = Engine::new(a.run.clone(), a.epoch, 0, 0).unwrap();
            let mut step = e.advance(&e.ticket().clone(), Input::Start).unwrap();
            let mut completion = Completion::default();
            if round < 2 {
                completion.calls.push(Invocation {
                    id: a.call.clone(),
                    parallel: true,
                })
            }
            if parallel && round == 0 {
                completion.calls.push(Invocation {
                    id: "sibling".into(),
                    parallel: true,
                })
            }
            let declared = completion.calls.clone();
            step = e
                .advance(&step.ticket, Input::Model { completion })
                .unwrap();
            let (mut asks, mut siblings) = (0, 0);
            loop {
                match step.action {
                    Action::Persist { .. } => {
                        step = e
                            .advance(
                                &step.ticket,
                                Input::Committed {
                                    revision: step.revision + 1,
                                },
                            )
                            .unwrap()
                    }
                    Action::Dispatch { ref indices } => {
                        for i in indices.clone() {
                            let id = declared[i].id.clone();
                            let outcome = if id == a.call {
                                asks += 1;
                                let mut cp = Checkpoint::new(a.clone()).unwrap();
                                let answer = Answer::Answered("answer".into());
                                assert!(cp.answer(&a, answer.clone()).unwrap());
                                assert!(!cp.answer(&a, answer).unwrap());
                                assert_eq!(cp.answer(&a, Answer::Dismissed), Err(Error::Conflict));
                                assert_eq!(
                                    cp.recover(&a, &Evidence::default(), false).unwrap(),
                                    Recovery::Wait
                                );
                                pending = Some(serde_json::to_vec(&cp).unwrap());
                                Outcome::Question
                            } else {
                                siblings += 1;
                                Outcome::Continue
                            };
                            step = e
                                .advance(&step.ticket, Input::Returned { id, outcome })
                                .unwrap();
                        }
                    }
                    Action::Waiting | Action::Finished => break,
                    _ => panic!(),
                }
            }
            observe(
                "HITL-001",
                "checkpoint",
                json!({"parallel":parallel,"round":round,"calls":e.calls(),"asked":asks,"resumed":resumed,"siblings":siblings,"pending":step.action==Action::Waiting,"finished":step.action==Action::Finished}),
            );
        }
    }
}

#[test]
fn unsafe_checkpoint_never_resumes() {
    let a = anchor();
    let mut cp = Checkpoint::new(a.clone()).unwrap();
    cp.answer(&a, Answer::Dismissed).unwrap();
    assert_eq!(
        cp.recover(&a, &Evidence::default(), true).unwrap(),
        Recovery::NeedsReview
    );
    let mut ev = Evidence {
        confirmation: Some("confirm".into()),
        unknown_effect: true,
        ..Default::default()
    };
    assert_eq!(cp.recover(&a, &ev, true).unwrap(), Recovery::NeedsReview);
    ev.unknown_effect = false;
    assert_eq!(cp.recover(&a, &ev, true).unwrap(), Recovery::AppendInput);
    ev.input = Some("i".into());
    ev.result = Some("o".into());
    ev.final_answer = true;
    assert_eq!(cp.recover(&a, &ev, true).unwrap(), Recovery::Completed);
    let mut stopped = Checkpoint::new(a.clone()).unwrap();
    stopped.answer(&a, Answer::Cancelled).unwrap();
    assert_eq!(stopped.recover(&a, &ev, true).unwrap(), Recovery::Stopped);
    let mut old = a.clone();
    old.epoch += 1;
    assert_eq!(cp.recover(&old, &ev, true), Err(Error::Stale));
}

#[test]
fn confirmed_segment_is_resumed_only_with_unambiguous_evidence() {
    let mut ev = Evidence {
        confirmation: Some("request".into()),
        ..Default::default()
    };
    let call = "ask".into();
    assert_eq!(ev.recovery(&call, false, true), Recovery::Wait);
    assert_eq!(ev.recovery(&call, true, true), Recovery::AppendInput);
    ev.input = Some("accepted".into());
    assert_eq!(ev.recovery(&call, false, true), Recovery::NeedsReview);
    assert_eq!(ev.recovery(&call, true, true), Recovery::ResumeInput);
    ev.advanced = true;
    assert_eq!(ev.recovery(&call, true, true), Recovery::NeedsReview);
    ev.result = Some("answered".into());
    assert_eq!(ev.recovery(&call, true, true), Recovery::NeedsReview);
    ev.final_answer = true;
    assert_eq!(ev.recovery(&call, true, true), Recovery::Completed);
    ev.unfinished = true;
    assert_eq!(ev.recovery(&call, true, true), Recovery::NeedsReview);
    ev.unfinished = false;
    ev.result = ev.input.clone();
    assert_eq!(ev.recovery(&call, true, true), Recovery::NeedsReview);
    ev.input = None;
    ev.result = None;
    ev.advanced = false;
    ev.final_answer = false;
    assert_eq!(
        ev.recovery(&"request".into(), true, true),
        Recovery::NeedsReview
    );
}
