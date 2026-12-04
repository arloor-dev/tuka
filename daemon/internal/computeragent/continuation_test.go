package computeragent

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/controlrun"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestComputerWorkerContinuesPastFormerCheckpoints(t *testing.T) {
	bin := filepath.Join(t.TempDir(), "win-ctl.exe")
	if err := os.WriteFile(bin, []byte("stub"), 0o600); err != nil {
		t.Fatal(err)
	}
	commands := 0
	mgr := NewManager(ManagerConfig{goos: "windows", ControlBin: bin, runCLICommandFn: func(context.Context, string, []string) (cliExecResult, error) {
		commands++
		return cliExecResult{Stdout: "@e1 textfield Account override val=42"}, nil
	}})
	m := &scriptedModel{}
	// Identical observations used to trigger mandatory reports at 8 and 16 calls.
	// Completion is now decided by the agent, within the overall call/time limits.
	for i := 0; i < 24; i++ {
		m.responses = append(m.responses, &model.LLMResponse{Content: &genai.Content{Role: "model", Parts: []*genai.Part{
			genai.NewPartFromFunctionCall("computer_ctl", map[string]any{"args": []any{"snapshot", "--window", "42"}}),
		}}})
	}
	m.responses = append(m.responses, &model.LLMResponse{Content: genai.NewContentFromText("Account override = 42", "model")})
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	sessions := session.InMemoryService()
	controls := controlrun.New()
	r, err := NewTaskRunner(ToolConfig{WorkerExecutable: exe, MaxLLMCalls: 150, ControlRuns: controls, Manager: mgr, Model: m, SessionService: sessions, RunLogDir: t.TempDir()})
	if err != nil {
		t.Fatal(err)
	}
	out, err := r.Run(context.Background(), "test", ComputerAgentInput{Task: "Read the account override"})
	if err != nil {
		t.Fatal(err)
	}
	if commands != 24 || out.Steps != 24 || out.Partial || out.StopReason != "" || !strings.Contains(out.Summary, "Account override = 42") || m.calls != 25 {
		t.Fatalf("unexpected interruption: commands=%d calls=%d output=%+v", commands, m.calls, out)
	}
	stored, err := sessions.Get(context.Background(), &session.GetRequest{AppName: SubagentName, UserID: "test", SessionID: out.RunID})
	if err != nil {
		t.Fatal(err)
	}
	state, err := stored.Session.State().Get("subagent_run")
	if err != nil {
		t.Fatal(err)
	}
	if state.(map[string]any)["status"] != "completed" || controls.Snapshot("test").Runs[0].Status != "completed" {
		t.Fatalf("terminal state disagrees with result: %v", state)
	}
}
