// Package controlrun owns local-device automation independently of model turns.
package controlrun

import (
	"context"
	"errors"
	"regexp"
	"slices"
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
	mu      sync.Mutex
	runs    map[string]*Lease
	active  []*Lease
	recent  []string
	waiting []*Lease
	changed chan struct{}
	closed  bool
}

type Lease struct {
	registry     *Registry
	view         View
	ctx          context.Context
	cancel       context.CancelCauseFunc
	browserGroup string // Empty means exclusive access for legacy browser connections.
	usesBrowser  bool
	finished     bool
}

func New() *Registry {
	return &Registry{runs: map[string]*Lease{}, changed: make(chan struct{})}
}

func (l *Lease) conflicts(other *Lease) bool {
	if l.view.Kind != "browser_agent" && other.view.Kind != "browser_agent" {
		return true
	}
	return l.usesBrowser && other.usesBrowser && (l.browserGroup == "" || other.browserGroup == "" || l.browserGroup == other.browserGroup)
}

func (r *Registry) blocker(l *Lease) *Lease {
	for _, other := range r.active {
		if l.conflicts(other) {
			return other
		}
	}
	// Don't let new groups starve a waiting exclusive desktop operation.
	for _, other := range r.waiting {
		if other == l {
			break
		}
		if l.conflicts(other) {
			return other
		}
	}
	return nil
}

var browserTarget = regexp.MustCompile(`(?i)(^|[^a-z0-9])(msedge|edge|chrome|chromium)($|[^a-z0-9])`)

func (r *Registry) Begin(ctx context.Context, user, sessionID, kind, target string) (*Lease, error) {
	return r.BeginWithObserver(ctx, user, sessionID, kind, target, nil)
}

func (r *Registry) BeginWithObserver(ctx context.Context, user, sessionID, kind, target string, onQueued func(blocker View)) (*Lease, error) {
	return r.begin(ctx, user, sessionID, kind, target, "", onQueued)
}

// BeginBrowser allows distinct non-empty groups to run together. The display
// target can change during execution and must not be used as a scheduling key.
func (r *Registry) BeginBrowser(ctx context.Context, user, sessionID, target, group string, onQueued func(View)) (*Lease, error) {
	return r.begin(ctx, user, sessionID, "browser_agent", target, group, onQueued)
}

func (r *Registry) begin(ctx context.Context, user, sessionID, kind, target, group string, onQueued func(View)) (*Lease, error) {
	r.mu.Lock()
	if r.closed {
		r.mu.Unlock()
		return nil, errClosed
	}
	ctx, cancel := context.WithCancelCause(ctx)
	now := time.Now().UTC()
	l := &Lease{registry: r, ctx: ctx, cancel: cancel, view: View{ID: uuid.NewString(), UserID: user, SessionID: sessionID, Kind: kind, Target: target, Status: "queued", StartedAt: now, UpdatedAt: now}}
	l.usesBrowser = kind == "browser_agent" || browserTarget.MatchString(target)
	l.browserGroup = group
	r.runs[l.view.ID] = l
	r.waiting = append(r.waiting, l)
	for {
		if err := ctx.Err(); err != nil {
			r.mu.Unlock()
			l.Finish(err)
			return nil, err
		}
		blocker := r.blocker(l)
		if blocker == nil {
			break
		}
		view, changed := blocker.view, r.changed
		r.mu.Unlock()
		if onQueued != nil {
			onQueued(view)
			onQueued = nil
		}
		select {
		case <-ctx.Done():
		case <-changed:
		}
		r.mu.Lock()
	}
	i := slices.Index(r.waiting, l)
	r.waiting = slices.Delete(r.waiting, i, i+1)
	r.active = append(r.active, l)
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
	if i := slices.Index(r.active, l); i >= 0 {
		r.active = slices.Delete(r.active, i, i+1)
	} else if i := slices.Index(r.waiting, l); i >= 0 {
		r.waiting = slices.Delete(r.waiting, i, i+1)
	}
	// Bound terminal history independently of the number of active runs.
	r.recent = append(r.recent, l.view.ID)
	if len(r.recent) > 100 {
		delete(r.runs, r.recent[0])
		r.recent = r.recent[1:]
	}
	close(r.changed)
	r.changed = make(chan struct{})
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

// HandoverBrowser handles the legacy bridge, which owns the browser exclusively.
func (r *Registry) HandoverBrowser() {
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, l := range r.active {
		if l.browserGroup == "" && l.view.Kind == "browser_agent" {
			l.handoverLocked()
		}
	}
}

func (l *Lease) HandoverBrowser() {
	l.registry.mu.Lock()
	defer l.registry.mu.Unlock()
	l.handoverLocked()
}

func (l *Lease) handoverLocked() {
	if !l.finished && l.ctx.Err() == nil {
		l.view.Status = "handed_over"
		l.view.UpdatedAt = time.Now().UTC()
		l.cancel(ErrBrowserHandedOver)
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
