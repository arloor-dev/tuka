---

description: "Task list for implementing TLS support with Kubernetes Secret-managed cert/key"
---

# Tasks: TLS Support with Secret-managed Certificates

**Input**: Design documents from `/specs/002-tls-secret-support/`
**Prerequisites**: plan.md (required), spec.md (required), research.md, data-model.md, contracts/, quickstart.md

**Tests**: Unit tests and end-to-end tests are MANDATORY for every user story. Contract tests are required for runtime and deployment compatibility checks.

**Organization**: Tasks are grouped by user story to enable independent implementation and validation.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: Can run in parallel (different files, no dependencies)
- **[Story]**: Maps to user story (`[US1]`, `[US2]`, `[US3]`)
- Include exact file paths in each task description

## Phase 1: Setup (Shared Infrastructure)

**Purpose**: Prepare TLS implementation scaffolding, dependencies, and shared test assets.

- [X] T001 Add TLS runtime dependencies and test-only TLS fixture dependencies in `Cargo.toml`
- [X] T002 [P] Add TLS runtime environment variable examples (`TLS_ENABLED`, `TLS_CERT_PATH`, `TLS_KEY_PATH`) in `.env.example`
- [X] T003 [P] Add shared TLS fixture/certificate helper utilities in `tests/common/tls.rs`
- [X] T004 [P] Add TLS fixture data documentation and placeholder structure in `tests/fixtures/tls/README.md`
- [X] T005 [P] Register TLS test helper module exports in `tests/common/mod.rs`

---

## Phase 2: Foundational (Blocking Prerequisites)

**Purpose**: Build shared TLS runtime primitives and deployment baseline required by all user stories.

**⚠️ CRITICAL**: No user story work starts before this phase is complete.

- [X] T006 Create TLS runtime configuration and validation models in `src/app/tls.rs`
- [X] T007 [P] Wire TLS module exposure in `src/app/mod.rs` and `src/lib.rs`
- [X] T008 Implement certificate/key file loading and PEM parsing helpers in `src/app/tls.rs`
- [X] T009 Implement TLS/non-TLS startup branching and listener bootstrap integration in `src/main.rs`
- [X] T010 [P] Add TLS startup error variants and mapping in `src/app/error.rs`
- [X] T011 [P] Wire new TLS test modules in `tests/unit_suite.rs`, `tests/contract_suite.rs`, and `tests/e2e_suite.rs`
- [X] T012 Add baseline Kubernetes TLS env and Secret volume scaffolding in `deploy/k8s/stock-mobile-api.yaml`
- [X] T013 Add shared structured TLS event logging helpers in `src/app/tls.rs`

**Checkpoint**: Foundational TLS platform complete; user stories can begin.

---

## Phase 3: User Story 1 - Secure API access over HTTPS (Priority: P1) 🎯 MVP

**Goal**: Serve mobile API over HTTPS with valid cert/key from Kubernetes Secret, while keeping explicit compatibility mode support.

**Independent Test**: With TLS enabled and valid cert/key, `https://.../healthz` and one mobile API endpoint succeed; `http://.../healthz` is rejected.

### Tests for User Story 1 (MANDATORY) ✅

- [X] T014 [P] [US1] Add unit tests for TLS mode parsing and valid HTTPS runtime config in `tests/unit/tls_runtime_mode_test.rs`
- [X] T015 [P] [US1] Add contract test for runtime mode guarantees in `tests/contract/mobile_tls_runtime_contract_test.rs`
- [X] T016 [P] [US1] Add end-to-end HTTPS success + HTTP rejection flow test in `tests/e2e/mobile_tls_access_flow_test.rs`

### Implementation for User Story 1

- [X] T017 [US1] Implement HTTPS listener creation with Secret-mounted cert/key inputs in `src/main.rs` and `src/app/tls.rs`
- [X] T018 [US1] Ensure API routing behavior remains unchanged under TLS transport in `src/app/router.rs` and `src/api/mobile/mod.rs`
- [X] T019 [US1] Add runtime toggle handling for `TLS_ENABLED` compatibility mode in `src/main.rs`
- [X] T020 [US1] Update deployment/service port and probe behavior for TLS-enabled serving in `deploy/k8s/stock-mobile-api.yaml`
- [X] T021 [US1] Add structured startup success logging with certificate fingerprint in `src/main.rs` and `src/app/tls.rs`
- [X] T022 [US1] Update HTTPS success and plaintext rejection verification steps in `specs/002-tls-secret-support/quickstart.md`

