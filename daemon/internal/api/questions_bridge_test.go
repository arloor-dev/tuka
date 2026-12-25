package api

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"path/filepath"
	"reflect"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/hitl"
	pm "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

type questionBackend struct {
	id       string
	protocol pm.Protocol
	requests chan pm.Request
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
		if n == 1 {
			for _, call := range []pm.ToolCall{{ID: "q", Name: "ask_user", Arguments: json.RawMessage(`{"questions":[{"id":"q1","question":"Which report?"}]}`)}, {ID: "w", Name: "slow_sibling", Arguments: json.RawMessage(`{}`)}} {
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
			s, err := NewServer(Config{AppName: "fixture", DefaultModel: id, Runtimes: map[string]ModelRuntime{id: {Runner: r}}, InternalAPIKey: testInternalAPIKey, Questions: b, Sessions: sv.Sessions, WorkspaceDir: t.TempDir()})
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
			if err = b.Accept(ctx, q.UserID, q.SessionID, q.RequestID, hitl.Resolution{Status: hitl.StatusAnswered, Answers: []hitl.QuestionAnswer{{QuestionID: "q1", CustomText: "this-answer"}}}, "", ""); err != nil {
				t.Fatal(err)
			}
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
