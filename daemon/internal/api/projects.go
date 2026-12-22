package api

import (
	"database/sql"
	"errors"
	"net/http"
	"strconv"
	"strings"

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
	if r.Method == http.MethodDelete {
		err := s.cfg.Projects.Delete(r.Context(), user, r.PathValue("projectID"))
		if errors.Is(err, sql.ErrNoRows) {
			writeError(w, 404, "not_found", "Project 不存在")
			return
		}
		if err != nil {
			s.internalError(w, "delete project", err)
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{"deleted": true})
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
	if AuthScopeFromContext(r.Context()) == ScopeRemoteClient {
		for i, root := range input.Roots {
			v, err := workspace.BrowseRoot(root, s.cfg.WorkspaceLoader.Denied)
			if err != nil {
				writeError(w, 400, "invalid_argument", "远端工作区路径不可用")
				return
			}
			input.Roots[i] = v
		}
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

func (s *Server) resolveWorkspaceRoots(w http.ResponseWriter, r *http.Request, user string) ([]string, bool) {
	fallback := s.runtime().WorkspaceDir
	roots := []string{fallback}
	if sid := r.URL.Query().Get("sessionId"); sid != "" {
		if !safeIdentity.MatchString(sid) {
			s.writeSessionLookupError(w, "workspace session", errInvalidSessionID)
			return nil, false
		}
		if lookup := s.cfg.SessionLookup; lookup != nil {
			value, err := lookup.WorkspaceRoots(r.Context(), s.cfg.AppName, user, sid)
			if err != nil {
				s.writeSessionLookupError(w, "workspace session", err)
				return nil, false
			}
			return workspace.RootsFromValue(value, fallback), true
		}
		sess, err := s.storedSession(r.Context(), user, sid)
		if err != nil {
			s.writeSessionLookupError(w, "workspace session", err)
			return nil, false
		}
		roots = workspace.SessionRoots(sess.State(), fallback)
	} else if id := r.URL.Query().Get("projectId"); id != "" {
		if s.cfg.Projects == nil {
			writeError(w, 503, "unavailable", "Project 服务未启用")
			return nil, false
		}
		p, err := s.cfg.Projects.Get(r.Context(), user, id)
		if err != nil {
			writeError(w, 404, "not_found", "Project 不存在")
			return nil, false
		}
		roots = p.Roots
	}
	return roots, true
}

func (s *Server) workspaceContext(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	roots, ok := s.resolveWorkspaceRoots(w, r, user)
	if !ok {
		return
	}
	resolved, err := workspace.ResolveRoots(roots, s.cfg.WorkspaceLoader.Denied)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid_workspace", err.Error())
		return
	}
	writeJSON(w, http.StatusOK, s.cfg.WorkspaceLoader.LoadResolved(resolved))
}

func (s *Server) workspaceGitStatus(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	roots, ok := s.resolveWorkspaceRoots(w, r, user)
	if !ok {
		return
	}
	writeJSON(w, http.StatusOK, workspace.LoadGitStatusScoped(r.Context(), roots, s.cfg.WorkspaceLoader.Denied))
}

func (s *Server) workspaceGitDiff(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	roots, ok := s.resolveWorkspaceRoots(w, r, user)
	if !ok {
		return
	}
	filePath := r.URL.Query().Get("path")
	repoRoot := r.URL.Query().Get("repo")
	diff, err := workspace.LoadGitDiffScoped(r.Context(), roots, s.cfg.WorkspaceLoader.Denied, repoRoot, filePath)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", err.Error())
		return
	}
	writeJSON(w, http.StatusOK, diff)
}

func (s *Server) workspaceFiles(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	roots, ok := s.resolveWorkspaceRoots(w, r, user)
	if !ok {
		return
	}
	resolved, err := workspace.ResolveRoots(roots, s.cfg.WorkspaceLoader.Denied)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid_workspace", err.Error())
		return
	}
	q := r.URL.Query().Get("q")
	mdOnly := strings.EqualFold(strings.TrimSpace(r.URL.Query().Get("markdownOnly")), "1") ||
		strings.EqualFold(strings.TrimSpace(r.URL.Query().Get("markdownOnly")), "true")
	limit := 60
	if rawLimit := strings.TrimSpace(r.URL.Query().Get("limit")); rawLimit != "" {
		if parsed, parseErr := strconv.Atoi(rawLimit); parseErr == nil && parsed > 0 {
			limit = parsed
		}
	}
	files := workspace.ListWorkspaceFiles(r.Context(), resolved.Active, s.cfg.WorkspaceLoader.Denied, q, mdOnly, limit)
	writeJSON(w, http.StatusOK, map[string]any{"files": files})
}
