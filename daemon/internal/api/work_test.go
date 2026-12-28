package api

import (
	"encoding/base64"
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/work"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func TestChannelSessionKeepsToolPrefixAcrossHTTPContinuation(t *testing.T) {
	ctx := hitl.WithMode(t.Context(), hitl.ModeInteractive)
	ask, err := tools.NewAskUserTool(hitl.NewBroker())
	if err != nil {
		t.Fatal(err)
	}
	workTools, err := work.NewToolset()
	if err != nil {
		t.Fatal(err)
	}
	var declarations []string
	ag, err := llmagent.New(llmagent.Config{
		Name: "profile_test", Model: &titleFixtureModel{text: "done"},
		Tools: []tool.Tool{ask}, Toolsets: []tool.Toolset{workTools},
		BeforeModelCallbacks: []llmagent.BeforeModelCallback{work.BeforeModel,
			func(_ agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
				raw, err := json.Marshal(req.Config.Tools)
				declarations = append(declarations, string(raw))
				return nil, err
			},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	svc := session.InMemoryService()
	run, err := runner.New(runner.Config{AppName: "tuka", Agent: ag, SessionService: svc})
	if err != nil {
		t.Fatal(err)
	}
	srv, _ := testServer(t, func(cfg *Config) {
		cfg.Sessions, cfg.Runner, cfg.RunnerRestoresWork = svc, run, true
	})
	var reducedTools string
	for _, source := range []string{"feishu", "weixin", "schedule", "desktop"} {
		state := map[string]any{"modelProvider": "deepseek"}
		if source == "schedule" {
			state["source"], state["title"] = source, "早报"
		} else if source != "desktop" {
			state["source"], state[source+"Empty"] = source, true
		}
		if _, err := svc.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: source, State: state}); err != nil {
			t.Fatal(err)
		}
		declarations = nil
		if source == "schedule" {
			automatic := hitl.WithMode(ctx, hitl.ModeNonInteractive)
			for _, err := range run.Run(automatic, "owner", source, genai.NewContentFromText("daily", genai.RoleUser), agent.RunConfig{}) {
				if err != nil {
					t.Fatal(err)
				}
			}
		}
		for _, turn := range []struct{ mode, message string }{{"auto", "hello"}, {"plan", "design"}, {"auto", "/plan design"}} {
			before := len(declarations)
			body := fmt.Sprintf(`{"sessionId":%q,"message":%q,"mode":%q}`, source, turn.message, turn.mode)
			req := httptest.NewRequest("POST", "/api/chat/run_sse", strings.NewReader(body))
			setTestIdentity(req, "owner")
			rec := httptest.NewRecorder()
			srv.ServeHTTP(rec, req)
			if source != "desktop" && turn.message != "hello" {
				if rec.Code != 400 || !strings.Contains(rec.Body.String(), "不支持 Plan") || len(declarations) != before {
					t.Fatalf("channel plan executed or silently downgraded: %d %s", rec.Code, rec.Body.String())
				}
			} else if rec.Code != 200 || !strings.Contains(rec.Body.String(), "done") || len(declarations) != before+1 {
				t.Fatalf("%s: %d %s", source, rec.Code, rec.Body.String())
			}
		}
		if source != "desktop" {
			stored, err := svc.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "owner", SessionID: source})
			if err != nil || sessioncatalog.ReducedToolSource(stored.Session) != source || sessioncatalog.IsEmptyChannel(stored.Session) {
				t.Fatalf("%s: HTTP did not initialize the channel placeholder: %v", source, err)
			}
			// Channel runs bypass the HTTP work context entirely.
			for _, err := range run.Run(ctx, "owner", source, genai.NewContentFromText("continue", genai.RoleUser), agent.RunConfig{}) {
				if err != nil {
					t.Fatal(err)
				}
			}
		}
		if len(declarations) < 2 || len(slices.Compact(declarations)) != 1 || !strings.Contains(declarations[0], "ask_user") {
			t.Fatalf("%s: inconsistent tool declarations: %v", source, declarations)
		}
		if source != "desktop" {
			if reducedTools != "" && declarations[0] != reducedTools {
				t.Fatalf("%s: tool declarations differ from Feishu", source)
			}
			reducedTools = declarations[0]
		}
		for _, name := range []string{"write_artifact", "update_todos", "read_artifact"} {
			if strings.Contains(declarations[0], name) != (source == "desktop") {
				t.Fatalf("%s: wrong availability of %s", source, name)
			}
		}
	}
}

func TestRunSSEModeValidationAndRemovedWorkModeRoute(t *testing.T) {
	svc := session.InMemoryService()
	server, _ := testServer(t, func(cfg *Config) { cfg.Sessions = svc })
	if _, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "task"}); err != nil {
		t.Fatal(err)
	}

	// PATCH /work-mode endpoint is removed.
	req := httptest.NewRequest("PATCH", "/api/chat/sessions/task/work-mode", strings.NewReader(`{"mode":"plan"}`))
	setTestIdentity(req, "owner")
	rec := httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	if rec.Code != 404 && rec.Code != 405 {
		t.Fatalf("expected removed work-mode route to return 404/405, got %d %s", rec.Code, rec.Body.String())
	}

	// Invalid mode on run_sse is rejected with 400.
	req = httptest.NewRequest("POST", "/api/chat/run_sse", strings.NewReader(`{"sessionId":"task","message":"hello","mode":"bogus"}`))
	setTestIdentity(req, "owner")
	rec = httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	if rec.Code != 400 {
		t.Fatalf("expected 400 for invalid mode, got %d %s", rec.Code, rec.Body.String())
	}
}

