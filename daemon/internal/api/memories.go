package api

import (
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"os"
	"strconv"
	"strings"

	"github.com/arloor/tuka/daemon/internal/usermemory"
)

// memories uses the same authenticated product identity and service as tools.
// No endpoint accepts an owner ID from its body or a filesystem root from users.
func (s *Server) memories(w http.ResponseWriter, r *http.Request) {
	userID, ok := s.userID(w, r)
	if !ok {
		return
	}
	if s.cfg.Memories == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "长期记忆未启用")
		return
	}
	var result any
	var err error
	name := r.PathValue("path")
	switch {
	case r.Method == http.MethodGet && strings.HasSuffix(r.URL.Path, "/memories"):
		if r.URL.Query().Has("cursor") || r.URL.Query().Has("limit") {
			limit := 0
			if raw := r.URL.Query().Get("limit"); raw != "" {
				limit, err = strconv.Atoi(raw)
				if err != nil {
					err = usermemory.ErrInvalid
					break
				}
			}
			result, err = s.cfg.Memories.Catalog(r.Context(), userID, r.URL.Query().Get("cursor"), limit)
			break
		}
		var notes []usermemory.Note
		notes, err = s.cfg.Memories.List(r.Context(), userID)
		result = map[string]any{"index": "MEMORY.md", "notes": notes}
	case r.Method == http.MethodGet && strings.HasSuffix(r.URL.Path, "/memories/search"):
		result, err = s.cfg.Memories.Search(r.Context(), userID, r.URL.Query().Get("q"))
	case r.Method == http.MethodGet:
		offset, limit := 0, 0
		if raw := r.URL.Query().Get("offset"); raw != "" {
			offset, err = strconv.Atoi(raw)
		}
		if err == nil {
			if raw := r.URL.Query().Get("limit"); raw != "" {
				limit, err = strconv.Atoi(raw)
			}
		}
		if err != nil {
			err = usermemory.ErrInvalid
			break
		}
		result, err = s.cfg.Memories.Read(r.Context(), userID, name, offset, limit)
	default:
		var body struct {
			Content          string `json:"content"`
			ExpectedRevision string `json:"expectedRevision"`
		}
		decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, 2*usermemory.MaxFileBytes+4096))
		decoder.DisallowUnknownFields()
		if decodeErr := decoder.Decode(&body); decodeErr != nil {
			writeError(w, 400, "invalid_request", "请求必须包含合法的 JSON content / expectedRevision")
			return
		}
		if decodeErr := decoder.Decode(new(any)); decodeErr != io.EOF {
			writeError(w, 400, "invalid_request", "只允许一个 JSON 对象")
			return
		}
		if r.Method == http.MethodPut {
			result, err = s.cfg.Memories.Write(r.Context(), userID, name, body.Content, body.ExpectedRevision, nil)
		} else {
			err = s.cfg.Memories.Delete(r.Context(), userID, name, body.ExpectedRevision)
		}
	}
	if err != nil {
		switch {
		case errors.Is(err, usermemory.ErrConflict):
			writeError(w, 409, "revision_conflict", err.Error())
		case errors.Is(err, usermemory.ErrPath), errors.Is(err, usermemory.ErrIdentity), errors.Is(err, os.ErrNotExist):
			writeError(w, 404, "not_found", "记忆文件不存在")
		case errors.Is(err, usermemory.ErrInvalid):
			writeError(w, 400, "invalid_request", err.Error())
		case errors.Is(err, usermemory.ErrLimit):
			writeError(w, 413, "memory_limit", err.Error())
		default:
			s.internalError(w, "memory operation", err)
		}
		return
	}
	if r.Method == http.MethodDelete {
		w.WriteHeader(http.StatusNoContent)
		return
	}
	writeJSON(w, http.StatusOK, result)
}
