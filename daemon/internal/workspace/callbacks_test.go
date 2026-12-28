package workspace_test

import (
	"context"
	"encoding/json"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	webtools "github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/turncontext"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/skilltoolset"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// Drive actual ADK callbacks and shared file/shell services in concurrent runs.
type workspaceModel struct{}

func (*workspaceModel) Capabilities() model.Capabilities { return model.Capabilities{} }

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
			roots := []string{root}
			if i == 1 {
				roots = []string{filepath.Join(root, "missing"), root}
			}
			for _, err := range r.Run(context.Background(), "user", fmt.Sprint(i), genai.NewContentFromText(root, genai.RoleUser), agent.RunConfig{}, runner.WithStateDelta(map[string]any{workspace.RootsKey: roots})) {
				if err != nil {
					t.Error(err)
				}
			}
		}(i, root)
	}
	wg.Wait()
}

type recordingSystemModel struct {
	mu           sync.Mutex
	instructions []string
	contents     [][]*genai.Content
	nextTool     *genai.FunctionCall
}

func (*recordingSystemModel) Capabilities() model.Capabilities { return model.Capabilities{} }

func (*recordingSystemModel) Name() string { return "recording-system" }
func (m *recordingSystemModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		var sb strings.Builder
		if req.Config != nil && req.Config.SystemInstruction != nil {
			for _, p := range req.Config.SystemInstruction.Parts {
				if p != nil {
					sb.WriteString(p.Text)
				}
			}
		}
		m.mu.Lock()
		m.instructions = append(m.instructions, sb.String())
		m.contents = append(m.contents, req.Contents)
		call := m.nextTool
		m.nextTool = nil
		m.mu.Unlock()
		if call != nil {
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: call}}}}, nil)
			return
		}
		yield(&model.LLMResponse{Content: genai.NewContentFromText("ok", genai.RoleModel), TurnComplete: true}, nil)
	}
}

