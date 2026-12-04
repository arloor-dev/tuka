package api

import (
	"context"
	"github.com/arloor/tuka/daemon/internal/controlrun"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestControlRunAPIRequiresOwnerAndCleanupBeforeResume(t *testing.T) {
	registry := controlrun.New()
	server, _ := testServer(t, func(cfg *Config) { cfg.ControlRuns = registry })
	lease, err := registry.Begin(context.Background(), "test-user", "s", "browser_agent", "Edge")
	if err != nil {
		t.Fatal(err)
	}
	id := registry.Snapshot("test-user").Runs[0].ID
	for _, tc := range []struct {
		user, path string
		want       int
	}{{"other", "/api/chat/control-runs/" + id + "/takeover", 404}, {"test-user", "/api/chat/control-runs/" + id + "/takeover", 200}, {"test-user", "/api/chat/control-runs/resume", 409}} {
		request := httptest.NewRequest(http.MethodPost, tc.path, nil)
		setTestIdentity(request, tc.user)
		rec := httptest.NewRecorder()
		server.ServeHTTP(rec, request)
		if rec.Code != tc.want {
			t.Fatalf("%s: %d %s", tc.path, rec.Code, rec.Body.String())
		}
	}
	lease.Finish(context.Canceled)
	request := httptest.NewRequest(http.MethodGet, "/api/chat/control-runs", nil)
	setTestIdentity(request, "test-user")
	rec := httptest.NewRecorder()
	server.ServeHTTP(rec, request)
	if rec.Code != 200 || !strings.Contains(rec.Body.String(), "handed_over") {
		t.Fatal(rec.Body.String())
	}
}
