package runner_test

import (
	"context"
	"errors"
	"iter"
	"sync/atomic"
	"testing"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tool/toolauth"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/adk/v2/tuka/compactionbridge/continuation"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type scriptedModel struct {
	steps       []*model.LLMResponse
	calls       int
	firstFrames []*model.LLMResponse
}

func (*scriptedModel) Name() string                     { return "fixture" }
func (*scriptedModel) Capabilities() model.Capabilities { return model.Capabilities{} }
func (m *scriptedModel) GenerateContent(context.Context, *model.LLMRequest, bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.calls++
		if m.calls == 1 {
			for _, frame := range m.firstFrames {
				if frame == nil {
					yield(nil, errors.New("stream failed"))
					return
				}
				if !yield(frame, nil) {
					return
				}
			}
		}
		if m.calls > len(m.steps) {
			yield(nil, errors.New("unexpected generation"))
			return
		}
		if r := m.steps[m.calls-1]; r != nil {
			yield(r, nil)
		}
	}
}

func toolTurn(name string) *model.LLMResponse {
	return &model.LLMResponse{TurnComplete: true, Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "slot", Name: name, Args: map[string]any{"value": "expected"}}}}}}
}

func answer() *model.LLMResponse {
	return &model.LLMResponse{TurnComplete: true, Content: genai.NewContentFromText("answer", genai.RoleModel)}
}

type fixtureArgs struct {
	Value string `json:"value"`
}

type fixture struct {
	writes, asked, resumed atomic.Int32
	store                  session.Service
	model                  *scriptedModel
	run                    *runner.Runner
}

