# Test Coverage Checklist: TLS Support with Secret-managed Certificates

**Purpose**: Trace functional and testing requirements to automated coverage  
**Created**: 2026-03-03  
**Feature**: [spec.md](../spec.md)

## Requirement-to-Test Traceability

- [x] FR-001 covered by:
  `tests/e2e/mobile_tls_access_flow_test.rs::tls_e2e_https_access_succeeds_and_http_is_rejected`
- [x] FR-002 covered by:
  `tests/contract/tls_secret_rotation_contract_test.rs::deploy_manifest_contains_tls_secret_mount_contract`
- [x] FR-003 covered by:
  `tests/unit/tls_runtime_mode_test.rs::tls_mode_enabled_with_valid_fixture`
- [x] FR-004 covered by:
  `tests/unit/tls_validation_failure_test.rs` and `tests/e2e/mobile_tls_invalid_material_flow_test.rs`
- [x] FR-005 covered by:
  `tests/e2e/mobile_tls_access_flow_test.rs::tls_e2e_https_access_succeeds_and_http_is_rejected`
- [x] FR-006 covered by:
  `tests/e2e/mobile_tls_rotation_flow_test.rs::tls_e2e_rotation_changes_fingerprint_and_keeps_service_available`
- [x] FR-007 covered by:
  `specs/002-tls-secret-support/quickstart.md` and `specs/002-tls-secret-support/contracts/tls-runtime-contract.yaml`
- [x] FR-008 covered by:
  `tests/unit/tls_runtime_mode_test.rs::tls_mode_defaults_to_compatibility`

## Testing Requirement Traceability

- [x] TR-001 covered by:
  `tests/unit/tls_runtime_mode_test.rs`, `tests/unit/tls_validation_failure_test.rs`,
  `tests/unit/tls_rotation_validation_test.rs`
- [x] TR-002 covered by:
  `tests/e2e/mobile_tls_access_flow_test.rs`
- [x] TR-003 covered by:
  `tests/contract/tls_startup_failure_contract_test.rs` and `tests/e2e/mobile_tls_invalid_material_flow_test.rs`
- [x] TR-004 covered by:
  `tests/e2e/mobile_tls_rotation_flow_test.rs` and `tests/contract/tls_secret_rotation_contract_test.rs`

## Quality Gates

- [x] `cargo fmt --all --check` passed
- [x] `cargo clippy --all-targets --all-features -- -D warnings` passed
- [x] `cargo test --all-targets` passed
