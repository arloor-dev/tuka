# tuka-relay

`tuka-relay` accepts outbound WSS + yamux sessions from desktop `tukad`
instances and forwards public HTTP requests over those sessions to daemon's
`RemoteHandler()`. It keeps sessions only in memory and never stores or parses
the daemon remote access token.

For example, two desktops can share `https://relay.example.com` and use
distinct pairing URLs, `https://relay.example.com/i/node-a` and
`https://relay.example.com/i/node-b`. Neither is a default instance.
Keep actual device names and pairing URLs outside Git.

## Endpoints

| Path | Purpose |
| --- | --- |
| `GET /_relay/healthz` | Process-local health check (bound on loopback; do not expose through the public proxy) |
| `GET /tunnel/v1/connect` | WebSocket handshake from desktop `tukad`; requires `Authorization: Bearer <tunnel-secret>` and `X-Tuka-Instance-ID` |
| `/i/<instanceId>/healthz`, `/i/<instanceId>/api/chat/...` | Strip the instance prefix and apply the same route restrictions as the default instance |
| `/healthz`, `/api/chat/...` | Forward to `TUKA_RELAY_DEFAULT_INSTANCE` when configured |

Other paths, unknown instance IDs and ambiguous paths return 404. A registered
but offline instance returns 503.

## Configuration

| Environment variable | Default | Description |
| --- | --- | --- |
| `TUKA_RELAY_LISTEN` | `127.0.0.1:4580` | HTTPS only. Keep loopback-only behind the TLS reverse proxy |
| `TUKA_RELAY_TLS_CERT_FILE` | required | PEM leaf and intermediates |
| `TUKA_RELAY_TLS_KEY_FILE` | required | Matching PEM private key, may use the same combined file as the certificate |
| `TUKA_RELAY_TLS_SERVER_NAME` | required | Expected certificate hostname, e.g. `relay.example.com` |
| `TUKA_RELAY_INSTANCES` | required | Comma-separated `id=secret` pairs. IDs match `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$` and must not be `api` / `healthz`; secrets are 64-char lowercase hex |
| `TUKA_RELAY_DEFAULT_INSTANCE` | unset | Optional root-route instance; must be registered |
| `TUKA_RELAY_TRUST_PROXY` | `false` | Set only when the front proxy sanitizes and provides `X-Forwarded-For` / `X-Real-IP` for handshake source rate limiting; otherwise the TCP peer address (`RemoteAddr`) is used (behind a local proxy all handshakes share the loopback source budget, while global + per-instance limits still apply) |
| `TUKA_RELAY_MAX_STREAMS` | `96` | Optional global active stream limit override |

The daemon accepts `https://` and `wss://` relay addresses. Both dial
`wss://<host>/tunnel/v1/connect` with certificate verification. Configure the
reverse proxy to use HTTPS to the relay, including on loopback, with the
certificate hostname as SNI and HTTP/1.1 for the WebSocket upgrade.

The relay requires TLS 1.2 or newer. It fails startup on missing or invalid
credentials and rereads the files every 30 seconds. A failed reload keeps the
previous pair. New handshakes pick up a successful rotation without closing
existing sessions. Mount the directory read-only so file replacement is visible.
Compose uses the proxy's original ACME output directory. Before replacing the
service, `deploy.sh` runs the new image with `--check-tls` and the service's
actual mounts. Only a file permission error (exit 77) triggers a targeted ACL
grant to UID 65532 and one retry. All other errors stop the rollout.
See [deployment](../docs/deployment.md#relay-tls) for prerequisites, the
verified HTTPS health probe and proxy route examples.

Secrets must be provisioned outside Git in `/etc/stock-stack/tuka-tunnel.env` (mode `0600`).
Do not log query strings, `Authorization` headers or secrets.

## Build and deploy

Compile on the developer machine and package only the prebuilt binary:

```sh
cd relay
CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath -o build/tuka-relay ./cmd/tuka-relay
```

To deploy from the repository root, run `REMOTE=deploy@host.example.com ./relay/deploy.sh`
with your SSH destination. The script builds locally, pushes
`quay.io/arloor/app:tuka-relay` and updates the remote Compose service.
Set `SKIP_REMOTE=1` to skip SSH. On the host, set the actual TLS hostname and
certificate directory in Compose. The script reads both using Python 3.
Production hosts only pull/load images and never compile.

## Limits and timeouts

- WSS handshake timeout 15s, yamux keepalive 20s, yamux stream window 256 KiB.
- Open stream wait 10s; response header timeout 60s (5m for POST/PUT/PATCH/DELETE
  and `/export`); upload body read limit 5m; max request body 64 MiB.
- Active streams: 64 per instance, 96 globally; excess returns 503.
- SSE responses flush immediately (`FlushInterval: -1`) and have no total
  response timeout. Slow readers use a renewable write idle deadline.
- Container memory limit starts at 128 MiB; revisit after load testing.

## Secret rotation

1. Generate a new secret in desktop settings (tunnel secret rotate) or via
   `POST /api/chat/remote/tunnel/secret/rotate`.
2. Update `TUKA_RELAY_INSTANCES` in `/etc/stock-stack/tuka-tunnel.env` on the relay host.
3. Recreate the `tuka-relay` container so the env change takes effect
   (`docker compose up -d --force-recreate tuka-relay`; `restart` alone does not reload env).
4. Verify the old secret is rejected (401), the new secret connects, and the
   existing remote token / pairing QR is unchanged.
