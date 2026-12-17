package main

import (
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/harness"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
)

type settingsFixture struct {
	t   *testing.T
	app *harness.App
	dir string
}

func newSettingsFixture(t *testing.T) *settingsFixture {
	t.Helper()
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	dir := filepath.Join(home, "data")
	if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{WorkspaceDir: filepath.Join(home, "workspace")}); err != nil {
		t.Fatal(err)
	}
	return &settingsFixture{t: t, dir: dir}
}

func (f *settingsFixture) start(env map[string]string, transport http.RoundTripper) {
	t := f.t
	t.Helper()
	cfg, _, err := loadConfig(launchOptions{DataDir: f.dir, Token: strings.Repeat("t", 40)}, func(k string) string { return env[k] }, slog.New(slog.NewTextHandler(io.Discard, nil)))
	if err != nil {
		t.Fatal(err)
	}
	cfg.Tools.BrowserAgent, cfg.Tools.ComputerAgent = false, false
	cfg.Tools.SkillsDir = ""
	cfg.Isolation.EnableLandlock = false
	if transport != nil {
		cfg.HTTPClient = &http.Client{Transport: transport}
	}
	app, err := harness.Bootstrap(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	f.app = app
	t.Cleanup(func() { app.Close(nil) })
}

func (f *settingsFixture) request(method, path, body string) *httptest.ResponseRecorder {
	r := httptest.NewRequest(method, "/api/chat/"+path, strings.NewReader(body))
	r.Header.Set("Authorization", "Bearer "+strings.Repeat("t", 40))
	w := httptest.NewRecorder()
	f.app.Handler.ServeHTTP(w, r)
	return w
}

func (f *settingsFixture) save(body string, restart bool) {
	f.t.Helper()
	w := f.request("PUT", "settings", body)
	var v struct {
		Restart *bool `json:"restartRequired"`
	}
	if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &v) != nil || v.Restart == nil || *v.Restart != restart {
		f.t.Fatalf("save: HTTP %d, expected restart=%v", w.Code, restart)
	}
}

func (f *settingsFixture) models(wantDefault string, want ...string) {
	f.t.Helper()
	w := f.request("GET", "models", "")
	var v struct {
		DefaultModel string
		Models       []struct {
			Name      string
			ChatModel struct{ ID, ThinkingLevel, CatalogProvider string }
		}
	}
	if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &v) != nil || v.DefaultModel != wantDefault || len(v.Models) != len(want) {
		f.t.Fatalf("unexpected live models: %s", w.Body.String())
	}
	for _, item := range want {
		if !strings.Contains(w.Body.String(), item) {
			f.t.Fatalf("missing %q in %s", item, w.Body.String())
		}
	}
}

func TestLiveSettingsLifecycle(t *testing.T) {
	f := newSettingsFixture(t)
	f.start(nil, nil)
	f.models("")
	f.save(`{"openai":{"apiKey":"fixture","model":"gpt-a","baseUrl":"https://initial.test/v1"},"defaultModel":"openai"}`, false)
	f.models("openai", "gpt-a")
	if w := f.request("PUT", "settings/model-choice", `{"provider":"openai","thinkingLevel":"low"}`); w.Code != 200 {
		t.Fatalf("choice: HTTP %d", w.Code)
	}
	f.models("openai", `"thinkingLevel":"low"`)
	for _, patch := range []string{`{"openai":{"baseUrl":"not-a-url","model":"gpt-invalid"}}`, fmt.Sprintf(`{"workspaceDir":%q,"openai":{"model":"gpt-invalid"}}`, f.dir), `{"openai":{"clearApiKey":true},"defaultModel":"openai"}`} {
		if w := f.request("PUT", "settings", patch); w.Code != 400 {
			t.Fatalf("invalid update returned %d", w.Code)
		}
		f.models("openai", "gpt-a")
	}
	persisted, err := localsettings.LoadFile(filepath.Join(f.dir, "config.json"))
	if err != nil || persisted.OpenAI.Model != "gpt-a" || persisted.OpenAI.BaseURL != "https://initial.test/v1" {
		t.Fatal("rejected config was persisted")
	}
	root := t.TempDir()
	f.save(fmt.Sprintf(`{"workspaceDir":%q,"openai":{"model":"gpt-b","thinkingLevel":"medium"},"memory":{"enabled":true}}`, root), true)
	f.models("openai", "gpt-b")
	f.save(`{"memory":{"enabled":true}}`, false)
	f.app.Close(nil)
	f.start(nil, nil)
	f.models("openai", `"thinkingLevel":"medium"`)
	if w := f.request("GET", "settings", ""); !strings.Contains(w.Body.String(), root) {
		t.Fatal("new workspace did not survive restart")
	}
	f.save(`{"deepseek":{"apiKey":"fixture","webSearchMode":"deepseek_native"},"openai":{"clearApiKey":true}}`, false)
	f.models("deepseek", "deepseek")
	f.save(`{"deepseek":{"clearApiKey":true}}`, false)
	f.models("")
}

