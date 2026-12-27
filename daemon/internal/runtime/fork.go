package runtime

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool/toolconfirmation"
)

var ErrCannotForkSideChat = errors.New("side chat session cannot be forked")

// ForkResult summarizes a newly created side-chat fork.
type ForkResult struct {
	SessionID        string
	ParentSessionID  string
	ForkAfterEventID string
	ForkTurnCount    int
	Title            string
	Model            string
	UpdatedAt        time.Time
}

// ForkSession clones a parent session's full history up to the last safe,
// tool-call-closed event boundary into a new side-chat session marked with
// state["side_chat"].
func ForkSession(ctx context.Context, sessions session.Service, app, user, parentSessionID, newSessionID, title, defaultProvider string) (ForkResult, error) {
	if forker, ok := sessions.(interface {
		ForkSession(context.Context, string, string, string, string, string, string) (ForkResult, error)
	}); ok {
		return forker.ForkSession(ctx, app, user, parentSessionID, newSessionID, title, defaultProvider)
	}
	return forkGenericSession(ctx, sessions, app, user, parentSessionID, newSessionID, title, defaultProvider)
}

func (s *serializedSessionService) ForkSession(ctx context.Context, app, user, parentSessionID, newSessionID, title, defaultProvider string) (ForkResult, error) {
	s.writeMu.Lock()
	defer s.writeMu.Unlock()

	response, err := s.Get(sessioncatalog.WithReadSource(ctx, "side_chat_fork"), &session.GetRequest{
		AppName:   app,
		UserID:    user,
		SessionID: parentSessionID,
	})
	if err != nil {
		return ForkResult{}, err
	}
	parent := response.Session
	if isSideChatSession(parent) {
		return ForkResult{}, ErrCannotForkSideChat
	}
	events := parent.Events()
	cut, forkAfterID, forkTurns := safeForkCut(events)
	now := time.Now().UTC()
	childState, resolvedTitle, resolvedModel := buildForkedState(parent, events, cut, parentSessionID, forkAfterID, forkTurns, title, defaultProvider, now)

	encodedState, err := json.Marshal(childState)
	if err != nil {
		return ForkResult{}, fmt.Errorf("encode forked session state: %w", err)
	}

	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return ForkResult{}, err
	}
	defer func() { _ = tx.Rollback() }()

	if _, err := tx.ExecContext(
		ctx,
		`INSERT INTO sessions (app_name, user_id, id, state, update_time) VALUES (?, ?, ?, ?, ?)`,
		app, user, newSessionID, string(encodedState), now,
	); err != nil {
		return ForkResult{}, fmt.Errorf("insert forked session: %w", err)
	}

	if cut > 0 {
		cols, err := tableCopyColumns(ctx, tx, "events", "session_id")
		if err != nil {
			return ForkResult{}, err
		}
		colList := strings.Join(cols, ", ")
		first := asynctask.FirstInput(events)
		for start := 0; start < cut; start += 256 {
			end := min(start+256, cut)
			args := make([]any, 4, 4+end-start)
			args[0] = newSessionID
			args[1] = app
			args[2] = user
			args[3] = parentSessionID
			var detached []*session.Event
			for i := start; i < end; i++ {
				original := events.At(i)
				ev := sessionrun.Detached(asynctask.ForkEvent(parent, newSessionID, first, original))
				if ev == nil {
					continue
				}
				args = append(args, ev.ID)
				if ev != original {
					detached = append(detached, ev)
				}
			}
			if len(args) == 4 {
				continue
			}
			stmt := `INSERT INTO events (session_id, ` + colList + `) SELECT ?, ` + colList +
				` FROM events WHERE app_name=? AND user_id=? AND session_id=? AND id IN (?` +
				strings.Repeat(",?", len(args)-5) + `)`
			if _, err := tx.ExecContext(ctx, stmt, args...); err != nil {
				return ForkResult{}, fmt.Errorf("clone forked events: %w", err)
			}
			// Patch only the child rows inside the clone transaction. An ACK
			// on a model response must not re-encode its signed content.
			for _, ev := range detached {
				meta, err := json.Marshal(ev.CustomMetadata)
				if err != nil {
					return ForkResult{}, err
				}
				var content []byte
				if asynctask.Internal(ev) {
					content, err = json.Marshal(ev.Content)
					if err != nil {
						return ForkResult{}, err
					}
				}
				if _, err := tx.ExecContext(ctx, `UPDATE events SET custom_metadata=?, content=COALESCE(?,content)
					WHERE app_name=? AND user_id=? AND session_id=? AND id=?`, meta, content, app, user, newSessionID, ev.ID); err != nil {
					return ForkResult{}, fmt.Errorf("detach forked async history: %w", err)
				}
			}
		}
		if err := cloneCommittedArtifactsTx(ctx, tx, app, user, parentSessionID, newSessionID); err != nil {
			return ForkResult{}, err
		}
	}

	if err := tx.Commit(); err != nil {
		return ForkResult{}, err
	}

	return ForkResult{
		SessionID:        newSessionID,
		ParentSessionID:  parentSessionID,
		ForkAfterEventID: forkAfterID,
		ForkTurnCount:    forkTurns,
		Title:            resolvedTitle,
		Model:            resolvedModel,
		UpdatedAt:        now,
	}, nil
}