**Checkpoint**: US1 independently functional and testable (MVP).

---

## Phase 4: User Story 2 - Fail fast on certificate configuration errors (Priority: P1)

**Goal**: Block readiness and startup on invalid TLS material with deterministic, diagnosable failure output.

**Independent Test**: Start with invalid cert/key inputs and verify process does not become ready while exposing clear failure reason codes/messages.

### Tests for User Story 2 (MANDATORY) ✅

- [X] T023 [P] [US2] Add unit tests for missing file, invalid PEM, key/cert mismatch, and expired cert paths in `tests/unit/tls_validation_failure_test.rs`
- [X] T024 [P] [US2] Add contract test for startup failure reason-code behavior in `tests/contract/tls_startup_failure_contract_test.rs`
- [X] T025 [P] [US2] Add end-to-end invalid TLS material startup-failure test in `tests/e2e/mobile_tls_invalid_material_flow_test.rs`

### Implementation for User Story 2

- [X] T026 [US2] Implement deterministic TLS validation reason codes/messages in `src/app/tls.rs`
- [X] T027 [US2] Enforce fail-fast process behavior when TLS validation fails in `src/main.rs`
- [X] T028 [US2] Ensure readiness/liveness configuration blocks invalid TLS rollout in `deploy/k8s/stock-mobile-api.yaml`
- [X] T029 [US2] Add structured failure logs with reason code and file-path context in `src/main.rs` and `src/app/tls.rs`
- [X] T030 [US2] Update invalid-cert troubleshooting and expected failure output in `specs/002-tls-secret-support/quickstart.md`
- [X] T031 [US2] Update failure-path decisions and residual risks in `specs/002-tls-secret-support/research.md`

**Checkpoint**: US2 independently functional and testable.

---

## Phase 5: User Story 3 - Controlled certificate rotation via Secret update (Priority: P2)

**Goal**: Support operational certificate rotation through Secret update + rollout restart without business code changes.

**Independent Test**: Run cert rotation flow (old cert -> Secret update -> rollout restart -> new cert observed) and validate API remains available.

### Tests for User Story 3 (MANDATORY) ✅

- [X] T032 [P] [US3] Add unit tests for certificate fingerprint extraction and rotation verification helpers in `tests/unit/tls_rotation_validation_test.rs`
- [X] T033 [P] [US3] Add contract test for Secret mount and rotation runtime contract in `tests/contract/tls_secret_rotation_contract_test.rs`
- [X] T034 [P] [US3] Add end-to-end certificate rotation flow test in `tests/e2e/mobile_tls_rotation_flow_test.rs`

### Implementation for User Story 3

- [X] T035 [US3] Finalize Secret read-only volume mount and TLS env wiring for rotation flow in `deploy/k8s/stock-mobile-api.yaml`
- [X] T036 [US3] Emit `tls_rotation_applied` startup event conventions with active certificate fingerprint in `src/main.rs` and `src/app/tls.rs`
- [X] T037 [US3] Add rollout-safe multi-replica rotation settings and comments in `deploy/k8s/stock-mobile-api.yaml`
- [X] T038 [US3] Align rotation guarantees and observability fields in `specs/002-tls-secret-support/contracts/tls-runtime-contract.yaml`
- [X] T039 [US3] Add operator rotation verification steps (including fingerprint comparison) in `specs/002-tls-secret-support/quickstart.md`
- [X] T040 [US3] Update rotation-related implementation notes in `specs/002-tls-secret-support/research.md`

**Checkpoint**: US3 independently functional and testable.

---

## Phase 6: Polish & Cross-Cutting Concerns

**Purpose**: Final hardening, traceability, and release-quality verification.

