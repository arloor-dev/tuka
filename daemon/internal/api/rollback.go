package api

import (
	"context"
	"errors"
	"net/http"
	"time"

	tukeruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/session"
)

func (s *Server) rollbackSession(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	id := r.PathValue("sessionID")
	var input struct {
		EventID string `json:"eventId"`
	}
	if err := decodeJSON(r.Body, 4<<10, &input); err != nil || input.EventID == "" {
		writeError(w, 400, "invalid_argument", "请选择需要重新编辑的用户问答轮次")
		return
	}
	stored, err := s.storedSession(r.Context(), user, id)
	if err != nil {
		s.writeSessionLookupError(w, "rollback session lookup", err)
		return
	}
	valid := false
	for event := range stored.Events().All() {
		if event.ID == input.EventID && event.Author == "user" && event.Content != nil && event.Actions.Compaction == nil {
			valid = true
			break
		}
	}
	if !valid {
		writeError(w, 400, "invalid_argument", "回滚目标不是已保存的用户消息")
		return
	}
	service, ok := s.cfg.Sessions.(interface {
		Rollback(context.Context, string, string, string, string) error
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
	// Cancellation may have persisted final tool results; use a fresh snapshot.
	stored, err = s.storedSession(r.Context(), user, id)
	if err != nil {
		s.writeSessionLookupError(w, "reload stopped session", err)
		return
	}
	// Upgrade legacy sessions before their last provider continuation is removed.
	if value, _ := stored.State().Get(sessionModelKey); value == nil || value == "" {
		event := session.NewEvent(r.Context(), "metadata-rollback-model")
		event.Author = "system"
		event.Actions.StateDelta[sessionModelKey] = s.sessionModel(stored)
		if err := s.cfg.Sessions.AppendEvent(r.Context(), stored, event); err != nil {
			s.internalError(w, "preserve rollback model", err)
			return
		}
	}
	if s.cfg.Memories != nil {
		if err := s.cfg.Memories.CancelSessionLearning(r.Context(), user, id); err != nil {
			s.internalError(w, "cancel rollback learning", err)
			return
		}
	}
	if err := service.Rollback(r.Context(), s.cfg.AppName, user, id, input.EventID); err != nil {
		if errors.Is(err, tukeruntime.ErrSessionBusy) {
			writeError(w, 409, "session_busy", "会话正在生成回答，请稍后回滚")
			return
		}
		if errors.Is(err, tukeruntime.ErrRollbackTarget) {
			writeError(w, 400, "invalid_argument", "回滚目标不是已保存的用户消息")
			return
		}
		s.internalError(w, "rollback session", err)
		return
	}
	s.getSession(w, r)
}
