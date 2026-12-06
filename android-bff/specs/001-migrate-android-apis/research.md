# Research: Migrate Android Mobile APIs

## Decision 1: Compatibility baseline for migrated endpoints
- Decision: Use `stock-android-native` consumed contracts and current `stock-vite` mobile route behavior as the compatibility baseline for all migrated endpoints.
- Rationale: The Android app is already in production behavior against these contracts; preserving request/response semantics minimizes client-side risk.
- Alternatives considered:
  - Derive contracts only from Android Kotlin models: rejected because route-level error semantics (status/message) would be underspecified.
  - Redesign contracts during migration: rejected because migration goal is continuity, not product redesign.

## Decision 2: Authentication model for mobile APIs
- Decision: Keep stateless Bearer token validation model for mobile endpoints, with explicit expiry validation and user identity payload verification.
- Rationale: Stateless token validation keeps API nodes horizontally scalable and mirrors existing behavior used by mobile clients.
- Alternatives considered:
  - Server-side session store for mobile tokens: rejected because it increases infra complexity and cache consistency requirements for this migration.
  - Reusing browser cookie session flow: rejected because Android client is already integrated with Bearer token semantics.

## Decision 3: Data persistence and query source
- Decision: Use MySQL as system of record for migrated features, with existing logical entities mapped to `users`, `user_stock`, and `stock_rank_changes` domains.
- Rationale: Existing mobile features (auth lookup, watchlist persistence, rank query) already depend on these persisted datasets and query patterns.
- Alternatives considered:
  - Migrate watchlist/rank to new storage during API migration: rejected due to scope expansion and high regression risk.
  - Fully cache-backed rank serving: rejected because rank query correctness still depends on authoritative stored records.

## Decision 4: App release check and APK delivery strategy
- Decision: Keep release metadata from GitHub Releases and provide server-side APK proxy endpoint for Android download/install flow.
- Rationale: Proxy endpoint enables controlled headers, error translation, and environment-level auth/proxy handling while keeping client behavior stable.
- Alternatives considered:
  - Return GitHub direct asset URL to app: rejected because it couples client to GitHub access/network policy and weakens response consistency.
  - Host APK metadata in an independent release DB first: rejected because unnecessary for parity migration.

## Decision 5: Ranking query behavior
- Decision: Preserve date-based query and `distinctCode` filtering semantics; invalid date returns parameter error, missing date uses server fallback date.
- Rationale: Android ranking screen depends on these semantics for daily query and toggle behavior.
- Alternatives considered:
  - Force client to always send explicit date: rejected due to backward compatibility impact.
  - Remove `distinctCode` option: rejected because client exposes this as user-facing query mode.

## Decision 6: Testing strategy under constitution constraints
- Decision: Enforce three testing layers for migration: unit tests (validation/transform), contract tests (schema/status compatibility), and end-to-end tests (critical user flows).
- Rationale: Constitution requires full unit + e2e coverage; contract tests are additionally necessary to prevent silent schema drift in migration.
- Alternatives considered:
  - Unit tests only: rejected due to integration blind spots and constitution violation.
  - End-to-end tests only: rejected because failure localization would be poor and edge-case coverage incomplete.

## Decision 7: Scope boundary for realtime API
- Decision: Explicitly exclude `/api/mobile/realtime` from this feature.
- Rationale: Android native client has built-in realtime quote retrieval and does not depend on this endpoint.
- Alternatives considered:
  - Migrate realtime endpoint together: rejected because it adds unrelated scope and extends delivery risk.

## Implementation Decisions (2026-03-03)
- Decision: Use in-memory repositories as default fallback when `DATABASE_URL` is absent, while keeping MySQL repository implementations available for production runtime.
- Rationale: Ensures deterministic local/CI test execution without external DB dependency and keeps production data path aligned with migration plan.
- Alternatives considered:
  - Require MySQL for all test runs: rejected due to CI fragility and slower feedback.

- Decision: Add router-level request ID middleware (`x-request-id`) for all mobile endpoints.
- Rationale: Provides consistent traceability across auth, stocks, rank, and release handlers with minimal coupling.
- Alternatives considered:
  - Add manual request ID generation in each handler: rejected due to duplication risk.

## Residual Risks
- GitHub release upstream availability and credentials can still cause `502` during app-release/app-release-apk runtime calls.
- SQL query compatibility depends on existing MySQL schema matching expected column names and types.
- Token format compatibility with legacy servers should be validated in staging before production cutover.
