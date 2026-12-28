package api

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/contextcompact"
	pm "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type shellTaskBackend struct {
	metadataLoopBackend
	args            string
	parallelFixture bool
}

func (b *shellTaskBackend) Stream(ctx context.Context, req pm.Request) (pm.EventStream, error) {
	stream, err := b.metadataLoopBackend.Stream(ctx, req)
	return func(yield func(pm.StreamEvent, error) bool) {
		for e, err := range stream {
			if e.ToolCall != nil {
				e.ToolCall.Name = "shell"
				e.ToolCall.Arguments = []byte(b.args)
				if b.parallelFixture {
					for _, id := range []string{"sibling-a", "sibling-b"} {
						next, call := e, *e.ToolCall
						call.ID = id
						next.ToolCall = &call
						if !yield(next, nil) {
							return
						}
					}
				}
			}
			if !yield(e, err) {
				return
			}
		}
	}, err
}

func TestAsyncShellCrossTurnAndCompaction(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("fixture uses POSIX shell")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
	defer cancel()
	dir := t.TempDir()
	svc, err := rt.NewPersistentServices(ctx, filepath.Join(dir, "async.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	m := asynctask.New(svc.DB(), svc.Sessions, nil)
	m.LogRoot = filepath.Join(dir, "task-logs")
	if err = m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	sh, err := tools.NewShellTool(tools.ShellServiceConfig{WorkingDirectory: dir, MaxOutputBytes: 64})
	if err != nil {
		t.Fatal(err)
	}
	b := &shellTaskBackend{metadataLoopBackend: metadataLoopBackend{rounds: 1}, args: `{"background":true,"command":"printf ready; while [ ! -f release ]; do sleep 0.03; done; printf done; exit 7"}`}
	a, err := agentapp.New(agentapp.Config{Model: &adkbridge.Bridge{Backend: b, DefaultModel: "fixture"}, Tools: []tool.Tool{sh}})
	if err != nil {
		t.Fatal(err)
	}
	runner_, err := runner.New(runner.Config{AppName: "app", SessionService: svc.Sessions, Agent: a, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	o := asynctask.Owner{App: "app", User: "u", Session: "s", Agent: a.Name()}
	run := func(msg string) {
		bound, r := m.Bind(ctx, o, asynctask.Origin{}, true, false)
		var content *genai.Content
		if msg != "" {
			content = genai.NewContentFromText(msg, genai.RoleUser)
		}
		for _, err := range runner_.Run(bound, "u", "s", content, agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		r.Finish(false)
	}
	load := func() session.Session {
		v, err := svc.Sessions.Get(ctx, &session.GetRequest{AppName: o.App, UserID: o.User, SessionID: o.Session})
		if err != nil {
			t.Fatal(err)
		}
		return v.Session
	}
	run("first")
	views := m.Snapshot(o)
	if len(views) != 1 || views[0].Finished != 0 {
		t.Fatalf("background start failed: %+v", views)
	}
	id := views[0].ID
	for _, msg := range b.last.Messages {
		if strings.Contains(msg.Content, "Background tool data") {
			t.Fatal("unexpected background data on initial receipt turn")
		}
	}
	schema, _ := json.Marshal(b.last.Tools)
	if !strings.Contains(string(schema), `"background"`) || strings.Contains(string(schema), "yield_time_ms") {
		t.Fatalf("unexpected shell declaration: %s", schema)
	}

	// New user turn while task is still active should inject one active reminder.
	run("new intent")
	if m.Snapshot(o)[0].Finished != 0 {
		t.Fatal("second turn cancelled previous task")
	}
	reminders := 0
	for _, msg := range b.last.Messages {
		if strings.Contains(msg.Content, "Background tool data") && strings.Contains(msg.Content, id) {
			reminders++
		}
	}
	if reminders != 1 {
		t.Fatalf("expected 1 active-task reminder on new turn, got %d", reminders)
	}
	// Another model call within the same user turn must not repeat the active reminder.
	run("")
	reminders = 0
	for _, msg := range b.last.Messages {
		if strings.Contains(msg.Content, "Background tool data") && strings.Contains(msg.Content, id) {
			reminders++
		}
	}
	if reminders != 1 {
		t.Fatalf("active-task reminder repeated within same user turn: %d", reminders)
	}

	summaryModel := &titleFixtureModel{text: "checkpoint", fail: 1}
	summarizer, err := contextcompact.NewSummarizer(contextcompact.Config{Model: summaryModel})
	if err != nil {
		t.Fatal(err)
	}
	for round := range 2 {
		sum := stubManualSummarizer{fn: func(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
			if round == 0 {
				if err := os.WriteFile(filepath.Join(dir, "release"), nil, 0600); err != nil {
					t.Fatal(err)
				}
				_, r := m.Bind(ctx, o, asynctask.Origin{}, true, false)
				if v, err := r.Wait(ctx, []string{id}, true, 3*time.Second); err != nil || v["timed_out"] == true {
					t.Fatal("no terminal", err)
				}
			}
			return summarizer.SummarizeEvents(ctx, events)
		}}
		result := compactionbridge.CompactIdle(ctx, compactionbridge.IdleOptions{Sessions: svc.Sessions, Session: load(), Summarizer: sum})
		if round == 0 {
			if result.Compacted || summaryModel.callCount() != 1 {
				t.Fatalf("failed summary committed: %+v", result)
			}
			result = compactionbridge.CompactIdle(ctx, compactionbridge.IdleOptions{Sessions: svc.Sessions, Session: load(), Summarizer: summarizer})
		}
		if !result.Compacted {
			t.Fatalf("round %d: %+v", round, result)
		}
		run("")
		terminalBlocks := 0
		var lastBlock string
		for _, msg := range b.last.Messages {
			if strings.Contains(msg.Content, "Background tool data") {
				lastBlock = msg.Content
				if strings.Contains(msg.Content, `"kind":"terminal"`) {
					terminalBlocks++
				}
			}
		}
		if !strings.Contains(lastBlock, `"status":"failed"`) || !strings.Contains(lastBlock, `"exit_code":7`) || !strings.Contains(lastBlock, "done") {
			t.Fatalf("round %d expected latest background block to have inline terminal failed payload with exit_code=7 and output tail: %s", round, lastBlock)
		}
		if round == 0 && terminalBlocks != 1 {
			t.Fatalf("round 0 expected 1 terminal block after compaction, got %d", terminalBlocks)
		}
	}
}

func TestAsyncClientsReconnectAndStop(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("fixture uses POSIX shell")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
	defer cancel()
	dir := t.TempDir()
	svc, err := rt.NewPersistentServices(ctx, filepath.Join(dir, "async.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	hub := NewEventHub()
	defer hub.Close()
	m := asynctask.New(svc.DB(), svc.Sessions, hub.PublishAsyncTask)
	m.LogRoot = filepath.Join(dir, "task-logs")
	if err = m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	sh, err := tools.NewShellTool(tools.ShellServiceConfig{WorkingDirectory: dir})
	if err != nil {
		t.Fatal(err)
	}
	backend := &shellTaskBackend{metadataLoopBackend: metadataLoopBackend{rounds: 1}, args: `{"command":"printf 'READY: 本地'; while [ ! -f advance ]; do sleep 0.03; done; printf '第二段'; while :; do sleep 1; done","background":true}`}
	a, err := agentapp.New(agentapp.Config{Model: &adkbridge.Bridge{Backend: backend, DefaultModel: "fixture"}, Tools: []tool.Tool{sh}})
	if err != nil {
		t.Fatal(err)
	}
	s := serverWithAgent(t, a, svc.Sessions, func(c *Config) {
		c.Async = m
		c.Events = hub
		c.DefaultModel = "fixture"
		c.WorkspaceDir = dir
	})
	if _, err = svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"}); err != nil {
		t.Fatal(err)
	}
	server := httptest.NewServer(s)
	defer server.Close()
	send := func(user, method, path, body string, status int) *http.Response {
		t.Helper()
		req, err := http.NewRequestWithContext(ctx, method, server.URL+"/api/chat/"+path, strings.NewReader(body))
		if err != nil {
			t.Fatal(err)
		}
		setTestIdentity(req, user)
		req.Header.Set("Content-Type", "application/json")
		resp, err := server.Client().Do(req)
		if err != nil {
			t.Fatal(err)
		}
		if resp.StatusCode != status {
			resp.Body.Close()
			t.Fatalf("%s status %d", path, resp.StatusCode)
		}
		return resp
	}
	call := func(user, method, path, body string, status int) string {
		t.Helper()
		resp := send(user, method, path, body, status)
		defer resp.Body.Close()
		data, err := io.ReadAll(resp.Body)
		if err != nil {
			t.Fatal(err)
		}
		return string(data)
	}
	next := func(sub *bufio.Scanner, kind string) asynctask.View {
		t.Helper()
		for sub.Scan() {
			line, ok := strings.CutPrefix(sub.Text(), "data: ")
			if !ok {
				continue
			}
			var frame struct {
				Type    string
				Payload struct {
					SessionID string
					Task      asynctask.View
				}
			}
			if err := json.Unmarshal([]byte(line), &frame); err != nil {
				t.Fatal(err)
			}
			if !strings.HasPrefix(frame.Type, "async_task_") {
				continue
			}
			if frame.Payload.SessionID != "chat" || strings.Contains(line, "本地") || strings.Contains(line, "第二段") {
				t.Fatal("wrong scope or raw output in SSE")
			}
			if kind == "" || frame.Type == kind {
				return frame.Payload.Task
			}
		}
		t.Fatalf("missing %s: %v", kind, sub.Err())
		return asynctask.View{}
	}
	foreign := send("other", "GET", "events", "", 200)
	defer foreign.Body.Close()
	live := send("owner", "GET", "events", "", 200)
	defer live.Body.Close()
	call("owner", "POST", "run_sse", `{"sessionId":"chat","message":"work","asyncTasksV1":true}`, 200)
	scan := bufio.NewScanner(live.Body)
	var task asynctask.View
	for task.Stdout < int64(len("READY: 本地")) {
		task = next(scan, "")
	}
	base := "sessions/chat/async-tasks/" + task.ID
	call("other", "GET", base+"/output", "", 404)
	call("other", "POST", base+"/cancel", "", 404)
	var chunk asynctask.Chunk
	if err := json.Unmarshal([]byte(call("owner", "GET", base+"/output", "", 200)), &chunk); err != nil || chunk.Text != "READY: 本地" || chunk.Next != int64(len(chunk.Text)) {
		t.Fatal("bad initial byte cursor", err)
	}
	observer := send("owner", "GET", "events", "", 200)
	defer observer.Body.Close()
	live.Body.Close()
	if err = os.WriteFile(filepath.Join(dir, "advance"), nil, 0600); err != nil {
		t.Fatal(err)
	}
	// The other client sees the frame missed by the offline subscriber.
	update := next(bufio.NewScanner(observer.Body), "async_task_output_available")
	if update.ID != task.ID || update.Stdout != chunk.Next+int64(len("第二段")) {
		t.Fatal("bad incremental output notification")
	}
	reconnect := send("owner", "GET", "events", "", 200)
	defer reconnect.Body.Close()
	if !strings.Contains(call("owner", "GET", base+"/output?cursor="+strconv.FormatInt(chunk.Next, 10), "", 200), `"text":"第二段"`) {
		t.Fatal("missed output not repaired")
	}
	call("owner", "POST", base+"/cancel", "", 202)
	scan = bufio.NewScanner(reconnect.Body)
	for task.Finished == 0 {
		task = next(scan, "async_task_updated")
	}
	if task.Status != "cancelled" {
		t.Fatal("cancel lost")
	}
	hub.PublishForUser("other", "fixture_end", nil)
	scan = bufio.NewScanner(foreign.Body)
	for scan.Scan() {
		if strings.HasPrefix(scan.Text(), "event: async_task_") {
			t.Fatal("foreign task SSE")
		}
		if scan.Text() == "event: fixture_end" {
			return
		}
	}
	t.Fatal("foreign stream missing barrier", scan.Err())
}

func TestInlineShellLiveStreamingAndPromotion(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("fixture uses POSIX shell")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
	defer cancel()
	dir := t.TempDir()
	svc, err := rt.NewPersistentServices(ctx, filepath.Join(dir, "inline-shell.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	hub := NewEventHub()
	defer hub.Close()
	m := asynctask.New(svc.DB(), svc.Sessions, hub.PublishAsyncTask)
	m.OnInlineShellOutput = hub.PublishInlineShellOutput
	m.LogRoot = filepath.Join(dir, "task-logs")
	if err = m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	sh, err := tools.NewShellTool(tools.ShellServiceConfig{WorkingDirectory: dir})
	if err != nil {
		t.Fatal(err)
	}
	backend := &shellTaskBackend{
		metadataLoopBackend: metadataLoopBackend{rounds: 1},
		args:                `{"command":"printf 'INLINE_OUT_1'; printf 'INLINE_ERR_1' >&2; while [ ! -f release1 ]; do sleep 0.03; done; printf 'INLINE_OUT_2'","timeout_seconds":42}`,
	}
	a, err := agentapp.New(agentapp.Config{Model: &adkbridge.Bridge{Backend: backend, DefaultModel: "fixture"}, Tools: []tool.Tool{sh}})
	if err != nil {
		t.Fatal(err)
	}
	s := serverWithAgent(t, a, svc.Sessions, func(c *Config) {
		c.Async = m
		c.Events = hub
		c.DefaultModel = "fixture"
		c.WorkspaceDir = dir
	})
	if _, err = svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"}); err != nil {
		t.Fatal(err)
	}
	server := httptest.NewServer(s)
	defer server.Close()

	send := func(user, method, path, body string, status int) *http.Response {
		t.Helper()
		req, err := http.NewRequestWithContext(ctx, method, server.URL+"/api/chat/"+path, strings.NewReader(body))
		if err != nil {
			t.Fatal(err)
		}
		setTestIdentity(req, user)
		req.Header.Set("Content-Type", "application/json")
		resp, err := server.Client().Do(req)
		if err != nil {
			t.Fatal(err)
		}
		if resp.StatusCode != status {
			data, _ := io.ReadAll(resp.Body)
			resp.Body.Close()
			t.Fatalf("%s status %d: %s", path, resp.StatusCode, string(data))
		}
		return resp
	}
	call := func(user, method, path, body string, status int) string {
		t.Helper()
		resp := send(user, method, path, body, status)
		defer resp.Body.Close()
		data, err := io.ReadAll(resp.Body)
		if err != nil {
			t.Fatal(err)
		}
		return string(data)
	}

	// 1. Foreground synchronous shell streams stdout & stderr in memory without DB persistence.
	foreign := send("other", "GET", "events", "", 200)
	defer foreign.Body.Close()
	live := send("owner", "GET", "events", "", 200)
	defer live.Body.Close()

	runDone := make(chan string, 1)
	go func() {
		runDone <- call("owner", "POST", "run_sse", `{"sessionId":"chat","message":"run inline","asyncTasksV1":true}`, 200)
	}()

	type shellNotice struct {
		SessionID    string `json:"sessionId"`
		InvocationID string `json:"invocationId"`
		CallID       string `json:"callId"`
		Status       string `json:"status"`
		StdoutBytes  int64  `json:"stdoutBytes"`
		StderrBytes  int64  `json:"stderrBytes"`
	}
	scan := bufio.NewScanner(live.Body)
	var notice shellNotice
	for scan.Scan() {
		line, ok := strings.CutPrefix(scan.Text(), "data: ")
		if !ok {
			continue
		}
		var frame struct {
			Type    string      `json:"type"`
			Payload shellNotice `json:"payload"`
		}
		if err := json.Unmarshal([]byte(line), &frame); err != nil {
			t.Fatal(err)
		}
		if strings.HasPrefix(frame.Type, "async_task_") {
			t.Fatalf("unexpected background SSE for inline shell: %s", line)
		}
		if frame.Type != "shell_task_output_available" {
			continue
		}
		if strings.Contains(line, "INLINE_OUT_1") || strings.Contains(line, "INLINE_ERR_1") {
			t.Fatalf("raw shell output leaked in SSE: %s", line)
		}
		notice = frame.Payload
		if notice.StdoutBytes >= int64(len("INLINE_OUT_1")) && notice.StderrBytes >= int64(len("INLINE_ERR_1")) {
			break
		}
	}
	if notice.InvocationID == "" || notice.CallID == "" {
		t.Fatalf("missing inline shell SSE notice: %+v", notice)
	}

	query := "sessions/chat/shell-output?invocationId=" + notice.InvocationID + "&callId=" + notice.CallID
	call("other", "GET", query+"&stream=stdout", "", 404)

	var outResp struct {
		asynctask.Chunk
		Promoted bool           `json:"promoted"`
		Task     asynctask.View `json:"task"`
	}
	if err := json.Unmarshal([]byte(call("owner", "GET", query+"&stream=stdout", "", 200)), &outResp); err != nil {
		t.Fatal(err)
	}
	if outResp.Promoted || outResp.Text != "INLINE_OUT_1" || outResp.Task.TimeoutSeconds != 42 {
		t.Fatalf("unexpected inline stdout response: %+v", outResp)
	}
	var errResp struct {
		asynctask.Chunk
		Promoted bool `json:"promoted"`
	}
	if err := json.Unmarshal([]byte(call("owner", "GET", query+"&stream=stderr", "", 200)), &errResp); err != nil {
		t.Fatal(err)
	}
	if errResp.Promoted || errResp.Text != "INLINE_ERR_1" {
		t.Fatalf("unexpected inline stderr response: %+v", errResp)
	}
	if len(m.Snapshot(asynctask.Owner{App: "tuka", User: "owner", Session: "chat", Agent: a.Name()})) != 0 {
		t.Fatal("inline shell unexpectedly registered in background task snapshot")
	}

	// Let inline shell finish synchronously and verify cleanup.
	if err := os.WriteFile(filepath.Join(dir, "release1"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	sseBody := <-runDone
	if !strings.Contains(sseBody, "INLINE_OUT_2") {
		t.Fatalf("expected final synchronous output in run_sse: %s", sseBody)
	}
	call("owner", "GET", query+"&stream=stdout", "", 404)

	backend.args = `{"background":true,"command":"printf 'PROMO_OUT'; while [ ! -f release2 ]; do sleep 0.03; done","timeout_seconds":90}`
	backend.metadataLoopBackend = metadataLoopBackend{rounds: 1}
	call("owner", "POST", "run_sse", `{"sessionId":"chat","message":"promote","asyncTasksV1":true}`, 200)
	views := m.Snapshot(asynctask.Owner{App: "tuka", User: "owner", Session: "chat", Agent: a.Name()})
	if len(views) != 1 || views[0].TimeoutSeconds != 90 {
		t.Fatalf("expected 1 background shell task with timeout 90s, got %+v", views)
	}
	promoQuery := "sessions/chat/shell-output?invocationId=" + views[0].InvocationID + "&callId=" + views[0].CallID
	var promoResp struct {
		asynctask.Chunk
		Promoted bool           `json:"promoted"`
		Task     asynctask.View `json:"task"`
	}
	deadline := time.Now().Add(5 * time.Second)
	for !strings.Contains(promoResp.Text, "PROMO_OUT") && time.Now().Before(deadline) {
		time.Sleep(20 * time.Millisecond)
		if err := json.Unmarshal([]byte(call("owner", "GET", promoQuery+"&stream=stdout", "", 200)), &promoResp); err != nil {
			t.Fatal(err)
		}
	}
	if !promoResp.Promoted || promoResp.Task.ID != views[0].ID || !strings.Contains(promoResp.Text, "PROMO_OUT") {
		t.Fatalf("expected promoted=true handoff response, got %+v", promoResp)
	}
	_ = os.WriteFile(filepath.Join(dir, "release2"), nil, 0o600)

	// Verify foreign subscriber never received shell_task_output_available.
	hub.PublishForUser("other", "fixture_end", nil)
	fscan := bufio.NewScanner(foreign.Body)
	for fscan.Scan() {
		if strings.HasPrefix(fscan.Text(), "event: shell_task_") || strings.HasPrefix(fscan.Text(), "event: async_task_") {
			t.Fatalf("foreign subscriber received leaked event: %s", fscan.Text())
		}
		if fscan.Text() == "event: fixture_end" {
			return
		}
	}
	t.Fatal("foreign stream missing barrier", fscan.Err())
}

// One offline runner shared by the platform UI tests. Its shell-named fixture
// only writes fixed bytes and waits for cancellation; it cannot run commands.
func TestAsyncNativeClientFixture(t *testing.T) {
	dir := os.Getenv("TUKA_ASYNC_FIXTURE_DIR")
	multi := os.Getenv("TUKA_ASYNC_PARALLEL") == "1"
	if dir == "" {
		t.Skip("requires native clients")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Minute)
	defer cancel()
	svc, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "fixture.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	hub := NewEventHub()
	defer hub.Close()
	m := asynctask.New(svc.DB(), svc.Sessions, hub.PublishAsyncTask)
	m.LogRoot = filepath.Join(t.TempDir(), "task-logs")
	if err = m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(context.Background())
	sh, err := functiontool.New(functiontool.Config{Name: "shell", Description: "fixture"}, func(c agent.Context, in struct{}) (map[string]any, error) {
		sibling := multi && strings.HasPrefix(c.FunctionCallID(), "sibling-")
		return asynctask.Start(c, "shell", in, asynctask.StartOptions{Background: true}, func(bg context.Context, capture *asynctask.Capture) (asynctask.Result, error) {
			capture.Limit(4096)
			capture.Started()
			io.WriteString(capture.Writer(false), "READY-native")
			io.WriteString(capture.Writer(true), "fixture-stderr")
			if sibling {
				return asynctask.Result{Summary: "done", Public: map[string]any{"summary": "done"}}, nil
			}
			<-bg.Done()
			return asynctask.Result{}, bg.Err()
		})
	})
	if err != nil {
		t.Fatal(err)
	}
	backend := &shellTaskBackend{metadataLoopBackend: metadataLoopBackend{rounds: 1}, args: `{}`, parallelFixture: multi}
	a, err := agentapp.New(agentapp.Config{Model: &adkbridge.Bridge{Backend: backend, DefaultModel: "fixture"}, Tools: []tool.Tool{sh}})
	if err != nil {
		t.Fatal(err)
	}
	s := serverWithAgent(t, a, svc.Sessions, func(c *Config) {
		c.DefaultModel = "fixture"
		c.DefaultUserID = "local"
		c.InternalAPIKey = strings.Repeat("q", 32)
		c.Events = hub
		c.Async = m
		c.WorkspaceDir = t.TempDir()
		c.DaemonContext = ctx
	})
	if _, err := svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "local", SessionID: "chat"}); err != nil {
		t.Fatal(err)
	}
	mux := http.NewServeMux()
	for _, route := range []string{"GET /api/chat/capabilities", "GET /api/chat/events", "POST /api/chat/run_sse", "GET /api/chat/sessions/chat/async-tasks", "GET /api/chat/sessions/chat/async-tasks/{id}/output", "POST /api/chat/sessions/chat/async-tasks/{id}/cancel"} {
		mux.Handle(route, s)
	}
	srv := httptest.NewServer(mux)
	defer srv.Close()
	defer srv.CloseClientConnections()
	port := srv.Listener.Addr().(*net.TCPAddr).Port
	if err = os.WriteFile(filepath.Join(dir, "port"), []byte(fmt.Sprint(port)), 0600); err != nil {
		t.Fatal(err)
	}
	for {
		select {
		case <-ctx.Done():
			return
		case <-time.After(250 * time.Millisecond):
			if _, err = os.Stat(filepath.Join(dir, "done")); err == nil {
				if multi {
					views := m.Snapshot(s.asyncOwner("local", "chat"))
					status := map[string]string{}
					for _, v := range views {
						status[v.CallID] = v.Status
					}
					if len(views) != 3 || status["call-1"] != "cancelled" || status["sibling-a"] != "succeeded" || status["sibling-b"] != "succeeded" {
						t.Fatalf("unexpected final tasks %v", status)
					}
				}
				return
			}
		}
	}
}
