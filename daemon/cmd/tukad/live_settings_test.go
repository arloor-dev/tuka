package main

import (
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/harness"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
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
	f.save(`{"openai":{"model":"gpt-new","apiKey":"fixture-new","baseUrl":"https://new.test/v1"},"context":{"triggerRatio":0.8}}`, false)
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

func TestLiveResponsesConnections(t *testing.T) {
	f := newSettingsFixture(t)
	endpoint := func(key, level string) string {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			auth := r.Header.Get("Authorization")
			if auth != "Bearer fixture-"+key && !(key == "a" && auth == "Bearer fixture-rotated") {
				t.Error("connection credential crossed endpoints")
				w.WriteHeader(401)
				return
			}
			switch r.URL.Path {
			case "/v1/models":
				effort := level
				if auth == "Bearer fixture-rotated" {
					effort = "max"
				}
				fmt.Fprintf(w, `{"data":[
					{"id":"org/X:free","asi_request_policy":{"reasoning_efforts":[%[1]q],"default_reasoning_effort":%[1]q}},
					{"id":"alternate","reasoning":{"supported_efforts":["minimal"]}},
					{"id":"plain"}
				]}`, effort)
			case "/v1/responses":
				if key != "a" {
					t.Error("unexpected inference on second connection")
				}
				w.Header().Set("Content-Type", "text/event-stream")
				fmt.Fprint(w, `event: response.completed
data: {"type":"response.completed","response":{"id":"resp","model":"org/X:free","status":"completed","output":[{"type":"message","id":"item","role":"assistant","status":"completed","content":[{"type":"output_text","text":"reply-a"}]}]}}

`)
			default:
				t.Errorf("unexpected path %q", r.URL.Path)
				w.WriteHeader(404)
			}
		}))
		t.Cleanup(srv.Close)
		return srv.URL + "/v1"
	}
	aURL, bURL := endpoint("a", "high"), endpoint("b", "low")
	f.start(nil, nil)
	checkCatalog := func(body, effort string) {
		t.Helper()
		for _, field := range []string{"asi_request_policy", "reasoning_efforts", "default_reasoning_effort", "reasoning", "supported_efforts"} {
			if strings.Contains(body, `"`+field+`"`) {
				t.Fatalf("upstream field %s leaked into the client catalog", field)
			}
		}
		if !strings.Contains(body, `"thinkingLevels":["`+effort+`"]`) ||
			!strings.Contains(body, `"advertisedDefaultThinking":"`+effort+`"`) ||
			!strings.Contains(body, `"thinkingLevels":["minimal"]`) {
			t.Fatal("mixed catalog capabilities were not normalized")
		}
	}
	draft := f.request("POST", "settings/models", fmt.Sprintf(`{"provider":"third-party-responses","apiKey":"fixture-a","baseUrl":%q}`, aURL))
	if draft.Code != 200 {
		t.Fatalf("draft %d", draft.Code)
	}
	checkCatalog(draft.Body.String(), "high")
	if files, _ := filepath.Glob(filepath.Join(f.dir, "model-catalogs", "responses-*.json")); len(files) != 0 {
		t.Fatal("draft cached on disk")
	}
	f.save(fmt.Sprintf(`{"thirdPartyResponses":{"create":[{"name":"Alpha","model":"org/X:free","baseUrl":%q,"apiKey":"fixture-a"},{"name":"Beta","model":"org/X:free","baseUrl":%q,"apiKey":"fixture-b"}]}}`, aURL, bURL), false)
	var v struct{ Settings localsettings.PublicView }
	w := f.request("GET", "settings", "")
	if json.Unmarshal(w.Body.Bytes(), &v) != nil || len(v.Settings.ThirdPartyResponses) != 2 || strings.Contains(w.Body.String(), "fixture-") {
		t.Fatal("invalid management view")
	}
	a, b := v.Settings.ThirdPartyResponses[0].ID, v.Settings.ThirdPartyResponses[1].ID
	f.models(a, `"displayName":"Alpha"`, `"displayName":"Beta"`)
	for id, effort := range map[string]string{a: "high", b: "low"} {
		w = f.request("GET", "model-catalog?provider="+id, "")
		if w.Code != 200 {
			t.Fatalf("wrong catalog %d", w.Code)
		}
		checkCatalog(w.Body.String(), effort)
	}
	if w = f.request("PUT", "settings", fmt.Sprintf(`{"thirdPartyResponses":{"update":[{"id":%q,"thinkingLevel":"low"}]}}`, a)); w.Code != 400 {
		t.Fatalf("invalid admin effort: %d", w.Code)
	}
	if w = f.request("POST", "run_sse", fmt.Sprintf(`{"message":"invalid","model":%q,"chatModel":{"id":"missing","thinkingLevel":"auto"}}`, a)); w.Code != 400 {
		t.Fatalf("invalid chat choice: %d", w.Code)
	}
	for _, body := range []string{fmt.Sprintf(`{"provider":%q,"thinkingLevel":"low"}`, a), fmt.Sprintf(`{"provider":%q,"model":"missing"}`, b)} {
		if w = f.request("PUT", "settings/model-choice", body); w.Code != 400 {
			t.Fatalf("invalid choice %d", w.Code)
		}
	}
	if w = f.request("PUT", "settings/model-choice", fmt.Sprintf(`{"provider":%q,"thinkingLevel":"high","defaultProvider":%q}`, a, a)); w.Code != 200 {
		t.Fatalf("choice %d", w.Code)
	}
	f.save(fmt.Sprintf(`{"thirdPartyResponses":{"update":[{"id":%q,"name":"Renamed"}]}}`, a), false)
	f.app.Close(nil)
	f.start(nil, nil)
	f.models(a, `"thinkingLevel":"high"`, `"displayName":"Renamed"`)
	w = f.request("GET", "models", "")
	if strings.Contains(w.Body.String(), "fixture-") || strings.Contains(w.Body.String(), "127.0.0.1") {
		t.Fatal("connection secret or URL in chat view")
	}
	w = f.request("POST", "run_sse", `{"message":"first"}`)
	var session struct{ SessionID string }
	for _, line := range strings.Split(w.Body.String(), "\n") {
		if strings.HasPrefix(line, "data:") && json.Unmarshal([]byte(strings.TrimPrefix(line, "data:")), &session) == nil && session.SessionID != "" {
			break
		}
	}
	if session.SessionID == "" || !strings.Contains(w.Body.String(), "reply-a") {
		t.Fatalf("inference %d, missing session or reply", w.Code)
	}
	f.save(fmt.Sprintf(`{"thirdPartyResponses":{"update":[{"id":%q,"apiKey":"fixture-rotated"}]}}`, a), false)
	if w = f.request("GET", "model-catalog?provider="+a, ""); w.Code != 200 || !strings.Contains(w.Body.String(), `"max"`) {
		t.Fatal("retired key reused")
	}
	f.models(a, `"thinkingLevel":"auto"`, `"displayName":"Beta"`)
	if w = f.request("PUT", "settings", fmt.Sprintf(`{"thirdPartyResponses":{"remove":[%q]}}`, a)); w.Code != 400 {
		t.Fatalf("removed default without replacement: %d", w.Code)
	}
	f.save(fmt.Sprintf(`{"defaultModel":%q,"thirdPartyResponses":{"remove":[%q]}}`, b, a), false)
	f.models(b, "Beta")
	if w = f.request("GET", "sessions/"+session.SessionID, ""); w.Code != 200 {
		t.Fatalf("lost history %d", w.Code)
	}
	w = f.request("POST", "run_sse", fmt.Sprintf(`{"sessionId":%q,"message":"second"}`, session.SessionID))
	if w.Code != 409 || !strings.Contains(w.Body.String(), "model_unavailable") {
		t.Fatalf("deleted binding: %d", w.Code)
	}
	f.save(fmt.Sprintf(`{"thirdPartyResponses":{"update":[{"id":%q,"clearApiKey":true}]}}`, b), false)
	f.models("")
}

