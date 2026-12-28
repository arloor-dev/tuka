package harness

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/deepseek"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/model/provider/grok"
	"github.com/arloor/tuka/daemon/internal/model/provider/openaichat"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// Exercise complete turns through the public runner, bridge and actual HTTPS
// serializers. A transport-only test would miss losing the signed part between
// the model event, ordered tool batch, persistence and the second request.
func TestHarnessWireRoundTrip(t *testing.T) {
	for _, kind := range []string{"responses", "oauth", "compatible", "chat", "deepseek", "grok", "developer", "vertex"} {
		t.Run(kind, func(t *testing.T) {
			var requests, executions atomic.Int32
			type observation struct {
				Path          string
				Body          string
				HeaderMatches bool
			}
			captured := make(chan observation, 2)
			server := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				n := requests.Add(1)
				if n > 2 || r.Method != http.MethodPost {
					t.Error("unexpected provider request")
					w.WriteHeader(http.StatusBadRequest)
					return
				}
				var body map[string]any
				decoder := json.NewDecoder(r.Body)
				decoder.UseNumber()
				if err := decoder.Decode(&body); err != nil {
					t.Error(err)
					http.Error(w, "invalid", 400)
					return
				}
				raw, _ := json.Marshal(body)
				text := string(raw)
				if !strings.Contains(text, "fixture_lookup") || !strings.Contains(text, "fixture_input") || !strings.Contains(text, "fixture_system") {
					t.Error("missing stable tool or prefix")
				}
				header := r.Header.Get("session_id")
				key, _ := body["prompt_cache_key"].(string)
				if kind == "oauth" {
					if _, present := body["instructions"]; present || header == "" || key != header || !strings.Contains(text, `"role":"developer"`) {
						t.Error("misplaced OAuth prefix or routing key")
					}
				} else if header != "" {
					t.Error("unexpected OAuth-specific routing header")
				}
				if n == 2 {
					left, right := strings.Index(text, "receipt-A"), strings.Index(text, "receipt-B")
					if left < 0 || right < left || strings.Count(text, "receipt-") != 2 || executions.Load() != 2 {
						t.Error("missing, repeated or reordered receipts")
					}
					switch kind {
					case "developer", "vertex":
						var wire struct {
							Contents []*genai.Content `json:"contents"`
						}
						if json.Unmarshal(raw, &wire) != nil || len(wire.Contents) < 3 {
							t.Error("missing native history")
							break
						}
						p := wire.Contents[len(wire.Contents)-2].Parts
						if len(p) != 3 || p[0].Text != "" || string(p[0].ThoughtSignature) != "empty" || p[1].FunctionCall == nil || string(p[1].ThoughtSignature) != "first" || p[2].FunctionCall == nil || len(p[2].ThoughtSignature) != 0 {
							t.Error("moved or lost native signature")
						}
					case "grok":
						if !strings.Contains(text, "opaque-test") {
							t.Error("missing encrypted reasoning")
						}
						for _, v := range body["input"].([]any) {
							item, _ := v.(map[string]any)
							if item["type"] == "reasoning" {
								if _, present := item["status"]; present {
									t.Error("replayed output-only reasoning status")
								}
							}
						}
					case "deepseek":
						if !strings.Contains(text, "plain-test") {
							t.Error("missing provider reasoning")
						}
					}
				}
				captured <- observation{Path: r.URL.Path, Body: fmt.Sprintf("%x", sha256.Sum256(raw)), HeaderMatches: header != "" && header == key}
				w.Header().Set("Content-Type", "text/event-stream")
				switch kind {
				case "developer", "vertex":
					parts := `{"text":"done"}`
					if n == 1 {
						parts = `{"text":"","thoughtSignature":"ZW1wdHk="},{"functionCall":{"id":"id_a","name":"fixture_lookup","args":{"value":"A"}},"thoughtSignature":"Zmlyc3Q="},{"functionCall":{"id":"id_b","name":"fixture_lookup","args":{"value":"B"}}}`
					}
					fmt.Fprintf(w, `data: {"candidates":[{"index":0,"content":{"role":"model","parts":[%s]},"finishReason":"STOP"}]}`+"\n\n", parts)
				case "chat":
					if n == 1 {
						fmt.Fprint(w, `data: {"id":"r1","choices":[{"delta":{"role":"assistant","tool_calls":[{"index":0,"type":"function","id":"id_a","function":{"name":"fixture_lookup","arguments":"{\"value\":\"A\"}"}},{"index":1,"type":"function","id":"id_b","function":{"name":"fixture_lookup","arguments":"{\"value\":\"B\"}"}}]}}]}

data: {"id":"r1","choices":[{"delta":{},"finish_reason":"tool_calls"}]}

`)
					} else {
						fmt.Fprint(w, `data: {"id":"r2","choices":[{"delta":{"role":"assistant","content":"done"},"finish_reason":"stop"}]}

`)
					}
					fmt.Fprint(w, "data: [DONE]\n\n")
				default:
					output := `{"type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"done"}]}`
					if n == 1 {
						output = `{"type":"function_call","id":"fc_a","call_id":"id_a","name":"fixture_lookup","arguments":"{\"value\":\"A\"}"},{"type":"function_call","id":"fc_b","call_id":"id_b","name":"fixture_lookup","arguments":"{\"value\":\"B\"}"}`
						if kind == "deepseek" {
							output = `{"type":"reasoning","id":"rs_1","summary":[],"content":[{"type":"reasoning_text","text":"plain-test"}]},` + output
						}
						if kind == "grok" {
							output = `{"type":"reasoning","status":"completed","summary":[],"encrypted_content":"opaque-test"},` + output
						}
					}
					if n == 2 {
						fmt.Fprint(w, `data: {"type":"response.output_text.delta","item_id":"msg","output_index":0,"content_index":0,"delta":"done"}

`)
					}
					fmt.Fprintf(w, `data: {"type":"response.completed","response":{"id":"r%d","status":"completed","output":[%s]}}`+"\n\n", n, output)
				}
			}))
			defer server.Close()
			key := func(context.Context) (string, error) { return "offline-fake", nil }
			var backend model.LLMBackend
			var err error
			name, base, client := openairesponses.DefaultModel, server.URL+"/v1", server.Client()
			client.Timeout = 5 * time.Second
			switch kind {
			case "developer", "vertex":
				name = gemini.DefaultModel
				backend, err = gemini.New(gemini.Config{UseDeveloperAPI: kind == "developer", BaseURL: server.URL, APIKey: key, HTTPClient: client})
			case "chat":
				name = "fixture"
				backend, err = openaichat.New(openaichat.Config{BaseURL: base, APIKey: key, ID: "fixture", HTTPClient: client})
			case "grok":
				name = grok.DefaultModel
				backend, err = grok.New(grok.Config{BaseURL: base, APIKey: key, HTTPClient: client})
			case "deepseek":
				name = deepseek.DefaultModel
				backend, err = deepseek.New(deepseek.Config{BaseURL: base, APIKey: key, HTTPClient: client})
			default:
				cfg := openairesponses.Config{BaseURL: base, APIKey: key, HTTPClient: client, Model: name}
				if kind == "oauth" {
					profile := openairesponses.OpenAIOAuthProfile()
					cfg.Profile = &profile
				}
				if kind == "compatible" {
					profile := openairesponses.ThirdPartyResponsesProfile("responses-" + strings.Repeat("a", 32))
					cfg.Profile = &profile
				}
				backend, err = openairesponses.New(cfg)
			}
			if err != nil {
				t.Fatal(err)
			}
			type input struct {
				Value string `json:"value"`
			}
			release := make(chan struct{})
			lookup, err := functiontool.New(functiontool.Config{Name: "fixture_lookup", Description: "offline fixture"}, func(ctx agent.Context, in input) (map[string]any, error) {
				executions.Add(1)
				if in.Value == "A" {
					select {
					case <-release:
					case <-ctx.Done():
						return nil, ctx.Err()
					case <-time.After(3 * time.Second):
						return nil, fmt.Errorf("parallel batch stalled")
					}
				} else if in.Value == "B" {
					close(release)
				} else {
					return nil, fmt.Errorf("wrong query")
				}
				return map[string]any{"text": "receipt-" + in.Value}, nil
			})
			if err != nil {
				t.Fatal(err)
			}
			b := &adkbridge.Bridge{Backend: backend, DefaultModel: name, Thinking: model.ThinkingRequest{PreserveItems: true}}
			root, err := agentapp.New(agentapp.Config{Name: "fixture", Instruction: "fixture_system", Model: b, Tools: []tool.Tool{lookup}, Now: func() time.Time { return time.Unix(1700000000, 0).UTC() }})
			if err != nil {
				t.Fatal(err)
			}
			run, err := runner.New(runner.Config{AppName: "offline", Agent: root, SessionService: session.InMemoryService(), AutoCreateSession: true})
			if err != nil {
				t.Fatal(err)
			}
			var order []string
			for e, err := range run.Run(t.Context(), "u", "s", genai.NewContentFromText("fixture_input", genai.RoleUser), agent.RunConfig{MaxLLMCalls: 2, StreamingMode: agent.StreamingModeSSE}) {
				if err != nil {
					t.Fatal(err)
				}
				if e.Partial || e.Content == nil {
					continue
				}
				for _, p := range e.Content.Parts {
					if p.FunctionResponse != nil {
						v, _ := p.FunctionResponse.Response["text"].(string)
						order = append(order, v)
					}
					if p.Text == "done" {
						order = append(order, "done")
					}
				}
			}
			if requests.Load() != 2 || executions.Load() != 2 || len(captured) != 2 || !slices.Equal(order, []string{"receipt-A", "receipt-B", "done"}) {
				t.Fatalf("requests=%d tools=%d results=%d", requests.Load(), executions.Load(), len(order))
			}
			payload, _ := json.Marshal(map[string]any{"profile": kind, "first": <-captured, "second": <-captured, "order": order, "tool_calls": executions.Load()})
			t.Logf("HARNESS_V1 wire %s", payload)
		})
	}
}
