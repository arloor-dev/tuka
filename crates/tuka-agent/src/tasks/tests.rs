//! Common deterministic fixtures for task lifecycle, delivery and benchmarks.
mod benchmarks;
mod delivery_cases;
mod workers;
use super::*;
use std::{cell::Cell, hint::black_box, sync::Barrier, time::Instant};
use tuka_provider::{Config, Profile, Provider, Token};
use tuka_runtime::{
    Entry, Finish, Model, ModelContext, Origin, Prefix, Purpose, message::Call, user_message,
};
use tuka_tools::{CodingTools, skills::Sources};

#[derive(Clone, Copy, Default)]
struct Sample {
    wait: u128,
    hold: u128,
    serialize: u128,
    bytes: usize,
    scanned: usize,
    parsed: usize,
    put: u128,
}
thread_local! { static SAMPLE: Cell<Sample> = Cell::default(); }
fn record(f: impl FnOnce(&mut Sample)) {
    let mut s = SAMPLE.get();
    f(&mut s);
    SAMPLE.set(s);
}
pub(super) struct Hold(Instant);
impl Hold {
    pub(super) fn acquired(start: Instant) -> Self {
        record(|s| s.wait += start.elapsed().as_nanos());
        Self(Instant::now())
    }
}
impl Drop for Hold {
    fn drop(&mut self) {
        record(|s| s.hold += self.0.elapsed().as_nanos())
    }
}
pub(super) fn serialized(t: Instant, len: usize) {
    record(|s| {
        s.serialize += t.elapsed().as_nanos();
        s.bytes += len
    });
}
pub(super) fn scanned(n: usize) {
    record(|s| s.scanned += n)
}
pub(super) fn parsed() {
    record(|s| s.parsed += 1)
}

fn scope() -> Scope {
    Scope {
        app: "test".into(),
        user: "u".into(),
        session: "s".into(),
        agent: "main".into(),
    }
}
fn provider() -> Arc<Provider> {
    Arc::new(
        Provider::new(
            Config::new(
                Profile::Responses,
                "http://127.0.0.1:1/v1",
                "fixture",
                "mock",
            ),
            Arc::new(Token("fixture".into())),
        )
        .unwrap(),
    )
}
fn coding(dir: &tempfile::TempDir) -> CodingAgent {
    coding_with(dir, provider())
}
fn coding_with(dir: &tempfile::TempDir, model: Arc<dyn Model>) -> CodingAgent {
    let root = dir.path().canonicalize().unwrap();
    let snapshot = Sources {
        roots: vec![root.clone()],
        ..Default::default()
    }
    .freeze(None, "")
    .unwrap();
    CodingAgent::new(model, CodingTools::new(&root), &snapshot, false, 8).unwrap()
}
fn caller(i: usize) -> Caller {
    // Reuse call IDs across batches. Each run stays below both quotas.
    Caller {
        run: RunId(format!("run{}", i / 16)),
        anchor: MessageId(format!("model{}", i / 16)),
        call: CallId(format!("call{}", i % 16)),
    }
}
fn reserve(state: &mut State, i: usize) -> TaskId {
    let id = TaskId(format!("task{i}"));
    state
        .reserve(
            id.clone(),
            caller(i),
            true,
            8,
            &Work::Coding(Task::default()),
        )
        .unwrap();
    state.begin(&id).unwrap();
    id
}

