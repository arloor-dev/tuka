package api

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"iter"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

// The parent kills the process after a real user INSERT, a simulated external
// effect or the terminal transaction. No daemon-side test hook is involved.
func TestSessionRunCrashMatrix(t *testing.T) {
	if path := os.Getenv("TUKA_FIXTURE_WAL"); path != "" {
		stage := os.Getenv("TUKA_FIXTURE_EDGE")
		db, e := runtime.NewPersistentServices(t.Context(), path)
		if e != nil {
			t.Fatal(e)
		}
		if _, e = db.DB().Exec(`CREATE TABLE effects(n INTEGER)`); e != nil {
			t.Fatal(e)
		}
		barrier := func(edge string) {
			if edge == stage {
				fmt.Println("reached:" + edge)
				<-t.Context().Done()
			}
		}
		a, e := agent.New(agent.Config{Name: "fixture", Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				barrier("user")
				if _, err := db.DB().Exec(`INSERT INTO effects VALUES(1)`); err != nil {
					t.Fatal(err)
				}
				barrier("effect")
				ev := session.NewEvent(ctx, ctx.InvocationID())
				ev.Author = "fixture"
				ev.Content = genai.NewContentFromText("ok", "model")
				ev.TurnComplete = true
				yield(ev, nil)
			}
		}})
		if e != nil {
			t.Fatal(e)
		}
		c := sessionrun.New(db.DB(), db.ReadDB(), "")
		s := serverWithAgent(t, a, db.Sessions, func(cfg *Config) { cfg.SessionRuns = c; cfg.EnableSessionRuns = true })
		k := fixtureSubmission(t, s, "owner", "once", RunInput{Message: "hello"})
		fixtureExecute(t, s, k)
		barrier("terminal")
		return
	}
	for _, edge := range []string{"user", "effect", "terminal"} {
		t.Run(edge, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
			defer cancel()
			path := filepath.Join(t.TempDir(), "wal.db")
			cmd := exec.CommandContext(ctx, os.Args[0], "-test.run=^TestSessionRunCrashMatrix$")
			cmd.Env = append(os.Environ(), "TUKA_FIXTURE_WAL="+path, "TUKA_FIXTURE_EDGE="+edge)
			out, e := cmd.StdoutPipe()
			if e != nil {
				t.Fatal(e)
			}
			if e = cmd.Start(); e != nil {
				t.Fatal(e)
			}
			sc := bufio.NewScanner(out)
			hit := false
			for sc.Scan() {
				if sc.Text() == "reached:"+edge {
					hit = true
					break
				}
			}
			_ = cmd.Process.Kill()
			err := cmd.Wait()
			if !hit || err == nil {
				t.Fatal("child did not reach "+edge, err)
			}
			db, e := runtime.NewPersistentServices(ctx, path)
			if e != nil {
				t.Fatal(e)
			}
			defer db.Close()
			c := sessionrun.New(db.DB(), db.ReadDB(), "newboot")
			for range 2 {
				if e = c.Recover(ctx); e != nil {
					t.Fatal(e)
				}
				var users, effects, indices int
				if e = db.DB().QueryRow(`SELECT (SELECT count(*) FROM events WHERE author='user'),(SELECT count(*) FROM effects),(SELECT count(*) FROM tuka_run_items WHERE event!='')`).Scan(&users, &effects, &indices); e != nil || users != 1 || indices != 1 || edge == "user" && effects != 0 || edge != "user" && effects != 1 {
					t.Fatal(e, users, effects, indices)
				}
				r, e := c.Lookup(ctx, sessionrun.Key{App: "tuka", User: "owner"}, "client", "once")
				if e != nil || edge == "terminal" && r.State != "completed" || edge != "terminal" && r.State != "needs_review" {
					t.Fatal(e, r)
				}
				if keys, e := c.Ready(ctx); e != nil || len(keys) != 0 {
					t.Fatal(e, keys)
				}
			}
		})
	}
}

