package api

import (
	"net/http/httptest"
	"strings"
	"testing"

	"google.golang.org/adk/v2/session"
)

func TestRunSSEModeValidationAndRemovedWorkModeRoute(t *testing.T) {
	svc := session.InMemoryService()
	server, _ := testServer(t, func(cfg *Config) { cfg.Sessions = svc })
	if _, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "tuke", UserID: "owner", SessionID: "task"}); err != nil {
		t.Fatal(err)
	}

	// PATCH /work-mode endpoint is removed.
	req := httptest.NewRequest("PATCH", "/api/chat/sessions/task/work-mode", strings.NewReader(`{"mode":"plan"}`))
	setTestIdentity(req, "owner")
	rec := httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	if rec.Code != 404 && rec.Code != 405 {
		t.Fatalf("expected removed work-mode route to return 404/405, got %d %s", rec.Code, rec.Body.String())
	}

	// Invalid mode on run_sse is rejected with 400.
	req = httptest.NewRequest("POST", "/api/chat/run_sse", strings.NewReader(`{"sessionId":"task","message":"hello","mode":"bogus"}`))
	setTestIdentity(req, "owner")
	rec = httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	if rec.Code != 400 {
		t.Fatalf("expected 400 for invalid mode, got %d %s", rec.Code, rec.Body.String())
	}
}
