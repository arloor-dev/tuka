package api

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"testing/synctest"
	"time"

	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
)

func TestSessionRunAuthorityAndTailReplay(t *testing.T) {
	ctx := t.Context()
	db, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "runs.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "")
	s, _ := testServer(t, func(cfg *Config) { cfg.SessionRuns = c; cfg.EnableSessionRuns = true })
	k := s.runKey("owner", "chat")
	for _, id := range []string{"first", "next"} {
		_, err := c.Submit(ctx, k, sessionrun.Submission{Command: sessionrun.Command{ID: id, Namespace: "client", Authority: "remote:alice", Issued: time.Now().UnixMilli()}, Origin: "client", Payload: json.RawMessage(`{"message":"text"}`)})
		if err != nil {
			t.Fatal(err)
		}
	}
	a, err := c.Claim(ctx, k, "message")
	if err != nil {
		t.Fatal(err)
	}
	if err = c.Start(ctx, a); err != nil {
		t.Fatal(err)
	}
	var tag string
	for _, lease := range []string{"alice", "bob", ""} {
		r := httptest.NewRequest("GET", "/run-state", nil)
		setTestIdentity(r, k.User)
		r.SetPathValue("sessionID", k.Session)
		if lease != "" {
			r = r.WithContext(context.WithValue(WithAuthScope(ctx, ScopeRemoteClient), leaseKey{}, asyncLease{ref: lease}))
		}
		r.Header.Set("If-None-Match", tag)
		w := httptest.NewRecorder()
		s.runState(w, r)
		var snap sessionrun.Snapshot
		if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &snap) != nil || snap.Active == nil || len(snap.Queue) != 1 || strings.Contains(w.Body.String(), "remote:") {
			t.Fatal(w.Code, w.Body.String())
		}
		tag = w.Header().Get("ETag")
		own := lease == "alice"
		if tag == "" || strings.Contains(tag, "alice") || snap.Active.CanSteer != own || slices.Contains(snap.Allowed, "steer") != own || slices.Contains(snap.Queue[0].Allowed, "convert_to_steer") != own || slices.Contains(snap.Queue[0].Allowed, "edit") != own {
			t.Fatal(lease, snap)
		}
	}
	// Simulate the final commit racing a subscriber which reconnects after a
	// different run already owns the session. Cross two 128-event boundaries.
	run := &activeRun{id: a.ID}
	unregister, emit := s.runs.registerStream(k.User, k.Session, run)
	for i := range 260 {
		emit(EventView{ID: fmt.Sprint(i)})
	}
	unregister()
	if s.runs.running(k.User, k.Session) {
		t.Fatal("retained turn lock")
	}
	if _, err = db.DB().Exec("UPDATE tuka_run_attempts SET event='evidence' WHERE run=?", a.ID); err != nil {
		t.Fatal(err)
	}
	if !s.finishAttempt(a, "completed", "") {
		t.Fatal("settlement")
	}
	select {
	case <-run.settled:
	default:
		t.Fatal("settlement did not wake reader")
	}
	b, err := c.Claim(ctx, k, "message")
	if err != nil {
		t.Fatal(err)
	}
	release, _ := s.runs.registerStream(k.User, k.Session, &activeRun{id: b.ID})
	defer release()
	for _, cursor := range []int{2, 260, 261} {
		r := httptest.NewRequest("GET", "/run-stream?bootId="+s.bootID+"&runId="+a.ID, nil)
		w := httptest.NewRecorder()
		s.readRunStream(w, r, k.User, k.Session, uint64(cursor), true)
		body := w.Body.String()
		if cursor > 260 {
			if !strings.Contains(body, "event: reset") || strings.Contains(body, "event: done") {
				t.Fatal(body)
			}
			continue
		}
		if !strings.HasPrefix(body, "event: session") || strings.Count(body, "event: event\n") != 260-cursor || strings.Count(body, "event: input_committed") != 1 || strings.LastIndex(body, "event: event") > strings.Index(body, "event: input_committed") || strings.Index(body, "event: done") < strings.Index(body, "event: input_committed") || strings.Contains(body, "event: reset") {
			t.Fatalf("bad replay from %d: %.500s", cursor, body)
		}
	}
}

