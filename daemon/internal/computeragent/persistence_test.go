package computeragent

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/controlrun"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

func TestComputerInterruptedSessionSurvivesRestart(t *testing.T) {
	for _, name := range []string{"call_limit", "cancelled", "takeover"} {
		cancelRun := name != "call_limit"
		t.Run(name, func(t *testing.T) {
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			databasePath := filepath.Join(t.TempDir(), "sessions.db")
			services, err := tukaruntime.NewPersistentServices(ctx, databasePath)
			if err != nil {
				t.Fatal(err)
			}
			defer services.Close()
			bin := filepath.Join(t.TempDir(), "win-ctl.exe")
			if err := os.WriteFile(bin, []byte("stub"), 0o600); err != nil {
				t.Fatal(err)
			}
			commands := 0
			controls := controlrun.New()
			manager := NewManager(ManagerConfig{goos: "windows", ControlBin: bin, runCLICommandFn: func(ctx context.Context, _ string, _ []string) (cliExecResult, error) {
				commands++
				if cancelRun {
					if name == "takeover" {
						controls.TakeoverActive()
					} else {
						cancel()
					}
					if ctx.Err() == nil {
						t.Error("desktop command did not receive cancellation")
					}
					return cliExecResult{}, ctx.Err()
				}
				return cliExecResult{Stdout: "PRIVATE_UI_TREE"}, nil
			}})
			subModel := &scriptedModel{responses: []*adkmodel.LLMResponse{
				{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "ctl-1", Name: "computer_ctl", Args: map[string]any{"args": []any{"snapshot", "--window", "42"}}}}}}},
				{Content: genai.NewContentFromText("completed the snapshot; handoff", genai.RoleModel)},
			}}
			delegate, err := NewTool(ToolConfig{ControlRuns: controls, Manager: manager, Model: subModel, SessionService: services.Sessions, RunLogDir: t.TempDir(), MaxLLMCalls: 1})
			if err != nil {
				t.Fatal(err)
			}
			parentModel := &scriptedModel{responses: []*adkmodel.LLMResponse{{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "delegate-1", Name: ToolName, Args: map[string]any{"task": "inspect window 42"}}}}}}}}
			parent, err := llmagent.New(llmagent.Config{Name: "parent", Model: parentModel, Tools: []adktool.Tool{delegate}})
			if err != nil {
				t.Fatal(err)
			}
			r, err := runner.New(runner.Config{AppName: "main", Agent: parent, SessionService: services.Sessions, AutoCreateSession: true})
			if err != nil {
				t.Fatal(err)
			}
			for _, runErr := range r.Run(ctx, "user", "parent", genai.NewContentFromText("inspect", genai.RoleUser), agent.RunConfig{}) {
				if runErr != nil && !cancelRun {
					t.Fatal(runErr)
				}
			}
			runs := controls.Snapshot("user").Runs
			if len(runs) != 1 || runs[0].Status != map[string]string{"call_limit": "partial", "cancelled": "cancelled", "takeover": "handed_over"}[name] {
				t.Fatalf("unexpected control run state: %+v", runs)
			}
			if name == "takeover" && ctx.Err() != nil {
				t.Fatal("takeover cancelled the parent conversation")
			}
			wantModels := 2
			wantStatus := "partial"
			if cancelRun {
				wantModels = 1
				wantStatus = "cancelled"
			}
			if commands != 1 || subModel.calls != wantModels {
				t.Fatalf("extra operations after stop: commands=%d model_calls=%d", commands, subModel.calls)
			}
			if err := services.Close(); err != nil {
				t.Fatal(err)
			}
			reopened, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
			if err != nil {
				t.Fatal(err)
			}
			defer reopened.Close()
			children, err := reopened.Sessions.List(context.Background(), &session.ListRequest{AppName: SubagentName, UserID: "user"})
			if err != nil {
				t.Fatal(err)
			}
			if len(children.Sessions) != 1 {
				t.Fatalf("child session lost: %d", len(children.Sessions))
			}
			child, err := reopened.Sessions.Get(context.Background(), &session.GetRequest{AppName: SubagentName, UserID: "user", SessionID: children.Sessions[0].ID()})
			if err != nil {
				t.Fatal(err)
			}
			state, err := child.Session.State().Get("subagent_run")
			if err != nil {
				t.Fatal(err)
			}
			meta := state.(map[string]any)
			if meta["status"] != wantStatus || meta["parent_call_id"] != "delegate-1" {
				t.Fatalf("bad terminal state: %+v", meta)
			}
			answered := false
			summarized := false
			for event := range child.Session.Events().All() {
				if event.Content == nil {
					continue
				}
				for _, p := range event.Content.Parts {
					if p.FunctionResponse != nil && p.FunctionResponse.ID == "ctl-1" {
						answered = true
					}
					if strings.Contains(p.Text, "handoff") {
						summarized = true
					}
				}
			}
			if !answered || summarized == cancelRun {
				t.Fatalf("incomplete history: answered=%v summarized=%v", answered, summarized)
			}
			log, err := os.ReadFile(meta["trace_path"].(string))
			if err != nil {
				t.Fatal(err)
			}
			lines := strings.Split(strings.TrimSpace(string(log)), "\n")
			var end struct {
				Type string         `json:"type"`
				Data map[string]any `json:"data"`
			}
			if err := json.Unmarshal([]byte(lines[len(lines)-1]), &end); err != nil {
				t.Fatal(err)
			}
			if end.Type != "run_end" || end.Data["status"] != wantStatus || end.Data["model_calls"] != float64(wantModels) {
				t.Fatalf("journal disagrees with session: %+v", end)
			}
		})
	}
}

func TestComputerExplicitScreenshotsNeverOverwrite(t *testing.T) {
	root := t.TempDir()
	seen := map[string]bool{}
	for _, run := range []string{"run-1", "run-2"} {
		dir := filepath.Join(root, run, "screenshots")
		for i, args := range [][]string{
			{"screenshot", "--out", filepath.Join(root, "same.png")},
			{"capture", "--out=same.png"},
			{"screenshot", "-o=same.png"},
			{"screenshot", "same.png"},
			{"click", "--window", "42", "@e1", "--screenshot", "same.png"},
			{"click", "--window", "42", "@e1", "--screenshot=same.png"},
		} {
			_, path := normalizeScreenshotArgs(args, dir, i+1)
			if filepath.Dir(path) != dir || seen[path] {
				t.Fatalf("unsafe screenshot path: %s", path)
			}
			seen[path] = true
		}
	}
}
