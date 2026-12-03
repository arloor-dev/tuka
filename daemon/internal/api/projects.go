package api

import (
	"database/sql"
	"errors"
	"net/http"

	"github.com/arloor/tuka/daemon/internal/workspace"
)

func (s *Server) projects(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	if s.cfg.Projects == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "Project 服务未启用")
		return
	}
	if r.Method == http.MethodGet {
		projects, err := s.cfg.Projects.List(r.Context(), user)
		if err != nil {
			s.internalError(w, "list projects", err)
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{"projects": projects})
		return
	}
	var input struct {
		Name  string   `json:"name"`
		Roots []string `json:"roots"`
	}
	if err := decodeJSON(r.Body, 64<<10, &input); err != nil {
		writeError(w, 400, "invalid_argument", "项目格式无效")
		return
	}
	p, err := s.cfg.Projects.Save(r.Context(), user, r.PathValue("projectID"), input.Name, input.Roots)
	if errors.Is(err, sql.ErrNoRows) {
		writeError(w, 404, "not_found", "Project 不存在")
		return
	}
	if err != nil {
		writeError(w, 400, "invalid_argument", err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"project": p})
}

func (s *Server) workspaceContext(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	roots := []string{s.cfg.WorkspaceDir}
	if sid := r.URL.Query().Get("sessionId"); sid != "" {
		sess, err := s.storedSession(r.Context(), user, sid)
		if err != nil {
			s.writeSessionLookupError(w, "workspace session", err)
			return
		}
		roots = workspace.SessionRoots(sess.State(), s.cfg.WorkspaceDir)
	} else if id := r.URL.Query().Get("projectId"); id != "" {
		if s.cfg.Projects == nil {
			writeError(w, 503, "unavailable", "Project 服务未启用")
			return
		}
		p, err := s.cfg.Projects.Get(r.Context(), user, id)
		if err != nil {
			writeError(w, 404, "not_found", "Project 不存在")
			return
		}
		roots = p.Roots
	}
	writeJSON(w, http.StatusOK, s.cfg.WorkspaceLoader.Load(roots))
}