fn fixture(events: usize, count: usize, mode: &str) -> (State, Session) {
    let mut state = State::new(scope());
    let mut entries = Vec::new();
    let mut push = |run: &RunId, id: String, change| {
        let revision = entries.len() as u64 + 1;
        entries.push(Entry {
            scope: scope(),
            id: MessageId(id),
            revision,
            time_ms: revision,
            run: run.clone(),
            change,
            inherited_from: None,
        });
    };
    let input = || Change::User {
        message: user_message("fixture"),
        model: "mock".into(),
        prefix: "p".into(),
        declarations: "d".into(),
        frozen: None,
        origin: Origin {
            async_tasks: true,
            ..Default::default()
        },
        snapshots: vec![],
    };
    let model = |blocks, context| Change::Model {
        message: Message {
            role: Role::Assistant,
            blocks,
        },
        finish: Finish::Answer,
        usage: Usage::default(),
        context,
    };
    let mut n = 0;
    for first in (0..count).step_by(16) {
        let creator = caller(first);
        let run = &creator.run;
        push(run, format!("input{first}"), input());
        let (mut calls, mut results, mut ids) = (vec![], vec![], vec![]);
        for i in first..(first + 16).min(count) {
            let id = reserve(&mut state, i);
            let call = Call {
                id: caller(i).call,
                name: "coding_agent".into(),
                arguments: "{}".into(),
            };
            let receipt = state.jobs[&id].receipt();
            results.push(
                Content::Result(Output {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    body: receipt.to_string(),
                    aborted: false,
                    media: vec![],
                })
                .into(),
            );
            calls.push(Content::Call(call).into());
            state
                .finish(&id, Err(Error::Cancelled), Usage::default())
                .unwrap();
            let job = state.jobs.get_mut(&id).unwrap();
            job.view.started_at = i as u64;
            job.view.finished_at = Some(i as u64 + 1);
            if mode == "imported" {
                job.saved = Some(state::Saved {
                    receipt: format!("receipt{first}"),
                    notice: format!("notice{i}"),
                    ack: String::new(),
                    checkpoint: String::new(),
                    reminded: String::new(),
                });
            }
            ids.push(id);
        }
        push(run, creator.anchor.0, model(calls, vec![]));
        push(
            run,
            format!("receipt{first}"),
            Change::Results {
                outcomes: vec![Outcome::Continue; results.len()],
                edits: vec![],
                message: Message {
                    role: Role::Tool,
                    blocks: results,
                },
            },
        );
        let context = if mode == "ack" {
            vec![ModelContext {
                source: "tuka_async_delivery".into(),
                message: user_message("notices"),
                metadata: json!({"terminal":ids,"tasks":ids,"tuka_async_delivery":ids,"checkpoint":"","reminded_input":"","reminded_tasks":[]}),
            }]
        } else {
            vec![]
        };
        push(
            run,
            format!("done{first}"),
            model(vec![Content::Text("done".into()).into()], context),
        );
        n += 4;
    }
    while n + 2 <= events {
        let run = RunId(format!("pad{n}"));
        push(&run, format!("u{n}"), input());
        push(
            &run,
            format!("m{n}"),
            model(vec![Content::Text("x".repeat(256)).into()], vec![]),
        );
        n += 2;
    }
    if mode == "summary" {
        push(
            &"summary".into(),
            "checkpoint".into(),
            Change::Summary {
                through: n as u64,
                live_head: None,
                budget_before: None,
                budget_after: None,
                event_count: n as u64,
                idle: None,
                message: user_message("summary"),
                usage: Usage::default(),
            },
        );
    }
    if mode == "fork" {
        entries.last_mut().unwrap().inherited_from = Some("parent".into())
    }
    entries.push(Entry {
        scope: scope(),
        revision: entries.len() as u64 + 1,
        run: "current".into(),
        id: "input".into(),
        time_ms: 40000,
        inherited_from: None,
        change: input(),
    });
    let session = Session::restore(scope(), entries).unwrap();
    (state, session)
}
fn delivery(tasks: &Tasks, s: &Session) -> Result<Option<ModelContext>> {
    tasks.delivery(
        &RunContext {
            scope: s.scope(),
            run: &"current".into(),
            origin: Origin {
                async_tasks: true,
                ..Default::default()
            },
            cancel: &CancellationToken::new(),
            turn_cancel: None,
        },
        s,
        8,
    )
}
