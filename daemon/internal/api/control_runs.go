package api

import "net/http"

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
			if !s.cfg.ControlRuns.Takeover(user, r.PathValue("runID")) {
				writeError(w, http.StatusNotFound, "not_found", "操控任务不存在")
				return
			}
		} else if err := s.cfg.ControlRuns.Resume(); err != nil {
			writeError(w, http.StatusConflict, "still_stopping", err.Error())
			return
		}
	}
	writeJSON(w, http.StatusOK, s.cfg.ControlRuns.Snapshot(user))
}