- [X] T041 [P] Add requirement-to-test traceability checklist in `specs/002-tls-secret-support/checklists/test-coverage.md`
- [X] T042 [P] Align plan references and final verification notes in `specs/002-tls-secret-support/plan.md`
- [X] T043 Run full verification (`cargo fmt --all --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`) and record results in `specs/002-tls-secret-support/quickstart.md`
- [X] T044 Update final implementation findings and remaining operational risks in `specs/002-tls-secret-support/research.md`
- [X] T045 [P] Re-validate requirements checklist completeness in `specs/002-tls-secret-support/checklists/requirements.md`

---

## Dependencies & Execution Order

### Phase Dependencies

- **Phase 1 (Setup)**: starts immediately.
- **Phase 2 (Foundational)**: depends on Phase 1 and blocks all user-story work.
- **Phase 3 (US1)**: depends on Phase 2 and is the MVP slice.
- **Phase 4 (US2)**: depends on Phase 2; recommended after US1 listener path is stable.
- **Phase 5 (US3)**: depends on Phase 2 and on having US1 TLS path + US2 validation behavior in place.
- **Phase 6 (Polish)**: depends on all targeted stories being complete.

### User Story Dependencies

- **US1 (P1)**: independent after foundational phase.
- **US2 (P1)**: independent in goal, but shares core TLS runtime files with US1.
- **US3 (P2)**: depends on TLS runtime and validation behavior established by US1 and US2.

### Within Each User Story

- Write unit/contract/e2e tests first and confirm they fail before implementation.
- Implement core runtime/data logic before deployment and documentation updates.
- Complete story checkpoint validation before moving focus to next priority.

---

## Parallel Execution Examples

### User Story 1

```bash
# Run US1 tests in parallel
Task: T014 [US1] tests/unit/tls_runtime_mode_test.rs
Task: T015 [US1] tests/contract/mobile_tls_runtime_contract_test.rs
Task: T016 [US1] tests/e2e/mobile_tls_access_flow_test.rs

# Split implementation work
Task: T017 [US1] src/main.rs + src/app/tls.rs
Task: T020 [US1] deploy/k8s/stock-mobile-api.yaml
```

### User Story 2

```bash
# Run US2 tests in parallel
Task: T023 [US2] tests/unit/tls_validation_failure_test.rs
Task: T024 [US2] tests/contract/tls_startup_failure_contract_test.rs
Task: T025 [US2] tests/e2e/mobile_tls_invalid_material_flow_test.rs

# Split implementation work
Task: T026 [US2] src/app/tls.rs
Task: T028 [US2] deploy/k8s/stock-mobile-api.yaml
```

### User Story 3

```bash
# Run US3 tests in parallel
Task: T032 [US3] tests/unit/tls_rotation_validation_test.rs
Task: T033 [US3] tests/contract/tls_secret_rotation_contract_test.rs
Task: T034 [US3] tests/e2e/mobile_tls_rotation_flow_test.rs

# Split implementation work
Task: T035 [US3] deploy/k8s/stock-mobile-api.yaml
Task: T036 [US3] src/main.rs + src/app/tls.rs
```

---

## Implementation Strategy

### MVP First (US1)

1. Complete Phase 1 and Phase 2.
2. Complete US1 and pass its unit/contract/e2e tests.
3. Validate HTTPS success and HTTP rejection behavior.
4. Demo secure transport baseline before moving to failure/rotation hardening.

### Incremental Delivery

1. Deliver US1 (HTTPS + compatibility mode).
2. Deliver US2 (fail-fast invalid cert behavior).
3. Deliver US3 (Secret-based rotation flow).
4. Finish cross-cutting verification and checklist traceability.

### Parallel Team Strategy

1. One engineer drives `src/main.rs` + `src/app/tls.rs`.
2. One engineer drives Kubernetes manifest and rollout behavior in `deploy/k8s/stock-mobile-api.yaml`.
3. One engineer drives test layers (`tests/unit/`, `tests/contract/`, `tests/e2e/`) and quickstart validation.

---

## Notes

- All tasks follow strict checklist format with Task ID, optional `[P]`, and `[US#]` labels for story tasks.
- Unit + contract + end-to-end tests are required per user story by spec and constitution.
- All task file paths target `002-tls-secret-support`; no `001` prefix should remain for this feature.