func newFixture(t *testing.T, store session.Service, steps []*model.LLMResponse, plugins ...*plugin.Plugin) *fixture {
	t.Helper()
	f := &fixture{store: store, model: &scriptedModel{steps: steps}}
	write, err := functiontool.New(functiontool.Config{Name: "write", Description: "synthetic write"}, func(ctx agent.Context, in fixtureArgs) (map[string]any, error) {
		f.writes.Add(1)
		if in.Value != "expected" {
			t.Error("executed changed arguments")
		}
		history, err := store.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u", SessionID: "sid"})
		if err != nil || history.Session.Events().Len() < 2 {
			t.Error("tool started before model commit")
		}
		return map[string]any{"ok": true}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	ask, err := functiontool.New(functiontool.Config{Name: "ask_user", Description: "synthetic question"}, func(ctx agent.Context, in fixtureArgs) (map[string]any, error) {
		if c := ctx.ToolConfirmation(); c != nil {
			f.resumed.Add(1)
			if !c.Confirmed || c.Payload != "reply" || in.Value != "expected" {
				t.Error("wrong confirmation data")
			}
			return map[string]any{"ok": true}, nil
		}
		f.asked.Add(1)
		return map[string]any{"status": "waiting"}, ctx.RequestConfirmation("question", nil)
	})
	if err != nil {
		t.Fatal(err)
	}
	a, err := continuation.NewChatAgent(llmagent.Config{Name: "agent", Model: f.model, Tools: []tool.Tool{write, ask}})
	if err != nil {
		t.Fatal(err)
	}
	f.run, err = runner.New(runner.Config{AppName: "app", Agent: a, SessionService: store, AutoCreateSession: true, PluginConfig: runner.PluginConfig{Plugins: plugins}})
	if err != nil {
		t.Fatal(err)
	}
	return f
}

func (f *fixture) send(ctx context.Context, input *genai.Content, limit int) (events []*session.Event, err error) {
	for e, err := range f.run.Run(ctx, "u", "sid", input, agent.RunConfig{MaxLLMCalls: limit}) {
		if err != nil {
			return events, err
		}
		events = append(events, e)
	}
	return events, nil
}

type failingStore struct {
	session.Service
	at, attempt int
	after       bool
}

var errDisk = errors.New("disk failure")

func (s *failingStore) AppendEvent(ctx context.Context, current session.Session, event *session.Event) error {
	s.attempt++
	if s.attempt != s.at || s.after {
		if err := s.Service.AppendEvent(ctx, current, event); err != nil {
			return err
		}
	}
	if s.attempt == s.at {
		return errDisk
	}
	return nil
}

func TestBarrierRejectsFailedOrUncertainWrites(t *testing.T) {
	for _, tc := range []struct {
		name       string
		at         int
		after      bool
		modelCalls int
		writes     int32
	}{
		{"user", 1, false, 0, 0}, {"model", 2, false, 1, 0}, {"model_unknown_commit", 2, true, 1, 0},
		{"results", 3, false, 1, 1}, {"results_unknown_commit", 3, true, 1, 1}, {"final", 4, false, 2, 1},
	} {
		t.Run(tc.name, func(t *testing.T) {
			store := &failingStore{Service: session.InMemoryService(), at: tc.at, after: tc.after}
			f := newFixture(t, store, []*model.LLMResponse{toolTurn("write"), answer()})
			events, err := f.send(t.Context(), genai.NewContentFromText("go", genai.RoleUser), 0)
			if !errors.Is(err, errDisk) || store.attempt != tc.at || f.model.calls != tc.modelCalls || f.writes.Load() != tc.writes || len(events) != max(0, tc.at-2) {
				t.Fatalf("err=%v appends=%d calls=%d writes=%d yielded=%d", err, store.attempt, f.model.calls, f.writes.Load(), len(events))
			}
		})
	}
}

func TestDispatchRequiresOriginalCommittedEvent(t *testing.T) {
	for _, kind := range []string{"change_args", "change_scope", "change_branch", "swap", "swap_and_change_source", "mark_interrupted", "downgrade", "consumer_stop", "consumer_change", "cancel", "duplicate", "truncated", "interrupted", "empty", "budget"} {
		t.Run(kind, func(t *testing.T) {
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			plug, err := plugin.New(plugin.Config{Name: "fixture", OnEventCallback: func(_ agent.InvocationContext, e *session.Event) (*session.Event, error) {
				switch kind {
				case "change_scope":
					e.IsolationScope = "different"
				case "change_branch":
					e.Branch = "different"
				case "change_args":
					e.Content.Parts[0].FunctionCall.Args["value"] = "changed"
				case "swap":
					other := *e
					other.Content = answer().Content
					return &other, nil
				case "swap_and_change_source":
					other := *e
					other.Content = toolTurn("write").Content
					e.Content.Parts[0].FunctionCall.Args["value"] = "changed"
					return &other, nil
				case "mark_interrupted":
					e.Interrupted = true
				case "downgrade":
					e.Partial = true
				}
				return nil, nil
			}})
			if err != nil {
				t.Fatal(err)
			}
			step := toolTurn("write")
			switch kind {
			case "duplicate":
				step.Content.Parts = append(step.Content.Parts, step.Content.Parts[0])
			case "truncated":
				step.Partial = true
				step.TurnComplete = false
			case "interrupted":
				step.Interrupted = true
			case "empty":
				step = nil
			}
			f := newFixture(t, session.InMemoryService(), []*model.LLMResponse{step, answer()}, plug)
			var runErr error
			for e, err := range f.run.Run(ctx, "u", "sid", genai.NewContentFromText("go", genai.RoleUser), agent.RunConfig{MaxLLMCalls: 1}) {
				if err != nil {
					runErr = err
					break
				}
				if kind == "consumer_stop" {
					break
				}
				if kind == "consumer_change" {
					e.Content.Parts[0].FunctionCall.Args["value"] = "changed"
				}
				if kind == "cancel" {
					cancel()
				}
			}
			if kind == "budget" {
				if !errors.Is(runErr, agent.ErrLLMCallsLimitExceeded) || f.writes.Load() != 1 || f.model.calls != 1 {
					t.Fatalf("wrong budget behavior: %v", runErr)
				}
				return
			}
			if kind != "consumer_stop" && kind != "truncated" && runErr == nil {
				t.Error("expected failure")
			}
			if f.writes.Load() != 0 || f.model.calls != 1 {
				t.Fatalf("writes=%d model calls=%d", f.writes.Load(), f.model.calls)
			}
		})
	}
}

func TestTerminalStreamBoundaries(t *testing.T) {
	for _, kind := range []string{"late_error", "second_final", "late_preview", "late_reset", "error_after_preview", "reset", "preview_then_text"} {
		t.Run(kind, func(t *testing.T) {
			preview := toolTurn("write")
			preview.Partial, preview.TurnComplete = true, false
			preview.Content.Parts[0].FunctionCall.Args["value"] = "uncommitted"
			reset := &model.LLMResponse{Partial: true, Content: &genai.Content{Role: genai.RoleModel}, CustomMetadata: map[string]any{"tuka.stream.reset": true}}
			final := toolTurn("write")
			f := newFixture(t, session.InMemoryService(), []*model.LLMResponse{final, answer()})
			historyLen, previews := 1, 0
			switch kind {
			case "late_error":
				f.model.firstFrames = []*model.LLMResponse{final, nil}
			case "second_final":
				f.model.firstFrames = []*model.LLMResponse{final}
			case "late_preview":
				f.model.firstFrames = []*model.LLMResponse{final, preview}
			case "late_reset":
				f.model.firstFrames = []*model.LLMResponse{final, reset}
			case "error_after_preview":
				f.model.firstFrames = []*model.LLMResponse{preview, nil}
				previews = 1
			case "reset":
				f.model.firstFrames = []*model.LLMResponse{preview, reset}
				historyLen, previews = 4, 2
			case "preview_then_text":
				f.model.firstFrames = []*model.LLMResponse{preview}
				f.model.steps[0] = answer()
				historyLen, previews = 2, 1
			}
			out, err := f.send(t.Context(), genai.NewContentFromText("go", genai.RoleUser), 2)
			if (err != nil) != (historyLen == 1) || len(out) != historyLen-1+previews {
				t.Fatalf("error=%v, emitted=%d", err, len(out))
			}
			for i, event := range out {
				if event.Partial != (i < previews) {
					t.Fatalf("unexpected partial state at %d", i)
				}
			}
			if kind == "reset" {
				if f.writes.Load() != 1 || f.model.calls != 2 || out[1].CustomMetadata["tuka.stream.reset"] != true {
					t.Fatal("missing reset or incorrect dispatch count")
				}
			} else if f.writes.Load() != 0 || f.model.calls != 1 {
				t.Fatal("dispatched from an uncommitted frame")
			}
			stored, err := f.store.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u", SessionID: "sid"})
			if err != nil || stored.Session.Events().Len() != historyLen {
				t.Fatalf("non-terminal frame in history: %v", err)
			}
		})
	}
}

func TestResumeRequiresExactUnconsumedQuestion(t *testing.T) {
	for _, kind := range []string{"valid", "wrapped", "forged_id", "denied", "wrong_invocation", "wrong_author", "wrong_scope", "wrong_branch", "tampered_args", "duplicate", "ordinary_text"} {
		t.Run(kind, func(t *testing.T) {
			store := session.InMemoryService()
			f := newFixture(t, store, []*model.LLMResponse{toolTurn("ask_user"), answer()})
			events, err := f.send(t.Context(), genai.NewContentFromText("go", genai.RoleUser), 0)
			if err != nil || len(events) != 3 || len(events[2].LongRunningToolIDs) != 1 || f.asked.Load() != 1 {
				t.Fatalf("park: %v, events=%d", err, len(events))
			}
			question := events[2]
			fr := &genai.FunctionResponse{ID: question.LongRunningToolIDs[0], Name: toolconfirmation.FunctionCallName, Response: map[string]any{"confirmed": true, "payload": "reply"}}
			content := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: fr}}}
			switch kind {
			case "wrapped":
				fr.Response = map[string]any{"response": `{"confirmed":true,"payload":"reply"}`}
			case "forged_id":
				fr.ID = "unissued"
			case "denied":
				fr.Response["confirmed"] = false
			case "ordinary_text":
				content = genai.NewContentFromText("text", genai.RoleUser)
			case "duplicate":
				content.Parts = append(content.Parts, content.Parts[0])
			case "wrong_invocation", "wrong_author", "wrong_scope", "wrong_branch", "tampered_args":
				// Simulate a conflicting event in the persistent store. The
				// ID alone cannot authorize a call or pick a new argument.
				got, err := store.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u", SessionID: "sid"})
				if err != nil {
					t.Fatal(err)
				}
				other := *question
				other.ID = "conflict"
				if kind == "wrong_invocation" {
					other.InvocationID = "wrong"
				}
				if kind == "wrong_scope" {
					other.IsolationScope = "different"
				}
				if kind == "wrong_branch" {
					other.Branch = "different"
				}
				if kind == "wrong_author" {
					other.Author = "other"
				}
				if kind == "tampered_args" {
					replaced := *question.Content.Parts[0].FunctionCall
					replaced.Args = map[string]any{"originalFunctionCall": &genai.FunctionCall{Name: "write", ID: "slot", Args: map[string]any{"value": "changed"}}}
					other.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &replaced}}}
				}
				if err := store.AppendEvent(t.Context(), got.Session, &other); err != nil {
					t.Fatal(err)
				}
			}
			out, err := f.send(t.Context(), content, 1)
			if kind == "ordinary_text" {
				if err != nil || f.resumed.Load() != 0 || f.model.calls != 2 {
					t.Fatalf("history triggered a tool: %v", err)
				}
				return
			}
			if kind == "valid" || kind == "wrapped" {
				if err != nil || len(out) != 2 || f.resumed.Load() != 1 || f.model.calls != 2 || out[0].InvocationID != question.InvocationID {
					t.Fatalf("resume: %v, events=%d", err, len(out))
				}
				_, err = f.send(t.Context(), content, 1)
				if err == nil || f.resumed.Load() != 1 || f.model.calls != 2 {
					t.Fatal("repeated answer executed the tool again")
				}
			} else if err == nil || f.resumed.Load() != 0 || f.model.calls != 1 {
				t.Fatalf("unexpected dispatch: %v", err)
			}
			if f.writes.Load() != 0 || f.asked.Load() != 1 {
				t.Fatal("incorrect tool was run")
			}
		})
	}
}

