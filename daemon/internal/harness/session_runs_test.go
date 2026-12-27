package harness

import (
	"context"
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestSessionRunBootstrapCapabilities(t *testing.T) {
	for _, tc := range []struct {
		name, flag string
		enabled    bool
	}{{"default", "", true}, {"disabled", "0", false}, {"enabled", "1", true}} {
		t.Run(tc.name, func(t *testing.T) {
			root := t.TempDir()
			t.Setenv("HOME", root)
			t.Setenv("TUKA_SESSION_RUNS_V1", tc.flag)
			cfg := Config{
				AppName: "test", Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
				DataDir: filepath.Join(root, "data"), ConfigPath: filepath.Join(root, "data", "config.json"),
				Isolation: IsolationConfig{DatabasePath: filepath.Join(root, "data", "test.db"), WorkspaceDir: filepath.Join(root, "workspace")},
				HTTP:      HTTPConfig{InternalAPIKey: strings.Repeat("t", 40), DefaultUserID: "local"},
			}
			app, err := Bootstrap(t.Context(), cfg)
			if err != nil {
				t.Fatal(err)
			}
			defer app.Close(nil)
			req := httptest.NewRequest(http.MethodGet, "/api/chat/capabilities", nil)
			req.Header.Set("Authorization", "Bearer "+cfg.HTTP.InternalAPIKey)
			w := httptest.NewRecorder()
			app.Handler.ServeHTTP(w, req)
			var caps struct{ Features map[string]bool }
			if err := json.Unmarshal(w.Body.Bytes(), &caps); err != nil || w.Code != http.StatusOK {
				t.Fatalf("capabilities: HTTP %d, decode %v", w.Code, err)
			}
			if enabled, ok := caps.Features["sessionRunsV1"]; !ok || enabled != tc.enabled || !caps.Features["sideChatsV1"] || (app.scheduler.Runs != nil) != tc.enabled {
				t.Fatalf("capabilities and scheduler must agree: enabled=%v, features=%v", tc.enabled, caps.Features)
			}
		})
	}
}

// The owner is the process, not a local mutex. Exercise the OS lock used in Run.
func TestSessionRunDispatcherLock(t *testing.T) {
	path := os.Getenv("TUKA_LOCK_FIXTURE")
	child := path != ""
	if !child {
		path = filepath.Join(t.TempDir(), "test.runner.lock")
	}
	file, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0600)
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	err = lockQuestionDispatcher(file)
	if child {
		if (err == nil) != (os.Getenv("TUKA_LOCK_AVAILABLE") == "yes") {
			t.Fatal("unexpected ownership", err)
		}
		return
	}
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
	defer cancel()
	for _, want := range []string{"no", "yes"} {
		if want == "yes" {
			if err = file.Close(); err != nil {
				t.Fatal(err)
			}
		}
		cmd := exec.CommandContext(ctx, os.Args[0], "-test.run=^TestSessionRunDispatcherLock$")
		cmd.Env = append(os.Environ(), "TUKA_LOCK_FIXTURE="+path, "TUKA_LOCK_AVAILABLE="+want)
		if data, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("available=%s: %v: %s", want, err, data)
		}
	}
}
