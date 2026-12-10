# Data Model: Migrate Android Mobile APIs

## 1. MobileUser
- Description: Authenticated mobile user identity returned by login/me APIs.
- Fields:
  - `id` (string, required): Internal user identifier.
  - `userId` (string, required): Stable business user key used by downstream watchlist lookup.
  - `username` (string, required): Display/account name.
  - `email` (string, required): User email.
- Validation rules:
  - All fields MUST be non-empty strings.
  - `email` MUST be normalized to lower-case for persistence lookups.
- Relationships:
  - One `MobileUser` has zero or one `MobileSessionToken` at runtime per client session.
  - One `MobileUser` owns one watchlist aggregate (`StockEntry[]`) persisted in `user_stock`.

## 2. MobileSessionToken
- Description: Bearer token payload representing authenticated mobile session.
- Fields:
  - `version` (string, required): Token format version.
  - `exp` (integer, required): Expiration timestamp (seconds).
  - `id` (string, required): User id mirror.
  - `userId` (string, required): User business id mirror.
  - `username` (string, required): Username mirror.
  - `email` (string, required): Email mirror.
  - `signature` (string, required): Message signature used for tamper-proof validation.
- Validation rules:
  - `exp` MUST be greater than current server time for valid token.
  - Signature MUST match payload and configured secret.
- State transitions:
  - `issued` -> `active` -> `expired`.
  - `active` -> `revoked-client-side` (logout in client; server endpoint remains idempotent).

## 3. StockEntry
- Description: Single user watchlist item.
- Fields:
  - `code` (string, required): Normalized stock code (market prefix + symbol).
  - `count` (integer, optional): Position count for this stock.
- Validation rules:
  - `code` MUST match `^(sh|sz|bj|hk)[a-z0-9]+$` after normalization.
  - `count` if provided MUST be integer and `>= 0`.
- Relationships:
  - Many `StockEntry` belong to one `MobileUser` watchlist.

## 4. WatchlistSnapshot
- Description: Persisted watchlist aggregate for one user.
- Fields:
  - `email` (string, required): User lookup key.
  - `stocks` (array of `StockEntry`, required): Serialized list.
  - `updateTime` (datetime, required): Last update time.
- Validation rules:
  - `stocks` MUST be JSON-serializable list of valid `StockEntry`.
- State transitions:
  - `not_found` -> `created` (first save).
  - `created` -> `updated` (subsequent save).

## 5. StockRankItem
- Description: One ranking record returned by stock rank query.
- Fields:
  - `market` (string, required)
  - `code` (string, required)
  - `name` (string, required)
  - `calcTime` (string, required)
  - `currentRank` (integer, required)
  - `tenMinuteChange` (number, optional)
  - `thirtyMinuteChange` (number, optional)
  - `hourChange` (number, optional)
  - `dayChange` (number, optional)
  - `realtimeData` (object, optional)
  - `todayPosts` (array, optional)
  - `todayPostsFetchErr` (string, optional)
- Validation rules:
  - Date query parameter MUST be `YYYY-MM-DD` when provided.
  - Response list MUST preserve compatibility fields even when optional values are absent.

## 6. AppReleaseInfo
- Description: Result payload of app release check.
- Fields:
  - `currentVersion` (string, required)
  - `currentVersionCode` (integer, optional; preferred comparison input for new Android clients)
  - `latestVersion` (string, required)
  - `latestVersionCode` (integer, optional; extracted from `vX.Y.Z+android.code.N` or legacy `vX.Y.Z+code.N` release tags)
  - `latestTagName` (string, required)
  - `releaseName` (string, required)
  - `releasePageUrl` (string, required)
  - `publishedAt` (string/null, optional)
  - `body` (string, required)
  - `hasUpdate` (boolean, required)
  - `apkAsset` (`ApkAsset`/null, optional)
- Validation rules:
  - When both version codes are present, update comparison MUST use integer `versionCode` ordering.
  - Semantic version ordering remains as the compatibility fallback for legacy clients or releases.
  - `hasUpdate` MUST be consistent with version comparison result.

## 7. ApkAsset
- Description: Downloadable APK resource metadata.
- Fields:
  - `name` (string, required)
  - `browserDownloadUrl` (string, required)
  - `size` (integer, required)
  - `contentType` (string, optional)
- Validation rules:
  - Selected asset MUST be `.apk` file.
  - `size` MUST be `>= 0`.

## 8. ErrorEnvelope
- Description: Standard error response for mobile API failures.
- Fields:
  - `ok` (boolean, required): Always `false` in this envelope.
  - `message` (string, required): User-facing failure reason.
  - `data` (any, optional): Optional detail payload; rank list failures may return empty list.
- Validation rules:
  - Error status code and `message` MUST align with failure category:
    - 400 parameter/format error
    - 401 authentication/authorization failure
    - 405 method not allowed
    - 500/502 upstream or server processing failure
