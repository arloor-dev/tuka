package api

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/hitl"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// Each Runner owns a fresh session service and model; the only shared state
// between the pause and resume runs is a closed and reopened SQLite file.
type checkpointModel struct {
	round    int
	parallel bool
	calls    int
}

func (*checkpointModel) Name() string                     { return "checkpoint-model" }
func (*checkpointModel) Capabilities() model.Capabilities { return model.Capabilities{} }
func (m *checkpointModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.calls++
		seen := map[string][]any{}
		for _, c := range req.Contents {
			for _, p := range c.Parts {
				if fr := p.FunctionResponse; fr != nil {
					seen[fr.ID] = append(seen[fr.ID], fr.Response["value"])
				}
			}
		}
		for i := 1; i <= m.round; i++ {
			id := fmt.Sprintf("ask-%d", i)
			if fmt.Sprint(seen[id]) != fmt.Sprintf("[choice-%d]", i) {
				yield(nil, fmt.Errorf("round %d: expected final answer for %s, got %v", m.round, id, seen))
				return
			}
		}
		if m.parallel && m.round > 0 && fmt.Sprint(seen["sibling"]) != "[done]" {
			yield(nil, fmt.Errorf("missing parallel result: %v", seen))
			return
		}
		parts := []*genai.Part{{Text: "finished"}}
		if m.round < 2 {
			parts = []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: fmt.Sprintf("ask-%d", m.round+1), Name: "ask_user", Args: map[string]any{}}}}
			if m.parallel && m.round == 0 {
				parts = append(parts, &genai.Part{FunctionCall: &genai.FunctionCall{ID: "sibling", Name: "count_work", Args: map[string]any{}}})
			}
		}
		yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: parts}, TurnComplete: true}, nil)
	}
}

func TestQuestionRecoverySQLiteCheckpoint(t *testing.T) {
	for _, parallel := range []bool{false, true} {
		t.Run(fmt.Sprintf("parallel=%t", parallel), func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "session.db")
			var confirmationID, invocation string
			for round := 0; round < 3; round++ {
				func() {
					ctx := t.Context()
					services, err := tukaruntime.NewPersistentServices(ctx, path)
					if err != nil {
						t.Fatal(err)
					}
					defer services.Close()
					asks, resumed, siblings := 0, 0, 0
					ask, err := functiontool.New(functiontool.Config{Name: "ask_user", Description: "ask"}, func(ctx agent.Context, _ struct{}) (map[string]any, error) {
						if tc := ctx.ToolConfirmation(); tc != nil {
							resumed++
							return map[string]any{"value": tc.Payload}, nil
						}
						asks++
						return map[string]any{"value": "pending"}, ctx.RequestConfirmation("choose", nil)
					})
					if err != nil {
						t.Fatal(err)
					}
					sibling, err := functiontool.New(functiontool.Config{Name: "count_work", Description: "count"}, func(agent.Context, struct{}) (map[string]any, error) {
						siblings++
						return map[string]any{"value": "done"}, nil
					})
					if err != nil {
						t.Fatal(err)
					}
					m := &checkpointModel{round: round, parallel: parallel}
					a, err := agentapp.New(agentapp.Config{Model: m, Tools: []tool.Tool{ask, sibling}})
					if err != nil {
						t.Fatal(err)
					}
					r, err := runner.New(runner.Config{AppName: "probe", Agent: a, SessionService: services.Sessions, AutoCreateSession: true})
					if err != nil {
						t.Fatal(err)
					}
					msg := genai.NewContentFromText("begin", genai.RoleUser)
					if round > 0 {
						msg = &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{Name: toolconfirmation.FunctionCallName, ID: confirmationID, Response: map[string]any{"confirmed": true, "payload": fmt.Sprintf("choice-%d", round)}}}}}
					}
					if round == 1 { // Stop immediately after the durable user input and retry on a fresh session snapshot.
						var eventID string
						for ev, err := range r.Run(ctx, "user", "session", msg, agent.RunConfig{}, runner.WithYieldUserMessage()) {
							if err != nil {
								t.Fatal(err)
							}
							if ev.Author != "user" {
								t.Fatal("expected confirmation input first")
							}
							eventID = ev.ID
							break
						}
						if eventID == "" {
							t.Fatal("missing user receipt")
						}
						ctx = runner.WithPersistedConfirmation(ctx, eventID)
					}
					confirmationID = ""
					finished := false
					for e, err := range r.Run(ctx, "user", "session", msg, agent.RunConfig{MaxLLMCalls: 2}) {
						if err != nil {
							t.Fatal(err)
						}
						if e.Content == nil {
							continue
						}
						for _, p := range e.Content.Parts {
							if p.FunctionCall != nil && p.FunctionCall.Name == toolconfirmation.FunctionCallName {
								if invocation != "" && invocation != e.InvocationID {
									t.Fatal("resume changed invocation")
								}
								invocation = e.InvocationID
								confirmationID = p.FunctionCall.ID
							}
							finished = finished || p.Text == "finished"
						}
					}
					if m.calls != 1 || (asks == 1) != (round < 2) || (resumed == 1) != (round > 0) || (siblings == 1) != (parallel && round == 0) || (confirmationID != "") != (round < 2) || finished != (round == 2) {
						t.Fatalf("round %d calls=%d asks=%d resumed=%d siblings=%d pending=%t finished=%t", round, m.calls, asks, resumed, siblings, confirmationID != "", finished)
					}
				}()
			}
		})
	}
}

