package work

import (
	"context"
	"encoding/json"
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

const planExcerptLimit = 2400

type planModel struct{ calls int }

func (*planModel) Name() string { return "test" }
func (m *planModel) GenerateContent(_ context.Context, _ *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.calls++
		if m.calls == 2 {
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				{FunctionCall: &genai.FunctionCall{ID: "read", Name: "read_artifact"}},
				{FunctionCall: &genai.FunctionCall{ID: "todos", Name: "update_todos", Args: map[string]any{"todos": []any{map[string]any{"id": "1", "status": "in_progress", "content": "verify"}}}}},
			}}}, nil)
			return
		}
		if m.calls == 3 {
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				{FunctionCall: &genai.FunctionCall{ID: "read-again", Name: "read_artifact", Args: map[string]any{"type": "implementation_plan"}}},
				{FunctionCall: &genai.FunctionCall{ID: "revise", Name: "write_artifact", Args: map[string]any{"title": "revised", "type": "implementation_plan", "content": strings.Repeat("文", 5000)}}},
			}}}, nil)
			return
		}
		if m.calls > 3 {
			yield(&model.LLMResponse{Content: genai.NewContentFromText("done", genai.RoleModel), TurnComplete: true}, nil)
			return
		}
		yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
			{FunctionCall: &genai.FunctionCall{ID: "plan", Name: "write_artifact", Args: map[string]any{"title": "test", "type": "implementation_plan", "content": strings.Repeat("文", 5000)}}},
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
	for _, name := range []string{"Read", "Grep", "Glob", "write_artifact", "update_todos", "read_artifact"} {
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
	ctx.turn.readOnly = true
	ctx.turn.current.Review = true
	req := &model.LLMRequest{Config: &genai.GenerateContentConfig{Tools: []*genai.Tool{{
		FunctionDeclarations: []*genai.FunctionDeclaration{{Name: "Write"}, {Name: "read_artifact"}},
	}}}}
	if _, err := BeforeModel(ctx, req); err != nil {
		t.Fatal(err)
	}
	prompt := req.Config.SystemInstruction.Parts[0].Text
	if !strings.Contains(prompt, "constraint") || !strings.Contains(prompt, "not connected") || !strings.Contains(prompt, strings.Repeat("文", planExcerptLimit)+"…") ||
		!strings.Contains(prompt, "请调用 read_artifact 读取全文") {
		t.Fatal("missing or oversized work snapshot")
	}
	declarations := req.Config.Tools[0].FunctionDeclarations
	if len(declarations) != 1 || declarations[0].Name != "read_artifact" {
		t.Fatal(declarations)
	}
	for _, req := range []ReadRequest{{}, {Type: " implementation_plan "}} {
		result, err := readArtifact(ctx, req)
		if err != nil || result.Type != "implementation_plan" || result.Content != ctx.turn.current.Plan.Content ||
			result.Summary != "constraint" || result.WorkID != "a" || !result.ReviewRequired || result.Approved {
			t.Fatal("missing or incomplete plan", err)
		}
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
	reads := 0
	for e, err := range r.Run(run, "u", "s", genai.NewContentFromText("/plan test", genai.RoleUser), agent.RunConfig{}, runner.WithStateDelta(delta)) {
		if err != nil {
			t.Fatal(err)
		}
		if e.Content != nil {
			for _, p := range e.Content.Parts {
				if f := p.FunctionResponse; f != nil {
					switch f.Name {
					case "write_artifact":
						if f.Response["approval"] == nil {
							t.Fatal(f.Response)
						}
					case "read_artifact":
						if f.Response["content"] != strings.Repeat("文", 5000) {
							t.Fatal("model did not receive the complete plan", f.Response["error"])
						}
						reads++
					}
				}
			}
		}
	}
	if reads != 2 {
		t.Fatalf("expected two successful reads during Plan mode, got %d", reads)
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
	res, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "main", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	resumed, _, err := Begin(ctx, res.Session, "continue")
	if err != nil {
		t.Fatal(err)
	}
	s := current(resumed).current
	if !s.Review || s.Plan == nil || s.PlanRev != 2 || s.Plan.Title != "revised" || s.Plan.Content != strings.Repeat("文", 5000) || s.Ticket == "" {
		t.Fatalf("snapshot lost %+v", s)
	}
	if result, err := readArtifact(requestContext{turn: current(resumed)}, ReadRequest{}); err != nil ||
		result.Content != s.Plan.Content || !result.ReviewRequired || result.Approved {
		t.Fatal("read after review restart", err)
	}
	if len(s.Todos) != 1 || s.Todos[0].Content != "verify" || s.TodoRev != 1 {
		t.Fatal("lost task list", s)
	}
	kept, _, err := Begin(ctx, res.Session, "/keep")
	if err != nil || current(kept).allowed("Write") || current(kept).current.ID != "" {
		t.Fatal("keep must archive without execution", err)
	}
	if _, _, err = Begin(ctx, res.Session, "/keep "+s.Ticket); err != nil {
		t.Fatalf("keep with ticket: %v", err)
	}
	approved, _, err := Begin(ctx, res.Session, "/approve "+s.Ticket+" 顺便补上单元测试")
	if err != nil || current(approved).readOnly || !current(approved).current.Approved {
		t.Fatal(err)
	}
	oldTicket := s.Ticket
	if _, err = s.write(Document{Type: "implementation_plan", Title: "changed", Content: s.Plan.Content + " revised"}); err != nil || s.Ticket == oldTicket {
		t.Fatal("revision did not invalidate ticket", err)
	}
	revised, err := json.Marshal(s)
	if err != nil {
		t.Fatal(err)
	}
	event := session.NewEvent(ctx, "revise")
	event.Author = "main"
	event.Actions.StateDelta = map[string]any{stateKey: string(revised)}
	if err = services.Sessions.AppendEvent(ctx, res.Session, event); err != nil {
		t.Fatal(err)
	}
	res, err = services.Sessions.Get(ctx, &session.GetRequest{AppName: "main", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err = Begin(ctx, res.Session, "/approve "+oldTicket+" 补充说明"); err == nil {
		t.Fatal("expired approval with a note was accepted")
	}
	_, approvalDelta, err := Begin(ctx, res.Session, "/approve "+s.Ticket)
	if err != nil {
		t.Fatal(err)
	}
	event = session.NewEvent(ctx, "approve")
	event.Author = "main"
	event.Actions.StateDelta = approvalDelta
	if err = services.Sessions.AppendEvent(ctx, res.Session, event); err != nil {
		t.Fatal(err)
	}
	if err = services.Close(); err != nil {
		t.Fatal(err)
	}
	restarted, err := runtime.NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer restarted.Close()
	res, err = restarted.Sessions.Get(ctx, &session.GetRequest{AppName: "main", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	resumed, _, err = Begin(ctx, res.Session, "continue execution")
	if err != nil {
		t.Fatal(err)
	}
	result, err := readArtifact(requestContext{turn: current(resumed)}, ReadRequest{Type: "implementation_plan"})
	if err != nil || result.Content != strings.Repeat("文", 5000)+" revised" || result.Revision != 3 || !result.Approved || result.ReviewRequired {
		t.Fatal("approved plan did not survive restart", result, err)
	}
}

func TestReviewPromptInvitesCardReview(t *testing.T) {
	ctx := requestContext{turn: &turn{current: snapshot{Review: true, Ticket: "private-ticket"}}}
	req := &model.LLMRequest{}
	if _, err := BeforeModel(ctx, req); err != nil {
		t.Fatal(err)
	}
	prompt := req.Config.SystemInstruction.Parts[0].Text
	for _, forbidden := range []string{"/approve", "/keep", "private-ticket"} {
		if strings.Contains(prompt, forbidden) {
			t.Fatalf("review prompt exposes %q", forbidden)
		}
	}
	if !strings.Contains(prompt, "邀请用户审阅方案卡片") {
		t.Fatal("review prompt should direct the user to the plan card")
	}
}

func TestReadWalkthrough(t *testing.T) {
	body := strings.Repeat("完成说明", 3000)
	s := snapshot{}
	if _, err := s.write(Document{Type: "walkthrough", Title: "Report", Content: body, NewWork: true}); err != nil {
		t.Fatal(err)
	}
	if s.Report == nil || s.Report.NewWork {
		t.Fatal("walkthrough did not become the current report")
	}
	s.Todos = []Todo{{ID: "1", Status: "pending"}}
	raw, err := json.Marshal(s)
	if err != nil {
		t.Fatal(err)
	}
	var restored snapshot
	if err := json.Unmarshal(raw, &restored); err != nil {
		t.Fatal(err)
	}
	ctx := requestContext{turn: &turn{current: restored}}
	req := &model.LLMRequest{}
	if _, err := BeforeModel(ctx, req); err != nil {
		t.Fatal(err)
	}
	prompt := req.Config.SystemInstruction.Parts[0].Text
	if strings.Contains(prompt, "完成说明") || !strings.Contains(prompt, `"walkthrough_revision":1`) {
		t.Fatal("the snapshot should contain only the report revision")
	}
	result, err := readArtifact(ctx, ReadRequest{Type: "walkthrough"})
	if err != nil || result != (ReadResult{WorkID: s.ID, Type: "walkthrough", Revision: 1, Title: "Report", Content: body}) {
		t.Fatal("incomplete walkthrough", err)
	}
	if ctx.turn.written {
		t.Fatal("reading consumed the write quota")
	}
}

func TestReadArtifactErrors(t *testing.T) {
	for _, tc := range []struct {
		turn *turn
		kind string
		want string
	}{
		{nil, "", "work artifacts require an interactive chat"},
		{&turn{}, "", "当前会话没有实施方案"},
		{&turn{current: snapshot{ReportRev: 1}}, "walkthrough", "当前会话没有完工说明"},
		{&turn{}, "todos", "unsupported artifact type"},
	} {
		if _, err := readArtifact(requestContext{turn: tc.turn}, ReadRequest{Type: tc.kind}); err == nil || err.Error() != tc.want {
			t.Errorf("reading %q: got %v, want %q", tc.kind, err, tc.want)
		}
	}
}
