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

func TestComputerRunnerContinuesPastFormerCheckpoints(t *testing.T) {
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
	// The default runner must also pass the former 150-call limit.
	for i := 0; i < 151; i++ {
		m.responses = append(m.responses, &model.LLMResponse{Content: &genai.Content{Role: "model", Parts: []*genai.Part{
			genai.NewPartFromFunctionCall("computer_ctl", map[string]any{"args": []any{"snapshot", "--window", "42"}}),
		}}})
	}
	m.responses = append(m.responses, &model.LLMResponse{Content: genai.NewContentFromText("Account override = 42", "model")})
	sessions := session.InMemoryService()
	controls := controlrun.New()
	r, err := NewTaskRunner(ToolConfig{ControlRuns: controls, Manager: mgr, Model: m, SessionService: sessions, RunLogDir: t.TempDir()})
	if err != nil {
		t.Fatal(err)
	}
	out, err := r.Run(context.Background(), "test", ComputerAgentInput{Task: "Read the account override"})
	if err != nil {
		t.Fatal(err)
	}
	if m.hasDeadline || m.maxOutput != 0 {
		t.Fatalf("computer worker has a deadline or output limit: %v/%d", m.hasDeadline, m.maxOutput)
	}
	if commands != 151 || out.Steps != 151 || out.Partial || out.StopReason != "" || !strings.Contains(out.Summary, "Account override = 42") || m.calls != 152 {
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
