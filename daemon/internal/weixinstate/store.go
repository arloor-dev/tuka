package weixinstate

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"strings"
	"time"
)

// ErrNotFound reports that a Weixin account or record does not exist.
var ErrNotFound = errors.New("weixin state not found")

// Account stores the authenticated iLink bot credentials and sync state bound
// to the local desktop product user.
type Account struct {
	AccountID   string    `json:"accountId"`
	OwnerUserID string    `json:"ownerUserId"`
	ILinkUserID string    `json:"ilinkUserId"`
	BotToken    string    `json:"-"`
	BaseURL     string    `json:"baseUrl"`
	CDNBaseURL  string    `json:"cdnBaseUrl"`
	SyncBuf     string    `json:"-"`
	PausedUntil time.Time `json:"pausedUntil,omitzero"`
	BoundAt     time.Time `json:"boundAt"`
	UpdatedAt   time.Time `json:"updatedAt"`
}

// Store persists Weixin bot credentials, context tokens, and session selections
// in the shared local SQLite database.
type Store struct {
	db *sql.DB
}

const createAccountsTable = `CREATE TABLE IF NOT EXISTS tuka_weixin_accounts (
	account_id TEXT PRIMARY KEY,
	owner_user_id TEXT NOT NULL,
	ilink_user_id TEXT NOT NULL,
	bot_token TEXT NOT NULL,
	base_url TEXT NOT NULL,
	cdn_base_url TEXT NOT NULL,
	sync_buf TEXT NOT NULL DEFAULT '',
	paused_until INTEGER NOT NULL DEFAULT 0,
	bound_at TEXT NOT NULL,
	updated_at TEXT NOT NULL
)`

const createAccountsOwnerIndex = `CREATE INDEX IF NOT EXISTS idx_tuka_weixin_accounts_owner ON tuka_weixin_accounts (owner_user_id, updated_at DESC)`

const createContextTokensTable = `CREATE TABLE IF NOT EXISTS tuka_weixin_context_tokens (
	account_id TEXT NOT NULL,
	peer_user_id TEXT NOT NULL,
	context_token TEXT NOT NULL,
	updated_at INTEGER NOT NULL,
	PRIMARY KEY (account_id, peer_user_id)
)`

const createSelectionsTable = `CREATE TABLE IF NOT EXISTS tuka_weixin_session_selections (
	scope_key TEXT NOT NULL,
	owner_user_id TEXT NOT NULL,
	session_id TEXT NOT NULL,
	updated_at INTEGER NOT NULL,
	PRIMARY KEY (scope_key, owner_user_id)
)`

// Migrate creates all Weixin state tables idempotently.
func Migrate(ctx context.Context, db *sql.DB) error {
	if db == nil {
		return fmt.Errorf("weixin state database handle is required")
	}
	for _, stmt := range []string{
		createAccountsTable,
		createAccountsOwnerIndex,
		createContextTokensTable,
		createSelectionsTable,
	} {
		if _, err := db.ExecContext(ctx, stmt); err != nil {
			return fmt.Errorf("migrate weixin state schema: %w", err)
		}
	}
	return nil
}

// NewStore ensures the Weixin tables exist and wraps the SQLite handle.
func NewStore(ctx context.Context, db *sql.DB) (*Store, error) {
	if err := Migrate(ctx, db); err != nil {
		return nil, err
	}
	return &Store{db: db}, nil
}

