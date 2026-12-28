package agentapp

import (
	"context"
	"encoding/json"
	"fmt"
	"iter"
	"strings"
	"sync"
	"testing"
	"time"

	webtools "github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type instructionRecordingModel struct {
	mu                     sync.Mutex
	instructions           []string
	toolDefinitions        []string
	functionResponses      []map[string]any
	functionCallSignatures [][]byte
	parallelCalls          int
	calls                  int
}

func (*instructionRecordingModel) Capabilities() model.Capabilities { return model.Capabilities{} }

func (*instructionRecordingModel) Name() string { return "instruction-fixture" }

func (m *instructionRecordingModel) GenerateContent(_ context.Context, request *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	m.mu.Lock()
	instruction := ""
	if request.Config != nil && request.Config.SystemInstruction != nil {
		for _, part := range request.Config.SystemInstruction.Parts {
			if part != nil {
				instruction += part.Text
			}
		}
	}
	m.instructions = append(m.instructions, instruction)
	if request.Config != nil {
		definitions, _ := json.Marshal(request.Config.Tools)
		m.toolDefinitions = append(m.toolDefinitions, string(definitions))
	}
	for _, content := range request.Contents {
		if content == nil {
			continue
		}
		for _, part := range content.Parts {
			if part == nil {
				continue
			}
			if part.FunctionResponse != nil {
				m.functionResponses = append(m.functionResponses, part.FunctionResponse.Response)
			}
			if part.FunctionCall != nil && len(part.ThoughtSignature) > 0 {
				m.functionCallSignatures = append(m.functionCallSignatures, append([]byte(nil), part.ThoughtSignature...))
			}
		}
	}
	m.calls++
	call := m.calls
	m.mu.Unlock()

	return func(yield func(*model.LLMResponse, error) bool) {
		if call == 1 {
			callCount := m.parallelCalls
			if callCount <= 0 {
				callCount = 1
			}
			parts := make([]*genai.Part, 0, callCount)
			for index := range callCount {
				args := map[string]any{}
				if callCount > 1 {
					args["index"] = index
				}
				parts = append(parts, &genai.Part{
					FunctionCall: &genai.FunctionCall{
						ID: fmt.Sprintf("clock-%d", index+1), Name: "fixture_tool", Args: args,
					},
					ThoughtSignature: []byte("opaque-fixture-continuation"),
				})
			}
			yield(&model.LLMResponse{Content: &genai.Content{
				Role:  genai.RoleModel,
				Parts: parts,
			}}, nil)
			return
		}
		yield(&model.LLMResponse{
			Content:      genai.NewContentFromText("done", genai.RoleModel),
			TurnComplete: true,
		}, nil)
	}
}

func (m *instructionRecordingModel) recordedFunctionResponses() []map[string]any {
	m.mu.Lock()
	defer m.mu.Unlock()
	return append([]map[string]any(nil), m.functionResponses...)
}

func (m *instructionRecordingModel) recordedFunctionCallSignatures() [][]byte {
	m.mu.Lock()
	defer m.mu.Unlock()
	result := make([][]byte, len(m.functionCallSignatures))
	for index, signature := range m.functionCallSignatures {
		result[index] = append([]byte(nil), signature...)
	}
	return result
}

func (m *instructionRecordingModel) recordedInstructions() []string {
	m.mu.Lock()
	defer m.mu.Unlock()
	return append([]string(nil), m.instructions...)
}

type partialOnlyModel struct{}

func (*partialOnlyModel) Capabilities() model.Capabilities { return model.Capabilities{} }

func (*partialOnlyModel) Name() string { return "partial-only-fixture" }

func (*partialOnlyModel) GenerateContent(context.Context, *model.LLMRequest, bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		yield(&model.LLMResponse{
			Content: genai.NewContentFromText("truncated stream", genai.RoleModel),
			Partial: true,
		}, nil)
	}
}

