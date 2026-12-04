package api

import (
	"context"
	"net/http"
	"time"

	"github.com/arloor/tuka/daemon/internal/controlrun"
)

func (s *Server) controlRuns(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	if s.cfg.ControlRuns == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "操控任务管理未启用")
		return
	}
	switch r.Method {
	case http.MethodPost:
		if r.PathValue("runID") != "" {
			id := r.PathValue("runID")
			ctx, cancel := context.WithTimeout(r.Context(), 10*time.Second)
			defer cancel()
			retried, err := s.cfg.ControlRuns.RetryStop(ctx, user, id)
			if err != nil {
				writeError(w, http.StatusConflict, "still_stopping", err.Error())
				return
			}
			if !retried && !s.cfg.ControlRuns.Takeover(user, id) {
				writeError(w, http.StatusNotFound, "not_found", "操控任务不存在")
				return
			}
		} else if err := s.cfg.ControlRuns.Resume(); err != nil {
			writeError(w, http.StatusConflict, "still_stopping", err.Error())
			return
		}
	}
	var bridgeConnected *bool
	if s.cfg.BrowserBridgeConnected != nil {
		connected := s.cfg.BrowserBridgeConnected()
		bridgeConnected = &connected
	}
	writeJSON(w, http.StatusOK, struct {
		controlrun.Snapshot
		BrowserBridgeConnected *bool `json:"browserBridgeConnected,omitempty"`
	}{s.cfg.ControlRuns.Snapshot(user), bridgeConnected})
}
