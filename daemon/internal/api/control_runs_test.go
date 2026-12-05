package api

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/arloor/tuka/daemon/internal/controlrun"
)

func TestControlRunsReportsOwnRunsAndBridgeStatus(t *testing.T) {
	registry := controlrun.New()
	server, _ := testServer(t, func(cfg *Config) {
		cfg.ControlRuns = registry
		cfg.BrowserBridgeConnected = func() bool { return true }
	})
	lease, err := registry.Begin(context.Background(), "test-user", "s", "browser_agent", "Edge")
	if err != nil {
		t.Fatal(err)
	}
	registry.HandoverBrowser()
	lease.Finish(nil)
	id := registry.Snapshot("test-user").Runs[0].ID
	for _, path := range []string{"/api/chat/control-runs/" + id + "/takeover", "/api/chat/control-runs/resume"} {
		request := httptest.NewRequest(http.MethodPost, path, nil)
		setTestIdentity(request, "test-user")
		rec := httptest.NewRecorder()
		server.ServeHTTP(rec, request)
		if rec.Code != http.StatusNotFound && rec.Code != http.StatusMethodNotAllowed {
			t.Fatalf("removed route %s: %d %s", path, rec.Code, rec.Body.String())
		}
	}
	for _, user := range []string{"test-user", "other"} {
		request := httptest.NewRequest(http.MethodGet, "/api/chat/control-runs", nil)
		setTestIdentity(request, user)
		rec := httptest.NewRecorder()
		server.ServeHTTP(rec, request)
		var snapshot struct {
			controlrun.Snapshot
			BrowserBridgeConnected bool `json:"browserBridgeConnected"`
		}
		if rec.Code != http.StatusOK || json.Unmarshal(rec.Body.Bytes(), &snapshot) != nil || !snapshot.BrowserBridgeConnected {
			t.Fatal(rec.Code, rec.Body.String())
		}
		if user == "test-user" && (len(snapshot.Runs) != 1 || snapshot.Runs[0].ID != id || snapshot.Runs[0].Status != "handed_over") {
			t.Fatal(snapshot)
		}
		if user == "other" && len(snapshot.Runs) != 0 {
			t.Fatal("another user's runs are visible", snapshot)
		}
	}
}
