package feishubind

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"strings"
	"time"
)

var (
	// ErrNotFound reports that a binding or pairing code does not exist.
	ErrNotFound = errors.New("feishu binding not found")
	// ErrAlreadyExists reports a uniqueness collision on open_id or user_id.
	ErrAlreadyExists = errors.New("feishu binding already exists")
)

// Binding is the durable 1:1 map between a Feishu open_id and the local product user.
type Binding struct {
	OpenID  string    `json:"openId"`
	UserID  string    `json:"userId"`
	BoundAt time.Time `json:"boundAt"`
}

// Token is a one-time pairing code issued to a Feishu user via /bind.
type Token struct {
	Value     string    `json:"code"`
	OpenID    string    `json:"openId"`
	ExpiresAt time.Time `json:"expiresAt"`
	CreatedAt time.Time `json:"createdAt"`
}

// Store persists Feishu account bindings and pairing codes in the local SQLite database.
type Store struct {
	db *sql.DB
}

const createBindingsTable = `CREATE TABLE IF NOT EXISTS tuka_feishu_bindings (
	open_id TEXT PRIMARY KEY,
	user_id TEXT NOT NULL UNIQUE,
	bound_at TEXT NOT NULL
)`

const createTokensTable = `CREATE TABLE IF NOT EXISTS tuka_feishu_bind_tokens (
	token TEXT PRIMARY KEY,
	open_id TEXT NOT NULL,
	expires_at TEXT NOT NULL,
	created_at TEXT NOT NULL
)`

const createTokensOpenIDIndex = `CREATE INDEX IF NOT EXISTS idx_tuka_feishu_bind_tokens_open_id ON tuka_feishu_bind_tokens (open_id)`
const createTokensExpiresIndex = `CREATE INDEX IF NOT EXISTS idx_tuka_feishu_bind_tokens_expires_at ON tuka_feishu_bind_tokens (expires_at)`

// Migrate creates the Feishu binding tables in SQLite idempotently.
func Migrate(ctx context.Context, db *sql.DB) error {
	if db == nil {
		return fmt.Errorf("feishu binding database handle is required")
	}
	for _, stmt := range []string{
		createBindingsTable,
		createTokensTable,
		createTokensOpenIDIndex,
		createTokensExpiresIndex,
	} {
		if _, err := db.ExecContext(ctx, stmt); err != nil {
			return fmt.Errorf("migrate feishu binding schema: %w", err)
		}
	}
	return nil
}

// NewStore wraps an existing SQLite handle and ensures the binding tables exist.
func NewStore(ctx context.Context, db *sql.DB) (*Store, error) {
	if err := Migrate(ctx, db); err != nil {
		return nil, err
	}
	return &Store{db: db}, nil
}

func (s *Store) lookupByOpenID(ctx context.Context, openID string) (Binding, error) {
	return scanBinding(s.db.QueryRowContext(ctx,
		"SELECT open_id, user_id, bound_at FROM tuka_feishu_bindings WHERE open_id = ?", openID))
}

func (s *Store) lookupByUserID(ctx context.Context, userID string) (Binding, error) {
	return scanBinding(s.db.QueryRowContext(ctx,
		"SELECT open_id, user_id, bound_at FROM tuka_feishu_bindings WHERE user_id = ?", userID))
}

func (s *Store) insertBinding(ctx context.Context, binding Binding) error {
	_, err := s.db.ExecContext(ctx,
		"INSERT INTO tuka_feishu_bindings (open_id, user_id, bound_at) VALUES (?, ?, ?)",
		binding.OpenID, binding.UserID, binding.BoundAt.UTC().Format(time.RFC3339Nano))
	if isUniqueViolation(err) {
		return ErrAlreadyExists
	}
	if err != nil {
		return fmt.Errorf("insert feishu binding: %w", err)
	}
	return nil
}

func (s *Store) deleteByOpenID(ctx context.Context, openID string) (bool, error) {
	return deleteBinding(ctx, s.db, "DELETE FROM tuka_feishu_bindings WHERE open_id = ?", openID)
}

func (s *Store) deleteByUserID(ctx context.Context, userID string) (bool, error) {
	return deleteBinding(ctx, s.db, "DELETE FROM tuka_feishu_bindings WHERE user_id = ?", userID)
}

