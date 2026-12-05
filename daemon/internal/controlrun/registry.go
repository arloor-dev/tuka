// Package controlrun owns local-device automation independently of model turns.
package controlrun

import (
	"context"
	"errors"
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
	mu     sync.Mutex
	runs   map[string]*Lease
	slot   chan struct{}
	closed bool
}
type Lease struct {
	registry           *Registry
	view               View
	ctx                context.Context
	cancel             context.CancelCauseFunc
	acquired, finished bool
}

func New() *Registry { return &Registry{runs: map[string]*Lease{}, slot: make(chan struct{}, 1)} }

// The shared lane intentionally serializes browser and native control: native
// window input can touch browser tabs, so independent locks would be unsafe.
func (r *Registry) Begin(ctx context.Context, user, sessionID, kind, target string) (*Lease, error) {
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
	select {
	case r.slot <- struct{}{}:
	case <-ctx.Done():
		l.Finish(ctx.Err())
		return nil, ctx.Err()
	}
	r.mu.Lock()
	l.acquired = true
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
	if l.acquired {
		<-r.slot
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

// HandoverBrowser cancels only the browser run that owns the shared slot.
func (r *Registry) HandoverBrowser() {
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, l := range r.runs {
		if l.acquired && !l.finished && l.view.Kind == "browser_agent" && l.ctx.Err() == nil {
			l.view.Status = "handed_over"
			l.view.UpdatedAt = time.Now().UTC()
			l.cancel(ErrBrowserHandedOver)
		}
	}
}
