package api

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"testing/synctest"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/contracts"
	pm "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/genai"
)

// Kill the fixture process on either side of the actual ADK SQLite append.
// Suppressing Stored for one append models the gap between the two commits.
type crashSessions struct {
	session.Service
	point string
}

func (s crashSessions) AppendEvent(ctx context.Context, cur session.Session, e *session.Event) error {
	phase := ""
	if asynctask.Internal(e) {
		phase = "notice"
	} else if !e.Partial && e.CustomMetadata["tuka_async_ack"] != nil {
		phase = "ack"
	} else if e.Content != nil && !e.Partial {
		for _, p := range e.Content.Parts {
			if p.FunctionResponse != nil && asynctask.IsReceipt(p.FunctionResponse.Response) {
				phase = "receipt"
			}
		}
	}
	if phase != "" && s.point == phase+"-before" {
		os.Exit(79)
	}
	if phase != "" && s.point == phase+"-gap" {
		ctx = asynctask.WithRun(ctx, nil)
	}
	err := s.Service.AppendEvent(ctx, cur, e)
	if err == nil && phase != "" && (s.point == phase+"-gap" || s.point == phase+"-after") {
		os.Exit(79)
	}
	return err
}

type boundaryBackend struct {
	metadataLoopBackend
	tool     string
	point    string
	entered  chan struct{}
	released chan struct{}
}

func (b *boundaryBackend) Stream(ctx context.Context, req pm.Request) (pm.EventStream, error) {
	stream, err := b.metadataLoopBackend.Stream(ctx, req)
	if b.entered != nil && b.calls == 1 {
		return func(yield func(pm.StreamEvent, error) bool) {
			for e, err := range stream {
				if e.ToolCall != nil {
					e.ToolCall.Name = b.tool
				}
				if !yield(e, err) {
					return
				}
			}
		}, err
	}
	if b.calls != 3 {
		return stream, err
	}
	if b.point == "failure" {
		return nil, contracts.E(contracts.ErrUnavailable, "fixture unavailable", nil)
	}
	if b.point == "first-token" {
		return func(yield func(pm.StreamEvent, error) bool) {
			yield(pm.StreamEvent{Type: pm.EventTextStart}, nil)
			if yield(pm.StreamEvent{Type: pm.EventTextDelta, Delta: "unfinished"}, nil) {
				os.Exit(79)
			}
		}, nil
	}
	if b.entered != nil {
		close(b.entered)
		<-ctx.Done()
		close(b.released)
		return nil, ctx.Err()
	}
	return stream, err
}

