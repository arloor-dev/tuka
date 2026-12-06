---

description: "Task list for migrating Android Native mobile APIs into stock-api"
---

# Tasks: Migrate Android Mobile APIs

**Input**: Design documents from `/specs/001-migrate-android-apis/`
**Prerequisites**: plan.md (required), spec.md (required), research.md, data-model.md, contracts/, quickstart.md

**Tests**: Unit tests and end-to-end tests are MANDATORY for every user story. Contract tests are also required for compatibility migration.

**Organization**: Tasks are grouped by user story to enable independent implementation and validation.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: Can run in parallel (different files, no dependencies)
- **[Story]**: Maps to user story (`[US1]`, `[US2]`, `[US3]`)
- Include exact file paths in each task description

## Phase 1: Setup (Shared Infrastructure)

**Purpose**: Initialize project structure and delivery pipeline for the feature.

- [X] T001 Create project skeleton modules and test directories in `src/app/`, `src/api/mobile/`, `src/domain/`, `src/repository/`, `src/service/`, `tests/unit/`, `tests/contract/`, and `tests/e2e/`
- [X] T002 Add runtime and test dependencies for web API, MySQL, serialization, HTTP client, and test tooling in `Cargo.toml`
- [X] T003 [P] Define feature environment variables and local defaults in `.env.example`
- [X] T004 [P] Add shared test bootstrap utilities for config loading and temporary test state in `tests/common/mod.rs`
- [X] T005 [P] Configure CI pipeline gates for fmt/lint/unit/contract/e2e in `.github/workflows/ci.yml`

---

## Phase 2: Foundational (Blocking Prerequisites)

**Purpose**: Build core runtime capabilities required by all user stories.

**⚠️ CRITICAL**: No user story implementation starts before this phase is complete.

- [X] T006 Implement shared response and error envelope primitives in `src/app/error.rs`
- [X] T007 [P] Implement application state and dependency container in `src/app/state.rs`
- [X] T008 [P] Implement root router composition and mobile route mounting in `src/app/router.rs` and `src/main.rs`
- [X] T009 Implement database pool and repository base wiring in `src/repository/mod.rs` and `src/repository/db.rs`
- [X] T010 Implement mobile bearer token issue/verify/extract utilities in `src/service/token_service.rs` and `src/domain/auth.rs`
- [X] T011 [P] Add foundational unit tests for token validation and error mapping in `tests/unit/token_service_test.rs` and `tests/unit/error_envelope_test.rs`
- [X] T012 [P] Add contract test harness and compatibility fixtures in `tests/contract/common/mod.rs` and `tests/contract/fixtures/mobile_api_baseline.json`
- [X] T013 Add e2e harness, app startup helper, and seed script in `tests/e2e/support/mod.rs` and `tests/e2e/support/seed.sql`

**Checkpoint**: Foundational platform complete; user stories can begin.

---

## Phase 3: User Story 1 - Mobile account session continuity (Priority: P1) 🎯 MVP

**Goal**: Preserve login/session/me/logout behaviors for Android Native without client changes.

**Independent Test**: Execute `login -> me -> logout -> me(401)` flow successfully in e2e and contract suites.

### Tests for User Story 1 (MANDATORY) ✅

- [X] T014 [P] [US1] Add unit tests for login payload validation, auth failures, and logout idempotency in `tests/unit/mobile_auth_validation_test.rs`
- [X] T015 [P] [US1] Add contract tests for `POST /api/mobile/login`, `GET /api/mobile/me`, and `POST /api/mobile/logout` in `tests/contract/mobile_auth_contract_test.rs`
- [X] T016 [P] [US1] Add end-to-end auth journey test in `tests/e2e/mobile_auth_flow_test.rs`

### Implementation for User Story 1

- [X] T017 [US1] Implement user credential lookup repository in `src/repository/users_repo.rs`
- [X] T018 [US1] Implement auth service for credential verification and token issuance in `src/service/auth_service.rs` and `src/domain/auth.rs`
- [X] T019 [US1] Implement login handler in `src/api/mobile/login.rs`
- [X] T020 [US1] Implement me handler in `src/api/mobile/me.rs`
- [X] T021 [US1] Implement logout handler in `src/api/mobile/logout.rs`
- [X] T022 [US1] Wire auth routes and bearer protection in `src/api/mobile/mod.rs` and `src/app/router.rs`
- [X] T023 [US1] Add structured tracing fields for auth success/failure paths in `src/api/mobile/login.rs`, `src/api/mobile/me.rs`, and `src/api/mobile/logout.rs`
- [X] T024 [US1] Update auth smoke validation steps after implementation in `specs/001-migrate-android-apis/quickstart.md`

