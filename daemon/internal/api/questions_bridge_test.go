package api

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/hitl"
	pm "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/work"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
)

type questionBackend struct {
	id       string
	protocol pm.Protocol
	requests chan pm.Request
	steps    [][]pm.ToolCall
	n        atomic.Int32
}

func (b *questionBackend) ID() string         { return b.id }
func (*questionBackend) Kind() pm.BackendKind { return pm.BackendLLM }
func (*questionBackend) DiscoverModels(context.Context) ([]pm.ModelDescriptor, error) {
	return nil, nil
}
func (b *questionBackend) Capabilities(context.Context, string) (pm.Capabilities, error) {
	return pm.Capabilities{Protocol: b.protocol, ToolCalls: true, ParallelToolCalls: true}, nil
}
func (b *questionBackend) Stream(_ context.Context, r pm.Request) (pm.EventStream, error) {
	b.requests <- r
	n := b.n.Add(1)
	return func(yield func(pm.StreamEvent, error) bool) {
		if !yield(pm.StreamEvent{Type: pm.EventResponseStart, ResponseID: fmt.Sprintf("r%d", n)}, nil) {
			return
		}
		steps := b.steps
		if steps == nil {
			steps = [][]pm.ToolCall{{
				{ID: "q", Name: "ask_user", Arguments: json.RawMessage(`{"questions":[{"id":"q1","question":"Which report?"}]}`)},
				{ID: "w", Name: "slow_sibling", Arguments: json.RawMessage(`{}`)},
			}}
		}
		if int(n) <= len(steps) {
			for _, call := range steps[n-1] {
				if !yield(pm.StreamEvent{Type: pm.EventToolCallEnd, ToolCall: &call}, nil) {
					return
				}
			}
		} else {
			yield(pm.StreamEvent{Type: pm.EventTextDelta, Delta: "finished"}, nil)
		}
		yield(pm.StreamEvent{Type: pm.EventResponseDone, Finish: &pm.Finish{Reason: "stop"}}, nil)
	}, nil
}

