package api

import (
	"errors"
	"net/http"
	"strings"

	"github.com/arloor/tuka/daemon/internal/hitl"
)

func (s *Server) listPendingQuestions(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	questions := []hitl.PendingQuestion{}
	if s.cfg.Questions != nil {
		if list := s.cfg.Questions.PendingForUser(userID); len(list) > 0 {
			questions = list
		}
	}
	result := map[string]any{"questions": questions}
	if request.URL.Query().Get("includeRunning") == "1" {
		var rawIDs []string
		if registry, ok := s.cfg.Sessions.(interface {
			RunningSessionIDs(string, string) []string
		}); ok {
			rawIDs = registry.RunningSessionIDs(s.cfg.AppName, userID)
		} else {
			s.runs.mu.Lock()
			for key := range s.runs.runs {
				if id, ok := strings.CutPrefix(key, userID+"\x00"); ok {
					rawIDs = append(rawIDs, id)
				}
			}
			s.runs.mu.Unlock()
		}
		mainIDs := make([]string, 0, len(rawIDs))
		for _, id := range rawIDs {
			if !s.isSideChatSessionID(request.Context(), userID, id) {
				mainIDs = append(mainIDs, id)
			}
		}
		result["runningSessionIds"] = mainIDs
	}
	writeJSON(w, http.StatusOK, result)
}

func (s *Server) answerQuestion(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	sessionID := strings.TrimSpace(request.PathValue("sessionID"))
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	requestID := strings.TrimSpace(request.PathValue("requestID"))
	if requestID == "" {
		writeError(w, http.StatusBadRequest, "invalid_argument", "缺少 requestId")
		return
	}
	if s.cfg.Questions == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "人机协同提问服务未启用")
		return
	}
	var input struct {
		Status  string                `json:"status"`
		Answers []hitl.QuestionAnswer `json:"answers"`
		Reason  string                `json:"reason"`
	}
	if err := decodeJSON(request.Body, 64<<10, &input); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "回答格式无效")
		return
	}
	err := s.cfg.Questions.Answer(userID, sessionID, requestID, hitl.Resolution{
		Status:  input.Status,
		Answers: input.Answers,
		Reason:  input.Reason,
	})
	if err != nil {
		switch {
		case errors.Is(err, hitl.ErrNotFound):
			writeError(w, http.StatusNotFound, "not_found", "该提问已失效或已回答")
		case errors.Is(err, hitl.ErrAnswerConflict):
			writeError(w, 409, "answer_conflict", "此题已有不同答复")
		case errors.Is(err, hitl.ErrInvalidAnswer):
			writeError(w, http.StatusBadRequest, "invalid_argument", "请至少填写或选择一项回答")
		default:
			s.internalError(w, "answer question", err)
		}
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"ok": true})
}
