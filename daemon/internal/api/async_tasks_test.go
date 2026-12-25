package api

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/browseragent"
	"github.com/arloor/tuka/daemon/internal/computeragent"
	"github.com/arloor/tuka/daemon/internal/hitl"
	pm "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/deepseek"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/model/provider/openaichat"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/genai"
)

func TestAsyncRunnerScopeAndNilInput(t *testing.T) {
	ctx := context.Background()
	svc, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "chat.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	b := &metadataLoopBackend{rounds: 1}
	var anchor string
	probe, err := functiontool.New(functiontool.Config{Name: "inspect", Description: "test"}, func(c agent.Context, _ struct{}) (map[string]any, error) {
		ic := c.WithICDelta(nil)
		events := ic.Session().Events()
		e := events.At(events.Len() - 1)
		if ic.Agent().Name() != e.Author || e.InvocationID != c.InvocationID() || ic.Branch() != e.Branch || ic.IsolationScope() != e.IsolationScope || e.Content.Parts[0].FunctionCall.ID != c.FunctionCallID() {
			t.Error("invalid tool context")
		}
		anchor = e.ID
		return map[string]any{"ok": true}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	a, err := agentapp.New(agentapp.Config{Model: &adkbridge.Bridge{Backend: b, DefaultModel: "fixture"}, Tools: []tool.Tool{probe}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{Agent: a, AppName: "app", SessionService: svc.Sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	users := 0
	for _, in := range []*genai.Content{genai.NewContentFromText("task", genai.RoleUser), nil} {
		for e, err := range r.Run(ctx, "owner", "chat", in, agent.RunConfig{}, runner.WithYieldUserMessage()) {
			if err != nil {
				t.Fatal(err)
			}
			if e.Author == "user" {
				users++
			}
		}
	}
	if anchor == "" || users != 1 || b.calls != 3 {
		t.Fatalf("anchor=%q users=%d calls=%d", anchor, users, b.calls)
	}
}

func TestAsyncReceiptInTurnDeliveryAndFork(t *testing.T) {
	ctx := t.Context()
	svc, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "async.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	m := asynctask.New(svc.DB(), svc.Sessions, nil)
	m.LogRoot = t.TempDir()
	finish := make(chan struct{})
	started := make(chan struct{})
	// Exceed both the old export limit and the shell preview budget.
	summary := strings.Repeat("子代理结果", 3000) + "finished fixture"
	shotDir := t.TempDir()
	testTool, err := functiontool.New(functiontool.Config{Name: "inspect", Description: "test"}, func(c agent.Context, in struct{}) (map[string]any, error) {
		return asynctask.Start(c, "inspect", in, asynctask.StartOptions{Background: true}, func(bg context.Context, capture *asynctask.Capture) (asynctask.Result, error) {
			capture.Started()
			close(started)
			select {
			case <-bg.Done():
				return asynctask.Result{}, bg.Err()
			case <-finish:
				capture.BindJournal(shotDir)
				capture.Screenshot("test", "", "", 1, "snap", filepath.Join(shotDir, "shot-1.png"))
				return subagentrun.Export(nil, summary, "", "child", 1, false, nil)
			}
		})
	})
	if err != nil {
		t.Fatal(err)
	}
	b := &metadataLoopBackend{rounds: 1}
	a, err := agentapp.New(agentapp.Config{Model: &adkbridge.Bridge{Backend: b, DefaultModel: "fixture"}, Tools: []tool.Tool{testTool}})
	if err != nil {
		t.Fatal(err)
	}
	s := serverWithAgent(t, a, svc.Sessions, func(cfg *Config) { cfg.Async = m; cfg.DefaultModel = "fixture"; cfg.WorkspaceDir = t.TempDir() })
	stop, err := s.StartAsync(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer stop()
	_, err = svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "test"})
	if err != nil {
		t.Fatal(err)
	}
	request := func(method, path, body string) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, "/api/chat/"+path, strings.NewReader(body))
		setTestIdentity(req, "owner")
		w := httptest.NewRecorder()
		s.ServeHTTP(w, req)
		return w
	}
	reply := make(chan *httptest.ResponseRecorder, 1)
	go func() {
		reply <- request("POST", "run_sse", `{"sessionId":"test","message":"work","asyncTasksV1":true}`)
	}()
	select {
	case w := <-reply:
		if w.Code != 200 || b.calls != 2 || !strings.Contains(w.Body.String(), "background_requested") || !strings.Contains(w.Body.String(), `"notification":"automatic"`) {
			t.Fatalf("run: %d %s", b.calls, w.Body.String())
		}
	case <-time.After(5 * time.Second):
		t.Fatal("blocked batch")
	}
	select {
	case <-started:
	case <-time.After(time.Second):
		t.Fatal("no worker")
	}
	views := m.Snapshot(s.asyncOwner("owner", "test"))
	if len(views) != 1 || views[0].Finished != 0 {
		t.Fatalf("bad receipt: %+v", views)
	}
	if w := request("GET", "sessions/test/async-tasks", ""); w.Code != 200 || !strings.Contains(w.Body.String(), views[0].ID) {
		t.Fatal(w.Body.String())
	}

	// Finish the task while idle: must NOT auto-wake the session.
	close(finish)
	o := s.asyncOwner("owner", "test")
	_, ar := m.Bind(ctx, o, asynctask.Origin{}, true, false)
	waited, err := ar.Wait(ctx, []string{views[0].ID}, true, 2*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	result, _ := waited["tasks"].([]map[string]any)[0]["result"].(map[string]any)
	shots, _ := result["screenshots"].([]string)
	if result["summary"] != summary || len(shots) != 1 {
		t.Fatal("await_task lost the full subagent answer or screenshot")
	}
	time.Sleep(150 * time.Millisecond)
	if b.calls != 2 {
		t.Fatalf("idle session unexpectedly auto-woke: calls=%d", b.calls)
	}

	// On the next user turn, the terminal result is delivered inline once.
	if w := request("POST", "run_sse", `{"sessionId":"test","message":"status","asyncTasksV1":true}`); w.Code != 200 {
		t.Fatalf("followup run: %d %s", w.Code, w.Body.String())
	}
	stored, err := s.storedSession(ctx, "owner", "test")
	if err != nil {
		t.Fatal(err)
	}
	notices, acks := 0, 0
	var blocks string
	for e := range stored.Events().All() {
		if e.Content != nil {
			for _, p := range e.Content.Parts {
				if p.FunctionResponse != nil && p.FunctionResponse.Response["notification"] != nil {
					t.Fatal("legacy UI marker leaked into model history")
				}
			}
		}
		if asynctask.Internal(e) {
			notices++
			blocks += e.Content.Parts[0].Text
		}
		if e.CustomMetadata["tuka_async_ack"] != nil {
			acks++
		}
	}
	if notices != 1 || acks != 1 || !strings.Contains(blocks, `"kind":"terminal"`) || !strings.Contains(blocks, summary) || !strings.Contains(blocks, shots[0]) {
		t.Fatalf("incomplete delivery: notices=%d acks=%d bytes=%d", notices, acks, len(blocks))
	}

	// Verify both SQLite and generic fork paths preserve read-only history and isolate task access.
	for _, child := range []string{"sqlite", "generic"} {
		t.Run(child, func(t *testing.T) {
			var sessions session.Service = svc.Sessions
			if child == "generic" {
				sessions = struct{ session.Service }{sessions}
			}
			fork, err := rt.ForkSession(ctx, sessions, "tuka", "owner", "test", child, "side", "fixture")
			if err != nil || fork.ForkTurnCount != 2 {
				t.Fatalf("fork: %+v, %v", fork, err)
			}
			history, err := s.storedSession(ctx, "owner", child)
			if err != nil {
				t.Fatal(err)
			}
			childNotices := 0
			for e := range history.Events().All() {
				if e.CustomMetadata["tuka_async_ack"] != nil || e.CustomMetadata["tuka_async_delivery"] != nil {
					t.Fatal("fork inherited mailbox metadata")
				}
				if asynctask.Internal(e) {
					childNotices++
					if !isInternalEvent(e) || e.CustomMetadata["tasks"] != nil || e.CustomMetadata["checkpoint"] != nil || e.CustomMetadata["reminded_input"] != nil {
						t.Fatal("fork exposed a live notice")
					}
				}
			}
			if childNotices != 1 || len(m.Snapshot(s.asyncOwner("owner", child))) != 0 {
				t.Fatal("expected one historical notice and no live tasks")
			}
			base := "sessions/" + child + "/async-tasks/" + views[0].ID
			if request("GET", base+"/output", "").Code != 404 || request("POST", base+"/cancel", "").Code != 404 {
				t.Fatal("fork can access parent's task")
			}
			w := request("POST", "run_sse", `{"sessionId":"`+child+`","message":"follow up","asyncTasksV1":true}`)
			if w.Code != 200 || !strings.Contains(w.Body.String(), "event: done") {
				t.Fatalf("child run: %s", w.Body.String())
			}
			count := 0
			for _, msg := range b.last.Messages {
				if strings.Contains(msg.Content, "Background tool data") && strings.Contains(msg.Content, summary) {
					count++
				}
			}
			if count != 1 {
				t.Fatalf("model received %d historical notices", count)
			}
		})
	}
}

func TestAsyncQuestionSingleStop(t *testing.T) {
	for id, proto := range map[string]pm.Protocol{"openai": pm.ProtocolOpenAIResponses, "deepseek": pm.ProtocolOpenAIChat, "gemini": pm.ProtocolGeminiVertex} {
		for _, when := range []string{"cancel", "finish-first", "answer-first"} {
			t.Run(id+"/"+when, func(t *testing.T) {
				ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
				defer cancel()
				svc, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "chat.db"))
				if err != nil {
					t.Fatal(err)
				}
				defer svc.Close()
				m := asynctask.New(svc.DB(), svc.Sessions, nil)
				m.LogRoot = t.TempDir()
				if err = m.Recover(ctx); err != nil {
					t.Fatal(err)
				}
				defer m.Close(ctx)
				b := hitl.NewBroker()
				b.Store = hitl.NewStore(svc.DB(), svc.ReadDB(), "tuka", svc.Sessions)
				ask, err := tools.NewAskUserTool(b)
				if err != nil {
					t.Fatal(err)
				}
				gate := make(chan struct{})
				slow, err := functiontool.New(functiontool.Config{Name: "slow_sibling", Description: "test"}, func(c agent.Context, in struct{}) (map[string]any, error) {
					return asynctask.Start(c, "slow_sibling", in, asynctask.StartOptions{Background: true}, func(bg context.Context, capture *asynctask.Capture) (asynctask.Result, error) {
						select {
						case <-gate:
							return asynctask.Result{Summary: "completed", Public: map[string]any{"summary": "completed"}}, nil
						case <-bg.Done():
							return asynctask.Result{}, bg.Err()
						}
					})
				})
				if err != nil {
					t.Fatal(err)
				}
				backend := &questionBackend{id: id, protocol: proto, requests: make(chan pm.Request, 8)}
				llm := &adkbridge.Bridge{Backend: backend, DefaultModel: "fixture"}
				browser, err := browseragent.NewTool(browseragent.ToolConfig{Manager: &browseragent.Manager{}, SessionService: svc.Sessions, Model: llm, RunLogDir: t.TempDir()})
				if err != nil {
					t.Fatal(err)
				}
				desktop, err := computeragent.NewTool(computeragent.ToolConfig{Manager: &computeragent.Manager{}, SessionService: svc.Sessions, Model: llm, RunLogDir: t.TempDir()})
				if err != nil {
					t.Fatal(err)
				}
				sh, err := tools.NewShellTool(tools.ShellServiceConfig{WorkingDirectory: t.TempDir()})
				if err != nil {
					t.Fatal(err)
				}
				managed, err := tools.AsyncTools()
				if err != nil {
					t.Fatal(err)
				}
				a, err := agentapp.New(agentapp.Config{Model: llm, Tools: append([]tool.Tool{ask, slow, browser, desktop, sh}, managed...)})
				if err != nil {
					t.Fatal(err)
				}
				s := serverWithAgent(t, a, svc.Sessions, func(cfg *Config) {
					cfg.Async = m
					cfg.DefaultModel = id
					cfg.Questions = b
					cfg.WorkspaceDir = t.TempDir()
				})
				_, err = svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"})
				if err != nil {
					t.Fatal(err)
				}
				post := func(path, body string) int {
					r := httptest.NewRequestWithContext(ctx, "POST", "/api/chat/"+path, strings.NewReader(body))
					setTestIdentity(r, "owner")
					w := httptest.NewRecorder()
					s.ServeHTTP(w, r)
					return w.Code
				}
				if status := post("run_sse", `{"message":"ask","sessionId":"chat","asyncTasksV1":true}`); status != 200 {
					t.Fatal(status)
				}
				o := s.asyncOwner("owner", "chat")
				tasks := m.Snapshot(o)
				if len(tasks) != 1 {
					t.Fatal(tasks)
				}
				tid := tasks[0].ID
				_, ar := m.Bind(ctx, o, asynctask.Origin{}, true, false)
				want := "succeeded"
				if when == "cancel" {
					want = "cancelled"
					if code := post("sessions/chat/async-tasks/"+tid+"/cancel", ""); code != 202 {
						t.Fatal(code, tasks)
					}
				} else if when == "finish-first" {
					close(gate)
				}
				if when != "answer-first" {
					if _, err = ar.Wait(ctx, []string{tid}, true, time.Second); err != nil || m.Snapshot(o)[0].Status != want {
						t.Fatal(err, m.Snapshot(o))
					}
				}
				if backend.n.Load() != 1 {
					t.Fatal("interfered with parked question")
				}
				qs, err := b.Store.Records(ctx, "owner", "chat")
				if err != nil || len(qs) != 1 || !qs[0].Ready {
					t.Fatal("not parked", err)
				}
				q := qs[0]
				if err = b.Accept(ctx, q.UserID, q.SessionID, q.RequestID, hitl.Resolution{Status: hitl.StatusAnswered, Answers: []hitl.QuestionAnswer{{QuestionID: "q1", CustomText: "answer"}}}, "", ""); err != nil {
					t.Fatal(err)
				}
				q, err = b.Store.Lookup(ctx, q.UserID, q.SessionID, q.RequestID)
				if err != nil {
					t.Fatal(err)
				}
				if again, err := s.continueQuestion(ctx, q); err != nil || again {
					t.Fatal(err)
				}
				first, next := <-backend.requests, <-backend.requests
				if !reflect.DeepEqual(first.Tools, next.Tools) || !reflect.DeepEqual(first.Messages, next.Messages[:len(first.Messages)]) {
					t.Fatal("prefix changed")
				}
				if when == "answer-first" {
					for _, msg := range next.Messages {
						if strings.Contains(msg.Content, "Background tool data") {
							t.Fatal("premature terminal notice")
						}
					}
					close(gate)
					if _, err = ar.Wait(ctx, []string{tid}, true, time.Second); err != nil || m.Snapshot(o)[0].Status != "succeeded" {
						t.Fatal(err, m.Snapshot(o))
					}
					if code := post("run_sse", `{"sessionId":"chat","message":"check","asyncTasksV1":true}`); code != 200 {
						t.Fatal(code)
					}
					next = <-backend.requests
				}
				var frs, notices int
				for _, msg := range next.Messages {
					if msg.Role == "tool" {
						frs++
					}
					if strings.Contains(msg.Content, "Background tool data") {
						if frs != 2 || !strings.Contains(msg.Content, want) {
							t.Fatal("notice before both results")
						}
						notices++
					}
				}
				checkAsyncWire(t, id, next)
				if id == "deepseek" {
					checkAsyncWire(t, "chat", next)
				}
				if frs != 2 || notices != 1 {
					t.Fatal(frs, notices)
				}
			})
		}
	}
}

// Capture the outbound JSON from the production adapters, without any external
// credentials or provider requests. The stub deliberately refuses generation.
func checkAsyncWire(t *testing.T, provider string, req pm.Request) {
	t.Helper()
	bodies := make(chan []byte, 1)
	srv := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		data, _ := io.ReadAll(r.Body)
		select {
		case bodies <- data:
		default:
		}
		http.Error(w, "fixture", 400)
	}))
	defer srv.Close()
	key := func(context.Context) (string, error) { return "fixture", nil }
	var backend pm.LLMBackend
	var err error
	switch provider {
	case "gemini":
		req.Model = gemini.DefaultModel
		backend, err = gemini.New(gemini.Config{BaseURL: srv.URL, HTTPClient: srv.Client(), Model: req.Model, APIKey: key, UseDeveloperAPI: true})
	case "deepseek":
		req.Model = "deepseek-flash"
		backend, err = deepseek.New(deepseek.Config{BaseURL: srv.URL, HTTPClient: srv.Client(), APIKey: key})
	case "chat":
		backend, err = openaichat.New(openaichat.Config{ID: "deepseek", BaseURL: srv.URL, HTTPClient: srv.Client(), APIKey: key})
	default:
		req.Model = "gpt-5.4"
		backend, err = openairesponses.New(openairesponses.Config{BaseURL: srv.URL, HTTPClient: srv.Client(), Model: req.Model, APIKey: key})
	}
	if err != nil {
		t.Fatal(err)
	}
	stream, err := backend.Stream(t.Context(), req)
	if stream != nil {
		for _, e := range stream {
			if e != nil {
				err = e
				break
			}
		}
	}
	select {
	case data := <-bodies:
		var payload map[string]any
		if json.Unmarshal(data, &payload) != nil {
			t.Fatal("invalid provider JSON")
		}
		schema, _ := json.Marshal(payload["tools"])
		history, _ := json.Marshal([]any{payload["input"], payload["messages"], payload["contents"]})
		text := string(history)
		for _, field := range []string{"browser_agent", "computer_agent", "tab_group", "window_id", "await_task", "cancel_task"} {
			if !strings.Contains(string(schema), field) {
				t.Errorf("%s: missing %s", provider, field)
			}
		}
		for _, removed := range []string{"task_output", "yield_time_ms", "notify_on"} {
			if strings.Contains(string(schema), removed) {
				t.Errorf("%s: unexpected legacy declaration %s", provider, removed)
			}
		}
		if strings.Count(string(schema), `"background"`) != 3 || strings.Count(text, "Background tool data") != 1 || strings.Count(text, "background_requested") != 1 {
			t.Errorf("%s: wrong wire counts background=%d notices=%d receipts=%d", provider, strings.Count(string(schema), `"background"`), strings.Count(text, "Background tool data"), strings.Count(text, "background_requested"))
		}
	default:
		t.Fatalf("%s adapter produced no request: %v", provider, err)
	}
}
