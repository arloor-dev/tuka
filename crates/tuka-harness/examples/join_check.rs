//! Exercise every ordering of eight actions on two attached workers.
//! Reload the saved state in memory between actions, with no external workers.
//! Run with cargo run --locked --release --example join_check.
use tuka_harness::{
    Error,
    message::{MessageId, TaskId},
    orchestration::{scope::Scope, *},
    usage::Usage,
};

#[derive(Clone, Copy, Debug)]
enum Step {
    Finish(usize),
    Join,
    Claim,
    Ack,
    Steer,
    Stop,
    VerifyFirst,
}

fn notification(task: &TaskId, status: Status) -> Envelope {
    let terminal = status != Status::Running;
    let seq = if terminal { 2 } else { 1 };
    Envelope {
        message: MessageId(format!("{}-{seq}", task.0)),
        parent: "parent".into(),
        epoch: 1,
        task: task.clone(),
        attempt: 1,
        seq,
        status,
        result: terminal.then(|| MessageId(format!("{}-result", task.0))),
        usage: Usage {
            input: Some(5),
            ..Usage::default()
        },
    }
}

const MEMBERS: [&str; 2] = ["a", "b"];
const ENDS: [Status; 4] = [
    Status::Succeeded,
    Status::Failed,
    Status::Cancelled,
    Status::Interrupted,
];

fn initial(grant: &Grant) -> Group {
    let mut group = Group::new("group".into(), "parent".into(), 1, grant.clone()).unwrap();
    for name in MEMBERS {
        let id = TaskId::from(name);
        group
            .spawn(
                &"parent".into(),
                TaskSpec {
                    id: id.clone(),
                    kind: Kind::Research,
                    role: "reader".into(),
                    objective: "inspect fixture".into(),
                    session: Some(name.into()),
                    scope: grant.scope.clone(),
                    lifetime: Lifetime::Attached,
                    budget: 1,
                    dependencies: vec![],
                    requires_verification: name == "a",
                },
            )
            .unwrap();
        group.start(&id).unwrap();
        let progress = notification(&id, Status::Running);
        assert!(group.deliver(&id, progress.clone()).unwrap());
        assert!(!group.deliver(&id, progress).unwrap());
    }
    group
}

#[derive(Default)]
struct Counts {
    traces: usize,
    snapshots: usize,
    claims: usize,
    rearmed: usize,
}

