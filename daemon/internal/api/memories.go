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

func (s *Server) writeMemoryError(w http.ResponseWriter, operation string, err error) {
	switch {
	case errors.Is(err, usermemory.ErrConsolidationRunning):
		writeError(w, http.StatusConflict, "consolidation_running", "记忆整理或后台提炼正在进行中，请稍候")
	case errors.Is(err, usermemory.ErrConflict):
		writeError(w, http.StatusConflict, "revision_conflict", err.Error())
	case errors.Is(err, usermemory.ErrPath), errors.Is(err, usermemory.ErrIdentity), errors.Is(err, os.ErrNotExist):
		writeError(w, http.StatusNotFound, "not_found", "记忆记录不存在")
	case errors.Is(err, usermemory.ErrInvalid):
		writeError(w, http.StatusBadRequest, "invalid_request", err.Error())
	case errors.Is(err, usermemory.ErrLimit):
		writeError(w, http.StatusRequestEntityTooLarge, "memory_limit", err.Error())
	default:
		s.internalError(w, operation, err)
	}
}

func (s *Server) consolidateMemories(w http.ResponseWriter, r *http.Request) {
	userID, ok := s.userID(w, r)
	if !ok {
		return
	}
	if s.cfg.Memories == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "长期记忆未启用")
		return
	}
	overview, err := s.cfg.Memories.TriggerConsolidation(r.Context(), userID)
	if err != nil {
		s.writeMemoryError(w, "trigger memory consolidation", err)
		return
	}
	writeJSON(w, http.StatusAccepted, overview)
}

func (s *Server) memoryConsolidations(w http.ResponseWriter, r *http.Request) {
	userID, ok := s.userID(w, r)
	if !ok {
		return
	}
	if s.cfg.Memories == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "长期记忆未启用")
		return
	}
	limit := 0
	if raw := r.URL.Query().Get("limit"); raw != "" {
		parsed, err := strconv.Atoi(raw)
		if err != nil || parsed < 0 {
			writeError(w, http.StatusBadRequest, "invalid_request", "limit 必须为非负整数")
			return
		}
		limit = parsed
	}
	overview, err := s.cfg.Memories.ConsolidationStatus(r.Context(), userID, limit)
	if err != nil {
		s.writeMemoryError(w, "load memory consolidations", err)
		return
	}
	writeJSON(w, http.StatusOK, overview)
}

func (s *Server) rollbackMemoryConsolidation(w http.ResponseWriter, r *http.Request) {
	userID, ok := s.userID(w, r)
	if !ok {
		return
	}
	if s.cfg.Memories == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "长期记忆未启用")
		return
	}
	runID := r.PathValue("id")
	var body struct {
		Force bool `json:"force"`
	}
	if r.Body != nil {
		decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, 4096))
		decoder.DisallowUnknownFields()
		if err := decoder.Decode(&body); err != nil && !errors.Is(err, io.EOF) {
			writeError(w, http.StatusBadRequest, "invalid_request", "请求体必须为合法 JSON")
			return
		} else if err == nil {
			if extraErr := decoder.Decode(new(any)); !errors.Is(extraErr, io.EOF) {
				writeError(w, http.StatusBadRequest, "invalid_request", "只允许一个 JSON 对象")
				return
			}
		}
	}
	run, err := s.cfg.Memories.RollbackConsolidation(r.Context(), userID, runID, body.Force)
	if err != nil {
		s.writeMemoryError(w, "rollback memory consolidation", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"run": run})
}
