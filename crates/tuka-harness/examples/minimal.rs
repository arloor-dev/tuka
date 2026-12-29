//! Offline model → tool → model. The second call reads committed output.
use tuka_harness::{
    Engine, Error, Result,
    runner::{Host, run},
    state::*,
    tool::{Invocation, Outcome},
};

#[derive(Default)]
struct Fixture {
    committed: Vec<Write>,
    result: Option<u32>,
    requests: u32,
}

impl Host for Fixture {
    fn execute(&mut self, ready: Transition) -> Result<Input> {
        match ready.action {
            Action::Generate => {
                self.requests += 1;
                let mut completion = Completion::default();
                if self.requests == 1 {
                    completion.calls.push(Invocation {
                        id: "read".into(),
                        parallel: false,
                    });
                } else {
                    assert_eq!(self.committed, [Write::Model, Write::Results]);
                    assert_eq!(self.result, Some(42));
                }
                Ok(Input::Model { completion })
            }
            Action::Persist { write } => {
                self.committed.push(write);
                Ok(Input::Committed {
                    revision: ready.revision + 1,
                })
            }
            Action::Dispatch { indices } => {
                assert_eq!(self.committed, [Write::Model]);
                assert_eq!(indices, [0]);
                self.result = Some(42);
                Ok(Input::Returned {
                    id: "read".into(),
                    outcome: Outcome::Continue,
                })
            }
            _ => Err(Error::InvalidState),
        }
    }
}

fn main() -> Result<()> {
    let mut engine = Engine::new("fixture".into(), 0, 0, 0)?;
    let mut host = Fixture::default();
    assert_eq!(run(&mut engine, &mut host)?, Action::Finished);
    assert_eq!(host.requests, 2);
    println!(
        "{} requests, {} commits, result {}",
        host.requests,
        host.committed.len(),
        host.result.unwrap()
    );
    Ok(())
}