func TestPlanUserInputAndProjection(t *testing.T) {
	svc := session.InMemoryService()
	var inputs []string
	var system string
	ag, err := llmagent.New(llmagent.Config{
		Name: "plan_test", Model: &titleFixtureModel{text: "done"},
		BeforeModelCallbacks: []llmagent.BeforeModelCallback{work.BeforeModel,
			func(_ agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
				raw, err := json.Marshal(req.Config.SystemInstruction)
				if err != nil {
					return nil, err
				}
				if system == "" {
					system = string(raw)
				}
				if system != string(raw) || strings.Count(system, "实施方案质量标准") != 1 {
					t.Error("work instructions changed across turns or missing from system prompt")
				}
				inputs = nil
				for _, c := range req.Contents {
					if c.Role != genai.RoleUser {
						continue
					}
					var text string
					for _, p := range c.Parts {
						text += p.Text
					}
					inputs = append(inputs, text)
				}
				return nil, nil
			},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{AppName: "tuka", Agent: ag, SessionService: svc})
	if err != nil {
		t.Fatal(err)
	}
	srv, _ := testServer(t, func(cfg *Config) { cfg.Sessions, cfg.Runner = svc, run })
	if _, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "plan-test", State: map[string]any{"modelProvider": "deepseek"}}); err != nil {
		t.Fatal(err)
	}
	var want []string
	for _, tc := range []struct{ mode, message, modelText, badge string }{
		{"auto", "start", "start", ""},
		{"plan", "design", "/plan\ndesign", "plan"},
		{"auto", "execute", "execute", ""},
		{"plan", "/plan revise", "/plan revise", "plan"},
		{"auto", "/plan", "/plan", "plan"},
		{"auto", "/planning", "/planning", ""},
		{"plan", "", "/plan\n", "plan"},
	} {
		var images string
		if tc.message == "" {
			images = fmt.Sprintf(`,"images":[{"name":"a.png","mimeType":"image/png","data":%q}]`, base64.StdEncoding.EncodeToString(testPNG(t, 2, 2)))
		}
		body := fmt.Sprintf(`{"sessionId":"plan-test","message":%q,"mode":%q%s}`, tc.message, tc.mode, images)
		req := httptest.NewRequest("POST", "/api/chat/run_sse", strings.NewReader(body))
		setTestIdentity(req, "owner")
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		want = append(want, tc.modelText)
		if rec.Code != 200 || !slices.Equal(inputs, want) {
			t.Fatalf("got inputs %q, want %q, SSE %s", inputs, want, rec.Body.String())
		}
		var user EventView
		for _, frame := range parseSSE(t, rec.Body.Bytes()) {
			var view EventView
			if frame.Name == "event" && json.Unmarshal(frame.Data, &view) == nil && view.Author == "user" {
				user = view
			}
		}
		if user.Mode != tc.badge || len(user.Parts) != 1 || user.Parts[0].Text != tc.message || (images != "" && user.Parts[0].Type != "image") {
			t.Fatalf("unexpected user event: %+v", user)
		}
	}
}

