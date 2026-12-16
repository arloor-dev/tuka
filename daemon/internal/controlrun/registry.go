// Package controlrun owns local-device automation independently of model turns.
package controlrun

import (
	"context"
	"errors"
	"regexp"
	"sort"
	"sync"
	"time"

	"github.com/google/uuid"
)

var ErrPartial = errors.New("任务仅完成部分操作")

var ErrBrowserHandedOver = errors.New("用户在浏览器页面点击了「我要接管」")

var errClosed = errors.New("操控任务管理已关闭")

type View struct {
	ID        string    `json:"id"`
	UserID    string    `json:"-"`
	SessionID string    `json:"sessionId"`
	Kind      string    `json:"kind"`
	Target    string    `json:"target"`
	Status    string    `json:"status"`
	PID       int       `json:"pid,omitempty"`
	Step      int       `json:"step"`
	Action    string    `json:"action,omitempty"`
	Error     string    `json:"error,omitempty"`
	StartedAt time.Time `json:"startedAt"`
	UpdatedAt time.Time `json:"updatedAt"`
}
type Snapshot struct {
	CapturedAt string `json:"capturedAt"`
	Runs       []View `json:"runs"`
}
type Registry struct {
	mu           sync.Mutex
	runs         map[string]*Lease
	browserSlot  chan struct{}
	computerSlot chan struct{}
	closed       bool
}
type Lease struct {
	registry                                    *Registry
	view                                        View
	ctx                                         context.Context
	cancel                                      context.CancelCauseFunc
	acquiredBrowser, acquiredComputer, finished bool
}

func New() *Registry {
	return &Registry{
		runs:         map[string]*Lease{},
		browserSlot:  make(chan struct{}, 1),
		computerSlot: make(chan struct{}, 1),
	}
}

var browserTarget = regexp.MustCompile(`(?i)(^|[^a-z0-9])(msedge|edge|chrome|chromium)($|[^a-z0-9])`)

func (r *Registry) Begin(ctx context.Context, user, sessionID, kind, target string) (*Lease, error) {
	return r.BeginWithObserver(ctx, user, sessionID, kind, target, nil)
}

