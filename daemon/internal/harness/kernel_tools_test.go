package harness

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// A fixed verification command is the only command this model can emit.
// User files, real agents, background jobs and user Git configuration are
// never part of the test repository.
type codingScript struct {
	dir      string
	stale    bool
	receipts []string
	step     int
	tools    []string
}

func (*codingScript) Name() string                     { return "fixture" }
func (*codingScript) Capabilities() model.Capabilities { return model.Capabilities{} }
func (m *codingScript) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		var names []string
		for _, group := range req.Config.Tools {
			for _, fn := range group.FunctionDeclarations {
				names = append(names, fn.Name)
			}
		}
		if !slices.Equal(names, m.tools) {
			yield(nil, errors.New("declaration order changed"))
			return
		}
		if m.step > 0 {
			prev := req.Contents[len(req.Contents)-1]
			if len(prev.Parts) != 1 || prev.Parts[0].FunctionResponse == nil {
				yield(nil, errors.New("missing previous result"))
				return
			}
			fr := prev.Parts[0].FunctionResponse
			if fr.ID != fmt.Sprintf("call_%d", m.step) {
				yield(nil, errors.New("mismatched call"))
				return
			}
			m.receipts = append(m.receipts, fr.Name)
			body, _ := json.Marshal(fr.Response)
			hasError := fr.Response["error"] != nil && fr.Response["error"] != ""
			ok := false
			switch fr.Name {
			case "Grep":
				ok = !hasError && bytes.Contains(body, []byte("fixture.txt"))
			case "Read":
				ok = !hasError && bytes.Contains(body, []byte("broken"))
				if m.stale {
					if err := os.WriteFile(filepath.Join(m.dir, "fixture.txt"), []byte("external\nbroken\n"), 0600); err != nil {
						yield(nil, err)
						return
					}
				}
			case "Edit":
				ok = hasError == m.stale && (m.stale || bytes.Contains(body, []byte(`"replacements":1`)))
			case "apply_patch":
				ok = !hasError && bytes.Contains(body, []byte("check.txt"))
			case "shell":
				ok = !hasError && bytes.Contains(body, []byte(`"exit_code":0`)) && bytes.Contains(body, []byte("verified"))
			}
			if !ok {
				yield(nil, fmt.Errorf("bad %s result: %s", fr.Name, body))
				return
			}
		}
		m.step++
		var name string
		var args map[string]any
		switch m.step {
		case 1:
			name = "Grep"
			args = map[string]any{"pattern": "broken", "glob": "*.txt"}
		case 2:
			name = "Read"
			args = map[string]any{"path": "fixture.txt"}
		case 3:
			name = "Edit"
			args = map[string]any{"path": "fixture.txt", "old_string": "broken", "new_string": "fixed"}
		case 4:
			name = "apply_patch"
			args = map[string]any{"patch": "*** Begin Patch\n*** Add File: check.txt\n+fixed\n*** End Patch"}
		case 5:
			name = "shell"
			command := "test \"$(cat fixture.txt)\" = fixed && cmp fixture.txt check.txt && printf verified"
			if runtime.GOOS == "windows" {
				command = "if ((Get-Content -Raw fixture.txt).Trim() -ne 'fixed' -or (Get-Content -Raw check.txt).Trim() -ne 'fixed') { exit 2 }; Write-Output verified"
			}
			args = map[string]any{"command": command, "timeout_seconds": 10}
		}
		content := genai.NewContentFromText("verified", genai.RoleModel)
		if m.stale && m.step == 4 {
			content = genai.NewContentFromText("conflict", genai.RoleModel)
		} else if name != "" {
			content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: fmt.Sprintf("call_%d", m.step), Name: name, Args: args}}}}
		}
		yield(&model.LLMResponse{Content: content, TurnComplete: true}, nil)
	}
}

func TestHarnessIsolatedCodingTurn(t *testing.T) {
	for _, stale := range []bool{false, true} {
		t.Run(fmt.Sprintf("stale=%t", stale), func(t *testing.T) {
			dir := t.TempDir()
			// Empty templates and an isolated config prevent hooks and filters.
			template := t.TempDir()
			git := func(args ...string) []byte {
				cmd := exec.Command("git", args...)
				cmd.Dir = dir
				cmd.Env = []string{"HOME=" + dir, "PATH=" + os.Getenv("PATH"), "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL=" + os.DevNull, "SYSTEMROOT=" + os.Getenv("SYSTEMROOT")}
				raw, err := cmd.CombinedOutput()
				if err != nil {
					t.Fatalf("git %s: %v", args[0], err)
				}
				return raw
			}
			git("init", "--quiet", "--template="+template)
			for file, text := range map[string]string{"fixture.txt": "broken\n", "note.md": "preexisting change\n"} {
				if err := os.WriteFile(filepath.Join(dir, file), []byte(text), 0600); err != nil {
					t.Fatal(err)
				}
			}
			git("add", "--", "fixture.txt")
			all, err := tools.NewFileTools(tools.FileServiceConfig{WorkingDirectory: dir, EnableApplyPatch: true})
			if err != nil {
				t.Fatal(err)
			}
			shell, err := tools.NewShellTool(tools.ShellServiceConfig{WorkingDirectory: dir})
			if err != nil {
				t.Fatal(err)
			}
			all = append(all, shell)
			m := &codingScript{dir: dir, stale: stale, tools: []string{"Read", "Write", "Edit", "Grep", "Glob", "apply_patch", "shell"}}
			root, err := agentapp.New(agentapp.Config{Model: m, Tools: all})
			if err != nil {
				t.Fatal(err)
			}
			run, err := runner.New(runner.Config{AppName: "fixture", Agent: root, SessionService: session.InMemoryService(), AutoCreateSession: true})
			if err != nil {
				t.Fatal(err)
			}
			var final string
			for e, err := range run.Run(t.Context(), "u", "sid", genai.NewContentFromText("fixture", genai.RoleUser), agent.RunConfig{MaxLLMCalls: 6}) {
				if err != nil {
					t.Fatal(err)
				}
				if e.IsFinalResponse() {
					final = e.Content.Parts[0].Text
				}
			}
			data, err := os.ReadFile(filepath.Join(dir, "fixture.txt"))
			if err != nil {
				t.Fatal(err)
			}
			note, err := os.ReadFile(filepath.Join(dir, "note.md"))
			if err != nil || string(note) != "preexisting change\n" {
				t.Fatal("unrelated edit touched")
			}
			check, err := os.ReadFile(filepath.Join(dir, "check.txt"))
			want := []string{"Grep", "Read", "Edit", "apply_patch", "shell"}
			if stale {
				want = want[:3]
				if string(data) != "external\nbroken\n" || !os.IsNotExist(err) || final != "conflict" {
					t.Fatal("stale edit was not rejected cleanly")
				}
			} else if err != nil || string(data) != "fixed\n" || !bytes.Equal(data, check) || final != "verified" {
				t.Fatal("incorrect final files or status")
			}
			diff := git("diff", "--no-ext-diff", "--no-color", "--", "fixture.txt")
			if len(diff) == 0 || !slices.Equal(m.receipts, want) || m.step != len(want)+1 || strings.Contains(string(diff), "note.md") {
				t.Fatal("diff or step order mismatch")
			}
			out, _ := json.Marshal(map[string]any{"stale": stale, "steps": m.step, "tools": m.tools, "receipts": m.receipts, "bytes": len(data) + len(check), "diff": fmt.Sprintf("%x", sha256.Sum256(diff)), "status": final})
			t.Logf("HARNESS_V1 coding %s", out)
		})
	}
}
