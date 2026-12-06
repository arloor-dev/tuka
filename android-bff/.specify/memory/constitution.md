<!--
Sync Impact Report
- Version change: 0.0.0 (template baseline) -> 1.0.0
- Modified principles:
  - Template Principle 1 -> I. Spec-Driven Delivery
  - Template Principle 2 -> II. Contract-First API Evolution
  - Template Principle 3 -> III. Complete Automated Testing (NON-NEGOTIABLE)
  - Template Principle 4 -> IV. Deterministic Quality Gates
  - Template Principle 5 -> V. Operability and Simplicity
- Added sections:
  - Quality Standards
  - Development Workflow and Review Gates
- Removed sections:
  - None
- Templates requiring updates:
  - ✅ updated: .specify/templates/plan-template.md
  - ✅ updated: .specify/templates/spec-template.md
  - ✅ updated: .specify/templates/tasks-template.md
  - ⚠ pending: .specify/templates/commands/*.md (directory not present)
- Follow-up TODOs:
  - None
-->
# Stock API Constitution

## Core Principles

### I. Spec-Driven Delivery
All feature work MUST begin with `spec.md`, `plan.md`, and `tasks.md` under
`/specs/<feature>/` before implementation starts. User stories MUST be independent,
prioritized, and mapped to measurable success criteria so scope and delivery risk remain
auditable.

Rationale: Spec-first delivery avoids hidden scope, improves predictability, and keeps
engineering decisions reviewable.

### II. Contract-First API Evolution
Public API contracts (inputs, outputs, status codes, and error payloads) MUST be defined
before implementation and treated as versioned compatibility surfaces. Breaking changes
MUST include migration guidance and a documented compatibility plan in the feature plan.

Rationale: Stable contracts protect integrators and reduce production regressions.

### III. Complete Automated Testing (NON-NEGOTIABLE)
Every change MUST include complete automated coverage at two levels:
- Unit tests for affected domain logic, edge cases, and error paths.
- End-to-end tests that validate at least one critical success flow and one relevant
failure flow through real system boundaries.

Tests MUST be authored before or alongside implementation, MUST fail before the fix when
feasible, and MUST pass in CI before merge. A pull request missing either unit or
end-to-end coverage MUST NOT be approved unless a time-bound exception is documented with
owner, justification, and expiry.

Rationale: Unit tests catch logic defects quickly, while end-to-end tests verify real user
behavior and integration safety.

### IV. Deterministic Quality Gates
CI pipelines MUST run linting, static checks, unit tests, and end-to-end tests on every
pull request and protected-branch merge. Release or deployment decisions MUST require all
mandatory gates green. Flaky tests MUST be triaged immediately and either fixed or
quarantined with a tracked issue within one business day.

Rationale: Deterministic gates provide objective quality decisions and limit defect
escape.

### V. Operability and Simplicity
Changes MUST emit structured logs for critical paths and define explicit error-handling
behavior. Designs MUST choose the simplest solution that satisfies requirements; any added
complexity MUST be justified in the plan's Complexity Tracking section.

Rationale: Operability shortens incident response time, and simplicity lowers maintenance
cost.

## Quality Standards

- Test suites MUST be organized with explicit `tests/unit/` and `tests/e2e/` coverage.
- Each functional requirement MUST map to at least one automated validation artifact, with
coverage traceable in `tasks.md`.
- Bug fixes MUST include a regression test at the lowest effective layer and an end-to-end
assertion when user-visible behavior is affected.
- Test data and fixtures MUST be deterministic, isolated, and safe for parallel execution.

## Development Workflow and Review Gates

1. Define feature scope in `spec.md` with user stories, acceptance scenarios, and success
criteria.
2. Produce `plan.md` with architecture decisions and a Constitution Check pass before
implementation.
3. Break work into `tasks.md`, including mandatory unit and end-to-end test tasks per user
story.
4. Implement using Red-Green-Refactor discipline where feasible.
5. Require code review evidence that both unit and end-to-end suites passed in CI before
merge.

## Governance

This constitution overrides conflicting process guidance in the repository.

Amendments MUST be delivered via pull request that includes:
- Proposed constitution diff.
- Impact analysis on plan/spec/tasks templates.
- Migration actions for in-flight work, if any.

Versioning policy:
- MAJOR: Removes or redefines a principle in a backward-incompatible way.
- MINOR: Adds a new principle/section or materially expands mandatory requirements.
- PATCH: Clarifies wording without changing governance meaning.

Compliance policy:
- Every feature plan MUST include a Constitution Check against current principles.
- Every code review MUST verify required tests and quality gates.
- Periodic process audits MAY be run; unresolved violations MUST have owners and due dates.

**Version**: 1.0.0 | **Ratified**: 2026-03-03 | **Last Amended**: 2026-03-03