func TestQuestionResumeParallelBridge(t *testing.T) {
	for id, proto := range map[string]pm.Protocol{"openai": pm.ProtocolOpenAIResponses, "deepseek": pm.ProtocolOpenAIChat, "gemini": pm.ProtocolGeminiVertex} {
		t.Run(id, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(t.Context(), 12*time.Second)
			defer cancel()
			sv, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "test.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer sv.Close()
			b := hitl.NewBroker()
			b.Store = hitl.NewStore(sv.DB(), sv.ReadDB(), "fixture", sv.Sessions)
			shown := make(chan hitl.PendingQuestion, 2)
			b.AddHooks(hitl.Hooks{OnRequested: func(q hitl.PendingQuestion) { shown <- q }})
			ask, err := tools.NewAskUserTool(b)
			if err != nil {
				t.Fatal(err)
			}
			release := make(chan struct{})
			var calls atomic.Int32
			slow, err := functiontool.New(functiontool.Config{Name: "slow_sibling", Description: "test"}, func(tc agent.Context, _ struct{}) (map[string]any, error) {
				calls.Add(1)
				select {
				case <-release:
					return map[string]any{"note": "sibling-once"}, nil
				case <-ctx.Done():
					return nil, ctx.Err()
				case <-tc.Done():
					return nil, tc.Err()
				}
			})
			if err != nil {
				t.Fatal(err)
			}
			backend := &questionBackend{id: id, protocol: proto, requests: make(chan pm.Request, 8)}
			bridge := &adkbridge.Bridge{Backend: backend, DefaultModel: "fixture"}
			a, err := agentapp.New(agentapp.Config{Model: bridge, Tools: []tool.Tool{ask, slow}})
			if err != nil {
				t.Fatal(err)
			}
			r, err := runner.New(runner.Config{AppName: "fixture", Agent: a, SessionService: sv.Sessions, AutoCreateSession: true})
			if err != nil {
				t.Fatal(err)
			}
			s, err := NewServer(Config{AppName: "fixture", DefaultModel: id, Runtimes: map[string]ModelRuntime{id: {Runner: r}}, InternalAPIKey: testInternalAPIKey, Questions: b, Steer: hitl.NewSteerBroker(), Sessions: sv.Sessions, WorkspaceDir: t.TempDir()})
			if err != nil {
				t.Fatal(err)
			}
			req := httptest.NewRequestWithContext(ctx, "POST", "/api/chat/run_sse", strings.NewReader(`{"message":"/plan choose report"}`))
			setTestIdentity(req, "local")
			done := make(chan struct{})
			go func() { defer close(done); s.ServeHTTP(httptest.NewRecorder(), req) }()
			defer func() { cancel(); <-done }()
			var q hitl.PendingQuestion
			select {
			case q = <-shown:
			case <-ctx.Done():
				t.Fatal("no early question")
			}
			assertQuestionRejectsSteer(t, s, q)
			if err = b.Accept(ctx, q.UserID, q.SessionID, q.RequestID, hitl.Resolution{Status: hitl.StatusAnswered, Answers: []hitl.QuestionAnswer{{QuestionID: "q1", CustomText: "this-answer"}}}, "", ""); err != nil {
				t.Fatal(err)
			}
			assertQuestionRejectsSteer(t, s, q)
			rc, err := b.Store.Lookup(ctx, q.UserID, q.SessionID, q.RequestID)
			if err != nil || rc.Ready || rc.Phase != hitl.Accepted || backend.n.Load() != 1 {
				t.Fatalf("premature resume, phase=%s ready=%v error=%v", rc.Phase, rc.Ready, err)
			}
			close(release)
			<-done
			rc, err = b.Store.Lookup(ctx, q.UserID, q.SessionID, q.RequestID)
			if err != nil || !rc.Ready || !rc.Origin.Plan {
				t.Fatal("confirmation not ready in original plan turn", err)
			}
			again, err := s.continueQuestion(ctx, rc)
			if again || err != nil {
				t.Fatalf("resume: %v %v", again, err)
			}
			if calls.Load() != 1 || backend.n.Load() != 2 {
				t.Fatalf("unexpected sibling/model calls %d/%d", calls.Load(), backend.n.Load())
			}
			first, next := <-backend.requests, <-backend.requests
			if len(next.Messages) < len(first.Messages) || !reflect.DeepEqual(first.Messages, next.Messages[:len(first.Messages)]) || !reflect.DeepEqual(first.Tools, next.Tools) || next.PromptCacheKey != first.PromptCacheKey {
				t.Fatal("resume changed provider prefix")
			}
			counts := map[string]int{}
			for _, m := range next.Messages {
				if m.Role == "tool" {
					counts[m.ToolCallID]++
					if m.ToolCallID == "q" && !strings.Contains(m.Content, "this-answer") {
						t.Fatalf("provider received placeholder instead of answer")
					}
					if m.ToolCallID == "w" && !strings.Contains(m.Content, "sibling-once") {
						t.Fatal("lost sibling result")
					}
				}
			}
			if counts["q"] != 1 || counts["w"] != 1 || len(counts) != 2 {
				t.Fatalf("unexpected provider tool responses: %v", counts)
			}
		})
	}
}

func assertQuestionRejectsSteer(t *testing.T, s *Server, q hitl.PendingQuestion) {
	t.Helper()
	req := httptest.NewRequest("POST", "/api/chat/sessions/"+q.SessionID+"/steer", strings.NewReader(`{"message":"keep in client queue"}`))
	setTestIdentity(req, q.UserID)
	out := httptest.NewRecorder()
	s.ServeHTTP(out, req)
	if out.Code != 409 || !strings.Contains(out.Body.String(), `"code":"not_running"`) {
		t.Errorf("steer during %s: status=%d body=%s", q.CallID, out.Code, out.Body.String())
	}
	if pending := s.cfg.Steer.Pending(q.UserID, q.SessionID); len(pending) != 0 {
		t.Errorf("queued %d steers while waiting for %s", len(pending), q.CallID)
	}
}

