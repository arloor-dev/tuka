//! In-memory journal. Run separately from other workloads with
//! cargo test --release -p tuka-runtime runtime_perf_ -- --ignored --nocapture
use super::*;
use crate::message::{Media, Replay};
use std::{hint::black_box, time::Instant};

struct Fixture(Vec<Entry>);
impl Journal for Fixture {
    fn read(&self, _: &Scope) -> Result<Vec<Entry>> {
        Ok(self.0.clone())
    }
    fn append(&self, _: &Scope, _: &Entry) -> Result<()> {
        unreachable!()
    }
    fn resolve_media(&self, _: &Scope, _: &Media, _: usize) -> Result<Vec<u8>> {
        Ok(vec![0; 4096])
    }
}

fn transcript(kind: &str, n: usize) -> Session {
    let scope = Scope {
        app: "bench".into(),
        session: "s".into(),
        user: "u".into(),
        agent: "main".into(),
    };
    let mut entries = Vec::new();
    let mut append = |run: usize, change| {
        let revision = entries.len() as u64 + 1;
        entries.push(Entry {
            scope: scope.clone(),
            revision,
            time_ms: revision,
            id: MessageId(format!("e{revision}")),
            run: RunId(format!("r{run}")),
            inherited_from: None,
            change,
        });
    };
    let tools = matches!(kind, "tools" | "signed" | "switch");
    for i in 0..n / if tools { 4 } else { 2 } {
        let mut message = crate::user_message("u".repeat(512));
        if kind == "images" && i % 10 == 0 {
            message.blocks.push(
                Content::Media(Media {
                    name: "frame".into(),
                    mime: "image/png".into(),
                    uri: format!("tuka-media://{i}"),
                    processing: None,
                    bytes: vec![],
                })
                .into(),
            );
        }
        append(
            i,
            Change::User {
                message,
                model: "mock".into(),
                origin: Default::default(),
                prefix: "p".into(),
                frozen: None,
                declarations: "d".into(),
                snapshots: vec![],
            },
        );
        let answer = |blocks| Change::Model {
            message: Message {
                role: Role::Assistant,
                blocks,
            },
            context: vec![],
            finish: Finish::Answer,
            usage: Usage::default(),
        };
        if tools {
            let call = Call {
                id: "repeat".into(),
                name: "read".into(),
                arguments: r#"{"n":9007199254740993}"#.into(),
            };
            let output = Output {
                id: call.id.clone(),
                name: call.name.clone(),
                body: format!("\"{}\"", "x".repeat(1024)),
                aborted: false,
                media: vec![],
            };
            let mut block = crate::message::Block::from(Content::Call(call));
            if kind != "tools" {
                block.replay = Some(Replay {
                    provider: "same".into(),
                    version: 1,
                    bytes: vec![42; 512],
                });
            }
            append(
                i,
                answer(vec![Content::Text("checking".into()).into(), block]),
            );
            append(
                i,
                Change::Results {
                    message: Message {
                        role: Role::Tool,
                        blocks: vec![Content::Result(output).into()],
                    },
                    edits: vec![],
                    outcomes: vec![Outcome::Continue],
                },
            );
        }
        append(i, answer(vec![Content::Text("a".repeat(512)).into()]));
    }
    if kind == "summary" {
        append(
            n,
            Change::Summary {
                through: (n * 4 / 5) as u64,
                idle: None,
                event_count: 0,
                budget_before: None,
                budget_after: None,
                live_head: None,
                message: crate::user_message("summary"),
                usage: Usage::default(),
            },
        );
    }
    Session::open(scope, Arc::new(Fixture(entries))).unwrap()
}

