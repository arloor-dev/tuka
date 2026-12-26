package api

import (
	"encoding/json"
	"net/http/httptest"
	"path/filepath"
	"reflect"
	"testing"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/codingagent"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/work"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestCodingSessionRestart(t *testing.T) {
	ctx := t.Context()
	path := filepath.Join(t.TempDir(), "restart.db")
	svc, err := rt.NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	cases := []struct{ id, task, status, reason, want, wantReason string }{
		{"background", "task", "running", "", "interrupted", "daemon_restarted"},
		{"inline", "", "running", "", "interrupted", "daemon_restarted"},
		{"done", "done", "succeeded", "completed", "succeeded", "completed"},
	}
	for _, tc := range cases {
		_, err := svc.Sessions.Create(ctx, &session.CreateRequest{
			AppName: codingagent.SubagentName, UserID: "owner", SessionID: tc.id,
			State: map[string]any{"subagent_run": map[string]any{
				"parent_app_name": "tuka", "parent_session_id": "parent", "parent_user_id": "owner",
				"tool": codingagent.ToolName, "task_id": tc.task, "status": tc.status, "stop_reason": tc.reason,
			}},
		})
		if err != nil {
			t.Fatal(err)
		}
	}
	if err := svc.Close(); err != nil {
		t.Fatal(err)
	}
	svc, err = rt.NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	s, _ := testServer(t, func(c *Config) {
		c.Sessions = svc.Sessions
		c.Async = asynctask.New(svc.DB(), svc.Sessions, nil)
		c.Async.LogRoot = t.TempDir()
	})
	stop, err := s.StartAsync(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer stop()
	for _, tc := range cases {
		req := httptest.NewRequest("GET", "/api/chat/sessions/parent/subagent-sessions/"+tc.id, nil)
		setTestIdentity(req, "owner")
		rec := httptest.NewRecorder()
		s.ServeHTTP(rec, req)
		var got struct {
			Running  bool
			Subagent struct{ Status, StopReason, TaskID string }
		}
		if rec.Code != 200 || json.Unmarshal(rec.Body.Bytes(), &got) != nil || got.Running ||
			got.Subagent.Status != tc.want || got.Subagent.StopReason != tc.wantReason || got.Subagent.TaskID != tc.task {
			t.Fatalf("%s: %d %s", tc.id, rec.Code, rec.Body.String())
		}
	}
}

func TestCodingSessionIsolationAndProjection(t *testing.T) {
	s, svc := testServer(t)
	ctx := t.Context()
	project := NewLiveEventProjector(nil)
	var want []EventView
	for _, user := range []string{"owner", "other"} {
		child, err := svc.Create(ctx, &session.CreateRequest{AppName: codingagent.SubagentName, UserID: user, SessionID: "child", State: map[string]any{"workspaceRoots": []string{"/project"}, "subagent_run": map[string]any{"parent_session_id": "parent", "parent_user_id": "owner", "task": "implement", "tool": "coding_agent", "parent_call_id": "c", "parent_invocation_id": "i", "model": "chosen", "status": "running", "task_id": "task"}}})
		if err != nil {
			t.Fatal(err)
		}
		if user != "owner" {
			continue
		}
		for i := range 2 {
			e := session.NewEvent(ctx, "inv")
			e.Author = codingagent.SubagentName
			if i == 0 {
				e.Content = genai.NewContentFromText("answer", genai.RoleModel)
				e.UsageMetadata = &genai.GenerateContentResponseUsageMetadata{TotalTokenCount: 10}
			} else {
				e.Actions.Compaction = &session.EventCompaction{CompactedContent: genai.NewContentFromText("summary", genai.RoleModel)}
			}
			if err := svc.AppendEvent(ctx, child.Session, e); err != nil {
				t.Fatal(err)
			}
			v, ok := project(e)
			if !ok {
				t.Fatal("missing event", i)
			}
			want = append(want, v)
		}
	}
	for _, tc := range []struct {
		user, parent string
		code         int
	}{{"owner", "parent", 200}, {"owner", "wrong", 404}, {"other", "parent", 404}, {"unknown", "parent", 404}, {"", "parent", 401}} {
		req := httptest.NewRequest("GET", "/api/chat/sessions/"+tc.parent+"/subagent-sessions/child", nil)
		if tc.user != "" {
			setTestIdentity(req, tc.user)
		}
		rec := httptest.NewRecorder()
		s.ServeHTTP(rec, req)
		if rec.Code != tc.code {
			t.Fatalf("%+v %d %s", tc, rec.Code, rec.Body)
		}
		if tc.code != 200 {
			continue
		}
		var got struct {
			Session  SessionSummary
			Events   []EventView
			Running  bool
			Usage    UsageView
			Subagent map[string]any
		}
		if err := json.Unmarshal(rec.Body.Bytes(), &got); err != nil {
			t.Fatal(err)
		}
		if !got.Running || got.Session.Model != "chosen" || got.Session.ID != "child" || got.Usage.TotalTokens != 10 || got.Subagent["callId"] != "c" || !reflect.DeepEqual(got.Events, want) {
			t.Fatalf("%s want %+v", rec.Body, want)
		}
	}
	if work.IsPlanMessage("/coding task") {
		t.Fatal("coding treated as plan")
	}
}