func TestQuestionReservationLosesToQueuedSteer(t *testing.T) {
	steer := hitl.NewSteerBroker()
	s := &Server{cfg: Config{Steer: steer}}
	turn := desktopTurn{server: s, userID: "local", sessionID: "chat"}
	ctx, cancel := context.WithCancelCause(t.Context())
	defer cancel(nil)
	defer s.runs.register(turn.userID, turn.sessionID, func() { cancel(nil) })()
	s.runs.setTurnCancel(turn.userID, turn.sessionID, cancel)

	// A failed question setup must restore admission.
	rollback, err := turn.reserveQuestion()
	if err != nil {
		t.Fatal(err)
	}
	rollback()
	// Stop at the same boundary as steerRun after enqueue but before it
	// notifies subscribers and cancels the current invocation.
	msg, notify, err := steer.EnqueueDeferred(turn.userID, turn.sessionID, "revised scope")
	if err != nil {
		t.Fatal(err)
	}
	defer notify()
	if _, err := turn.reserveQuestion(); err != hitl.ErrSteerInterrupted || context.Cause(ctx) != hitl.ErrSteerInterrupted {
		t.Fatalf("question preempted an accepted steer: err=%v cause=%v", err, context.Cause(ctx))
	}
	if got := steer.Drain(turn.userID, turn.sessionID, "main"); len(got) != 1 || got[0].ID != msg.ID {
		t.Fatal("lost the winning steer")
	}
}

