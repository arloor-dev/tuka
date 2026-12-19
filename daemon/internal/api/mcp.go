package api

import (
	"errors"
	"io"
	"net/http"
	"strconv"
	"strings"

	"github.com/arloor/tuka/daemon/internal/mcpclient"
)

func (s *Server) canUseMCP(r *http.Request, user string) bool {
	return !s.cfg.Headless && s.cfg.MCP != nil && user == s.cfg.DefaultUserID && s.validManagementRequest(r)
}

func (s *Server) mcp(w http.ResponseWriter, r *http.Request) {
	if !s.requireLocalAdmin(w, r) {
		return
	}
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	if !s.canUseMCP(r, user) {
		writeError(w, 403, "forbidden", "仅本机桌面支持管理 MCP")
		return
	}
	m := s.cfg.MCP
	w.Header().Set("Cache-Control", "no-store")
	fail := func(e error) {
		switch {
		case errors.Is(e, mcpclient.ErrConflict):
			writeError(w, 409, "conflict", e.Error())
		case errors.Is(e, mcpclient.ErrMissing):
			writeError(w, 404, "not_found", e.Error())
		case errors.Is(e, mcpclient.ErrStore):
			writeError(w, 500, "mcp_store", e.Error())
		default:
			writeError(w, 400, "invalid_argument", e.Error())
		}
	}
	id, op := r.PathValue("id"), r.PathValue("op")
	if r.Method == http.MethodGet || r.Method == http.MethodHead {
		if op == "tools" {
			offset, e := strconv.Atoi(r.URL.Query().Get("offset"))
			if e != nil && r.URL.Query().Has("offset") {
				fail(mcpclient.ErrInvalid)
				return
			}
			list, total, e := m.ToolsPage(id, offset)
			if e != nil {
				fail(e)
				return
			}
			writeJSON(w, 200, map[string]any{"tools": list, "total": total})
			return
		}
		if op != "" {
			fail(mcpclient.ErrMissing)
			return
		}
		list, e := m.List()
		if e != nil {
			fail(e)
			return
		}
		if id == "" {
			writeJSON(w, 200, map[string]any{"servers": list})
			return
		}
		for _, v := range list {
			if v.ID == id {
				writeJSON(w, 200, v)
				return
			}
		}
		fail(mcpclient.ErrMissing)
		return
	}
	raw, e := io.ReadAll(http.MaxBytesReader(w, r.Body, 1<<20))
	if e != nil {
		fail(mcpclient.ErrInvalid)
		return
	}
	rev := strings.Trim(r.Header.Get("If-Match"), "\"")
	if id == "" || r.Method == "PUT" && op == "" {
		var in mcpclient.Import
		if id == "" {
			if e = mcpclient.Decode(raw, &in); e != nil {
				fail(e)
				return
			}
		} else {
			var d mcpclient.Draft
			if e = mcpclient.Decode(raw, &d); e != nil {
				fail(e)
				return
			}
			if rev == "" {
				fail(mcpclient.ErrConflict)
				return
			}
			in = mcpclient.Import{Servers: map[string]mcpclient.Draft{id: d}, Expected: map[string]string{id: rev}}
		}
		if e = m.Import(in); e != nil {
			fail(e)
			return
		}
		list, e := m.List()
		if e != nil {
			fail(e)
			return
		}
		if id != "" {
			for _, v := range list {
				if v.ID == id {
					writeJSON(w, 200, v)
					return
				}
			}
			fail(mcpclient.ErrConflict)
			return
		}
		writeJSON(w, 200, map[string]any{"servers": list})
		return
	}
	var in mcpclient.Action
	if len(raw) > 0 {
		if e = mcpclient.Decode(raw, &in); e != nil {
			fail(e)
			return
		}
	}
	switch r.Method {
	case "DELETE":
		op = "delete"
	case "PUT":
		if op != "disabled-tools" {
			fail(mcpclient.ErrInvalid)
			return
		}
	case "POST":
		if op != "enable" && op != "disable" && op != "test" && op != "refresh" {
			fail(mcpclient.ErrInvalid)
			return
		}
	}
	v, e := m.Change(r.Context(), id, rev, op, in)
	if e != nil {
		fail(e)
		return
	}
	writeJSON(w, 200, v)
}