// SaveAccount persists a newly authenticated or refreshed Weixin bot account,
// clearing stale accounts that share the same owner or iLink user ID.
func (s *Store) SaveAccount(ctx context.Context, acct Account) error {
	acct.AccountID = strings.TrimSpace(acct.AccountID)
	acct.OwnerUserID = strings.TrimSpace(acct.OwnerUserID)
	acct.ILinkUserID = strings.TrimSpace(acct.ILinkUserID)
	acct.BotToken = strings.TrimSpace(acct.BotToken)
	acct.BaseURL = strings.TrimSpace(acct.BaseURL)
	acct.CDNBaseURL = strings.TrimSpace(acct.CDNBaseURL)
	if acct.AccountID == "" || acct.OwnerUserID == "" || acct.ILinkUserID == "" || acct.BotToken == "" {
		return fmt.Errorf("accountId, ownerUserId, ilinkUserId, and botToken are required")
	}
	now := time.Now().UTC()
	if acct.BoundAt.IsZero() {
		acct.BoundAt = now
	}
	acct.UpdatedAt = now
	var pausedMillis int64
	if !acct.PausedUntil.IsZero() {
		pausedMillis = acct.PausedUntil.UTC().UnixMilli()
	}

	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return fmt.Errorf("begin save weixin account: %w", err)
	}
	defer func() { _ = tx.Rollback() }()

	// Clean up stale accounts for the same owner or iLink user to prevent ambiguous context tokens.
	rows, err := tx.QueryContext(ctx,
		`SELECT account_id FROM tuka_weixin_accounts WHERE account_id <> ? AND (owner_user_id = ? OR ilink_user_id = ?)`,
		acct.AccountID, acct.OwnerUserID, acct.ILinkUserID,
	)
	if err != nil {
		return fmt.Errorf("query stale weixin accounts: %w", err)
	}
	var staleIDs []string
	for rows.Next() {
		var id string
		if scanErr := rows.Scan(&id); scanErr != nil {
			_ = rows.Close()
			return fmt.Errorf("scan stale weixin account: %w", scanErr)
		}
		staleIDs = append(staleIDs, id)
	}
	_ = rows.Close()
	if err := rows.Err(); err != nil {
		return fmt.Errorf("iterate stale weixin accounts: %w", err)
	}
	for _, staleID := range staleIDs {
		if _, err := tx.ExecContext(ctx, `DELETE FROM tuka_weixin_context_tokens WHERE account_id = ?`, staleID); err != nil {
			return fmt.Errorf("delete stale weixin context tokens: %w", err)
		}
		if _, err := tx.ExecContext(ctx, `DELETE FROM tuka_weixin_accounts WHERE account_id = ?`, staleID); err != nil {
			return fmt.Errorf("delete stale weixin account: %w", err)
		}
	}

	// Preserve existing sync_buf when re-saving the same account unless caller provides one.
	if acct.SyncBuf == "" {
		var existingSync string
		if scanErr := tx.QueryRowContext(ctx, `SELECT sync_buf FROM tuka_weixin_accounts WHERE account_id = ?`, acct.AccountID).Scan(&existingSync); scanErr == nil {
			acct.SyncBuf = existingSync
		}
	}

	_, err = tx.ExecContext(ctx, `
		INSERT INTO tuka_weixin_accounts (
			account_id, owner_user_id, ilink_user_id, bot_token, base_url, cdn_base_url, sync_buf, paused_until, bound_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(account_id) DO UPDATE SET
			owner_user_id = excluded.owner_user_id,
			ilink_user_id = excluded.ilink_user_id,
			bot_token = excluded.bot_token,
			base_url = excluded.base_url,
			cdn_base_url = excluded.cdn_base_url,
			sync_buf = excluded.sync_buf,
			paused_until = excluded.paused_until,
			updated_at = excluded.updated_at`,
		acct.AccountID, acct.OwnerUserID, acct.ILinkUserID, acct.BotToken,
		acct.BaseURL, acct.CDNBaseURL, acct.SyncBuf, pausedMillis,
		acct.BoundAt.UTC().Format(time.RFC3339Nano),
		acct.UpdatedAt.UTC().Format(time.RFC3339Nano),
	)
	if err != nil {
		return fmt.Errorf("upsert weixin account: %w", err)
	}
	if err := tx.Commit(); err != nil {
		return fmt.Errorf("commit save weixin account: %w", err)
	}
	return nil
}

