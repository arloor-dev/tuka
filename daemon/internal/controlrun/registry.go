// Package controlrun owns local-device automation independently of model turns.
package controlrun

import (
	"context"
	"errors"
	"github.com/google/uuid"
	"sort"
	"sync"
	"time"
)

var ErrPartial = errors.New("任务仅完成部分操作")

var ErrHumanControl = errors.New("用户已接管本机；停止操作，不要重试，等待用户点击交回 Agent 并明确要求继续")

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
	CapturedAt   string `json:"capturedAt"`
	HumanControl bool   `json:"humanControl"`
	Runs         []View `json:"runs"`
}
type Registry struct {
	mu     sync.Mutex
	runs   map[string]*Lease
	slot   chan struct{}
	human  bool
	closed bool
}
type Lease struct {
	registry           *Registry
	view               View
	ctx                context.Context
	cancel             context.CancelFunc
	acquired, finished bool
	retrying           bool
	retryCleanup       func(context.Context) error
}

func New() *Registry { return &Registry{runs: map[string]*Lease{}, slot: make(chan struct{}, 1)} }

// The shared lane intentionally serializes browser and native control: native
// window input can touch browser tabs, so independent locks would be unsafe.
func (r *Registry) Begin(ctx context.Context, user, sessionID, kind, target string) (*Lease, error) {
	r.mu.Lock()
	if r.human || r.closed {
		r.mu.Unlock()
		return nil, ErrHumanControl
	}
	ctx, cancel := context.WithCancel(ctx)
	now := time.Now().UTC()
	l := &Lease{registry: r, ctx: ctx, cancel: cancel, view: View{ID: uuid.NewString(), UserID: user, SessionID: sessionID, Kind: kind, Target: target, Status: "queued", StartedAt: now, UpdatedAt: now}}
	r.runs[l.view.ID] = l
	// Keep recent terminal entries bounded without losing active or stopping runs.
	if len(r.runs) > 100 {
		var oldest *Lease
		for _, v := range r.runs {
			if v.finished && v.view.Status != "stop_failed" && (oldest == nil || v.view.UpdatedAt.Before(oldest.view.UpdatedAt)) {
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
	if ctx.Err() != nil || r.human || r.closed {
		r.mu.Unlock()
		l.Finish(ErrHumanControl)
		return nil, ErrHumanControl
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
	case l.view.Status == "stop_failed":
	case l.view.Status == "stopping":
		l.view.Status = "handed_over"
	case errors.Is(l.ctx.Err(), context.Canceled):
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
	l.cancel()
	if l.acquired {
		<-r.slot
	}
}

// CleanupFailed keeps the device blocked when revocation cannot be confirmed.
func (l *Lease) CleanupFailed(err error, retry func(context.Context) error) {
	r := l.registry
	r.mu.Lock()
	defer r.mu.Unlock()
	r.human = true
	l.view.Status = "stop_failed"
	l.retryCleanup = retry
	l.view.Error = err.Error()
}
func (r *Registry) Snapshot(user string) Snapshot {
	r.mu.Lock()
	defer r.mu.Unlock()
	s := Snapshot{CapturedAt: time.Now().UTC().Format("2006-01-02T15:04:05.000000000Z"), HumanControl: r.human, Runs: []View{}}
	for _, l := range r.runs {
		if l.view.UserID == user {
			s.Runs = append(s.Runs, l.view)
		}
	}
	sort.Slice(s.Runs, func(i, j int) bool { return s.Runs[i].StartedAt.Before(s.Runs[j].StartedAt) })
	return s
}
func (r *Registry) Takeover(user, id string) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	l, ok := r.runs[id]
	if !ok || l.view.UserID != user {
		return false
	}
	if l.finished {
		return true
	}
	r.human = true
	for _, v := range r.runs {
		if !v.finished {
			v.view.Status = "stopping"
			v.view.UpdatedAt = time.Now().UTC()
			v.cancel()
		}
	}
	return true
}

// RetryStop repeats the failed cleanup while leaving the device locked for human control.
func (r *Registry) RetryStop(ctx context.Context, user, id string) (bool, error) {
	r.mu.Lock()
	l := r.runs[id]
	if l == nil || l.view.UserID != user || l.view.Status != "stop_failed" {
		r.mu.Unlock()
		return false, nil
	}
	if !l.finished || l.retrying {
		r.mu.Unlock()
		return true, errors.New("正在停止，请稍候")
	}
	retry := l.retryCleanup
	if retry == nil {
		r.mu.Unlock()
		return true, errors.New("当前操控方式无法重试停止")
	}
	l.retrying = true
	r.mu.Unlock()

	err := retry(ctx)
	r.mu.Lock()
	defer r.mu.Unlock()
	l.retrying = false
	l.view.UpdatedAt = time.Now().UTC()
	if err != nil {
		l.view.Error = err.Error()
		return true, err
	}
	l.view.Status = "handed_over"
	l.view.Error = ""
	l.retryCleanup = nil
	return true, nil
}

func (r *Registry) Resume() error {
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, l := range r.runs {
		if !l.finished || l.view.Status == "stop_failed" {
			return errors.New("操作尚未确认停止，暂时不能交回 Agent")
		}
	}
	r.human = false
	return nil
}
func (r *Registry) Close() {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.closed = true
	for _, l := range r.runs {
		l.cancel()
	}
}

// TakeoverActive is called only by the authenticated local browser extension.
func (r *Registry) TakeoverActive() {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.human = true
	for _, l := range r.runs {
		if !l.finished {
			l.view.Status = "stopping"
			l.view.UpdatedAt = time.Now().UTC()
			l.cancel()
		}
	}
}
