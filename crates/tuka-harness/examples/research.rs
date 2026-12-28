//! P11 scheduling diagnostic. Runs real threads and kernel transitions with
//! fixed service times, synthetic token counts and deliberate reporting errors.
//! No model, repository or external tool is used.
use serde_json::json;
use std::{
    collections::BTreeSet,
    sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tuka_harness::{
    Engine, Result,
    message::*,
    orchestration::{scope::Scope, *},
    runner::{Host, run},
    state::*,
    usage::Usage,
};

#[derive(Default)]
struct Parent {
    usage: Usage,
    calls: usize,
    waiting_calls: usize,
}

fn model(id: &str) -> Usage {
    struct Script;
    impl Host for Script {
        fn execute(&mut self, step: Transition) -> Result<Input> {
            Ok(match step.action {
                Action::Generate => {
                    thread::sleep(Duration::from_millis(2));
                    Input::Model {
                        completion: Completion {
                            usage: Usage {
                                input: Some(96),
                                output: Some(16),
                                cache_read: Some(64),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                    }
                }
                Action::Persist {
                    write: Write::Model,
                } => Input::Committed {
                    revision: step.revision + 1,
                },
                _ => panic!("unexpected action"),
            })
        }
    }
    let mut e = Engine::new(id.into(), 1, 0, 1).unwrap();
    assert_eq!(run(&mut e, &mut Script).unwrap(), Action::Finished);
    assert_eq!(e.calls(), 1);
    e.usage()
}

impl Parent {
    fn generate(&mut self, group: &Group) {
        if !group.can_finish() {
            self.waiting_calls += 1;
        }
        self.calls += 1;
        self.usage.add(model("parent"));
    }
}

// A bit denotes a client whose fixture violates the shared protocol. Each
// worker reads its assigned client and the common specification independently.
#[derive(Clone, Copy)]
struct Sample {
    versions: [u8; 2],
    invert: u8,
}

impl Sample {
    fn read(self, mask: u8, reviewer: bool) -> u8 {
        thread::sleep(Duration::from_millis(6));
        let mut findings = 0;
        for (index, version) in self.versions.into_iter().enumerate() {
            if version != 1 {
                findings |= 1 << index;
            }
        }
        if !reviewer {
            findings ^= self.invert;
        }
        findings & mask
    }
}

fn main() {
    let mode = std::env::args().nth(1).expect("serial, parallel or review");
    assert!(matches!(mode.as_str(), "serial" | "parallel" | "review"));
    let mut wall = vec![];
    let mut path = vec![];
    let mut parent = Parent::default();
    let mut children = Usage::default();
    let peak = AtomicUsize::new(0);
    let active = AtomicUsize::new(0);
    let (mut missed, mut spurious, mut reads, mut repeated, mut simple_delegations) =
        (0, 0, 0, 0, 0);
    let mut evidence = 0;
    // 20 real sequential runs per strategy and seed. Repeat the same
    // fixtures including one false negative and one false positive.
    for _ in 0..20 {
        for (versions, invert, expected, simple) in [
            ([1, 1], 0, 0, false),
            ([0, 1], 0, 1, false),
            ([1, 2], 0, 2, false),
            ([2, 2], 1, 3, false),
            ([1, 1], 2, 0, false),
            ([1, 1], 0, 0, true),
        ] {
            let sample = Sample { versions, invert };
            let scope = Scope {
                reads: ["protocol".to_owned()].into(),
                ..Default::default()
            };
            let grant = Grant {
                scope: scope.clone(),
                allow_coding: false,
                allow_external: false,
                concurrency: 2,
                budget: 3,
            };
            let start = Instant::now();
            let mut group = Group::new("group".into(), "parent".into(), 1, grant).unwrap();
            let mut inputs = Vec::new();
            let mut critical = Duration::ZERO;
            let mut findings = 0;
            let mut delegated = false;
            let segment = Instant::now();
            parent.generate(&group);
            critical += segment.elapsed();
            if mode == "serial" || simple {
                inputs.push("protocol");
                for (id, mask) in [("desktop", 1), ("android", 2)] {
                    if simple && mask == 2 {
                        break;
                    }
                    inputs.push(id);
                    let before = Instant::now();
                    findings |= sample.read(mask, false);
                    critical += before.elapsed();
                }
                peak.fetch_max(1, Ordering::Relaxed);
            } else {
                for review in [false, true] {
                    if review && mode != "review" {
                        break;
                    }
                    let jobs = if review {
                        vec![("review", 3)]
                    } else {
                        vec![("desktop", 1), ("android", 2)]
                    };
                    let gate = Barrier::new(jobs.len());
                    delegated = true;
                    let mut attempts = vec![];
                    for (id, mask) in &jobs {
                        let id = *id;
                        group
                            .spawn(
                                &"parent".into(),
                                TaskSpec {
                                    id: id.into(),
                                    session: Some(id.into()),
                                    role: id.into(),
                                    objective: "audit".into(),
                                    kind: if review {
                                        Kind::Reviewer
                                    } else {
                                        Kind::Research
                                    },
                                    scope: scope.clone(),
                                    budget: 1,
                                    dependencies: if review {
                                        vec!["desktop".into(), "android".into()]
                                    } else {
                                        vec![]
                                    },
                                    lifetime: Lifetime::Attached,
                                    requires_verification: true,
                                },
                            )
                            .unwrap();
                        attempts.push((id, *mask, group.start(&id.into()).unwrap()));
                        inputs.push("protocol");
                        if mask & 1 != 0 {
                            inputs.push("desktop");
                        }
                        if mask & 2 != 0 {
                            inputs.push("android");
                        }
                    }
                    let generation = group
                        .join(
                            "wait".into(),
                            jobs.iter().map(|(id, _)| (*id).into()).collect(),
                            Policy::All,
                        )
                        .unwrap();
                    assert!(group.claim(generation).unwrap().is_none());
                    let mut longest = Duration::ZERO;
                    let mut detected = 0;
                    thread::scope(|threads| {
                        let work: Vec<_> = attempts
                            .iter()
                            .map(|&(id, mask, attempt)| {
                                let (active, peak, gate) = (&active, &peak, &gate);
                                threads.spawn(move || {
                                    let concurrency = active.fetch_add(1, Ordering::SeqCst) + 1;
                                    peak.fetch_max(concurrency, Ordering::SeqCst);
                                    gate.wait();
                                    let before = Instant::now();
                                    let usage = model(id);
                                    let result = sample.read(mask, review);
                                    active.fetch_sub(1, Ordering::SeqCst);
                                    (id, attempt, result, usage, before.elapsed())
                                })
                            })
                            .collect();
                        for task in work {
                            let (id, attempt, result, usage, duration) = task.join().unwrap();
                            longest = longest.max(duration);
                            detected |= result;
                            let source = MessageId(format!("{id}-{result}"));
                            let msg = Envelope {
                                parent: "parent".into(),
                                epoch: 1,
                                task: id.into(),
                                attempt,
                                seq: 1,
                                message: id.into(),
                                result: Some(source.clone()),
                                status: Status::Succeeded,
                                usage,
                            };
                            assert!(group.deliver(&id.into(), msg.clone()).unwrap());
                            assert!(!group.deliver(&id.into(), msg).unwrap());
                            group.verify(&id.into(), &source).unwrap();
                            evidence += 1;
                        }
                    });
                    critical += longest;
                    findings = detected;
                    assert_eq!(group.claim(generation).unwrap().unwrap().len(), jobs.len());
                    assert!(group.claim(generation).unwrap().is_none());
                    group.ack(generation).unwrap();
                }
            }
            let segment = Instant::now();
            parent.generate(&group);
            critical += segment.elapsed();
            let elapsed = start.elapsed();
            assert!(group.can_finish() && group.unread().next().is_none());
            children.add(group.usage());
            missed += (expected & !findings).count_ones();
            spurious += (findings & !expected).count_ones();
            reads += inputs.len();
            repeated += inputs.len() - inputs.iter().collect::<BTreeSet<_>>().len();
            if simple {
                simple_delegations += usize::from(delegated);
            } else {
                wall.push(elapsed.as_nanos());
                path.push(critical.as_nanos());
            }
        }
    }
    assert_eq!(parent.waiting_calls, 0);
    assert_eq!(simple_delegations, 0);
    assert_eq!(parent.calls, 240);
    assert_eq!(children.input.unwrap_or(0), evidence * 96);
    assert_eq!(
        (missed, spurious),
        if mode == "review" { (0, 0) } else { (20, 20) }
    );
    let overhead: Vec<_> = wall.iter().zip(&path).map(|(w, p)| w - p).collect();
    println!(
        "{}",
        json!({"strategy":mode,"wall_ns":wall,"critical_ns":path,"other_ns":overhead,
        "peak_workers":peak.load(Ordering::SeqCst),"parent_calls":parent.calls,"waiting_calls":parent.waiting_calls,
        "parent_usage":parent.usage,"child_usage":children,"proofs":evidence,"reads":reads,"repeated":repeated,
        "missed":missed,"spurious":spurious,"simple_delegations":simple_delegations})
    );
}