func TestQuestionResumeSteer(t *testing.T) {
	t.Run("legacy", func(t *testing.T) { testQuestionResumeSteer(t, false) })
	t.Run("shared", func(t *testing.T) { testQuestionResumeSteer(t, true) })
}
func testQuestionResumeSteer(t *testing.T, shared bool) {
	for _, early := range []bool{true, false} {
		name := "interrupt foreground with two pending shells"
		if early {
			name = "queued before delivery in plan mode"
		} else if runtime.GOOS == "windows" {
			continue // POSIX shell fixture
		}
		t.Run(name, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
			defer cancel()
			dir := t.TempDir()
			svc, err := rt.NewPersistentServices(ctx, filepath.Join(dir, "test.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer svc.Close()
			b := hitl.NewBroker()
			b.Store = hitl.NewStore(svc.DB(), svc.ReadDB(), "tuka", svc.Sessions)
			ask, err := tools.NewAskUserTool(b)
			if err != nil {
				t.Fatal(err)
			}
			m := asynctask.New(svc.DB(), svc.Sessions, nil)
			m.LogRoot = t.TempDir()
			steer := hitl.NewSteerBroker()
			backend := &questionBackend{id: "fixture", protocol: pm.ProtocolOpenAIResponses, requests: make(chan pm.Request, 16), steps: [][]pm.ToolCall{
				{{ID: "q", Name: "ask_user", Arguments: []byte(`{"questions":[{"id":"q1","question":"Which report?"}]}`)}},
			}}
			message := "/plan choose report"
			if early {
				// The steered invocation can itself park a new question.
				backend.steps = append(backend.steps, []pm.ToolCall{{
					ID: "next", Name: "ask_user", Arguments: []byte(`{"questions":[{"id":"q2","question":"Which date?"}]}`),
				}})
			} else {
				message = "choose report"
				backend.steps = append(backend.steps,
					[]pm.ToolCall{
						{ID: "a", Name: "shell", Arguments: []byte(`{"background":true,"command":"while [ ! -f release-a ]; do sleep 0.03; done; printf done-a"}`)},
						{ID: "b", Name: "shell", Arguments: []byte(`{"background":true,"command":"while [ ! -f release-b ]; do sleep 0.03; done; printf done-b"}`)},
					})
				for _, id := range []string{"interrupt", "release-a", "release-b", "replay"} {
					backend.steps = append(backend.steps, []pm.ToolCall{{ID: id, Name: "inspect", Arguments: []byte(`{}`)}})
				}
			}
			var s *Server
			var notifications atomic.Int32
			// Run synchronously inside the notification, before Park returns and
			// before the server unregisters either the original or resumed run.
			b.AddHooks(hitl.Hooks{OnRequested: func(q hitl.PendingQuestion) {
				notifications.Add(1)
				assertQuestionRejectsSteer(t, s, q)
			}})
			before := func(tc agent.Context, _ tool.Tool, _ map[string]any) (map[string]any, error) {
				if early && tc.ToolConfirmation() != nil || tc.FunctionCallID() == "interrupt" {
					req := httptest.NewRequestWithContext(ctx, "POST", "/api/chat/sessions/"+tc.SessionID()+"/steer", strings.NewReader(`{"message":"use revised scope"}`))
					setTestIdentity(req, "local")
					out := httptest.NewRecorder()
					s.ServeHTTP(out, req)
					if out.Code != 202 || early && tc.Err() != nil {
						t.Errorf("steer: status=%d tool error=%v", out.Code, tc.Err())
					}
				}
				return nil, nil
			}
			shell, err := tools.NewShellTool(tools.ShellServiceConfig{WorkingDirectory: dir, LocalEnvironment: true})
			if err != nil {
				t.Fatal(err)
			}
			inspect, err := functiontool.New(functiontool.Config{Name: "inspect", Description: "release one shell"}, func(tc agent.Context, _ struct{}) (map[string]any, error) {
				id := tc.FunctionCallID()
				if key, ok := strings.CutPrefix(id, "release-"); ok {
					if err := os.WriteFile(filepath.Join(dir, id), nil, 0600); err != nil {
						return nil, err
					}
					run := asynctask.Current(tc)
					for _, task := range m.Snapshot(run.Owner) {
						if task.CallID == key {
							_, err := run.Wait(tc, []string{task.ID}, true, 5*time.Second)
							return map[string]any{"released": key}, err
						}
					}
					return nil, fmt.Errorf("missing shell %s", key)
				}
				return map[string]any{"ok": true}, tc.Err()
			})
			if err != nil {
				t.Fatal(err)
			}
			a, err := agentapp.New(agentapp.Config{
				Model:               &adkbridge.Bridge{Backend: backend, DefaultModel: "fixture", Steering: steer},
				Tools:               []tool.Tool{ask, shell, inspect},
				BeforeToolCallbacks: []llmagent.BeforeToolCallback{before},
			})
			if err != nil {
				t.Fatal(err)
			}
			runs := sessionrun.New(svc.DB(), svc.ReadDB(), "")
			s = serverWithAgent(t, a, svc.Sessions, func(c *Config) {
				if shared {
					c.SessionRuns, c.EnableSessionRuns = runs, true
				}
				c.DefaultModel, c.WorkspaceDir, c.Questions, c.Steer, c.Async = "fixture", dir, b, steer, m
			})
			stop, err := s.StartAsync(ctx)
			if err != nil {
				t.Fatal(err)
			}
			defer stop()
			var key sessionrun.Key
			if shared {
				key = fixtureSubmission(t, s, "local", "ask", RunInput{Message: message, Async: true})
				fixtureExecute(t, s, key)
				if snap, e := runs.Snapshot(ctx, key); e != nil || snap.Gate != "waiting_for_user" || snap.Active != nil {
					t.Fatal(e, snap)
				}
				fixtureSubmission(t, s, "local", "later", RunInput{SessionID: key.Session, Message: "later"})
				if e := runs.Recover(ctx); e != nil {
					t.Fatal(e)
				}
			} else {
				req := httptest.NewRequestWithContext(ctx, "POST", "/api/chat/run_sse", strings.NewReader(fmt.Sprintf(`{"message":%q,"asyncTasksV1":true}`, message)))
				setTestIdentity(req, "local")
				out := httptest.NewRecorder()
				s.ServeHTTP(out, req)
				if out.Code != 200 {
					t.Fatal(out.Code)
				}
			}
			qs := b.PendingForUser("local")
			if len(qs) != 1 {
				t.Fatal("expected question")
			}
			q := qs[0]
			if err := b.Accept(ctx, q.UserID, q.SessionID, q.RequestID, hitl.Resolution{Status: hitl.StatusAnswered, Answers: []hitl.QuestionAnswer{{QuestionID: "q1", CustomText: "this-answer"}}}, "", ""); err != nil {
				t.Fatal(err)
			}
			r, err := b.Store.Lookup(ctx, q.UserID, q.SessionID, q.RequestID)
			if err != nil {
				t.Fatal(err)
			}
			if again, err := s.continueQuestion(ctx, r); again || err != nil {
				t.Fatalf("resume: again=%t error=%v", again, err)
			}
			if shared {
				if snap, e := runs.Snapshot(ctx, key); e != nil || snap.Pause != "restart" || len(snap.Queue) != 1 || snap.Active != nil {
					t.Fatal(e, snap)
				}
			}
			r, err = b.Store.Lookup(ctx, q.UserID, q.SessionID, q.RequestID)
			if err != nil || r.Phase != hitl.Closed || r.Reason != "" {
				t.Fatalf("phase=%s reason=%s error=%v", r.Phase, r.Reason, err)
			}
			stored, err := s.storedSession(ctx, q.UserID, q.SessionID)
			if err != nil {
				t.Fatal(err)
			}
			var receipts, steers int
			for e := range stored.Events().All() {
				if e.Author != "user" || e.Content == nil {
					continue
				}
				if hitl.IsControlInput(e.Content) {
					receipts++
				}
				for _, p := range e.Content.Parts {
					if p.Text == "use revised scope" {
						steers++
						if e.InvocationID == q.InvocationID || early && (e.Actions.StateDelta[work.TurnModeKey] != "plan" || e.Content.Parts[0].Text != planCommandPrefix) {
							t.Fatal("steer did not start a fresh invocation in the original mode")
						}
					}
				}
			}
			wantRequests := len(backend.steps) + 1
			if early {
				wantRequests-- // The final step parks instead of asking the model again.
				if got := notifications.Load(); got != 2 {
					t.Fatalf("expected both question notifications, got %d", got)
				}
				next := b.PendingForSession(q.UserID, q.SessionID)
				if next == nil || next.CallID != "next" || next.InvocationID == q.InvocationID {
					t.Fatal("expected a new pending question after steering")
				}
			}
			if receipts != 1 || steers != 1 || len(backend.requests) != wantRequests {
				t.Fatalf("confirmations=%d steers=%d requests=%d", receipts, steers, len(backend.requests))
			}
			var prev pm.Request
			for i := range wantRequests {
				cur := <-backend.requests
				if i > 0 && (len(cur.Messages) < len(prev.Messages) || !reflect.DeepEqual(prev.Messages, cur.Messages[:len(prev.Messages)]) || cur.PromptCacheKey != prev.PromptCacheKey || !reflect.DeepEqual(cur.Tools, prev.Tools)) {
					t.Fatalf("request %d changed prefix", i)
				}
				prev = cur
			}
			var answers, guidance, completedA, completedB, repaired int
			for _, msg := range prev.Messages {
				if msg.Role == "tool" && msg.ToolCallID == "q" && strings.Contains(msg.Content, "this-answer") {
					answers++
				}
				if msg.Role == "tool" && msg.ToolCallID == "interrupt" && strings.Contains(msg.Content, "interrupted_by") {
					repaired++
				}
				if msg.Role != "user" {
					continue
				}
				guidance += strings.Count(msg.Content, "use revised scope")
				completedA += strings.Count(msg.Content, "done-a")
				completedB += strings.Count(msg.Content, "done-b")
			}
			if answers != 1 || guidance != 1 || !early && (completedA != 1 || completedB != 1 || repaired != 1) {
				t.Fatalf("answers=%d guidance=%d completions=%d/%d repaired=%d", answers, guidance, completedA, completedB, repaired)
			}
		})
	}
}
