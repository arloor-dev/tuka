# Research: TLS Support with Secret-managed Certificates

## Decision 1: TLS termination location
- Decision: Terminate TLS inside the `stock-mobile-api` process instead of relying on ingress-only TLS termination.
- Rationale: Feature requirement explicitly binds certificate and private key usage to Kubernetes Secret for this service deployment, and runtime must reject plaintext access when TLS mode is enabled.
- Alternatives considered:
  - Ingress-only termination: rejected because app pod would still serve plaintext and would not consume Secret-managed key/cert directly.
  - Sidecar TLS proxy termination: rejected for this feature because it adds operational complexity and extra hop without additional user value for current scope.

## Decision 2: Secret delivery format
- Decision: Deliver TLS material via Kubernetes Secret volume mount (`tls.crt`, `tls.key`) and reference mounted file paths in runtime configuration.
- Rationale: File-based PEM loading is the standard path for server certificates, avoids multiline environment-variable fragility, and aligns with Kubernetes native `kubernetes.io/tls` secret format.
- Alternatives considered:
  - Environment variable injection for PEM blobs: rejected because it is harder to validate, rotate, and debug safely.
  - Bake cert/key into image: rejected due to security and rotation constraints.

## Decision 3: Runtime mode and compatibility
- Decision: Introduce explicit TLS runtime mode toggle (`enabled` vs `compatibility`) so phased rollout can preserve current HTTP behavior where needed.
- Rationale: Spec requires staged rollout support while enabling strict HTTPS behavior in target environments.
- Alternatives considered:
  - Force TLS in all environments immediately: rejected because migration/staging environments may still depend on HTTP during rollout.
  - Keep both HTTP and HTTPS active in TLS mode: rejected because requirement states plaintext traffic must be blocked when TLS is enabled.

## Decision 4: Startup validation and failure behavior
- Decision: Validate cert/key presence, parseability, and pair match during startup before service readiness.
- Rationale: Fail-fast startup prevents serving traffic with invalid TLS state and satisfies FR-003/FR-004.
- Alternatives considered:
  - Defer validation until first TLS handshake: rejected because failures become runtime incidents and harder to detect pre-traffic.
  - Start service with warning on invalid cert: rejected because it violates security and readiness requirements.

## Decision 5: Certificate rotation model
- Decision: Certificate rotation is applied by updating Secret material and performing rollout restart; new pods load new certs at startup.
- Rationale: This is deterministic and aligns with standard Kubernetes Secret rotation workflow for apps that load certs at process boot.
- Alternatives considered:
  - Hot-reload cert files without restart: rejected for this phase to avoid extra runtime complexity and race conditions.
  - Manual image rebuild for each rotation: rejected because it defeats Secret-based rotation objective.

## Decision 6: Probe and observability strategy
- Decision: Keep probe target semantics explicit with health endpoint checks and structured startup error logging for TLS validation failures.
- Rationale: Operators need deterministic readiness and actionable logs when TLS config is invalid.
- Alternatives considered:
  - Probe only TCP port without health endpoint assertion: partially useful but weaker for diagnosing startup errors.
  - Silent startup fallback to HTTP on TLS failure: rejected due to security and correctness risk.

## Decision 7: Test strategy under constitution constraints
- Decision: Add mandatory coverage in three layers:
  - Unit tests for TLS config and validation paths.
  - Contract checks for runtime/deployment contract assumptions.
  - End-to-end tests for HTTPS success, HTTP rejection, and invalid cert startup failure.
- Rationale: Constitution requires complete unit + e2e coverage; contract checks reduce deployment drift risk.
- Alternatives considered:
  - Unit-only coverage: rejected due to insufficient runtime confidence.
  - Manual-only verification for TLS: rejected due to non-repeatability and gate non-determinism.

## Implementation Decisions (2026-03-03)

- Decision: Implement TLS runtime validation in a dedicated module (`src/app/tls.rs`) with explicit reason codes before listener startup.
- Rationale: Keeps startup behavior deterministic and testable across unit/contract/e2e layers.
- Alternatives considered:
  - Inline startup validation directly in `main.rs`: rejected due to lower testability and higher coupling.

- Decision: Use process-level HTTPS serving in TLS mode and maintain compatibility mode as explicit opt-out (`TLS_ENABLED=false`).
- Rationale: Meets strict transport requirement while allowing phased rollout.
- Alternatives considered:
  - Always-on TLS only: rejected due to rollout compatibility constraints.

- Decision: Rotation verification relies on certificate fingerprint change across rollout restarts.
- Rationale: Provides lightweight, automatable evidence of effective Secret-based rotation.
- Alternatives considered:
  - Only checking pod restart timestamp: rejected because it does not prove new cert material is active.

## Residual Risks

- Certificate trust-chain correctness in client environments still depends on external CA provisioning.
- Secret update without rollout restart may leave old cert active on existing pods.
- Time skew between nodes can cause near-expiry certificate acceptance differences around rotation windows.
- Service-level HTTPS probes require cluster components to trust the served certificate chain in production.
