package work

import (
	"context"
	"encoding/json"
	"iter"
	"strings"
	"testing"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

func TestValidateTodos(t *testing.T) {
	item := Todo{ID: "a", Content: "test", Status: "pending"}
	if completed, err := validateTodos([]Todo{item}); err != nil || completed != 0 {
		t.Fatalf("unexpected result: completed=%d err=%v", completed, err)
	}
	for _, bad := range [][]Todo{
		nil,
		{item, item},
		{{ID: "a", Content: "test", Status: "blocked"}},
		{{ID: "a", Content: "test", Status: "cancelled"}},
		{{ID: "a", Content: "test", Status: "unknown"}},
		{{ID: "a", Content: "one", Status: "in_progress"}, {ID: "b", Content: "two", Status: "in_progress"}},
	} {
		if _, err := validateTodos(bad); err == nil {
			t.Errorf("accepted invalid todos %v", bad)
		}
	}
	// Stateless full replacement: replacing with completely new IDs is allowed.
	if completed, err := validateTodos([]Todo{{ID: "b", Content: "new task", Status: "completed"}}); err != nil || completed != 1 {
		t.Fatalf("expected full replacement to succeed: completed=%d err=%v", completed, err)
	}
}

func TestIsPlanMessage(t *testing.T) {
	if !IsPlanMessage("/plan design auth") || !IsPlanMessage("  /plan") {
		t.Fatal("expected /plan prefix to match")
	}
	if IsPlanMessage("/planning something") || IsPlanMessage("hello /plan") || IsPlanMessage("") {
		t.Fatal("unexpected /plan match")
	}
}

type requestContext struct {
	agent.Context
	turn *turn
}

func (c requestContext) Value(key any) any {
	if _, ok := key.(turnKey); ok {
		return c.turn
	}
	return nil
}

func requestTailText(req *model.LLMRequest) string {
	if req == nil || len(req.Contents) == 0 {
		return ""
	}
	last := req.Contents[len(req.Contents)-1]
	if last == nil {
		return ""
	}
	var b strings.Builder
	for _, p := range last.Parts {
		if p != nil && !p.Thought && p.FunctionCall == nil && p.FunctionResponse == nil {
			b.WriteString(p.Text)
		}
	}
	return b.String()
}

func TestPromptCachePrefixStability(t *testing.T) {
	makeTools := func() []*genai.Tool {
		return []*genai.Tool{
			{FunctionDeclarations: []*genai.FunctionDeclaration{
				{Name: "Read", Description: "Read a file"},
				{Name: "Write", Description: "Write a file"},
			}},
			{FunctionDeclarations: []*genai.FunctionDeclaration{
				{Name: "write_artifact", Description: "Save artifact"},
				{Name: "update_todos", Description: "Replace todos"},
				{Name: "read_artifact", Description: "Read artifact"},
			}},
		}
	}
	runReq := func(planMode bool, docs catalog, todos []Todo, trailingToolResp bool) (*model.LLMRequest, []*genai.Content) {
		ctx := requestContext{turn: &turn{planMode: planMode, docs: docs, todos: todos}}
		historyUser := genai.NewContentFromText("first question", genai.RoleUser)
		historyModel := genai.NewContentFromText("first answer", genai.RoleModel)
		tail := genai.NewContentFromText("continue", genai.RoleUser)
		if trailingToolResp {
			tail = &genai.Content{
				Role: genai.RoleUser,
				Parts: []*genai.Part{{
					FunctionResponse: &genai.FunctionResponse{ID: "c1", Name: "Read", Response: map[string]any{"ok": true}},
				}},
			}
		}
		originals := []*genai.Content{historyUser, historyModel, tail}
		req := &model.LLMRequest{
			Contents: append([]*genai.Content(nil), originals...),
			Config: &genai.GenerateContentConfig{
				SystemInstruction: genai.NewContentFromText("workspace AGENTS.md rules", genai.RoleUser),
				Tools:             makeTools(),
			},
		}
		if _, err := BeforeModel(ctx, req); err != nil {
			t.Fatal(err)
		}
		return req, originals
	}

	autoReq, autoOrig := runReq(false, nil, nil, false)
	planReq, planOrig := runReq(true, catalog{{version: version{ID: "doc-1", Revision: 2, Title: "Auth Plan"}}}, []Todo{{ID: "1", Content: "step", Status: "blocked", Reason: "waiting"}}, false)
	toolRespReq, toolRespOrig := runReq(true, nil, nil, true)

	// Originals must never be mutated in place.
	if len(autoOrig[2].Parts) != 1 || len(planOrig[2].Parts) != 1 || len(toolRespOrig[2].Parts) != 1 {
		t.Fatal("BeforeModel mutated caller's original Content slice in place")
	}
	// Earlier historical messages must be identical byte-for-byte.
	autoHist, _ := json.Marshal(autoReq.Contents[:2])
	planHist, _ := json.Marshal(planReq.Contents[:2])
	if string(autoHist) != string(planHist) {
		t.Fatalf("historical contents differed:\nauto=%s\nplan=%s", autoHist, planHist)
	}
	// Full serialized SystemInstruction and Tools must be 100% identical across Auto and Plan.
	autoSys, _ := json.Marshal(autoReq.Config.SystemInstruction)
	planSys, _ := json.Marshal(planReq.Config.SystemInstruction)
	toolSys, _ := json.Marshal(toolRespReq.Config.SystemInstruction)
	if string(autoSys) != string(planSys) || string(autoSys) != string(toolSys) {
		t.Fatalf("SystemInstruction differed across modes:\nauto=%s\nplan=%s", autoSys, planSys)
	}
	autoTools, _ := json.Marshal(autoReq.Config.Tools)
	planTools, _ := json.Marshal(planReq.Config.Tools)
	toolRespTools, _ := json.Marshal(toolRespReq.Config.Tools)
	if string(autoTools) != string(planTools) || string(autoTools) != string(toolRespTools) {
		t.Fatalf("Tools differed across modes:\nauto=%s\nplan=%s\ntoolResp=%s", autoTools, planTools, toolRespTools)
	}
	if strings.Contains(requestTailText(autoReq), planModePrompt) {
		t.Fatal("Auto turn must not include planModePrompt")
	}
	planTail := requestTailText(planReq)
	if !strings.Contains(planTail, planModePrompt) || !strings.Contains(planTail, "doc-1 v2 \"Auth Plan\"") || !strings.Contains(planTail, "waiting") {
		t.Fatalf("unexpected plan tail: %q", planTail)
	}
	if !strings.Contains(requestTailText(toolRespReq), planModePrompt) {
		t.Fatal("trailing function_response turn missing planModePrompt")
	}
}

func TestSingleUpdateTodosPerModelResponse(t *testing.T) {
	ctx := requestContext{turn: &turn{memBodies: map[string]string{}}}
	if _, err := updateTodos(ctx, List{Todos: []Todo{{ID: "1", Content: "first", Status: "in_progress"}}}); err != nil {
		t.Fatal(err)
	}
	if _, err := updateTodos(ctx, List{Todos: []Todo{{ID: "1", Content: "second", Status: "completed"}}}); err == nil {
		t.Fatal("expected second update_todos in same model response to be rejected")
	}
	// After next BeforeModel, update_todos is allowed again.
	req := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("next", genai.RoleUser)}}
	if _, err := BeforeModel(ctx, req); err != nil {
		t.Fatal(err)
	}
	if _, err := updateTodos(ctx, List{Todos: []Todo{{ID: "1", Content: "second", Status: "completed"}}}); err != nil {
		t.Fatalf("expected update_todos after BeforeModel to succeed: %v", err)
	}
}

