package runtime

import (
	"context"
	"fmt"
	"iter"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

const interruptedTestAgent = "tuka_general_agent"

type interruptedFixture struct {
	t        *testing.T
	ctx      context.Context
	services Services
}

func newInterruptedFixture(t *testing.T) *interruptedFixture {
	t.Helper()
	var mu sync.Mutex
	now := time.Now().Add(-time.Hour)
	ctx := platform.WithTimeProvider(context.Background(), func() time.Time {
		mu.Lock()
		defer mu.Unlock()
		now = now.Add(time.Second)
		return now
	})
	services, err := NewPersistentServices(ctx, filepath.Join(t.TempDir(), "chat.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = services.Close() })
	if _, err := services.Sessions.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "alice", SessionID: "chat"}); err != nil {
		t.Fatal(err)
	}
	return &interruptedFixture{t: t, ctx: ctx, services: services}
}

func (f *interruptedFixture) session() session.Session {
	f.t.Helper()
	response, err := f.services.Sessions.Get(f.ctx, &session.GetRequest{AppName: "app", UserID: "alice", SessionID: "chat"})
	if err != nil {
		f.t.Fatal(err)
	}
	return response.Session
}

func (f *interruptedFixture) append(invocationID, author string, content *genai.Content, edit func(*session.Event)) {
	f.t.Helper()
	event := session.NewEvent(f.ctx, invocationID)
	event.Author = author
	event.Content = content
	if edit != nil {
		edit(event)
	}
	if err := f.services.Sessions.AppendEvent(f.ctx, f.session(), event); err != nil {
		f.t.Fatal(err)
	}
}

func (f *interruptedFixture) close() int {
	f.t.Helper()
	closed, err := CloseInterruptedToolCalls(f.ctx, f.services.Sessions, "app", "alice", "chat")
	if err != nil {
		f.t.Fatal(err)
	}
	return closed
}

func userText(text string) *genai.Content { return genai.NewContentFromText(text, genai.RoleUser) }

func modelText(text string) *genai.Content { return genai.NewContentFromText(text, genai.RoleModel) }

func toolCalls(ids ...string) *genai.Content {
	content := &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "searching", Thought: true}}}
	for _, id := range ids {
		content.Parts = append(content.Parts, &genai.Part{FunctionCall: &genai.FunctionCall{ID: id, Name: "web_search", Args: map[string]any{"query": id}}})
	}
	content.Parts[1].ThoughtSignature = []byte("continuation")
	return content
}

func toolResponses(ids ...string) *genai.Content {
	content := &genai.Content{Role: genai.RoleUser}
	for _, id := range ids {
		content.Parts = append(content.Parts, &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: id, Name: "web_search", Response: map[string]any{"result": id}}})
	}
	return content
}

func withPrompt(tokens int32) func(*session.Event) {
	return func(event *session.Event) {
		event.UsageMetadata = &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: tokens}
	}
}

func TestCloseInterruptedToolCallsAnswersTrailingCalls(t *testing.T) {
	f := newInterruptedFixture(t)
	f.append("turn", "user", userText("question"), nil)
	f.append("turn", interruptedTestAgent, toolCalls("done", "stopped"), nil)
	f.append("turn", interruptedTestAgent, toolResponses("done"), nil)
	f.append("metadata-title", "system", nil, func(event *session.Event) { event.Actions.StateDelta["title"] = "t" })

	if closed := f.close(); closed != 1 {
		t.Fatalf("closed = %d, want 1", closed)
	}
	if closed := f.close(); closed != 0 {
		t.Fatalf("second pass closed = %d, want 0", closed)
	}
	events := f.session().Events()
	last := events.At(events.Len() - 1)
	if last.InvocationID != "turn" || last.Author != interruptedTestAgent || last.Content.Role != genai.RoleUser {
		t.Fatalf("synthetic event = inv %q author %q role %q", last.InvocationID, last.Author, last.Content.Role)
	}
	if len(last.Content.Parts) != 1 {
		t.Fatalf("synthetic parts = %d, want 1", len(last.Content.Parts))
	}
	response := last.Content.Parts[0].FunctionResponse
	if response == nil || response.ID != "stopped" || response.Name != "web_search" || response.Response["error"] != InterruptedToolCallMessage {
		t.Fatalf("synthetic response = %#v", response)
	}
}

