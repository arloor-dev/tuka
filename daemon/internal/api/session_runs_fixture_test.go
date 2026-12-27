package api

import (
	"bufio"
	"encoding/json"
	"fmt"
	"iter"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestSessionRunQueueClients(t *testing.T) {
	ctx := t.Context()
	db, e := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "wal.db"))
	if e != nil {
		t.Fatal(e)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "")
	calls := make(chan struct{}, 5)
	step := make(chan struct{})
	fake, e := agent.New(agent.Config{Name: "fixture", Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
		return func(yield func(*session.Event, error) bool) {
			calls <- struct{}{}
			select {
			case <-ctx.Done():
				return
			case <-step:
			}
			ev := session.NewEvent(ctx, ctx.InvocationID())
			ev.Author = "fixture"
			ev.Content = genai.NewContentFromText("done", "model")
			ev.TurnComplete = true
			yield(ev, nil)
		}
	}})
	if e != nil {
		t.Fatal(e)
	}
	s := serverWithAgent(t, fake, db.Sessions, func(cfg *Config) { cfg.EnableSessionRuns = true; cfg.SessionRuns = c })
	closeRuns, e := s.StartSessionRuns(ctx)
	if e != nil {
		t.Fatal(e)
	}
	defer closeRuns()
	req := func(user, m, path, body string, status int) string {
		t.Helper()
		r := httptest.NewRequest(m, "/api/chat/"+path, strings.NewReader(body))
		setTestIdentity(r, user)
		w := httptest.NewRecorder()
		s.ServeHTTP(w, r)
		if w.Code != status {
			t.Fatalf("%s %d %s", path, w.Code, w.Body.String())
		}
		return w.Body.String()
	}
	now := time.Now().UnixMilli()
	a := fmt.Sprintf(`{"operationId":"one","issuedAt":%d,"historyEpoch":0,"message":"A"}`, now)
	var reply sessionrun.Receipt
	if e = json.Unmarshal([]byte(req("owner", "POST", "submissions", a, 202)), &reply); e != nil {
		t.Fatal(e)
	}
	sid := reply.Session
	path := "sessions/" + sid
	wait := func() {
		t.Helper()
		select {
		case <-calls:
		case <-time.After(4 * time.Second):
			t.Fatalf("no runner %s", req("owner", "GET", path+"/run-state", "", 200))
		}
	}
	wait()
	req("owner", "POST", "submissions", a, 202)
	req("other", "GET", path+"/run-state", "", 404)
	req("owner", "POST", "submissions", fmt.Sprintf(`{"operationId":"two","issuedAt":%d,"sessionId":%q,"message":"B","historyEpoch":0}`, now, sid), 202)
	sn, e := c.Snapshot(ctx, s.runKey("owner", sid))
	if e != nil || sn.Active == nil || len(sn.Queue) != 1 {
		t.Fatal(sn, e)
	}
	req("owner", "POST", "run_sse", fmt.Sprintf(`{"sessionId":%q,"message":"legacy"}`, sid), 409)
	if !strings.Contains(req("owner", "GET", path+"/run_events?runId=old&bootId="+s.bootID, "", 200), `"resetRequired":true`) {
		t.Fatal("stale cursor")
	}
	first := sn.Active.ID
	// Real HTTP, including cancellation of the GET's request context. The
	// second subscription must be able to reconstruct the same input evidence.
	srv := httptest.NewServer(s)
	defer srv.Close()
	client := srv.Client()
	client.Timeout = 4 * time.Second
	for range 2 {
		r, err := http.NewRequestWithContext(ctx, "GET", srv.URL+"/api/chat/"+path+"/run-stream?runId="+first+"&bootId="+s.bootID, nil)
		if err != nil {
			t.Fatal(err)
		}
		setTestIdentity(r, "owner")
		resp, err := client.Do(r)
		if err != nil {
			t.Fatal(err)
		}
		scan := bufio.NewScanner(resp.Body)
		var frames []string
		for scan.Scan() {
			if event, ok := strings.CutPrefix(scan.Text(), "event: "); ok {
				frames = append(frames, event)
				if len(frames) == 2 {
					break
				}
			}
		}
		resp.Body.Close()
		if strings.Join(frames, ",") != "session,input_committed" {
			t.Fatalf("stream status %d frames %v err %v", resp.StatusCode, frames, scan.Err())
		}
	}
	if latest, err := c.Snapshot(ctx, s.runKey("owner", sid)); err != nil || latest.Revision != sn.Revision {
		t.Fatalf("replaying stream changed revision %d -> %d: %v", sn.Revision, latest.Revision, err)
	}
	tag := ""
	for _, want := range []int{200, 304} {
		r := httptest.NewRequest("GET", "/api/chat/"+path+"/run-state", nil)
		setTestIdentity(r, "owner")
		r.Header.Set("If-None-Match", tag)
		w := httptest.NewRecorder()
		s.ServeHTTP(w, r)
		tag = w.Header().Get("ETag")
		if w.Code != want || tag == "" || want == 304 && w.Body.Len() != 0 {
			t.Fatalf("conditional state: %d", w.Code)
		}
	}
	if !strings.Contains(req("owner", "GET", path+"/run_events?runId="+first+"&bootId=previous", "", 200), `"resetRequired":true`) {
		t.Fatal("boot fence")
	}
	req("owner", "DELETE", path, "", 409)
	req("owner", "POST", "submissions", strings.Replace(a, `"A"`, `"changed"`, 1), 409)
	step <- struct{}{}
	wait()
	req("owner", "POST", path+"/cancel", fmt.Sprintf(`{"operationId":"late","issuedAt":%d,"historyEpoch":0,"targetRunId":%q}`, now, first), 409)
	if !strings.Contains(req("owner", "GET", path+"/run_events?runId="+first+"&bootId="+s.bootID, "", 200), `"resetRequired":true`) {
		t.Fatal("old run reused zero cursor")
	}
	step <- struct{}{}
	deadline := time.Now().Add(4 * time.Second)
	for {
		sn, e = c.Snapshot(ctx, s.runKey("owner", sid))
		if e != nil || time.Now().After(deadline) {
			t.Fatal(sn, e)
		}
		if sn.Active == nil {
			break
		}
	}
	var n int
	e = db.DB().QueryRow(`SELECT count(*) FROM tuka_run_items WHERE state='completed' AND event!=''`).Scan(&n)
	if e != nil || n != 2 || len(calls) != 0 {
		t.Fatal(n, e, sn)
	}
	t.Run("Q04_empty_stop_does_not_park_future_turns", func(t *testing.T) {
		send := func(op string) {
			req("owner", "POST", "submissions", fmt.Sprintf(`{"operationId":%q,"issuedAt":%d,"historyEpoch":0,"sessionId":%q,"message":%q}`, op, now, sid, op), 202)
		}
		send("stopped")
		wait()
		active, err := c.Snapshot(ctx, s.runKey("owner", sid))
		if err != nil || active.Active == nil || len(active.Queue) != 0 {
			t.Fatal(active, err)
		}
		stop := fmt.Sprintf(`{"operationId":"stop","issuedAt":%d,"historyEpoch":0,"targetRunId":%q}`, now, active.Active.ID)
		req("owner", "POST", path+"/cancel", stop, 200)
		send("next")
		wait()
		req("owner", "POST", path+"/cancel", stop, 200)
		send("follow")
		step <- struct{}{}
		wait()
		step <- struct{}{}
		deadline := time.Now().Add(4 * time.Second)
		for {
			last, err := c.Snapshot(ctx, s.runKey("owner", sid))
			if err != nil || last.Pause != "" || time.Now().After(deadline) {
				t.Fatal(last, err)
			}
			if last.Active == nil {
				break
			}
		}
		if err := db.DB().QueryRow(`SELECT count(*) FROM tuka_run_items WHERE state='completed' AND event!=''`).Scan(&n); err != nil || n != 4 || len(calls) != 0 {
			t.Fatal(n, err)
		}
	})
}

