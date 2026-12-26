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
	"os"
	"path/filepath"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
)

const DefaultSyncWait = 30 * time.Second

type inlineShellKey struct {
	Owner        Owner
	InvocationID string
	CallID       string
}

type Manager struct {
	Logger              *slog.Logger
	SyncWait            time.Duration
	LogRoot             string
	OnSubagentTask      func(user string, payload map[string]any)
	OnInlineShellOutput func(user string, v View)
	mu                  sync.Mutex
	db                  *sql.DB
	sessions            session.Service
	tasks               map[string]*task
	inlineShells        map[inlineShellKey]*task
	signals             map[Owner]chan struct{}
	diskBytes           atomic.Int64
	publish             func(string, string, View)
	frozen, ready       bool
	jobs                sync.WaitGroup
}

func New(db *sql.DB, sessions session.Service, publish func(string, string, View)) *Manager {
	return &Manager{
		Logger:       slog.Default(),
		SyncWait:     DefaultSyncWait,
		db:           db,
		sessions:     sessions,
		tasks:        map[string]*task{},
		inlineShells: map[inlineShellKey]*task{},
		signals:      map[Owner]chan struct{}{},
		publish:      publish,
	}
}

func (m *Manager) syncWait() time.Duration {
	if m.SyncWait > 0 {
		return m.SyncWait
	}
	return DefaultSyncWait
}

