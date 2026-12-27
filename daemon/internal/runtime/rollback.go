package runtime

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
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

type forkReservation struct {
	count int
	done  chan struct{}
}

// TryAcquireSessionFork reserves a parent session for a non-destructive fork
// snapshot. Unlike TryAcquireSessionMutation, it allows concurrent active runs
// because ForkSession snapshots committed history under writeMu and trims
// unclosed in-flight tool calls, while still excluding destructive mutations
// (delete, rollback, restart freeze) so parent deletion never orphans a child.
func TryAcquireSessionFork(sessions session.Service, app, user, id string) (func(), bool) {
	if guard, ok := sessions.(interface {
		TryAcquireFork(string, string, string) (func(), bool)
	}); ok {
		return guard.TryAcquireFork(app, user, id)
	}
	return func() {}, true
}

// TryAcquireFork reserves a session for a concurrent-safe fork snapshot.
func (s *serializedSessionService) TryAcquireFork(app, user, id string) (func(), bool) {
	key := app + "\x00" + user + "\x00" + id
	s.registryMu.Lock()
	defer s.registryMu.Unlock()
	if s.restarting || s.rollbacks[key] || s.bgCommits[key] != nil {
		return nil, false
	}
	if s.forks == nil {
		s.forks = make(map[string]*forkReservation)
	}
	group := s.forks[key]
	if group == nil {
		group = &forkReservation{done: make(chan struct{})}
		s.forks[key] = group
	}
	group.count++
	released := false
	return func() {
		s.registryMu.Lock()
		defer s.registryMu.Unlock()
		if released {
			return
		}
		released = true
		group.count--
		if group.count == 0 {
			delete(s.forks, key)
			close(group.done)
		}
	}, true
}

// TryAcquireSessionMutation reserves an idle session for a short write without
// advertising a cancellable run. Plain ADK services have no shared registry.
func TryAcquireSessionMutation(sessions session.Service, app, user, id string) (func(), bool) {
	if guard, ok := sessions.(interface {
		TryAcquireBackgroundCommit(string, string, string) (func(), bool)
	}); ok {
		return guard.TryAcquireBackgroundCommit(app, user, id)
	}
	return func() {}, true
}

// TryAcquireBackgroundCommit reserves an idle session for a background write.
func (s *serializedSessionService) TryAcquireBackgroundCommit(app, user, id string) (func(), bool) {
	key := app + "\x00" + user + "\x00" + id
	s.registryMu.Lock()
	defer s.registryMu.Unlock()
	if s.restarting || s.runs[key] != nil || s.rollbacks[key] || s.bgCommits[key] != nil || s.forks[key] != nil {
		return nil, false
	}
	if s.bgCommits == nil {
		s.bgCommits = make(map[string]*bgCommit)
	}
	bg := &bgCommit{done: make(chan struct{})}
	s.bgCommits[key] = bg
	return func() {
		s.registryMu.Lock()
		defer s.registryMu.Unlock()
		delete(s.bgCommits, key)
		close(bg.done)
	}, true
}

// AcquireRun coordinates HTTP and Feishu runners with history truncation.
func (s *serializedSessionService) AcquireRun(app, user, id string, cancel context.CancelFunc) (func(), bool) {
	key := app + "\x00" + user + "\x00" + id
	s.registryMu.Lock()
	for bg := s.bgCommits[key]; bg != nil; bg = s.bgCommits[key] {
		s.registryMu.Unlock()
		<-bg.done
		s.registryMu.Lock()
	}
	defer s.registryMu.Unlock()
	if s.restarting || s.runs[key] != nil || s.rollbacks[key] {
		return nil, false
	}
	if s.runs == nil {
		s.runs = make(map[string]*sessionRun)
	}
	run := &sessionRun{cancel: cancel, done: make(chan struct{})}
	s.runs[key] = run
	return func() {
		s.registryMu.Lock()
		defer s.registryMu.Unlock()
		delete(s.runs, key)
		close(run.done)
	}, true
}

// RunActive reports execution across all channels, including cancellation cleanup.
func (s *serializedSessionService) RunActive(app, user, id string) bool {
	s.registryMu.RLock()
	defer s.registryMu.RUnlock()
	return s.runs[app+"\x00"+user+"\x00"+id] != nil
}

// RunningSessionIDs snapshots all channels without scanning saved sessions.
func (s *serializedSessionService) RunningSessionIDs(app, user string) []string {
	prefix := app + "\x00" + user + "\x00"
	s.registryMu.RLock()
	defer s.registryMu.RUnlock()
	ids := []string{}
	for key := range s.runs {
		if id, ok := strings.CutPrefix(key, prefix); ok {
			ids = append(ids, id)
		}
	}
	return ids
}