func TestLiveResponsesSearchRebind(t *testing.T) {
	f := newSettingsFixture(t)
	var mu sync.Mutex
	var firstTools string
	var rejected, rotated, hosted int
	f.start(nil, liveTransport(func(r *http.Request) (*http.Response, error) {
		mu.Lock()
		defer mu.Unlock()
		w := httptest.NewRecorder()
		auth := r.Header.Get("Authorization")
		var raw []byte
		if r.Body != nil {
			raw, _ = io.ReadAll(r.Body)
		}
		switch r.URL.Host {
		case "search.test":
			if r.URL.Path != "/v1/tools/search" || strings.Contains(string(raw), "private-history") || !strings.Contains(string(raw), "public-query") {
				t.Error("search endpoint or isolation")
			}
			switch auth {
			case "Bearer fixture-old":
				rejected++
				w.WriteHeader(http.StatusUnauthorized)
			case "Bearer fixture-new":
				rotated++
				fmt.Fprint(w, `{"results":[{"url":"https://example.invalid","title":"fixture-result"}]}`)
			default:
				t.Error("wrong search credential")
			}
		case "hosted.test":
			hosted++
			w.WriteHeader(http.StatusUnauthorized)
		case "gateway.test":
			if auth != "Bearer fixture-chat" {
				t.Error("wrong chat credential")
			}
			if r.URL.Path == "/v1/models" {
				fmt.Fprint(w, `{"data":[{"id":"plain"}]}`)
				break
			}
			var input struct{ Tools, Input json.RawMessage }
			if err := json.Unmarshal(raw, &input); err != nil {
				return nil, err
			}
			out := `[{"type":"message","id":"reply","role":"assistant","status":"completed","content":[{"type":"output_text","text":"finished"}]}]`
			if len(input.Tools) > 2 {
				if firstTools == "" {
					firstTools = string(input.Tools)
				}
				if string(input.Tools) != firstTools || !strings.Contains(firstTools, `"web_search"`) {
					t.Error("tool declaration or order changed")
				}
				if !strings.Contains(string(input.Input), `"function_call_output"`) {
					out = `[{"type":"function_call","call_id":"call_search","name":"web_search","arguments":"{\"query\":\"public-query\"}"}]`
				}
			}
			w.Header().Set("Content-Type", "text/event-stream")
			fmt.Fprintf(w, "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp\",\"model\":\"plain\",\"status\":\"completed\",\"output\":%s}}\n\n", out)
		default:
			return nil, fmt.Errorf("unexpected HTTP destination")
		}
		resp := w.Result()
		resp.Request = r
		return resp, nil
	}))
	f.save(`{"deepseek":{"apiKey":"fixture-old","baseUrl":"https://search.test"},"openai":{"apiKey":"fixture-hosted","baseUrl":"https://hosted.test/v1"},"thirdPartyResponses":{"create":[{"name":"chat","model":"plain","baseUrl":"https://gateway.test/v1","apiKey":"fixture-chat"}]}}`, false)
	var v struct{ Settings localsettings.PublicView }
	if err := json.Unmarshal(f.request("GET", "settings", "").Body.Bytes(), &v); err != nil || len(v.Settings.ThirdPartyResponses) != 1 {
		t.Fatal("missing connection")
	}
	id := v.Settings.ThirdPartyResponses[0].ID
	for i, patch := range []string{"", `{"deepseek":{"apiKey":"fixture-new"}}`, `{"webSearch":{"sources":[{"id":"grok","enabled":true},{"id":"openai","enabled":true},{"id":"deepseek_native","enabled":true},{"id":"gemini","enabled":true}]}}`, `{"webSearch":{"sources":[{"id":"grok","enabled":false},{"id":"openai","enabled":false},{"id":"deepseek_native","enabled":false},{"id":"gemini","enabled":false}]}}`} {
		if patch != "" {
			f.save(patch, false)
		}
		w := f.request("POST", "run_sse", fmt.Sprintf(`{"model":%q,"message":"private-history"}`, id))
		mu.Lock()
		counts := [3]int{rejected, rotated, hosted}
		mu.Unlock()
		if want := [...][3]int{{1, 0, 0}, {1, 1, 0}, {1, 1, 1}, {1, 1, 1}}[i]; counts != want || w.Code != 200 || !strings.Contains(w.Body.String(), "finished") {
			t.Fatalf("stage %d: HTTP %d; requests %v want %v", i, w.Code, counts, want)
		}
	}
}