func forkGenericSession(ctx context.Context, sessions session.Service, app, user, parentSessionID, newSessionID, title, defaultProvider string) (ForkResult, error) {
	response, err := sessions.Get(ctx, &session.GetRequest{
		AppName:   app,
		UserID:    user,
		SessionID: parentSessionID,
	})
	if err != nil {
		return ForkResult{}, err
	}
	parent := response.Session
	if isSideChatSession(parent) {
		return ForkResult{}, ErrCannotForkSideChat
	}
	events := parent.Events()
	cut, forkAfterID, forkTurns := safeForkCut(events)
	now := time.Now().UTC()
	childState, resolvedTitle, resolvedModel := buildForkedState(parent, events, cut, parentSessionID, forkAfterID, forkTurns, title, defaultProvider, now)

	created, err := sessions.Create(ctx, &session.CreateRequest{
		AppName:   app,
		UserID:    user,
		SessionID: newSessionID,
		State:     childState,
	})
	if err != nil {
		return ForkResult{}, err
	}
	child := created.Session
	first := asynctask.FirstInput(events)
	for i := 0; i < cut; i++ {
		ev := sessionrun.Detached(asynctask.ForkEvent(parent, newSessionID, first, events.At(i)))
		if ev == nil {
			continue
		}
		cloned := *ev
		cloned.Actions.StateDelta = nil
		if err := sessions.AppendEvent(ctx, child, &cloned); err != nil {
			return ForkResult{}, err
		}
	}
	return ForkResult{
		SessionID:        newSessionID,
		ParentSessionID:  parentSessionID,
		ForkAfterEventID: forkAfterID,
		ForkTurnCount:    forkTurns,
		Title:            resolvedTitle,
		Model:            resolvedModel,
		UpdatedAt:        now,
	}, nil
}

func isSideChatSession(s session.Session) bool {
	if s == nil || s.State() == nil {
		return false
	}
	raw, err := s.State().Get(sessioncatalog.SideChatStateKey)
	if err != nil || raw == nil {
		return false
	}
	m, ok := raw.(map[string]any)
	if !ok {
		return false
	}
	parentID, _ := m["parentSessionId"].(string)
	return strings.TrimSpace(parentID) != ""
}

