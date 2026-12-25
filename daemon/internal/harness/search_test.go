package harness

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"google.golang.org/adk/v2/agent"
)

func TestBootstrapSearchToolsAreProviderIsolated(t *testing.T) {
	root := t.TempDir()
	var configs []agentapp.Config
	app, err := Bootstrap(context.Background(), Config{
		AppName: "search-test", Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		Isolation: IsolationConfig{DatabasePath: filepath.Join(root, "sessions", "test.db"), WorkspaceDir: filepath.Join(root, "workspace")},
		HTTP:      HTTPConfig{InternalAPIKey: strings.Repeat("k", 32)},
		Models: []ModelConfig{
			{ID: "borrower", Provider: ProviderGrok, APIKey: "fixture", Model: "grok-4.6", WebSearchModel: "grok"},
			{ID: "grok", Provider: ProviderGrok, APIKey: "fixture", Model: "grok-4.6", HostedTools: []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}}},
		},
		Tools: ToolsConfig{CurrentTime: true},
		NewAgent: func(cfg agentapp.Config) (agent.Agent, error) {
			configs = append(configs, cfg)
			return agentapp.New(cfg)
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer app.Close(context.Background())
	if len(configs) != 2 || len(configs[0].Tools) != 7 || configs[0].Tools[6].Name() != "web_search" || len(configs[1].Tools) != 6 {
		t.Fatalf("search tool leaked between providers: %+v", configs)
	}
	for _, cfg := range configs {
		if cfg.Tools[1].Name() != "await_task" || cfg.Tools[2].Name() != "task_output" || cfg.Tools[3].Name() != "cancel_task" || cfg.Tools[4].Name() != "mcp_search" || cfg.Tools[5].Name() != "mcp_call" {
			t.Fatal("MCP declarations must be shared in fixed order")
		}
	}
	if len(configs[0].Model.(*adkbridge.Bridge).HostedTools) != 0 {
		t.Fatal("local search changed borrower hosted tools")
	}
	if got := configs[1].Model.(*adkbridge.Bridge).HostedTools; len(got) != 1 || got[0].Type != tukamodel.HostedToolWebSearch {
		t.Fatalf("expected provider hosted tools preserved on main LLM, got %+v", got)
	}
}

func TestBootstrapDeepSeekNativeSearchUsesStandaloneToolNotHostedTool(t *testing.T) {
	root := t.TempDir()
	var configs []agentapp.Config
	app, err := Bootstrap(context.Background(), Config{
		AppName: "ds-native-search-test", Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		Isolation: IsolationConfig{DatabasePath: filepath.Join(root, "sessions", "test.db"), WorkspaceDir: filepath.Join(root, "workspace")},
		HTTP:      HTTPConfig{InternalAPIKey: strings.Repeat("k", 32)},
		Models: []ModelConfig{
			{ID: ProviderDeepSeek, Provider: ProviderDeepSeek, APIKey: "sk-ds-fixture", BaseURL: "https://api.deepseek.com", DeepSeekNativeSearch: true},
			{ID: ProviderGrok, Provider: ProviderGrok, APIKey: "fixture", Model: "grok-4.6", HostedTools: []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}}},
		},
		Tools: ToolsConfig{CurrentTime: true},
		NewAgent: func(cfg agentapp.Config) (agent.Agent, error) {
			configs = append(configs, cfg)
			return agentapp.New(cfg)
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer app.Close(context.Background())
	if len(configs) != 2 {
		t.Fatalf("configs = %d, want 2", len(configs))
	}
	if len(configs[0].Tools) != 7 || configs[0].Tools[6].Name() != "web_search" {
		t.Fatalf("expected standalone web_search tool on DeepSeek, got %+v", configs[0].Tools)
	}
	if len(configs[0].Model.(*adkbridge.Bridge).HostedTools) != 0 {
		t.Fatalf("expected no hosted tools on DeepSeek main LLM, got %+v", configs[0].Model.(*adkbridge.Bridge).HostedTools)
	}
	if len(configs[1].Tools) != 6 {
		t.Fatalf("DeepSeek native search tool leaked to Grok: %+v", configs[1].Tools)
	}
}

func TestOpenCodeGoSearchRoundTrip(t *testing.T) {
	for _, third := range []bool{false, true} {
		for _, nativeKey := range []bool{true, false} {
			t.Run(fmt.Sprintf("third=%t/deepseek_configured=%t", third, nativeKey), func(t *testing.T) {
				root := t.TempDir()
				t.Setenv("HOME", root)
				t.Setenv("USERPROFILE", root)
				token := strings.Repeat("k", 64)
				models := []ModelConfig{{Provider: ProviderOpenCodeGo, APIKey: "go-fixture", BaseURL: "https://ignored.invalid", DeepSeekNativeSearch: true, Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingHigh, PreserveItems: true, Summary: true}}}
				id := ProviderOpenCodeGo
				if third {
					id = "responses-" + strings.Repeat("a", 32)
					models[0] = ModelConfig{ID: id, Provider: ProviderThirdPartyResponses, DisplayName: "test", Model: "deepseek-v4.1-flash", BaseURL: "https://fixture.invalid/v1", APIKey: "go-fixture", DeepSeekNativeSearch: true, Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingHigh, PreserveItems: true, Summary: true}}
				}
				if nativeKey {
					models = append(models, ModelConfig{Provider: ProviderDeepSeek, APIKey: "ds-fixture", BaseURL: "https://search.test/custom", WebSearchModel: ProviderGrok})
				}
				var calls, searches, titles atomic.Int32
				var session atomic.Value
				transport := idleModelTransport(func(w http.ResponseWriter, r *http.Request) {
					if r.URL.String() == "https://search.test/custom/v1/tools/search" {
						searches.Add(1)
						w.Header().Set("Content-Type", "application/json")
						if !nativeKey || r.Header.Get("Authorization") != "Bearer ds-fixture" || r.Header.Get("x-opencode-session") != "" {
							t.Error("wrong search credentials or routing header")
						}
						fmt.Fprint(w, `{"results":[{"title":"fixture-result","url":"https://example.com","snippet":"ok"}]}`)
						return
					}
					if third && (r.URL.Host != "fixture.invalid" || r.Header.Get("Authorization") != "Bearer go-fixture" || r.Header.Get("x-opencode-session") != "") {
						t.Error("wrong third party credentials")
					}
					if third && r.URL.Path == "/v1/models" {
						fmt.Fprint(w, `{"data":[{"id":"deepseek-v4.1-flash","reasoning_efforts":["high"]}]}`)
						return
					}
					if !third && (r.URL.Host != "opencode.ai" || r.Header.Get("Authorization") != "Bearer go-fixture" || r.UserAgent() != "Tuka/tukad") {
						t.Error("wrong gateway or credentials")
					}
					if r.URL.Path == "/inference/go/v1/models" {
						fmt.Fprint(w, `{"data":[{"id":"deepseek-v4.1-flash","type":"chat","go":{"monthly_usage":{"go":100}},"capabilities":{"tools":{"supported":true},"reasoning":{"effort":["low","high","max"]}},"limit":{"context":1000000}}]}`)
						return
					}
					var req struct {
						Model       string
						Tools       []struct{ Type, Name string }
						Input       json.RawMessage
						Store       *bool
						Include     []string
						Temperature *float64
						Reasoning   struct{ Effort, Summary string }
					}
					if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
						t.Error(err)
						w.WriteHeader(400)
						return
					}
					key := r.Header.Get("x-opencode-session")
					if (!third && (key == "" || r.URL.Path != "/inference/go/openai/v1/responses")) || (third && (key != "" || r.URL.Path != "/v1/responses")) || r.Header.Get("session_id") != "" || req.Model != "deepseek-v4.1-flash" || req.Store == nil || *req.Store {
						t.Error("invalid Go Responses request")
					}
					output := `[{"type":"message","id":"msg-test","role":"assistant","status":"completed","content":[{"type":"output_text","text":"search-finished"}]}]`
					if req.Temperature != nil {
						t.Error("unexpected temperature on OpenCode Go request")
					}
					if len(req.Tools) == 0 {
						titles.Add(1)
						if req.Reasoning.Effort != "" || req.Reasoning.Summary != "" || len(req.Include) != 0 {
							t.Error("title requested reasoning parameters")
						}
					} else {
						if len(req.Include) != 1 || req.Include[0] != "reasoning.encrypted_content" {
							t.Errorf("missing encrypted reasoning opt-in: %v", req.Include)
						}
						n := calls.Add(1)
						found := false
						for _, tool := range req.Tools {
							if tool.Type != "function" {
								t.Error("unexpected hosted tool")
							}
							if tool.Name == "web_search" {
								found = true
							}
						}
						if !found || req.Reasoning.Effort != "high" || req.Reasoning.Summary != "auto" {
							t.Error("missing search function or incorrect reasoning")
						}
						if n == 1 {
							session.Store(key)
							output = `[{"type":"reasoning","id":"rs_1","summary":[],"status":"completed","encrypted_content":"opaque-signature","extension":"preserved"},` +
								`{"type":"message","id":"msg_step","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"checking"}]},` +
								`{"type":"reasoning","id":"rs_2","summary":[{"type":"summary_text","text":"plain-summary"}]},` +
								`{"type":"reasoning","id":"rs_3","content":[{"type":"reasoning_text","text":"private-reasoning"}]},` +
								`{"type":"function_call","call_id":"call_fixture","name":"web_search","arguments":"{\"query\":\"test\"}","extra_content":{"google":{"thought_signature":"call-signature"}}}]`
						} else {
							var replay []struct {
								Type, Status, Extension, Phase string
								Encrypted                      string `json:"encrypted_content"`
								Summary, Content               []struct{ Text string }
								CallID                         string `json:"call_id"`
								Extra                          struct {
									Google struct {
										Signature string `json:"thought_signature"`
									}
								} `json:"extra_content"`
							}
							if err := json.Unmarshal(req.Input, &replay); err != nil {
								t.Error(err)
								return
							}
							for len(replay) > 0 && replay[0].Type != "reasoning" {
								replay = replay[1:]
							}
							if len(replay) < 6 || replay[0].Status != "" || replay[0].Encrypted != "opaque-signature" || replay[0].Extension != "preserved" ||
								replay[1].Type != "message" || replay[1].Phase != "commentary" || len(replay[1].Content) != 1 || replay[1].Content[0].Text != "checking" ||
								replay[2].Type != "reasoning" || len(replay[2].Summary) != 1 || replay[2].Summary[0].Text != "plain-summary" ||
								replay[3].Type != "reasoning" || len(replay[3].Content) != 1 || replay[3].Content[0].Text != "private-reasoning" ||
								replay[4].Type != "function_call" || replay[4].CallID != "call_fixture" || replay[4].Extra.Google.Signature != "call-signature" ||
								replay[5].Type != "function_call_output" || replay[5].CallID != "call_fixture" {
								t.Errorf("incomplete or reordered gateway replay: %+v", replay)
							}
							if session.Load() != key {
								t.Error("session routing changed during tool replay")
							}
							if nativeKey && !strings.Contains(string(req.Input), "fixture-result") {
								t.Error("missing native search result")
							}
							if !nativeKey && !strings.Contains(string(req.Input), "联网搜索未配置") {
								t.Error("missing configuration error")
							}
						}
					}
					w.Header().Set("Content-Type", "text/event-stream")
					if strings.Contains(output, "function_call") {
						fmt.Fprint(w, "data: "+`{"type":"response.reasoning_text.delta","item_id":"rs_1","output_index":0,"delta":"live-thinking"}`+"\n\n")
					} else {
						fmt.Fprint(w, "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg-test\",\"delta\":\"search-finished\"}\n\n")
					}
					fmt.Fprintf(w, "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-test\",\"model\":%q,\"status\":\"completed\",\"output\":%s}}\n\n", req.Model, output)
				})
				app, err := Bootstrap(t.Context(), Config{AppName: "opencode-test", Logger: slog.New(slog.NewTextHandler(io.Discard, nil)), DataDir: filepath.Join(root, "data"), ConfigPath: filepath.Join(root, "data", "config.json"),
					Isolation:  IsolationConfig{DatabasePath: filepath.Join(root, "data", "test.db"), WorkspaceDir: filepath.Join(root, "workspace")},
					HTTPClient: &http.Client{Transport: transport}, HTTP: HTTPConfig{InternalAPIKey: token, DefaultUserID: "local", DefaultModel: id}, Models: models})
				if err != nil {
					t.Fatal(err)
				}
				defer app.Close(context.Background())
				r := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"message":"test search","model":"`+id+`"}`))
				r.Header.Set("Authorization", "Bearer "+token)
				rec := httptest.NewRecorder()
				app.Handler.ServeHTTP(rec, r)
				var sessionInfo struct {
					SessionID string `json:"sessionId"`
				}
				for line := range strings.SplitSeq(rec.Body.String(), "\n") {
					if data, ok := strings.CutPrefix(line, "data:"); ok && json.Unmarshal([]byte(data), &sessionInfo) == nil && sessionInfo.SessionID != "" {
						break
					}
				}
				if sessionInfo.SessionID == "" {
					t.Fatal("missing session event")
				}
				detail := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/"+sessionInfo.SessionID, nil)
				detail.Header.Set("Authorization", "Bearer "+token)
				history := httptest.NewRecorder()
				app.Handler.ServeHTTP(history, detail)
				for source, body := range map[string]string{"live": rec.Body.String(), "history": history.Body.String()} {
					for _, private := range []string{"opaque-signature", "private-reasoning", "call-signature"} {
						if strings.Contains(body, private) {
							t.Errorf("%s leaked continuation data: %s", source, private)
						}
					}
					for _, visible := range []string{"live-thinking", "plain-summary"} {
						if !strings.Contains(body, visible) || !strings.Contains(body, `"type":"thinking"`) {
							t.Errorf("%s missing thinking: %s", source, visible)
						}
						if source == "history" && strings.Count(body, visible) != 1 {
							t.Errorf("expected one historical copy of %s", visible)
						}
					}
				}
				if rec.Code != 200 || titles.Load() != 1 || calls.Load() != 2 || (nativeKey && searches.Load() != 1) || (!nativeKey && searches.Load() != 0) || !strings.Contains(rec.Body.String(), "search-finished") {
					t.Fatalf("status=%d, titles=%d, model calls=%d, searches=%d, has error=%t", rec.Code, titles.Load(), calls.Load(), searches.Load(), strings.Contains(rec.Body.String(), "event: error"))
				}
			})
		}
	}
}
