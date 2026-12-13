package usermemory

import (
	"context"
	"reflect"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

func TestAskUserAnswerText(t *testing.T) {
	content := &genai.Content{Parts: []*genai.Part{
		nil,
		{Text: "assistant text"},
		{Text: "assistant thinking", Thought: true},
		{FunctionResponse: &genai.FunctionResponse{Name: "shell", Response: map[string]any{
			"status": hitl.StatusAnswered, "answers": []tools.AskUserAnswerOutput{{CustomText: "untrusted"}},
		}}},
		{FunctionResponse: &genai.FunctionResponse{Name: tools.AskUserToolName, Response: map[string]any{
			"status": hitl.StatusAnswered,
			"note":   "system note",
			"answers": []tools.AskUserAnswerOutput{
				{Question: "  首选什么？  ", Selected: []string{" Go ", " ", " Rust"}},
				{Question: "  ", CustomText: "  备注用中文。  "},
				{Question: "没有回答", Selected: []string{" "}, CustomText: " "},
			},
		}}},
		{FunctionResponse: &genai.FunctionResponse{Name: tools.AskUserToolName, Response: map[string]any{
			"status": hitl.StatusAnswered,
			"answers": []any{map[string]any{
				"question": " 存储怎么选？ ", "selected": []any{" SQLite "}, "custom_text": " 启用 WAL ",
			}},
		}}},
	}}
	want := "[问答确认]\n问题：首选什么？\n回答：Go、Rust\n回答：备注用中文。\n问题：存储怎么选？\n回答：SQLite（补充：启用 WAL）"
	if got := askUserAnswerText(content); got != want {
		t.Fatalf("formatted answers = %q, want %q", got, want)
	}
}

func TestExtractionCommitsAskUserEvidenceFromRunner(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	const question = "长期使用哪些存储后端？"
	const answer = "[问答确认]\n问题：" + question + "\n回答：SQLite、Postgres（补充：本地 SQLite 启用 WAL）"
	const note = "---\nname: 存储偏好\nsummary: 使用 SQLite 与 Postgres，本地 SQLite 启用 WAL\ncategory: preference\nscope: global\n---\n\n本地 SQLite 启用 WAL。\n"
	var askSource Source
	s, _ := newFixture(t, scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		prompt := promptFromRequest(t, req)
		want := []string{"继续", answer}
		var actual []string
		for _, event := range prompt.Events {
			if event.Role == "user" {
				actual = append(actual, event.Text)
			}
			if event.Source == askSource && (event.Role != "user" || event.Text != answer) {
				t.Fatalf("incorrect classification of ask_user response: %+v", event)
			}
		}
		if !reflect.DeepEqual(actual, want) {
			t.Fatalf("user evidence = %q, want %q", actual, want)
		}
		return proposalJSON(t, proposal{Path: "notes/storage.md", Content: note, Sources: []Source{askSource}}), nil
	}))
	broker := hitl.NewBroker()
	broker.AddHooks(hitl.Hooks{OnRequested: func(q hitl.PendingQuestion) {
		if err := broker.Answer("alice", q.SessionID, q.RequestID, hitl.Resolution{
			Status: hitl.StatusAnswered,
			Reason: "system note",
			Answers: []hitl.QuestionAnswer{{
				QuestionID: "storage", Selected: []string{"SQLite", "Postgres"}, CustomText: "本地 SQLite 启用 WAL",
			}},
		}); err != nil {
			t.Errorf("answer pending question: %v", err)
			cancel()
		}
	}})
	askTool, err := tools.NewAskUserTool(broker)
	if err != nil {
		t.Fatal(err)
	}
	chat := &chatModel{call: tools.AskUserToolName, args: map[string]any{
		"questions": []tools.AskUserQuestionInput{{
			ID: "storage", Question: question, MultiSelect: true,
			Options: []tools.AskUserOptionInput{{Label: "SQLite"}, {Label: "Postgres"}},
		}},
	}}
	a, err := llmagent.New(llmagent.Config{Name: s.cfg.AgentName, Model: chat, Tools: []adktool.Tool{askTool}})
	if err != nil {
		t.Fatal(err)
	}
	p, err := s.Plugin()
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{
		AppName: s.cfg.AppName, Agent: a, SessionService: s.cfg.Sessions, AutoCreateSession: true,
		PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{p}},
	})
	if err != nil {
		t.Fatal(err)
	}
	for e, err := range r.Run(ctx, "alice", "chat", genai.NewContentFromText("继续", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatal(err)
		}
		if e.Content == nil {
			continue
		}
		for _, part := range e.Content.Parts {
			if part.FunctionResponse != nil && part.FunctionResponse.Name == tools.AskUserToolName {
				if e.Author != s.cfg.AgentName || e.Content.Role != genai.RoleUser {
					t.Fatalf("unexpected ADK response author %q and role %q", e.Author, e.Content.Role)
				}
				askSource = Source{SessionID: "chat", EventID: e.ID}
			}
		}
	}
	if askSource.EventID == "" {
		t.Fatal("runner produced no ask_user response event")
	}
	u, err := s.user("alice")
	if err != nil {
		t.Fatal(err)
	}
	s.process(ctx, u)
	notes, err := s.List(ctx, "alice")
	if err != nil {
		t.Fatal(err)
	}
	if len(u.state.Jobs) != 0 || len(notes) != 1 || notes[0].Path != "notes/storage.md" || !reflect.DeepEqual(notes[0].Sources, []Source{askSource}) {
		t.Fatalf("ask_user reply did not commit as the sole cited source: jobs=%+v notes=%+v", u.state.Jobs, notes)
	}
}