func TestLiveResponsesHostedWebSearch(t *testing.T) {
	f := newSettingsFixture(t)
	var mu sync.Mutex
	var seenTools [][]map[string]any
	f.start(nil, liveTransport(func(r *http.Request) (*http.Response, error) {
		w := httptest.NewRecorder()
		if r.URL.Path == "/v1/models" {
			fmt.Fprint(w, `{"data":[{"id":"kimi-code"}]}`)
			resp := w.Result()
			resp.Request = r
			return resp, nil
		}
		var body struct {
			Tools []map[string]any `json:"tools"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			return nil, err
		}
		if len(body.Tools) > 0 {
			mu.Lock()
			seenTools = append(seenTools, body.Tools)
			mu.Unlock()
		}
		w.Header().Set("Content-Type", "text/event-stream")
		fmt.Fprint(w, "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp\",\"model\":\"kimi-code\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"id\":\"reply\",\"role\":\"assistant\",\"status\":\"completed\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}]}}\n\n")
		resp := w.Result()
		resp.Request = r
		return resp, nil
	}))
	f.save(`{"thirdPartyResponses":{"create":[{"name":"Kimi Code","model":"kimi-code","baseUrl":"https://gateway.test/v1","apiKey":"fixture-kimi","hostedTools":["web_search"]}]}}`, false)
	var v struct{ Settings localsettings.PublicView }
	if err := json.Unmarshal(f.request("GET", "settings", "").Body.Bytes(), &v); err != nil || len(v.Settings.ThirdPartyResponses) != 1 {
		t.Fatal("missing connection")
	}
	id := v.Settings.ThirdPartyResponses[0].ID
	if !slices.Equal(v.Settings.ThirdPartyResponses[0].HostedTools, []tukamodel.HostedToolType{tukamodel.HostedToolWebSearch}) {
		t.Fatalf("hostedTools = %v", v.Settings.ThirdPartyResponses[0].HostedTools)
	}
	if w := f.request("POST", "run_sse", fmt.Sprintf(`{"model":%q,"message":"first"}`, id)); w.Code != 200 {
		t.Fatalf("hosted run HTTP %d: %s", w.Code, w.Body.String())
	}

	// Clearing hostedTools switches back to local web_search function tool.
	f.save(fmt.Sprintf(`{"thirdPartyResponses":{"update":[{"id":%q,"hostedTools":[]}]}}`, id), false)
	if w := f.request("POST", "run_sse", fmt.Sprintf(`{"model":%q,"message":"second"}`, id)); w.Code != 200 {
		t.Fatalf("local run HTTP %d: %s", w.Code, w.Body.String())
	}

	mu.Lock()
	defer mu.Unlock()
	if len(seenTools) != 2 {
		t.Fatalf("captured %d tool lists, want 2", len(seenTools))
	}
	hasHostedWebSearch := func(tools []map[string]any) bool {
		return slices.ContainsFunc(tools, func(tool map[string]any) bool { return tool["type"] == "web_search" })
	}
	hasFunctionWebSearch := func(tools []map[string]any) bool {
		return slices.ContainsFunc(tools, func(tool map[string]any) bool {
			return tool["type"] == "function" && tool["name"] == "web_search"
		})
	}
	if !hasHostedWebSearch(seenTools[0]) || hasFunctionWebSearch(seenTools[0]) {
		t.Fatalf("stage 0 should expose only hosted web_search, got %#v", seenTools[0])
	}
	if hasHostedWebSearch(seenTools[1]) || !hasFunctionWebSearch(seenTools[1]) {
		t.Fatalf("stage 1 should expose only local function web_search, got %#v", seenTools[1])
	}
}

func TestLiveResponsesCustomCatalogURL(t *testing.T) {
	f := newSettingsFixture(t)
	var defaultCatalogHits, customOneHits, customTwoHits, inferenceHits int
	var mu sync.Mutex
	respond := func(r *http.Request, status int, contentType, body string) (*http.Response, error) {
		w := httptest.NewRecorder()
		w.Header().Set("Content-Type", contentType)
		w.WriteHeader(status)
		_, _ = w.WriteString(body)
		resp := w.Result()
		resp.Request = r
		return resp, nil
	}
	f.start(nil, liveTransport(func(r *http.Request) (*http.Response, error) {
		mu.Lock()
		defer mu.Unlock()
		if r.URL.Host == "catalog-two.test" {
			if r.Header.Get("Authorization") != "" {
				return respond(r, 403, "text/plain", "unexpected credential")
			}
		} else if r.Header.Get("Authorization") != "Bearer fixture-plan-key" {
			return respond(r, 401, "application/json", `{"error":{"message":"unauthorized"}}`)
		}
		switch r.URL.String() {
		case "https://plan-gateway.test/api/plan/v3/models":
			defaultCatalogHits++
			return respond(r, 401, "application/json", `{"error":{"message":"Required authenticated query context is missing."}}`)
		case "https://catalog-one.test/plan/models?edition=text":
			customOneHits++
			return respond(r, 200, "application/json", `{"data":[{"id":"kimi-k3.2-flash","context_window":1048576,"reasoning":{"supported_efforts":["low","high"]}}]}`)
		case "https://catalog-two.test/models.json":
			customTwoHits++
			return respond(r, 200, "application/json", `{"data":[{"id":"alternate-model","context_window":131072}]}`)
		case "https://plan-gateway.test/api/plan/v3/responses":
			inferenceHits++
			return respond(r, 200, "text/event-stream", `event: response.completed`+"\n"+`data: {"type":"response.completed","response":{"id":"resp","model":"kimi-k3.2-flash","status":"completed","output":[{"type":"message","id":"m","role":"assistant","status":"completed","content":[{"type":"output_text","text":"ok"}]}]}}`+"\n\n")
		default:
			return nil, fmt.Errorf("unexpected upstream URL %s", r.URL.String())
		}
	}))

	f.save(`{"thirdPartyResponses":{"create":[{"name":"AgentPlan","model":"kimi-k3.2-flash","baseUrl":"https://plan-gateway.test/api/plan/v3","apiKey":"fixture-plan-key","catalogSendKey":true,"catalogUrl":"https://catalog-one.test/plan/models?edition=text"}]}}`, false)
	var v struct {
		Settings localsettings.PublicView
	}
	if w := f.request("GET", "settings", ""); json.Unmarshal(w.Body.Bytes(), &v) != nil || len(v.Settings.ThirdPartyResponses) != 1 {
		t.Fatalf("settings view failed: %s", w.Body.String())
	}
	id := v.Settings.ThirdPartyResponses[0].ID
	if v.Settings.ThirdPartyResponses[0].CatalogURL != "https://catalog-one.test/plan/models?edition=text" {
		t.Fatalf("CatalogURL = %q", v.Settings.ThirdPartyResponses[0].CatalogURL)
	}

	modelIDs := func(w *httptest.ResponseRecorder) []string {
		t.Helper()
		var cat struct {
			Models []struct{ ID string }
		}
		if err := json.Unmarshal(w.Body.Bytes(), &cat); err != nil {
			t.Fatalf("decode catalog %d %s: %v", w.Code, w.Body.String(), err)
		}
		ids := make([]string, 0, len(cat.Models))
		for _, m := range cat.Models {
			ids = append(ids, m.ID)
		}
		return ids
	}
	w := f.request("GET", "model-catalog?provider="+id, "")
	if w.Code != 200 || !slices.Equal(modelIDs(w), []string{"kimi-k3.2-flash"}) || !strings.Contains(w.Body.String(), `"contextWindow":1048576`) {
		t.Fatalf("first custom catalog: HTTP %d %s", w.Code, w.Body.String())
	}
	// Cached snapshot is reused without hitting the failing default /models URL.
	if w = f.request("GET", "model-catalog?provider="+id, ""); w.Code != 200 {
		t.Fatalf("cached custom catalog: HTTP %d %s", w.Code, w.Body.String())
	}
	mu.Lock()
	if defaultCatalogHits != 0 || customOneHits != 1 {
		t.Fatalf("unexpected fetch counts: default=%d customOne=%d", defaultCatalogHits, customOneHits)
	}
	mu.Unlock()

	// Inference still targets BaseURL /responses, never the catalog URL.
	if w = f.request("POST", "run_sse", fmt.Sprintf(`{"model":%q,"message":"hello"}`, id)); w.Code != 200 || !strings.Contains(w.Body.String(), "ok") {
		t.Fatalf("inference failed: HTTP %d %s", w.Code, w.Body.String())
	}
	mu.Lock()
	if inferenceHits != 1 {
		t.Fatalf("inference hits = %d", inferenceHits)
	}
	mu.Unlock()

	// Updating catalogUrl retires the previous catalog identity immediately on live apply.
	f.save(fmt.Sprintf(`{"thirdPartyResponses":{"update":[{"id":%q,"catalogUrl":"https://catalog-two.test/models.json"}]}}`, id), false)
	if w = f.request("GET", "model-catalog?provider="+id, ""); w.Code != 200 || !slices.Equal(modelIDs(w), []string{"alternate-model"}) {
		t.Fatalf("updated custom catalog not isolated: HTTP %d %s", w.Code, w.Body.String())
	}

	// Invalid catalogUrl is rejected without mutating saved settings.
	if w = f.request("PUT", "settings", fmt.Sprintf(`{"thirdPartyResponses":{"update":[{"id":%q,"catalogUrl":"http://plain-http.test/models"}]}}`, id)); w.Code != 400 {
		t.Fatalf("invalid catalogUrl status = %d", w.Code)
	}

	// Clearing catalogUrl falls back to BaseURL /models, which fails with 401 on Plan key.
	f.save(fmt.Sprintf(`{"thirdPartyResponses":{"update":[{"id":%q,"catalogUrl":""}]}}`, id), false)
	if w = f.request("GET", "model-catalog?provider="+id, ""); w.Code != 502 {
		t.Fatalf("cleared catalogUrl should fall back to default /models (401 -> 502), got %d: %s", w.Code, w.Body.String())
	}
	mu.Lock()
	defer mu.Unlock()
	if defaultCatalogHits != 1 || customTwoHits != 1 {
		t.Fatalf("after clear counts: default=%d customTwo=%d", defaultCatalogHits, customTwoHits)
	}
	persisted, err := localsettings.LoadFile(filepath.Join(f.dir, "config.json"))
	if err != nil || persisted.Connection(id).CatalogURL != "" {
		t.Fatalf("catalogUrl was not cleared on disk: %q %v", persisted.Connection(id).CatalogURL, err)
	}
}

func TestLiveCatalogHostedToolMerge(t *testing.T) {
	f := newSettingsFixture(t)
	const catalog = `{"data":[{"id":"missing"},{"id":"empty","hosted_tools":[]},{"id":"other","hosted_tools":[{"type":"file_search","vector_store_ids":["vs1"]}]},{"id":"explicit","hosted_tools":[{"type":"web_search","sources":["doubao"]}]}]}`
	type declaration struct {
		Type, Name   string
		Sources      []string
		VectorStores []string `json:"vector_store_ids"`
	}
	type wire struct {
		Model string
		Tools []declaration
	}
	requests := make(chan wire, 12)
	f.start(nil, liveTransport(func(r *http.Request) (*http.Response, error) {
		w := httptest.NewRecorder()
		switch r.URL.Path {
		case "/catalog":
			fmt.Fprint(w, catalog)
		case "/v1/responses":
			var body wire
			if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
				return nil, err
			}
			if len(body.Tools) > 0 {
				requests <- body
			}
			w.Header().Set("Content-Type", "text/event-stream")
			fmt.Fprintf(w, `data: {"type":"response.completed","response":{"id":"resp","model":%q,"status":"completed","output":[{"type":"message","id":"msg","role":"assistant","status":"completed","content":[{"type":"output_text","text":"ok"}]}]}}`+"\n\n", body.Model)
		default:
			return nil, fmt.Errorf("unexpected upstream path %s", r.URL.Path)
		}
		resp := w.Result()
		resp.Request = r
		return resp, nil
	}))
	f.save(`{"thirdPartyResponses":{"create":[{"name":"Custom","model":"missing","baseUrl":"https://gateway.test/v1","apiKey":"fixture","catalogUrl":"https://catalog.test/catalog"}]}}`, false)
	var view struct{ Settings localsettings.PublicView }
	if json.Unmarshal(f.request("GET", "settings", "").Body.Bytes(), &view) != nil || len(view.Settings.ThirdPartyResponses) != 1 {
		t.Fatal("missing connection")
	}
	id := view.Settings.ThirdPartyResponses[0].ID
	for _, enabled := range []bool{false, true} {
		if enabled {
			f.save(fmt.Sprintf(`{"thirdPartyResponses":{"update":[{"id":%q,"hostedTools":["web_search"]}]}}`, id), false)
		}
		for _, name := range []string{"explicit", "other", "empty", "missing"} {
			w := f.request("POST", "run_sse", fmt.Sprintf(`{"model":%q,"chatModel":{"id":%q,"thinkingLevel":"auto"},"message":"hi"}`, id, name))
			if w.Code != 200 {
				t.Fatalf("%s status %d", name, w.Code)
			}
			var body wire
			select {
			case body = <-requests:
			default:
				t.Fatalf("no upstream call: %s", name)
			}
			var got []string
			for _, tool := range body.Tools {
				switch tool.Type {
				case "web_search":
					got = append(got, "web_search:"+strings.Join(tool.Sources, ","))
				case "file_search":
					got = append(got, "file_search:"+strings.Join(tool.VectorStores, ","))
				case "function":
					if tool.Name == "web_search" {
						got = append(got, "local")
					}
				}
			}
			var want []string
			if name == "other" {
				want = append(want, "file_search:vs1")
			}
			switch {
			case name == "explicit":
				want = append(want, "web_search:doubao")
			case enabled:
				want = append(want, "web_search:")
			default:
				want = append(want, "local")
			}
			if body.Model != name || !slices.Equal(got, want) {
				t.Fatalf("connection=%t model=%s: %s %v want %v", enabled, name, body.Model, got, want)
			}
		}
	}
}