func TestSessionRunStaleLeaseAndMissingMedia(t *testing.T) {
	ctx := t.Context()
	root := t.TempDir()
	db, e := runtime.NewPersistentServices(ctx, filepath.Join(root, "wal.db"))
	if e != nil {
		t.Fatal(e)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "")
	m, e := localmedia.New(ctx, filepath.Join(root, "media"), db.DB())
	if e != nil {
		t.Fatal(e)
	}
	obj, e := m.Save(ctx, []byte("hello"), "text/plain", "file")
	if e != nil {
		t.Fatal(e)
	}
	fake, e := agent.New(agent.Config{Name: "fixture", Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
		t.Fatal("missing input or revoked lease ran")
		return nil
	}})
	if e != nil {
		t.Fatal(e)
	}
	s := serverWithAgent(t, fake, db.Sessions, func(cfg *Config) { cfg.Media = m; cfg.SessionRuns = c; cfg.EnableSessionRuns = true })
	now := time.Now().UnixMilli()
	body := fmt.Sprintf(`{"issuedAt":%d,"operationId":"media","message":"test","historyEpoch":0,"files":[{"url":%q,"mimeType":"text/plain"}]}`, now, obj.URI)
	req := httptest.NewRequest("POST", "/api/chat/submissions", strings.NewReader(body))
	setTestIdentity(req, "owner")
	w := httptest.NewRecorder()
	s.ServeHTTP(w, req)
	var rec sessionrun.Receipt
	if w.Code != 202 || json.Unmarshal(w.Body.Bytes(), &rec) != nil {
		t.Fatal(w.Code, w.Body.String())
	}
	if e = os.Remove(filepath.Join(m.Root(), "blobs", obj.ID[:2], obj.ID)); e != nil {
		t.Fatal(e)
	}
	k := s.runKey("owner", rec.Session)
	for _, status := range []int{202, 409} {
		retry := body
		if status == 409 {
			retry = strings.Replace(body, `"test"`, `"changed"`, 1)
		}
		req = httptest.NewRequest("POST", "/api/chat/submissions", strings.NewReader(retry))
		setTestIdentity(req, "owner")
		w = httptest.NewRecorder()
		s.ServeHTTP(w, req)
		if w.Code != status || status == 202 && !strings.Contains(w.Body.String(), rec.Item) {
			t.Fatal("replay after media removal", w.Code)
		}
	}
	fixtureExecute(t, s, k)
	snap, e := c.Snapshot(ctx, k)
	if e != nil || len(snap.Queue) != 1 || snap.Queue[0].Error != "media_missing" {
		t.Fatal(e, snap)
	}
	k.Session = ""
	r, e := c.Submit(ctx, k, sessionrun.Submission{Command: sessionrun.Command{Namespace: "client", Authority: "remote:expired", ID: "expired", Issued: now}, Payload: json.RawMessage(`{"message":"test"}`), Origin: "client", New: true})
	if e != nil {
		t.Fatal(e)
	}
	k.Session = r.Session
	fixtureExecute(t, s, k)
	snap, e = c.Snapshot(ctx, k)
	if e != nil || len(snap.Queue) != 1 || snap.Queue[0].Error != "lease_expired" {
		t.Fatal(e, snap)
	}
}

