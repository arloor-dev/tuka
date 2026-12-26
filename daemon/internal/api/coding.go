package api

import (
	"net/http"

	"github.com/arloor/tuka/daemon/internal/codingagent"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"google.golang.org/adk/v2/session"
)

// NewLiveEventProjector owns the sequence counters for one child stream.
func NewLiveEventProjector(media *localmedia.Store) func(*session.Event) (EventView, bool) {
	p := newProjector()
	p.media = media
	return p.visibleEvent
}

func (p *projector) visibleEvent(ev *session.Event) (EventView, bool) {
	if ev == nil || isInternalEvent(ev) {
		return EventView{}, false
	}
	view := p.project(ev)
	projectWorkMode(ev, &view)
	return view, len(view.Parts) > 0 || view.Usage != nil || view.Error != nil || view.Reset
}

func (s *Server) getSubagentSession(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	sid, id := r.PathValue("sessionID"), r.PathValue("subagentSessionID")
	if !safeIdentity.MatchString(sid) || !safeIdentity.MatchString(id) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	stored, err := s.cfg.Sessions.Get(r.Context(), &session.GetRequest{AppName: codingagent.SubagentName, UserID: user, SessionID: id})
	if err != nil {
		s.writeSessionLookupError(w, "get coding session", err)
		return
	}
	if stored == nil || stored.Session == nil {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	child := stored.Session
	value, _ := child.State().Get("subagent_run")
	meta, _ := value.(map[string]any)
	if meta["parent_session_id"] != sid || meta["parent_user_id"] != user || meta["tool"] != codingagent.ToolName || meta["parent_app_name"] != nil && meta["parent_app_name"] != s.cfg.AppName {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	summary := sessionSummary(child)
	summary.Title, _ = meta["task"].(string)
	summary.Model, _ = meta["model"].(string)
	history := child.Events()
	projection := s.projector()
	projection.preloadMedia(r.Context(), history)
	events := make([]EventView, 0, history.Len())
	var usage subagentrun.Run
	for ev := range history.All() {
		if v, ok := projection.visibleEvent(ev); ok {
			events = append(events, v)
			if !ev.Partial {
				usage.RecordUsage(ev.UsageMetadata, ev.CustomMetadata)
			}
		}
	}
	summary.EventCount = len(events)
	status, _ := meta["status"].(string)
	reason, _ := meta["stop_reason"].(string)
	taskID, _ := meta["task_id"].(string)
	sub := map[string]any{
		"parentSessionId": sid, "invocationId": meta["parent_invocation_id"], "callId": meta["parent_call_id"],
		"tool": codingagent.ToolName, "taskId": taskID, "status": status, "stopReason": reason,
		"subagentAppName": codingagent.SubagentName,
	}
	if files := meta["changed_files"]; files != nil {
		sub["changedFiles"] = files
	}
	// A completed journal includes summary calls not yielded by the runner.
	total := meta["usage"]
	if total == nil {
		total = usage.Usage()
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"session": summary, "running": status == "running", "events": events, "usage": total, "subagent": sub,
	})
}
