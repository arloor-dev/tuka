package harness

import (
	"context"
	"encoding/json"
	"fmt"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/contextcompact"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/subagentvision"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestGeminiSubagentReplaysToolSignatures(t *testing.T) {
	for _, mode := range []struct {
		name     string
		aiStudio bool
	}{{"Vertex AI", false}, {"AI Studio", true}} {
		t.Run(mode.name, func(t *testing.T) {
			ctx := context.Background()
			const selected = "gemini-4-neon"
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if !strings.HasSuffix(r.URL.Path, "/models/"+selected+":streamGenerateContent") {
					t.Errorf("worker used wrong model: %s", r.URL.Path)
				}
				var req struct {
					Contents []*genai.Content `json:"contents"`
				}
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
					t.Errorf("decode Gemini request: %v", err)
					http.Error(w, "invalid request", http.StatusBadRequest)
					return
				}
				signedCalls := []struct {
					name      string
					signature string
				}{{"agent_browser", "first"}, {"crop_screenshot", "second"}}
				for step := 0; step < len(req.Contents)/2 && step < len(signedCalls); step++ {
					parts := req.Contents[step*2+1].Parts
					want := signedCalls[step]
					if len(parts) == 0 || parts[0].FunctionCall == nil || parts[0].FunctionCall.Name != want.name ||
						string(parts[0].ThoughtSignature) != want.signature {
						t.Errorf("step %d: missing %q signature on %s", step+1, want.signature, want.name)
						http.Error(w, "missing thought_signature", http.StatusBadRequest)
						return
					}
				}
				var parts string
				switch len(req.Contents) {
				case 1:
					parts = `{"functionCall":{"id":"shot","name":"agent_browser","args":{"args":["screenshot"]}},"thoughtSignature":"Zmlyc3Q="},{"functionCall":{"id":"snap","name":"agent_browser","args":{"args":["snapshot"]}}}`
				case 3:
					modelParts := req.Contents[1].Parts
					userParts := req.Contents[2].Parts
					if len(modelParts) != 2 || modelParts[1].FunctionCall == nil || modelParts[1].FunctionCall.ID != "snap" ||
						len(modelParts[1].ThoughtSignature) != 0 ||
						len(userParts) != 4 || userParts[0].FunctionResponse == nil || userParts[0].FunctionResponse.ID != "shot" ||
						userParts[1].FunctionResponse == nil || userParts[1].FunctionResponse.ID != "snap" || userParts[3].InlineData == nil {
						t.Error("parallel calls or screenshot missing from tool continuation")
					}
					parts = `{"functionCall":{"id":"crop","name":"crop_screenshot","args":{}},"thoughtSignature":"c2Vjb25k"}`
				case 5:
					parts = `{"text":"Done"}`
				default:
					t.Errorf("unexpected history length: %d", len(req.Contents))
					http.Error(w, "invalid history", http.StatusBadRequest)
					return
				}
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = fmt.Fprintf(w, "data: {\"responseId\":\"step-%d\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[%s]},\"finishReason\":\"STOP\"}]}\n\n", len(req.Contents), parts)
			}))
			defer server.Close()

			stack, err := buildModelStack(ctx, ModelConfig{
				Provider: ProviderGemini, Model: gemini.DefaultModel, GeminiAIStudio: mode.aiStudio,
				BaseURL: server.URL, APIKey: "test-key",
			}, server.Client(), nil, slog.Default())
			if err != nil {
				t.Fatal(err)
			}
			ctx = stack.LLM.WithTurnModel(ctx, selected, tukamodel.ThinkingHigh)
			req := &adkmodel.LLMRequest{
				Model:    gemini.DefaultModel,
				Contents: []*genai.Content{genai.NewContentFromText("Take a screenshot.", genai.RoleUser)},
			}
			for step := range 3 {
				// Screenshots are injected into the outgoing request while the session
				// retains just the model's tool calls and the tool results.
				outgoing := *req
				if step == 1 {
					outgoing.Contents = append([]*genai.Content(nil), req.Contents...)
					subagentvision.InjectIntoRequest(&outgoing, []subagentvision.PreparedImage{{Data: []byte("image"), MIMEType: "image/png"}})
				}
				var result *genai.Content
				for response, err := range stack.SubagentLLM.GenerateContent(ctx, &outgoing, false) {
					if err != nil {
						t.Fatalf("step %d: %v", step+1, err)
					}
					result = response.Content
				}
				if step == 2 {
					if result == nil || len(result.Parts) != 1 || result.Parts[0].Text != "Done" {
						t.Fatalf("final response = %v, want Done", result)
					}
					break
				}
				if result == nil {
					t.Fatalf("step %d: missing model response", step+1)
				}
				replies := &genai.Content{Role: genai.RoleUser}
				for _, part := range result.Parts {
					if call := part.FunctionCall; call != nil {
						replies.Parts = append(replies.Parts, &genai.Part{FunctionResponse: &genai.FunctionResponse{
							ID: call.ID, Name: call.Name, Response: map[string]any{"output": "ok"},
						}})
					}
				}
				req.Contents = append(req.Contents, result, replies)
			}
		})
	}
}

