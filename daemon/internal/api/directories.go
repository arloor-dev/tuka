package api

import (
	"context"
	"net/http"
	"path/filepath"
	"strconv"
	"time"
)

func (s *Server) directories(w http.ResponseWriter, r *http.Request) {
	if !manage(r) {
		writeError(w, 403, "forbidden", "需要实例凭据")
		return
	}
	if _, ok := s.userID(w, r); !ok {
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 8*time.Second)
	defer cancel()
	q := r.URL.Query()
	limit, _ := strconv.Atoi(q.Get("limit"))
	loader := s.cfg.WorkspaceLoader
	// The remote picker must not advertise the daemon DB, local settings or queued media.
	if s.cfg.WorkDataDir != "" && AuthScopeFromContext(ctx) == ScopeRemoteClient {
		if root, e := filepath.EvalSymlinks(s.cfg.WorkDataDir); e == nil {
			loader.Denied = append(loader.Denied[:len(loader.Denied):len(loader.Denied)], root)
		}
	}
	if s.cfg.Runtime != nil {
		loader.Fallback = s.runtime().WorkspaceDir
	}
	page, err := loader.Browse(ctx, q.Get("path"), q.Get("cursor"), limit)
	if err != nil {
		writeError(w, 400, "invalid_directory", "目录不可用、无权限或已变化，请刷新")
		return
	}
	w.Header().Set("Cache-Control", "no-store")
	writeJSON(w, 200, page)
}