func TestOperatorCallBudget(t *testing.T) {
	for _, tc := range []struct {
		env      string
		explicit int
		limited  bool
	}{
		{"1", 0, true}, {"1", 2, false}, {"1", -1, false},
		{"-1", 1, true}, {"-1", 0, false}, {"invalid", 0, false},
	} {
		t.Run(tc.env, func(t *testing.T) {
			t.Setenv("ADK_MAX_LLM_CALLS", tc.env)
			f := newFixture(t, session.InMemoryService(), []*model.LLMResponse{toolTurn("write"), answer()})
			_, err := f.send(t.Context(), genai.NewContentFromText("go", genai.RoleUser), tc.explicit)
			if tc.limited {
				if !errors.Is(err, agent.ErrLLMCallsLimitExceeded) || f.model.calls != 1 {
					t.Fatalf("limit ignored: %d %v", f.model.calls, err)
				}
			} else if err != nil || f.model.calls != 2 {
				t.Fatalf("wrong limit: %d %v", f.model.calls, err)
			}
			if f.writes.Load() != 1 {
				t.Fatalf("writes=%d", f.writes.Load())
			}
		})
	}
}

func TestCommittedConfirmationIsImmutable(t *testing.T) {
	f := newFixture(t, session.InMemoryService(), []*model.LLMResponse{toolTurn("ask_user"), answer()})
	events, err := f.send(t.Context(), genai.NewContentFromText("go", genai.RoleUser), 0)
	if err != nil || len(events) != 3 {
		t.Fatalf("park: %v", err)
	}
	request := events[2].LongRunningToolIDs[0]
	body := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{Name: toolconfirmation.FunctionCallName, ID: request, Response: map[string]any{"confirmed": true, "payload": "reply"}}}}}
	var stopped bool
	for e, err := range f.run.Run(t.Context(), "u", "sid", body, agent.RunConfig{}, runner.WithYieldUserMessage()) {
		if err != nil {
			stopped = true
			break
		}
		if e.Author == "user" {
			e.Content.Parts[0].FunctionResponse.Response["payload"] = "edited"
		}
	}
	if !stopped || f.resumed.Load() != 0 || f.model.calls != 1 || f.writes.Load() != 0 {
		t.Fatal("consumer edit dispatched a tool")
	}
}

