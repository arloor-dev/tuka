package api

import (
	"context"
	"maps"
	"net/http"

	"github.com/arloor/tuka/daemon/internal/work"
	"google.golang.org/adk/v2/session"
)

func (s *Server) allowWorkPaths(ctx context.Context, user string) bool {
	return !s.cfg.Headless && user == s.cfg.DefaultUserID && AuthScopeFromContext(ctx) == ScopeLocalAdmin
}

// A locally initiated tool call may also appear on a remote subscriber's
// stream. Strip path arguments as well as projected paths, never mutate history.
func hideWorkPaths(view *EventView) {
	for i, p := range view.Parts {
		if p.Name != "write_artifact" && p.Name != "read_artifact" {
			continue
		}
		if raw, ok := p.Args.(map[string]any); ok && (raw["source_path"] != nil || raw["path"] != nil) {
			args := maps.Clone(raw)
			delete(args, "source_path")
			delete(args, "path")
			view.Parts[i].Args = args
		}
		if raw, ok := p.Result.(map[string]any); ok && raw["file_path"] != nil {
			result := maps.Clone(raw)
			delete(result, "file_path")
			view.Parts[i].Result = result
		}
	}
}

func (s *Server) workFiles(ctx context.Context, user, sid string) work.Files {
	allow := s.allowWorkPaths(ctx, user)
	if s.cfg.WorkArtifacts != nil {
		return s.cfg.WorkArtifacts.Files(s.cfg.AppName, user, sid, allow)
	}
	return work.NewFiles(s.cfg.WorkDataDir, s.cfg.AppName, user, allow)
}

// A separate part distinguishes the mode switch from a literal /plan command.
// User text is trimmed on admission, so it cannot equal this newline-ended marker.
const planCommandPrefix = "/plan\n"

func projectWorkMode(event *session.Event, view *EventView) {
	if event != nil && event.Author == "user" {
		if mode, _ := event.Actions.StateDelta[work.TurnModeKey].(string); mode == "plan" {
			view.Mode = "plan"
			if len(view.Parts) > 0 && view.Parts[0].Type == "text" && view.Parts[0].Text == planCommandPrefix {
				view.Parts = view.Parts[1:]
			}
		} else {
			for _, p := range view.Parts {
				if p.Type == "text" && work.IsPlanMessage(p.Text) {
					view.Mode = "plan"
					break
				}
			}
		}
	}
}

func projectWork(files work.Files, event *session.Event, view *EventView) {
	if !files.AllowsPath() {
		hideWorkPaths(view)
	}
	projectWorkMode(event, view)
	for i, p := range view.Parts {
		if p.Type == "tool_result" && p.Name == "write_artifact" {
			if raw, ok := p.Result.(map[string]any); ok {
				view.Parts[i].Result = files.ProjectEvent(raw, event, p.CallID)
			}
		}
	}
}

func (s *Server) restoreArtifact(w http.ResponseWriter, r *http.Request) {
	if !s.requireLocalAdmin(w, r) {
		return
	}
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	sid := r.PathValue("sessionID")
	var input struct {
		ID      string `json:"id"`
		File    string `json:"file"`
		Content string `json:"content"`
	}
	if !safeIdentity.MatchString(sid) || decodeJSON(r.Body, 410000, &input) != nil {
		writeError(w, 400, "invalid_argument", "无效文件引用")
		return
	}
	release, ok := s.turns.tryAcquire(user, sid)
	if !ok {
		writeError(w, 409, "session_busy", "请先等待当前回答结束")
		return
	}
	defer release()
	stored, err := s.storedSession(r.Context(), user, sid)
	if err != nil {
		s.writeSessionLookupError(w, "restore artifact", err)
		return
	}
	path, err := s.workFiles(r.Context(), user, sid).RestoreCopy(stored, input.ID, input.File, input.Content)
	if err != nil {
		writeError(w, 409, "artifact_unavailable", err.Error())
		return
	}
	writeJSON(w, 200, map[string]string{"file_path": path})
}