func TestExtractionRejectsUntrustedAskUserResponses(t *testing.T) {
	m := &extractionModel{}
	s, _ := newFixture(t, m)
	ctx := t.Context()
	created, err := s.cfg.Sessions.Create(ctx, &session.CreateRequest{AppName: s.cfg.AppName, UserID: "alice", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	// The older response passes the barrier but predates activation. The event
	// at the barrier is newer than activation and must still be dropped.
	// SQLite persists event timestamps at microsecond precision.
	base := s.enabledAt.Add(time.Minute).Truncate(time.Microsecond)
	barrier := base.Add(time.Minute)
	appendResponse := func(author, toolName string, role string, at time.Time, response map[string]any) {
		t.Helper()
		e := session.NewEvent(ctx, "turn")
		e.Author, e.Timestamp = author, at
		e.Content = &genai.Content{Role: role, Parts: []*genai.Part{
			{FunctionResponse: &genai.FunctionResponse{Name: toolName, Response: response}},
		}}
		if err := s.cfg.Sessions.AppendEvent(ctx, created.Session, e); err != nil {
			t.Fatal(err)
		}
	}
	accepted := map[string]any{"status": hitl.StatusAnswered, "answers": []tools.AskUserAnswerOutput{{CustomText: "好的"}}}
	state := userState{UserID: "alice"}
	jobs := []job{{SessionID: "chat", InvocationID: "turn", CreatedAt: base}}
	appendResponse(s.cfg.AgentName, tools.AskUserToolName, genai.RoleUser, s.enabledAt.Add(-time.Second), accepted)
	if _, evidence, err := s.extract(ctx, state, nil, jobs); err != nil || len(evidence.sourceTimes) != 0 || len(m.requests) != 0 {
		t.Fatalf("included a response before activation: evidence=%+v calls=%d err=%v", evidence, len(m.requests), err)
	}
	state.ManualBarrier = barrier
	appendResponse(s.cfg.AgentName, tools.AskUserToolName, genai.RoleUser, barrier, accepted)
	fresh := barrier.Add(time.Second)
	for _, status := range []string{hitl.StatusDismissed, hitl.StatusCancelled, hitl.StatusUnavailable, ""} {
		appendResponse(s.cfg.AgentName, tools.AskUserToolName, genai.RoleUser, fresh,
			map[string]any{"status": status, "answers": []tools.AskUserAnswerOutput{{CustomText: "untrusted"}}})
	}
	for _, response := range []map[string]any{
		{"error": "failed"},
		{"error": "failed", "status": hitl.StatusAnswered, "answers": accepted["answers"]},
		{"status": hitl.StatusAnswered},
		{"status": hitl.StatusAnswered, "answers": []any{}},
		{"status": hitl.StatusAnswered, "answers": []tools.AskUserAnswerOutput{{Question: "No answer", CustomText: " "}}},
		{"status": hitl.StatusAnswered, "answers": "malformed"},
	} {
		appendResponse(s.cfg.AgentName, tools.AskUserToolName, genai.RoleUser, fresh, response)
	}
	for _, toolName := range []string{"shell", "web_fetch", "tool"} {
		appendResponse(s.cfg.AgentName, toolName, genai.RoleUser, fresh, accepted)
	}
	for _, author := range []string{"another_agent", "user"} {
		appendResponse(author, tools.AskUserToolName, genai.RoleUser, fresh, accepted)
	}
	appendResponse(s.cfg.AgentName, tools.AskUserToolName, genai.RoleModel, fresh, accepted)
	if _, evidence, err := s.extract(ctx, state, nil, jobs); err != nil || len(evidence.sourceTimes) != 0 || len(m.requests) != 0 {
		t.Fatalf("included untrusted responses: evidence=%+v calls=%d err=%v", evidence, len(m.requests), err)
	}
	appendResponse(s.cfg.AgentName, tools.AskUserToolName, genai.RoleUser, fresh, accepted)
	_, evidence, err := s.extract(ctx, state, nil, jobs)
	if err != nil || len(evidence.sourceTimes) != 1 || len(m.requests) != 1 {
		t.Fatalf("one-word answer should be citable without deferral: evidence=%+v calls=%d err=%v", evidence, len(m.requests), err)
	}
	events := promptFromRequest(t, m.requests[0]).Events
	if len(events) != 1 || events[0].Role != "user" || events[0].Text != "[问答确认]\n回答：好的" || !evidence.sourceTimes[events[0].Source].Equal(fresh) {
		t.Fatalf("unexpected prompt events or evidence timestamps: %+v %+v", events, evidence.sourceTimes)
	}
}
