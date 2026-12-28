package codingagent

import (
	"context"
	"encoding/json"
	"errors"
	"iter"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/work"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type script struct {
	input          map[string]any
	requestTimeout bool
	started        chan struct{}
	parallel       bool
	hasDeadline    bool
	requests       []string
	systems        []string
	toolCounts     []int
}

func (*script) Name() string                     { return "fixture" }
func (*script) Capabilities() model.Capabilities { return model.Capabilities{} }
func (m *script) GenerateContent(ctx context.Context, req *model.LLMRequest, stream bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		if m.started != nil {
			m.started <- struct{}{}
			<-ctx.Done()
			yield(nil, ctx.Err())
			return
		}
		raw, _ := json.Marshal(req.Contents)
		m.requests = append(m.requests, string(raw))
		sys, _ := json.Marshal(req.Config.SystemInstruction)
		m.systems = append(m.systems, string(sys))
		m.toolCounts = append(m.toolCounts, len(req.Tools))
		res := &model.LLMResponse{Content: genai.NewContentFromText("done", genai.RoleModel), TurnComplete: true, UsageMetadata: &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 11, CandidatesTokenCount: 2}}
		if len(m.requests) == 1 {
			call := &genai.FunctionCall{ID: "dispatch", Name: ToolName, Args: m.input}
			if m.input == nil {
				if asynctask.Current(ctx) != nil || !stream {
					yield(nil, errors.New("nested task or non-streaming run"))
					return
				}
				_, m.hasDeadline = ctx.Deadline()
				if m.requestTimeout {
					yield(nil, context.DeadlineExceeded)
					return
				}
				yield(&model.LLMResponse{Partial: true, Content: &genai.Content{Role: genai.RoleModel}, CustomMetadata: map[string]any{contracts.CompactionStatusMetadataKey: map[string]any{"status": contracts.CompactionStatusCompleted, "threshold": 42}}}, nil)
				call = &genai.FunctionCall{ID: "write", Name: "Write", Args: map[string]any{"path": "AGENTS.md", "content": "changed rules"}}
			}
			res.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: call}}}
			if m.parallel {
				res.Content.Parts = append(res.Content.Parts, &genai.Part{FunctionCall: &genai.FunctionCall{ID: "second", Name: ToolName, Args: map[string]any{"task": "second task"}}})
			}
			if m.input == nil {
				res.Content.Parts = append(res.Content.Parts, &genai.Part{FunctionCall: &genai.FunctionCall{ID: "test", Name: "shell", Args: map[string]any{"command": "exit 3"}}})
			}
			res.TurnComplete = false
		}
		yield(res, nil)
	}
}