// CancelRun requests cancellation without releasing the reservation before cleanup.
func (s *serializedSessionService) CancelRun(app, user, id string) bool {
	s.registryMu.RLock()
	run := s.runs[app+"\x00"+user+"\x00"+id]
	s.registryMu.RUnlock()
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
	s.registryMu.Lock()
	for {
		var wait <-chan struct{}
		if bg := s.bgCommits[key]; bg != nil {
			wait = bg.done
		} else if fg := s.forks[key]; fg != nil {
			wait = fg.done
		}
		if wait == nil {
			break
		}
		s.registryMu.Unlock()
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-wait:
		}
		s.registryMu.Lock()
	}
	if err := ctx.Err(); err != nil {
		s.registryMu.Unlock()
		return nil, err
	}
	if s.restarting || s.rollbacks[key] {
		s.registryMu.Unlock()
		return nil, ErrSessionBusy
	}
	if s.rollbacks == nil {
		s.rollbacks = make(map[string]bool)
	}
	s.rollbacks[key] = true
	run := s.runs[key]
	s.registryMu.Unlock()
	release := func() { s.registryMu.Lock(); delete(s.rollbacks, key); s.registryMu.Unlock() }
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
func (s *serializedSessionService) Rollback(ctx context.Context, app, user, id, eventID, defaultProvider string) error {
	key := app + "\x00" + user + "\x00" + id
	s.registryMu.Lock()
	if s.runs[key] != nil || s.bgCommits[key] != nil || s.forks[key] != nil {
		s.registryMu.Unlock()
		return ErrSessionBusy
	}
	// Direct callers may not have reserved the session via BeginRollback.
	if !s.rollbacks[key] {
		if s.rollbacks == nil {
			s.rollbacks = make(map[string]bool)
		}
		s.rollbacks[key] = true
		defer func() { s.registryMu.Lock(); delete(s.rollbacks, key); s.registryMu.Unlock() }()
	}
	s.registryMu.Unlock()
	s.writeMu.Lock()
	defer s.writeMu.Unlock()
	response, err := s.Get(sessioncatalog.WithReadSource(ctx, "rollback"), &session.GetRequest{AppName: app, UserID: user, SessionID: id})
	if err != nil {
		return err
	}
	stored := response.Session
	events := stored.Events()
	cut := -1
	for i := 0; i < events.Len(); i++ {
		e := events.At(i)
		if e.ID == eventID && e.Author == "user" && e.Content != nil && !hitl.IsControlInput(e.Content) && e.Actions.Compaction == nil {
			cut = i
			break
		}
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
	// Preserve the provider atomically, without a synthetic event that would
	// survive if a later DELETE or UPDATE failed.
	if provider, _ := metadata["modelProvider"].(string); strings.TrimSpace(provider) == "" {
		metadata["modelProvider"] = adkbridge.HistoryProvider(events, defaultProvider)
	}
	for e := range events.All() {
		for k := range e.Actions.StateDelta {
			delete(state, k)
		}
	}
	for i := 0; i < cut; i++ {
		e := events.At(i)
		for k, v := range e.Actions.StateDelta {
			if !strings.HasPrefix(k, "app:") && !strings.HasPrefix(k, "user:") && !strings.HasPrefix(k, "temp:") {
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
	// Exact IDs preserve ADK's (timestamp,id) cut even for tied timestamps
	// and legacy timestamp encodings. All chunks share this transaction.
	for start := cut; start < events.Len(); start += 256 {
		end := min(start+256, events.Len())
		args := make([]any, 3, 3+end-start)
		args[0], args[1], args[2] = app, user, id
		for i := start; i < end; i++ {
			args = append(args, events.At(i).ID)
		}
		result, err := tx.ExecContext(ctx, `DELETE FROM events WHERE app_name=? AND user_id=? AND session_id=? AND id IN (?`+strings.Repeat(",?", end-start-1)+`)`, args...)
		if err != nil {
			return err
		}
		n, err := result.RowsAffected()
		if err != nil {
			return err
		}
		if n != int64(end-start) {
			return fmt.Errorf("rollback deleted %d events, expected %d", n, end-start)
		}
	}
	result, err := tx.ExecContext(ctx, "UPDATE sessions SET state=?, update_time=? WHERE app_name=? AND user_id=? AND id=?", string(encoded), time.Now().UTC(), app, user, id)
	if err != nil {
		return err
	}
	n, err := result.RowsAffected()
	if err != nil {
		return err
	}
	if n != 1 {
		return session.ErrNotFound
	}
	if err := sessionrun.ApplyRollbackTx(ctx, tx, sessionrun.Key{App: app, User: user, Session: id}); err != nil {
		return err
	}
	return tx.Commit()
}

func (s *serializedSessionService) FreezeForRestart() bool {
	s.registryMu.Lock()
	defer s.registryMu.Unlock()
	if s.restarting || len(s.runs)+len(s.bgCommits)+len(s.rollbacks)+len(s.forks) > 0 {
		return false
	}
	s.restarting = true
	return true
}
func (s *serializedSessionService) ThawAfterBusy() {
	s.registryMu.Lock()
	s.restarting = false
	s.registryMu.Unlock()
}