func TestWorkspaceRootMovedByToolAndRestored(t *testing.T) {
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	extra := filepath.Join(root, "extra")
	if err := os.Mkdir(extra, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(extra, "AGENTS.md"), []byte("extra-rule"), 0600); err != nil {
		t.Fatal(err)
	}
	skillDir := filepath.Join(extra, ".agents", "skills", "fixture")
	if err := os.MkdirAll(skillDir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(skillDir, "SKILL.md"), []byte("---\nname: fixture\ndescription: extra-skill\n---\nbody"), 0600); err != nil {
		t.Fatal(err)
	}
	input, err := plugin.New(plugin.Config{Name: "input", OnUserMessageCallback: turncontext.MarkInput})
	if err != nil {
		t.Fatal(err)
	}
	sessions := session.InMemoryService()
	loader := workspace.Loader{Fallback: t.TempDir()}
	ws, err := loader.Plugin(sessions)
	if err != nil {
		t.Fatal(err)
	}
	skills, err := skilltoolset.New(t.Context(), skilltoolset.Config{Source: loader.SkillSource(nil)})
	if err != nil {
		t.Fatal(err)
	}
	shell, err := webtools.NewShellTool(webtools.ShellServiceConfig{WorkingDirectory: loader.Fallback})
	if err != nil {
		t.Fatal(err)
	}
	files, err := webtools.NewFileTools(webtools.FileServiceConfig{WorkingDirectory: loader.Fallback, EnableApplyPatch: true})
	if err != nil {
		t.Fatal(err)
	}
	rec := &recordingSystemModel{nextTool: &genai.FunctionCall{ID: "move", Name: "shell", Args: map[string]any{"command": "mv extra moved"}}}
	a, err := llmagent.New(llmagent.Config{
		Name: "move_test", Model: rec, Tools: append(files, shell), Toolsets: []tool.Toolset{skills},
		BeforeModelCallbacks: []llmagent.BeforeModelCallback{loader.BeforeModel},
		BeforeToolCallbacks:  []llmagent.BeforeToolCallback{loader.BeforeTool},
	})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "move_test", Agent: a, SessionService: sessions,
		AutoCreateSession: true, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{input, ws}}})
	if err != nil {
		t.Fatal(err)
	}
	run := func(opts ...runner.RunOption) {
		t.Helper()
		for _, err := range r.Run(t.Context(), "u", "s", genai.NewContentFromText("continue", genai.RoleUser), agent.RunConfig{}, opts...) {
			if err != nil {
				t.Fatal(err)
			}
		}
	}
	run(runner.WithStateDelta(map[string]any{workspace.RootsKey: []any{root, extra}}))
	if len(rec.instructions) != 2 || !strings.Contains(rec.instructions[0], "extra-rule") ||
		!strings.Contains(rec.instructions[0], "extra-skill") || rec.instructions[1] != rec.instructions[0] {
		t.Fatal("moving an extra root changed the frozen instructions or skill catalog")
	}
	moved := rec.contents[1]
	last := moved[len(moved)-1]
	if len(moved) < 3 || moved[len(moved)-2].Parts[0].FunctionResponse == nil || last.Role != genai.RoleUser ||
		!strings.Contains(last.Parts[0].Text, fmt.Sprintf("unavailable=[%q]", extra)) ||
		!strings.Contains(last.Parts[0].Text, "not a user request") {
		t.Fatal("missing workspace notice immediately after tool result")
	}
	run()
	if rec.instructions[2] != rec.instructions[0] || len(rec.contents[2]) != len(moved)+2 ||
		rec.contents[2][len(moved)-1].Parts[0].Text != last.Parts[0].Text {
		t.Fatal("unchanged availability duplicated or lost the notice on replay")
	}
	if err := os.Rename(filepath.Join(root, "moved"), extra); err != nil {
		t.Fatal(err)
	}
	run()
	raw := rec.contents[3]
	ordered := turncontext.ForModel(raw)
	n := len(raw)
	if rec.instructions[3] != rec.instructions[0] || raw[n-2].Parts[0].Text != "continue" ||
		!strings.Contains(ordered[n-2].Parts[0].Text, fmt.Sprintf("Restored: %q", extra)) || ordered[n-1].Parts[0].Text != "continue" {
		t.Fatal("restoration should only precede the new input in the model view")
	}
	rec.nextTool = &genai.FunctionCall{ID: "patch", Name: "apply_patch", Args: map[string]any{"patch": "*** Begin Patch\n*** Add File: marker.txt\n+ok\n*** End Patch"}}
	primary := filepath.Join(root, "missing")
	run(runner.WithStateDelta(map[string]any{workspace.RootsKey: []string{primary, root}}))
	if b, err := os.ReadFile(filepath.Join(root, "marker.txt")); err != nil || string(b) != "ok\n" {
		t.Fatalf("patch did not use first available root: %q, %v", b, err)
	}
	initial := turncontext.ForModel(rec.contents[4])
	if !strings.Contains(initial[len(initial)-2].Parts[0].Text, fmt.Sprintf("cwd=%q", root)) || strings.Contains(rec.instructions[4], primary) {
		t.Fatal("initial missing root should be reported separately from the frozen prompt")
	}
	if err := os.Mkdir(primary, 0700); err != nil {
		t.Fatal(err)
	}
	run()
	restored := turncontext.ForModel(rec.contents[6])
	if !strings.Contains(restored[len(restored)-2].Parts[0].Text, fmt.Sprintf("cwd=%q", primary)) || rec.instructions[6] != rec.instructions[4] {
		t.Fatal("primary root restoration should update the cwd without rewriting the prompt")
	}
}