func TestRunCompletesWhenLastModelEventIsPartial(t *testing.T) {
	agentValue, err := New(Config{Model: &partialOnlyModel{}})
	if err != nil {
		t.Fatal(err)
	}
	sessions := session.InMemoryService()
	ws, err := (workspace.Loader{Fallback: t.TempDir()}).Plugin(sessions)
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{ws}},
		AppName: "tuka-test", Agent: agentValue,
		SessionService: sessions, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}

	var last *session.Event
	for event, runErr := range run.Run(
		context.Background(), "user", "session",
		genai.NewContentFromText("write a long answer", genai.RoleUser),
		agent.RunConfig{StreamingMode: agent.StreamingModeSSE},
	) {
		if runErr != nil {
			t.Fatal(runErr)
		}
		last = event
	}
	if last == nil || !last.Partial || last.Content == nil || len(last.Content.Parts) != 1 ||
		last.Content.Parts[0].Text != "truncated stream" {
		t.Fatalf("last streamed event = %#v", last)
	}
}

func TestSystemInstructionStaysStableAcrossToolLoop(t *testing.T) {
	fixtureTool, err := functiontool.New(functiontool.Config{
		Name: "fixture_tool", Description: "Return a deterministic fixture result.",
	}, func(agent.Context, struct{}) (map[string]any, error) {
		return map[string]any{"ok": true}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	fetchTool, err := webtools.NewFetchTool()
	if err != nil {
		t.Fatal(err)
	}
	location := time.FixedZone("CST", 8*60*60)
	now := time.Date(2026, 8, 23, 23, 1, 9, 0, location)
	fixtureModel := &instructionRecordingModel{}
	agentValue, err := New(Config{
		Model: fixtureModel,
		Tools: []tool.Tool{fixtureTool, fetchTool},
		Now:   func() time.Time { return now },
	})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{
		AppName: "tuka-test", Agent: agentValue,
		SessionService: session.InMemoryService(), AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, runErr := range run.Run(
		context.Background(), "user", "session",
		genai.NewContentFromText("what time is it?", genai.RoleUser), agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatal(runErr)
		}
	}

	fixtureModel.mu.Lock()
	definitions := append([]string(nil), fixtureModel.toolDefinitions...)
	fixtureModel.mu.Unlock()
	if len(definitions) != 2 || definitions[0] != definitions[1] || !strings.Contains(definitions[0], "web_fetch") {
		t.Fatalf("tool definitions changed across loop: %v", definitions)
	}
	instructions := fixtureModel.recordedInstructions()
	if len(instructions) != 2 {
		t.Fatalf("model calls = %d, instructions = %#v", len(instructions), instructions)
	}
	if instructions[0] != instructions[1] {
		t.Fatalf("system instruction changed across tool loop:\nfirst: %q\nsecond: %q", instructions[0], instructions[1])
	}
	signatures := fixtureModel.recordedFunctionCallSignatures()
	if len(signatures) != 1 || string(signatures[0]) != "opaque-fixture-continuation" {
		t.Fatalf("function call continuation was not preserved across tool loop: %q", signatures)
	}
	calendar := calendarContext(now)
	if !strings.Contains(instructions[0], DefaultInstruction) ||
		!strings.Contains(instructions[0], "current_time") ||
		!strings.HasSuffix(strings.TrimSpace(instructions[0]), calendar) ||
		strings.Contains(instructions[0], "23:01:09") ||
		strings.Contains(instructions[0], "当前日期和时间：") {
		t.Fatalf("unexpected system instruction: %q", instructions[0])
	}
}

func TestCalendarContextFreezesPerSessionAcrossMidnightAndNextDayTurns(t *testing.T) {
	location := time.FixedZone("CST", 8*60*60)
	var mu sync.Mutex
	current := time.Date(2026, 12, 12, 23, 59, 55, 0, location)
	setNow := func(next time.Time) {
		mu.Lock()
		current = next
		mu.Unlock()
	}
	getNow := func() time.Time {
		mu.Lock()
		defer mu.Unlock()
		return current
	}

	fixtureTool, err := functiontool.New(functiontool.Config{
		Name: "fixture_tool", Description: "Advance the clock past midnight.",
	}, func(agent.Context, struct{}) (map[string]any, error) {
		setNow(time.Date(2026, 12, 13, 0, 0, 7, 0, location))
		return map[string]any{"ok": true}, nil
	})
	if err != nil {
		t.Fatal(err)
	}

	fixtureModel := &instructionRecordingModel{}
	agentValue, err := New(Config{
		Model: fixtureModel,
		Tools: []tool.Tool{fixtureTool},
		Now:   getNow,
	})
	if err != nil {
		t.Fatal(err)
	}
	sessions := session.InMemoryService()
	run, err := runner.New(runner.Config{
		AppName: "tuka-test", Agent: agentValue,
		SessionService: sessions, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}

	runTurn := func(sessionID, prompt string) {
		t.Helper()
		for _, runErr := range run.Run(
			context.Background(), "user", sessionID,
			genai.NewContentFromText(prompt, genai.RoleUser),
			agent.RunConfig{StreamingMode: agent.StreamingModeSSE},
		) {
			if runErr != nil {
				t.Fatal(runErr)
			}
		}
	}

	// Turn 1 starts before midnight and its tool call crosses into the next day.
	runTurn("session-a", "turn 1")
	// Turn 2 resumes the same session two days later; the frozen calendar must stay identical.
	setNow(time.Date(2026, 12, 14, 9, 30, 0, 0, location))
	runTurn("session-a", "turn 2")
	// A brand new session freezes the new date.
	runTurn("session-b", "fresh session")

	instructions := fixtureModel.recordedInstructions()
	if len(instructions) != 4 {
		t.Fatalf("model calls = %d, want 4", len(instructions))
	}
	day1 := calendarContext(time.Date(2026, 12, 12, 23, 59, 55, 0, location))
	day3 := calendarContext(time.Date(2026, 12, 14, 9, 30, 0, 0, location))
	if instructions[0] != instructions[1] {
		t.Fatalf("system instruction mutated across midnight within tool loop:\nbefore: %q\nafter:  %q", instructions[0], instructions[1])
	}
	if instructions[0] != instructions[2] {
		t.Fatalf("system instruction mutated on next-day turn in same session:\nturn1: %q\nturn2: %q", instructions[0], instructions[2])
	}
	if !strings.HasSuffix(strings.TrimSpace(instructions[0]), day1) {
		t.Fatalf("session-a did not freeze initial calendar %q: %q", day1, instructions[0])
	}
	if !strings.HasSuffix(strings.TrimSpace(instructions[3]), day3) {
		t.Fatalf("session-b did not freeze its own initial calendar %q: %q", day3, instructions[3])
	}
	storedA, err := sessions.Get(context.Background(), &session.GetRequest{AppName: "tuka-test", UserID: "user", SessionID: "session-a"})
	if err != nil {
		t.Fatal(err)
	}
	if got, err := storedA.Session.State().Get(calendarContextStateKey); err != nil || got != day1 {
		t.Fatalf("session-a state[%q] = %#v (err=%v), want %q", calendarContextStateKey, got, err, day1)
	}
	storedB, err := sessions.Get(context.Background(), &session.GetRequest{AppName: "tuka-test", UserID: "user", SessionID: "session-b"})
	if err != nil {
		t.Fatal(err)
	}
	if got, err := storedB.Session.State().Get(calendarContextStateKey); err != nil || got != day3 {
		t.Fatalf("session-b state[%q] = %#v (err=%v), want %q", calendarContextStateKey, got, err, day3)
	}
}

func TestBaseInstructionDocumentsCrossPlatformShellWithoutBashSession(t *testing.T) {
	if !strings.Contains(DefaultInstruction, "shell") {
		t.Fatal("base instruction is missing shell tool guidance")
	}
	if strings.Contains(DefaultInstruction, "bash_session") {
		t.Fatal("base instruction still advertises removed bash_session tool")
	}
}

func TestBuildInstructionHeadlessOmitsBrowserAndComputerAgents(t *testing.T) {
	headless := BuildInstruction(InstructionOptions{
		Headless:      true,
		BrowserAgent:  false,
		ComputerAgent: false,
	})
	for _, forbidden := range []string{
		"browser_agent",
		"computer_agent",
		"agent-browser",
		"human_takeover",
		"Microsoft Edge",
		"UI Automation",
		"运行在用户电脑上的本地",
	} {
		if strings.Contains(headless, forbidden) {
			t.Fatalf("headless instruction unexpectedly mentions %q:\n%s", forbidden, headless)
		}
	}
	for _, expected := range []string{
		"云端无头",
		"ask_user",
		"shell",
		"禁止对用户主目录",
	} {
		if !strings.Contains(headless, expected) {
			t.Fatalf("headless instruction missing %q:\n%s", expected, headless)
		}
	}
	full := BuildInstruction(InstructionOptions{
		Headless:      false,
		BrowserAgent:  true,
		ComputerAgent: true,
		CodingAgent:   true,
	})
	if full != DefaultInstruction {
		t.Fatal("full desktop options did not return DefaultInstruction")
	}
	if !strings.Contains(DefaultInstruction, "禁止对用户主目录") {
		t.Fatal("default instruction missing home-directory recursive search prohibition")
	}
}

func TestStructuredToolFailureContinuesToolLoop(t *testing.T) {
	type fixtureInput struct {
		Index int `json:"index"`
	}
	fixtureTool, err := functiontool.New(functiontool.Config{
		Name: "fixture_tool", Description: "Return a deterministic fixture failure.",
	}, func(_ agent.Context, input fixtureInput) (map[string]any, error) {
		if input.Index == 3 {
			return nil, &webtools.ToolError{
				Code: webtools.ErrorRateLimited, Operation: "fixture_tool",
				Detail: "provider rate limit exceeded", Retryable: true, StatusCode: 429,
			}
		}
		return map[string]any{"ok": true, "index": input.Index}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	fixtureModel := &instructionRecordingModel{parallelCalls: 7}
	agentValue, err := New(Config{
		Model:                fixtureModel,
		Tools:                []tool.Tool{fixtureTool},
		OnToolErrorCallbacks: []llmagent.OnToolErrorCallback{webtools.RecoverToolError},
	})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{
		AppName: "tuka-test", Agent: agentValue,
		SessionService: session.InMemoryService(), AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, runErr := range run.Run(
		context.Background(), "user", "session",
		genai.NewContentFromText("use the tool", genai.RoleUser), agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatal(runErr)
		}
	}

	responses := fixtureModel.recordedFunctionResponses()
	if len(responses) != 7 {
		t.Fatalf("model received %d function responses, want 7: %#v", len(responses), responses)
	}
	var failures int
	for _, response := range responses {
		if response["error_code"] == string(webtools.ErrorRateLimited) && response["retryable"] == true {
			failures++
		}
	}
	if failures != 1 {
		t.Fatalf("model did not receive the structured tool failure: %#v", responses)
	}
}

func TestCodingInstructionIsExplicitAndAdjacent(t *testing.T) {
	const clauses = "- 委派子代理时保持用户原始范围并写清停止条件，勿追加全量遍历等无关要求；证据足够即交付，收到 partial 仅在核心目标未满足且有新方法时继续，禁止原样重试。\n- 仅当用户明确要求使用编码子代理，或本轮用户消息以独立命令 `/coding` 开头时，才调用 coding_agent 异步分派编码任务（有已确认方案时可附 plan_artifact_id）；其他任何场景都不得主动调用 coding_agent。\n"
	for _, s := range []string{DefaultInstruction, BuildInstruction(InstructionOptions{CodingAgent: true})} {
		if strings.Count(s, clauses) != 1 {
			t.Fatal("coding delegation clauses changed")
		}
	}
	if strings.Contains(BuildInstruction(InstructionOptions{BrowserAgent: true}), "coding_agent") {
		t.Fatal("unexpected coding clause")
	}
}
