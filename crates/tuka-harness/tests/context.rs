mod common;
use common::observe;
use serde_json::json;
use tuka_harness::{Error, context::budget::*};

#[test]
fn input_budget() {
    let limits = Limits {
        context: 1024,
        input: 1500,
        output: 400,
        override_input: 900,
    };
    let budget = limits.resolve(1000, 0.9, 1200);
    assert_eq!(
        budget,
        Budget {
            input: Some(900),
            output: 400,
            threshold: 810
        }
    );
    assert_eq!(budget.preflight(901), Err(Error::Budget));
    assert!(budget.preflight(900).is_ok());
    let measured = 167;
    for threshold in [0, 166, 167, 168] {
        let b = Limits::default().resolve(1024, 0.9, threshold);
        assert_eq!(b.input, None);
        observe(
            "CTX-001",
            "threshold",
            json!({"budget":measured,"threshold":threshold,"calls":u8::from(b.should_compact(measured))}),
        );
    }
}
