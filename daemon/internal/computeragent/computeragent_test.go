package computeragent

import (
	"context"
	"encoding/json"
	"iter"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

func TestValidateSubagentCLIArgs(t *testing.T) {
	t.Parallel()

	got, err := validateSubagentCLIArgs([]string{"win-ctl.exe", "windows", "--app", "tuka"})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if len(got) != 3 || got[0] != "windows" || got[2] != "tuka" {
		t.Fatalf("unexpected cleaned args: %#v", got)
	}

	if _, err := validateSubagentCLIArgs([]string{"mcp"}); err == nil {
		t.Fatalf("expected mcp subcommand to be blocked")
	}
	if _, err := validateSubagentCLIArgs([]string{"click", "--window", "123", "@e1", "--allow-sensitive"}); err == nil {
		t.Fatalf("expected --allow-sensitive to be blocked")
	}
	if _, err := validateSubagentCLIArgs(nil); err == nil {
		t.Fatalf("expected empty args error")
	}
}

func TestNormalizeScreenshotArgs(t *testing.T) {
	t.Parallel()

	dir := t.TempDir()
	args, shot := normalizeScreenshotArgs([]string{"screenshot", "--window", "42", "--grid"}, dir, 3)
	want := filepath.Join(dir, "shot-3.png")
	if shot != want {
		t.Fatalf("screenshot path = %q, want %q", shot, want)
	}
	if len(args) < 2 || args[len(args)-2] != "-o" || args[len(args)-1] != want {
		t.Fatalf("unexpected normalized args: %#v", args)
	}

	args2, shot2 := normalizeScreenshotArgs([]string{"click", "--window", "42", "@e1", "--screenshot", "after.png"}, dir, 4)
	want2 := filepath.Join(dir, "after.png")
	if shot2 != want2 || args2[len(args2)-1] != want2 {
		t.Fatalf("unexpected click screenshot normalization: args=%#v shot=%q", args2, shot2)
	}
}

func TestResolveBinaryPrefersAdjacentExecutable(t *testing.T) {
	t.Parallel()

	dir := t.TempDir()
	fakeExe := filepath.Join(dir, "tukad.exe")
	fakeBin := filepath.Join(dir, "win-ctl.exe")
	if err := os.WriteFile(fakeBin, []byte("stub"), 0o600); err != nil {
		t.Fatalf("write stub binary: %v", err)
	}

	mgr := NewManager(ManagerConfig{
		goos:           "windows",
		executablePath: func() (string, error) { return fakeExe, nil },
		homeDir:        func() (string, error) { return t.TempDir(), nil },
		workingDir:     func() (string, error) { return t.TempDir(), nil },
		lookPath:       func(string) (string, error) { return "", os.ErrNotExist },
	})

	resolved, err := mgr.ResolveBinary()
	if err != nil {
		t.Fatalf("ResolveBinary error: %v", err)
	}
	if resolved != fakeBin {
		t.Fatalf("resolved = %q, want %q", resolved, fakeBin)
	}
}

type scriptedModel struct {
	mu        sync.Mutex
	responses []*adkmodel.LLMResponse
	calls     int
}

func (m *scriptedModel) Name() string { return "scripted-test-model" }

func (m *scriptedModel) GenerateContent(_ context.Context, _ *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		m.mu.Lock()
		idx := m.calls
		m.calls++
		var resp *adkmodel.LLMResponse
		if idx < len(m.responses) {
			resp = m.responses[idx]
		}
		m.mu.Unlock()
		if resp == nil {
			yield(&adkmodel.LLMResponse{
				Content: genai.NewContentFromText("done", genai.RoleModel),
			}, nil)
			return
		}
		yield(resp, nil)
	}
}

