package sessioncatalog

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"github.com/arloor/tuka/daemon/internal/hitl"

	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

// CheckSession checks ownership without materializing the ADK event history.
func (s *Store) CheckSession(ctx context.Context, app, user, sid string) error {
	var one int
	err := s.reader.QueryRowContext(ctx, `SELECT 1 FROM sessions WHERE app_name=? AND user_id=? AND id=?`, app, user, sid).Scan(&one)
	if errors.Is(err, sql.ErrNoRows) {
		return session.ErrNotFound
	}
	return err
}

// SubagentParent resolves an unscoped screenshot request without loading
// either event history. A deleted parent no longer grants access.
func (s *Store) SubagentParent(ctx context.Context, app, user, runID string) (string, error) {
	var sid string
	err := s.reader.QueryRowContext(ctx, `SELECT p.id FROM sessions c JOIN sessions p
		ON p.app_name=json_extract(c.state,'$.subagent_run.parent_app_name')
		AND p.user_id=json_extract(c.state,'$.subagent_run.parent_user_id')
		AND p.id=json_extract(c.state,'$.subagent_run.parent_session_id')
		WHERE c.user_id=? AND c.id=? AND p.app_name=? AND p.user_id=?
		AND json_extract(c.state,'$.subagent_run.parent_session_id') IS NOT NULL`,
		user, runID, app, user).Scan(&sid)
	return sid, err
}

// Title reads the current title without loading the session's event history.
func (s *Store) Title(ctx context.Context, app, user, sid string) (string, error) {
	var title sql.NullString
	err := s.reader.QueryRowContext(ctx, `SELECT json_extract(state,'$.title') FROM sessions WHERE app_name=? AND user_id=? AND id=?`, app, user, sid).Scan(&title)
	if errors.Is(err, sql.ErrNoRows) {
		return "", session.ErrNotFound
	}
	return title.String, err
}

// WorkspaceRoots returns only the JSON array; absent legacy bindings are distinct
// from a missing session. Keep parsing and fallback policy in workspace.
func (s *Store) WorkspaceRoots(ctx context.Context, app, user, sid string) ([]any, error) {
	var raw sql.NullString
	err := s.reader.QueryRowContext(ctx, `SELECT CASE WHEN json_type(state,'$.workspaceRoots')='array' THEN json_extract(state,'$.workspaceRoots') END FROM sessions WHERE app_name=? AND user_id=? AND id=?`, app, user, sid).Scan(&raw)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, session.ErrNotFound
	}
	if err != nil || !raw.Valid {
		return nil, err
	}
	var roots []any
	err = json.Unmarshal([]byte(raw.String), &roots)
	return roots, err
}

// UserEventIDs preserves the ADK order and distinguishes missing sessions from
// invocations without a user event (the latter yield a single NULL join row).
func (s *Store) UserEventIDs(ctx context.Context, app, user, sid, invocation string) ([]string, error) {
	rows, err := s.reader.QueryContext(ctx, `SELECT e.id FROM sessions s LEFT JOIN events e
 ON e.app_name=s.app_name AND e.user_id=s.user_id AND e.session_id=s.id AND e.invocation_id=? AND e.author='user'
 WHERE s.app_name=? AND s.user_id=? AND s.id=? ORDER BY e.timestamp,e.id`, invocation, app, user, sid)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var ids []string
	found := false
	for rows.Next() {
		var id sql.NullString
		if err := rows.Scan(&id); err != nil {
			return nil, err
		}
		found = true
		if id.Valid {
			ids = append(ids, id.String)
		}
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	if !found {
		return nil, session.ErrNotFound
	}
	return ids, nil
}

// IsRollbackTarget distinguishes a missing session from an invalid event before
// cancellation. Decode just one row with ADK's Content and EventActions types.
func (s *Store) IsRollbackTarget(ctx context.Context, app, user, sid, eventID string) (bool, error) {
	var content, actions []byte
	err := s.reader.QueryRowContext(ctx, `SELECT e.content,e.actions FROM sessions s
 LEFT JOIN events e ON e.app_name=s.app_name AND e.user_id=s.user_id AND e.session_id=s.id
 AND e.id=? AND e.author='user' WHERE s.app_name=? AND s.user_id=? AND s.id=?`, eventID, app, user, sid).Scan(&content, &actions)
	if errors.Is(err, sql.ErrNoRows) {
		return false, session.ErrNotFound
	}
	if err != nil || len(content) == 0 {
		return false, err
	}
	var body *genai.Content
	if err := json.Unmarshal(content, &body); err != nil {
		return false, err
	}
	var a session.EventActions
	if len(actions) > 0 {
		if err := json.Unmarshal(actions, &a); err != nil {
			return false, err
		}
	}
	return body != nil && !hitl.IsControlInput(body) && a.Compaction == nil, nil
}

type readSourceKey struct{}

// WithReadSource labels slow reads with a fixed operation name, never user data.
func WithReadSource(ctx context.Context, source string) context.Context {
	return context.WithValue(ctx, readSourceKey{}, source)
}

func ReadSource(ctx context.Context) string {
	source, _ := ctx.Value(readSourceKey{}).(string)
	return source
}