// ActiveAccount returns the most recently updated Weixin account, or ErrNotFound.
func (s *Store) ActiveAccount(ctx context.Context) (Account, error) {
	return scanAccount(s.db.QueryRowContext(ctx, `
		SELECT account_id, owner_user_id, ilink_user_id, bot_token, base_url, cdn_base_url, sync_buf, paused_until, bound_at, updated_at
		FROM tuka_weixin_accounts
		ORDER BY updated_at DESC
		LIMIT 1`))
}

// AccountByOwner returns the Weixin account bound to ownerUserID, or ErrNotFound.
func (s *Store) AccountByOwner(ctx context.Context, ownerUserID string) (Account, error) {
	ownerUserID = strings.TrimSpace(ownerUserID)
	if ownerUserID == "" {
		return Account{}, ErrNotFound
	}
	return scanAccount(s.db.QueryRowContext(ctx, `
		SELECT account_id, owner_user_id, ilink_user_id, bot_token, base_url, cdn_base_url, sync_buf, paused_until, bound_at, updated_at
		FROM tuka_weixin_accounts
		WHERE owner_user_id = ?
		ORDER BY updated_at DESC
		LIMIT 1`, ownerUserID))
}

// ListBotTokens returns up to limit recent non-empty bot tokens for QR login requests.
func (s *Store) ListBotTokens(ctx context.Context, limit int) ([]string, error) {
	if limit <= 0 {
		limit = 10
	}
	rows, err := s.db.QueryContext(ctx, `
		SELECT bot_token FROM tuka_weixin_accounts
		WHERE TRIM(bot_token) <> ''
		ORDER BY updated_at DESC
		LIMIT ?`, limit)
	if err != nil {
		return nil, fmt.Errorf("list weixin bot tokens: %w", err)
	}
	defer func() { _ = rows.Close() }()
	var tokens []string
	for rows.Next() {
		var tok string
		if err := rows.Scan(&tok); err != nil {
			return nil, fmt.Errorf("scan weixin bot token: %w", err)
		}
		if trimmed := strings.TrimSpace(tok); trimmed != "" {
			tokens = append(tokens, trimmed)
		}
	}
	return tokens, rows.Err()
}

// UpdateSyncBuf persists the latest getUpdates cursor for accountID.
func (s *Store) UpdateSyncBuf(ctx context.Context, accountID, syncBuf string) error {
	accountID = strings.TrimSpace(accountID)
	if accountID == "" {
		return fmt.Errorf("accountId is required")
	}
	_, err := s.db.ExecContext(ctx, `
		UPDATE tuka_weixin_accounts
		SET sync_buf = ?, updated_at = ?
		WHERE account_id = ?`,
		syncBuf, time.Now().UTC().Format(time.RFC3339Nano), accountID)
	if err != nil {
		return fmt.Errorf("update weixin sync_buf: %w", err)
	}
	return nil
}

// SetPausedUntil persists or clears the -14 cooldown deadline for accountID.
func (s *Store) SetPausedUntil(ctx context.Context, accountID string, until time.Time) error {
	accountID = strings.TrimSpace(accountID)
	if accountID == "" {
		return fmt.Errorf("accountId is required")
	}
	var millis int64
	if !until.IsZero() {
		millis = until.UTC().UnixMilli()
	}
	_, err := s.db.ExecContext(ctx, `
		UPDATE tuka_weixin_accounts
		SET paused_until = ?, updated_at = ?
		WHERE account_id = ?`,
		millis, time.Now().UTC().Format(time.RFC3339Nano), accountID)
	if err != nil {
		return fmt.Errorf("update weixin paused_until: %w", err)
	}
	return nil
}