func TestSessionRunStreamClosing(t *testing.T) {
	ctx := t.Context()
	db, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "stream.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "")
	s, _ := testServer(t, func(cfg *Config) { cfg.SessionRuns = c; cfg.EnableSessionRuns = true })
	k := s.runKey("owner", "session")
	a, err := c.Claim(ctx, k, "legacy")
	if err != nil {
		t.Fatal(err)
	}
	if err = c.Start(ctx, a); err != nil {
		t.Fatal(err)
	}
	run := &activeRun{id: a.ID}
	unregister, emit := s.runs.registerStream(k.User, k.Session, run)
	server := httptest.NewServer(s)
	defer server.Close()
	client := server.Client()
	client.Timeout = 4 * time.Second
	req, err := http.NewRequestWithContext(ctx, "GET", server.URL+"/api/chat/sessions/session/run-stream?bootId="+s.bootID+"&runId="+a.ID, nil)
	if err != nil {
		t.Fatal(err)
	}
	setTestIdentity(req, k.User)
	resp, err := client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	var frames []string
	scanner := bufio.NewScanner(resp.Body)
	closed, finished := false, false
	for scanner.Scan() {
		frame, ok := strings.CutPrefix(scanner.Text(), "event: ")
		if !ok {
			continue
		}
		if frame == "cursor" {
			if !closed {
				emit(EventView{ID: "tail"})
				unregister()
				closed = true
			} else if !finished {
				finished = true
				if !s.finishAttempt(a, "error", "timeout") {
					t.Fatal("finish")
				}
			}
			continue
		}
		frames = append(frames, frame)
	}
	if scanner.Err() != nil || strings.Join(frames, ",") != "session,event,error" {
		t.Fatal(scanner.Err(), frames)
	}
}

func TestSessionRunRecentBound(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		var registry runRegistry
		for i := range 33 {
			closeRun, _ := registry.registerStream("u", "s", &activeRun{id: fmt.Sprint(i)})
			closeRun()
			time.Sleep(time.Millisecond)
		}
		registry.mu.Lock()
		retained := len(registry.recent) == 32 && registry.recent["0"] == nil && registry.recent["32"].closed
		registry.mu.Unlock()
		if !retained {
			t.Fatal("incorrect retention")
		}
		time.Sleep(5 * time.Second)
		synctest.Wait()
		registry.mu.Lock()
		defer registry.mu.Unlock()
		if len(registry.recent) != 0 {
			t.Fatal("recent buffer retained beyond TTL")
		}
	})
}

func TestExpiredEditPublishesRunChange(t *testing.T) {
	ctx := t.Context()
	db, e := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "runs.db"))
	if e != nil {
		t.Fatal(e)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "")
	hub := NewEventHub()
	defer hub.Close()
	s, _ := testServer(t, func(cfg *Config) { cfg.SessionRuns = c; cfg.EnableSessionRuns = true; cfg.Events = hub })
	k := s.runKey("owner", "s")
	r, e := c.Submit(ctx, k, sessionrun.Submission{Command: sessionrun.Command{ID: "submit", Namespace: "client", Authority: "local", Issued: time.Now().UnixMilli()}, Origin: "client", Payload: json.RawMessage(`{"message":"pending"}`)})
	if e != nil {
		t.Fatal(e)
	}
	stop, e := s.StartSessionRuns(ctx)
	if e != nil {
		t.Fatal(e)
	}
	defer stop()
	_, events := hub.subscribeWithScope(ScopeRemoteClient, k.User)
	_, e = c.Act(ctx, k, sessionrun.Command{ID: "edit", Namespace: "client", Authority: "local", Issued: time.Now().UnixMilli(), Action: "begin_edit", Item: r.Item, Version: 1})
	if e != nil {
		t.Fatal(e)
	}
	if _, e = db.DB().Exec("UPDATE tuka_run_items SET expiry=1 WHERE item=?", r.Item); e != nil {
		t.Fatal(e)
	}
	select {
	case evt := <-events:
		if evt.Type != "session_run_changed" || evt.Payload["sessionId"] != k.Session {
			t.Fatal(evt)
		}
		sn, e := c.Snapshot(ctx, k)
		if e != nil || sn.Pause != "edit_expired" || evt.Payload["revision"] != sn.Revision {
			t.Fatal(sn, evt, e)
		}
	case <-time.After(8 * time.Second):
		t.Fatal("no edit expiry notification")
	}
}
