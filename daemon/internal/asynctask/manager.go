package asynctask

import (
	"cmp"
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"slices"
	"sync"
	"time"

	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
)

type Manager struct {
	Logger        *slog.Logger
	mu            sync.Mutex
	db            *sql.DB
	sessions      session.Service
	tasks         map[string]*task
	signals       map[Owner]chan struct{}
	pending       map[string]*task
	nextPrune     time.Time
	publish       func(string, string, View)
	frozen, ready bool
	jobs          sync.WaitGroup
}

func New(db *sql.DB, sessions session.Service, publish func(string, string, View)) *Manager {
	return &Manager{Logger: slog.Default(), db: db, sessions: sessions, tasks: map[string]*task{}, pending: map[string]*task{}, signals: map[Owner]chan struct{}{}, publish: publish}
}

const slowTaskOperation = 250 * time.Millisecond

func (m *Manager) lock(operation string) {
	started := time.Now()
	m.mu.Lock()
	if elapsed := time.Since(started); elapsed >= slowTaskOperation {
		m.Logger.Warn("slow_async_lock_wait", "operation", operation, "elapsed_ms", elapsed.Milliseconds())
	}
}

func (m *Manager) signal(o Owner) chan struct{} {
	if m.signals[o] == nil {
		m.signals[o] = make(chan struct{})
	}
	return m.signals[o]
}
func (m *Manager) changed(t *task, event string) {
	if ch := m.signals[t.Owner]; ch != nil {
		close(ch)
		delete(m.signals, t.Owner)
	}
	if t.Background && m.publish != nil {
		v := t.public()
		v.Command = ""
		v.WorkingDirectory = ""
		for i := range v.Hits {
			v.Hits[i].Preview = ""
		}
		m.publish(t.Owner.User, event, v)
	}
}
func (m *Manager) commit(t *task) error {
	t.update()
	err := m.save(t)
	if err != nil {
		t.Passive = true
		t.Action = "storage_error"
		if t.active() {
			t.cancel()
		}
	}
	if err == nil && t.pending() {
		m.pending[t.ID] = t
	} else {
		delete(m.pending, t.ID)
	}
	m.changed(t, "async_task_updated")
	return err
}
func Encode(v any) map[string]any {
	raw, _ := json.Marshal(v)
	var result map[string]any
	_ = json.Unmarshal(raw, &result)
	return result
}

type Execute func(context.Context, *Capture) (Result, error)

