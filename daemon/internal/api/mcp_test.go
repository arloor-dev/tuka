package api

import (
	"context"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/mcpclient"
)

func TestMCPManagementScope(t *testing.T) {
	srv, key, _, _ := newTestPhase1Server(t, false)
	srv.cfg.MCP = mcpclient.New(filepath.Join(t.TempDir(), "data"))
	defer srv.cfg.MCP.Close(context.Background())
	remoteKey := strings.Repeat("b", 64)
	srv.SetRemoteRuntime(remoteKey, nil)
	for _, tc := range []struct {
		name             string
		remote, headless bool
		auth, user       string
		status           int
	}{
		{"local", false, false, "Bearer " + key, "", 200},
		{"local-other", false, false, "Bearer " + key, "someone", 403},
		{"local-delegated", false, false, "Bearer " + key, "local", 403},
		{"headless", false, true, "Bearer " + key, "", 403},
		{"remote", true, false, "Bearer " + remoteKey, "", 403},
		{"remote-admin", true, false, "Tuka-Instance " + remoteKey, "", 403},
		{"remote-delegated", true, false, "Bearer " + remoteKey, "local", 403},
	} {
		t.Run(tc.name, func(t *testing.T) {
			srv.cfg.Headless = tc.headless
			var handler http.Handler = srv
			if tc.remote {
				handler = srv.RemoteHandler()
			}
			for _, path := range []string{"capabilities", "mcp/servers", "mcp/servers/import"} {
				method := "GET"
				if path == "mcp/servers/import" {
					method = "POST"
				}
				r := httptest.NewRequest(method, "/api/chat/"+path, strings.NewReader(`{"mcpServers":{"one":{"command":"test","args":["hidden"],"env":{"SAMPLE":"hidden"},"enabled":true}}}`))
				r.Header.Set("Authorization", tc.auth)
				if tc.user != "" {
					r.Header.Set(defaultUserHeader, tc.user)
				}
				w := httptest.NewRecorder()
				handler.ServeHTTP(w, r)
				raw := w.Body.String()
				if path == "capabilities" {
					if w.Code != 200 || strings.Contains(raw, `"manageMcp":true`) != (tc.status == 200) || strings.Contains(raw, `"mcpTools":true`) != (tc.user == "" && !tc.headless) {
						t.Fatal(raw)
					}
				} else if w.Code != tc.status || strings.Contains(raw, "hidden") || strings.Contains(raw, `"enabled":true`) {
					t.Fatal(w.Code, raw)
				}
			}
		})
	}

	srv.cfg.Headless = false
	rows, err := srv.cfg.MCP.List()
	if err != nil || len(rows) != 1 {
		t.Fatal(rows, err)
	}
	// ServeMux routes HEAD via GET. A path segment must never turn it into a write.
	r := httptest.NewRequest("HEAD", "/api/chat/mcp/servers/one/delete", nil)
	r.Header.Set("Authorization", "Bearer "+key)
	r.Header.Set("If-Match", rows[0].Revision)
	w := httptest.NewRecorder()
	srv.ServeHTTP(w, r)
	rows, err = srv.cfg.MCP.List()
	if w.Code != 404 || err != nil || len(rows) != 1 {
		t.Fatal(w.Code, rows, err)
	}
}