func TestControlRejectedBeforeAppend(t *testing.T) {
	store := session.InMemoryService()
	f := newFixture(t, store, []*model.LLMResponse{toolTurn("ask_user"), answer()})
	events, err := f.send(t.Context(), genai.NewContentFromText("go", genai.RoleUser), 0)
	if err != nil || len(events) != 3 {
		t.Fatalf("park: %v", err)
	}
	id := events[2].LongRunningToolIDs[0]
	fr := &genai.FunctionResponse{Name: toolconfirmation.FunctionCallName, ID: id, Response: map[string]any{"confirmed": true, "payload": "reply"}}
	body := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: fr}}}
	for _, bad := range []string{"unissued", "mixed", "extra", "declined", "duplicate", "credential", "malformed", "tool_receipt", "original_call", "second_receipt"} {
		part, response := *body.Parts[0], *fr
		part.FunctionResponse = &response
		msg := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{&part}}
		switch bad {
		case "unissued":
			response.ID = "unknown"
		case "mixed":
			part.Text = "also a message"
		case "extra":
			msg.Parts = append(msg.Parts, &genai.Part{Text: "also a message"})
		case "declined":
			response.Response = map[string]any{"confirmed": false}
		case "duplicate":
			msg.Parts = append(msg.Parts, &part)
		case "credential":
			response.Name = toolauth.RequestCredentialFunctionCallName
		case "tool_receipt":
			response.Name = "ask_user"
		case "original_call":
			response.ID, response.Name = "slot", "ask_user"
		case "second_receipt":
			response.ID, response.Name = "detached", "ask_user"
			msg.Parts = append(msg.Parts, &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: id, Name: "ask_user"}})
		case "malformed":
			response.Response = map[string]any{"response": "{"}
		}
		if _, err := f.send(t.Context(), msg, 1); err == nil {
			t.Fatalf("accepted %s", bad)
		}
		got, err := store.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u", SessionID: "sid"})
		if err != nil || got.Session.Events().Len() != 4 || f.resumed.Load() != 0 || f.model.calls != 1 {
			t.Fatalf("invalid answer changed history or resumed %s: %v", bad, err)
		}
	}
	var inputID string
	for e, err := range f.run.Run(t.Context(), "u", "sid", body, agent.RunConfig{}, runner.WithYieldUserMessage()) {
		if err != nil || e.Author != "user" {
			t.Fatalf("commit: %v", err)
		}
		inputID = e.ID
		break
	}
	if inputID == "" {
		t.Fatal("missing input")
	}
	for _, bad := range []string{"missing_marker", "wrong_id", "changed_payload"} {
		ctx := t.Context()
		switch bad {
		case "wrong_id":
			ctx = runner.WithPersistedConfirmation(ctx, "other")
		case "changed_payload":
			ctx = runner.WithPersistedConfirmation(ctx, inputID)
			body.Parts[0] = &genai.Part{FunctionResponse: &genai.FunctionResponse{Name: fr.Name, ID: id, Response: map[string]any{"confirmed": true, "payload": "edited"}}}
		}
		if _, err := f.send(ctx, body, 1); err == nil {
			t.Fatalf("reused %s", bad)
		}
		body.Parts[0] = &genai.Part{FunctionResponse: fr}
		got, err := store.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u", SessionID: "sid"})
		if err != nil || got.Session.Events().Len() != 5 || f.resumed.Load() != 0 || f.model.calls != 1 {
			t.Fatalf("invalid replay changed history or resumed %s: %v", bad, err)
		}
	}
	ctx := runner.WithPersistedConfirmation(t.Context(), inputID)
	if _, err := f.send(ctx, body, 1); err != nil || f.resumed.Load() != 1 || f.model.calls != 2 {
		t.Fatalf("valid replay: %v", err)
	}
	if _, err := f.send(ctx, body, 1); err == nil || f.resumed.Load() != 1 || f.model.calls != 2 {
		t.Fatal("resumed consumed checkpoint")
	}
	got, err := store.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u", SessionID: "sid"})
	if err != nil || got.Session.Events().Len() != 7 {
		t.Fatalf("extra input: %v", err)
	}
}