func TestInterruptedReceiptBelongsToItsInvocation(t *testing.T) {
	for _, conflict := range []string{"none", "branch", "scope", "invocation"} {
		t.Run(conflict, func(t *testing.T) {
			f := newInterruptedFixture(t)
			f.append("turn", interruptedTestAgent, toolCalls("shared"), func(e *session.Event) {
				e.Branch, e.IsolationScope = "root.a", "one"
			})
			f.append("turn", interruptedTestAgent, toolResponses("shared"), func(e *session.Event) {
				e.Branch, e.IsolationScope = "root.a", "one"
				switch conflict {
				case "branch":
					e.Branch = "root.b"
				case "scope":
					e.IsolationScope = "two"
				case "invocation":
					e.InvocationID = "other"
				}
			})
			if conflict == "none" {
				if f.close() != 0 {
					t.Fatal("repeated completed receipt")
				}
				return
			}
			if f.close() != 1 || f.close() != 0 {
				t.Fatal("foreign receipt hid a pending call or caused repeated repair")
			}
			events := f.session().Events()
			e := events.At(events.Len() - 1)
			if e.Author != interruptedTestAgent || e.InvocationID != "turn" || e.Branch != "root.a" || e.IsolationScope != "one" {
				t.Fatal("repair escaped its original scope")
			}
		})
	}
}

func TestCloseInterruptedToolCallsLeavesOtherHistoryAlone(t *testing.T) {
	t.Run("missing session", func(t *testing.T) {
		f := newInterruptedFixture(t)
		closed, err := CloseInterruptedToolCalls(f.ctx, f.services.Sessions, "app", "alice", "missing")
		if err != nil || closed != 0 {
			t.Fatalf("closed = %d, err = %v", closed, err)
		}
	})
	t.Run("call buried under a later turn", func(t *testing.T) {
		f := newInterruptedFixture(t)
		f.append("first", "user", userText("q1"), nil)
		f.append("first", interruptedTestAgent, toolCalls("orphan"), nil)
		f.append("second", "user", userText("q2"), nil)
		f.append("second", interruptedTestAgent, modelText("a2"), nil)
		if closed := f.close(); closed != 0 {
			t.Fatalf("closed = %d, want 0", closed)
		}
	})
	t.Run("completed tool loop", func(t *testing.T) {
		f := newInterruptedFixture(t)
		f.append("turn", "user", userText("q"), nil)
		f.append("turn", interruptedTestAgent, toolCalls("a"), nil)
		f.append("turn", interruptedTestAgent, toolResponses("a"), nil)
		f.append("turn", interruptedTestAgent, modelText("answer"), nil)
		if closed := f.close(); closed != 0 {
			t.Fatalf("closed = %d, want 0", closed)
		}
	})
	t.Run("long-running call stays pending", func(t *testing.T) {
		f := newInterruptedFixture(t)
		f.append("turn", "user", userText("q"), nil)
		f.append("turn", interruptedTestAgent, toolCalls("approval", "ordinary"), func(event *session.Event) {
			event.LongRunningToolIDs = []string{"approval"}
		})
		if closed := f.close(); closed != 1 {
			t.Fatalf("closed = %d, want 1", closed)
		}
		events := f.session().Events()
		response := events.At(events.Len() - 1).Content.Parts[0].FunctionResponse
		if response == nil || response.ID != "ordinary" {
			t.Fatalf("closed response = %#v, want only the ordinary call", response)
		}
	})
}

type compactionProbeLLM struct{ requests [][]*genai.Content }

func (*compactionProbeLLM) Capabilities() model.Capabilities { return model.Capabilities{} }

func (m *compactionProbeLLM) Name() string { return "probe" }

