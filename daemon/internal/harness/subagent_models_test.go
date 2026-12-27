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
	"sync"
	"testing"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"google.golang.org/adk/v2/agent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

func TestSubagentModelRoutingAndFallback(t *testing.T) {
	var mu sync.Mutex
	var childRequests []string
	var mainCalls int

	transport := idleModelTransport(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodGet {
			w.Header().Set("Content-Type", "application/json")
			fmt.Fprint(w, `{"data":[]}`)
			return
		}
		var req struct {
			Model     string
			MaxOutput *int `json:"max_output_tokens"`
			Tools     []struct{ Name string }
			Reasoning struct{ Effort string }
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			t.Error(err)
			return
		}
		main, child := false, false
		for _, tool := range req.Tools {
			main = main || tool.Name == "coding_agent"
			child = child || tool.Name == "Read"
		}
		w.Header().Set("Content-Type", "text/event-stream")
		if !main {
			if child {
				if req.MaxOutput != nil {
					t.Errorf("coding agent inherited output limit %d", *req.MaxOutput)
				}
				mu.Lock()
				childRequests = append(childRequests, r.URL.Host+"/"+req.Model+"/"+req.Reasoning.Effort)
				mu.Unlock()
			}
			fmt.Fprintf(w, `event: response.completed
data: {"type":"response.completed","response":{"id":"r_child","model":%q,"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}]}}

`, req.Model)
			return
		}
		if req.MaxOutput == nil || *req.MaxOutput != 4096 {
			t.Error("main agent lost its configured output limit")
		}
		mu.Lock()
		mainCalls++
		callNum := mainCalls
		mu.Unlock()
		// First main turn invokes coding_agent synchronously; second turn answers user.
		if callNum == 1 {
			item := `{"id":"fc_1","type":"function_call","call_id":"call_code_1","name":"coding_agent","arguments":"{\"task\":\"implement feature\",\"background\":false}"}`
			fmt.Fprintf(w, "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":%s}\n\n", item)
			fmt.Fprintf(w, "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"model\":\"deepseek-chat\",\"status\":\"completed\",\"output\":[%s]}}\n\n", item)
			return
		}
		fmt.Fprint(w, "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_2\",\"delta\":\"all done\"}\n\n")
		fmt.Fprint(w, "event: response.completed\ndata: "+`{"type":"response.completed","response":{"id":"r2","model":"deepseek-chat","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"all done"}]}]}}`+"\n\n")
	})

	dir := t.TempDir()
	ws := t.TempDir()
	key := strings.Repeat("s", 32)
	cfg := Config{
		AppName:     "tuka",
		AgentName:   "tuka_general_agent",
		Instruction: "test",
		Logger:      slog.New(slog.NewTextHandler(io.Discard, nil)),
		HTTPClient:  &http.Client{Transport: transport},
		DataDir:     dir,
		ConfigPath:  filepath.Join(dir, "config.json"),
		Isolation:   IsolationConfig{DatabasePath: filepath.Join(dir, "tuka.db"), WorkspaceDir: ws, MediaDir: filepath.Join(dir, "media")},
		HTTP:        HTTPConfig{InternalAPIKey: key, DefaultUserID: "local", DefaultModel: ProviderDeepSeek},
		Tools:       ToolsConfig{Files: true, Shell: true, InspectImage: true, BrowserAgent: true, ComputerAgent: true},
		SubagentModels: localsettings.SubagentModelsConfig{
			Coding:  localsettings.SubagentModelSpec{Provider: ProviderOpenAI, Model: "gpt-coding-test", ThinkingLevel: tukamodel.ThinkingHigh},
			Browser: localsettings.SubagentModelSpec{Provider: ProviderGrok, Model: "grok-missing"}, // unconfigured -> fallback
		},
		Models: []ModelConfig{
			{ID: ProviderDeepSeek, Provider: ProviderDeepSeek, Model: "deepseek-chat", APIKey: "ds-key", BaseURL: "https://deepseek.test/v1", MaxOutputTokens: 4096, MaxInputTokens: 64000, EnableLocalCompaction: true, Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingLow}},
			{ID: ProviderOpenAI, Provider: ProviderOpenAI, Model: "gpt-main-default", APIKey: "oa-key", BaseURL: "https://openai.test/v1", MaxOutputTokens: 4096, MaxInputTokens: 64000, EnableLocalCompaction: true, Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingMedium}},
		},
	}
	cfg.ResolveSettings = func(file localsettings.FileConfig) (Config, error) {
		next := cfg
		next.SubagentModels = file.SubagentModels
		if file.OpenAI.APIKey == "" {
			next.Models = cfg.Models[:1]
		}
		return next, nil
	}

	file := localsettings.FileConfig{SubagentModels: cfg.SubagentModels}
	file.OpenAI.APIKey = cfg.Models[1].APIKey
	if err := localsettings.SaveFile(cfg.ConfigPath, file); err != nil {
		t.Fatal(err)
	}
	app, err := Bootstrap(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer app.Close(t.Context())

	// 1. GET /api/chat/models exposes effective subagent routing and fallback flag.
	modelsReq := httptest.NewRequest(http.MethodGet, "/api/chat/models", nil)
	modelsReq.Header.Set("Authorization", "Bearer "+key)
	modelsRec := httptest.NewRecorder()
	app.Handler.ServeHTTP(modelsRec, modelsReq)
	if modelsRec.Code != http.StatusOK {
		t.Fatalf("GET /api/chat/models status=%d body=%s", modelsRec.Code, modelsRec.Body.String())
	}
	var modelsResp struct {
		SubagentModels map[string]api.SubagentModelStatus `json:"subagentModels"`
	}
	if err := json.Unmarshal(modelsRec.Body.Bytes(), &modelsResp); err != nil {
		t.Fatal(err)
	}
	codingSt := modelsResp.SubagentModels["coding"]
	if codingSt.EffectiveProvider != ProviderOpenAI || codingSt.EffectiveModel != "gpt-coding-test" || codingSt.EffectiveThinkingLevel != tukamodel.ThinkingHigh || codingSt.Fallback {
		t.Fatalf("unexpected coding status: %+v", codingSt)
	}
	browserSt := modelsResp.SubagentModels["browser"]
	if browserSt.EffectiveProvider != "" || !browserSt.Fallback {
		t.Fatalf("expected browser fallback status, got: %+v", browserSt)
	}

	checkRun := func(provider, want string) {
		t.Helper()
		mu.Lock()
		mainCalls, childRequests = 0, nil
		mu.Unlock()
		body := fmt.Sprintf(`{"model":%q,"message":"/coding implement feature"}`, provider)
		r := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(body))
		r.Header.Set("Authorization", "Bearer "+key)
		r.Header.Set("Content-Type", "application/json")
		w := httptest.NewRecorder()
		app.Handler.ServeHTTP(w, r)
		mu.Lock()
		defer mu.Unlock()
		if w.Code != 200 || mainCalls != 2 || len(childRequests) != 1 || childRequests[0] != want {
			t.Fatalf("host %s: status=%d main=%d child=%v want %s", provider, w.Code, mainCalls, childRequests, want)
		}
	}
	update := func(body string) {
		t.Helper()
		r := httptest.NewRequest(http.MethodPut, "/api/chat/settings", strings.NewReader(body))
		r.Header.Set("Authorization", "Bearer "+key)
		r.Header.Set("Content-Type", "application/json")
		w := httptest.NewRecorder()
		app.Handler.ServeHTTP(w, r)
		if w.Code != 200 {
			t.Fatalf("settings status=%d", w.Code)
		}
	}
	const override = "openai.test/gpt-coding-test/high"
	const inherited = "deepseek.test/deepseek-flash/low"
	checkRun(ProviderDeepSeek, override)
	checkRun(ProviderOpenAI, override)
	original := app.live.Load().stacks[ProviderDeepSeek]
	if original.mainImages == nil {
		t.Fatal("missing image broker")
	}
	// Simulate an in-flight request reading the old callback concurrently with
	// publication. Under -race, even replacing it with an equivalent closure fails.
	done := make(chan struct{})
	go func() {
		defer close(done)
		original.LLM.AttachScreenshots(nil, nil, nil)
	}()
	update(`{"openai":{"clearApiKey":true}}`)
	<-done
	checkRun(ProviderDeepSeek, inherited)
	update(`{"openai":{"apiKey":"oa-key"}}`)
	checkRun(ProviderDeepSeek, override)
	update(`{"subagentModels":{"coding":{"provider":""}}}`)
	checkRun(ProviderDeepSeek, inherited)
	update(`{"subagentModels":{"browser":{"provider":"openai","model":"browser-model"},"computer":{"provider":"openai","model":"computer-model"}}}`)
	live := app.live.Load()
	if live.DefaultBrowserTasks == nil || live.DefaultComputerTasks == nil || live.BrowserTasks[ProviderOpenAI] == nil || live.ComputerTasks[ProviderOpenAI] == nil || live.DefaultBrowserTasks == live.BrowserTasks[ProviderOpenAI] || live.DefaultComputerTasks == live.ComputerTasks[ProviderOpenAI] {
		t.Fatal("standalone overrides must not replace explicit provider runners")
	}
	update(`{"openai":{"clearApiKey":true}}`)
	live = app.live.Load()
	if live.DefaultBrowserTasks != live.BrowserTasks[ProviderDeepSeek] || live.DefaultComputerTasks != live.ComputerTasks[ProviderDeepSeek] {
		t.Fatal("standalone runners did not fall back to instance default")
	}
	current := live.stacks[ProviderDeepSeek]
	if current.LLM != original.LLM || current.mainImages != original.mainImages {
		t.Fatal("host bridge or image queue changed")
	}
}