func (m *Manager) logRoot() string {
	if m.LogRoot != "" {
		return m.LogRoot
	}
	return filepath.Join(os.TempDir(), "tuka-task-logs")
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
func inlineKey(t *task) inlineShellKey {
	return inlineShellKey{
		Owner:        t.Owner,
		InvocationID: t.InvocationID,
		CallID:       t.CallID,
	}
}

func (m *Manager) registerInlineShellLocked(t *task) {
	if t.Tool != "shell" || t.InvocationID == "" || t.CallID == "" {
		return
	}
	if m.inlineShells == nil {
		m.inlineShells = map[inlineShellKey]*task{}
	}
	m.inlineShells[inlineKey(t)] = t
}

func (m *Manager) deleteInlineShellLocked(t *task) {
	if t.Tool != "shell" || m.inlineShells == nil {
		return
	}
	key := inlineKey(t)
	if m.inlineShells[key] == t {
		delete(m.inlineShells, key)
	}
}

func (m *Manager) publishInlineShell(t *task) {
	if m.OnInlineShellOutput == nil || t.Background || t.Tool != "shell" {
		return
	}
	v := t.public()
	v.Command = ""
	v.WorkingDirectory = ""
	m.OnInlineShellOutput(t.Owner.User, v)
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
		m.publish(t.Owner.User, event, v)
	}
	if t.Background && IsSubagentTool(t.Tool) && event == "async_task_updated" && m.OnSubagentTask != nil {
		m.OnSubagentTask(t.Owner.User, t.subagentTaskEvent())
	}
}
func (m *Manager) commit(t *task) error {
	t.update()
	err := m.save(t)
	if err != nil {
		t.Action = "storage_error"
		if t.active() {
			t.cancel(err)
		}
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

type StartOptions struct {
	Background bool
}

type Execute func(context.Context, *Capture) (Result, error)

func Start(c agent.Context, tool string, input any, opts StartOptions, execute Execute) (map[string]any, error) {
	r, err := Caller(c, true)
	if err != nil {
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
		TimeoutSeconds   *int   `json:"timeout_seconds"`
	}
	if tool == "shell" {
		_ = json.Unmarshal(raw, &shellMeta)
	}
	timeoutSeconds := 0
	if shellMeta.TimeoutSeconds != nil && *shellMeta.TimeoutSeconds > 0 {
		timeoutSeconds = *shellMeta.TimeoutSeconds
	}
	rec := record{
		View: View{
			ID:               uuid.NewString(),
			SessionID:        r.Owner.Session,
			InvocationID:     c.InvocationID(),
			CallID:           c.FunctionCallID(),
			Tool:             tool,
			Started:          time.Now().UnixMilli(),
			Status:           "reserved",
			Command:          clip(shellMeta.Command, 8192),
			WorkingDirectory: clip(shellMeta.WorkingDirectory, 512),
			TimeoutSeconds:   timeoutSeconds,
		},
		Owner:       r.Owner,
		Lineage:     FirstInput(c.WithICDelta(nil).Session().Events()),
		Origin:      r.Origin,
		UserEvent:   user,
		Anchor:      event,
		Fingerprint: fmt.Sprintf("%x", sha256.Sum256(raw)),
		RunID:       r.ID,
		Background:  opts.Background,
	}
	return r.M.start(c, rec, opts.Background, execute)
}

func (m *Manager) promoteLogs(t *task) {
	if t.Tool != "shell" || t.capture == nil {
		return
	}
	dir := filepath.Join(m.logRoot(), t.Owner.Session)
	stdoutPath, stderrPath, err := t.capture.PromoteLogs(dir, t.ID)
	if err != nil {
		m.Logger.Warn("async task log file creation failed", "task_id", t.ID, "error", err)
		return
	}
	t.LogStartOffset = t.capture.logStartOffset
	t.StdoutPath = stdoutPath
	t.StderrPath = stderrPath
}

func (m *Manager) start(parent context.Context, rec record, immediateBackground bool, execute Execute) (map[string]any, error) {
	wait := m.syncWait()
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
	for _, t := range m.tasks {
		if t.Owner == rec.Owner && t.Anchor == rec.Anchor && t.CallID == rec.CallID {
			if t.Lineage != rec.Lineage {
				return nil, ErrMissing
			}
			if t.Tool != rec.Tool || t.Fingerprint != rec.Fingerprint {
				return nil, errors.New("conflicting task call")
			}
			return t.receipt("background_requested"), nil
		}
	}

	ctx, cancel := context.WithCancelCause(context.Background())
	capture := &Capture{signal: make(chan struct{}, 1), inlineDone: make(chan struct{}), diskBytes: &m.diskBytes}
	t := &task{record: rec, cancel: cancel, capture: capture, done: make(chan struct{})}
	if immediateBackground {
		close(capture.inlineDone)
		t.Background = true
		m.promoteLogs(t)
		if err := m.commit(t); err != nil {
			cancel(err)
			t.closeLogs(capture)
			m.removeTaskLogs(t)
			return nil, err
		}
		m.tasks[t.ID] = t
	} else {
		t.waitingInline = true
		m.registerInlineShellLocked(t)
		defer func() {
			t.waitingInline = false
			if !t.active() && t.Background {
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

	if immediateBackground {
		return t.receipt("background_requested"), nil
	}

	// Lazy promotion: wait up to SyncWait in memory without touching SQLite.
	timer := time.NewTimer(time.Until(deadline))
	defer timer.Stop()
	m.mu.Unlock()
	select {
	case <-t.done:
	case <-timer.C:
	case <-parent.Done():
	}
	close(capture.inlineDone)
	m.lock("start")

	if !t.active() {
		return t.Export, t.err
	}
	if parent.Err() != nil {
		t.StopReason = "unconfirmed_receipt"
		t.cancel(context.Cause(parent))
		// Wait briefly so inline workers (e.g. steer-interrupted shell) can
		// flush partial output before returning.
		m.mu.Unlock()
		select {
		case <-t.done:
		case <-time.After(2 * time.Second):
		}
		m.lock("start")
		// The detached child cannot write to the parent turn's repair cache.
		// Preserve its partial steps and screenshots even when ADK skips emit.
		if !t.active() && t.Export["partial"] == true && errors.Is(context.Cause(parent), hitl.ErrSteerInterrupted) {
			hitl.RecordTurnToolResult(parent, rec.CallID, t.Export)
		}
		if !t.active() && t.err != nil {
			return t.Export, t.err
		}
		return nil, parent.Err()
	}

	// Still running after SyncWait: promote to durable background task.
	t.Background = true
	if t.capture != nil {
		t.capture.mu.Lock()
		t.Stdout, t.Stderr = t.capture.streams[0].Total, t.capture.streams[1].Total
		t.Step, t.Action = t.capture.step, t.capture.action
		t.StepRecords = slices.Clone(t.capture.stepRecords)
		t.Usage = t.capture.usage
		t.Compaction = cloneCompaction(t.capture.compaction)
		t.Shots = slices.Clone(t.capture.shots)
		t.ScreenshotCount = len(t.Shots)
		if t.Status == "queued" && t.capture.started {
			t.Status = "running"
		}
		t.capture.mu.Unlock()
	}
	m.promoteLogs(t)
	if err := m.commit(t); err != nil {
		t.cancel(err)
		t.closeLogs(capture)
		m.removeTaskLogs(t)
		t.Background = false // the worker must not publish a rejected promotion
		return nil, err
	}
	m.deleteInlineShellLocked(t)
	m.tasks[t.ID] = t
	return t.receipt("timeout_30s"), nil
}

func (m *Manager) worker(ctx context.Context, t *task, c *Capture, execute Execute) {
	defer m.jobs.Done()
	defer t.cancel(nil)
	m.lock("worker")
	if ctx.Err() == nil {
		t.Status = "queued"
		if t.Background {
			_ = m.commit(t)
		}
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
		if dirty || final || len(c.stepRecords) != len(t.StepRecords) {
			t.StepRecords = slices.Clone(c.stepRecords)
		}
		if c.compaction != nil {
			t.Compaction = cloneCompaction(c.compaction)
		}
		transition := c.usage != t.Usage || len(c.shots) != len(t.Shots)
		if transition {
			t.Usage = c.usage
			t.Shots = slices.Clone(c.shots)
			t.ScreenshotCount = len(t.Shots)
		}
		if t.Status == "queued" && c.started {
			t.Status = "running"
			transition = true
		}
		if final {
			t.Saved = c.streams
			c.streams = [2]Buffer{} // A late pipe write must not mutate the saved rings.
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
			if t.Background {
				if transition {
					_ = m.commit(t)
				} else if dirty {
					m.changed(t, "async_task_output_available")
				}
			} else if t.Tool == "shell" && (transition || dirty) {
				m.publishInlineShell(t)
			}
			m.mu.Unlock()
			continue
		}
		t.closeLogs(c)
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
		if t.Background && t.Tool == "shell" {
			t.Export = nil
		}
		if t.Background && t.Tool != "shell" {
			if IsSubagentTool(t.Tool) {
				t.UIResult = t.buildSubagentUIResult(res, err)
			}
			t.Export = res.Public
		}
		t.Finished = time.Now().UnixMilli()
		if t.Background {
			t.notice("terminal")
			_ = m.commit(t)
		} else {
			m.deleteInlineShellLocked(t)
			t.Notices = nil
			t.Saved = [2]Buffer{}
		}
		close(t.done)
		if t.Background && !t.waitingInline {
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

// SubagentUpdates returns the same envelope as the global event, including
// a full active snapshot to repair missing progress without replaying a turn.
func (m *Manager) SubagentUpdates(o Owner, ids []string) []map[string]any {
	m.lock("SubagentUpdates")
	defer m.mu.Unlock()
	updates := make([]map[string]any, 0, len(ids))
	for _, id := range ids {
		t := m.tasks[id]
		if t == nil || t.Owner != o || !t.Background || !IsSubagentTool(t.Tool) {
			// Do not distinguish absent tasks from tasks outside this session.
			updates = append(updates, map[string]any{
				"sessionId": o.Session, "taskId": id, "status": "expired",
				"completed": true, "result": ExpiredSubagentResult(id),
			})
			continue
		}
		update := t.subagentTaskEvent()
		if t.active() {
			update["result"] = t.activeSubagentUIResult()
		}
		updates = append(updates, update)
	}
	return updates
}

func ExpiredSubagentResult(id string) map[string]any {
	return map[string]any{
		"task_id": id, "background": true, "completed": true,
		"status": "expired", "summary": "后台子代理执行记录已过期。",
	}
}

// SubagentToolResult projects a background browser_agent/computer_agent task
// into the tool_result shape consumed by subagent cards across all clients.
func (m *Manager) SubagentToolResult(o Owner, id string) (map[string]any, bool) {
	m.lock("SubagentToolResult")
	defer m.mu.Unlock()
	t := m.tasks[id]
	if t == nil || t.Owner != o || !t.Background || !IsSubagentTool(t.Tool) {
		return nil, false
	}
	if t.active() {
		return t.activeSubagentUIResult(), true
	}
	return t.projectedSubagentUIResult(), true
}
func (m *Manager) Output(o Owner, id, stream string, cursor *int64, limit int) (map[string]any, error) {
	return m.OutputPage(o, id, stream, OutputQuery{Cursor: cursor, Limit: limit})
}

// CanObserveInline reports whether an inline shell execution can be observed
// in memory (even when background promotion is disabled, e.g. in Plan mode).
func CanObserveInline(c agent.Context) bool {
	r := Current(c)
	return r != nil && r.M != nil && r.Allows(c.WithICDelta(nil)) && c.InvocationID() != "" && c.FunctionCallID() != ""
}

// ObserveInlineShell attaches an in-memory Capture to a synchronous shell call
// without registering a background task or writing to SQLite.
func ObserveInlineShell(c agent.Context, input any, execute func(*Capture) (Result, error)) (Result, error) {
	r := Current(c)
	if r == nil || r.M == nil || !r.Allows(c.WithICDelta(nil)) || c.InvocationID() == "" || c.FunctionCallID() == "" {
		return execute(nil)
	}
	raw, _ := json.Marshal(input)
	var shellMeta struct {
		Command          string `json:"command"`
		WorkingDirectory string `json:"working_directory"`
		TimeoutSeconds   *int   `json:"timeout_seconds"`
	}
	_ = json.Unmarshal(raw, &shellMeta)
	timeoutSeconds := 0
	if shellMeta.TimeoutSeconds != nil && *shellMeta.TimeoutSeconds > 0 {
		timeoutSeconds = *shellMeta.TimeoutSeconds
	}
	m := r.M
	capture := &Capture{signal: make(chan struct{}, 1), inlineDone: make(chan struct{})}
	t := &task{
		record: record{
			View: View{
				ID:               uuid.NewString(),
				SessionID:        r.Owner.Session,
				InvocationID:     c.InvocationID(),
				CallID:           c.FunctionCallID(),
				Tool:             "shell",
				Started:          time.Now().UnixMilli(),
				Status:           "queued",
				Command:          clip(shellMeta.Command, 8192),
				WorkingDirectory: clip(shellMeta.WorkingDirectory, 512),
				TimeoutSeconds:   timeoutSeconds,
			},
			Owner: r.Owner,
		},
		capture: capture,
	}
	m.lock("ObserveInlineShell")
	m.registerInlineShellLocked(t)
	m.mu.Unlock()

	stopTick := make(chan struct{})
	tickDone := make(chan struct{})
	go func() {
		defer close(tickDone)
		tick := time.NewTicker(350 * time.Millisecond)
		defer tick.Stop()
		for {
			select {
			case <-stopTick:
				return
			case <-tick.C:
			case <-capture.signal:
			}
			m.lock("ObserveInlineShell.tick")
			capture.mu.Lock()
			dirty := capture.dirty
			capture.dirty = false
			t.Stdout, t.Stderr = capture.streams[0].Total, capture.streams[1].Total
			transition := false
			if t.Status == "queued" && capture.started {
				t.Status = "running"
				transition = true
			}
			capture.mu.Unlock()
			if transition || dirty {
				m.publishInlineShell(t)
			}
			m.mu.Unlock()
		}
	}()

	res, err := execute(capture)
	close(stopTick)
	<-tickDone

	m.lock("ObserveInlineShell.finish")
	m.deleteInlineShellLocked(t)
	t.Finished = time.Now().UnixMilli()
	t.capture = nil
	m.mu.Unlock()
	return res, err
}

// InlineShellOutput reads bounded in-memory stdout/stderr for a currently
// running foreground shell call. If the call already promoted to a background
// task, it transparently returns that task's output with promoted=true so the
// client can hand off to the background task tab.
func (m *Manager) InlineShellOutput(o Owner, invocationID, callID, stream string, cursor *int64, limit int) (map[string]any, error) {
	return m.InlineShellPage(o, invocationID, callID, stream, OutputQuery{Cursor: cursor, Limit: limit})
}

func (m *Manager) InlineShellPage(o Owner, invocationID, callID, stream string, q OutputQuery) (map[string]any, error) {
	if invocationID == "" || callID == "" {
		return nil, ErrMissing
	}
	if q.Limit > 65536 {
		return nil, errors.New("invalid inline limit")
	}
	m.lock("InlineShellOutput")
	t := m.inlineShells[inlineShellKey{Owner: o, InvocationID: invocationID, CallID: callID}]
	promoted := t == nil
	if promoted {
		for _, candidate := range m.tasks {
			if candidate.Owner == o && candidate.Background && candidate.Tool == "shell" && candidate.InvocationID == invocationID && candidate.CallID == callID {
				t = candidate
				break
			}
		}
	}
	s, err := t.outputSnapshot(stream)
	m.mu.Unlock()
	if err != nil {
		return nil, err
	}
	out, err := s.output(q)
	if err == nil {
		out["promoted"] = promoted
	}
	return out, err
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
		if t.StopReason == "" {
			t.StopReason = "cancelled"
		}
		t.Status = "cancelling"
		t.cancel(context.Canceled)
		if t.Background {
			_ = m.commit(t)
		}
	}
}
func (r *Run) Wait(ctx context.Context, ids []string, all bool, timeout time.Duration) (map[string]any, error) {
	if len(ids) < 1 || len(ids) > 8 || timeout < 0 || timeout > 300*time.Second {
		return nil, errors.New("expected 1..8 tasks and 0..300 seconds")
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
		payloads := make([]map[string]any, 0, len(ids))
		notices := []string{}
		finished := 0
		stopping := false
		for _, id := range ids {
			t := m.tasks[id]
			if t == nil || t.Owner != r.Owner || !t.Background {
				m.mu.Unlock()
				return nil, ErrMissing
			}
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
			for _, id := range ids {
				t := m.tasks[id]
				if t.active() {
					payloads = append(payloads, t.modelPayload(1024, 1024))
				} else {
					payloads = append(payloads, t.modelPayload(8<<10, 8<<10))
				}
			}
			m.mu.Unlock()
			return map[string]any{"tasks": payloads, "notice_ids": notices, "timed_out": expired}, nil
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