func TestAsyncDeliveryCrashMatrix(t *testing.T) {
	dir, point := os.Getenv("TUKA_ASYNC_CRASH_DIR"), os.Getenv("TUKA_ASYNC_CRASH_POINT")
	if dir == "" {
		for _, phase := range []string{"receipt-before", "receipt-gap", "receipt-after", "notice-before", "notice-gap", "notice-after", "first-token", "ack-before", "ack-gap", "ack-after"} {
			t.Run(phase, func(t *testing.T) {
				dir := t.TempDir()
				ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
				defer cancel()
				cmd := exec.CommandContext(ctx, os.Args[0], "-test.run=^TestAsyncDeliveryCrashMatrix$")
				cmd.Env = append(os.Environ(), "TUKA_ASYNC_CRASH_DIR="+dir, "TUKA_ASYNC_CRASH_POINT="+phase)
				out, err := cmd.CombinedOutput()
				var exit *exec.ExitError
				if !errors.As(err, &exit) || exit.ExitCode() != 79 {
					t.Fatalf("boundary not reached: %v %s", err, out)
				}
				// The next two turns must neither reexecute the tool nor duplicate a delivery.
				checkDeliveryBoundary(t, dir, phase, false)
			})
		}
		return
	}
	checkDeliveryBoundary(t, dir, point, true)
}
func checkDeliveryBoundary(t *testing.T, dir, point string, child bool) {
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	svc, err := rt.NewPersistentServices(ctx, filepath.Join(dir, "run.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	var sessions session.Service = svc.Sessions
	b := &boundaryBackend{}
	if child {
		sessions = crashSessions{sessions, point}
		b.rounds = 1
		b.point = point
	}
	m := asynctask.New(svc.DB(), sessions, nil)
	if err = m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	gate := make(chan struct{})
	inspect, err := functiontool.New(functiontool.Config{Name: "inspect", Description: "fixture"}, func(c agent.Context, in struct{}) (map[string]any, error) {
		if !child {
			t.Error("replayed tool")
		}
		return asynctask.Start(c, "inspect", in, 0, nil, func(bg context.Context, cap *asynctask.Capture) (asynctask.Result, error) {
			select {
			case <-gate:
				return asynctask.Result{Summary: "fixture-ready"}, nil
			case <-bg.Done():
				return asynctask.Result{}, bg.Err()
			}
		})
	})
	if err != nil {
		t.Fatal(err)
	}
	a, err := agentapp.New(agentapp.Config{Model: &adkbridge.Bridge{Backend: b, DefaultModel: "fixture"}, Tools: []tool.Tool{inspect}})
	if err != nil {
		t.Fatal(err)
	}
	rr, err := runner.New(runner.Config{AppName: "app", Agent: a, SessionService: sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	o := asynctask.Owner{App: "app", User: "owner", Session: "chat", Agent: a.Name()}
	run := func(input *genai.Content) {
		bound, r := m.Bind(ctx, o, asynctask.Origin{}, true, false)
		for _, err := range rr.Run(bound, o.User, o.Session, input, agent.RunConfig{StreamingMode: agent.StreamingModeSSE}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		r.Finish(false)
	}
	if child {
		run(genai.NewContentFromText("work", genai.RoleUser))
		close(gate)
		_, r := m.Bind(ctx, o, asynctask.Origin{}, true, false)
		if v, err := r.Wait(ctx, []string{m.Snapshot(o)[0].ID}, true, 3*time.Second); err != nil || v["timed_out"] == true {
			t.Fatal(v, err)
		}
		run(nil)
		t.Fatal("did not stop at boundary")
	}
	tasks := m.Snapshot(o)
	if len(tasks) != 1 || len(m.Due()) != 0 {
		t.Fatal(tasks)
	}
	if strings.HasPrefix(point, "receipt-") && tasks[0].Status != "interrupted" {
		t.Fatal(tasks)
	}
	run(genai.NewContentFromText("next", genai.RoleUser))
	run(nil)
	hist, err := sessions.Get(ctx, &session.GetRequest{AppName: o.App, UserID: o.User, SessionID: o.Session})
	if err != nil {
		t.Fatal(err)
	}
	notices, acks := 0, 0
	for e := range hist.Session.Events().All() {
		if asynctask.Internal(e) {
			notices++
		}
		if e.CustomMetadata["tuka_async_ack"] != nil && !e.Partial {
			acks++
		}
	}
	want := 1
	if point == "receipt-before" {
		want = 0
	}
	if notices != want || acks != want {
		t.Fatalf("notices=%d ack=%d want=%d", notices, acks, want)
	}
}

func TestAsyncForegroundWait(t *testing.T) {
	for _, tc := range []struct {
		name              string
		cleanup, deadline time.Duration
		acquired          bool
	}{
		{"slow-cleanup", 11 * time.Second, 20 * time.Second, true},
		{"request-cancelled", 11 * time.Second, time.Second, false},
		{"stuck-run", 20 * time.Second, 30 * time.Second, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			synctest.Test(t, func(t *testing.T) {
				s := &Server{cfg: Config{Async: asynctask.New(nil, nil, nil)}}
				o := s.asyncOwner("owner", "chat")
				release, _ := s.turns.tryAcquire(o.User, o.Session)
				bg, stop := context.WithCancel(t.Context())
				defer stop()
				run := &autoRun{cancel: stop, done: make(chan struct{})}
				s.automatic = map[asynctask.Owner]*autoRun{o: run}
				go func() {
					<-bg.Done()
					time.Sleep(tc.cleanup)
					release()
					close(run.done)
				}()
				ctx, cancel := context.WithTimeout(t.Context(), tc.deadline)
				defer cancel()
				end, ok := s.acquireForeground(ctx, o.User, o.Session)
				if ok != tc.acquired {
					t.Fatalf("acquired=%t", ok)
				}
				if ok {
					if s.inputs[o] != 1 {
						t.Fatal("wake not blocked")
					}
					end()
				} else if _, free := s.turns.tryAcquire(o.User, o.Session); free {
					t.Fatal("released automatic run before cleanup")
				}
				if len(s.inputs) != 0 {
					t.Fatal("foreground reservation leaked")
				}
				<-run.done
			})
		})
	}
}

func TestAsyncSessionBoundaries(t *testing.T) {
	for _, mode := range []string{"foreground", "delete-resume", "failure", "error-event", "deadline", "archive", "rollback", "delete", "switch-provider", "cross-client", "browser_agent", "computer_agent"} {
		t.Run(mode, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(t.Context(), 12*time.Second)
			defer cancel()
			svc, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "chat.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer svc.Close()
			toolName := "shell"
			shots := t.TempDir()
			var shot string
			if strings.HasSuffix(mode, "_agent") {
				toolName = mode
				journal, err := subagentrun.New(shots, "owner", "chat")
				if err != nil {
					t.Fatal(err)
				}
				defer journal.Close()
				shot = filepath.Join(journal.ScreenshotDir, "shot-fixture.png")
				if err = os.WriteFile(shot, makeSamplePNG(t, 40, 40), 0600); err != nil {
					t.Fatal(err)
				}
			}
			m := asynctask.New(svc.DB(), svc.Sessions, func(user, event string, v asynctask.View) {
				body, _ := json.Marshal(v)
				if user != "owner" || strings.Contains(string(body), shots) {
					t.Error("private task event leaked")
				}
			})
			gate, started, finished := make(chan struct{}), make(chan struct{}), make(chan struct{})
			inspect, err := functiontool.New(functiontool.Config{Name: toolName, Description: "fixture"}, func(c agent.Context, in struct{}) (map[string]any, error) {
				return asynctask.Start(c, toolName, in, 0, nil, func(bg context.Context, cap *asynctask.Capture) (asynctask.Result, error) {
					defer close(finished)
					cap.Started()
					if shot != "" {
						cap.BindJournal(filepath.Dir(shot))
						cap.Progress(1, "capture "+shot)
						cap.Screenshot("", "", "", 1, "shot", shot)
						cap.Screenshot("", "", "", 2, "shot", filepath.Join(shots, "shot-foreign.png"))
						cap.Usage("", "", "", subagentrun.UsageSummary{TotalTokens: 42})
						cap.Usage("", "", "", subagentrun.UsageSummary{TotalTokens: 12})
					}
					fmt.Fprint(cap.Writer(false), "before")
					close(started)
					select {
					case <-gate:
						return asynctask.Result{Summary: "ready" + shot, Public: map[string]any{"summary": "ready" + shot}}, nil
					case <-bg.Done():
						return asynctask.Result{}, bg.Err()
					}
				})
			})
			if err != nil {
				t.Fatal(err)
			}
			b := &boundaryBackend{point: mode, tool: toolName, metadataLoopBackend: metadataLoopBackend{rounds: 1}, entered: make(chan struct{}), released: make(chan struct{})}
			a, err := agentapp.New(agentapp.Config{Model: &adkbridge.Bridge{Backend: b, DefaultModel: "fixture"}, Tools: []tool.Tool{inspect}})
			if err != nil {
				t.Fatal(err)
			}
			s := serverWithAgent(t, a, svc.Sessions, func(c *Config) {
				c.Async = m
				c.Events = NewEventHub()
				c.SubagentRunDirs = []string{shots}
				c.SessionCatalog = svc.Catalog
				c.DefaultModel = "fixture"
				c.WorkspaceDir = t.TempDir()
			})
			if mode == "foreground" || mode == "delete-resume" {
				stop, err := s.StartAsync(ctx)
				if err != nil {
					t.Fatal(err)
				}
				defer stop()
			} else {
				if err = m.Recover(ctx); err != nil {
					t.Fatal(err)
				}
				defer m.Close(ctx)
			}
			_, err = svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"})
			if err != nil {
				t.Fatal(err)
			}
			request := func(method, path, body string, status int) string {
				r := httptest.NewRequestWithContext(ctx, method, "/api/chat/"+path, strings.NewReader(body))
				setTestIdentity(r, "owner")
				w := httptest.NewRecorder()
				s.ServeHTTP(w, r)
				if w.Code != status {
					t.Fatalf("%s: %d %s", path, w.Code, w.Body.String())
				}
				return w.Body.String()
			}
			request("POST", "run_sse", `{"sessionId":"chat","message":"work","asyncTasksV1":true}`, 200)
			wait := func(ch chan struct{}) {
				select {
				case <-ch:
				case <-ctx.Done():
					t.Fatal(ctx.Err())
				}
			}
			wait(started)
			o := s.asyncOwner("owner", "chat")
			id := m.Snapshot(o)[0].ID
			if m.Freeze() {
				t.Fatal("restart admitted with active task")
			}
			const path = "sessions/chat"
			_, events := s.cfg.Events.subscribeWithScope(ScopeLocalAdmin, "owner")
			finishEvent := func() map[string]any {
				t.Helper()
				for {
					select {
					case e := <-events:
						if e.Type == "run_finished" && e.Payload["source"] == "async_task" {
							return e.Payload
						}
					case <-ctx.Done():
						t.Fatal("missing automatic finish")
					}
				}
			}
			switch mode {
			case "rollback":
				stored, err := s.storedSession(ctx, "owner", "chat")
				if err != nil {
					t.Fatal(err)
				}
				request("POST", path+"/rollback", fmt.Sprintf(`{"eventId":%q}`, asynctask.LatestInput(stored)), 200)
			case "delete":
				request("DELETE", path, "", 204)
			case "archive":
				request("PATCH", path+"/navigation", `{"archived":true}`, 204)
				request("PATCH", path+"/navigation", `{"archived":false}`, 204)
				close(gate)
			case "foreground", "delete-resume":
				close(gate)
				wait(b.entered)
				if mode == "delete-resume" {
					request("DELETE", path, "", 204)
					wait(b.released)
					if len(m.Snapshot(o)) != 0 {
						t.Fatal("deleted session kept tasks")
					}
					return
				}
				body := request("POST", "run_sse", `{"sessionId":"chat","message":"new intent","asyncTasksV1":true}`, 200)
				wait(b.released)
				if e := finishEvent(); e["status"] != "cancelled" || e["error"] != nil {
					t.Fatalf("preemption reported as failure: %v", e)
				}
				if !strings.Contains(body, "done") || b.calls != 4 {
					t.Fatalf("input lost: %s", body)
				}
			case "failure", "error-event", "deadline":
				close(gate)
				var due []asynctask.Wake
				for len(due) == 0 && ctx.Err() == nil {
					time.Sleep(20 * time.Millisecond)
					due = m.Due()
				}
				if len(due) == 0 {
					t.Fatal("missing wake")
				}
				wakeCtx, stop := context.WithTimeout(ctx, time.Second)
				defer stop()
				want := "unavailable"
				if mode == "error-event" {
					// ADK can yield an error event with no Go error. Keep the
					// runner alive until we have checked the live cursor as well.
					fake, err := agent.New(agent.Config{Name: o.Agent, Run: func(ic agent.InvocationContext) iter.Seq2[*session.Event, error] {
						return func(yield func(*session.Event, error) bool) {
							e := session.NewEvent(ic, ic.InvocationID())
							e.Author, e.ErrorCode, e.ErrorMessage = o.Agent, "rate_limited", "fixture limit"
							yield(e, nil)
							close(b.entered)
							select {
							case <-b.released:
							case <-ic.Done():
							}
						}
					}})
					if err != nil {
						t.Fatal(err)
					}
					rr, err := runner.New(runner.Config{Agent: fake, AppName: o.App, SessionService: svc.Sessions})
					if err != nil {
						t.Fatal(err)
					}
					s.cfg.Runtimes["fixture"] = ModelRuntime{Runner: rr}
					done := make(chan struct{})
					go func() { defer close(done); s.resumeAsync(wakeCtx, stop, due[0]) }()
					wait(b.entered)
					var live struct {
						Events []EventView `json:"events"`
					}
					for {
						body := request("GET", path+"/run_events", "", 200)
						if err := json.Unmarshal([]byte(body), &live); err != nil {
							t.Fatal(err)
						}
						if len(live.Events) > 0 {
							break
						}
						if wakeCtx.Err() != nil {
							t.Fatal("missing live error event")
						}
						time.Sleep(time.Millisecond)
					}
					close(b.released)
					wait(done)
					if e := live.Events[0].Error; e == nil || e.Message != "fixture limit" {
						t.Fatalf("unexpected live error: %v", e)
					}
					want = "rate_limited"
				} else {
					s.resumeAsync(wakeCtx, stop, due[0])
				}
				if mode == "deadline" {
					want = "timeout"
					wait(b.entered)
					wait(b.released)
				}
				event := finishEvent()
				view, ok := event["error"].(*ErrorView)
				if !ok || event["status"] != "error" || view.Code != want || !view.Retryable || view.Message == "" {
					t.Fatalf("bad error event: %v %+v", event, view)
				}
				for endpoint, field := range map[string]string{path: "lastRunError", path + "/run_events": "error"} {
					body := request("GET", endpoint, "", 200)
					var response map[string]json.RawMessage
					var got ErrorView
					if json.Unmarshal([]byte(body), &response) != nil || json.Unmarshal(response[field], &got) != nil || got != *view {
						t.Fatalf("%s: missing recoverable error: %s", endpoint, body)
					}
				}
				if mode == "error-event" {
					if view.Message != "fixture limit" {
						t.Fatal("error detail lost")
					}
					return
				}
				request("POST", "run_sse", `{"sessionId":"chat","message":"follow up","asyncTasksV1":true}`, 200)
				history, err := s.storedSession(ctx, "owner", "chat")
				if err != nil {
					t.Fatal(err)
				}
				notices, acks := 0, 0
				for e := range history.Events().All() {
					if asynctask.Internal(e) {
						notices++
					}
					if e.CustomMetadata["tuka_async_ack"] != nil {
						acks++
					}
				}
				if notices != 1 || acks != 1 || b.calls != 4 || s.runs.lastError("owner", "chat") != nil {
					t.Fatalf("bad recovery: notices=%d acks=%d calls=%d", notices, acks, b.calls)
				}
				return
			case "browser_agent", "computer_agent", "switch-provider":
				close(gate)
			case "cross-client":
				base := path + "/async-tasks/" + id
				if !strings.Contains(request("GET", base+"/output?cursor=2", "", 200), `"text":"fore"`) {
					t.Fatal("cursor lost")
				}
				request("POST", base+"/cancel", "", 202)
			}
			wait(finished)
			if mode == "rollback" || mode == "delete" {
				if len(m.Snapshot(o)) != 0 {
					t.Fatal("orphaned task")
				}
				return
			}
			_, r := m.Bind(ctx, o, asynctask.Origin{}, true, false)
			if v, err := r.Wait(ctx, []string{id}, true, time.Second); err != nil || v["timed_out"] == true {
				t.Fatal(v, err)
			}
			if mode == "cross-client" {
				if !strings.Contains(request("POST", path+"/async-tasks/"+id+"/cancel", "", 200), "cancelled") {
					t.Fatal("terminal not idempotent")
				}
			}
			if shot != "" {
				body := request("GET", path+"/async-tasks/"+id+"/output", "", 200)
				var got struct {
					Result struct {
						Screenshots []string
						Usage       subagentrun.UsageSummary
					}
				}
				if json.Unmarshal([]byte(body), &got) != nil || strings.Contains(body, shots) || len(got.Result.Screenshots) != 1 || got.Result.Usage.TotalTokens != 42 {
					t.Fatal("invalid task evidence or usage")
				}
				ref := got.Result.Screenshots[0]
				endpoint := "workspace/file?path=" + url.QueryEscape(ref)
				request("GET", endpoint+"&sessionId=chat&w=320", "", 200)
				request("GET", endpoint+"&sessionId=other", "", 404)
				foreign := o
				foreign.User = "other"
				if _, err = m.EvidencePath(foreign, ref); !errors.Is(err, asynctask.ErrMissing) {
					t.Fatal("cross-user evidence")
				}
				restored := asynctask.New(svc.DB(), svc.Sessions, nil)
				if err = restored.Recover(ctx); err != nil {
					t.Fatal(err)
				}
				defer restored.Close(ctx)
				if path, err := restored.EvidencePath(o, ref); err != nil || path != shot {
					t.Fatal("missing durable evidence", err)
				}
				request("DELETE", path, "", 204)
				request("GET", endpoint, "", 404)
			}
			if mode == "archive" || mode == "switch-provider" {
				deadline := time.Now().Add(3 * time.Second)
				for time.Now().Before(deadline) {
					if batch := m.Due(); len(batch) > 0 {
						if mode == "archive" {
							t.Fatal("unarchive reactivated old intent")
						}
						w := batch[0]
						w.Origin.Provider = "different"
						s.resumeAsync(ctx, cancel, w)
						if m.Claim(w) || b.calls != 2 {
							t.Fatal("stale model resumed")
						}
						return
					}
					time.Sleep(20 * time.Millisecond)
				}
				if mode == "switch-provider" {
					t.Fatal("missing wake")
				}
			}
		})
	}
}
