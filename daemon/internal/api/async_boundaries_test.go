package api

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/contracts"
	pm "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/subagentvision"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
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
	tool    string
	point   string
	awaitID string
	gate    chan struct{}
}

func (b *boundaryBackend) Stream(ctx context.Context, req pm.Request) (pm.EventStream, error) {
	stream, err := b.metadataLoopBackend.Stream(ctx, req)
	if b.point == "text-only" {
		for _, msg := range req.Messages {
			if len(msg.Images) > 0 {
				return nil, contracts.E(contracts.ErrUnsupportedCapability, "unsupported image", nil)
			}
		}
	}
	if (b.tool != "" && b.calls == 1) || (b.awaitID != "" && b.calls == 3) {
		return func(yield func(pm.StreamEvent, error) bool) {
			for e, err := range stream {
				if e.ToolCall != nil {
					e.ToolCall.Name = b.tool
					if b.awaitID != "" {
						close(b.gate)
						e.ToolCall.Name = "await_task"
						e.ToolCall.Arguments = []byte(fmt.Sprintf(`{"task_ids":[%q],"timeout_seconds":3}`, b.awaitID))
					}
				}
				if !yield(e, err) {
					return
				}
			}
		}, err
	}
	if b.calls == 3 && b.point == "first-token" {
		return func(yield func(pm.StreamEvent, error) bool) {
			yield(pm.StreamEvent{Type: pm.EventTextStart}, nil)
			if yield(pm.StreamEvent{Type: pm.EventTextDelta, Delta: "unfinished"}, nil) {
				os.Exit(79)
			}
		}, nil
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
	m.LogRoot = filepath.Join(dir, "logs")
	if err = m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	gate := make(chan struct{})
	inspect, err := functiontool.New(functiontool.Config{Name: "inspect", Description: "fixture"}, func(c agent.Context, in struct{}) (map[string]any, error) {
		if !child {
			t.Error("replayed tool")
		}
		return asynctask.Start(c, "inspect", in, asynctask.StartOptions{Background: true}, func(bg context.Context, cap *asynctask.Capture) (asynctask.Result, error) {
			select {
			case <-gate:
				return asynctask.Result{Summary: "fixture-ready", Public: map[string]any{"summary": "fixture-ready"}}, nil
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
	if len(tasks) != 1 {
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

func TestAsyncSessionBoundaries(t *testing.T) {
	for _, mode := range []string{"archive", "rollback", "delete", "cross-client", "browser_agent", "computer_agent", "text-only", "text-only-preloaded", "mixed-images"} {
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
			textOnly := mode == "text-only" || mode == "text-only-preloaded"
			if strings.HasSuffix(mode, "_agent") || textOnly || mode == "mixed-images" {
				toolName = mode
				if textOnly || mode == "mixed-images" {
					toolName = "browser_agent"
				}
				journal, err := subagentrun.New(shots, "owner", "chat")
				if err != nil {
					t.Fatal(err)
				}
				defer journal.Close()
				_, err = svc.Sessions.Create(ctx, &session.CreateRequest{
					AppName: toolName, UserID: "owner", SessionID: journal.ID,
					State: map[string]any{"subagent_run": map[string]any{
						"parent_app_name": "tuka", "parent_user_id": "owner", "parent_session_id": "chat",
					}},
				})
				if err != nil {
					t.Fatal(err)
				}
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
			m.LogRoot = t.TempDir()
			gate, started, finished := make(chan struct{}), make(chan struct{}), make(chan struct{})
			inspect, err := functiontool.New(functiontool.Config{Name: toolName, Description: "fixture"}, func(c agent.Context, in struct{}) (map[string]any, error) {
				return asynctask.Start(c, toolName, in, asynctask.StartOptions{Background: true}, func(bg context.Context, cap *asynctask.Capture) (asynctask.Result, error) {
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
						result := asynctask.Result{Summary: "ready" + shot, Public: map[string]any{"summary": "ready" + shot}}
						if shot != "" {
							result.Export = map[string]any{"screenshots": []string{shot}}
							if mode != "text-only-preloaded" {
								result.Export["selected_screenshots"] = []string{shot}
							}
						}
						return result, nil
					case <-bg.Done():
						return asynctask.Result{}, bg.Err()
					}
				})
			})
			if err != nil {
				t.Fatal(err)
			}
			b := &boundaryBackend{point: mode, tool: toolName, metadataLoopBackend: metadataLoopBackend{rounds: 1}}
			images := subagentvision.NewImageBroker()
			images.RunDirs = []string{shots}
			bridge := &adkbridge.Bridge{Backend: b, DefaultModel: "fixture", AttachScreenshots: images.AttachScreenshots}
			asyncTools, err := tools.AsyncTools()
			if err != nil {
				t.Fatal(err)
			}
			cfg := agentapp.Config{Model: &subagentvision.FallbackModel{Inner: bridge, Images: images}, Tools: append(asyncTools, inspect)}
			if textOnly {
				b.point = "text-only"
			}
			if mode == "text-only-preloaded" || mode == "mixed-images" {
				// A synchronous image is already attached when the background
				// notice arrives on the next turn.
				prior := filepath.Join(filepath.Dir(shot), "shot-before.png")
				if err := os.WriteFile(prior, makeSamplePNG(t, 20, 20), 0600); err != nil {
					t.Fatal(err)
				}
				cfg.BeforeModelCallbacks = []llmagent.BeforeModelCallback{func(ctx agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
					if b.calls == 2 {
						images.AttachScreenshots(ctx, req, []string{prior})
					}
					return nil, nil
				}}
			}
			a, err := agentapp.New(cfg)
			if err != nil {
				t.Fatal(err)
			}
			s := serverWithAgent(t, a, svc.Sessions, func(c *Config) {
				c.Async = m
				c.Events = NewEventHub()
				c.SubagentRunDirs = []string{shots}
				c.SessionCatalog = svc.Catalog
				c.SessionLookup = svc.Catalog
				c.DefaultModel = "fixture"
				c.WorkspaceDir = t.TempDir()
			})
			if err = m.Recover(ctx); err != nil {
				t.Fatal(err)
			}
			defer m.Close(ctx)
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
			case "browser_agent", "text-only", "text-only-preloaded", "mixed-images":
				close(gate)
			case "computer_agent":
				// Complete only after the model has requested await_task.
				b.rounds, b.awaitID, b.gate = 3, id, gate
				request("POST", "run_sse", `{"sessionId":"chat","message":"wait","asyncTasksV1":true}`, 200)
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
				if toolName == "browser_agent" {
					request("POST", "run_sse", `{"sessionId":"chat","message":"check","asyncTasksV1":true}`, 200)
				}
				count := 0
				var text strings.Builder
				for _, msg := range b.last.Messages {
					count += len(msg.Images)
					text.WriteString(msg.Content)
				}
				if textOnly {
					if b.calls != 4 || count != 0 || !strings.Contains(text.String(), "were not viewed") || strings.Count(text.String(), "ready"+shot) != 1 {
						t.Fatalf("bad text fallback: images=%d calls=%d messages=%s", count, b.calls, text.String())
					}
				} else if mode == "mixed-images" {
					if count != 2 || !strings.Contains(text.String(), "shot-before.png") ||
						!strings.Contains(text.String(), fmt.Sprintf("subagent screenshot source=%q", shot)) ||
						strings.Count(text.String(), "ready"+shot) != 1 {
						t.Fatalf("expected synchronous and background images with one notice, got %d images", count)
					}
				} else if count != 1 || !strings.Contains(text.String(), "subagent screenshot source=") || !strings.Contains(text.String(), shot) {
					t.Fatalf("missing selected screenshot: images=%d, calls=%d, messages=%s", count, b.calls, text.String())
				}
				request("POST", "run_sse", `{"sessionId":"chat","message":"again","asyncTasksV1":true}`, 200)
				for _, msg := range b.last.Messages {
					if len(msg.Images) > 0 || strings.Contains(msg.Content, "subagent screenshot source=") {
						t.Fatal("selected image was replayed after acknowledgement")
					}
				}
				body := request("GET", path+"/async-tasks/"+id+"/output", "", 200)
				var got struct {
					Result struct {
						Screenshots []string
						Usage       subagentrun.UsageSummary
					}
				}
				if json.Unmarshal([]byte(body), &got) != nil || len(got.Result.Screenshots) != 1 || got.Result.Screenshots[0] != shot || strings.Contains(body, asynctask.EvidencePrefix) || got.Result.Usage.TotalTokens != 42 {
					t.Fatal("invalid task evidence or usage")
				}
				ref := got.Result.Screenshots[0]
				endpoint := "workspace/file?path=" + url.QueryEscape(ref)
				request("GET", endpoint+"&sessionId=chat&w=320", "", 200)
				request("GET", endpoint, "", 200)
				request("GET", endpoint+"&sessionId=other", "", 404)
				foreign := o
				foreign.User = "other"
				if foreign.OwnsScreenshot(ref) {
					t.Fatal("cross-user evidence")
				}
				// Simulate a pre-upgrade task whose virtual URL is already in history.
				const oldID = "4b2c2d5a-64a7-449d-8948-90988d553ff1.png"
				if _, err = svc.DB().Exec(`UPDATE tuka_async_tasks SET body = json_set(CAST(body AS TEXT), '$.Shots[0].ID', ?) WHERE id = ?`, oldID, id); err != nil {
					t.Fatal(err)
				}
				legacy := asynctask.EvidencePrefix + "chat/" + id + "/" + oldID
				restored := asynctask.New(svc.DB(), svc.Sessions, nil)
				if err = restored.Recover(ctx); err != nil {
					t.Fatal(err)
				}
				defer restored.Close(ctx)
				if path, err := restored.EvidencePath(o, legacy); err != nil || path != shot {
					t.Fatal("missing durable evidence", err)
				}
				if _, err := restored.EvidencePath(foreign, legacy); !errors.Is(err, asynctask.ErrMissing) {
					t.Fatal("cross-user legacy evidence")
				}
				if err := restored.Retire(ctx, o, nil, true); err != nil {
					t.Fatal(err)
				}
				if _, err := restored.EvidencePath(o, legacy); !errors.Is(err, asynctask.ErrMissing) {
					t.Fatal("retired legacy evidence")
				}
				request("DELETE", path, "", 204)
				request("GET", endpoint, "", 404)
				request("GET", endpoint+"&sessionId=chat", "", 404)
			}
		})
	}
}
