use android_bff::domain::stock_rank::{
    normalize_name_filter, parse_distinct_code, resolve_target_date,
};
use android_bff::domain::stocks::{validate_stocks, StockEntry};

#[test]
fn stock_validation_rejects_invalid_code() {
    let err = validate_stocks(&[StockEntry {
        code: "abc".to_string(),
        count: Some(1),
    }])
    .expect_err("invalid code should fail");
    assert_eq!(err.status, axum::http::StatusCode::BAD_REQUEST);
}

#[test]
fn stock_validation_rejects_negative_count() {
    let err = validate_stocks(&[StockEntry {
        code: "sz000001".to_string(),
        count: Some(-1),
    }])
    .expect_err("negative count should fail");
    assert_eq!(err.status, axum::http::StatusCode::BAD_REQUEST);
}

#[test]
fn rank_date_requires_yyyy_mm_dd_when_present() {
    let err = resolve_target_date(Some("2026/01/01")).expect_err("invalid date");
    assert_eq!(err.status, axum::http::StatusCode::BAD_REQUEST);
}

#[test]
fn distinct_code_defaults_to_true() {
    assert!(parse_distinct_code(None));
    assert!(parse_distinct_code(Some("true")));
    assert!(!parse_distinct_code(Some("false")));
}

#[test]
fn rank_name_filter_is_trimmed_and_length_limited() {
    assert_eq!(
        normalize_name_filter(Some("  平安  ")).expect("valid filter"),
        Some("平安".to_string())
    );
    assert_eq!(
        normalize_name_filter(Some("   ")).expect("blank filter"),
        None
    );

    let err = normalize_name_filter(Some(&"股".repeat(51))).expect_err("filter too long");
    assert_eq!(err.status, axum::http::StatusCode::BAD_REQUEST);
}
