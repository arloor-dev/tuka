package runtime

import (
	"context"
	"fmt"
	"strings"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
)

// ChannelRun owns the same reservation from first-message initialization
// through runner cleanup. Only the owning goroutine closes it.
type ChannelRun struct {
	SessionID string
	Current   session.Session
	Context   context.Context
	Cancel    context.CancelFunc
	release   func()
}

// ChannelRunObserver mirrors a live turn. Its finish callback records the outcome
// and releases the reservation before publishing the final event.
type ChannelRunObserver func(userID, source string, turn *ChannelRun) (appendEvent func(*session.Event), finish func(error))

// BeginChannelRun reserves a new ID or reloads the selected conversation under
// its reservation. A waiting turn must not reuse a stale model or empty flag.
func BeginChannelRun(ctx context.Context, sessions session.Service, app, user string, selected session.Session) (*ChannelRun, error) {
	var id string
	if selected == nil {
		if a, ok := sessionrun.Current(ctx); ok && a.User == user && a.App == app {
			id = a.Session
		} else {
			id = platform.NewUUID(ctx)
		}
	} else {
		id = selected.ID()
	}
	ctx, cancel := context.WithCancel(ctx)
	run := &ChannelRun{SessionID: id, Context: ctx, Cancel: cancel}
	if guard, ok := sessions.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
	}); ok {
		release, acquired := guard.AcquireRun(app, user, id, cancel)
		if !acquired {
			cancel()
			return nil, ErrSessionBusy
		}
		run.release = release
	}
	if err := ctx.Err(); err != nil {
		run.Close()
		return nil, err
	}
	if selected != nil {
		// A feature rollback must not let an old channel overtake the frozen FIFO.
		if svc, ok := sessions.(*serializedSessionService); ok && svc.db != nil {
			if _, owned := sessionrun.Current(ctx); !owned {
				snap, e := sessionrun.New(svc.db, svc.readDB, "").Snapshot(ctx, sessionrun.Key{App: app, User: user, Session: id})
				if e != nil || snap.Gate != "ready" || len(snap.Queue) > 0 || snap.Active != nil {
					run.Close()
					return nil, ErrSessionBusy
				}
			}
		}
		current, err := loadChannelSession(ctx, sessions, app, user, id)
		if err != nil {
			run.Close()
			return nil, err
		}
		run.Current = current
	}
	return run, nil
}

// Close also covers setup failures. On success the runner closes the reservation
// before notifying clients that the turn finished or waiting on title generation.
func (r *ChannelRun) Close() {
	if r.release != nil {
		r.release()
		r.release = nil
	}
	r.Cancel()
}

func loadChannelSession(ctx context.Context, sessions session.Service, app, user, id string) (session.Session, error) {
	stored, err := sessions.Get(ctx, &session.GetRequest{
		AppName: app, UserID: user, SessionID: id, NumRecentEvents: 1,
	})
	if err != nil {
		return nil, err
	}
	if sessioncatalog.ReducedToolSource(stored.Session) == "" {
		return nil, session.ErrNotFound
	}
	return stored.Session, nil
}

// SetEmptyChannelModel changes the model only while the placeholder is idle
// and still empty, even if a different channel created it.
func SetEmptyChannelModel(ctx context.Context, sessions session.Service, selected session.Session, provider string) error {
	if selected == nil {
		return session.ErrNotFound
	}
	app, user, id := selected.AppName(), selected.UserID(), selected.ID()
	release, ok := TryAcquireSessionMutation(sessions, app, user, id)
	if !ok {
		return ErrSessionBusy
	}
	defer release()
	current, err := loadChannelSession(ctx, sessions, app, user, id)
	if err != nil {
		return err
	}
	if !sessioncatalog.IsEmptyChannel(current) {
		return fmt.Errorf("session is no longer empty")
	}
	provider = strings.ToLower(strings.TrimSpace(provider))
	raw, _ := current.State().Get("modelProvider")
	previous, _ := raw.(string)
	if strings.ToLower(strings.TrimSpace(previous)) == provider {
		return nil
	}
	event := session.NewEvent(ctx, "metadata-"+platform.NewUUID(ctx))
	event.Author = "system"
	event.Actions.StateDelta["modelProvider"] = provider
	event.Actions.StateDelta[sessioncatalog.ReducedToolSource(current)+"Empty"] = true
	return sessions.AppendEvent(ctx, current, event)
}