// DeleteByOwner removes the Weixin account and associated context tokens for ownerUserID.
func (s *Store) DeleteByOwner(ctx context.Context, ownerUserID string) (bool, error) {
	ownerUserID = strings.TrimSpace(ownerUserID)
	if ownerUserID == "" {
		return false, nil
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return false, fmt.Errorf("begin delete weixin account: %w", err)
	}
	defer func() { _ = tx.Rollback() }()

	rows, err := tx.QueryContext(ctx, `SELECT account_id FROM tuka_weixin_accounts WHERE owner_user_id = ?`, ownerUserID)
	if err != nil {
		return false, fmt.Errorf("query weixin accounts for delete: %w", err)
	}
	var ids []string
	for rows.Next() {
		var id string
		if scanErr := rows.Scan(&id); scanErr != nil {
			_ = rows.Close()
			return false, scanErr
		}
		ids = append(ids, id)
	}
	_ = rows.Close()
	if err := rows.Err(); err != nil {
		return false, err
	}
	if len(ids) == 0 {
		return false, nil
	}
	for _, id := range ids {
		if _, err := tx.ExecContext(ctx, `DELETE FROM tuka_weixin_context_tokens WHERE account_id = ?`, id); err != nil {
			return false, fmt.Errorf("delete weixin context tokens: %w", err)
		}
		if _, err := tx.ExecContext(ctx, `DELETE FROM tuka_weixin_accounts WHERE account_id = ?`, id); err != nil {
			return false, fmt.Errorf("delete weixin account: %w", err)
		}
	}
	if err := tx.Commit(); err != nil {
		return false, fmt.Errorf("commit delete weixin account: %w", err)
	}
	return true, nil
}