func TestLiveSettingsProfilesAndOverrides(t *testing.T) {
	f := newSettingsFixture(t)
	f.start(map[string]string{"OPENAI_API_KEY": "fixture", "OPENAI_MODEL": "gpt-env"}, nil)
	f.save(`{"openai":{"clearApiKey":true,"model":"gpt-file"},"gemini":{"apiKey":"vertex-fixture","model":"gemini-vertex"}}`, false)
	f.models("openai", "gpt-env", "gemini-vertex")
	f.save(`{"googleAiStudio":{"apiKey":"studio-fixture","model":"gemini-studio"},"useGoogleAiStudio":true,"defaultModel":"gemini"}`, false)
	f.models("gemini", "gpt-env", `"catalogProvider":"googleAiStudio"`)
	f.save(`{"useGoogleAiStudio":false}`, false)
	f.models("gemini", "gpt-env", "gemini-vertex")
}

func TestLiveOAuthSwitchAndLogout(t *testing.T) {
	f := newSettingsFixture(t)
	rec := openaioauth.Record{HostID: "test-host", ActiveAccountID: "one", Accounts: []openaioauth.AccountRecord{{ID: "one", ClientID: "fixture", AccessToken: "fixture", GrantedScopes: []string{openaioauth.ScopeDirectPlanUsage}}}}
	if err := openaioauth.SaveRecord(openaioauth.DefaultStorePath(f.dir), rec); err != nil {
		t.Fatal(err)
	}
	f.start(nil, nil)
	f.save(`{"openai":{"apiKey":"fixture","model":"gpt-key","baseUrl":"https://proxy.test/v1"}}`, false)
	f.models("openai", "gpt-key")
	w := f.request("POST", "auth/openai/switch", `{"accountId":"one"}`)
	if w.Code != 200 || !strings.Contains(w.Body.String(), `"restartRequired":false`) {
		t.Fatalf("switch: HTTP %d", w.Code)
	}
	f.models("openai", `"catalogProvider":"openaiOAuth"`)
	w = f.request("POST", "auth/openai/logout", `{}`)
	if w.Code != 200 || !strings.Contains(w.Body.String(), `"restartRequired":false`) {
		t.Fatalf("logout: HTTP %d", w.Code)
	}
	f.models("")
	f.save(`{"openai":{"authMode":"api_key"}}`, false)
	f.models("openai", "gpt-key")
}

type liveTransport func(*http.Request) (*http.Response, error)

func (f liveTransport) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

func TestLiveSettingsInFlight(t *testing.T) {
	f := newSettingsFixture(t)
	started, release := make(chan struct{}), make(chan struct{})
	unblock := sync.OnceFunc(func() { close(release) })
	var first sync.Once
	f.start(nil, liveTransport(func(r *http.Request) (*http.Response, error) {
		w := httptest.NewRecorder()
		if strings.HasSuffix(r.URL.Path, "/models") {
			_, _ = io.WriteString(w, `{"data":[{"id":"gpt-old"},{"id":"gpt-new"}]}`)
		} else if strings.HasSuffix(r.URL.Path, "/responses") {
			var input struct{ Model string }
			if err := json.NewDecoder(r.Body).Decode(&input); err != nil {
				return nil, err
			}
			id := strings.TrimSuffix(r.URL.Host, ".test")
			if input.Model != "gpt-"+id || r.Header.Get("Authorization") != "Bearer fixture-"+id {
				t.Error("model and credentials from different generations")
			}
			if id == "old" {
				first.Do(func() { close(started) })
				select {
				case <-release:
				case <-r.Context().Done():
					return nil, r.Context().Err()
				}
			}
			w.Header().Set("Content-Type", "text/event-stream")
			fmt.Fprintf(w, "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"item\",\"delta\":\"reply-%s\"}\n\n", id)
			fmt.Fprintf(w, `event: response.completed
data: {"type":"response.completed","response":{"id":"resp","model":%q,"status":"completed","output":[{"type":"message","id":"item","role":"assistant","status":"completed","content":[{"type":"output_text","text":"reply-%s"}]}]}}

`, input.Model, id)
		} else {
			return nil, fmt.Errorf("unhandled path %q", r.URL.Path)
		}
		resp := w.Result()
		resp.Request = r
		return resp, nil
	}))
	defer unblock()
	f.save(`{"openai":{"model":"gpt-old","apiKey":"fixture-old","baseUrl":"https://old.test/v1"}}`, false)
	old := make(chan *httptest.ResponseRecorder, 1)
	go func() { old <- f.request("POST", "run_sse", `{"message":"first"}`) }()
	select {
	case <-started:
	case w := <-old:
		t.Fatalf("first turn returned early: %d", w.Code)
	case <-time.After(10 * time.Second):
		t.Fatal("first turn did not reach backend")
	}
	f.save(`{"openai":{"model":"gpt-new","apiKey":"fixture-new","baseUrl":"https://new.test/v1"},"context":{"cacheSafeForkEnabled":false,"triggerRatio":0.8,"eventRetentionSize":3}}`, false)
	w := f.request("POST", "run_sse", `{"message":"second"}`)
	unblock()
	if w.Code != 200 || !strings.Contains(w.Body.String(), "reply-new") {
		t.Errorf("new turn failed: %d", w.Code)
	}
	select {
	case w = <-old:
		if w.Code != 200 || !strings.Contains(w.Body.String(), "reply-old") {
			t.Errorf("old turn failed: %d", w.Code)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("old turn did not complete")
	}
}
