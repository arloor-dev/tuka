package api

import (
	"context"
	"errors"
	"net/http"
	"strings"
	"time"

	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/session"
)

// SideChatInfo describes the parent-fork link of a side-chat session.
type SideChatInfo struct {
	ParentSessionID  string `json:"parentSessionId"`
	ForkAfterEventID string `json:"forkAfterEventId,omitempty"`
	ForkTurnCount    int    `json:"forkTurnCount"`
}

// SideChatListItem is returned by GET /api/chat/sessions/{sessionID}/side-chats.
type SideChatListItem struct {
	ID               string `json:"id"`
	ParentSessionID  string `json:"parentSessionId"`
	Title            string `json:"title"`
	Model            string `json:"model,omitempty"`
	UpdatedAt        string `json:"updatedAt"`
	ForkAfterEventID string `json:"forkAfterEventId,omitempty"`
	ForkTurnCount    int    `json:"forkTurnCount"`
	Unread           bool   `json:"unread"`
	Running          bool   `json:"running"`
}

func extractSideChatInfo(stored session.Session) *SideChatInfo {
	if stored == nil || stored.State() == nil {
		return nil
	}
	raw, err := stored.State().Get(sessioncatalog.SideChatStateKey)
	if err != nil || raw == nil {
		return nil
	}
	m, ok := raw.(map[string]any)
	if !ok {
		return nil
	}
	parentID, _ := m["parentSessionId"].(string)
	parentID = strings.TrimSpace(parentID)
	if parentID == "" {
		return nil
	}
	forkAfter, _ := m["forkAfterEventId"].(string)
	forkTurns := 0
	switch v := m["forkTurnCount"].(type) {
	case float64:
		forkTurns = int(v)
	case int:
		forkTurns = v
	case int64:
		forkTurns = int(v)
	}
	return &SideChatInfo{
		ParentSessionID:  parentID,
		ForkAfterEventID: strings.TrimSpace(forkAfter),
		ForkTurnCount:    forkTurns,
	}
}

func (s *Server) sideChatLister() interface {
	ListSideChats(context.Context, string, string, string) ([]sessioncatalog.SideChatItem, error)
} {
	if s.cfg.SessionLookup != nil {
		return s.cfg.SessionLookup
	}
	if lister, ok := s.cfg.SessionCatalog.(interface {
		ListSideChats(context.Context, string, string, string) ([]sessioncatalog.SideChatItem, error)
	}); ok {
		return lister
	}
	return nil
}

