use std::fs;

#[test]
fn realtime_endpoint_is_explicitly_excluded() {
    let spec_path = "specs/001-migrate-android-apis/contracts/mobile-api.openapi.yaml";
    let content = fs::read_to_string(spec_path).expect("read contract");

    assert!(content.contains("excludes /api/mobile/realtime"));
    assert!(!content.contains("/api/mobile/realtime:"));
}
