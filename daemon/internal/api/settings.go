package api

import (
	"fmt"
	"net/http"
	"strings"

	"github.com/arloor/tuka/daemon/internal/localsettings"
)

func (s *Server) getSettings(w http.ResponseWriter, request *http.Request) {
	if _, ok := s.userID(w, request); !ok {
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	view, err := s.cfg.Settings.Public(request.Context(), s.cfg.WorkspaceDir, s.cfg.DefaultModel)
	if err != nil {
		s.internalError(w, "load local settings", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"settings": view})
}

func (s *Server) updateSettings(w http.ResponseWriter, request *http.Request) {
	if _, ok := s.userID(w, request); !ok {
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	var req localsettings.UpdateRequest
	if err := decodeJSON(request.Body, 64<<10, &req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "设置请求格式无效")
		return
	}
	restartRequired, err := s.cfg.Settings.Update(request.Context(), req)
	if err != nil {
		s.internalError(w, "update local settings", err)
		return
	}
	if req.DefaultModel != nil {
		candidate := strings.ToLower(strings.TrimSpace(*req.DefaultModel))
		if _, ok := s.cfg.Runtimes[candidate]; ok {
			s.cfg.DefaultModel = candidate
		}
	}
	view, err := s.cfg.Settings.Public(request.Context(), s.cfg.WorkspaceDir, s.cfg.DefaultModel)
	if err != nil {
		s.internalError(w, "reload local settings", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"settings":        view,
		"restartRequired": restartRequired,
	})
}

func (s *Server) getFeishuStatus(w http.ResponseWriter, request *http.Request) {
	if _, ok := s.userID(w, request); !ok {
		return
	}
	state, errMsg := "disabled", ""
	if s.cfg.FeishuStatus != nil {
		state, errMsg = s.cfg.FeishuStatus()
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"state": state,
		"error": errMsg,
	})
}

type importSkillDirRequest struct {
	Path string `json:"path"`
}

func (s *Server) importSkillDir(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.skillsEnabled(w) {
		return
	}
	var body importSkillDirRequest
	if err := decodeJSON(request.Body, 16<<10, &body); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请求必须是包含 path 的 JSON")
		return
	}
	record, err := s.cfg.Skills.ImportDirectory(request.Context(), userID, body.Path)
	if err != nil {
		s.writeSkillError(w, "import local skill directory", err)
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{"skill": skillDetailView(record)})
}

func (s *Server) exportSession(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	current, err := s.storedSession(request.Context(), userID, request.PathValue("sessionID"))
	if err != nil {
		s.writeSessionLookupError(w, "export session", err)
		return
	}
	title := sessionSummary(current).Title
	proj := s.projector()
	var md strings.Builder
	fmt.Fprintf(&md, "# %s\n\n", title)
	for event := range current.Events().All() {
		view := proj.project(event)
		if view.ID == "" || view.Partial {
			continue
		}
		if view.Author == "user" {
			md.WriteString("## 用户\n\n")
		} else {
			md.WriteString("## Tuka\n\n")
		}
		for _, part := range view.Parts {
			switch part.Type {
			case "text":
				md.WriteString(part.Text)
				md.WriteString("\n\n")
			case "thinking":
				md.WriteString("<details><summary>思考过程</summary>\n\n")
				md.WriteString(part.Text)
				md.WriteString("\n\n</details>\n\n")
			case "tool_call":
				fmt.Fprintf(&md, "> 调用工具: `%s`\n\n", part.Name)
			case "image":
				fmt.Fprintf(&md, "![%s](%s)\n\n", part.Name, part.URL)
			}
		}
	}
	w.Header().Set("Content-Type", "text/markdown; charset=utf-8")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write([]byte(md.String()))
}
