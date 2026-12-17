package runtime

import (
	"context"
	"errors"
	"strings"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
)

// updateTitle changes display metadata without advancing ADK's history
// version. A generated title may only replace the initial title. An explicit
// rename passes nil and always takes precedence.
func (s *serializedSessionService) updateTitle(ctx context.Context, app, user, id string, expected *string, title string) (bool, error) {
	s.writeMu.Lock()
	defer s.writeMu.Unlock()
	// ADK merges subsequent event deltas into the stored state. Never write
	// a stale snapshot of the other keys or touch update_time here.
	result, err := s.db.ExecContext(ctx, `UPDATE sessions SET state=json_set(state,'$.title',?)
			WHERE app_name=? AND user_id=? AND id=?
			AND (? IS NULL OR COALESCE(json_extract(state,'$.title'),'')=?)`, title, app, user, id, expected, expected)
	if err != nil {
		return false, err
	}
	n, err := result.RowsAffected()
	return n == 1, err
}

// UpdateGeneratedTitle skips deleted sessions and titles edited by the user.
func UpdateGeneratedTitle(ctx context.Context, sessions session.Service, app, user, id, expected, title string) (bool, error) {
	if s, ok := sessions.(*serializedSessionService); ok {
		return s.updateTitle(ctx, app, user, id, &expected, title)
	}

	// Generic ADK stores (including InMemoryService) only expose AppendEvent.
	stored, err := sessions.Get(sessioncatalog.WithReadSource(ctx, "title"), &session.GetRequest{
		AppName: app, UserID: user, SessionID: id, ExcludeEvents: true,
	})
	if errors.Is(err, session.ErrNotFound) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	raw, _ := stored.Session.State().Get("title")
	current, _ := raw.(string)
	if strings.TrimSpace(current) != expected {
		return false, nil
	}
	err = RenameSession(ctx, sessions, stored.Session, title)
	if errors.Is(err, session.ErrNotFound) {
		return false, nil
	}
	return err == nil, err
}

// RenameSession persists an explicit rename for an already loaded session.
func RenameSession(ctx context.Context, sessions session.Service, stored session.Session, title string) error {
	if s, ok := sessions.(*serializedSessionService); ok {
		changed, err := s.updateTitle(ctx, stored.AppName(), stored.UserID(), stored.ID(), nil, title)
		if err == nil && !changed {
			return session.ErrNotFound
		}
		return err
	}
	event := session.NewEvent(ctx, "metadata-"+platform.NewUUID(ctx))
	event.Author = "system"
	event.Actions.StateDelta["title"] = title
	if ts := stored.LastUpdateTime(); !ts.IsZero() {
		event.Timestamp = ts
	}
	return sessions.AppendEvent(ctx, stored, event)
}