func TestNativeCompactionConfigUsesTailRetentionOnly(t *testing.T) {
	retention := 10
	thinking := tukamodel.ThinkingRequest{Level: tukamodel.ThinkingHigh, PreserveItems: true, Summary: true}
	stack, err := buildModelStack(t.Context(), ModelConfig{
		Provider:              ProviderOpenAI,
		Model:                 "gpt-test",
		APIKey:                "fixture",
		EnableLocalCompaction: true,
		MaxInputTokens:        500_000,
		EventRetentionSize:    &retention,
		Thinking:              thinking,
		HostedTools:           []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}},
	}, http.DefaultClient, nil, slog.Default())
	if err != nil {
		t.Fatal(err)
	}
	mainLLM := stack.LLM
	compactionLLM := stack.CompactionLLM.(*adkbridge.Bridge)
	if compactionLLM.Backend != mainLLM.Backend || compactionLLM.DefaultModel != mainLLM.DefaultModel {
		t.Fatal("compaction model does not reuse the main backend and model name")
	}
	if compactionLLM.Thinking != thinking || compactionLLM.HostedTools != nil || compactionLLM.RequestTimeout != 8*time.Minute {
		t.Fatalf("unexpected compaction bridge settings: %+v", compactionLLM)
	}
	if mainLLM.RequestTimeout != 0 || len(mainLLM.HostedTools) != 1 {
		t.Fatalf("unexpected main bridge settings: %+v", mainLLM)
	}
	cfg := stack.Compaction
	if cfg == nil {
		t.Fatal("compaction config is nil")
	}
	if cfg.TokenThreshold != 450_000 {
		t.Fatalf("TokenThreshold = %d, want 450000", cfg.TokenThreshold)
	}
	if cfg.EventRetentionSize != 10 {
		t.Fatalf("EventRetentionSize = %d, want 10", cfg.EventRetentionSize)
	}
	if cfg.CompactionInterval != 0 || cfg.OverlapSize != 0 {
		t.Fatalf("sliding window unexpectedly enabled: interval=%d overlap=%d", cfg.CompactionInterval, cfg.OverlapSize)
	}
	if cfg.Summarizer == nil {
		t.Fatal("expected the Tuka summarizer")
	}
}