func TestWorkspaceSnapshotFreezesPromptAndSkillsUntilCompactionOrRootChange(t *testing.T) {
	home := t.TempDir()
	root1, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	root2, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	writeFile := func(path, data string) {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(data), 0600); err != nil {
			t.Fatal(err)
		}
	}
	writeFile(filepath.Join(root1, "AGENTS.md"), "rule-v1")
	writeFile(filepath.Join(root2, "AGENTS.md"), "rule-root2")
	writeFile(filepath.Join(home, ".agents", "skills", "alpha", "SKILL.md"), "---\nname: alpha\ndescription: alpha v1\n---\nALPHA_BODY")

	sessions := session.InMemoryService()
	loader := workspace.Loader{Home: home, Fallback: root1}
	wsPlugin, err := loader.Plugin(sessions)
	if err != nil {
		t.Fatal(err)
	}
	skillTS, err := skilltoolset.New(t.Context(), skilltoolset.Config{Source: loader.SkillSource(nil)})
	if err != nil {
		t.Fatal(err)
	}
	rec := &recordingSystemModel{}
	a, err := llmagent.New(llmagent.Config{
		Name:                 "freeze_test",
		Model:                rec,
		Toolsets:             []tool.Toolset{skillTS},
		BeforeModelCallbacks: []llmagent.BeforeModelCallback{loader.BeforeModel},
	})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{
		AppName:           "freeze_test",
		Agent:             a,
		SessionService:    sessions,
		AutoCreateSession: true,
		PluginConfig:      runner.PluginConfig{Plugins: []*plugin.Plugin{wsPlugin}},
	})
	if err != nil {
		t.Fatal(err)
	}
	runTurn := func(text string, opts ...runner.RunOption) {
		t.Helper()
		for _, runErr := range r.Run(t.Context(), "u", "s", genai.NewContentFromText(text, genai.RoleUser), agent.RunConfig{}, opts...) {
			if runErr != nil {
				t.Fatal(runErr)
			}
		}
	}

	// Turn 1: freezes initial AGENTS.md and skill catalog.
	runTurn("turn1")
	if len(rec.instructions) != 1 || !strings.Contains(rec.instructions[0], "rule-v1") || !strings.Contains(rec.instructions[0], "alpha v1") {
		t.Fatalf("turn 1 instruction unexpected: %q", rec.instructions)
	}

	// Mutate AGENTS.md and add a new skill on disk mid-session.
	writeFile(filepath.Join(root1, "AGENTS.md"), "rule-v2")
	writeFile(filepath.Join(home, ".agents", "skills", "beta", "SKILL.md"), "---\nname: beta\ndescription: beta added\n---\nBETA_BODY")

	// Turn 2: SystemInstruction must remain byte-for-byte identical to Turn 1.
	runTurn("turn2")
	if rec.instructions[1] != rec.instructions[0] {
		t.Fatalf("SystemInstruction mutated mid-session:\nturn1=%q\nturn2=%q", rec.instructions[0], rec.instructions[1])
	}

	// Simulate context compaction event in the session.
	got, err := sessions.Get(t.Context(), &session.GetRequest{AppName: "freeze_test", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	var snapshotEvents int
	for e := range got.Session.Events().All() {
		if workspace.IsSnapshot(e) {
			snapshotEvents++
		}
	}
	if snapshotEvents != 1 {
		t.Fatalf("expected 1 snapshot event before compaction, got %d", snapshotEvents)
	}
	comp := session.NewEvent(t.Context(), "compaction-1")
	comp.Author = "system"
	comp.Actions.Compaction = &session.EventCompaction{CompactedContent: genai.NewContentFromText("summary", genai.RoleModel)}
	if err := sessions.AppendEvent(t.Context(), got.Session, comp); err != nil {
		t.Fatal(err)
	}

	// Turn 3 (after compaction): refreshes both AGENTS.md and skill catalog.
	runTurn("turn3")
	if !strings.Contains(rec.instructions[2], "rule-v2") || !strings.Contains(rec.instructions[2], "beta added") || strings.Contains(rec.instructions[2], "rule-v1") {
		t.Fatalf("turn 3 after compaction did not refresh snapshot: %q", rec.instructions[2])
	}

	// Turn 4 (workspace roots changed): refreshes to root2.
	runTurn("turn4", runner.WithStateDelta(map[string]any{workspace.RootsKey: []string{root2}}))
	if !strings.Contains(rec.instructions[3], "rule-root2") || strings.Contains(rec.instructions[3], "rule-v2") {
		t.Fatalf("turn 4 after root change did not refresh snapshot: %q", rec.instructions[3])
	}
}

func TestLegacySnapshotKeepsPrefixWhenAdditionalRootDisappears(t *testing.T) {
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	bound := []string{root, filepath.Join(root, "missing")}
	legacy, err := json.Marshal(map[string]any{"roots": bound, "prompt": "frozen legacy instructions"})
	if err != nil {
		t.Fatal(err)
	}
	sessions := session.InMemoryService()
	loader := workspace.Loader{Fallback: root}
	ws, err := loader.Plugin(sessions)
	if err != nil {
		t.Fatal(err)
	}
	rec := &recordingSystemModel{}
	a, err := llmagent.New(llmagent.Config{Name: "legacy", Model: rec, BeforeModelCallbacks: []llmagent.BeforeModelCallback{loader.BeforeModel}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "legacy", Agent: a, SessionService: sessions,
		AutoCreateSession: true, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{ws}}})
	if err != nil {
		t.Fatal(err)
	}
	state := map[string]any{workspace.RootsKey: bound, "_tukeWorkspaceContextV1": string(legacy)}
	for _, err := range r.Run(t.Context(), "u", "s", genai.NewContentFromText("continue", genai.RoleUser), agent.RunConfig{}, runner.WithStateDelta(state)) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if len(rec.instructions) != 1 || !strings.Contains(rec.instructions[0], "frozen legacy instructions") || len(rec.contents[0]) != 2 ||
		!strings.Contains(rec.contents[0][1].Parts[0].Text, "[Tuka workspace update") {
		t.Fatal("upgrading the snapshot rewrote the system prompt or missed a root transition")
	}
}