// A restored confirmation can carry a legacy branch and isolation scope.
// Its answer, the resumed receipt and the next model step must stay there.
func TestRestoredQuestionKeepsIsolation(t *testing.T) {
	ctx := t.Context()
	first := newFixture(t, session.InMemoryService(), []*model.LLMResponse{toolTurn("ask_user")})
	events, err := first.send(ctx, genai.NewContentFromText("ask", genai.RoleUser), 1)
	if err != nil || len(events) != 3 {
		t.Fatalf("park: %v (%d events)", err, len(events))
	}
	store := session.InMemoryService()
	created, err := store.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u", SessionID: "sid"})
	if err != nil {
		t.Fatal(err)
	}
	for _, e := range events {
		restored := *e
		restored.Branch = "parent.child"
		restored.IsolationScope = "saved-scope"
		if err := store.AppendEvent(ctx, created.Session, &restored); err != nil {
			t.Fatal(err)
		}
	}
	f := newFixture(t, store, []*model.LLMResponse{answer()})
	fr := &genai.FunctionResponse{ID: events[2].LongRunningToolIDs[0], Name: toolconfirmation.FunctionCallName, Response: map[string]any{"confirmed": true, "payload": "reply"}}
	reply := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: fr}}}
	out, err := f.send(ctx, reply, 1)
	if err != nil || len(out) != 2 || f.resumed.Load() != 1 {
		t.Fatalf("resume: %v (%d events)", err, len(out))
	}
	stored, err := store.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u", SessionID: "sid"})
	if err != nil {
		t.Fatal(err)
	}
	history := stored.Session.Events()
	if history.Len() != 6 {
		t.Fatalf("%d events", history.Len())
	}
	for i := 3; i < history.Len(); i++ {
		e := history.At(i)
		if e.IsolationScope != "saved-scope" || e.Branch != "parent.child" || e.InvocationID != events[2].InvocationID {
			t.Errorf("event %d has branch %q and scope %q", i, e.Branch, e.IsolationScope)
		}
	}
}