// Identity only, never dereference a pointer. With these aligned fixtures
// each surviving string or buffer in the result has one source in the input.
// Exclude Vec headers, capacities and allocator overhead from the byte count.
fn payloads(view: &[Message]) -> Vec<(*const u8, usize)> {
    let mut parts = vec![];
    let mut add = |s: &[u8]| parts.push((s.as_ptr(), s.len()));
    for block in view.iter().flat_map(|m| &m.blocks) {
        match &block.content {
            Content::Text(s) => add(s.as_bytes()),
            Content::Call(c) => {
                add(c.id.0.as_bytes());
                add(c.name.as_bytes());
                add(c.arguments.as_bytes());
            }
            Content::Result(r) => {
                add(r.id.0.as_bytes());
                add(r.name.as_bytes());
                add(r.body.as_bytes());
            }
            Content::Media(m) => {
                add(m.name.as_bytes());
                add(m.mime.as_bytes());
                add(m.uri.as_bytes());
                add(&m.bytes);
            }
            _ => unreachable!("unexpected fixture payload"),
        }
        if let Some(r) = &block.replay {
            add(r.provider.as_bytes());
            add(&r.bytes);
        }
    }
    parts
}

#[test]
#[ignore = "release benchmark"]
fn runtime_perf_history() {
    for n in [100, 1000, 10000] {
        for kind in ["text", "tools", "signed", "switch", "images", "summary"] {
            let route = Route {
                provider: if kind == "switch" { "other" } else { "same" }.into(),
                model: "mock".into(),
                signed_parts: kind == "signed",
            };
            let session = transcript(kind, n);
            let mut samples = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
            let mut payload = 0;
            for sample in 0..33 {
                let t = Instant::now();
                let mut view = session.project(&route, session.entries().len()).unwrap();
                let project = t.elapsed().as_nanos();
                if sample == 0 {
                    payload = serde_json::to_vec(&view).unwrap().len();
                    if kind == "switch" {
                        assert!(
                            view.iter()
                                .flat_map(|m| &m.blocks)
                                .all(|b| b.replay.is_none())
                        )
                    }
                }
                // Isolate replay on an already materialized input. This is a
                // separate measurement, not a term to add to project.
                let input = view.clone();
                let before = payloads(&input);
                let t = Instant::now();
                let aligned = replay_owned(input, &route.provider, route.replay_policy()).unwrap();
                let align = t.elapsed().as_nanos();
                assert_eq!(view, aligned);
                let after = payloads(&aligned);
                assert_eq!(before.len(), after.len());
                let copied = before
                    .into_iter()
                    .zip(after)
                    .map(|((p, len), (q, size))| {
                        assert_eq!(len, size);
                        if p == q { 0 } else { size as u128 }
                    })
                    .sum::<u128>();
                let t = Instant::now();
                session.hydrate(&mut view).unwrap();
                let hydrate = t.elapsed().as_nanos();
                black_box(&view);
                if sample >= 3 {
                    for (v, value) in samples.iter_mut().zip([project, align, hydrate, copied]) {
                        v.push(value)
                    }
                }
            }
            for (metric, mut times) in [
                "project_ns",
                "replay_ns",
                "hydrate_ns",
                "replay_copied_bytes",
            ]
            .into_iter()
            .zip(samples)
            {
                times.sort_unstable();
                println!(
                    "PERF history/{kind}/{n} {metric} {} {} payload_bytes={payload}",
                    times[14], times[28]
                );
            }
        }
    }
}

#[test]
#[ignore = "release benchmark"]
fn runtime_perf_restore() {
    for n in [100, 1000, 10000] {
        for kind in ["text", "tools", "signed", "summary"] {
            let session = transcript(kind, n);
            let mut times = Vec::new();
            for i in 0..33 {
                let entries = session.entries().to_vec();
                let scope = session.scope().clone();
                let start = Instant::now();
                let restored = Session::restore(scope, entries).unwrap();
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(restored.revision(), session.revision());
                black_box(&restored);
                if i >= 3 {
                    times.push(elapsed)
                }
            }
            times.sort_unstable();
            println!(
                "PERF history/{kind}/{n} restore_ns {} {}",
                times[14], times[28]
            );
        }
    }
}