// Drive the same command, claim and executor as the dispatcher without a timing
// dependency on worker wakeups. This lets tests inspect every durable boundary.
func fixtureSubmission(t *testing.T, s *Server, user, op string, in RunInput) sessionrun.Key {
	t.Helper()
	raw, e := json.Marshal(in)
	if e != nil {
		t.Fatal(e)
	}
	cmd := sessionrun.Command{ID: op, Issued: time.Now().UnixMilli(), Namespace: "client", Authority: "local"}
	k := s.runKey(user, in.SessionID)
	r, e := s.cfg.SessionRuns.Submit(t.Context(), k, sessionrun.Submission{Command: cmd, Payload: raw, Origin: "client", New: k.Session == ""})
	if e != nil {
		t.Fatal(e)
	}
	k.Session = r.Session
	return k
}
func fixtureExecute(t *testing.T, s *Server, k sessionrun.Key) sessionrun.Attempt {
	t.Helper()
	a, e := s.cfg.SessionRuns.Claim(t.Context(), k, "message")
	if e != nil {
		t.Fatal(e)
	}
	s.executeItem(t.Context(), a)
	return a
}

func TestSessionRunQueueAdmission(t *testing.T) {
	a := newRunAdmission(1, 1)
	now := time.Now()
	for range 20 {
		release, _, ok := a.tryAcquire(now)
		if !ok {
			t.Fatal("lost reservation")
		}
		if _, _, ok = a.tryAcquire(now); ok {
			t.Fatal("concurrency limit")
		}
		release()
		a.refund(now)
	}
	release, _, ok := a.tryAcquire(now)
	if !ok {
		t.Fatal("busy probes consumed starts")
	}
	release()
	if _, retry, ok := a.tryAcquire(now); ok || retry != time.Minute {
		t.Fatal(retry, ok)
	}
	release, _, ok = a.tryAcquire(now.Add(time.Minute))
	if !ok {
		t.Fatal("window did not expire")
	}
	release()
}