type scriptModel struct {
	calls int
	docID string
}

func (*scriptModel) Name() string { return "test" }
func (m *scriptModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.calls++
		// Capture artifact_id returned by first write_artifact so call 3 can revise it in place.
		for _, c := range req.Contents {
			if c == nil {
				continue
			}
			for _, p := range c.Parts {
				if p != nil && p.FunctionResponse != nil && p.FunctionResponse.Name == "write_artifact" {
					if id, ok := p.FunctionResponse.Response["artifact_id"].(string); ok && id != "" {
						m.docID = id
					}
				}
			}
		}
		switch m.calls {
		case 1:
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				{FunctionCall: &genai.FunctionCall{ID: "plan-1", Name: "write_artifact", Args: map[string]any{"title": "test", "type": "implementation_plan", "content": strings.Repeat("文", 5000)}}},
				{FunctionCall: &genai.FunctionCall{ID: "todos-1", Name: "update_todos", Args: map[string]any{"todos": []any{map[string]any{"id": "1", "status": "in_progress", "content": "verify"}}}}},
			}}}, nil)
		case 2:
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				{FunctionCall: &genai.FunctionCall{ID: "read-1", Name: "read_artifact"}},
				{FunctionCall: &genai.FunctionCall{ID: "plan-2", Name: "write_artifact", Args: map[string]any{"id": m.docID, "title": "revised", "type": "implementation_plan", "content": strings.Repeat("改", 100)}}},
			}}}, nil)
		default:
			yield(&model.LLMResponse{Content: genai.NewContentFromText("done", genai.RoleModel), TurnComplete: true}, nil)
		}
	}
}