type imageBudgetContext struct {
	agent.ContextMock
	ctx context.Context
}

func (c *imageBudgetContext) Value(k any) any { return c.ctx.Value(k) }

func TestSubagentImageBudgetFollowsSelectedBridge(t *testing.T) {
	b := runtimeBuilder{cfg: Config{Tools: ToolsConfig{InspectImage: true}}}
	ws := t.TempDir()
	bound := &adkbridge.Bridge{DefaultModel: "configured", ContextEstimator: &contextusage.Estimator{}}
	explicit := &adkbridge.Bridge{DefaultModel: "explicit", ContextEstimator: &contextusage.Estimator{}}
	ctx := bound.WithTurnBudget(t.Context(), adkbridge.TurnBudget{Limits: tukamodel.TokenLimits{Input: 64000}})
	ctx = explicit.WithTurnBudget(ctx, adkbridge.TurnBudget{Limits: tukamodel.TokenLimits{Input: 100}})
	worker := &imageBudgetContext{ctx: ctx}
	req := &adkmodel.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText(strings.Repeat("hello world ", 500), genai.RoleUser)}}
	for _, bridge := range []*adkbridge.Bridge{bound, explicit} {
		images, inspect, err := b.imageTools(ws, bridge, nil)
		if err != nil || images == nil || inspect == nil {
			t.Fatalf("image tools: %v", err)
		}
		if got := images.ModelName(worker, ""); got != bridge.DefaultModel {
			t.Fatalf("image model %q, want %q", got, bridge.DefaultModel)
		}
		if got := images.Fits(worker, req); got != (bridge == bound) {
			t.Fatalf("image budget for %s: fits=%v", bridge.DefaultModel, got)
		}
	}
}