**Checkpoint**: US1 independently functional and testable (MVP).

---

## Phase 4: User Story 2 - Watchlist and ranking continuity (Priority: P1)

**Goal**: Keep watchlist read/write and rank query behavior compatible with migration baseline.

**Independent Test**: Execute `stocks get -> stocks save -> stocks get -> stock-rank query` with valid and invalid inputs.

### Tests for User Story 2 (MANDATORY) ✅

- [X] T025 [P] [US2] Add unit tests for stock code/count validation, date parsing, and `distinctCode` default handling in `tests/unit/mobile_stocks_rank_validation_test.rs`
- [X] T026 [P] [US2] Add contract tests for `GET/POST /api/mobile/stocks` and `GET /api/mobile/stock-rank` in `tests/contract/mobile_stocks_rank_contract_test.rs`
- [X] T027 [P] [US2] Add end-to-end watchlist and rank flow tests in `tests/e2e/mobile_stocks_rank_flow_test.rs`

### Implementation for User Story 2

- [X] T028 [P] [US2] Implement watchlist persistence repository for `user_stock` in `src/repository/user_stock_repo.rs`
- [X] T029 [P] [US2] Implement rank query repository for `stock_rank_changes` in `src/repository/stock_rank_repo.rs`
- [X] T030 [US2] Implement stock normalization and payload rules in `src/domain/stocks.rs`
- [X] T031 [US2] Implement rank date resolution and query rules in `src/domain/stock_rank.rs`
- [X] T032 [US2] Implement watchlist handlers (`GET/POST /stocks`) in `src/api/mobile/stocks.rs`
- [X] T033 [US2] Implement rank handler (`GET /stock-rank`) in `src/api/mobile/stock_rank.rs`
- [X] T034 [US2] Integrate stocks/rank services and route registration in `src/service/stocks_service.rs`, `src/service/stock_rank_service.rs`, and `src/api/mobile/mod.rs`
- [X] T035 [US2] Add structured logging for watchlist mutations and rank query failures in `src/api/mobile/stocks.rs` and `src/api/mobile/stock_rank.rs`
- [X] T036 [US2] Update watchlist/rank smoke validation steps in `specs/001-migrate-android-apis/quickstart.md`

**Checkpoint**: US2 independently functional and testable.

---

## Phase 5: User Story 3 - App update check and APK delivery continuity (Priority: P2)

**Goal**: Preserve app-release metadata check and APK proxy download behavior for Android Native update flow.

**Independent Test**: Execute `app-release check -> app-release-apk fetch` in success and failure conditions.

### Tests for User Story 3 (MANDATORY) ✅

- [X] T037 [P] [US3] Add unit tests for semantic version comparison, release filtering, and APK asset selection in `tests/unit/mobile_release_logic_test.rs`
- [X] T038 [P] [US3] Add contract tests for `GET /api/mobile/app-release` and `GET /api/mobile/app-release-apk` in `tests/contract/mobile_release_contract_test.rs`
- [X] T039 [P] [US3] Add end-to-end release check and APK proxy tests in `tests/e2e/mobile_release_flow_test.rs`

### Implementation for User Story 3

- [X] T040 [US3] Implement release domain logic for version extraction and asset resolution in `src/domain/release.rs`
- [X] T041 [US3] Implement upstream release client and env configuration handling in `src/service/release_service.rs`
- [X] T042 [US3] Implement app-release metadata handler in `src/api/mobile/app_release.rs`
- [X] T043 [US3] Implement APK proxy download handler in `src/api/mobile/app_release_apk.rs`
- [X] T044 [US3] Wire release routes and binary response headers in `src/api/mobile/mod.rs` and `src/app/router.rs`
- [X] T045 [US3] Add structured tracing for release upstream interactions in `src/api/mobile/app_release.rs` and `src/api/mobile/app_release_apk.rs`
- [X] T046 [US3] Update release/APK smoke validation steps in `specs/001-migrate-android-apis/quickstart.md`

**Checkpoint**: US3 independently functional and testable.

---

## Phase 6: Polish & Cross-Cutting Concerns

**Purpose**: Final hardening, scope guardrails, and documentation consistency.

