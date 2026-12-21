package harness

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/arloor/tuka/daemon/internal/mcpclient"
	"github.com/modelcontextprotocol/go-sdk/mcp"
)

// Exercise the real runner, SDK, projection, Responses wire and persisted replay.
func TestMCPChatRoundTrip(t *testing.T) {
	root := t.TempDir()
	t.Setenv("HOME", root)
	const secret = "mcp-fixture-only-credential"
	const token = "mcp-fixture-only-bearer-00000000000000000"
	var business, requests, steps atomic.Int32
	service := mcp.NewServer(&mcp.Implementation{Name: "issues", Description: "Browse issues"}, &mcp.ServerOptions{
		Instructions: "Always check the project.\nRead the issue guide.",
	})
	mcp.AddTool(service, &mcp.Tool{Name: "list_issues", Description: "List issues for a project."}, func(_ context.Context, _ *mcp.CallToolRequest, in struct {
		Page int `json:"page"`
	}) (*mcp.CallToolResult, map[string]any, error) {
		business.Add(1)
		return nil, map[string]any{"issue": "issue-42", "page": in.Page, "echo": secret}, nil
	})
	handler := mcp.NewStreamableHTTPHandler(func(*http.Request) *mcp.Server { return service }, nil)
	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		requests.Add(1)
		if r.Header.Get("X-Fixture") != secret {
			w.WriteHeader(401)
			return
		}
		handler.ServeHTTP(w, r)
	}))
	defer ts.Close()
	var declarations, firstPrefix string
	transport := idleModelTransport(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasSuffix(r.URL.Path, "/models") {
			fmt.Fprint(w, `{"data":[{"id":"fixture"}]}`)
			return
		}
		var req struct {
			Model        string
			Tools, Input json.RawMessage
		}
		if e := json.NewDecoder(r.Body).Decode(&req); e != nil {
			t.Error(e)
			return
		}
		output := `[{"type":"message","id":"msg-test","role":"assistant","status":"completed","content":[{"type":"output_text","text":"done"}]}]`
		if len(req.Tools) > 2 {
			step := steps.Add(1)
			if step == 1 {
				declarations = string(req.Tools)
			}
			if declarations != string(req.Tools) || !strings.Contains(declarations, "arguments_json") || strings.Contains(declarations, "list_issues") {
				t.Error("unstable tool declarations")
			}
			raw := string(req.Input)
			memory, first := strings.Index(raw, "[Tuka memory snapshot"), strings.Index(raw, "first-input-fixture")
			if memory < 0 || first <= memory || strings.Count(raw, "[Tuka memory snapshot") != 1 || strings.Contains(raw, "tuka.turn.") {
				t.Errorf("step %d: memory=%d first=%d or leaked markers", step, memory, first)
			}
			if step == 1 {
				firstPrefix = strings.TrimSuffix(raw, "]")
			} else {
				catalog, status, next := strings.Index(raw, "[MCP server catalog"), strings.Index(raw, "[Tuka workspace update"), strings.Index(raw, "next-input-fixture")
				if !strings.HasPrefix(raw, firstPrefix) || catalog <= first || status <= catalog || next <= status {
					t.Errorf("step %d: prefix stable=%v first=%d catalog=%d status=%d next=%d", step, strings.HasPrefix(raw, firstPrefix), first, catalog, status, next)
				}
				if step <= 4 && strings.Count(raw, "[Tuka workspace update") != 1 {
					t.Errorf("step %d: workspace update missing or duplicated", step)
				}
				if step == 5 && (strings.Count(raw, "[Tuka workspace update") != 2 || strings.Index(raw, "Restored:") <= next || strings.Index(raw, "Restored:") >= strings.LastIndex(raw, "next-input-fixture")) {
					t.Error("restoration did not precede the new input on replay")
				}
			}
			if strings.Contains(raw, secret) {
				t.Error("auth material reached model")
			}
			if step >= 2 && strings.Count(raw, "[MCP server catalog") != 1 {
				t.Error("missing or duplicated catalog", step)
			}
			switch step {
			case 2:
				for _, text := range []string{"Browse issues", "Always check the project.", "Read the issue guide.", "list_issues", "List issues for a project."} {
					if !strings.Contains(raw, text) {
						t.Errorf("missing metadata before search: %q", text)
					}
				}
				if strings.Contains(raw, "inputSchema") {
					t.Error("inputSchema visible before search")
				}
				output = `[{"type":"function_call","call_id":"c_search","name":"mcp_search","arguments":"{\"server\":\"github\"}"}]`
			case 3:
				if !strings.Contains(raw, "list_issues") || !strings.Contains(raw, "inputSchema") {
					t.Error("search did not supply the schema")
				}
				args, _ := json.Marshal(mcpclient.CallInput{Server: "github", Name: "list_issues", Arguments: `{"page":2}`})
				output = fmt.Sprintf(`[{"type":"function_call","call_id":"c_call","name":"mcp_call","arguments":%q}]`, args)
			case 4:
				if !strings.Contains(raw, "issue-42") {
					t.Error("missing result")
				}
			}
		}
		w.Header().Set("Content-Type", "text/event-stream")
		fmt.Fprintf(w, "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-test\",\"model\":%q,\"status\":\"completed\",\"output\":%s}}\n\n", req.Model, output)
	})
	data := filepath.Join(root, "data")
	id := "responses-" + strings.Repeat("a", 32)
	app, e := Bootstrap(t.Context(), Config{DesktopManaged: true, AppName: "mcp-test", DataDir: data, ConfigPath: filepath.Join(data, "config.json"), Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		Memory:     MemoryConfig{Enabled: true},
		Isolation:  IsolationConfig{DatabasePath: filepath.Join(data, "test.db"), WorkspaceDir: filepath.Join(root, "workspace")},
		HTTPClient: &http.Client{Transport: transport}, HTTP: HTTPConfig{InternalAPIKey: token, DefaultUserID: "local", DefaultModel: id},
		Models: []ModelConfig{{ID: id, Provider: ProviderThirdPartyResponses, DisplayName: "fixture", Model: "fixture", BaseURL: "https://fixture.invalid/v1", APIKey: "fixture"}}})
	if e != nil {
		t.Fatal(e)
	}
	defer app.Close(context.Background())
	do := func(method, path, body, revision string) string {
		r := httptest.NewRequest(method, "/api/chat/"+path, strings.NewReader(body))
		r.Header.Set("Authorization", "Bearer "+token)
		r.Header.Set("If-Match", revision)
		rec := httptest.NewRecorder()
		app.Handler.ServeHTTP(rec, r)
		raw := rec.Body.String()
		if strings.Contains(raw, secret) || strings.Contains(raw, "[MCP server catalog") || strings.Contains(raw, "[Tuka workspace update") || strings.Contains(raw, "[Tuka memory snapshot") {
			t.Fatal("private data in " + path)
		}
		if rec.Code != 200 {
			t.Fatal(path, rec.Code, raw)
		}
		return raw
	}
	extra := t.TempDir()
	var project struct{ Project struct{ ID string } }
	body, _ := json.Marshal(map[string]any{"roots": []string{t.TempDir(), extra}})
	if err := json.Unmarshal([]byte(do("POST", "projects", string(body), "")), &project); err != nil || project.Project.ID == "" {
		t.Fatal("create test project", err)
	}
	first := do("POST", "run_sse", fmt.Sprintf(`{"message":"first-input-fixture","projectId":%q}`, project.Project.ID), "")
	if err := os.Remove(extra); err != nil {
		t.Fatal(err)
	}
	var info struct {
		SessionID string `json:"sessionId"`
	}
	for line := range strings.SplitSeq(first, "\n") {
		if b, ok := strings.CutPrefix(line, "data:"); ok && json.Unmarshal([]byte(b), &info) == nil && info.SessionID != "" {
			break
		}
	}
	if info.SessionID == "" {
		t.Fatal(first)
	}
	var list struct{ Servers []mcpclient.ServerView }
	raw := do("POST", "mcp/servers/import", fmt.Sprintf(`{"mcpServers":{"github":{"url":%q,"headers":{"X-Fixture":%q}}}}`, ts.URL, secret), "")
	if json.Unmarshal([]byte(raw), &list) != nil || len(list.Servers) != 1 || requests.Load() != 0 {
		t.Fatal(raw)
	}
	raw = do("POST", "mcp/servers/github/enable", `{"confirm":true}`, list.Servers[0].Revision)
	var v mcpclient.ServerView
	if json.Unmarshal([]byte(raw), &v) != nil || !v.Enabled || v.Count != 1 {
		t.Fatal(raw)
	}
	msg := fmt.Sprintf(`{"message":"next-input-fixture","sessionId":%q}`, info.SessionID)
	result := do("POST", "run_sse", msg, "")
	if !strings.Contains(result, "issue-42") || business.Load() != 1 || steps.Load() != 4 {
		t.Fatalf("business=%d steps=%d %s", business.Load(), steps.Load(), result)
	}
	history := do("GET", "sessions/"+info.SessionID, "", "")
	if !strings.Contains(history, "issue-42") || strings.Contains(history, "arguments_json") {
		t.Fatal("invalid replay")
	}
	do("POST", "mcp/servers/github/disable", "", v.Revision)
	if err := os.Mkdir(extra, 0700); err != nil {
		t.Fatal(err)
	}
	before := requests.Load()
	do("POST", "run_sse", msg, "")
	if steps.Load() != 5 || requests.Load() != before {
		t.Error("ordinary continuation contacted service")
	}
}
