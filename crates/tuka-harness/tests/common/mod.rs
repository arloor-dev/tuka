use serde_json::Value;

/// Only synthetic fields explicitly selected at the observation point.
pub fn observe(case: &str, kind: &str, payload: Value) {
    println!("HARNESS_V1 {case} {kind} {payload}");
}