func (r *Registry) BeginWithObserver(ctx context.Context, user, sessionID, kind, target string, onQueued func(blocker View)) (*Lease, error) {
	// Only desktop runs can need both slots, always in computer → browser order.
	slots := []chan struct{}{r.computerSlot}
	if kind == "browser_agent" {
		slots = []chan struct{}{r.browserSlot}
	} else if browserTarget.MatchString(target) {
		slots = append(slots, r.browserSlot)
	}

	r.mu.Lock()
	if r.closed {
		r.mu.Unlock()
		return nil, errClosed
	}
	ctx, cancel := context.WithCancelCause(ctx)
	now := time.Now().UTC()
	l := &Lease{registry: r, ctx: ctx, cancel: cancel, view: View{ID: uuid.NewString(), UserID: user, SessionID: sessionID, Kind: kind, Target: target, Status: "queued", StartedAt: now, UpdatedAt: now}}
	r.runs[l.view.ID] = l
	// Keep recent terminal entries bounded without losing active or stopping runs.
	if len(r.runs) > 100 {
		var oldest *Lease
		for _, v := range r.runs {
			if v.finished && (oldest == nil || v.view.UpdatedAt.Before(oldest.view.UpdatedAt)) {
				oldest = v
			}
		}
		if oldest != nil {
			delete(r.runs, oldest.view.ID)
		}
	}
	r.mu.Unlock()
	for _, slot := range slots {
		if err := ctx.Err(); err != nil {
			l.Finish(err)
			return nil, err
		}
		r.mu.Lock()
		select {
		case slot <- struct{}{}:
		default:
			var blocker View
			if onQueued != nil {
				for _, active := range r.runs {
					if !active.finished && ((slot == r.browserSlot && active.acquiredBrowser) ||
						(slot == r.computerSlot && active.acquiredComputer)) {
						blocker = active.view
						break
					}
				}
			}
			r.mu.Unlock()
			if onQueued != nil {
				onQueued(blocker)
			}
			select {
			case slot <- struct{}{}:
			case <-ctx.Done():
				l.Finish(ctx.Err())
				return nil, ctx.Err()
			}
			r.mu.Lock()
		}
		if slot == r.browserSlot {
			l.acquiredBrowser = true
		} else {
			l.acquiredComputer = true
		}
		r.mu.Unlock()
	}
	r.mu.Lock()
	if err := ctx.Err(); err != nil {
		r.mu.Unlock()
		l.Finish(err)
		return nil, err
	}
	l.view.Status = "preparing"
	l.view.UpdatedAt = time.Now().UTC()
	r.mu.Unlock()
	return l, nil
}
func (l *Lease) Context() context.Context { return l.ctx }
func (l *Lease) PID(pid int) {
	r := l.registry
	r.mu.Lock()
	defer r.mu.Unlock()
	if !l.finished && l.ctx.Err() == nil {
		l.view.PID = pid
		l.view.Status = "running"
		l.view.UpdatedAt = time.Now().UTC()
	}
}
func (l *Lease) Progress(step int, action, target string) {
	r := l.registry
	r.mu.Lock()
	defer r.mu.Unlock()
	if !l.finished && l.ctx.Err() == nil {
		l.view.Step = step
		l.view.Action = action
		if target != "" {
			l.view.Target = target
		}
		l.view.UpdatedAt = time.Now().UTC()
	}
}
func (l *Lease) Finish(err error) {
	r := l.registry
	r.mu.Lock()
	defer r.mu.Unlock()
	if l.finished {
		return
	}
	l.finished = true
	switch {
	case errors.Is(context.Cause(l.ctx), ErrBrowserHandedOver):
		l.view.Status = "handed_over"
		if err != nil {
			l.view.Status = "failed"
		}
	case errors.Is(l.ctx.Err(), context.Canceled), errors.Is(err, context.Canceled):
		l.view.Status = "cancelled"
	case errors.Is(err, context.DeadlineExceeded):
		l.view.Status = "timeout"
	case errors.Is(err, ErrPartial):
		l.view.Status = "partial"
	case err != nil:
		l.view.Status = "failed"
	default:
		l.view.Status = "completed"
	}
	if err != nil {
		l.view.Error = err.Error()
	}
	l.view.UpdatedAt = time.Now().UTC()
	l.cancel(nil)
	if l.acquiredBrowser {
		<-r.browserSlot
	}
	if l.acquiredComputer {
		<-r.computerSlot
	}
}

func (r *Registry) Snapshot(user string) Snapshot {
	r.mu.Lock()
	defer r.mu.Unlock()
	s := Snapshot{CapturedAt: time.Now().UTC().Format("2006-01-02T15:04:05.000000000Z"), Runs: []View{}}
	for _, l := range r.runs {
		if l.view.UserID == user {
			s.Runs = append(s.Runs, l.view)
		}
	}
	sort.Slice(s.Runs, func(i, j int) bool { return s.Runs[i].StartedAt.Before(s.Runs[j].StartedAt) })
	return s
}
func (r *Registry) Close() {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.closed = true
	for _, l := range r.runs {
		l.cancel(nil)
	}
}

// HandoverBrowser cancels only the browser run that owns the browser slot.
func (r *Registry) HandoverBrowser() {
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, l := range r.runs {
		if l.acquiredBrowser && !l.finished && l.view.Kind == "browser_agent" && l.ctx.Err() == nil {
			l.view.Status = "handed_over"
			l.view.UpdatedAt = time.Now().UTC()
			l.cancel(ErrBrowserHandedOver)
		}
	}
}

func (r *Registry) FreezeForRestart() bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, run := range r.runs {
		if !run.finished {
			return false
		}
	}
	r.closed = true
	return true
}
