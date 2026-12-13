package api

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/usermemory"
	"google.golang.org/adk/v2/session"
)

type spyIdleCompactionController struct {
	calls     int
	enabled   bool
	idleAfter time.Duration
	minTokens int
}

func (s *spyIdleCompactionController) Apply(enabled bool, idleAfter time.Duration, minTokens int) {
	s.calls++
	s.enabled = enabled
	s.idleAfter = idleAfter
	s.minTokens = minTokens
}

func TestUpdateSettingsAppliesIdleCompactionLiveWithoutRestart(t *testing.T) {
	dir := t.TempDir()
	store, err := localsettings.New(t.Context(), dir, filepath.Join(dir, "config.json"), nil)
	if err != nil {
		t.Fatal(err)
	}
	spy := &spyIdleCompactionController{}
	const apiKey = "0123456789abcdef0123456789abcdef"
	srv, err := NewServer(Config{
		AppName:        "tuka",
		Sessions:       session.InMemoryService(),
		InternalAPIKey: apiKey,
		DefaultUserID:  "local",
		WorkspaceDir:   dir,
		Settings:       store,
		IdleCompaction: spy,
	})
	if err != nil {
		t.Fatal(err)
	}

	body := []byte(`{"context":{"idleCompactionEnabled":true,"idleCompactionMinutes":15,"idleCompactionMinTokens":40000}}`)
	req := httptest.NewRequest(http.MethodPut, "/api/chat/settings", bytes.NewReader(body))
	req.Header.Set("Authorization", "Bearer "+apiKey)
	req.Header.Set("Content-Type", "application/json")
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)

	if rec.Code != http.StatusOK {
		t.Fatalf("status = %d, body = %s", rec.Code, rec.Body.String())
	}
	var resp struct {
		RestartRequired bool                     `json:"restartRequired"`
		Settings        localsettings.PublicView `json:"settings"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &resp); err != nil {
		t.Fatal(err)
	}
	if resp.RestartRequired {
		t.Fatal("idle compaction settings update must not require restart")
	}
	if !resp.Settings.Context.IdleCompactionEnabled ||
		resp.Settings.Context.IdleCompactionMinutes != 15 ||
		resp.Settings.Context.IdleCompactionMinTokens != 40_000 {
		t.Fatalf("unexpected settings response: %+v", resp.Settings.Context)
	}
	if spy.calls != 1 || !spy.enabled || spy.idleAfter != 15*time.Minute || spy.minTokens != 40_000 {
		t.Fatalf("controller Apply not invoked as expected: %+v", spy)
	}
}

func TestUpdateSettingsAppliesMemoryIdleDelayLive(t *testing.T) {
	dir := t.TempDir()
	store, err := localsettings.New(t.Context(), dir, filepath.Join(dir, "config.json"), nil)
	if err != nil {
		t.Fatal(err)
	}
	sessions := session.InMemoryService()
	memory, err := usermemory.New(usermemory.Config{
		Directory: filepath.Join(dir, "memory"), AppName: "tuka", AgentName: "fixture",
		Sessions: sessions, Model: &titleFixtureModel{}, IdleAfter: 120 * time.Second,
	})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = memory.Close() }()
	apiKey := strings.Repeat("x", 32)
	srv, err := NewServer(Config{
		AppName: "tuka", Sessions: sessions, Memories: memory, InternalAPIKey: apiKey,
		DefaultUserID: "local", WorkspaceDir: dir, Settings: store,
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		payload string
		seconds int
		restart bool
	}{
		{`{"memory":{"enabled":true,"model":""}}`, 120, true},
		{`{"memory":{"idleSeconds":42}}`, 42, false},
		{`{"memory":{"idleSeconds":2}}`, 15, false},
	} {
		req := httptest.NewRequest(http.MethodPut, "/api/chat/settings", bytes.NewBufferString(tc.payload))
		req.Header.Set("Authorization", "Bearer "+apiKey)
		req.Header.Set("Content-Type", "application/json")
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK {
			t.Fatalf("response status=%d body=%s", rec.Code, rec.Body.String())
		}
		var resp struct {
			RestartRequired bool                     `json:"restartRequired"`
			Settings        localsettings.PublicView `json:"settings"`
		}
		if err := json.Unmarshal(rec.Body.Bytes(), &resp); err != nil {
			t.Fatal(err)
		}
		if resp.RestartRequired != tc.restart || resp.Settings.Memory.IdleSeconds != tc.seconds ||
			memory.IdleAfter() != time.Duration(tc.seconds)*time.Second {
			t.Fatalf("%s: update=%+v running delay=%v", tc.payload, resp.Settings.Memory, memory.IdleAfter())
		}
	}
}

func TestUpdateSettingsValidatesDefaultBeforeSaving(t *testing.T) {
	srv, local, _, _ := newTestPhase1Server(t, false)
	srv.cfg.Runtimes = map[string]ModelRuntime{"deepseek": {}}
	for _, tc := range []struct {
		body         string
		status       int
		defaultModel string
	}{
		{`{"defaultModel":"openai","context":{"idleCompactionMinutes":45}}`, http.StatusBadRequest, ""},
		{`{"defaultModel":"openai","workspaceDir":"/unused-test-workspace"}`, http.StatusBadRequest, ""},
		{`{"defaultModel":"openai","openai":{}}`, http.StatusBadRequest, ""},
		{`{"defaultModel":"deepseek"}`, http.StatusOK, "deepseek"},
		{`{"defaultModel":"deepseek","context":{"idleCompactionEnabled":true}}`, http.StatusOK, "deepseek"},
		{`{"defaultModel":"openai","openai":{"apiKey":"fixture"}}`, http.StatusOK, "openai"},
	} {
		req := httptest.NewRequest(http.MethodPut, "/api/chat/settings", strings.NewReader(tc.body))
		req.Header.Set("Authorization", "Bearer "+local)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != tc.status {
			t.Fatalf("%s: status=%d, body=%s", tc.body, rec.Code, rec.Body)
		}
		if tc.status == http.StatusBadRequest && !strings.Contains(rec.Body.String(), "不支持的默认模型") {
			t.Fatalf("unexpected error: %s", rec.Body)
		}
		cfg, err := srv.cfg.Settings.Load(t.Context())
		if err != nil || cfg.DefaultModel != tc.defaultModel || cfg.Context.IdleCompactionMinutes != 0 || cfg.WorkspaceDir != "" {
			t.Fatalf("unexpected persisted settings: default=%q context=%+v workspace=%q err=%v", cfg.DefaultModel, cfg.Context, cfg.WorkspaceDir, err)
		}
	}
}