func TestModelStacksUseSharedLocalCompactionRatio(t *testing.T) {
	for _, tc := range []struct {
		name, provider string
		budget         int64
		oauth          bool
		ratio          float64
		want           int
	}{
		{name: "OpenAI API key", provider: ProviderOpenAI, budget: 270_000, want: 243_000},
		{name: "OpenAI OAuth", provider: ProviderOpenAI, budget: 270_000, oauth: true, want: 243_000},
		{name: "DeepSeek", provider: ProviderDeepSeek, budget: 500_000, want: 450_000},
		{name: "Grok", provider: ProviderGrok, budget: 500_000, want: 450_000},
		{name: "Gemini", provider: ProviderGemini, budget: 800_000, want: 720_000},
		{name: "explicit ratio", provider: ProviderOpenAI, budget: 270_000, ratio: 0.80, want: 216_000},
	} {
		t.Run(tc.name, func(t *testing.T) {
			stack, err := buildModelStack(t.Context(), ModelConfig{
				Provider: tc.provider, Model: "test-model", APIKey: "fixture", OpenAIOAuth: tc.oauth,
				EnableLocalCompaction: true, MaxInputTokens: tc.budget, TriggerRatio: tc.ratio,
			}, http.DefaultClient, nil, slog.Default())
			if err != nil {
				t.Fatal(err)
			}
			if stack.Compaction == nil {
				t.Fatal("missing local compaction config")
			}
			if stack.Compaction.TokenThreshold != tc.want || stack.LLM.CompactionThreshold != tc.want {
				t.Fatalf("config threshold = %d, bridge threshold = %d, want both %d",
					stack.Compaction.TokenThreshold, stack.LLM.CompactionThreshold, tc.want)
			}
			if cfg := stack.SubagentCompaction; cfg == nil || cfg.TokenThreshold != tc.want ||
				cfg.EventRetentionSize != stack.Compaction.EventRetentionSize || cfg.Summarizer == stack.Compaction.Summarizer {
				t.Fatalf("unexpected subagent compaction config: %+v", cfg)
			}
			if stack.SubagentLLM.CompactionThreshold != 0 || stack.SubagentLLM.ContextEstimator == nil ||
				stack.SubagentLLM.ContextEstimator == stack.LLM.ContextEstimator {
				t.Fatal("subagent should estimate independently and leave compaction to the worker")
			}

		})
	}
}

func TestNativeCompactionConfigDisabled(t *testing.T) {
	cfg, err := nativeCompactionConfig(ModelConfig{MaxInputTokens: 500_000, EnableLocalCompaction: false}, nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	if cfg != nil {
		t.Fatalf("disabled compaction = %#v, want nil", cfg)
	}
}

func TestNativeCompactionConfigRejectsNegativeRetention(t *testing.T) {
	retention := -1
	if _, err := nativeCompactionConfig(ModelConfig{
		EnableLocalCompaction: true,
		MaxInputTokens:        270_000,
		EventRetentionSize:    &retention,
	}, nil, nil); err == nil {
		t.Fatal("negative EventRetentionSize unexpectedly accepted")
	}
}

func TestMemoryAPIWithoutModelProviders(t *testing.T) {
	for _, tc := range []struct {
		enabled bool
		status  int
	}{
		{false, http.StatusServiceUnavailable},
		{true, http.StatusOK},
	} {
		dir := t.TempDir()
		cfg := Config{
			AppName: "tuka",
			DataDir: dir,
			Isolation: IsolationConfig{
				DatabasePath: filepath.Join(dir, "sessions", "tuka.db"),
				WorkspaceDir: filepath.Join(dir, "workspace"),
			},
			HTTP:   HTTPConfig{InternalAPIKey: strings.Repeat("x", 32)},
			Memory: MemoryConfig{Enabled: tc.enabled},
		}
		app, err := Bootstrap(t.Context(), cfg)
		if err != nil {
			t.Fatal(err)
		}
		req := httptest.NewRequest(http.MethodGet, "/api/chat/memories", nil)
		req.Header.Set("Authorization", "Bearer "+cfg.HTTP.InternalAPIKey)
		rec := httptest.NewRecorder()
		app.Handler.ServeHTTP(rec, req)
		app.Close(t.Context())
		if rec.Code != tc.status {
			t.Fatalf("enabled=%t: status=%d body=%s", tc.enabled, rec.Code, rec.Body)
		}
	}
}

func TestMainModelRetriesHTTPFailures(t *testing.T) {
	for _, status := range []int{http.StatusServiceUnavailable, http.StatusTooManyRequests} {
		t.Run(strconv.Itoa(status), func(t *testing.T) {
			t.Parallel()
			var calls atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if calls.Add(1) == 1 {
					http.Error(w, http.StatusText(status), status)
					return
				}
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = fmt.Fprint(w, "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"response\",\"model\":\"gpt-test\",\"output\":[]}}\n\n")
			}))
			defer server.Close()
			stack, err := buildModelStack(t.Context(), ModelConfig{
				Provider: ProviderOpenAI, Model: "gpt-test", BaseURL: server.URL, APIKey: "fixture",
			}, server.Client(), nil, slog.Default())
			if err != nil {
				t.Fatal(err)
			}
			request := &adkmodel.LLMRequest{
				Contents: []*genai.Content{genai.NewContentFromText("Hello", genai.RoleUser)},
			}
			for _, err := range stack.LLM.GenerateContent(t.Context(), request, false) {
				if err != nil {
					t.Fatal(err)
				}
			}
			if got := calls.Load(); got != 2 {
				t.Fatalf("main model made %d HTTP requests, want 2", got)
			}
		})
	}
}

