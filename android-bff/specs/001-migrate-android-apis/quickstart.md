# Quickstart: Migrate Android Mobile APIs

## 1. Prerequisites

- Rust stable toolchain
- Optional MySQL instance (production repos use DB; tests run with in-memory repositories)
- Environment values in `.env.example`

## 2. Configure Environment

Required variables:

- `HOST`, `PORT`, `RUST_LOG`
- `MOBILE_API_SECRET` (or `SESSION_SECRET` as fallback)
- `DATABASE_URL` (optional for local mock mode, required for MySQL-backed runtime)
- `API_PUB_URL_BASE` (public base URL used to build APK download links)
- `GITHUB_RELEASES_PAT` or `GITHUB_TOKEN` (if release repo access needs auth)

Optional overrides (defaults target `arloor/stock-android-native` releases):

- `RN_RELEASE_REPO_OWNER` (default `arloor`), `RN_RELEASE_REPO_NAME` (default `stock-android-native`), `RN_RELEASE_TAG_PREFIX` (default `v`), `RN_RELEASE_APK_ASSET_NAME` (default `release.apk`)

## 3. Run Service Locally

```bash
cargo run
```

Exposed migrated endpoints:

- `POST /api/mobile/login`
- `GET /api/mobile/me`
- `POST /api/mobile/logout`
- `GET /api/mobile/stocks`
- `POST /api/mobile/stocks`
- `GET /api/mobile/stock-rank`
- `GET /api/mobile/app-release`
- `GET /api/mobile/app-release-apk`

## 4. Verification Commands

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

Latest execution (2026-03-03): all commands passed.

## 5. Manual Smoke Flow

### 5.1 Auth continuity (US1)

1. `POST /api/mobile/login` with valid credentials.
2. Use returned Bearer token for `GET /api/mobile/me`.
3. `POST /api/mobile/logout` with same token.
4. Re-call `GET /api/mobile/me` and verify `401`.

### 5.2 Watchlist + rank continuity (US2)

1. `GET /api/mobile/stocks` with Bearer token.
2. `POST /api/mobile/stocks` with valid stock payload.
3. `GET /api/mobile/stocks` and verify persisted data.
4. `GET /api/mobile/stock-rank?date=YYYY-MM-DD&distinctCode=true`.
5. Repeat with invalid date and verify `400`.

### 5.3 Release + APK continuity (US3)

1. New clients call `GET /api/mobile/app-release?currentVersion=<version>&currentVersionCode=<code>`; legacy clients may continue sending only `currentVersion`.
2. Read returned `apkAsset.browserDownloadUrl`.
3. `GET /api/mobile/app-release-apk?tag=<release-tag>` and verify binary stream headers/body.

## 6. Compatibility Exit Criteria

- Android Native can switch API base URL and complete auth/watchlist/rank/release flows without client code changes.
- Contract + e2e suites pass.
- `/api/mobile/realtime` remains outside this feature scope.
