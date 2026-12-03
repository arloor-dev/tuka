package feishuselection

import (
	"context"
	"database/sql"
	"fmt"
	"strings"
	"time"
)

const tableName = "tuke_feishu_session_selections"

// Store persists the selected conversation for one Feishu scope and session
// owner without mutating ADK session metadata.
type Store struct {
	db *sql.DB
}

func New(db *sql.DB) (*Store, error) {
	if db == nil {
		return nil, fmt.Errorf("Feishu session selection database is required")
	}
	return &Store{db: db}, nil
}

func Migrate(ctx context.Context, db *sql.DB) error {
	if db == nil {
		return fmt.Errorf("Feishu session selection database is required")
	}
	_, err := db.ExecContext(ctx, `
		CREATE TABLE IF NOT EXISTS `+tableName+` (
			scope_key TEXT NOT NULL,
			owner_user_id TEXT NOT NULL,
			session_id TEXT NOT NULL,
			updated_at INTEGER NOT NULL,
			PRIMARY KEY (scope_key, owner_user_id)
		)`)
	if err != nil {
		return fmt.Errorf("create Feishu session selections: %w", err)
	}
	return nil
}

func (s *Store) Get(ctx context.Context, scopeKey, ownerUserID string) (string, bool, error) {
	scopeKey, ownerUserID, err := selectionKey(scopeKey, ownerUserID)
	if err != nil {
		return "", false, err
	}
	var sessionID string
	err = s.db.QueryRowContext(ctx, `
		SELECT session_id
		FROM `+tableName+`
		WHERE scope_key = ? AND owner_user_id = ?`,
		scopeKey, ownerUserID,
	).Scan(&sessionID)
	if err == sql.ErrNoRows {
		return "", false, nil
	}
	if err != nil {
		return "", false, fmt.Errorf("get Feishu session selection: %w", err)
	}
	return sessionID, true, nil
}

func (s *Store) Set(ctx context.Context, scopeKey, ownerUserID, sessionID string) error {
	scopeKey, ownerUserID, err := selectionKey(scopeKey, ownerUserID)
	if err != nil {
		return err
	}
	sessionID = strings.TrimSpace(sessionID)
	if sessionID == "" {
		return fmt.Errorf("session id is required")
	}
	_, err = s.db.ExecContext(ctx, `
		INSERT INTO `+tableName+` (scope_key, owner_user_id, session_id, updated_at)
		VALUES (?, ?, ?, ?)
		ON CONFLICT(scope_key, owner_user_id) DO UPDATE SET
			session_id = excluded.session_id,
			updated_at = excluded.updated_at`,
		scopeKey, ownerUserID, sessionID, time.Now().UTC().UnixMilli(),
	)
	if err != nil {
		return fmt.Errorf("set Feishu session selection: %w", err)
	}
	return nil
}

func (s *Store) Clear(ctx context.Context, scopeKey, ownerUserID string) error {
	scopeKey, ownerUserID, err := selectionKey(scopeKey, ownerUserID)
	if err != nil {
		return err
	}
	if _, err := s.db.ExecContext(ctx, `
		DELETE FROM `+tableName+`
		WHERE scope_key = ? AND owner_user_id = ?`,
		scopeKey, ownerUserID,
	); err != nil {
		return fmt.Errorf("clear Feishu session selection: %w", err)
	}
	return nil
}

func selectionKey(scopeKey, ownerUserID string) (string, string, error) {
	scopeKey = strings.TrimSpace(scopeKey)
	ownerUserID = strings.TrimSpace(ownerUserID)
	if scopeKey == "" || ownerUserID == "" {
		return "", "", fmt.Errorf("scope key and owner user id are required")
	}
	return scopeKey, ownerUserID, nil
}