func TestSessionRunRollbackAndVersionedDelete(t *testing.T) {
	ctx := t.Context()
	db, e := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "wal.db"))
	if e != nil {
		t.Fatal(e)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "")
	s, _ := testServer(t, func(cfg *Config) {
		cfg.SessionRuns = c
		cfg.EnableSessionRuns = true
		cfg.SessionLookup = db.Catalog
		cfg.SessionCatalog = db.Catalog
	})
	s.cfg.Sessions = db.Sessions
	k := s.runKey("owner", "parent")
	created, e := db.Sessions.Create(ctx, &session.CreateRequest{AppName: k.App, UserID: k.User, SessionID: k.Session})
	if e != nil {
		t.Fatal(e)
	}
	appendDialogueTurn(t, ctx, db.Sessions, created.Session, "first", "second")
	stored, e := s.storedSession(ctx, k.User, k.Session)
	if e != nil {
		t.Fatal(e)
	}
	event := ""
	for ev := range stored.Events().All() {
		if ev.Author == "user" {
			event = ev.ID
			break
		}
	}
	if event == "" {
		t.Fatal("missing user event")
	}
	do := func(method, path, body string, status int) string {
		t.Helper()
		req := httptest.NewRequest(method, "/api/chat/sessions/"+path, strings.NewReader(body))
		setTestIdentity(req, k.User)
		w := httptest.NewRecorder()
		s.ServeHTTP(w, req)
		if w.Code != status {
			t.Fatal(path, w.Code, w.Body.String())
		}
		return w.Body.String()
	}
	now := time.Now().UnixMilli()
	fork := fmt.Sprintf(`{"operationId":"fork","issuedAt":%d,"historyEpoch":0}`, now)
	var child string
	for range 2 {
		var out struct{ SideChat SideChatListItem }
		if e = json.Unmarshal([]byte(do("POST", "parent/side-chats", fork, 200)), &out); e != nil || child != "" && out.SideChat.ID != child {
			t.Fatal(e)
		}
		child = out.SideChat.ID
	}
	do("POST", child+"/side-chats", "{}", 400)
	fixtureSubmission(t, s, "owner", "child", RunInput{SessionID: child, Message: "side"})
	do("DELETE", "parent", "", 409)
	do("DELETE", child, "", 409)
	side, e := c.Snapshot(ctx, s.runKey("owner", child))
	if e != nil || len(side.Queue) != 1 {
		t.Fatal(e, side)
	}
	del := fmt.Sprintf("%s?operationId=erase&issuedAt=%d&historyEpoch=0&expectedRevision=%d", child, now, side.Revision)
	for range 2 {
		do(http.MethodDelete, del, "", 204)
	}
	fixtureSubmission(t, s, "owner", "later", RunInput{SessionID: k.Session, Message: "later"})
	do("POST", "parent/rollback", fmt.Sprintf(`{"eventId":%q}`, event), 409)
	snap, e := c.Snapshot(ctx, k)
	if e != nil || len(snap.Queue) != 1 {
		t.Fatal(e, snap)
	}
	rb := fmt.Sprintf(`{"eventId":%q,"operationId":"rb","issuedAt":%d,"historyEpoch":0,"expectedRevision":%d}`, event, now, snap.Revision)
	for range 2 {
		do("POST", "parent/rollback", rb, 200)
	}
	snap, e = c.Snapshot(ctx, k)
	if e != nil || snap.Epoch != 1 || len(snap.Queue) != 0 {
		t.Fatal(e, snap)
	}
}

func TestSessionRunStaleRemoteAndDowngrade(t *testing.T) {
	ctx := t.Context()
	db, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "fixture.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "")
	hub := NewEventHub()
	defer hub.Close()
	_, foreign := hub.subscribeWithScope(ScopeRemoteClient, "other")
	fake, err := agent.New(agent.Config{Name: "fixture", Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
		t.Fatal("revoked input executed")
		return nil
	}})
	if err != nil {
		t.Fatal(err)
	}
	s := serverWithAgent(t, fake, db.Sessions, func(cfg *Config) {
		cfg.DefaultUserID = "owner"
		cfg.SessionRuns = c
		cfg.EnableSessionRuns = true
		cfg.Events = hub
	})
	s.SetRemoteRuntime(testInternalAPIKey, nil)
	call := func(user, method, path, body string, status int) string {
		t.Helper()
		req := httptest.NewRequest(method, "/api/chat/"+path, strings.NewReader(body))
		setTestIdentity(req, user)
		w := httptest.NewRecorder()
		s.RemoteHandler().ServeHTTP(w, req)
		if w.Code != status {
			t.Fatalf("%s status=%d want=%d", path, w.Code, status)
		}
		return w.Body.String()
	}
	now := time.Now().UnixMilli()
	body := fmt.Sprintf(`{"operationId":"remote","issuedAt":%d,"historyEpoch":0,"message":"fixture"}`, now)
	var r sessionrun.Receipt
	raw := call("owner", "POST", "submissions", body, 202)
	if json.Unmarshal([]byte(raw), &r) != nil || r.State != "preparing" || !strings.Contains(raw, `"sessionReady":false`) {
		t.Fatal("preparing")
	}
	call("other", "GET", "operations/remote", "", 403)
	local := fixtureSubmission(t, s, "owner", "local", RunInput{Message: "local"})
	snap, err := c.Snapshot(ctx, local)
	if err != nil {
		t.Fatal(err)
	}
	call("owner", "POST", "sessions/"+local.Session+"/queue-actions", fmt.Sprintf(`{"action":"begin_edit","operationId":"edit","itemId":%q,"itemVersion":1,"historyEpoch":0,"issuedAt":%d}`, snap.Queue[0].ID, now), 403)
	select {
	case <-foreign:
		t.Fatal("foreign invalidation")
	default:
	}
	s.SetRemoteRuntime("", nil)
	call("owner", "GET", "operations/remote", "", 401)
	k := s.runKey("owner", r.Session)
	fixtureExecute(t, s, k)
	snap, err = c.Snapshot(ctx, k)
	if err != nil || len(snap.Queue) != 1 || snap.Queue[0].Error != "lease_expired" {
		t.Fatal("revocation did not block", err)
	}
	s.SetRemoteRuntime(testInternalAPIKey, nil)
	item := snap.Queue[0]
	old := item.Authority
	cmd := sessionrun.Command{ID: "take-over-local", Issued: now, Action: "take_over", Item: item.ID, Version: item.Version, Authority: "local", Namespace: "client"}
	if _, err = c.Act(ctx, k, cmd); err != sessionrun.Conflict("forbidden") {
		t.Fatal("local takeover", err)
	}
	call("owner", "POST", "sessions/"+k.Session+"/queue-actions", fmt.Sprintf(`{"action":"take_over","operationId":"new-lease","itemId":%q,"itemVersion":%d,"historyEpoch":0,"issuedAt":%d}`, item.ID, item.Version, now), 200)
	snap, err = c.Snapshot(ctx, k)
	if err != nil || len(snap.Queue) != 1 || snap.Queue[0].State != "queued" || !strings.HasPrefix(snap.Queue[0].Authority, "remote:") || snap.Queue[0].Authority == old || snap.Pause == "" {
		t.Fatal("takeover must keep the queue paused under a new restricted lease", err)
	}
	s.cfg.EnableSessionRuns = false
	closeRuns, err := s.StartSessionRuns(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer closeRuns()
	if !strings.Contains(call("owner", "GET", "capabilities", "", 200), `"sessionRunsV1":false`) {
		t.Fatal("still advertised")
	}
	call("owner", "POST", "submissions", body, 503)
	call("owner", "GET", "operations/remote", "", 200)
	if _, err = c.Claim(ctx, local, "legacy"); err != sessionrun.Conflict("session_busy") {
		t.Fatal("legacy bypass", err)
	}
	if !strings.Contains(call("owner", "GET", "sessions/"+local.Session+"/run-state", "", 200), `"pauseReason":"restart"`) {
		t.Fatal("downgrade lost FIFO")
	}
}