// DeleteAccount removes a specific account and its context tokens.
func (s *Store) DeleteAccount(ctx context.Context, accountID string) (bool, error) {
	accountID = strings.TrimSpace(accountID)
	if accountID == "" {
		return false, nil
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return false, fmt.Errorf("begin delete weixin account: %w", err)
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.ExecContext(ctx, `DELETE FROM tuka_weixin_context_tokens WHERE account_id = ?`, accountID); err != nil {
		return false, fmt.Errorf("delete weixin context tokens: %w", err)
	}
	res, err := tx.ExecContext(ctx, `DELETE FROM tuka_weixin_accounts WHERE account_id = ?`, accountID)
	if err != nil {
		return false, fmt.Errorf("delete weixin account: %w", err)
	}
	n, _ := res.RowsAffected()
	if err := tx.Commit(); err != nil {
		return false, fmt.Errorf("commit delete weixin account: %w", err)
	}
	return n > 0, nil
}

// SaveContextToken stores the latest context_token for (accountID, peerUserID).
func (s *Store) SaveContextToken(ctx context.Context, accountID, peerUserID, token string) error {
	accountID = strings.TrimSpace(accountID)
	peerUserID = strings.TrimSpace(peerUserID)
	token = strings.TrimSpace(token)
	if accountID == "" || peerUserID == "" || token == "" {
		return fmt.Errorf("accountId, peerUserId, and contextToken are required")
	}
	_, err := s.db.ExecContext(ctx, `
		INSERT INTO tuka_weixin_context_tokens (account_id, peer_user_id, context_token, updated_at)
		VALUES (?, ?, ?, ?)
		ON CONFLICT(account_id, peer_user_id) DO UPDATE SET
			context_token = excluded.context_token,
			updated_at = excluded.updated_at`,
		accountID, peerUserID, token, time.Now().UTC().UnixMilli())
	if err != nil {
		return fmt.Errorf("save weixin context token: %w", err)
	}
	return nil
}

// GetContextToken loads the persisted context_token for (accountID, peerUserID).
func (s *Store) GetContextToken(ctx context.Context, accountID, peerUserID string) (string, bool, error) {
	accountID = strings.TrimSpace(accountID)
	peerUserID = strings.TrimSpace(peerUserID)
	if accountID == "" || peerUserID == "" {
		return "", false, nil
	}
	var tok string
	err := s.db.QueryRowContext(ctx, `
		SELECT context_token FROM tuka_weixin_context_tokens
		WHERE account_id = ? AND peer_user_id = ?`,
		accountID, peerUserID).Scan(&tok)
	if errors.Is(err, sql.ErrNoRows) {
		return "", false, nil
	}
	if err != nil {
		return "", false, fmt.Errorf("get weixin context token: %w", err)
	}
	return tok, strings.TrimSpace(tok) != "", nil
}

// SelectionStore adapts Store to the channel session selection interface.
func (s *Store) SelectionStore() *SelectionStore {
	return &SelectionStore{db: s.db}
}

// SelectionStore persists the active conversation ID per Weixin scope and owner.
type SelectionStore struct {
	db *sql.DB
}

func (s *SelectionStore) Get(ctx context.Context, scopeKey, ownerUserID string) (string, bool, error) {
	scopeKey = strings.TrimSpace(scopeKey)
	ownerUserID = strings.TrimSpace(ownerUserID)
	if scopeKey == "" || ownerUserID == "" {
		return "", false, fmt.Errorf("scope key and owner user id are required")
	}
	var sessionID string
	err := s.db.QueryRowContext(ctx, `
		SELECT session_id FROM tuka_weixin_session_selections
		WHERE scope_key = ? AND owner_user_id = ?`, scopeKey, ownerUserID).Scan(&sessionID)
	if errors.Is(err, sql.ErrNoRows) {
		return "", false, nil
	}
	if err != nil {
		return "", false, fmt.Errorf("get weixin session selection: %w", err)
	}
	return sessionID, true, nil
}

func (s *SelectionStore) Set(ctx context.Context, scopeKey, ownerUserID, sessionID string) error {
	scopeKey = strings.TrimSpace(scopeKey)
	ownerUserID = strings.TrimSpace(ownerUserID)
	sessionID = strings.TrimSpace(sessionID)
	if scopeKey == "" || ownerUserID == "" || sessionID == "" {
		return fmt.Errorf("scope key, owner user id, and session id are required")
	}
	_, err := s.db.ExecContext(ctx, `
		INSERT INTO tuka_weixin_session_selections (scope_key, owner_user_id, session_id, updated_at)
		VALUES (?, ?, ?, ?)
		ON CONFLICT(scope_key, owner_user_id) DO UPDATE SET
			session_id = excluded.session_id,
			updated_at = excluded.updated_at`,
		scopeKey, ownerUserID, sessionID, time.Now().UTC().UnixMilli())
	if err != nil {
		return fmt.Errorf("set weixin session selection: %w", err)
	}
	return nil
}

func (s *SelectionStore) Clear(ctx context.Context, scopeKey, ownerUserID string) error {
	scopeKey = strings.TrimSpace(scopeKey)
	ownerUserID = strings.TrimSpace(ownerUserID)
	if scopeKey == "" || ownerUserID == "" {
		return fmt.Errorf("scope key and owner user id are required")
	}
	if _, err := s.db.ExecContext(ctx, `
		DELETE FROM tuka_weixin_session_selections
		WHERE scope_key = ? AND owner_user_id = ?`, scopeKey, ownerUserID); err != nil {
		return fmt.Errorf("clear weixin session selection: %w", err)
	}
	return nil
}

func scanAccount(row *sql.Row) (Account, error) {
	var acct Account
	var pausedMillis int64
	var boundAt, updatedAt string
	err := row.Scan(
		&acct.AccountID, &acct.OwnerUserID, &acct.ILinkUserID, &acct.BotToken,
		&acct.BaseURL, &acct.CDNBaseURL, &acct.SyncBuf, &pausedMillis,
		&boundAt, &updatedAt,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return Account{}, ErrNotFound
	}
	if err != nil {
		return Account{}, fmt.Errorf("load weixin account: %w", err)
	}
	if pausedMillis > 0 {
		acct.PausedUntil = time.UnixMilli(pausedMillis).UTC()
	}
	acct.BoundAt = parseTime(boundAt)
	acct.UpdatedAt = parseTime(updatedAt)
	return acct, nil
}

func parseTime(raw string) time.Time {
	if t, err := time.Parse(time.RFC3339Nano, raw); err == nil {
		return t.UTC()
	}
	if t, err := time.Parse(time.RFC3339, raw); err == nil {
		return t.UTC()
	}
	return time.Time{}
}