func TestNativeCodingDelegation(t *testing.T) {
	for _, mode := range []string{"default", "sync", "legacy", "plan", "denied", "limit", "timeout", "parallel", "unavailable"} {
		t.Run(mode, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(t.Context(), 8*time.Second)
			defer cancel()
			root := t.TempDir()
			if err := os.WriteFile(filepath.Join(root, "AGENTS.md"), []byte("original rules"), 0600); err != nil {
				t.Fatal(err)
			}
			svc := session.InMemoryService()
			stored, err := svc.Create(ctx, &session.CreateRequest{UserID: "owner", AppName: "main", SessionID: "parent", State: map[string]any{workspace.RootsKey: []string{root}}})
			if err != nil {
				t.Fatal(err)
			}
			input := map[string]any{"task": "change rules", "scope_paths": []any{"AGENTS.md"}, "verify_commands": []any{"check"}}
			if mode == "sync" {
				input["background"] = false
				doc := map[string]any{"title": "plan", "content": "confirmed body", "type": "implementation_plan"}
				call := session.NewEvent(ctx, "old")
				call.Author = "main"
				call.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{Name: "write_artifact", ID: "doc", Args: doc}}}}
				response := session.NewEvent(ctx, "old")
				response.Author = "main"
				raw, _ := json.Marshal(map[string]any{"work_id": "plan", "plan_revision": 1, "plan": doc})
				response.Actions.StateDelta = map[string]any{"activeWorkV1": string(raw)}
				response.Content = &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{Name: "write_artifact", ID: "doc", Response: map[string]any{"work_id": "plan", "revision": 1}}}}}
				for _, e := range []*session.Event{call, response} {
					if err := svc.AppendEvent(ctx, stored.Session, e); err != nil {
						t.Fatal(err)
					}
				}
				input["plan_artifact_id"] = uuid.NewSHA1(uuid.NameSpaceOID, []byte("parent\x00plan\x00implementation_plan")).String()
				input["plan_revision"] = 1
			}
			if mode == "denied" {
				input["background"] = true
			}
			if mode == "limit" || mode == "timeout" {
				input["background"] = false
			}
			ctx = work.NewFiles(t.TempDir(), "main", "owner", false).Begin(ctx, stored.Session)
			mgr := asynctask.New(nil, svc, nil)
			if err := mgr.Recover(ctx); err != nil {
				t.Fatal(err)
			}
			defer mgr.Close(ctx)
			updates := make(chan map[string]any, 32)
			mgr.OnSubagentTask = func(_ string, data map[string]any) { updates <- data }
			owner := asynctask.Owner{App: "main", User: "owner", Session: "parent", Agent: "main"}
			ctx, run := mgr.Bind(ctx, owner, asynctask.Origin{}, mode != "legacy" && mode != "denied", mode == "plan")
			child := &script{requestTimeout: mode == "timeout"}
			parent := &script{input: input}
			list, err := tools.NewFileTools(tools.FileServiceConfig{WorkingDirectory: root})
			if err != nil {
				t.Fatal(err)
			}
			shell, err := tools.NewShellTool(tools.ShellServiceConfig{WorkingDirectory: root})
			if err != nil {
				t.Fatal(err)
			}
			list = append(list, shell)
			if mode == "unavailable" {
				mgr.Freeze()
			}
			var progress []Parent
			var live, usage, compactions int
			cfg := ToolConfig{Model: child, Sessions: svc, Workspace: workspace.Loader{Fallback: root}, Tools: list, RunLogDir: t.TempDir(),
				NewEventStream: func(p Parent) func(*session.Event) { return func(e *session.Event) { live++ } },
				OnProgress:     func(p Parent, _ int, _ string) { progress = append(progress, p) },
				OnUsage:        func(p Parent, u subagentrun.UsageSummary) { usage = int(u.TotalTokens) },
				OnCompaction:   func(p Parent, c subagentrun.CompactionSummary) { compactions = c.Count },
			}
			if mode == "parallel" {
				parent.parallel = true
				child.started = make(chan struct{}, 2)
				cfg.OnProgress, cfg.OnUsage, cfg.OnCompaction, cfg.NewEventStream = nil, nil, nil, nil
			}
			if mode == "limit" {
				cfg.MaxLLMCalls = 1
			}
			coding, err := NewTool(cfg)
			if err != nil {
				t.Fatal(err)
			}
			main, err := llmagent.New(llmagent.Config{Name: "main", Model: parent, Tools: []tool.Tool{coding}})
			if err != nil {
				t.Fatal(err)
			}
			ws, err := cfg.Workspace.Plugin(svc)
			if err != nil {
				t.Fatal(err)
			}
			r, err := runner.New(runner.Config{AppName: "main", Agent: main, SessionService: svc, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{ws}}})
			if err != nil {
				t.Fatal(err)
			}
			var ids []string
			var result map[string]any
			var failure error
			for ev, e := range r.Run(ctx, "owner", "parent", genai.NewContentFromText("/coding task", genai.RoleUser), agent.RunConfig{}) {
				if e != nil {
					failure = e
					break
				}
				for part := range ev.FunctionResponses() {
					result = part.Response
					if mode == "parallel" || mode == "default" {
						if result["status"] != "running" || result["background"] != true || result["completed"] != false {
							t.Fatal(result)
						}
						ids = append(ids, result["task_id"].(string))
					}
				}
			}
			if mode == "plan" || mode == "denied" {
				msg := "Plan mode is read-only"
				if mode == "denied" {
					msg = asynctask.ErrDenied.Error()
				}
				if len(child.requests) > 0 || failure != nil || !strings.Contains(result["error"].(string), msg) {
					t.Fatalf("failure %v result %v", failure, result)
				}
				return
			}
			if failure != nil {
				t.Fatal(failure)
			}
			if mode == "unavailable" {
				if result["error"] == nil || len(child.requests) != 0 {
					t.Fatal(result)
				}
				children, err := svc.List(ctx, &session.ListRequest{AppName: SubagentName, UserID: "owner"})
				if err != nil || len(children.Sessions) != 1 {
					t.Fatal(children, err)
				}
				meta, _ := children.Sessions[0].State().Get("subagent_run")
				if meta.(map[string]any)["stop_reason"] != "not_started" {
					t.Fatal(meta)
				}
				return
			}
			id, _ := result["subagent_session_id"].(string)
			if id == "" {
				t.Fatal(result)
			}
			if mode == "parallel" {
				if len(ids) != 2 || ids[0] == ids[1] {
					t.Fatal(ids)
				}
				// Both model calls must start before either releases the workspace.
				for range ids {
					select {
					case <-child.started:
					case <-ctx.Done():
						t.Fatal(ctx.Err())
					}
				}
				for _, taskID := range ids {
					if _, err := mgr.Cancel(owner, taskID); err != nil {
						t.Fatal(err)
					}
					waited, err := run.Wait(ctx, []string{taskID}, true, 4*time.Second)
					if err != nil || waited["timed_out"] == true {
						t.Fatal(waited, err)
					}
					res := waited["tasks"].([]map[string]any)[0]["result"].(map[string]any)
					if res["partial"] != true || res["stop_reason"] != "cancelled" {
						t.Fatal(res)
					}
				}
				return
			}
			if mode == "default" {
				if first := <-updates; first["subagentSessionId"] != id || first["status"] != "running" {
					t.Fatal(first)
				}
				waited, err := run.Wait(ctx, []string{result["task_id"].(string)}, true, 4*time.Second)
				if err != nil || waited["timed_out"] == true {
					t.Fatal(waited, err)
				}
				modelResult := waited["tasks"].([]map[string]any)[0]["result"].(map[string]any)
				if modelResult["summary"] != "done" || len(modelResult["changed_files"].([]any)) != 1 || modelResult["verification"] != nil || modelResult["step_records"] != nil || modelResult["usage"] != nil {
					t.Fatal(modelResult)
				}
				result, _ = mgr.SubagentToolResult(owner, result["task_id"].(string))
			}
			if mode != "legacy" && child.hasDeadline {
				t.Fatal("detached coding worker has a wall-clock deadline")
			}
			if len(progress) == 0 || progress[0].Child != id || progress[0].Session != "parent" || live == 0 || usage == 0 || result["summary"] != "done" {
				t.Fatalf("result %v progress %v live %d usage %d", result, progress, live, usage)
			}
			loaded, err := svc.Get(ctx, &session.GetRequest{AppName: SubagentName, UserID: "owner", SessionID: id})
			if err != nil || !slices.Equal(workspace.SessionRoots(loaded.Session.State(), ""), []string{root}) {
				t.Fatal(err)
			}
			state, _ := loaded.Session.State().Get("subagent_run")
			if state.(map[string]any)["status"] == "running" {
				t.Fatal(state)
			}
			if len(child.requests) != 2 || !strings.Contains(child.requests[0], "change rules") || strings.Contains(child.requests[0], "Implementation Plan") != (mode == "sync") || strings.Contains(child.requests[0], "confirmed body") != (mode == "sync") {
				t.Fatal(child.requests)
			}
			if child.systems[0] != child.systems[1] || !strings.Contains(child.systems[0], "original rules") {
				t.Fatal(child.systems)
			}
			if mode == "limit" || mode == "timeout" {
				if result["partial"] != true || child.toolCounts[1] != 0 || result["stop_reason"] != map[string]string{"limit": "max_llm_calls", "timeout": "timeout"}[mode] {
					t.Fatal(result, child.toolCounts)
				}
			} else if result["steps"] != float64(2) || len(result["verification"].([]any)) != 1 || result["verification"].([]any)[0].(map[string]any)["exit_code"] != float64(3) || len(result["changed_files"].([]any)) != 1 || compactions != 1 || usage != 26 {
				t.Fatal(result, compactions, usage)
			}
		})
	}
}

func TestTrackPatchAndVerification(t *testing.T) {
	var result CodingAgentOutput
	result.track("Edit", map[string]any{"path": "failed"}, nil, errors.New("failed"))
	result.track("apply_patch", nil, map[string]any{"changes": []any{map[string]any{"path": "a", "move_to": "b"}}}, nil)
	result.track("Write", nil, map[string]any{"path": "b"}, nil)
	result.track("shell", map[string]any{"command": "check"}, map[string]any{"exit_code": 3}, nil)
	if !slices.Equal(result.ChangedFiles, []string{"a", "b"}) || *result.Verification[0].ExitCode != 3 {
		t.Fatal(result)
	}
}
