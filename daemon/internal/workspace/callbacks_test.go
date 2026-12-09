package workspace_test

import (
	"context"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	webtools "github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

// Drive actual ADK callbacks and shared file/shell services in concurrent runs.
type workspaceModel struct{}

func (*workspaceModel) Name() string { return "workspace-test" }
func (*workspaceModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		root := ""
		for _, content := range req.Contents {
			if content.Role == genai.RoleUser {
				for _, p := range content.Parts {
					if p.Text != "" {
						root = p.Text
						break
					}
				}
			}
		}
		prompt := ""
		for _, p := range req.Config.SystemInstruction.Parts {
			prompt += p.Text
		}
		if !strings.Contains(prompt, "rule:"+root) {
			yield(nil, fmt.Errorf("missing session instructions for %s", root))
			return
		}
		if !strings.Contains(prompt, "Default working directory (cwd): "+root+"\n") ||
			strings.Contains(prompt, "Additional project directories") {
			yield(nil, fmt.Errorf("wrong single-workspace prompt for %s", root))
			return
		}
		results := map[string]string{}
		for _, content := range req.Contents {
			for _, p := range content.Parts {
				if p.FunctionResponse != nil {
					results[p.FunctionResponse.Name] = fmt.Sprint(p.FunctionResponse.Response)
				}
			}
		}
		if len(results) == 0 {
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				{FunctionCall: &genai.FunctionCall{ID: "read", Name: "Read", Args: map[string]any{"path": "marker.txt"}}},
				{FunctionCall: &genai.FunctionCall{ID: "shell", Name: "shell", Args: map[string]any{"command": "pwd"}}},
			}}}, nil)
			return
		}
		for _, name := range []string{"Read", "shell"} {
			if !strings.Contains(results[name], root) {
				yield(nil, fmt.Errorf("%s used wrong workspace: %s, expected %s", name, results[name], root))
				return
			}
		}
		yield(&model.LLMResponse{Content: genai.NewContentFromText("verified", genai.RoleModel), TurnComplete: true}, nil)
	}
}

func TestConcurrentTasksUseOwnWorkspaceForPromptFilesAndShell(t *testing.T) {
	fallback := t.TempDir()
	files, err := webtools.NewFileTools(webtools.FileServiceConfig{WorkingDirectory: fallback})
	if err != nil {
		t.Fatal(err)
	}
	shellTool, err := webtools.NewShellTool(webtools.ShellServiceConfig{WorkingDirectory: fallback})
	if err != nil {
		t.Fatal(err)
	}
	loader := workspace.Loader{Fallback: fallback}
	a, err := agentapp.New(agentapp.Config{Model: &workspaceModel{}, Tools: append(files, []tool.Tool{shellTool}...), BeforeModelCallbacks: []llmagent.BeforeModelCallback{loader.BeforeModel}, BeforeToolCallbacks: []llmagent.BeforeToolCallback{loader.BeforeTool}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "workspace", Agent: a, SessionService: session.InMemoryService(), AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	for i := 0; i < 2; i++ {
		root, err := filepath.EvalSymlinks(t.TempDir())
		if err != nil {
			t.Fatal(err)
		}
		for name, data := range map[string]string{"marker.txt": root, "AGENTS.md": "rule:" + root} {
			if err := os.WriteFile(filepath.Join(root, name), []byte(data), 0600); err != nil {
				t.Fatal(err)
			}
		}
		wg.Add(1)
		go func(i int, root string) {
			defer wg.Done()
			for _, err := range r.Run(context.Background(), "user", fmt.Sprint(i), genai.NewContentFromText(root, genai.RoleUser), agent.RunConfig{}, runner.WithStateDelta(map[string]any{workspace.RootsKey: []string{root}})) {
				if err != nil {
					t.Error(err)
				}
			}
		}(i, root)
	}
	wg.Wait()
}
