package harness

import (
	"context"
	"encoding/json"
	"fmt"
	"log/slog"
	"net/http"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/codingagent"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/work"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestCodingFrozenModelAndCacheRouting(t *testing.T) {
	var keys []string
	client := &http.Client{Transport: idleModelTransport(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Model     string
			Key       string `json:"prompt_cache_key"`
			Reasoning struct{ Effort, Summary string }
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			t.Error(err)
		}
		if req.Model != "selected" || req.Reasoning.Effort != "high" || req.Reasoning.Summary == "" || req.Key == "" || req.Key != r.Header.Get("session_id") {
			t.Errorf("wire %+v, session_id %q", req, r.Header.Get("session_id"))
		}
		keys = append(keys, req.Key)
		w.Header().Set("Content-Type", "text/event-stream")
		fmt.Fprint(w, "data: "+`{"type":"response.completed","response":{"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}]}}`+"\n\n")
	})}
	stack, err := buildModelStack(t.Context(), ModelConfig{Provider: ProviderOpenAI, OpenAIOAuth: true, APIKey: "fixture", Model: "startup", MaxOutputTokens: 100000, Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingLow, PreserveItems: true, Summary: true}}, client, nil, slog.Default())
	if err != nil {
		t.Fatal(err)
	}
	b := stack.CodingSubagentLLM
	if b == stack.SubagentLLM || b == stack.LLM || b.Role != "coding_subagent" || !b.Thinking.PreserveItems || b.ContextEstimator == stack.LLM.ContextEstimator || stack.CodingSubagentMaxOutputTokens != 65536 {
		t.Fatal("coding stack not independent")
	}
	ctx := stack.LLM.WithTurnModel(t.Context(), "selected", tukamodel.ThinkingHigh)
	ctx = stack.LLM.WithTurnBudget(ctx, adkbridge.TurnBudget{Limits: tukamodel.TokenLimits{Input: 120000, Output: 24000}, WorkerThinking: tukamodel.ThinkingLow})
	freeze := b.DetachedTurn(ctx)
	stack.LLM.SetDefaults("different", tukamodel.ThinkingLow)
	ctx, threshold := b.BindWorker(freeze(t.Context()), stack.CodingSubagentMaxOutputTokens, 0)
	if b.SummaryLimit(ctx, 0) != 120000 || threshold != b.CompactionThresholdFor(tukamodel.TokenLimits{Input: 120000}) {
		t.Fatal("lost catalog", threshold)
	}
	svc := session.InMemoryService()
	ws, err := (workspace.Loader{Fallback: t.TempDir()}).Plugin(svc)
	if err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"child", "child", "other"} {
		j, err := subagentrun.New(t.TempDir(), "user", "parent")
		if err != nil {
			t.Fatal(err)
		}
		a, err := llmagent.New(llmagent.Config{Name: codingagent.SubagentName, Model: &subagentrun.Model{LLM: b, Run: j}})
		if err != nil {
			t.Fatal(err)
		}
		r, err := runner.New(runner.Config{AppName: codingagent.SubagentName, Agent: a, SessionService: svc, AutoCreateSession: true, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{ws}}})
		if err != nil {
			t.Fatal(err)
		}
		for _, err := range r.Run(ctx, "user", id, genai.NewContentFromText("task", genai.RoleUser), agent.RunConfig{StreamingMode: agent.StreamingModeSSE, MaxLLMCalls: 1}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		j.Close()
	}
	if len(keys) != 3 || keys[0] != keys[1] || keys[0] == keys[2] {
		t.Fatal(keys)
	}
}

func TestCodingInteractiveDeclarations(t *testing.T) {
	root := t.TempDir()
	var cfg agentapp.Config
	app, err := Bootstrap(t.Context(), Config{
		AppName: "coding", HTTP: HTTPConfig{InternalAPIKey: strings.Repeat("k", 32)},
		Isolation: IsolationConfig{DatabasePath: filepath.Join(root, "db", "sessions.db"), WorkspaceDir: t.TempDir()},
		Models:    []ModelConfig{{ID: "fixture", Provider: ProviderOpenAI, Model: "test", APIKey: "fixture"}},
		Tools:     ToolsConfig{Files: true, Shell: true},
		NewAgent:  func(c agentapp.Config) (agent.Agent, error) { cfg = c; return agentapp.New(c) },
	})
	if err != nil {
		t.Fatal(err)
	}
	defer app.Close(t.Context())
	if !strings.Contains(cfg.Instruction, "coding_agent") {
		t.Fatal("missing guidance")
	}
	var auto []string
	for _, mode := range []string{"auto", "plan", "channel"} {
		var names []string
		for _, candidate := range cfg.Tools {
			names = append(names, candidate.Name())
		}
		ctx := t.Context()
		if mode != "channel" {
			ctx = work.Begin(asynctask.WithRun(ctx, &asynctask.Run{Plan: mode == "plan"}), nil)
		}
		for _, ts := range cfg.Toolsets {
			if ts.Name() != "work" {
				continue
			}
			available, err := ts.Tools(codingContext{ctx: ctx})
			if err != nil {
				t.Fatal(err)
			}
			for _, candidate := range available {
				names = append(names, candidate.Name())
			}
		}
		if slices.Contains(names, "coding_agent") != (mode != "channel") {
			t.Fatal(mode, names)
		}
		if mode == "auto" {
			auto = names
		}
		if mode == "plan" && !slices.Equal(names, auto) {
			t.Fatal(names, auto)
		}
	}
}

type codingContext struct {
	agent.ReadonlyContext
	ctx context.Context
}

func (c codingContext) Value(key any) any { return c.ctx.Value(key) }