func TestSessionRunQueueRestartBeforeCreate(t *testing.T) {
	ctx := t.Context()
	db, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "fixture.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "")
	s, _ := testServer(t, func(cfg *Config) {
		cfg.SessionRuns = c
		cfg.EnableSessionRuns = true
		cfg.SessionLookup = db.Catalog
		cfg.SessionCatalog = db.Catalog
	})
	s.cfg.Sessions = db.Sessions
	k := fixtureSubmission(t, s, "owner", "once", RunInput{Message: strings.Repeat("字", 110)})
	for range 2 {
		if err := c.Recover(ctx); err != nil {
			t.Fatal(err)
		}
	}
	request := func(user, method, path, body string) string {
		t.Helper()
		r := httptest.NewRequest(method, "/api/chat/"+path, strings.NewReader(body))
		setTestIdentity(r, user)
		w := httptest.NewRecorder()
		s.ServeHTTP(w, r)
		if w.Code != 200 {
			t.Fatalf("%s: %d %s", path, w.Code, w.Body.String())
		}
		return w.Body.String()
	}
	list := func(user string) []sessionrun.Snapshot {
		t.Helper()
		var snaps []sessionrun.Snapshot
		if err := json.Unmarshal([]byte(request(user, "GET", "pending-sessions", "")), &snaps); err != nil {
			t.Fatal(err)
		}
		return snaps
	}
	if len(list("other")) != 0 {
		t.Fatal("cross-user pending sessions")
	}
	pending := list(k.User)
	if len(pending) != 1 || pending[0].Session != k.Session || pending[0].Pause != "restart" || len(pending[0].Queue) != 1 || strings.Count(string(pending[0].Queue[0].Payload), "字") != 100 {
		t.Fatal(pending)
	}
	if _, err := c.Claim(ctx, k, "message"); err == nil {
		t.Fatal("discovery unpaused submission")
	}
	request(k.User, "POST", "sessions/"+k.Session+"/queue-actions", fmt.Sprintf(`{"action":"resume","operationId":"resume","issuedAt":%d,"historyEpoch":0,"expectedRevision":%d}`, time.Now().UnixMilli(), pending[0].Revision))
	if len(list(k.User)) != 0 {
		t.Fatal("resumed session still listed")
	}
	a, err := c.Claim(ctx, k, "message")
	if err != nil || !a.Item.New || a.Item.ID != pending[0].Queue[0].ID {
		t.Fatal(a, err)
	}
}
