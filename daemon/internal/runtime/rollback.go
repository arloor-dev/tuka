package runtime

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"time"

	"google.golang.org/adk/v2/session"
)

var ErrRollbackTarget = errors.New("rollback target must be a saved user message")
var ErrSessionBusy = errors.New("session is running")

type sessionRun struct {
	cancel context.CancelFunc
	done   chan struct{}
}

type bgCommit struct {
	done chan struct{}
}

// TryAcquireBackgroundCommit reserves an idle session for a background write.
func (s *serializedSessionService) TryAcquireBackgroundCommit(app, user, id string) (func(), bool) {
	key := app + "\x00" + user + "\x00" + id
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.runs[key] != nil || s.rollbacks[key] || s.bgCommits[key] != nil {
		return nil, false
	}
	if s.bgCommits == nil {
		s.bgCommits = make(map[string]*bgCommit)
	}
	bg := &bgCommit{done: make(chan struct{})}
	s.bgCommits[key] = bg
	return func() {
		s.mu.Lock()
		defer s.mu.Unlock()
		delete(s.bgCommits, key)
		close(bg.done)
	}, true
}

// AcquireRun coordinates HTTP and Feishu runners with history truncation.
func (s *serializedSessionService) AcquireRun(app, user, id string, cancel context.CancelFunc) (func(), bool) {
	key := app + "\x00" + user + "\x00" + id
	s.mu.Lock()
	for bg := s.bgCommits[key]; bg != nil; bg = s.bgCommits[key] {
		s.mu.Unlock()
		<-bg.done
		s.mu.Lock()
	}
	defer s.mu.Unlock()
	if s.runs[key] != nil || s.rollbacks[key] {
		return nil, false
	}
	if s.runs == nil {
		s.runs = make(map[string]*sessionRun)
	}
	run := &sessionRun{cancel: cancel, done: make(chan struct{})}
	s.runs[key] = run
	return func() {
		s.mu.Lock()
		defer s.mu.Unlock()
		delete(s.runs, key)
		close(run.done)
	}, true
}

// RunActive reports execution across all channels, including cancellation cleanup.
func (s *serializedSessionService) RunActive(app, user, id string) bool {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.runs[app+"\x00"+user+"\x00"+id] != nil
}

// CancelRun requests cancellation without releasing the reservation before cleanup.
func (s *serializedSessionService) CancelRun(app, user, id string) bool {
	s.mu.RLock()
	run := s.runs[app+"\x00"+user+"\x00"+id]
	s.mu.RUnlock()
	if run == nil {
		return false
	}
	run.cancel()
	return true
}

// BeginRollback reserves the session before cancellation, preventing another
// channel from starting a new run while the previous invocation unwinds.
// The caller must keep the reservation until history and client state are read.
func (s *serializedSessionService) BeginRollback(ctx context.Context, app, user, id string) (func(), error) {
	key := app + "\x00" + user + "\x00" + id
	s.mu.Lock()
	for bg := s.bgCommits[key]; bg != nil; bg = s.bgCommits[key] {
		s.mu.Unlock()
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-bg.done:
		}
		s.mu.Lock()
	}
	if err := ctx.Err(); err != nil {
		s.mu.Unlock()
		return nil, err
	}
	if s.rollbacks[key] {
		s.mu.Unlock()
		return nil, ErrSessionBusy
	}
	if s.rollbacks == nil {
		s.rollbacks = make(map[string]bool)
	}
	s.rollbacks[key] = true
	run := s.runs[key]
	s.mu.Unlock()
	release := func() { s.mu.Lock(); delete(s.rollbacks, key); s.mu.Unlock() }
	if run != nil {
		run.cancel()
		select {
		case <-run.done:
		case <-ctx.Done():
			release()
			return nil, ctx.Err()
		}
	}
	return release, nil
}

// Rollback removes the selected user turn, including all its tool and model
// events. ADK has no truncate API; this SQLite extension changes the event log
// and its derived session state in one transaction under the service writer lock.
func (s *serializedSessionService) Rollback(ctx context.Context, app, user, id, eventID string) error {
	key := app + "\x00" + user + "\x00" + id
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.runs[key] != nil || s.bgCommits[key] != nil {
		return ErrSessionBusy
	}
	response, err := s.next.Get(ctx, &session.GetRequest{AppName: app, UserID: user, SessionID: id})
	if err != nil {
		return err
	}
	stored := response.Session
	var events []*session.Event
	cut := -1
	for e := range stored.Events().All() {
		if e.Author == "user" && e.Content != nil && e.Actions.Compaction == nil {
			if e.ID == eventID {
				cut = len(events)
			}
		}
		events = append(events, e)
	}
	if cut < 0 {
		return ErrRollbackTarget
	}
	state := map[string]any{}
	for k, v := range stored.State().All() {
		if !strings.HasPrefix(k, "app:") && !strings.HasPrefix(k, "user:") && !strings.HasPrefix(k, "temp:") {
			state[k] = v
		}
	}
	// Metadata remains current; event-derived agent state is replayed from the
	// retained prefix, so removed skills and memory snapshots cannot leak back.
	metadata := map[string]any{}
	for _, k := range []string{"title", "starred", "modelProvider", "chatModelId", "chatThinkingLevel", "source", "scheduleName"} {
		if v, ok := state[k]; ok {
			metadata[k] = v
		}
	}
	for _, e := range events {
		for k := range e.Actions.StateDelta {
			delete(state, k)
		}
	}
	for _, e := range events[:cut] {
		for k, v := range e.Actions.StateDelta {
			if !strings.Contains(k, ":") || (!strings.HasPrefix(k, "app:") && !strings.HasPrefix(k, "user:") && !strings.HasPrefix(k, "temp:")) {
				state[k] = v
			}
		}
	}
	for k, v := range metadata {
		state[k] = v
	}
	encoded, err := json.Marshal(state)
	if err != nil {
		return err
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	for _, e := range events[cut:] {
		if _, err = tx.ExecContext(ctx, "DELETE FROM events WHERE app_name=? AND user_id=? AND session_id=? AND id=?", app, user, id, e.ID); err != nil {
			return err
		}
	}
	if _, err = tx.ExecContext(ctx, "UPDATE sessions SET state=?, update_time=? WHERE app_name=? AND user_id=? AND id=?", string(encoded), time.Now().UTC(), app, user, id); err != nil {
		return err
	}
	return tx.Commit()
}
