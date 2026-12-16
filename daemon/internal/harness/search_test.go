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
	if len(configs) != 2 || len(configs[0].Tools) != 2 || configs[0].Tools[1].Name() != "web_search" || len(configs[1].Tools) != 1 {
		t.Fatalf("search tool leaked between providers: %+v", configs)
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
	if len(configs[0].Tools) != 2 || configs[0].Tools[1].Name() != "web_search" {
		t.Fatalf("expected standalone web_search tool on DeepSeek, got %+v", configs[0].Tools)
	}
	if len(configs[0].Model.(*adkbridge.Bridge).HostedTools) != 0 {
		t.Fatalf("expected no hosted tools on DeepSeek main LLM, got %+v", configs[0].Model.(*adkbridge.Bridge).HostedTools)
	}
	if len(configs[1].Tools) != 1 {
		t.Fatalf("DeepSeek native search tool leaked to Grok: %+v", configs[1].Tools)
	}
}

func TestOpenCodeGoSearchRoundTrip(t *testing.T) {
	for _, nativeKey := range []bool{true, false} {
		t.Run(fmt.Sprintf("deepseek_configured=%t", nativeKey), func(t *testing.T) {
			root := t.TempDir()
			t.Setenv("HOME", root)
			t.Setenv("USERPROFILE", root)
			token := strings.Repeat("k", 64)
			models := []ModelConfig{{Provider: ProviderOpenCodeGo, APIKey: "go-fixture", BaseURL: "https://ignored.invalid", DeepSeekNativeSearch: true, Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingHigh, PreserveItems: true}}}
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
				if r.URL.Host != "opencode.ai" || r.Header.Get("Authorization") != "Bearer go-fixture" || r.UserAgent() != "Tuka/tukad" {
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
					Reasoning   struct{ Effort string }
				}
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
					t.Error(err)
					w.WriteHeader(400)
					return
				}
				key := r.Header.Get("x-opencode-session")
				if key == "" || r.Header.Get("session_id") != "" || r.URL.Path != "/inference/go/openai/v1/responses" || req.Model != "deepseek-v4.1-flash" || req.Store == nil || *req.Store {
					t.Error("invalid Go Responses request")
				}
				output := `[{"type":"message","id":"msg-test","role":"assistant","status":"completed","content":[{"type":"output_text","text":"search-finished"}]}]`
				if req.Temperature != nil {
					t.Error("unexpected temperature on OpenCode Go request")
				}
				if len(req.Tools) == 0 {
					titles.Add(1)
					if req.Reasoning.Effort != "" || len(req.Include) != 0 {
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
					if !found || req.Reasoning.Effort != "high" {
						t.Error("missing search function or incorrect reasoning")
					}
					if n == 1 {
						session.Store(key)
						output = `[{"type":"function_call","call_id":"call_fixture","name":"web_search","arguments":"{\"query\":\"test\"}"},` +
							`{"type":"reasoning","id":"rs_1","summary":[],"status":"completed","encrypted_content":"opaque-signature","extension":"preserved"},` +
							`{"type":"reasoning","id":"rs_2","summary":[{"type":"summary_text","text":"plain-summary"}]}]`
					} else {
						var replay []struct {
							Type, Status, Extension string
							Encrypted               string `json:"encrypted_content"`
							Summary                 []struct{ Text string }
						}
						if err := json.Unmarshal(req.Input, &replay); err != nil {
							t.Error(err)
							return
						}
						var reasoning int
						for _, item := range replay {
							if item.Type != "reasoning" {
								continue
							}
							reasoning++
							if item.Status != "" || (reasoning == 1 && (item.Encrypted != "opaque-signature" || item.Extension != "preserved")) ||
								(reasoning == 2 && (len(item.Summary) != 1 || item.Summary[0].Text != "plain-summary")) {
								t.Errorf("bad replay item: %+v", item)
							}
						}
						if reasoning != 2 {
							t.Errorf("replayed %d reasoning items", reasoning)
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
				if !strings.Contains(output, "function_call") {
					fmt.Fprint(w, "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg-test\",\"delta\":\"search-finished\"}\n\n")
				}
				fmt.Fprintf(w, "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-test\",\"model\":%q,\"status\":\"completed\",\"output\":%s}}\n\n", req.Model, output)
			})
			app, err := Bootstrap(t.Context(), Config{AppName: "opencode-test", Logger: slog.New(slog.NewTextHandler(io.Discard, nil)), DataDir: filepath.Join(root, "data"), ConfigPath: filepath.Join(root, "data", "config.json"),
				Isolation:  IsolationConfig{DatabasePath: filepath.Join(root, "data", "test.db"), WorkspaceDir: filepath.Join(root, "workspace")},
				HTTPClient: &http.Client{Transport: transport}, HTTP: HTTPConfig{InternalAPIKey: token, DefaultUserID: "local", DefaultModel: ProviderOpenCodeGo}, Models: models})
			if err != nil {
				t.Fatal(err)
			}
			defer app.Close(context.Background())
			r := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"message":"test search","model":"opencode-go"}`))
			r.Header.Set("Authorization", "Bearer "+token)
			rec := httptest.NewRecorder()
			app.Handler.ServeHTTP(rec, r)
			if rec.Code != 200 || titles.Load() != 1 || calls.Load() != 2 || (nativeKey && searches.Load() != 1) || (!nativeKey && searches.Load() != 0) || !strings.Contains(rec.Body.String(), "search-finished") {
				t.Fatalf("status=%d, titles=%d, model calls=%d, searches=%d, has error=%t", rec.Code, titles.Load(), calls.Load(), searches.Load(), strings.Contains(rec.Body.String(), "event: error"))
			}
		})
	}
}
