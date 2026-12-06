package harness

import (
	"context"
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
)

func TestHeadlessBootstrapRestoresPersistedDefaultModelAcrossRestart(t *testing.T) {
	ctx := context.Background()
	root := t.TempDir()
	dataDir := filepath.Join(root, "data")
	wsDir := filepath.Join(root, "workspace")
	dbPath := filepath.Join(dataDir, "sessions", "tuka.db")
	token := strings.Repeat("t", 64)

	makeConfig := func() Config {
		return Config{
			AppName:    "tuka",
			AgentName:  "tuka_general_agent",
			Logger:     slog.New(slog.NewTextHandler(io.Discard, nil)),
			DataDir:    dataDir,
			ConfigPath: filepath.Join(dataDir, "config.json"),
			Headless:   true,
			Isolation: IsolationConfig{
				DatabasePath:   dbPath,
				WorkspaceDir:   wsDir,
				MediaDir:       filepath.Join(dataDir, "media"),
				EnableLandlock: false,
			},
			Models: []ModelConfig{
				{ID: ProviderDeepSeek, Provider: ProviderDeepSeek, Model: "deepseek-chat", APIKey: "ds-test-key"},
				{ID: ProviderGrok, Provider: ProviderGrok, Model: "grok-4", APIKey: "grok-test-key"},
			},
			HTTP: HTTPConfig{
				Addr:           "127.0.0.1:0",
				InternalAPIKey: token,
				DefaultUserID:  "local",
				// Simulate k3s env TUKA_DEFAULT_MODEL=deepseek on every startup.
				DefaultModel: ProviderDeepSeek,
			},
		}
	}

	// First startup: default model starts as deepseek, then client updates it to grok.
	app1, err := Bootstrap(ctx, makeConfig())
	if err != nil {
		t.Fatalf("Bootstrap 1: %v", err)
	}
	if app1.DefaultModel != ProviderDeepSeek {
		t.Fatalf("initial DefaultModel = %q, want deepseek", app1.DefaultModel)
	}
	putReq := httptest.NewRequest(http.MethodPut, "/api/chat/settings", strings.NewReader(`{"defaultModel":"grok"}`))
	putReq.Header.Set("Authorization", "Bearer "+token)
	putRec := httptest.NewRecorder()
	app1.Handler.ServeHTTP(putRec, putReq)
	if putRec.Code != http.StatusOK {
		t.Fatalf("PUT /api/chat/settings status=%d body=%s", putRec.Code, putRec.Body.String())
	}
	app1.Close(ctx)

	// Second startup with the exact same static env default (deepseek): must restore grok from SQLite.
	app2, err := Bootstrap(ctx, makeConfig())
	if err != nil {
		t.Fatalf("Bootstrap 2: %v", err)
	}
	defer app2.Close(ctx)
	if app2.DefaultModel != ProviderGrok {
		t.Fatalf("restarted app.DefaultModel = %q, want grok", app2.DefaultModel)
	}

	getReq := httptest.NewRequest(http.MethodGet, "/api/chat/models", nil)
	getReq.Header.Set("Authorization", "Bearer "+token)
	getRec := httptest.NewRecorder()
	app2.Handler.ServeHTTP(getRec, getReq)
	if getRec.Code != http.StatusOK {
		t.Fatalf("GET /api/chat/models status=%d body=%s", getRec.Code, getRec.Body.String())
	}
	var modelsResp struct {
		DefaultModel string `json:"defaultModel"`
	}
	if err := json.Unmarshal(getRec.Body.Bytes(), &modelsResp); err != nil {
		t.Fatal(err)
	}
	if modelsResp.DefaultModel != ProviderGrok {
		t.Fatalf("restarted GET /api/chat/models defaultModel = %q, want grok", modelsResp.DefaultModel)
	}
}