// Exercise the production tool wrapper, event persistence, API projections and
// real rollback transaction. Only the language model is scripted.
func TestArtifactSSEAndRollback(t *testing.T) {
	ctx := t.Context()
	dir := t.TempDir()
	svc, err := runtime.NewPersistentServices(ctx, filepath.Join(dir, "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	plans, err := work.NewArtifactService(ctx, dir, svc.DB(), svc.ReadDB(), svc.Artifacts, false)
	if err != nil {
		t.Fatal(err)
	}
	tools, err := work.NewToolset()
	if err != nil {
		t.Fatal(err)
	}
	var call *genai.FunctionCall
	var prefix string
	ag, err := llmagent.New(llmagent.Config{Name: "fixture", Model: &titleFixtureModel{text: "done"}, Toolsets: []tool.Toolset{tools}, BeforeModelCallbacks: []llmagent.BeforeModelCallback{work.BeforeModel, func(_ agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
		raw, _ := json.Marshal([]any{req.Config.Tools, req.Config.SystemInstruction})
		if prefix != "" && prefix != string(raw) {
			t.Error("artifact changed the cache prefix")
		}
		prefix = string(raw)
		if call == nil {
			return nil, nil
		}
		fc := call
		call = nil
		return &model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: fc}}}}, nil
	}}})
	if err != nil {
		t.Fatal(err)
	}
	restore, err := plugin.New(plugin.Config{Name: "restore", BeforeRunCallback: work.BeforeRun})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{AppName: "tuka", Agent: ag, SessionService: svc.Sessions, ArtifactService: plans, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{restore}}})
	if err != nil {
		t.Fatal(err)
	}
	srv, _ := testServer(t, func(c *Config) {
		c.Sessions = svc.Sessions
		c.Runner = run
		c.RunnerRestoresWork = true
		c.WorkArtifacts = plans
		c.DefaultUserID = "owner"
		c.SessionLookup = svc.Catalog
	})
	for _, sid := range []string{"chat", "import"} {
		_, err = svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: sid, State: map[string]any{"modelProvider": "deepseek"}})
		if err != nil {
			t.Fatal(err)
		}
	}
	request := func(method, path, body string) string {
		t.Helper()
		req := httptest.NewRequest(method, "/api/chat/"+path, strings.NewReader(body))
		setTestIdentity(req, "owner")
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != 200 {
			t.Fatalf("%s: %d %s", path, rec.Code, rec.Body.String())
		}
		return rec.Body.String()
	}
	seq := 0
	sid := "chat"
	toolRun := func(name string, args map[string]any) map[string]any {
		t.Helper()
		seq++
		call = &genai.FunctionCall{Name: name, Args: args, ID: fmt.Sprintf("call-%d", seq)}
		body := request("POST", "run_sse", fmt.Sprintf(`{"sessionId":%q,"message":"task-%d"}`, sid, seq))
		for _, frame := range parseSSE(t, []byte(body)) {
			if frame.Name != "event" {
				continue
			}
			var ev EventView
			if err := json.Unmarshal(frame.Data, &ev); err != nil {
				t.Fatal(err)
			}
			for _, part := range ev.Parts {
				if part.Name == name && part.Type == "tool_result" {
					return part.Result.(map[string]any)
				}
			}
		}
		t.Fatalf("no %s result: %.1200s", name, body)
		return nil
	}
	var id, path string
	write := func(n int) {
		t.Helper()
		r := toolRun("write_artifact", map[string]any{"id": id, "title": "Plan", "content": fmt.Sprintf("body-%d", n)})
		if r["revision"] != float64(n) || r["file_path"] == nil || r["artifact_id"] == nil {
			t.Fatalf("write v%d: %v", n, r)
		}
		if id != "" && id != r["artifact_id"] {
			t.Fatal("artifact id changed")
		}
		id = r["artifact_id"].(string)
		path = r["file_path"].(string)
		if !strings.Contains(request("GET", "sessions/chat", ""), path) {
			t.Fatal("detail missing SSE path")
		}
	}
	write(0)
	first := id
	write(1)
	write(2)
	withdrawn := path
	stored, err := srv.storedSession(ctx, "owner", "chat")
	if err != nil {
		t.Fatal(err)
	}
	var cut string
	for ev := range stored.Events().All() {
		if ev.Author == "user" && ev.Content != nil {
			cut = ev.ID
		}
	}
	if cut == "" || strings.Contains(request("POST", "sessions/chat/rollback", fmt.Sprintf(`{"eventId":%q}`, cut)), withdrawn) {
		t.Fatal("withdrawn version still projected")
	}
	if r := toolRun("read_artifact", map[string]any{"id": id}); r["content"] != "body-1" {
		t.Fatalf("post rollback latest: %v", r)
	}
	if r := toolRun("read_artifact", map[string]any{"id": id, "revision": 0}); r["content"] != "body-0" || r["revision"] != float64(0) {
		t.Fatalf("explicit zero: %v", r)
	}
	// A withdrawn version is still physically present, but not visible by ID.
	snapshot, err := srv.storedSession(ctx, "owner", "chat")
	if err != nil {
		t.Fatal(err)
	}
	if got := plans.Files("tuka", "owner", "chat", false).Catalog(snapshot); len(got) != 2 || got[0].Revision != 0 || got[1].Revision != 1 {
		t.Fatal("rollback failed to scope reads")
	}
	write(3)
	id = ""
	write(0)
	if id == first {
		t.Fatal("second document reused ID")
	}
	if r := toolRun("read_artifact", nil); r["artifact_id"] != id || r["revision"] != float64(0) {
		t.Fatalf("default latest: %v", r)
	}
	if err = os.Remove(path + ".json"); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(request("GET", "sessions/chat", ""), path) {
		t.Fatal("sidecar recovery failed")
	}
	if _, err := os.Stat(path + ".json"); err != nil {
		t.Fatal(err)
	}
	sid = "import"
	imported := toolRun("write_artifact", map[string]any{"title": "imported", "content": "import", "source_path": path})
	if imported["revision"] != float64(0) || imported["source"] == nil || imported["artifact_id"] == id {
		t.Fatalf("source import: %v", imported)
	}
	srv.cfg.Headless = true
	for _, sid := range []string{"chat", "import"} {
		detail := request("GET", "sessions/"+sid, "")
		if strings.Contains(detail, dir) || strings.Contains(detail, "file_path") || strings.Contains(detail, "source_path") || strings.Contains(detail, `"revision":2`) {
			t.Fatal("headless leaked a path or withdrawn version")
		}
	}
}