func Start(c agent.Context, tool string, input any, yield int, sub *Subscription, execute Execute) (map[string]any, error) {
	r, err := Caller(c, true)
	if err != nil {
		return nil, err
	}
	if yield < 0 || yield > 60000 {
		return nil, errors.New("yield_time_ms must be 0..60000")
	}
	if err = sub.Validate(); err != nil {
		return nil, err
	}
	event, user := anchor(c, tool)
	if event == "" || user == "" || c.FunctionCallID() == "" {
		return nil, errors.New("unverified task origin")
	}
	raw, err := json.Marshal(input)
	if err != nil {
		return nil, err
	}
	var shellMeta struct {
		Command          string `json:"command"`
		WorkingDirectory string `json:"working_directory"`
	}
	if tool == "shell" {
		_ = json.Unmarshal(raw, &shellMeta)
	}
	rec := record{View: View{ID: uuid.NewString(), SessionID: r.Owner.Session, InvocationID: c.InvocationID(), CallID: c.FunctionCallID(), Tool: tool, Started: time.Now().UnixMilli(), Status: "reserved", Command: clip(shellMeta.Command, 8192), WorkingDirectory: clip(shellMeta.WorkingDirectory, 512)}, Owner: r.Owner, Lineage: FirstInput(c.WithICDelta(nil).Session().Events()), Origin: r.Origin, UserEvent: user, Anchor: event, Fingerprint: fmt.Sprintf("%x", sha256.Sum256(raw)), RunID: r.ID, Wakes: r.Wakes, Background: yield == 0}
	return r.M.start(c, rec, time.Duration(yield)*time.Millisecond, sub, execute)
}
func (m *Manager) start(parent context.Context, rec record, wait time.Duration, sub *Subscription, execute Execute) (map[string]any, error) {
	deadline := time.Now().Add(wait)
	m.lock("start")
	defer m.mu.Unlock()
	if rec.Origin.Remote {
		if rec.Origin.Revoked == nil {
			return nil, errors.New("remote task authorization unavailable")
		}
		select {
		case <-rec.Origin.Revoked:
			return nil, errors.New("remote task authorization revoked")
		default:
		}
	}
	if m.frozen || !m.ready || parent.Err() != nil {
		return nil, errors.New("async execution unavailable")
	}
	var total, user, chat int
	for _, t := range m.tasks {
		if t.Owner == rec.Owner && t.Anchor == rec.Anchor && t.CallID == rec.CallID {
			if t.Lineage != rec.Lineage {
				return nil, ErrMissing
			}
			if t.Tool != rec.Tool || t.Fingerprint != rec.Fingerprint {
				return nil, errors.New("conflicting task call")
			}
			if !t.Background && t.active() {
				t.Background = true
				if err := m.commit(t); err != nil {
					return nil, err
				}
			}
			if t.Background {
				return t.receipt(), nil
			}
			if t.err != nil {
				return t.Export, t.err
			}
			if t.Export == nil {
				return nil, errors.New("task already executed")
			}
			return t.Export, nil
		}
		if t.active() {
			total++
			if t.Owner.User == rec.Owner.User {
				user++
				if t.Owner.Session == rec.Owner.Session {
					chat++
				}
			}
		}
	}
	if total >= 16 || user >= 8 || chat >= 4 {
		return map[string]any{"error_code": "busy", "error": "background task capacity exhausted"}, nil
	}
	ctx, cancel := context.WithCancel(context.Background())
	capture := &Capture{signal: make(chan struct{}, 1)}
	if sub != nil {
		capture.patterns = slices.Clone(sub.Matches)
	}
	t := &task{record: rec, cancel: cancel, capture: capture, done: make(chan struct{})}
	if err := m.commit(t); err != nil {
		cancel()
		return nil, err
	}
	m.tasks[t.ID] = t
	if !t.Background {
		t.waitingInline = true
		defer func() {
			t.waitingInline = false
			if !t.active() && !t.Background {
				// Return values have been captured. Only the dedup copy
				// may now be evicted, even when the user's quota is full.
				m.prune()
			}
		}()
	}
	m.jobs.Add(1)
	if ch := rec.Origin.Revoked; ch != nil {
		go func() {
			select {
			case <-ctx.Done():
			case <-ch:
				m.lock("start")
				if t.active() {
					t.StopReason = "permission_revoked"
				}
				m.stop(t)
				m.mu.Unlock()
			}
		}()
	}
	go m.worker(ctx, t, capture, execute)
	timer := time.NewTimer(time.Until(deadline))
	defer timer.Stop()
	for !t.Background && t.active() && len(t.Hits) == 0 && time.Now().Before(deadline) && parent.Err() == nil {
		ch := m.signal(t.Owner)
		m.mu.Unlock()
		select {
		case <-ch:
		case <-timer.C:
		case <-parent.Done():
		}
		m.lock("start")
	}
	if parent.Err() != nil && !t.Background && t.active() {
		t.StopReason = "unconfirmed_receipt"
		m.stop(t)
		return nil, parent.Err()
	}
	if !t.Background && !t.active() {
		return t.Export, t.err
	}
	if !t.Background {
		t.Background = true
		if err := m.commit(t); err != nil {
			return nil, err
		}
	}
	return t.receipt(), nil
}
func (m *Manager) worker(ctx context.Context, t *task, c *Capture, execute Execute) {
	defer m.jobs.Done()
	defer t.cancel()
	m.lock("worker")
	if ctx.Err() == nil {
		t.Status = "queued"
		_ = m.commit(t)
	}
	m.mu.Unlock()
	done := make(chan struct{})
	var res Result
	var err error
	go func() {
		defer close(done)
		defer func() {
			if recover() != nil {
				err = errors.New("task worker interrupted")
				res.Status = "interrupted"
			}
		}()
		if err = ctx.Err(); err == nil {
			res, err = execute(ctx, c)
		}
	}()
	tick := time.NewTicker(350 * time.Millisecond)
	defer tick.Stop()
	for {
		final := false
		select {
		case <-done:
			final = true
		case <-tick.C:
		case <-c.signal:
		}
		m.lock("worker")
		c.mu.Lock()
		dirty := c.dirty
		c.dirty = false
		t.Stdout, t.Stderr = c.streams[0].Total, c.streams[1].Total
		t.Step, t.Action = c.step, c.action
		transition := c.usage != t.Usage || c.shotSeq != t.shotSeq
		if transition {
			t.Usage = c.usage
			t.Shots = slices.Clone(c.shots)
			t.ScreenshotCount = len(t.Shots)
			t.shotSeq = c.shotSeq
		}
		if t.Status == "queued" && c.started {
			t.Status = "running"
			transition = true
		}
		for _, h := range c.hits[len(t.Hits):] {
			t.Hits = append(t.Hits, h)
			t.notice("output_match", &h)
			transition = true
		}
		if final {
			t.Saved = c.streams
			t.capture = nil
			if t.Background && c.dir != "" {
				res.Summary = publicText(res.Summary, c.dir)
				if res.Public != nil {
					res.Public["summary"] = res.Summary
				}
			}
		}
		c.mu.Unlock()
		if !final {
			if transition {
				_ = m.commit(t)
			} else if dirty {
				m.changed(t, "async_task_output_available")
			}
			m.mu.Unlock()
			continue
		}
		t.Status = res.Status
		t.Exit = res.Exit
		t.Summary = clip(res.Summary, 512)
		t.Export = res.Export
		if t.StopReason == "" {
			t.StopReason = res.StopReason
		}
		t.err = err
		if err != nil && t.Status == "" {
			t.Status = "failed"
			t.Summary = "execution failed"
		}
		if t.Status == "" {
			t.Status = "succeeded"
		}
		if t.StopReason == "unconfirmed_receipt" {
			t.Status = "interrupted"
		}
		if ctx.Err() != nil && t.Status != "interrupted" {
			t.Status = "cancelled"
		}
		if t.Status == "cancelled" || t.Status == "interrupted" {
			t.Passive = true
		}
		if t.Background && t.Tool == "shell" {
			t.Export = nil
		}
		if t.Background && t.Tool != "shell" {
			t.Export = res.Public
		}
		t.Finished = time.Now().UnixMilli()
		if t.Background {
			t.notice("terminal", nil)
		} else {
			t.Notices = nil
			t.Saved = [2]Buffer{}
		}
		_ = m.commit(t)
		close(t.done)
		if !t.waitingInline || t.Background {
			m.prune()
		}
		m.mu.Unlock()
		return
	}
}
func (m *Manager) Snapshot(o Owner) []View {
	m.lock("Snapshot")
	defer m.mu.Unlock()
	out := []View{}
	for _, t := range m.tasks {
		if t.Owner == o && t.Background {
			out = append(out, t.public())
		}
	}
	slices.SortFunc(out, func(a, b View) int {
		if (a.Finished == 0) != (b.Finished == 0) {
			if a.Finished == 0 {
				return -1
			}
			return 1
		}
		return cmp.Compare(b.Started, a.Started)
	})
	return out
}
func (m *Manager) Output(o Owner, id, stream string, cursor *int64, limit int) (map[string]any, error) {
	m.lock("Output")
	defer m.mu.Unlock()
	t := m.tasks[id]
	if t == nil || t.Owner != o || !t.Background {
		return nil, ErrMissing
	}
	return t.output(stream, cursor, limit)
}
func (m *Manager) Cancel(o Owner, id string) (View, error) {
	m.lock("Cancel")
	defer m.mu.Unlock()
	t := m.tasks[id]
	if t == nil || t.Owner != o || !t.Background {
		return View{}, ErrMissing
	}
	m.stop(t)
	return t.public(), nil
}
func (m *Manager) stop(t *task) {
	if t.active() && t.Status != "cancelling" {
		t.Passive = true
		if t.StopReason == "" {
			t.StopReason = "cancelled"
		}
		t.Status = "cancelling"
		t.cancel()
		_ = m.commit(t)
	}
}
func (r *Run) Wait(ctx context.Context, ids []string, all bool, timeout time.Duration) (map[string]any, error) {
	if len(ids) < 1 || len(ids) > 8 || timeout < 0 || timeout > 120*time.Second {
		return nil, errors.New("expected 1..8 tasks and 0..120 seconds")
	}
	seen := map[string]bool{}
	for _, id := range ids {
		if id == "" || seen[id] {
			return nil, errors.New("expected distinct task IDs")
		}
		seen[id] = true
	}
	m := r.M
	deadline := time.NewTimer(timeout)
	defer deadline.Stop()
	expired := false
	for {
		m.lock("Wait")
		views := []View{}
		notices := []string{}
		finished := 0
		stopping := false
		for _, id := range ids {
			t := m.tasks[id]
			if t == nil || t.Owner != r.Owner || !t.Background {
				m.mu.Unlock()
				return nil, ErrMissing
			}
			views = append(views, t.public())
			if !t.active() {
				finished++
			}
			stopping = stopping || t.Status == "cancelling"
			for _, n := range t.Notices {
				if !n.Ack && n.Delivery == "" {
					notices = append(notices, n.ID)
				}
			}
		}
		if expired || finished == len(ids) || !all && (finished > 0 || len(notices) > 0 || stopping) {
			m.mu.Unlock()
			return map[string]any{"tasks": views, "notice_ids": notices, "timed_out": expired}, nil
		}
		ch := m.signal(r.Owner)
		m.mu.Unlock()
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-deadline.C:
			expired = true
		case <-ch:
		}
	}
}