func (s *Server) listSideChats(w http.ResponseWriter, r *http.Request) {
	userID, ok := s.userID(w, r)
	if !ok {
		return
	}
	parentID := strings.TrimSpace(r.PathValue("sessionID"))
	if !safeIdentity.MatchString(parentID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	lister := s.sideChatLister()
	if lister == nil {
		writeJSON(w, http.StatusOK, map[string]any{"sideChats": []SideChatListItem{}})
		return
	}
	items, err := lister.ListSideChats(r.Context(), s.cfg.AppName, userID, parentID)
	if err != nil {
		s.internalError(w, "list side chats", err)
		return
	}
	out := make([]SideChatListItem, 0, len(items))
	for _, item := range items {
		out = append(out, SideChatListItem{
			ID:               item.ID,
			ParentSessionID:  item.ParentSessionID,
			Title:            item.Title,
			Model:            item.Model,
			UpdatedAt:        item.UpdatedAt.UTC().Format(time.RFC3339Nano),
			ForkAfterEventID: item.ForkAfterEventID,
			ForkTurnCount:    item.ForkTurnCount,
			Unread:           item.Unread,
			Running:          s.sessionRunning(userID, item.ID),
		})
	}
	writeJSON(w, http.StatusOK, map[string]any{"sideChats": out})
}

func (s *Server) createSideChat(w http.ResponseWriter, r *http.Request) {
	userID, ok := s.userID(w, r)
	if !ok {
		return
	}
	parentID := strings.TrimSpace(r.PathValue("sessionID"))
	if !safeIdentity.MatchString(parentID) {
		writeError(w, http.StatusNotFound, "not_found", "主会话不存在")
		return
	}
	var input struct {
		Title string `json:"title,omitempty"`
	}
	if r.Body != nil {
		_ = decodeJSON(r.Body, 4<<10, &input)
	}
	releaseFork, acquired := tukaruntime.TryAcquireSessionFork(s.cfg.Sessions, s.cfg.AppName, userID, parentID)
	if !acquired {
		writeError(w, http.StatusConflict, "session_busy", "主会话正在执行变更操作，请稍后重试")
		return
	}
	defer releaseFork()
	newID := uuid.NewString()
	result, err := tukaruntime.ForkSession(
		r.Context(),
		s.cfg.Sessions,
		s.cfg.AppName,
		userID,
		parentID,
		newID,
		input.Title,
		s.defaultModel(),
	)
	if err != nil {
		if errors.Is(err, tukaruntime.ErrCannotForkSideChat) {
			writeError(w, http.StatusBadRequest, "invalid_argument", "暂不支持对侧边会话再次分叉")
			return
		}
		if isSessionNotFound(err) {
			writeError(w, http.StatusNotFound, "not_found", "主会话不存在")
			return
		}
		s.internalError(w, "fork side chat", err)
		return
	}
	item := SideChatListItem{
		ID:               result.SessionID,
		ParentSessionID:  result.ParentSessionID,
		Title:            result.Title,
		Model:            result.Model,
		UpdatedAt:        result.UpdatedAt.UTC().Format(time.RFC3339Nano),
		ForkAfterEventID: result.ForkAfterEventID,
		ForkTurnCount:    result.ForkTurnCount,
		Unread:           false,
		Running:          false,
	}
	if s.cfg.Events != nil {
		s.cfg.Events.PublishForUser(userID, "side_chat_created", map[string]any{
			"sessionId":       item.ID,
			"parentSessionId": item.ParentSessionID,
			"title":           item.Title,
		})
	}
	writeJSON(w, http.StatusOK, map[string]any{"sideChat": item})
}

// deleteSideChatsBeforeParent cancels and waits for any active side-chat runs,
// acquires mutation locks, and deletes all child side chats before the parent
// session is removed so errors never leave orphaned children.
func (s *Server) deleteSideChatsBeforeParent(ctx context.Context, userID, parentSessionID string) error {
	lister := s.sideChatLister()
	if lister == nil {
		return nil
	}
	items, err := lister.ListSideChats(ctx, s.cfg.AppName, userID, parentSessionID)
	if err != nil {
		return err
	}
	for _, item := range items {
		childCtx, cancel := context.WithTimeout(ctx, 10*time.Second)
		var releaseRollback func()
		if stopper, ok := s.cfg.Sessions.(interface {
			BeginRollback(context.Context, string, string, string) (func(), error)
		}); ok {
			rel, rbErr := stopper.BeginRollback(childCtx, s.cfg.AppName, userID, item.ID)
			if rbErr != nil {
				cancel()
				return rbErr
			}
			releaseRollback = rel
		}
		releaseTurn, acquired := s.turns.tryAcquire(userID, item.ID)
		if !acquired {
			if releaseRollback != nil {
				releaseRollback()
			}
			cancel()
			return tukaruntime.ErrSessionBusy
		}
		var delErr error
		if m := s.cfg.Async; m != nil {
			delErr = m.Retire(childCtx, s.asyncOwner(userID, item.ID), nil, true)
		}
		if delErr == nil {
			delErr = s.cfg.Sessions.Delete(childCtx, &session.DeleteRequest{
				AppName:   s.cfg.AppName,
				UserID:    userID,
				SessionID: item.ID,
			})
		}
		releaseTurn()
		if releaseRollback != nil {
			releaseRollback()
		}
		cancel()
		if delErr != nil && !isSessionNotFound(delErr) {
			return delErr
		}
		if s.cfg.Steer != nil {
			s.cfg.Steer.ClearSession(userID, item.ID)
		}
		s.runs.clearLastError(userID, item.ID)
		if s.cfg.BrowserSessions != nil {
			s.cfg.BrowserSessions.CloseSession(userID, item.ID)
		}
		if s.cfg.Events != nil {
			s.cfg.Events.Publish("session_deleted", map[string]any{
				"sessionId":       item.ID,
				"parentSessionId": parentSessionID,
			})
		}
	}
	return nil
}

func (s *Server) isSideChatSessionID(ctx context.Context, userID, sessionID string) bool {
	stored, err := s.cfg.Sessions.Get(ctx, &session.GetRequest{
		AppName:       s.cfg.AppName,
		UserID:        userID,
		SessionID:     sessionID,
		ExcludeEvents: true,
	})
	if err != nil || stored == nil || stored.Session == nil {
		return false
	}
	return extractSideChatInfo(stored.Session) != nil
}
