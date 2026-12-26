package api

import (
	"context"
	"errors"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/google/uuid"
)

type asyncLease struct {
	ref  string
	done chan struct{}
}
type leaseKey struct{}

func (s *Server) bindAsyncLease(ctx context.Context, changed chan struct{}, device *context.CancelFunc) context.Context {
	p := &s.paired
	p.mu.Lock()
	defer p.mu.Unlock()
	// Check the generation captured at authentication while holding the
	// same lock as device deletion. An old request cannot mint a new lease.
	select {
	case <-changed:
		return ctx
	default:
	}
	id := ""
	if device != nil {
		id = p.active[device]
		if _, ok := p.grants[id]; !ok || id == "" {
			return ctx
		}
	}
	if p.leases == nil {
		p.leases = map[string]asyncLease{}
	}
	lease, ok := p.leases[id]
	if !ok {
		lease = asyncLease{uuid.NewString(), make(chan struct{})}
		p.leases[id] = lease
	}
	return context.WithValue(ctx, leaseKey{}, lease)
}
func (s *Server) asyncRevocation(ref string) <-chan struct{} {
	s.paired.mu.Lock()
	defer s.paired.mu.Unlock()
	for _, lease := range s.paired.leases {
		if lease.ref == ref {
			return lease.done
		}
	}
	return nil
}

func (s *Server) asyncOwner(user, id string) asynctask.Owner {
	name := s.cfg.AgentName
	if name == "" {
		name = "tuka_general_agent"
	}
	return asynctask.Owner{App: s.cfg.AppName, User: user, Session: id, Agent: name}
}
func (s *Server) asyncTask(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	id := r.PathValue("sessionID")
	m := s.cfg.Async
	missing := func() { writeError(w, 404, "not_found", "任务不存在") }
	if m == nil || !safeIdentity.MatchString(id) {
		missing()
		return
	}
	if _, err := s.recentSession(r.Context(), user, id, 1); err != nil {
		missing()
		return
	}
	o := s.asyncOwner(user, id)
	tid := r.PathValue("taskID")
	q := r.URL.Query()
	invalid := func() { writeError(w, 400, "invalid_argument", "任务查询参数无效") }
	if tid == "" {
		if q.Has("subagentIds") {
			ids := strings.Split(q.Get("subagentIds"), ",")
			if len(ids) > 32 {
				invalid()
				return
			}
			for _, id := range ids {
				if _, err := uuid.Parse(id); err != nil || len(id) != 36 {
					invalid()
					return
				}
			}
			writeJSON(w, 200, map[string]any{"updates": m.SubagentUpdates(o, ids)})
			return
		}
		offset := 0
		if q.Has("offset") {
			var err error
			offset, err = strconv.Atoi(q.Get("offset"))
			if err != nil || offset < 0 {
				invalid()
				return
			}
		}
		views := m.Snapshot(o)
		offset = min(offset, len(views))
		end := min(offset+64, len(views))
		writeJSON(w, 200, map[string]any{"tasks": views[offset:end], "nextOffset": end, "hasMore": end < len(views)})
		return
	}
	if r.Method == http.MethodPost {
		v, err := m.Cancel(o, tid)
		if err != nil {
			missing()
			return
		}
		status := 200
		if v.Finished == 0 {
			status = 202
		}
		writeJSON(w, status, v)
		return
	}
	var cursor *int64
	limit := 0
	if q.Has("cursor") {
		n, err := strconv.ParseInt(q.Get("cursor"), 10, 64)
		if err != nil {
			invalid()
			return
		}
		cursor = &n
	}
	if q.Has("limit") {
		var err error
		limit, err = strconv.Atoi(q.Get("limit"))
		if err != nil {
			invalid()
			return
		}
	}
	out, err := m.Output(o, tid, q.Get("stream"), cursor, limit)
	if errors.Is(err, asynctask.ErrMissing) {
		missing()
		return
	}
	if err != nil {
		if errors.Is(err, asynctask.ErrOutputExpired) {
			writeError(w, 410, "output_expired", "输出已过期")
			return
		}
		invalid()
		return
	}
	writeJSON(w, 200, out)
}

func (s *Server) inlineShellOutput(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	id := r.PathValue("sessionID")
	m := s.cfg.Async
	missing := func() { writeError(w, 404, "not_found", "任务不存在") }
	if m == nil || !safeIdentity.MatchString(id) {
		missing()
		return
	}
	if _, err := s.recentSession(r.Context(), user, id, 1); err != nil {
		missing()
		return
	}
	q := r.URL.Query()
	invalid := func() { writeError(w, 400, "invalid_argument", "任务查询参数无效") }
	invocationID := strings.TrimSpace(q.Get("invocationId"))
	callID := strings.TrimSpace(q.Get("callId"))
	if invocationID == "" || callID == "" || len(invocationID) > 256 || len(callID) > 256 {
		invalid()
		return
	}
	var cursor *int64
	limit := 0
	if q.Has("cursor") {
		n, err := strconv.ParseInt(q.Get("cursor"), 10, 64)
		if err != nil {
			invalid()
			return
		}
		cursor = &n
	}
	if q.Has("limit") {
		var err error
		limit, err = strconv.Atoi(q.Get("limit"))
		if err != nil {
			invalid()
			return
		}
	}
	out, err := m.InlineShellOutput(s.asyncOwner(user, id), invocationID, callID, q.Get("stream"), cursor, limit)
	if errors.Is(err, asynctask.ErrMissing) {
		missing()
		return
	}
	if err != nil {
		if errors.Is(err, asynctask.ErrOutputExpired) {
			writeError(w, 410, "output_expired", "输出已过期")
			return
		}
		invalid()
		return
	}
	writeJSON(w, 200, out)
}
func (s *Server) projectSubagentReceipts(userID, sessionID string, events []EventView) {
	if s.cfg.Async == nil {
		return
	}
	owner := s.asyncOwner(userID, sessionID)
	for i := range events {
		cloned := false
		for j, p := range events[i].Parts {
			if p.Type != "tool_result" || !asynctask.IsSubagentTool(p.Name) {
				continue
			}
			raw, ok := p.Result.(map[string]any)
			if !ok || !asynctask.IsReceipt(raw) {
				continue
			}
			taskID, _ := raw["task_id"].(string)
			if taskID == "" {
				continue
			}
			var replacement map[string]any
			if projected, found := s.cfg.Async.SubagentToolResult(owner, taskID); found {
				replacement = projected
			} else {
				replacement = asynctask.ExpiredSubagentResult(taskID)
				if step, ok := raw["step"]; ok {
					replacement["steps"] = step
				}
			}
			if !cloned {
				events[i].Parts = slices.Clone(events[i].Parts)
				cloned = true
			}
			events[i].Parts[j].Result = replacement
		}
	}
}

func (s *Server) StartAsync(ctx context.Context) (func(), error) {
	m := s.cfg.Async
	if m == nil {
		return func() {}, nil
	}
	if err := m.Recover(ctx); err != nil {
		return nil, err
	}
	bg, stop := context.WithCancel(ctx)
	done := make(chan struct{})
	go func() { defer close(done); m.PrunePeriodic(bg) }()
	return func() {
		stop()
		<-done
		cleanup, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		m.Close(cleanup)
	}, nil
}
