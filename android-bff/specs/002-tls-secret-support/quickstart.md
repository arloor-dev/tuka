# Quickstart: TLS Support with Secret-managed Certificates

## 1. Prerequisites

- Kubernetes cluster with permission to create/update Secret, Deployment, and Service.
- TLS certificate and private key PEM files.
- Rust stable toolchain for local verification.

## 2. Prepare TLS Secret

Create TLS Secret in the same namespace as `stock-mobile-api`:

```bash
kubectl create secret tls stock-mobile-api-tls \
  --cert=/path/to/tls.crt \
  --key=/path/to/tls.key
```

If the secret already exists, rotate with apply:

```bash
kubectl create secret tls stock-mobile-api-tls \
  --cert=/path/to/new-tls.crt \
  --key=/path/to/new-tls.key \
  --dry-run=client -o yaml | kubectl apply -f -
```

## 3. Configure Deployment for TLS Mode

Deployment requirements:

- Mount `stock-mobile-api-tls` as read-only volume into container.
- Set runtime flags:
  - `TLS_ENABLED=true`
  - `TLS_CERT_PATH=<mounted-path>/tls.crt`
  - `TLS_KEY_PATH=<mounted-path>/tls.key`
- Keep existing `HOST` and `PORT` settings.
- Ensure readiness/liveness probes align with TLS mode and remain deterministic.
- Use rollout strategy that avoids full unavailability (`maxUnavailable: 0`).

Apply deployment:

```bash
kubectl apply -f deploy/k8s/stock-mobile-api.yaml
kubectl rollout status deployment/stock-mobile-api
```

## 4. Verify Runtime Behavior

### 4.1 HTTPS succeeds

```bash
curl -vk https://<service-host>/healthz
```

Expected: HTTP `200` and JSON body with `ok=true`.

### 4.2 HTTP is rejected in TLS mode

```bash
curl -v http://<service-host>/healthz
```

Expected: request fails (connection closed or protocol error), and no successful plaintext response body.

### 4.3 API path compatibility check

```bash
curl -vk https://<service-host>/api/mobile/app-release?currentVersion=0.0.0
```

Expected: same API route and payload semantics as before transport change.

### 4.4 Startup failure visibility

If cert/key material is invalid, deployment should fail readiness and pod logs should include:

- `event=tls_startup_failed`
- `reason_code=<stable_code>`
- `detail=<diagnostic_message>`

## 5. Rotation Validation

1. Update TLS Secret with new cert/key.
2. Restart rollout:

```bash
kubectl rollout restart deployment/stock-mobile-api
kubectl rollout status deployment/stock-mobile-api
```

3. Re-run HTTPS verification and confirm new certificate fingerprint is served.

Recommended fingerprint check:

```bash
openssl s_client -connect <service-host>:443 -servername <service-host> </dev/null 2>/dev/null \
  | openssl x509 -noout -fingerprint -sha256
```

## 6. Automated Validation Commands

```bash
cargo fmt --all --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

Exit criteria:
- Unit + e2e suites pass.
- TLS-enabled environment serves HTTPS only.
- Invalid TLS material prevents readiness.

Latest execution (2026-03-03):

- `cargo fmt --all --check` ✅
- `cargo clippy --all-targets --all-features -- -D warnings` ✅
- `cargo test --all-targets` ✅
