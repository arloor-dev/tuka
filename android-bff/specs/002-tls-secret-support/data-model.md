# Data Model: TLS Support with Secret-managed Certificates

## 1. TLSRuntimeConfig
- Description: Runtime transport configuration resolved from environment and deployment settings.
- Fields:
  - `enabled` (boolean, required): Whether TLS mode is enabled for the API listener.
  - `host` (string, required): Bind host for server listener.
  - `port` (integer, required): Bind port for server listener.
  - `certPath` (string, conditionally required): Filesystem path to certificate PEM when TLS enabled.
  - `keyPath` (string, conditionally required): Filesystem path to private key PEM when TLS enabled.
- Validation rules:
  - If `enabled=true`, both `certPath` and `keyPath` MUST be present and readable.
  - `port` MUST be a valid TCP port number.
  - If `enabled=false`, cert/key paths MAY be omitted.
- State transitions:
  - `parsed` -> `validated` -> `active` (startup success)
  - `parsed` -> `invalid` (startup blocked)

## 2. TLSSecretReference
- Description: Operator-facing deployment contract that binds runtime cert/key paths to a Kubernetes Secret source.
- Fields:
  - `secretName` (string, required): Secret resource name mounted into pod.
  - `certKey` (string, required): Secret data key for certificate (default `tls.crt`).
  - `privateKeyKey` (string, required): Secret data key for private key (default `tls.key`).
  - `mountPath` (string, required): Mounted directory path in container filesystem.
- Validation rules:
  - Secret MUST exist in same namespace as workload.
  - `certKey` and `privateKeyKey` entries MUST both exist in secret data.
  - `mountPath` MUST map to `TLSRuntimeConfig.certPath` and `TLSRuntimeConfig.keyPath`.

## 3. TLSCredentialMaterial
- Description: Certificate and private key payload loaded at startup for HTTPS listener creation.
- Fields:
  - `certificatePem` (string, required): PEM-encoded certificate chain.
  - `privateKeyPem` (string, required): PEM-encoded private key.
  - `notBefore` (datetime, optional): Certificate validity start time.
  - `notAfter` (datetime, optional): Certificate validity end time.
- Validation rules:
  - Certificate and private key MUST parse as valid PEM.
  - Private key MUST match leaf certificate public key.
  - `notAfter` MUST be later than current startup time.

## 4. TLSValidationResult
- Description: Deterministic startup validation result used for readiness gating and diagnostics.
- Fields:
  - `status` (enum, required): `pass` or `fail`.
  - `reasonCode` (string, optional): Stable failure reason code when `status=fail`.
  - `message` (string, required): Operator-readable validation message.
- Validation rules:
  - `reasonCode` MUST be populated for failure states.
  - Failure states MUST prevent workload readiness.
- State transitions:
  - `pending` -> `pass` (listener starts)
  - `pending` -> `fail` (process exits or refuses readiness)

## 5. TLSLifecycleEvent
- Description: Observable lifecycle event for startup and rotation handling.
- Fields:
  - `eventType` (enum, required): `tls_startup_validated`, `tls_startup_failed`, `tls_rotation_applied`.
  - `timestamp` (datetime, required): Event emission time.
  - `certificateFingerprint` (string, optional): Certificate fingerprint for success events.
  - `details` (string, optional): Additional diagnostics.
- Validation rules:
  - Failed startup events MUST include failure detail.
  - Rotation-applied events MUST include fingerprint different from previous certificate when cert changed.