fn replay(
    mut group: Group,
    grant: &Grant,
    steps: &[Step],
    policy: Policy,
    ends: [Status; 2],
    counts: &mut Counts,
) {
    // The oracle uses completion and consumption facts, not the group's own
    // status, wait or inbox. An acknowledgement covers only the claimed set.
    let members = MEMBERS.map(TaskId::from);
    let mut completed = [false; 2];
    let mut acknowledged = Vec::new();
    let mut claimed = Vec::new();
    let mut generation = 0;
    let mut waiting = false;
    let mut stopped = false;
    let mut verified = false;
    for &step in steps {
        match step {
            Step::Finish(i) => {
                let id = &members[i];
                let msg = notification(id, ends[i]);
                let stale = Envelope {
                    epoch: 0,
                    ..msg.clone()
                };
                assert_eq!(group.deliver(id, stale), Err(Error::Stale));
                assert!(group.deliver(id, msg.clone()).unwrap());
                assert!(!group.deliver(id, msg).unwrap());
                completed[i] = true;
            }
            Step::Join => {
                let result = group.join("join".into(), members.to_vec(), policy);
                if stopped {
                    assert_eq!(result, Err(Error::InvalidState));
                } else {
                    generation += 1;
                    assert_eq!(result, Ok(generation));
                    waiting = true;
                }
            }
            Step::VerifyFirst => {
                verified = completed[0] && ends[0] == Status::Succeeded;
                assert_eq!(
                    group.verify(&members[0], &"a-result".into()).is_ok(),
                    verified
                );
            }
            Step::Claim => {
                let ready = completed == [true, true]
                    || match policy {
                        Policy::All => false,
                        Policy::Any => completed.contains(&true),
                        Policy::FirstSuccess => {
                            verified || (completed[1] && ends[1] == Status::Succeeded)
                        }
                    };
                let result = group.claim(generation);
                if !waiting {
                    assert_eq!(result, Err(Error::Stale));
                } else if !ready {
                    assert_eq!(result, Ok(None));
                } else {
                    for (id, done) in members.iter().zip(completed) {
                        if done {
                            claimed.push(id.clone())
                        }
                    }
                    assert_eq!(result, Ok(Some(claimed.clone())));
                    assert_eq!(group.claim(generation), Ok(None));
                    counts.claims += 1;
                }
            }
            Step::Ack => {
                if claimed.is_empty() {
                    assert_eq!(group.ack(generation), Err(Error::Stale));
                } else {
                    group.ack(generation).unwrap();
                    assert_eq!(group.ack(generation), Err(Error::Stale));
                    acknowledged.append(&mut claimed);
                    waiting = false;
                }
            }
            Step::Steer => {
                assert_eq!(group.steer().is_ok(), !stopped);
                if waiting {
                    claimed.clear();
                    generation += 1;
                    assert_eq!(
                        group.join("join".into(), members.to_vec(), policy),
                        Ok(generation)
                    );
                    assert_eq!(group.claim(generation - 1), Err(Error::Stale));
                    assert_eq!(group.ack(generation - 1), Err(Error::Stale));
                    counts.rearmed += 1;
                }
            }
            Step::Stop => {
                group.stop();
                group.stop();
                stopped = true;
                waiting = false;
                claimed.clear();
            }
        }

        let bytes = group.snapshot().unwrap();
        group = Group::restore_authorized(&bytes, &"group".into(), &"parent".into(), 1, grant)
            .unwrap_or_else(|e| panic!("{policy:?} {ends:?} {steps:?} at {step:?}: {e:?}"));
        assert_eq!(group.snapshot().unwrap(), bytes);
        assert_eq!(
            group.can_finish(),
            !stopped && !waiting && completed == [true, true]
        );
        assert_eq!(group.can_downgrade(), !waiting && acknowledged.len() == 2);
        let usage = match completed {
            [false, false] => None,
            [true, true] => Some(10),
            _ => Some(5),
        };
        assert_eq!(group.usage().input, usage);
        assert_eq!(group.pending_claim().is_some(), !claimed.is_empty());
        if let Some((join, found)) = group.pending_claim() {
            assert_eq!(join.generation, generation);
            assert_eq!(found, claimed);
        }
        for (i, id) in members.iter().enumerate() {
            let status = if completed[i] {
                ends[i]
            } else if stopped {
                Status::Cancelling
            } else {
                Status::Running
            };
            assert_eq!(group.status(id), Some(status));
            assert_eq!(
                group.unread().any(|(task, _)| task == id),
                completed[i] && !acknowledged.contains(id)
            );
        }
        counts.snapshots += 1;
    }
    counts.traces += 1;
}

fn explore(steps: &mut [Step], start: usize, initial: &Group, grant: &Grant, counts: &mut Counts) {
    if start < steps.len() {
        for i in start..steps.len() {
            steps.swap(start, i);
            explore(steps, start + 1, initial, grant, counts);
            steps.swap(start, i);
        }
        return;
    }
    for policy in [Policy::All, Policy::Any, Policy::FirstSuccess] {
        for first in ENDS {
            for second in ENDS {
                replay(
                    initial.clone(),
                    grant,
                    steps,
                    policy,
                    [first, second],
                    counts,
                );
            }
        }
    }
}

fn main() {
    let grant = Grant {
        scope: Scope {
            reads: ["repo".into()].into(),
            ..Scope::default()
        },
        concurrency: 2,
        budget: 2,
        allow_coding: false,
        allow_external: false,
    };
    let group = initial(&grant);
    let mut steps = [
        Step::Finish(0),
        Step::Finish(1),
        Step::Join,
        Step::Claim,
        Step::Ack,
        Step::Steer,
        Step::Stop,
        Step::VerifyFirst,
    ];
    let mut counts = Counts::default();
    explore(&mut steps, 0, &group, &grant, &mut counts);
    assert_eq!((counts.claims, counts.rearmed), (146_496, 317_904));
    assert_eq!((counts.traces, counts.snapshots), (1_935_360, 15_482_880));
    println!(
        "traces={} snapshots={} claims={} rearmed={}",
        counts.traces, counts.snapshots, counts.claims, counts.rearmed
    );
}