func (m *compactionProbeLLM) GenerateContent(ctx context.Context, request *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	compactionbridge.Compact(ctx, request, 1000, 500)
	m.requests = append(m.requests, request.Contents)
	return func(yield func(*model.LLMResponse, error) bool) {
		yield(&model.LLMResponse{
			Content:       modelText("answer"),
			UsageMetadata: &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 1000},
			FinishReason:  genai.FinishReasonStop,
		}, nil)
	}
}

type probeSummarizer struct{ windows [][]*session.Event }

func (s *probeSummarizer) SummarizeEvents(_ context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	s.windows = append(s.windows, events)
	return compaction.SummarizeResult{Content: modelText(fmt.Sprintf("summary %d", len(s.windows)))}, nil
}

// An interrupted turn in the middle of history used to leave an unanswered
// call that tail retention had to step around: the first compaction stopped
// short of it and every later one recorded it as an excluded hole.
func TestClosedInterruptedCallsDoNotBlockCompaction(t *testing.T) {
	f := newInterruptedFixture(t)
	f.append("first", "user", userText("q1"), nil)
	f.append("first", interruptedTestAgent, toolCalls("a1"), withPrompt(100))
	f.append("first", interruptedTestAgent, toolResponses("a1"), nil)
	f.append("first", interruptedTestAgent, modelText("a1"), withPrompt(120))
	f.append("stopped", "user", userText("q2"), nil)
	f.append("stopped", interruptedTestAgent, toolCalls("orphanA", "orphanB"), withPrompt(150))
	if closed := f.close(); closed != 2 {
		t.Fatalf("closed = %d, want 2", closed)
	}
	f.append("third", "user", userText("q3"), nil)
	for i := range 15 {
		id := fmt.Sprintf("c%d", i)
		f.append("third", interruptedTestAgent, toolCalls(id), withPrompt(int32(200+i)))
		f.append("third", interruptedTestAgent, toolResponses(id), nil)
	}
	f.append("third", interruptedTestAgent, modelText("a3"), withPrompt(1000))

	llm := &compactionProbeLLM{}
	rootAgent, err := llmagent.New(llmagent.Config{Name: interruptedTestAgent, Model: llm, Instruction: "system"})
	if err != nil {
		t.Fatal(err)
	}
	summarizer := &probeSummarizer{}
	agentRunner, err := runner.New(runner.Config{
		AppName: "app", Agent: rootAgent, SessionService: f.services.Sessions,
		Compaction: compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: 500, Summarizer: summarizer}),
	})
	if err != nil {
		t.Fatal(err)
	}
	for event, err := range agentRunner.Run(f.ctx, "alice", "chat", userText("q4"), agent.RunConfig{}) {
		if err != nil {
			t.Fatalf("run: %v (event %v)", err, event)
		}
	}

	if len(summarizer.windows) != 1 {
		t.Fatalf("summarizer calls = %d, want 1", len(summarizer.windows))
	}
	summarized := make(map[string]bool)
	for _, event := range summarizer.windows[0] {
		for _, part := range event.Content.Parts {
			if part.FunctionCall != nil {
				summarized[part.FunctionCall.ID] = true
			}
		}
	}
	if !summarized["orphanA"] || !summarized["orphanB"] || !summarized["c0"] || !summarized["c14"] {
		t.Fatalf("first compaction stopped short of the interrupted turn: %v", summarized)
	}
	var compactions int
	for event := range f.session().Events().All() {
		if record := event.Actions.Compaction; record != nil {
			compactions++
			if len(record.ExcludedEvents) != 0 {
				t.Fatalf("compaction excluded %v", record.ExcludedEvents)
			}
		}
	}
	if compactions != 1 {
		t.Fatalf("compaction events = %d, want 1", compactions)
	}
	if len(llm.requests) != 1 || len(llm.requests[0]) != 2 || llm.requests[0][0].Parts[0].Text != "summary 1" || llm.requests[0][1].Parts[0].Text != "q4" {
		t.Fatalf("expected only the summary and live question after compaction, got %v", llm.requests)
	}
}
