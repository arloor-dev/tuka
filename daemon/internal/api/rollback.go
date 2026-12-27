package api

import (
	"context"
	"errors"
	"net/http"
	"time"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/sessionrun"

	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/session"
)

func (s *Server) rollbackSession(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	id := r.PathValue("sessionID")
	var input struct {
		EventID   string `json:"eventId"`
		Revision  *int64 `json:"expectedRevision"`
		Epoch     int64  `json:"historyEpoch"`
		Operation string `json:"operationId"`
		Issued    int64  `json:"issuedAt"`
	}
	if err := decodeJSON(r.Body, 4<<10, &input); err != nil || input.EventID == "" {
		writeError(w, 400, "invalid_argument", "请选择需要重新编辑的用户问答轮次")
		return
	}
	if !safeIdentity.MatchString(id) {
		s.writeSessionLookupError(w, "rollback session lookup", errInvalidSessionID)
		return
	}
	if input.Operation != "" && s.runsEnabled() {
		if input.Revision == nil {
			runError(w, sessionrun.Conflict("invalid_argument"))
			return
		}
		k := s.runKey(user, id)
		cmd := sessionrun.Command{Namespace: "client", Action: "rollback", ID: input.Operation, Issued: input.Issued, Message: input.EventID, Epoch: input.Epoch, Revision: *input.Revision}
		rec, _, first, e := s.cfg.SessionRuns.Reserve(r.Context(), k, cmd)
		if e != nil {
			runError(w, e)
			return
		}
		if !first {
			if rec.State == "rolled_back" {
				s.getSession(w, r)
			} else {
				runError(w, sessionrun.Conflict(rec.State))
			}
			return
		}
		defer func() { _ = s.cfg.SessionRuns.Resolve(context.Background(), k, cmd, rec, "rejected") }()
	}
	var valid bool
	var err error
	if lookup := s.cfg.SessionLookup; lookup != nil {
		valid, err = lookup.IsRollbackTarget(r.Context(), s.cfg.AppName, user, id, input.EventID)
	} else {
		var stored session.Session
		stored, err = s.storedSession(r.Context(), user, id)
		if err == nil {
			for event := range stored.Events().All() {
				if event.ID == input.EventID && event.Author == "user" && event.Content != nil && !hitl.IsControlInput(event.Content) && event.Actions.Compaction == nil {
					valid = true
					break
				}
			}
		}
	}
	if err != nil {
		s.writeSessionLookupError(w, "rollback session lookup", err)
		return
	}
	if !valid {
		writeError(w, 400, "invalid_argument", "回滚目标不是已保存的用户消息")
		return
	}
	service, ok := s.cfg.Sessions.(interface {
		Rollback(context.Context, string, string, string, string, string) error
		BeginRollback(context.Context, string, string, string) (func(), error)
	})
	if !ok {
		writeError(w, 503, "unavailable", "当前存储不支持回滚")
		return
	}
	// Validate ownership and the target before stopping anything. A deadline
	// leaves history intact if a tool cannot stop promptly; clients can retry.
	ctx, cancel := context.WithTimeout(r.Context(), 15*time.Second)
	defer cancel()
	if c := s.cfg.SessionRuns; c != nil {
		k := s.runKey(user, id)
		revision := int64(-1)
		if input.Revision != nil {
			revision = *input.Revision
		}
		if e := c.Barrier(ctx, k, revision, input.Epoch); e != nil {
			runError(w, e)
			return
		}
		if snap, e := c.Snapshot(ctx, k); e == nil && snap.Active != nil {
			c.Interrupt(snap.Active.ID)
		}
		defer func() {
			if e := c.ReleaseBarrier(context.Background(), k, false); e != nil {
				s.cfg.Logger.Error("rollback barrier", "error", e)
			}
			s.runChanged(k)
		}()
	}
	releaseRollback, err := service.BeginRollback(ctx, s.cfg.AppName, user, id)
	if err != nil {
		writeError(w, 409, "session_busy", "正在停止当前回答，请稍后重试回滚；历史尚未删除")
		return
	}
	defer releaseRollback()
	ticker := time.NewTicker(10 * time.Millisecond)
	defer ticker.Stop()
	var release func()
	for {
		if acquired, ok := s.turns.tryAcquire(user, id); ok {
			release = acquired
			break
		}
		select {
		case <-ctx.Done():
			writeError(w, 409, "session_busy", "会话正在处理另一项请求，请稍后重试回滚")
			return
		case <-ticker.C:
		}
	}
	defer release()
	keep := map[string]bool{}
	if m := s.cfg.Async; m != nil {
		stored, err := s.storedSession(ctx, user, id)
		if err != nil {
			s.writeSessionLookupError(w, "rollback", err)
			return
		}
		found := false
		for e := range stored.Events().All() {
			if e.ID == input.EventID {
				found = true
				break
			}
			keep[e.ID] = true
		}
		if !found {
			writeError(w, 400, "invalid_argument", "回滚目标不是已保存的用户消息")
			return
		}
		if err := m.Retire(ctx, s.asyncOwner(user, id), keep, false); err != nil {
			writeError(w, 409, "session_busy", "后台任务尚未完成清理")
			return
		}
	}
	// The writer revalidates the target and resolves any legacy provider on
	// the same post-cleanup snapshot used for state replay.
	if err := service.Rollback(sessionrun.WithRollback(ctx, input.Operation), s.cfg.AppName, user, id, input.EventID, s.defaultModel()); err != nil {
		if isSessionNotFound(err) {
			s.writeSessionLookupError(w, "reload stopped session", err)
			return
		}
		if errors.Is(err, tukaruntime.ErrSessionBusy) || errors.Is(err, context.DeadlineExceeded) || errors.Is(err, context.Canceled) {
			writeError(w, 409, "session_busy", "会话正在生成回答，请稍后回滚")
			return
		}
		if errors.Is(err, tukaruntime.ErrRollbackTarget) {
			writeError(w, 400, "invalid_argument", "回滚目标不是已保存的用户消息")
			return
		}
		s.internalError(w, "rollback session", err)
		return
	}
	if m := s.cfg.Async; m != nil {
		if err := m.Retire(ctx, s.asyncOwner(user, id), keep, true); err != nil {
			s.internalError(w, "rollback tasks", err)
			return
		}
	}
	s.runs.clearLastError(user, id)
	s.getSession(w, r)
}
