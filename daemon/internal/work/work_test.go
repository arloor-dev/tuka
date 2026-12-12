package work

import (
	"context"
	"iter"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/genai"
)

func TestTodos(t *testing.T) {
	s := snapshot{}
	item := Todo{ID: "a", Content: "test", Status: "pending"}
	if err := s.update(List{Todos: []Todo{item}}); err != nil {
		t.Fatal(err)
	}
	for _, bad := range [][]Todo{nil, {item, item}, {{ID: "b", Content: "missing a", Status: "completed"}}, {{ID: "a", Content: "test", Status: "blocked"}}, {{ID: "a", Content: "test", Status: "unknown"}}} {
		if s.update(List{Todos: bad}) == nil {
			t.Errorf("accepted %v", bad)
		}
	}
	id := s.ID
	item.Status = "completed"
	if err := s.update(List{Todos: []Todo{item}}); err != nil || s.ID != id || s.TodoRev != 2 {
		t.Fatal(s, err)
	}
	if err := s.update(List{NewWork: true, Todos: []Todo{item}}); err != nil || s.ID == id || s.TodoRev != 1 {
		t.Fatal(s, err)
	}
}

type planModel struct{ calls int }

func (*planModel) Name() string { return "test" }
func (m *planModel) GenerateContent(_ context.Context, _ *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.calls++
		if m.calls == 2 {
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				{FunctionCall: &genai.FunctionCall{ID: "todos", Name: "update_todos", Args: map[string]any{"todos": []any{map[string]any{"id": "1", "status": "in_progress", "content": "verify"}}}}},
			}}}, nil)
			return
		}
		if m.calls > 2 {
			yield(&model.LLMResponse{Content: genai.NewContentFromText("done", genai.RoleModel), TurnComplete: true}, nil)
			return
		}
		yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
			{FunctionCall: &genai.FunctionCall{ID: "plan", Name: "write_artifact", Args: map[string]any{"title": "test", "type": "implementation_plan", "content": "decision"}}},
			{FunctionCall: &genai.FunctionCall{ID: "write", Name: "Write", Args: map[string]any{"content": "blocked", "title": "write", "type": "write"}}},
		}}}, nil)
	}
}

func TestPlanPermissions(t *testing.T) {
	ctx, _, err := Begin(t.Context(), nil, "/plan hello")
	if err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"shell", "Edit", "Write", "apply_patch", "browser_agent", "computer_agent", "memory_write", "unknown"} {
		if current(ctx).allowed(name) {
			t.Error(name)
		}
	}
	for _, name := range []string{"Read", "Grep", "Glob", "write_artifact", "update_todos"} {
		if !current(ctx).allowed(name) {
			t.Error(name)
		}
	}
	if _, _, err = Begin(t.Context(), nil, "/approve guessed"); err == nil {
		t.Fatal("accepted approval without plan")
	}
	if _, _, err = Begin(t.Context(), nil, "/keep"); err == nil {
		t.Fatal("accepted keep without review")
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
func TestRestoreAfterCompaction(t *testing.T) {
	ctx := requestContext{turn: &turn{current: snapshot{ID: "a", Plan: &Document{Content: strings.Repeat("文", 5000), Summary: "constraint"}, Todos: []Todo{{ID: "1", Status: "blocked", Reason: "not connected"}}}}}
	req := &model.LLMRequest{}
	if _, err := BeforeModel(ctx, req); err != nil {
		t.Fatal(err)
	}
	prompt := req.Config.SystemInstruction.Parts[0].Text
	if !strings.Contains(prompt, "constraint") || !strings.Contains(prompt, "not connected") || strings.Count(prompt, "文") > 2500 {
		t.Fatal("missing or oversized work snapshot")
	}
}

func TestReviewAcrossSQLiteRestart(t *testing.T) {
	ctx := t.Context()
	path := filepath.Join(t.TempDir(), "work.db")
	services, err := runtime.NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	tools, err := NewToolset()
	if err != nil {
		t.Fatal(err)
	}
	called := false
	write, err := functiontool.New(functiontool.Config{Name: "Write", Description: "write"}, func(agent.Context, Document) (receipt, error) { called = true; return receipt{}, nil })
	if err != nil {
		t.Fatal(err)
	}
	a, err := llmagent.New(llmagent.Config{Name: "main", Model: &planModel{}, Tools: []tool.Tool{write}, Toolsets: []tool.Toolset{tools}, BeforeToolCallbacks: []llmagent.BeforeToolCallback{BeforeTool}, BeforeModelCallbacks: []llmagent.BeforeModelCallback{BeforeModel}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "main", Agent: a, SessionService: services.Sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	run, delta, err := Begin(ctx, nil, "/plan test")
	if err != nil {
		t.Fatal(err)
	}
	for e, err := range r.Run(run, "u", "s", genai.NewContentFromText("/plan test", genai.RoleUser), agent.RunConfig{}, runner.WithStateDelta(delta)) {
		if err != nil {
			t.Fatal(err)
		}
		if e.Content != nil {
			for _, p := range e.Content.Parts {
				if f := p.FunctionResponse; f != nil && f.Name == "write_artifact" && f.Response["approval"] == nil {
					t.Fatal(f.Response)
				}
			}
		}
	}
	if called {
		t.Fatal("Write ran in Plan mode")
	}
	if err := services.Close(); err != nil {
		t.Fatal(err)
	}
	services, err = runtime.NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	res, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "main", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	resumed, _, err := Begin(ctx, res.Session, "continue")
	if err != nil {
		t.Fatal(err)
	}
	s := current(resumed).current
	if !s.Review || s.Plan == nil || s.Plan.Content != "decision" || s.Ticket == "" {
		t.Fatalf("snapshot lost %+v", s)
	}
	if len(s.Todos) != 1 || s.Todos[0].Content != "verify" || s.TodoRev != 1 {
		t.Fatal("lost task list", s)
	}
	kept, _, err := Begin(ctx, res.Session, "/keep")
	if err != nil || current(kept).allowed("Write") || current(kept).current.ID != "" {
		t.Fatal("keep must archive without execution", err)
	}
	if _, _, err = Begin(ctx, res.Session, "/approve stale"); err == nil {
		t.Fatal("stale approval accepted")
	}
	approved, _, err := Begin(ctx, res.Session, "/approve "+s.Ticket)
	if err != nil || current(approved).readOnly || !current(approved).current.Approved {
		t.Fatal(err)
	}
	if _, err = s.write(Document{Type: "implementation_plan", Title: "changed", Content: "different"}); err != nil || s.Ticket == current(resumed).current.Ticket {
		t.Fatal("revision did not invalidate ticket")
	}
}
