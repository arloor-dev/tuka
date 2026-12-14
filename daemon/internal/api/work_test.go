package api

import (
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/work"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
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
	run, err := runner.New(runner.Config{AppName: "tuke", Agent: ag, SessionService: svc})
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
		if _, err := svc.Create(ctx, &session.CreateRequest{AppName: "tuke", UserID: "owner", SessionID: source, State: state}); err != nil {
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
			stored, err := svc.Get(ctx, &session.GetRequest{AppName: "tuke", UserID: "owner", SessionID: source})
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
	if _, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "tuke", UserID: "owner", SessionID: "task"}); err != nil {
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