func TestQuestionRecoveryOverHTTP(t *testing.T) {
	path := filepath.Join(t.TempDir(), "durable.db")
	workspace := t.TempDir()
	var sid, id string
	for n := 0; n < 3; n++ {
		func() {
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			sv, err := tukaruntime.NewPersistentServices(ctx, path)
			if err != nil {
				t.Fatal(err)
			}
			defer sv.Close()
			b := hitl.NewBroker()
			b.Store = hitl.NewStore(sv.DB(), sv.ReadDB(), "fixture", sv.Sessions)
			at, err := tools.NewAskUserTool(b)
			if err != nil {
				t.Fatal(err)
			}
			m := &askUserTestModel{}
			if n > 0 {
				m.step.Store(1)
			}
			a, err := agentapp.New(agentapp.Config{Model: m, Tools: []tool.Tool{at}})
			if err != nil {
				t.Fatal(err)
			}
			rr, err := runner.New(runner.Config{AppName: "fixture", Agent: a, SessionService: sv.Sessions, AutoCreateSession: true})
			if err != nil {
				t.Fatal(err)
			}
			srv, err := NewServer(Config{AppName: "fixture", Sessions: sv.Sessions, Runner: rr, InternalAPIKey: testInternalAPIKey, Questions: b, WorkspaceDir: workspace})
			if err != nil {
				t.Fatal(err)
			}
			serve := func(method, url, body string) *httptest.ResponseRecorder {
				req := httptest.NewRequest(method, url, strings.NewReader(body))
				setTestIdentity(req, "local")
				out := httptest.NewRecorder()
				srv.ServeHTTP(out, req)
				return out
			}
			if n == 0 {
				out := serve("POST", "/api/chat/run_sse", `{"message":"choose storage"}`)
				if !strings.Contains(out.Body.String(), `"status":"waiting_for_user"`) {
					t.Fatalf("first run: %s", out.Body.String())
				}
				qs := b.PendingForUser("local")
				if len(qs) != 1 {
					t.Fatal("missing pending question")
				}
				sid, id = qs[0].SessionID, qs[0].RequestID
				return
			}
			if n == 1 {
				out := serve("GET", "/api/chat/sessions/"+sid, "")
				if !strings.Contains(out.Body.String(), `"pendingQuestion"`) || !strings.Contains(out.Body.String(), `"running":false`) {
					t.Fatalf("reloaded: %s", out.Body.String())
				}
				for i := 0; i < 2; i++ {
					out = serve("POST", "/api/chat/sessions/"+sid+"/questions/"+id+"/answer", `{"answers":[{"questionId":"q_db","customText":"fixture-choice"}]}`)
					if out.Code != 200 {
						t.Fatal(out.Body.String())
					}
				}
				return
			}
			done := make(chan struct{})
			go func() { defer close(done); srv.RunQuestionContinuations(ctx) }()
			defer func() { cancel(); <-done }()
			deadline := time.Now().Add(6 * time.Second)
			for {
				r, err := b.Store.Lookup(ctx, "local", sid, id)
				if err != nil {
					t.Fatal(err)
				}
				if r.Phase == hitl.Closed {
					break
				}
				if r.Phase == hitl.NeedsReview || time.Now().After(deadline) {
					t.Fatalf("phase=%s reason=%s", r.Phase, r.Reason)
				}
				time.Sleep(5 * time.Millisecond)
			}
			out := serve("GET", "/api/chat/sessions/"+sid, "")
			if m.step.Load() != 2 || !strings.Contains(out.Body.String(), "fixture-choice") || !strings.Contains(out.Body.String(), "Got your answer:") {
				t.Fatal(out.Body.String())
			}
		}()
	}
}