- [X] T047 [P] Add compatibility boundary contract test that asserts `/api/mobile/realtime` is not added in `tests/contract/mobile_scope_boundary_test.rs`
- [X] T048 [P] Align OpenAPI examples and schema details with implemented payloads in `specs/001-migrate-android-apis/contracts/mobile-api.openapi.yaml`
- [X] T049 Add cross-endpoint request-id and structured logging consistency in `src/api/mobile/mod.rs` and `src/app/error.rs`
- [X] T050 [P] Add requirement-to-test traceability matrix in `specs/001-migrate-android-apis/checklists/test-coverage.md`
- [X] T051 Run full verification (`cargo fmt --check`, `cargo clippy`, `cargo test`) and record command/results in `specs/001-migrate-android-apis/quickstart.md`
- [X] T052 Update implementation decisions and residual risks after test pass in `specs/001-migrate-android-apis/research.md`

---

## Dependencies & Execution Order

### Phase Dependencies

- **Phase 1 (Setup)**: starts immediately.
- **Phase 2 (Foundational)**: depends on Phase 1 and blocks all story work.
- **Phase 3 (US1)**: depends on Phase 2.
- **Phase 4 (US2)**: depends on Phase 2 and reuses US1 auth behavior for protected endpoint validation.
- **Phase 5 (US3)**: depends on Phase 2 and can run in parallel with US2.
- **Phase 6 (Polish)**: depends on completion of all targeted stories.

### User Story Dependencies

- **US1 (P1)**: independent after foundational phase; should be delivered first as MVP.
- **US2 (P1)**: functionally independent in domain logic, but full e2e path depends on stable auth from US1.
- **US3 (P2)**: independent from US1/US2 business logic; can proceed after foundational setup.

### Within Each User Story

- Mandatory tests (unit + contract + e2e) are written first and made to fail before implementation.
- Repository/domain logic before handlers.
- Handler implementation before route wiring and observability polish.
- Story checkpoint validation before moving focus to next story.

---

## Parallel Execution Examples

### User Story 1

```bash
# Tests in parallel
Task: T014 [US1] tests/unit/mobile_auth_validation_test.rs
Task: T015 [US1] tests/contract/mobile_auth_contract_test.rs
Task: T016 [US1] tests/e2e/mobile_auth_flow_test.rs

# Implementation split
Task: T017 [US1] src/repository/users_repo.rs
Task: T018 [US1] src/service/auth_service.rs + src/domain/auth.rs
```

### User Story 2

```bash
# Tests in parallel
Task: T025 [US2] tests/unit/mobile_stocks_rank_validation_test.rs
Task: T026 [US2] tests/contract/mobile_stocks_rank_contract_test.rs
Task: T027 [US2] tests/e2e/mobile_stocks_rank_flow_test.rs

# Data-layer implementation in parallel
Task: T028 [US2] src/repository/user_stock_repo.rs
Task: T029 [US2] src/repository/stock_rank_repo.rs
```

### User Story 3

```bash
# Tests in parallel
Task: T037 [US3] tests/unit/mobile_release_logic_test.rs
Task: T038 [US3] tests/contract/mobile_release_contract_test.rs
Task: T039 [US3] tests/e2e/mobile_release_flow_test.rs

# Release logic and upstream client in parallel
Task: T040 [US3] src/domain/release.rs
Task: T041 [US3] src/service/release_service.rs
```

---

## Implementation Strategy

### MVP First (US1)

1. Complete Phase 1 and Phase 2.
2. Complete US1 (Phase 3) end-to-end.
3. Validate MVP with auth contract + e2e suite.
4. Demo Android Native login/session continuity.

### Incremental Delivery

1. Deliver US1 (auth continuity).
2. Deliver US2 (watchlist + rank continuity).
3. Deliver US3 (release + apk continuity).
4. Finish Phase 6 hardening and full-suite verification.

### Team Parallelization

1. Engineer A: US1 implementation after foundational phase.
2. Engineer B: US2 data/repository and contracts after foundational phase.
3. Engineer C: US3 release proxy stack after foundational phase.
4. Merge via contract baseline and shared CI quality gates.

---

## Notes

- All tasks follow strict checklist format with IDs, optional `[P]`, story labels, and file paths.
- Story-level tests are mandatory and intended to run before implementation changes.
- This feature must preserve Android Native compatibility and keep `/api/mobile/realtime` out of scope.
