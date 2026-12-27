package api

import (
	"context"
	"errors"
	"net/http"
	"sort"
	"strings"
	"time"

	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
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
	QueueDepth       int    `json:"queueDepth,omitempty"`
	PauseReason      string `json:"pauseReason,omitempty"`
	Revision         int64  `json:"revision"`
	HistoryEpoch     int64  `json:"historyEpoch"`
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
	if s.runsEnabled() && len(out) > 0 {
		rows, e := s.cfg.SessionRuns.Reader.QueryContext(r.Context(), `SELECT s.sid,s.revision,s.epoch,s.pause,s.active!='',(SELECT count(*) FROM tuka_run_items i WHERE i.app=s.app AND i.user=s.user AND i.sid=s.sid AND i.state IN ('queued','editing','blocked','needs_review','converting')) FROM tuka_run_sessions s JOIN sessions h ON h.app_name=s.app AND h.user_id=s.user AND h.id=s.sid WHERE s.app=? AND s.user=? AND json_extract(h.state,'$.'||?||'.parentSessionId')=?`, s.cfg.AppName, userID, sessioncatalog.SideChatStateKey, parentID)
		if e != nil {
			runError(w, e)
			return
		}
		defer rows.Close()
		byID := map[string]*SideChatListItem{}
		for i := range out {
			byID[out[i].ID] = &out[i]
		}
		for rows.Next() {
			var sid, pause string
			var rev, epoch int64
			var active bool
			var count int
			if e = rows.Scan(&sid, &rev, &epoch, &pause, &active, &count); e != nil {
				runError(w, e)
				return
			}
			if it := byID[sid]; it != nil {
				it.Revision, it.HistoryEpoch, it.PauseReason, it.QueueDepth, it.Running = rev, epoch, pause, count, it.Running || active
			}
		}
		if e = rows.Err(); e != nil {
			runError(w, e)
			return
		}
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
		sessionrun.Command
	}
	if r.ContentLength != 0 && decodeJSON(r.Body, 4<<10, &input) != nil {
		runError(w, sessionrun.Conflict("invalid_argument"))
		return
	}
	releaseFork, acquired := tukaruntime.TryAcquireSessionFork(s.cfg.Sessions, s.cfg.AppName, userID, parentID)
	if !acquired {
		writeError(w, http.StatusConflict, "session_busy", "主会话正在执行变更操作，请稍后重试")
		return
	}
	defer releaseFork()
	newID := uuid.NewString()
	if input.ID != "" && !s.runsEnabled() {
		runError(w, sessionrun.Conflict("disabled"))
		return
	}
	if input.ID != "" && s.cfg.SessionRuns != nil {
		var first bool
		var err error
		newID, first, err = s.cfg.SessionRuns.ReserveFork(r.Context(), s.runKey(userID, parentID), input.Command, input.Title)
		if err != nil {
			runError(w, err)
			return
		}
		if !first {
			stored, e := s.recentSession(r.Context(), userID, newID, 1)
			if e != nil {
				runError(w, sessionrun.Conflict("fork_pending"))
				return
			}
			info := extractSideChatInfo(stored)
			if info == nil || info.ParentSessionID != parentID {
				runError(w, sessionrun.Conflict("history_changed"))
				return
			}
			writeJSON(w, 200, map[string]any{"sideChat": SideChatListItem{ID: newID, ParentSessionID: parentID, Title: sessionTitle(stored), Model: SessionProvider(stored, s.defaultModel()), ForkAfterEventID: info.ForkAfterEventID, ForkTurnCount: info.ForkTurnCount, UpdatedAt: stored.LastUpdateTime().UTC().Format(time.RFC3339Nano)}})
			return
		}
	}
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
	sort.Slice(items, func(i, j int) bool { return items[i].ID < items[j].ID })
	removed := map[string]bool{}
	if c := s.cfg.SessionRuns; c != nil {
		for _, child := range items {
			k := s.runKey(userID, child.ID)
			snap, e := c.Snapshot(ctx, k)
			if e != nil || snap.Active != nil || len(snap.Queue) > 0 || s.sessionRunning(userID, child.ID) {
				return tukaruntime.ErrSessionBusy
			}
			if e = c.DeleteBarrier(ctx, k, snap.Revision, snap.Epoch); e != nil {
				return tukaruntime.ErrSessionBusy
			}
			defer func() { _ = c.ReleaseBarrier(context.Background(), k, removed[k.Session]) }()
		}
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
		removed[item.ID] = true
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