func TestOpenAILocalCompactionOnWire(t *testing.T) {
	for _, oauth := range []bool{false, true} {
		t.Run(fmt.Sprintf("oauth=%t", oauth), func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				var req map[string]json.RawMessage
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
					t.Errorf("decode OpenAI request: %v", err)
					http.Error(w, "invalid request", http.StatusBadRequest)
					return
				}
				if policy, present := req["context_management"]; present {
					t.Errorf("unexpected context_management: %s", policy)
				}
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = fmt.Fprint(w, "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"response\",\"model\":\"gpt-test\",\"output\":[]}}\n\n")
			}))
			defer server.Close()
			stack, err := buildModelStack(t.Context(), ModelConfig{
				Provider: ProviderOpenAI, Model: "gpt-test", BaseURL: server.URL, APIKey: "fixture",
				MaxInputTokens: 500_000, EnableLocalCompaction: true, OpenAIOAuth: oauth,
			}, server.Client(), nil, slog.Default())
			if err != nil {
				t.Fatal(err)
			}
			if stack.Compaction == nil || stack.SubagentCompaction == nil {
				t.Fatal("missing local compaction config")
			}
			request := &adkmodel.LLMRequest{
				Contents: []*genai.Content{genai.NewContentFromText("Hello", genai.RoleUser)},
			}
			for _, err := range stack.LLM.GenerateContent(t.Context(), request, false) {
				if err != nil {
					t.Fatal(err)
				}
			}
		})
	}
}

func TestModelHTTPClientCompactionTimeouts(t *testing.T) {
	client, err := newModelHTTPClient()
	if err != nil {
		t.Fatal(err)
	}
	transport := client.Transport.(*http.Transport)
	if client.Timeout != 0 || transport.ResponseHeaderTimeout != 2*time.Minute || transport.TLSHandshakeTimeout != 10*time.Second {
		t.Fatalf("unexpected model client timeouts: total=%v headers=%v TLS=%v",
			client.Timeout, transport.ResponseHeaderTimeout, transport.TLSHandshakeTimeout)
	}
}

type modelTestTransport func(*http.Request) (*http.Response, error)

func (f modelTestTransport) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

