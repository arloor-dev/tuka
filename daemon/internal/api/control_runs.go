package api

import (
	"net/http"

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