// This model represents an external write AFTER a confirmed answer. The tool
// writes its counter before the process is killed, never returning a result.
type afterAnswerModel struct{ askUserTestModel }

func (m *afterAnswerModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.step.Add(1)
		for _, c := range req.Contents {
			for _, p := range c.Parts {
				if fr := p.FunctionResponse; fr != nil && fr.Name == "ask_user" && fr.Response["status"] == "answered" {
					yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "after-answer", Name: "write_fixture", Args: map[string]any{}}}}}, TurnComplete: true}, nil)
					return
				}
			}
		}
		yield(nil, fmt.Errorf("model did not receive final ask_user result"))
	}
}

func TestQuestionRecoveryProcessCrashes(t *testing.T) {
	if phase := os.Getenv("TUKA_TEST_QUESTION_PHASE"); phase != "" {
		questionProcess(t, os.Getenv("TUKA_TEST_QUESTION_DIR"), phase)
		return
	}
	for _, scenario := range []string{"complete", "claim", "input", "result", "final", "effect", "cancel"} {
		t.Run(scenario, func(t *testing.T) {
			dir := t.TempDir()
			for _, phase := range []string{"ask", "accept", scenario, "verify-" + scenario} {
				ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
				cmd := exec.CommandContext(ctx, os.Args[0], "-test.run=^TestQuestionRecoveryProcessCrashes$")
				cmd.Env = append(os.Environ(), "TUKA_TEST_QUESTION_PHASE="+phase, "TUKA_TEST_QUESTION_DIR="+dir)
				out, err := cmd.CombinedOutput()
				cancel()
				expectKill := !strings.HasPrefix(phase, "verify-") && phase != "complete"
				if expectKill {
					if _, statErr := os.Stat(filepath.Join(dir, phase+".kill")); statErr != nil || err == nil {
						t.Fatalf("%s did not reach crash boundary: %s, %v", phase, out, err)
					}
				} else if err != nil {
					t.Fatalf("%s: %s %v", phase, out, err)
				}
			}
		})
	}
}
func questionProcess(t *testing.T, dir, phase string) {
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	sv, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(dir, "test.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()
	b := hitl.NewBroker()
	b.Store = hitl.NewStore(sv.DB(), sv.ReadDB(), "fixture", sv.Sessions)
	crash := func() {
		if err := os.WriteFile(filepath.Join(dir, phase+".kill"), []byte("1"), 0600); err != nil {
			panic(err)
		}
		p, err := os.FindProcess(os.Getpid())
		if err != nil {
			panic(err)
		}
		if err = p.Kill(); err != nil {
			panic(err)
		}
		select {}
	}
	ask, err := tools.NewAskUserTool(b)
	if err != nil {
		t.Fatal(err)
	}
	effect, err := functiontool.New(functiontool.Config{Name: "write_fixture", Description: "fixture write"}, func(agent.Context, struct{}) (map[string]any, error) {
		f, err := os.OpenFile(filepath.Join(dir, "effect.count"), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0600)
		if err != nil {
			return nil, err
		}
		_, err = f.WriteString("1")
		if err == nil {
			err = f.Sync()
		}
		f.Close()
		if err != nil {
			return nil, err
		}
		if phase == "effect" {
			crash()
		}
		return map[string]any{"ok": true}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	m := &askUserTestModel{}
	if phase != "ask" {
		m.step.Store(1)
	}
	var llm model.LLM = m
	if phase == "effect" {
		llm = &afterAnswerModel{}
	}
	ag, err := agentapp.New(agentapp.Config{Model: llm, Tools: []tool.Tool{ask, effect}})
	if err != nil {
		t.Fatal(err)
	}
	rr, err := runner.New(runner.Config{Agent: ag, AppName: "fixture", SessionService: sv.Sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	srv, err := NewServer(Config{AppName: "fixture", Sessions: sv.Sessions, Runner: rr, InternalAPIKey: testInternalAPIKey, WorkspaceDir: dir, Questions: b})
	if err != nil {
		t.Fatal(err)
	}
	if phase == "ask" {
		req := httptest.NewRequest("POST", "/api/chat/run_sse", strings.NewReader(`{"message":"test"}`))
		setTestIdentity(req, "local")
		out := httptest.NewRecorder()
		srv.ServeHTTP(out, req)
		qs := b.PendingForUser("local")
		if len(qs) != 1 {
			t.Fatalf("expected a durable pause: %s", out.Body.String())
		}
		ids, _ := json.Marshal(qs[0])
		if err = os.WriteFile(filepath.Join(dir, "question"), ids, 0600); err != nil {
			t.Fatal(err)
		}
		crash()
	}
	var q hitl.PendingQuestion
	raw, err := os.ReadFile(filepath.Join(dir, "question"))
	if err != nil {
		t.Fatal(err)
	}
	if err = json.Unmarshal(raw, &q); err != nil {
		t.Fatal(err)
	}
	res := hitl.Resolution{Status: "answered", Answers: []hitl.QuestionAnswer{{QuestionID: "q_db", CustomText: "fixture-choice"}}}
	if phase == "accept" {
		if p := b.PendingForSession("local", q.SessionID); p == nil || p.RequestID != q.RequestID {
			t.Fatal("lost question")
		}
		var calls sync.WaitGroup
		errs := make(chan error, 100)
		for range 100 {
			calls.Go(func() { errs <- b.Accept(ctx, "local", q.SessionID, q.RequestID, res, "", "") })
		}
		calls.Wait()
		close(errs)
		for e := range errs {
			if e != nil {
				t.Fatal(e)
			}
		}
		res.Answers[0].CustomText = "different"
		if e := b.Accept(ctx, "local", q.SessionID, q.RequestID, res, "", ""); !errors.Is(e, hitl.ErrAnswerConflict) {
			t.Fatalf("conflict: %v", e)
		}
		crash()
	}
	if phase == "cancel" {
		if ok, e := b.Cancel(ctx, q.UserID, q.SessionID); e != nil || !ok {
			t.Fatalf("cancel %v %v", ok, e)
		}
		crash()
	}
	if phase == "claim" || phase == "input" || phase == "result" || phase == "final" {
		row, e := b.Store.Lookup(ctx, q.UserID, q.SessionID, q.RequestID)
		if e != nil {
			t.Fatal(e)
		}
		if e = b.Store.Transition(ctx, row, hitl.Resuming, ""); e != nil {
			t.Fatal(e)
		}
		row.Phase = hitl.Resuming
		if phase == "claim" {
			crash()
		}
		for ev, e := range rr.Run(hitl.WithResume(ctx, row), q.UserID, q.SessionID, row.Input(), agent.RunConfig{}, runner.WithYieldUserMessage()) {
			if e != nil {
				t.Fatal(e)
			}
			if ev.Content == nil {
				continue
			}
			if phase == "input" && ev.Author == "user" {
				crash()
			}
			for _, p := range ev.Content.Parts {
				if phase == "result" && p.FunctionResponse != nil && p.FunctionResponse.Response["status"] == "answered" {
					crash()
				}
				if phase == "final" && strings.Contains(p.Text, "Got your answer:") {
					crash()
				}
			}
		}
		t.Fatal("crash boundary not reached")
	}
	if phase == "effect" {
		srv.RunQuestionContinuations(ctx)
		t.Fatal("expected crash inside tool")
	}
	if phase == "complete" || strings.HasPrefix(phase, "verify-") && phase != "verify-complete" {
		r, err := b.Store.Lookup(ctx, "local", q.SessionID, q.RequestID)
		if err != nil {
			t.Fatal(err)
		}
		again, err := srv.continueQuestion(ctx, r)
		if err != nil || again {
			t.Fatalf("recover: again=%v err=%v", again, err)
		}
	}
	r, err := b.Store.Lookup(ctx, "local", q.SessionID, q.RequestID)
	if err != nil {
		t.Fatal(err)
	}
	if r.Resolution.Answers[0].CustomText != "fixture-choice" {
		t.Fatal("lost saved answer")
	}
	if phase == "verify-cancel" {
		if r.Phase != hitl.StatusCancelled || m.step.Load() != 1 {
			t.Fatal("cancelled answer was dispatched")
		}
		if ok, e := b.Blocked(ctx, q.UserID, q.SessionID); e != nil || ok {
			t.Fatal("still blocked after cancellation", e)
		}
		return
	}
	if phase == "verify-result" {
		if r.Phase != hitl.NeedsReview || m.step.Load() != 1 {
			t.Fatal("tool result re-dispatched")
		}
		return
	}
	if phase == "verify-final" && m.step.Load() != 1 {
		t.Fatal("replayed completed output")
	}
	if phase == "verify-effect" {
		count, _ := os.ReadFile(filepath.Join(dir, "effect.count"))
		if !strings.Contains(r.Reason, "write_fixture") || r.Phase != hitl.NeedsReview || m.step.Load() != 1 || string(count) != "1" {
			t.Fatalf("unknown outcome replayed: phase=%s, count=%q, model=%d", r.Phase, count, m.step.Load())
		}
		return
	}
	if r.Phase != hitl.Closed {
		t.Fatalf("phase=%s reason=%s", r.Phase, r.Reason)
	}
	stored, err := srv.storedSession(ctx, "local", q.SessionID)
	if err != nil {
		t.Fatal(err)
	}
	inputs, results, final := 0, 0, 0
	for e := range stored.Events().All() {
		if e.Content == nil {
			continue
		}
		for _, p := range e.Content.Parts {
			if fr := p.FunctionResponse; fr != nil {
				if fr.Name == toolconfirmation.FunctionCallName {
					inputs++
				}
				if fr.Name == "ask_user" && fr.Response["status"] == "answered" {
					results++
				}
			}
			if strings.Contains(p.Text, "Got your answer:") && strings.Contains(p.Text, "fixture-choice") {
				final++
			}
		}
	}
	if inputs != 1 || results != 1 || final != 1 {
		t.Fatalf("input/result/final=%d/%d/%d", inputs, results, final)
	}
}

// Cancellation writes its own events without running the model. It must
// therefore recover the same identity as Runner would for a real answer.
func TestRestoredQuestionCancellationScope(t *testing.T) {
	for _, stage := range []string{"waiting", "input", "other_scope", "other_branch", "other_invocation"} {
		t.Run(stage, func(t *testing.T) {
			ctx := t.Context()
			sv, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "scope.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer sv.Close()
			b := hitl.NewBroker()
			b.Store = hitl.NewStore(sv.DB(), sv.ReadDB(), "app", sv.Sessions)
			s := &Server{cfg: Config{AppName: "app", AgentName: "current", Sessions: sv.Sessions, Questions: b}}
			created, err := sv.Sessions.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u", SessionID: "sid"})
			if err != nil {
				t.Fatal(err)
			}
			call := &genai.FunctionCall{ID: "ask", Name: "ask_user", Args: map[string]any{"question": "choose"}}
			confirmation := &genai.FunctionCall{ID: "confirmation", Name: toolconfirmation.FunctionCallName, Args: map[string]any{"originalFunctionCall": call}}
			var anchor, checkpoint string
			for _, fc := range []*genai.FunctionCall{call, confirmation} {
				e := session.NewEvent(ctx, "inv")
				e.Author, e.Branch, e.IsolationScope = "original", "parent.child", "saved"
				e.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: fc}}}
				if fc == call {
					anchor = e.ID
				} else {
					checkpoint = e.ID
					e.LongRunningToolIDs = []string{fc.ID}
				}
				if err := sv.Sessions.AppendEvent(ctx, created.Session, e); err != nil {
					t.Fatal(err)
				}
			}
			r, err := b.Store.Create(ctx, hitl.PendingQuestion{UserID: "u", SessionID: "sid", InvocationID: "inv", CallID: call.ID}, hitl.Origin{}, anchor, true)
			if err != nil {
				t.Fatal(err)
			}
			if ok, err := b.Store.Checkpoint(ctx, r, confirmation.ID, checkpoint); err != nil || !ok {
				t.Fatal("checkpoint", err)
			}
			if ok, err := b.Cancel(ctx, "u", "sid"); err != nil || !ok {
				t.Fatal("cancel", err)
			}
			if stage != "waiting" {
				e := session.NewEvent(ctx, "inv")
				e.Author, e.Branch, e.IsolationScope = "user", "parent.child", "saved"
				switch stage {
				case "other_scope":
					e.IsolationScope = "other"
				case "other_branch":
					e.Branch = "other"
				case "other_invocation":
					e.InvocationID = "other"
				}
				e.Content = &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: confirmation.ID, Name: confirmation.Name, Response: map[string]any{"confirmed": false}}}}}
				if err := sv.Sessions.AppendEvent(ctx, created.Session, e); err != nil {
					t.Fatal(err)
				}
			}
			r, err = b.Store.Lookup(ctx, "u", "sid", r.RequestID)
			if err != nil || r.Phase != hitl.Stopping {
				t.Fatal("missing cancellation", err)
			}
			for range 2 {
				if retry, err := s.continueQuestion(ctx, r); retry || err != nil {
					t.Fatal("continue", err)
				}
			}
			stored, err := s.storedSession(ctx, "u", "sid")
			if err != nil {
				t.Fatal(err)
			}
			r, err = b.Store.Lookup(ctx, "u", "sid", r.RequestID)
			if err != nil {
				t.Fatal(err)
			}
			if strings.HasPrefix(stage, "other_") {
				if r.Phase != hitl.NeedsReview || stored.Events().Len() != 3 {
					t.Fatal("foreign cancellation was used", r.Phase, stored.Events().Len())
				}
				return
			}
			ev, err := r.Evidence(stored.Events())
			if err != nil || r.Phase != hitl.StatusCancelled || stored.Events().Len() != 4 || ev.InputEvent == "" || ev.ResultEvent == "" {
				t.Fatalf("phase=%s events=%d evidence=%+v err=%v", r.Phase, stored.Events().Len(), ev, err)
			}
			for i, author := range []string{"user", "original"} {
				e := stored.Events().At(2 + i)
				if e.Author != author || e.Branch != "parent.child" || e.IsolationScope != "saved" || e.InvocationID != "inv" {
					t.Errorf("event %d lost its scope", 2+i)
				}
			}
		})
	}
}