func TestGeminiCompactionAndConversationDeadlines(t *testing.T) {
	client, err := newModelHTTPClient()
	if err != nil {
		t.Fatal(err)
	}
	client.Transport = modelTestTransport(func(r *http.Request) (*http.Response, error) {
		defer func() { _ = r.Body.Close() }()
		w := httptest.NewRecorder()
		var req struct {
			Contents []*genai.Content `json:"contents"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			t.Errorf("decode Gemini request: %v", err)
			http.Error(w, "invalid request", http.StatusBadRequest)
			return w.Result(), nil
		}
		if len(req.Contents) != 1 || len(req.Contents[0].Parts) == 0 {
			t.Errorf("unexpected Gemini request contents: %+v", req.Contents)
			http.Error(w, "unexpected contents", http.StatusBadRequest)
			return w.Result(), nil
		}
		want := 300
		for _, part := range req.Contents[0].Parts {
			if part != nil && strings.Contains(part.Text, "<recent_events>") {
				want = 480
				break
			}
		}
		timeout, err := strconv.Atoi(r.Header.Get("X-Server-Timeout"))
		if err != nil || timeout < want-1 || timeout > want {
			t.Errorf("Gemini X-Server-Timeout = %d, err = %v, want about %d seconds", timeout, err, want)
		}
		w.Header().Set("Content-Type", "text/event-stream")
		_, _ = fmt.Fprint(w, "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Done\"}]},\"finishReason\":\"STOP\"}]}\n\n")
		return w.Result(), nil
	})
	stack, err := buildModelStack(t.Context(), ModelConfig{
		Provider: ProviderGemini, Model: gemini.DefaultModel, GeminiAIStudio: true,
		BaseURL: "https://fixture.invalid", APIKey: "fixture", EnableLocalCompaction: true, MaxInputTokens: 200_000,
	}, client, nil, slog.Default())
	if err != nil {
		t.Fatal(err)
	}
	content := genai.NewContentFromText("Hello", genai.RoleUser)
	for _, err := range stack.LLM.GenerateContent(t.Context(), &adkmodel.LLMRequest{Contents: []*genai.Content{content}}, false) {
		if err != nil {
			t.Fatal(err)
		}
	}
	result, err := stack.Compaction.Summarizer.SummarizeEvents(t.Context(), []*session.Event{
		{Author: "user", LLMResponse: adkmodel.LLMResponse{Content: content}},
	})
	if err != nil || result.Content == nil {
		t.Fatalf("compaction result = %+v, err = %v", result, err)
	}
}

func TestCompactionModeStack(t *testing.T) {
	seven := 7
	for _, tt := range []struct {
		mode     contextcompact.Mode
		override *int
		want     int
	}{
		{"", nil, 10}, {contextcompact.ModeLegacy, new(int), 10}, {contextcompact.ModeCacheSafeFork, nil, 0}, {contextcompact.ModeCacheSafeFork, &seven, 7},
	} {
		cfg := ModelConfig{Provider: ProviderOpenAI, Model: "fixture", APIKey: "fixture", EnableLocalCompaction: true, MaxInputTokens: 200000, CompactionMode: tt.mode, EventRetentionSize: tt.override}
		stack, err := buildModelStack(t.Context(), cfg, http.DefaultClient, nil, slog.Default())
		if err != nil {
			t.Fatal(err)
		}
		fork := tt.mode == contextcompact.ModeCacheSafeFork
		if stack.LLM.CacheSafeForkCompaction != fork || stack.SubagentLLM.CacheSafeForkCompaction != fork ||
			stack.Compaction.EventRetentionSize != tt.want || stack.SubagentCompaction.EventRetentionSize != tt.want ||
			stack.Compaction.Summarizer.(*contextcompact.Summarizer).UsesCacheSafeFork() != fork ||
			stack.SubagentCompaction.Summarizer.(*contextcompact.Summarizer).UsesCacheSafeFork() != fork {
			t.Errorf("mode %q: main=%+v subagent=%+v", tt.mode, stack.Compaction, stack.SubagentCompaction)
		}
	}
}

func TestOpenCodeGoWorkerEffortFromCatalog(t *testing.T) {
	for _, tc := range []struct {
		name, model, efforts, execution, summary string
	}{
		{"low preferred over off and minimal", "worker", `["none","minimal","low","high","max"]`, "low", "high"},
		{"low only", "worker", `["low"]`, "low", ""},
		{"high and max", "worker", `["high","max"]`, "", "high"},
		{"only max", "worker", `["max"]`, "", ""},
		{"off and high", "worker", `["none","high"]`, "", "high"},
		{"no levels", "worker", `[]`, "", ""},
		{"unknown model", "unknown", `["low"]`, "", "high"},
		{"offline hints only", "deepseek-v4.1-flash", `["low"]`, "", "high"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var catalogCalls int
			var efforts []string
			client := &http.Client{Transport: idleModelTransport(func(w http.ResponseWriter, r *http.Request) {
				if r.URL.Path == "/inference/go/v1/models" {
					catalogCalls++
					w.Header().Set("Content-Type", "application/json")
					fmt.Fprintf(w, `{"data":[{"id":"worker","type":"chat","go":{"monthly_usage":{"go":10}},"capabilities":{"tools":{"supported":true},"reasoning":{"effort":%s,"default":{"type":"effort","value":"max"}}}}]}`, tc.efforts)
					return
				}
				var req struct {
					Model     string
					Reasoning struct{ Effort string }
				}
				wantModel := tc.model
				if len(efforts) == 3 {
					wantModel = "startup" // Title generation is independent of the session.
				}
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil || req.Model != wantModel {
					t.Fatalf("model=%q, want %q, err=%v", req.Model, wantModel, err)
				}
				efforts = append(efforts, req.Reasoning.Effort)
				w.Header().Set("Content-Type", "text/event-stream")
				fmt.Fprintln(w, `data: {"type":"response.output_text.delta","output_index":0,"delta":"Done"}`)
				fmt.Fprintln(w)
				fmt.Fprintln(w, `data: {"type":"response.completed","response":{"status":"completed","output":[]}}`)
				fmt.Fprintln(w)
			})}
			stack, err := buildModelStack(t.Context(), ModelConfig{
				Provider: ProviderOpenCodeGo, Model: "startup", APIKey: "fixture",
				Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingAuto, PreserveItems: true},
			}, client, nil, slog.Default())
			if err != nil {
				t.Fatal(err)
			}
			catalogs := api.NewModelCatalogs("")
			stack.LLM.ResolveBudget = func(ctx context.Context, id string) adkbridge.TurnBudget {
				return catalogs.RuntimeBudget(ctx, api.ModelRuntime{MainLLM: stack.LLM}, id)
			}
			stack.SubagentLLM.ResolveBudget = stack.LLM.ResolveBudget
			parent := stack.LLM.WithTurnModel(t.Context(), tc.model, tukamodel.ThinkingHigh)
			parent = stack.LLM.WithTurnBudget(parent, stack.LLM.ResolveBudget(parent, tc.model))
			ctx, _ := stack.SubagentLLM.BindWorker(parent, 8192, 450000)
			if got := subagentrun.ModelName(ctx, stack.SubagentLLM, "startup"); got != tc.model {
				t.Fatalf("journal model = %q, want %q", got, tc.model)
			}
			req := &adkmodel.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("start", genai.RoleUser)}}
			for _, llm := range []adkmodel.LLM{stack.SubagentLLM, stack.SubagentLLM, stack.CompactionLLM, stack.AuxiliaryLLM, stack.LLM} {
				for _, err := range llm.GenerateContent(ctx, req, false) {
					if err != nil {
						t.Fatal(err)
					}
				}
			}
			if want := []string{tc.execution, tc.execution, tc.summary, "", tc.summary}; !slices.Equal(efforts, want) || catalogCalls != 1 {
				t.Fatalf("efforts=%q, want %q, catalog calls=%d", efforts, want, catalogCalls)
			}
		})
	}
}

func TestResponsesSubagentToolContinuation(t *testing.T) {
	for _, tc := range []struct {
		provider, model string
		oauth           bool
	}{
		{ProviderOpenAI, "gpt-5.4", false},
		{ProviderOpenAI, "gpt-5.4", true},
		{ProviderDeepSeek, "deepseek-flash", false},
		{ProviderGrok, "grok-4", false},
		{ProviderOpenCodeGo, "glm-5.4", false},
		{ProviderThirdPartyResponses, "gateway/model", false},
	} {
		t.Run(fmt.Sprintf("%s/oauth=%t", tc.provider, tc.oauth), func(t *testing.T) {
			gateway := tc.provider == ProviderOpenCodeGo || tc.provider == ProviderThirdPartyResponses
			reasoning := `{"type":"reasoning","id":"rs","summary":[],"encrypted_content":"opaque"}`
			if tc.provider == ProviderDeepSeek {
				reasoning = `{"type":"reasoning","id":"rs","content":[{"type":"reasoning_text","text":"plan"}]}`
			}
			var requests int
			client := &http.Client{Transport: idleModelTransport(func(w http.ResponseWriter, r *http.Request) {
				requests++
				var req struct {
					Model   string
					Input   []map[string]any `json:"input"`
					Include []string         `json:"include"`
				}
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
					t.Fatal(err)
				}
				if req.Model != tc.model {
					t.Errorf("worker model %q, want %q", req.Model, tc.model)
				}
				w.Header().Set("Content-Type", "text/event-stream")
				if requests == 1 {
					if tc.provider != ProviderDeepSeek && !slices.Contains(req.Include, "reasoning.encrypted_content") {
						t.Errorf("include=%v", req.Include)
					}
					fmt.Fprintf(w, "data: "+`{"type":"response.completed","response":{"status":"completed","output":[%s,{"type":"function_call","id":"fc","call_id":"c1","name":"lookup","arguments":"{}","thought_signature":"signed-worker"}]}}`+"\n\n", reasoning)
					return
				}
				if len(req.Input) != 4 || req.Input[1]["type"] != "reasoning" || req.Input[2]["type"] != "function_call" ||
					req.Input[2]["call_id"] != "c1" || req.Input[3]["type"] != "function_call_output" || req.Input[3]["call_id"] != "c1" {
					t.Errorf("incomplete continuation: %v", req.Input)
				} else if (req.Input[2]["thought_signature"] == "signed-worker") != gateway {
					t.Errorf("wrong worker signature: %v", req.Input[2])
				} else if tc.provider == ProviderDeepSeek {
					if !strings.Contains(fmt.Sprint(req.Input[1]["content"]), "plan") {
						t.Errorf("missing plaintext reasoning: %v", req.Input[1])
					}
				} else if req.Input[1]["encrypted_content"] != "opaque" {
					t.Errorf("missing encrypted reasoning: %v", req.Input[1])
				}
				fmt.Fprint(w, "data: "+`{"type":"response.output_text.delta","output_index":0,"delta":"Done"}`+"\n\ndata: "+`{"type":"response.completed","response":{"status":"completed","output":[]}}`+"\n\n")
			})}
			cfg := ModelConfig{Provider: tc.provider, Model: "startup", APIKey: "fixture", OpenAIOAuth: tc.oauth}
			if tc.provider == ProviderThirdPartyResponses {
				cfg.ID = "responses-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
				cfg.BaseURL = "https://gateway.invalid/v1"
			}
			stack, err := buildModelStack(t.Context(), cfg, client, nil, slog.Default())
			if err != nil {
				t.Fatal(err)
			}
			// No compaction hook: the session model must already be in the tool context.
			ctx := stack.LLM.WithTurnModel(t.Context(), tc.model, tukamodel.ThinkingHigh)
			req := &adkmodel.LLMRequest{Model: "startup", Contents: []*genai.Content{genai.NewContentFromText("start", genai.RoleUser)}}
			for step := range 2 {
				var result *genai.Content
				for resp, err := range stack.SubagentLLM.GenerateContent(ctx, req, false) {
					if err != nil {
						t.Fatal(err)
					}
					result = resp.Content
				}
				if result == nil || len(result.Parts) == 0 {
					t.Fatalf("missing step %d", step)
				}
				if step == 0 {
					req.Contents = append(req.Contents, result, &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "c1", Name: "lookup", Response: map[string]any{"output": "ok"}}}}})
				}
			}
			if requests != 2 {
				t.Fatalf("requests=%d", requests)
			}
		})
	}
}

func TestThirdPartyAuxiliaryIdentityAndThinking(t *testing.T) {
	const id = "responses-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	cfg := ModelConfig{ID: id, Provider: ProviderThirdPartyResponses, DisplayName: "gateway", BaseURL: "https://gateway.invalid/v1", APIKey: "fixture", Model: "org/model", Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingHigh, PreserveItems: true}}
	stack, err := buildModelStack(t.Context(), cfg, http.DefaultClient, nil, slog.Default())
	if err != nil {
		t.Fatal(err)
	}
	for _, bridge := range []*adkbridge.Bridge{stack.AuxiliaryLLM.(*adkbridge.Bridge), stack.SubagentLLM, stack.LLM.Summary} {
		if bridge.Backend.ID() != id || bridge.Thinking.Level != tukamodel.ThinkingAuto || len(bridge.HostedTools) != 0 {
			t.Fatal("wrong auxiliary profile")
		}
	}
	if stack.LLM.Thinking.Level != "high" || stack.LLM.Backend.ID() != id {
		t.Fatal("changed main profile")
	}
	cfg.APIKey = ""
	if _, err = buildModelStack(t.Context(), cfg, http.DefaultClient, nil, slog.Default()); err == nil {
		t.Fatal("accepted missing connection key")
	}
}
