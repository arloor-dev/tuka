package api

import (
	"encoding/json"
	"io"
	"net/http"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/computeragent"
)

func (s *Server) computerTask(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	var input struct {
		computeragent.ComputerAgentInput
		Model string `json:"model,omitempty"`
	}
	d := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxMessageBytes))
	d.DisallowUnknownFields()
	if err := d.Decode(&input); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_request", err.Error())
		return
	}
	if err := d.Decode(new(any)); err != io.EOF || !utf8.ValidString(input.Task) || strings.TrimSpace(input.Task) == "" || utf8.RuneCountInString(input.Task) > 8000 {
		writeError(w, http.StatusBadRequest, "invalid_request", "task must contain 1–8000 characters and the body must be one JSON object")
		return
	}
	live := s.runtime()
	model := strings.TrimSpace(input.Model)
	var tasks *computeragent.TaskRunner
	if model == "" {
		tasks = live.DefaultComputerTasks
		if tasks == nil {
			model = live.DefaultModel
			tasks = live.ComputerTasks[model]
		}
	} else {
		tasks = live.ComputerTasks[model]
	}
	if tasks == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "computer tasks unavailable for model: "+model)
		return
	}
	release, _, ok := s.admit.tryAcquire(time.Now())
	if !ok {
		writeError(w, http.StatusTooManyRequests, "busy", "too many active tasks; retry later")
		return
	}
	defer release()
	output, err := tasks.Run(r.Context(), user, input.ComputerAgentInput)
	if err != nil {
		writeJSON(w, http.StatusInternalServerError, map[string]any{"error": err.Error(), "output": output})
		return
	}
	writeJSON(w, http.StatusOK, output)
}
