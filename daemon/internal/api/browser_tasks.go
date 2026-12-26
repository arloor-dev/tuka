package api

import (
	"net/http"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/browseragent"
)

func (s *Server) browserTask(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	var input struct {
		browseragent.BrowserAgentInput
		Model string `json:"model,omitempty"`
	}
	if err := decodeJSON(http.MaxBytesReader(w, r.Body, maxMessageBytes), maxMessageBytes, &input); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_request", err.Error())
		return
	}
	if task := strings.TrimSpace(input.Task); task == "" || utf8.RuneCountInString(task) > 8000 {
		writeError(w, http.StatusBadRequest, "invalid_request", "task must contain 1–8000 characters")
		return
	}
	if input.RequireLive && strings.TrimSpace(input.Profile) != "" {
		writeError(w, http.StatusBadRequest, "invalid_request", "live attachment uses the active browser profile; omit the profile override")
		return
	}
	live := s.runtime()
	model := strings.TrimSpace(input.Model)
	var tasks *browseragent.TaskRunner
	if model == "" {
		tasks = live.DefaultBrowserTasks
		if tasks == nil {
			model = live.DefaultModel
			tasks = live.BrowserTasks[model]
		}
	} else {
		tasks = live.BrowserTasks[model]
	}
	if tasks == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "browser tasks unavailable for model: "+model)
		return
	}
	release, _, ok := s.admit.tryAcquire(time.Now())
	if !ok {
		writeError(w, http.StatusTooManyRequests, "busy", "too many active tasks; retry later")
		return
	}
	defer release()
	output, err := tasks.Run(r.Context(), user, input.BrowserAgentInput)
	if err != nil {
		writeJSON(w, http.StatusInternalServerError, map[string]any{"error": err.Error(), "output": output})
		return
	}
	writeJSON(w, http.StatusOK, output)
}