func TestWriteReadArtifactAndIndependentTodos(t *testing.T) {
	ctx := t.Context()
	svc := session.InMemoryService()
	tools, err := NewToolset()
	if err != nil {
		t.Fatal(err)
	}
	m := &scriptModel{}
	a, err := llmagent.New(llmagent.Config{
		Name:                 "main",
		Model:                m,
		Toolsets:             []tool.Toolset{tools},
		BeforeModelCallbacks: []llmagent.BeforeModelCallback{BeforeModel},
	})
	if err != nil {
		t.Fatal(err)
	}
	restore, err := plugin.New(plugin.Config{Name: "restore", BeforeRunCallback: BeforeRun})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{restore}}, AppName: "main", Agent: a, SessionService: svc, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	files := NewFiles(t.TempDir(), "main", "owner", false)
	runCtx := files.Begin(ctx, nil, true)
	for _, err := range r.Run(runCtx, "owner", "s1", genai.NewContentFromText("design it", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatal(err)
		}
	}
	stored, err := svc.Get(ctx, &session.GetRequest{AppName: "main", UserID: "owner", SessionID: "s1"})
	if err != nil {
		t.Fatal(err)
	}
	// Reload in a second turn (stateless auto turn): latest open todos are recovered from history.
	nextCtx := files.Begin(ctx, stored.Session, false)
	nt := current(nextCtx)
	if nt.planMode {
		t.Fatal("next auto turn must not stay in plan mode")
	}
	if len(nt.todos) != 1 || nt.todos[0].ID != "1" || nt.todos[0].Status != "in_progress" {
		t.Fatalf("expected latest todos recovered from history, got %+v", nt.todos)
	}
	pending := files.BeginPending(ctx, false)
	for i := 0; i < 2; i++ {
		for _, err := range r.Run(pending, "owner", "s1", genai.NewContentFromText("continue", genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		got := current(pending)
		if len(got.docs) != 2 || got.docs[1].Revision != 2 || got.docs[1].ID != m.docID || len(got.todos) != 1 || got.todos[0] != nt.todos[0] {
			t.Fatalf("restored work differs: %v %v", got.docs, got.todos)
		}
		// A subsequent Steer invocation must not reset in-turn changes.
		got.todos[0].Content = "changed"
		nt.todos[0].Content = "changed"
	}
}