func (s *Store) replaceToken(ctx context.Context, token Token) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return fmt.Errorf("begin bind token replace: %w", err)
	}
	defer func() { _ = tx.Rollback() }()
	nowStr := time.Now().UTC().Format(time.RFC3339Nano)
	if _, err := tx.ExecContext(ctx, "DELETE FROM tuka_feishu_bind_tokens WHERE expires_at < ?", nowStr); err != nil {
		return fmt.Errorf("prune expired bind tokens: %w", err)
	}
	if _, err := tx.ExecContext(ctx, "DELETE FROM tuka_feishu_bind_tokens WHERE open_id = ?", token.OpenID); err != nil {
		return fmt.Errorf("replace bind token: %w", err)
	}
	if _, err := tx.ExecContext(ctx,
		"INSERT INTO tuka_feishu_bind_tokens (token, open_id, expires_at, created_at) VALUES (?, ?, ?, ?)",
		token.Value, token.OpenID, token.ExpiresAt.UTC().Format(time.RFC3339Nano), token.CreatedAt.UTC().Format(time.RFC3339Nano)); err != nil {
		return fmt.Errorf("insert bind token: %w", err)
	}
	if err := tx.Commit(); err != nil {
		return fmt.Errorf("commit bind token replace: %w", err)
	}
	return nil
}

func (s *Store) getToken(ctx context.Context, value string) (Token, error) {
	var token Token
	var expiresAt, createdAt string
	err := s.db.QueryRowContext(ctx,
		"SELECT token, open_id, expires_at, created_at FROM tuka_feishu_bind_tokens WHERE token = ?", value).
		Scan(&token.Value, &token.OpenID, &expiresAt, &createdAt)
	if errors.Is(err, sql.ErrNoRows) {
		return Token{}, ErrNotFound
	}
	if err != nil {
		return Token{}, fmt.Errorf("get bind token: %w", err)
	}
	token.ExpiresAt = parseStoredTime(expiresAt)
	token.CreatedAt = parseStoredTime(createdAt)
	return token, nil
}

func (s *Store) listPendingTokens(ctx context.Context, now time.Time) ([]Token, error) {
	rows, err := s.db.QueryContext(ctx,
		"SELECT token, open_id, expires_at, created_at FROM tuka_feishu_bind_tokens WHERE expires_at > ? ORDER BY created_at DESC",
		now.UTC().Format(time.RFC3339Nano))
	if err != nil {
		return nil, fmt.Errorf("list pending bind tokens: %w", err)
	}
	defer func() { _ = rows.Close() }()
	var tokens []Token
	for rows.Next() {
		var tok Token
		var expiresAt, createdAt string
		if err := rows.Scan(&tok.Value, &tok.OpenID, &expiresAt, &createdAt); err != nil {
			return nil, fmt.Errorf("scan bind token: %w", err)
		}
		tok.ExpiresAt = parseStoredTime(expiresAt)
		tok.CreatedAt = parseStoredTime(createdAt)
		tokens = append(tokens, tok)
	}
	if err := rows.Err(); err != nil {
		return nil, fmt.Errorf("list pending bind tokens: %w", err)
	}
	return tokens, nil
}

func (s *Store) deleteToken(ctx context.Context, value string) error {
	if _, err := s.db.ExecContext(ctx, "DELETE FROM tuka_feishu_bind_tokens WHERE token = ?", value); err != nil {
		return fmt.Errorf("delete bind token: %w", err)
	}
	return nil
}

func scanBinding(row *sql.Row) (Binding, error) {
	var binding Binding
	var boundAt string
	err := row.Scan(&binding.OpenID, &binding.UserID, &boundAt)
	if errors.Is(err, sql.ErrNoRows) {
		return Binding{}, ErrNotFound
	}
	if err != nil {
		return Binding{}, fmt.Errorf("load feishu binding: %w", err)
	}
	binding.BoundAt = parseStoredTime(boundAt)
	return binding, nil
}

func deleteBinding(ctx context.Context, db *sql.DB, query, key string) (bool, error) {
	result, err := db.ExecContext(ctx, query, key)
	if err != nil {
		return false, fmt.Errorf("delete feishu binding: %w", err)
	}
	affected, err := result.RowsAffected()
	if err != nil {
		return false, fmt.Errorf("delete feishu binding: %w", err)
	}
	return affected > 0, nil
}

func parseStoredTime(raw string) time.Time {
	if parsed, err := time.Parse(time.RFC3339Nano, raw); err == nil {
		return parsed.UTC()
	}
	if parsed, err := time.Parse(time.RFC3339, raw); err == nil {
		return parsed.UTC()
	}
	return time.Time{}
}

func isUniqueViolation(err error) bool {
	if err == nil {
		return false
	}
	msg := strings.ToUpper(err.Error())
	return strings.Contains(msg, "UNIQUE CONSTRAINT FAILED") || strings.Contains(msg, "CONSTRAINT_UNIQUE")
}