func TestComputerAgentSubagentEndToEnd(t *testing.T) {
	t.Parallel()

	binDir := t.TempDir()
	fakeBin := filepath.Join(binDir, "win-ctl.exe")
	if err := os.WriteFile(fakeBin, []byte("stub"), 0o600); err != nil {
		t.Fatalf("write stub binary: %v", err)
	}

	var invoked [][]string
	mgr := NewManager(ManagerConfig{
		goos:       "windows",
		ControlBin: fakeBin,
		runCLICommandFn: func(_ context.Context, _ string, args []string) (cliExecResult, error) {
			invoked = append(invoked, append([]string(nil), args...))
			switch args[0] {
			case "windows":
				return cliExecResult{Stdout: `[{"windowId":999,"appName":"tuka","title":"Tuka"}]`}, nil
			case "snapshot":
				return cliExecResult{Stdout: `{"nodeCount":1,"nodes":[{"ref":"@e1","role":"Button","title":"设置"}]}`}, nil
			case "screenshot":
				return cliExecResult{Stdout: `{"path":"ok.png","width":800,"height":600}`}, nil
			default:
				return cliExecResult{Stdout: `{"ok":true}`}, nil
			}
		},
	})

	subModel := &scriptedModel{
		responses: []*adkmodel.LLMResponse{
			{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{
						genai.NewPartFromFunctionCall("computer_ctl", map[string]any{
							"args": []any{"windows", "--app", "tuka"},
						}),
					},
				},
			},
			{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{
						genai.NewPartFromFunctionCall("computer_ctl", map[string]any{
							"args": []any{"screenshot", "--window", "999", "--grid"},
						}),
					},
				},
			},
			{
				Content: genai.NewContentFromText("已后台定位并截取 Tuka 窗口（windowId=999）。", genai.RoleModel),
			},
		},
	}

	var progressActions []string
	compTool, err := NewTool(ToolConfig{
		Manager: mgr,
		Model:   subModel,
		OnProgress: func(_, _, _ string, _ int, action string) {
			progressActions = append(progressActions, action)
		},
	})
	if err != nil {
		t.Fatalf("NewTool error: %v", err)
	}

	parentModel := &scriptedModel{
		responses: []*adkmodel.LLMResponse{
			{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{
						genai.NewPartFromFunctionCall(ToolName, map[string]any{
							"task": "查看 Tuka 窗口并后台截图",
							"app":  "tuka",
						}),
					},
				},
			},
			{
				Content: genai.NewContentFromText("任务已完成。", genai.RoleModel),
			},
		},
	}

	parentAgent, err := llmagent.New(llmagent.Config{
		Name:  "test_parent",
		Model: parentModel,
		Tools: []adktool.Tool{compTool},
		Mode:  llmagent.ModeChat,
	})
	if err != nil {
		t.Fatalf("llmagent.New error: %v", err)
	}
	r, err := runner.New(runner.Config{
		AppName:           "tuka_test",
		Agent:             parentAgent,
		SessionService:    session.InMemoryService(),
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New error: %v", err)
	}

	var toolOutput ComputerAgentOutput
	for ev, runErr := range r.Run(context.Background(), "u1", "s1", genai.NewContentFromText("帮我看下 Tuka 界面", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("runner.Run error: %v", runErr)
		}
		if ev == nil || ev.LLMResponse.Content == nil {
			continue
		}
		for _, part := range ev.LLMResponse.Content.Parts {
			if part != nil && part.FunctionResponse != nil && part.FunctionResponse.Name == ToolName {
				raw, _ := json.Marshal(part.FunctionResponse.Response)
				_ = json.Unmarshal(raw, &toolOutput)
			}
		}
	}

	if len(invoked) != 2 {
		t.Fatalf("expected 2 CLI invocations, got %d (%#v)", len(invoked), invoked)
	}
	if !strings.Contains(toolOutput.Summary, "999") {
		t.Fatalf("unexpected summary: %q", toolOutput.Summary)
	}
	if toolOutput.Steps != 2 || len(toolOutput.Screenshots) != 1 {
		t.Fatalf("unexpected tool output: %+v", toolOutput)
	}
	if len(progressActions) != 2 || progressActions[0] != "windows" || progressActions[1] != "screenshot" {
		t.Fatalf("unexpected progress actions: %#v", progressActions)
	}
}
