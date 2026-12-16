package api

import (
	"context"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestRollbackEndpointOwnershipBusyAndReplay(t *testing.T) {
	ctx := context.Background()
	services, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()
	server, _ := testServer(t, func(c *Config) { c.Sessions = services.Sessions; c.SessionLookup = services.Catalog })
	created, err := services.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuke", UserID: "owner", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	e := session.NewEvent(ctx, "turn")
	e.Author = "user"
	e.Content = genai.NewContentFromText("edit me", genai.RoleUser)
	if err := services.Sessions.AppendEvent(ctx, created.Session, e); err != nil {
		t.Fatal(err)
	}
	server.runs.setLastError("owner", "chat", classifyError(context.DeadlineExceeded))
	for _, tc := range []struct {
		user, body string
		busy       bool
		status     int
	}{
		{"stranger", `{"eventId":"` + e.ID + `"}`, false, 404},
		{"owner", `{}`, false, 400},
		{"owner", `{"eventId":"missing"}`, false, 400},
		{"owner", `{"eventId":"` + e.ID + `"}`, true, 409},
		{"owner", `{"eventId":"` + e.ID + `"}`, false, 200},
	} {
		var release func()
		if tc.busy {
			release, _ = server.turns.tryAcquire(tc.user, "chat")
		}
		r := httptest.NewRequest("POST", "/api/chat/sessions/chat/rollback", strings.NewReader(tc.body))
		ctx, cancel := context.WithTimeout(r.Context(), 200*time.Millisecond)
		r = r.WithContext(ctx)
		setTestIdentity(r, tc.user)
		w := httptest.NewRecorder()
		server.ServeHTTP(w, r)
		cancel()
		if release != nil {
			release()
		}
		if w.Code != tc.status {
			t.Fatalf("want %d got %d: %s", tc.status, w.Code, w.Body.String())
		}
		if tc.status == 200 && !strings.Contains(w.Body.String(), `"events":[]`) {
			t.Fatalf("not truncated: %s", w.Body.String())
		}
		if (server.runs.lastError("owner", "chat") == nil) != (tc.status == 200) {
			t.Fatalf("only successful rollback should clear the last error (status=%d)", tc.status)
		}
	}
}

// Cancellation alone is insufficient: even a slow tool's cleanup must finish
// before the response reports truncation and permits another invocation.
func TestRollbackCancelsActiveRunAndWaitsForCleanup(t *testing.T) {
	ctx := context.Background()
	services, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()
	_, err = services.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuke", UserID: "owner", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	started, stopped, cleanup := make(chan struct{}), make(chan struct{}), make(chan struct{})
	defer close(cleanup)
	done := make(chan struct{})
	fake := blockingAgent(t, "slow_agent", started, make(chan struct{}), func(yield func(*session.Event, error) bool, ctx agent.InvocationContext) {
		close(stopped)
		<-cleanup
		yield(nil, ctx.Err())
	})
	server := serverWithAgent(t, fake, services.Sessions)
	server.cfg.SessionLookup = services.Catalog
	req := httptest.NewRequest("POST", "/api/chat/run_sse", strings.NewReader(`{"sessionId":"chat","message":"question"}`))
	setTestIdentity(req, "owner")
	go func() { defer close(done); server.ServeHTTP(httptest.NewRecorder(), req) }()
	select {
	case <-started:
	case <-time.After(3 * time.Second):
		t.Fatal("run did not start")
	}
	stored, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuke", UserID: "owner", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	eventID := stored.Session.Events().At(0).ID
	for _, user := range []string{"stranger", "owner"} {
		bad := httptest.NewRequest("POST", "/api/chat/sessions/chat/rollback", strings.NewReader(`{"eventId":"missing"}`))
		setTestIdentity(bad, user)
		w := httptest.NewRecorder()
		server.ServeHTTP(w, bad)
		if w.Code != 400 && w.Code != 404 {
			t.Fatalf("bad target status %d", w.Code)
		}
		select {
		case <-stopped:
			t.Fatal("invalid request cancelled run")
		default:
		}
	}
	rollback := httptest.NewRequest("POST", "/api/chat/sessions/chat/rollback", strings.NewReader(`{"eventId":"`+eventID+`"}`))
	setTestIdentity(rollback, "owner")
	w := httptest.NewRecorder()
	rolledBack := make(chan struct{})
	go func() { defer close(rolledBack); server.ServeHTTP(w, rollback) }()
	select {
	case <-stopped:
	case <-time.After(3 * time.Second):
		t.Fatal("run was not cancelled")
	}
	select {
	case <-rolledBack:
		t.Fatal("rollback raced tool cleanup")
	default:
	}
	// While cleanup is pending, history and the session turn lock still exist.
	stored, err = services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuke", UserID: "owner", SessionID: "chat"})
	if err != nil || stored.Session.Events().Len() == 0 {
		t.Fatalf("history removed before cleanup: %v", err)
	}
	cleanup <- struct{}{}
	select {
	case <-rolledBack:
	case <-time.After(3 * time.Second):
		t.Fatal("rollback did not finish")
	}
	<-done
	if w.Code != 200 || !strings.Contains(w.Body.String(), `"events":[]`) || !strings.Contains(w.Body.String(), `"running":false`) {
		t.Fatalf("rollback response: %d %s", w.Code, w.Body.String())
	}
	stored, err = services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuke", UserID: "owner", SessionID: "chat"})
	if err != nil || stored.Session.Events().Len() != 0 {
		t.Fatalf("history survived: %v", err)
	}
}