func tableCopyColumns(ctx context.Context, tx *sql.Tx, table, excludeCol string) ([]string, error) {
	rows, err := tx.QueryContext(ctx, `PRAGMA table_info("`+table+`")`)
	if err != nil {
		return nil, fmt.Errorf("inspect %s table columns: %w", table, err)
	}
	defer func() { _ = rows.Close() }()
	var cols []string
	for rows.Next() {
		var (
			cid        int
			name, typ  string
			notNull    int
			dfltValue  sql.NullString
			primaryKey int
		)
		if err := rows.Scan(&cid, &name, &typ, &notNull, &dfltValue, &primaryKey); err != nil {
			return nil, fmt.Errorf("scan %s table info: %w", table, err)
		}
		if name == excludeCol {
			continue
		}
		cols = append(cols, `"`+strings.ReplaceAll(name, `"`, `""`)+`"`)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	if len(cols) == 0 {
		return nil, fmt.Errorf("%s table has no copyable columns", table)
	}
	return cols, nil
}

func cloneCommittedArtifactsTx(ctx context.Context, tx *sql.Tx, app, user, parentSessionID, newSessionID string) error {
	var exists int
	if err := tx.QueryRowContext(
		ctx,
		`SELECT COUNT(1) FROM sqlite_master WHERE type='table' AND name='tuka_artifact_versions'`,
	).Scan(&exists); err != nil || exists == 0 {
		return err
	}
	cols, err := tableCopyColumns(ctx, tx, "tuka_artifact_versions", "session_id")
	if err != nil {
		return err
	}
	colList := strings.Join(cols, ", ")
	stmt := `INSERT OR IGNORE INTO tuka_artifact_versions (session_id, ` + colList + `)
		SELECT ?, ` + colList + `
		FROM tuka_artifact_versions
		WHERE app_name=? AND user_id=? AND session_id=? AND status='stored'`
	if _, err := tx.ExecContext(ctx, stmt, newSessionID, app, user, parentSessionID); err != nil {
		return fmt.Errorf("clone forked artifact versions: %w", err)
	}
	return nil
}

// safeForkCut trims any trailing partial events and checks ONLY the trailing
// invocation for unclosed in-flight tool calls. Earlier interrupted invocations
// are preserved untouched so historical interruptions never wipe out later turns.
func safeForkCut(events session.Events) (cut int, lastEventID string, userTurns int) {
	n := events.Len()
	for n > 0 && (events.At(n-1) == nil || events.At(n-1).Partial) {
		n--
	}
	cut = n
	if n > 0 {
		tailInv := ""
		for i := n - 1; i >= 0; i-- {
			if ev := events.At(i); ev != nil && strings.TrimSpace(ev.InvocationID) != "" {
				tailInv = ev.InvocationID
				break
			}
		}
		tailStart := n
		if tailInv != "" {
			for tailStart > 0 {
				ev := events.At(tailStart - 1)
				if ev == nil || ev.InvocationID != tailInv {
					break
				}
				tailStart--
			}
		} else {
			tailStart = max(0, n-1)
		}

		unclosedByID := map[string]int{}
		askCalls := map[string]int{}
		unclosedAnon := []struct {
			name string
			idx  int
		}{}
		for i := tailStart; i < n; i++ {
			ev := events.At(i)
			if ev == nil || ev.Content == nil {
				continue
			}
			for _, part := range ev.Content.Parts {
				if part == nil {
					continue
				}
				if part.FunctionCall != nil {
					callID := strings.TrimSpace(part.FunctionCall.ID)
					if callID != "" {
						if _, exists := unclosedByID[callID]; !exists {
							at := i
							if part.FunctionCall.Name == "ask_user" {
								askCalls[callID] = i
							}
							if part.FunctionCall.Name == toolconfirmation.FunctionCallName {
								if orig, err := toolconfirmation.OriginalCallFrom(part.FunctionCall); err == nil && orig.Name == "ask_user" {
									if index, ok := askCalls[orig.ID]; ok {
										at = index
									}
								}
							}
							unclosedByID[callID] = at
						}
					} else {
						unclosedAnon = append(unclosedAnon, struct {
							name string
							idx  int
						}{name: part.FunctionCall.Name, idx: i})
					}
				}
				if part.FunctionResponse != nil {
					callID := strings.TrimSpace(part.FunctionResponse.ID)
					if callID != "" {
						delete(unclosedByID, callID)
					} else if len(unclosedAnon) > 0 {
						matched := -1
						for k, pending := range unclosedAnon {
							if pending.name == part.FunctionResponse.Name {
								matched = k
								break
							}
						}
						if matched < 0 {
							matched = 0
						}
						unclosedAnon = append(unclosedAnon[:matched], unclosedAnon[matched+1:]...)
					}
				}
			}
		}
		for _, idx := range unclosedByID {
			if idx < cut {
				cut = idx
			}
		}
		for _, pending := range unclosedAnon {
			if pending.idx < cut {
				cut = pending.idx
			}
		}
		for cut > 0 && (events.At(cut-1) == nil || events.At(cut-1).Partial) {
			cut--
		}
	}
	if cut > 0 {
		lastEventID = events.At(cut - 1).ID
	}
	for i := 0; i < cut; i++ {
		ev := events.At(i)
		if isRealUserTurnEvent(ev) {
			userTurns++
		}
	}
	return cut, lastEventID, userTurns
}

func isRealUserTurnEvent(ev *session.Event) bool {
	if ev == nil || ev.Author != "user" || ev.Content == nil || ev.Actions.Compaction != nil {
		return false
	}
	if strings.HasPrefix(ev.InvocationID, "metadata-") || strings.HasPrefix(ev.InvocationID, "workspace-snapshot-") || strings.HasPrefix(ev.InvocationID, "memory-snapshot-") {
		return false
	}
	for _, p := range ev.Content.Parts {
		if p != nil && p.FunctionResponse == nil && (strings.TrimSpace(p.Text) != "" || p.InlineData != nil || p.FileData != nil) {
			return true
		}
	}
	return false
}

func buildForkedState(
	parent session.Session,
	events session.Events,
	cut int,
	parentSessionID, forkAfterID string,
	forkTurns int,
	title, defaultProvider string,
	now time.Time,
) (map[string]any, string, string) {
	state := map[string]any{}
	for k, v := range parent.State().All() {
		if strings.HasPrefix(k, "app:") || strings.HasPrefix(k, "user:") || strings.HasPrefix(k, "temp:") {
			continue
		}
		state[k] = v
	}
	// Replay event-derived state up to the fork cut so later deltas cannot leak.
	for i := 0; i < events.Len(); i++ {
		ev := events.At(i)
		if ev == nil {
			continue
		}
		for k := range ev.Actions.StateDelta {
			delete(state, k)
		}
	}
	for i := 0; i < cut; i++ {
		ev := events.At(i)
		if ev == nil {
			continue
		}
		for k, v := range ev.Actions.StateDelta {
			if !strings.HasPrefix(k, "app:") && !strings.HasPrefix(k, "user:") && !strings.HasPrefix(k, "temp:") {
				state[k] = v
			}
		}
	}

	// Preserve non-channel metadata from parent session.
	for _, k := range []string{"projectId", "workspaceRoots", "modelProvider", "chatModelId", "chatThinkingLevel"} {
		if v, err := parent.State().Get(k); err == nil && v != nil {
			state[k] = v
		}
	}
	// Strip channel-specific flags so the forked side chat is a desktop side chat.
	for _, drop := range []string{"source", "feishuEmpty", "weixinEmpty", "scheduleName", "starred"} {
		delete(state, drop)
	}

	model, _ := state["modelProvider"].(string)
	if strings.TrimSpace(model) == "" {
		model = adkbridge.HistoryProvider(events, defaultProvider)
		if strings.TrimSpace(model) != "" {
			state["modelProvider"] = model
		}
	}

	resolvedTitle := strings.TrimSpace(title)
	if resolvedTitle == "" {
		resolvedTitle = "侧边会话"
	}
	state["title"] = resolvedTitle
	state[sessioncatalog.ActivityTimeStateKey] = now.UnixMilli()
	state[sessioncatalog.SideChatStateKey] = map[string]any{
		"parentSessionId":  parentSessionID,
		"forkAfterEventId": forkAfterID,
		"forkTurnCount":    forkTurns,
		"createdAt":        now.UnixMilli(),
	}
	return state, resolvedTitle, model
}
