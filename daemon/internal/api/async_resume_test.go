package api

import (
	"bufio"
	"context"
	"encoding/json"
	"io"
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
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

type shellTaskBackend struct {
	metadataLoopBackend
	args string
}

func (b *shellTaskBackend) Stream(ctx context.Context, req pm.Request) (pm.EventStream, error) {
	stream, err := b.metadataLoopBackend.Stream(ctx, req)
	return func(yield func(pm.StreamEvent, error) bool) {
		for e, err := range stream {
			if e.ToolCall != nil {
				e.ToolCall.Name = "shell"
				e.ToolCall.Arguments = []byte(b.args)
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
	for _, retention := range []int{0, 1} {
		t.Run([]string{"zero", "tail"}[retention], func(t *testing.T) {
			ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
			defer cancel()
			dir := t.TempDir()
			svc, err := rt.NewPersistentServices(ctx, filepath.Join(dir, "async.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer svc.Close()
			m := asynctask.New(svc.DB(), svc.Sessions, nil)
			if err = m.Recover(ctx); err != nil {
				t.Fatal(err)
			}
			defer m.Close(ctx)
			sh, err := tools.NewShellTool(tools.ShellServiceConfig{WorkingDirectory: dir, MaxOutputBytes: 64})
			if err != nil {
				t.Fatal(err)
			}
			b := &shellTaskBackend{metadataLoopBackend: metadataLoopBackend{rounds: 1}, args: `{"command":"printf ready; while [ ! -f release ]; do sleep 0.03; done; printf done; exit 7","yield_time_ms":9000,"notify_on":{"output_matches":["ready"]}}`}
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
			start := time.Now()
			run("first")
			views := m.Snapshot(o)
			if len(views) != 1 || len(views[0].Hits) != 1 || views[0].Hits[0].Preview != "ready" || views[0].Finished != 0 || time.Since(start) > 6*time.Second {
				t.Fatalf("match failed to yield: %+v", views)
			}
			id := views[0].ID
			for _, msg := range b.last.Messages {
				if strings.Contains(msg.Content, "Background tool data") {
					t.Fatal("receipt match delivered twice")
				}
			}
			schema, _ := json.Marshal(b.last.Tools)
			if !strings.Contains(string(schema), "yield_time_ms") || !strings.Contains(string(schema), "output_matches") {
				t.Fatal("async options missing from shell declaration")
			}
			run("new intent")
			if m.Snapshot(o)[0].Finished != 0 {
				t.Fatal("second turn cancelled previous task")
			}
			mode := contextcompact.ModeLegacy
			if retention == 0 {
				mode = contextcompact.ModeCacheSafeFork
			}
			summaryModel := &titleFixtureModel{text: "checkpoint", fail: 1}
			summarizer, err := contextcompact.NewSummarizer(contextcompact.Config{Mode: mode, Model: summaryModel})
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
				result := compactionbridge.CompactIdle(ctx, compactionbridge.IdleOptions{Sessions: svc.Sessions, Session: load(), Summarizer: sum, EventRetentionSize: retention})
				if round == 0 {
					if result.Compacted || summaryModel.callCount() != 1 {
						t.Fatalf("failed summary committed: %+v", result)
					}
					result = compactionbridge.CompactIdle(ctx, compactionbridge.IdleOptions{Sessions: svc.Sessions, Session: load(), Summarizer: summarizer, EventRetentionSize: retention})
				}
				if !result.Compacted {
					t.Fatalf("round %d: %+v", round, result)
				}
				run("")
				blocks := 0
				for _, msg := range b.last.Messages {
					if strings.Contains(msg.Content, "Background tool data") {
						blocks++
						if !strings.Contains(msg.Content, "failed") {
							t.Fatal("stale snapshot")
						}
					}
				}
				if round == 0 && blocks != 1 || round == 1 && blocks > 1 {
					t.Fatalf("round %d: %d blocks", round, blocks)
				}
			}
			out, err := m.Output(o, id, "stdout", nil, 64)
			if err != nil || out["text"] != "readydone" {
				t.Fatal(out, err)
			}
			restored := asynctask.New(svc.DB(), svc.Sessions, nil)
			if err = restored.Recover(ctx); err != nil {
				t.Fatal(err)
			}
			defer restored.Close(ctx)
			if v := restored.Snapshot(o); len(v) != 1 || v[0].Status != "failed" || len(restored.Due()) != 0 {
				t.Fatalf("bad recovery: %+v", v)
			}
			var acks int
			for e := range load().Events().All() {
				if e.CustomMetadata["tuka_async_ack"] != nil {
					acks++
				}
			}
			if acks != 2 {
				t.Fatalf("expected one ACK per logical notice, got %d", acks)
			}
		})
	}
}

// Use separate connections for dispatch, subscription, and stop. No test
// client shares an in-memory task or derives a cursor from the decoded text.
func TestAsyncClientsReconnectAndStop(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX shell fixture")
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
	if err = m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	sh, err := tools.NewShellTool(tools.ShellServiceConfig{WorkingDirectory: dir})
	if err != nil {
		t.Fatal(err)
	}
	backend := &shellTaskBackend{metadataLoopBackend: metadataLoopBackend{rounds: 1}, args: `{"command":"printf 'READY: 本地'; while [ ! -f advance ]; do sleep 0.03; done; printf '第二段'; while :; do sleep 1; done","yield_time_ms":0,"notify_on":{"output_matches":["READY"]}}`}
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
			if frame.Payload.SessionID != "chat" || strings.Contains(line, "preview") || strings.Contains(line, "本地") || strings.Contains(line, "第二段") {
				t.Fatal("wrong scope or raw output in SSE")
			}
			if frame.Type == kind {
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
	for len(task.Hits) == 0 {
		task = next(scan, "async_task_updated")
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
	if task.Status != "cancelled" || len(task.Hits) != 1 {
		t.Fatal("cancel or match lost")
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
