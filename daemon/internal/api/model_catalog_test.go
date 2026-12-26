package api

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
)

func TestLocalModelCatalog(t *testing.T) {
	srv, local, _, _ := newTestPhase1Server(t, false)
	remote := strings.Repeat("b", 64)
	srv.SetRemoteRuntime(remote, nil)
	t.Setenv("OPENAI_API_KEY", "")
	t.Setenv("OPENAI_BASE_URL", "")
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/models" {
			t.Errorf("unexpected path %q", r.URL.Path)
		}
		if r.Header.Get("Authorization") != "Bearer saved-key" {
			http.Error(w, "sensitive-upstream-error", http.StatusUnauthorized)
			return
		}
		_, _ = fmt.Fprint(w, `{"data":[{"id":"gpt-5.4"},{"id":"text-embedding-3"},{"id":"gpt-5.4"},{"id":"custom","supported_reasoning_levels":["none","minimal","high"]}]}`)
	}))
	defer upstream.Close()
	if err := localsettings.SaveFile(srv.cfg.Settings.ConfigPath(), localsettings.FileConfig{OpenAI: localsettings.ProviderConfig{APIKey: "saved-key", BaseURL: upstream.URL + "/v1/"}}); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		body   string
		token  string
		status int
		want   string
	}{
		{`{"provider":"deepseek"}`, local, 200, `"thinkingLevels":["off","low","high","max"]`},
		{`{"provider":"openai"}`, remote, 403, ""},
		{`{"provider":"third-party-responses","apiKey":"draft-key","baseUrl":"https://gateway.invalid/v1"}`, remote, 403, ""},
		{`{"provider":"responses-00000000000000000000000000000000","baseUrl":"https://gateway.invalid/v1","apiKey":"draft-key"}`, local, 400, ""},
		{`{"provider":"invalid"}`, local, 400, ""},
		{`{"provider":"openai","apiKey":"draft-key"}`, local, 502, ""},
		{`{"provider":"openai"}`, local, 200, `"thinkingLevels":["off","minimal","high"]`},
	} {
		r := httptest.NewRequest(http.MethodPost, "/api/chat/settings/models", strings.NewReader(tc.body))
		r.Header.Set("Authorization", "Bearer "+tc.token)
		rec := httptest.NewRecorder()
		if tc.token == remote {
			srv.RemoteHandler().ServeHTTP(rec, r)
		} else {
			srv.ServeHTTP(rec, r)
		}
		body := rec.Body.String()
		if rec.Code != tc.status || !strings.Contains(body, tc.want) || strings.Contains(body, "sensitive-upstream-error") || strings.Contains(body, "-key") || strings.Contains(body, "embedding") || strings.Count(body, "gpt-5.4") > 1 {
			t.Errorf("%s: %d %s", tc.body, rec.Code, body)
		}
	}
}

func TestCatalogCacheIsolationAndOfflineRefresh(t *testing.T) {
	srv, local, _, _ := newTestPhase1Server(t, false)
	var calls atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.URL.Path != "/v1/models" {
			w.WriteHeader(503)
			return
		}
		switch r.Header.Get("Authorization") {
		case "Bearer saved-key":
			_, _ = fmt.Fprint(w, `{"data":[{"id":"saved-model","context_window":500000}],"private":"not-for-disk"}`)
		case "Bearer draft-key":
			_, _ = fmt.Fprint(w, `{"data":[{"id":"draft-model"},{"id":"saved-model","context_window":80000}]}`)
		default:
			w.WriteHeader(401)
		}
	}))
	defer upstream.Close()
	t.Setenv("OPENAI_API_KEY", "saved-key")
	t.Setenv("OPENAI_BASE_URL", upstream.URL+"/v1")
	request := func(body string, status int, want string) {
		t.Helper()
		r := httptest.NewRequest(http.MethodPost, "/api/chat/settings/models", strings.NewReader(body))
		r.Header.Set("Authorization", "Bearer "+local)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, r)
		if rec.Code != status || !strings.Contains(rec.Body.String(), want) {
			t.Fatalf("status=%d body=%s want %d %q", rec.Code, rec.Body.String(), status, want)
		}
	}
	const auto = `{"provider":"openai","preferCache":true}`
	request(auto, 200, "saved-model")
	request(auto, 200, "saved-model")
	if calls.Load() != 1 {
		t.Fatalf("fresh cache fetched %d times", calls.Load())
	}
	request(`{"provider":"openai","preferCache":true,"apiKey":"draft-key"}`, 200, "draft-model")
	backend, err := openairesponses.New(openairesponses.Config{
		BaseURL: upstream.URL + "/v1",
		APIKey:  func(context.Context) (string, error) { return "saved-key", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	runtime := ModelRuntime{
		MainLLM: &adkbridge.Bridge{Backend: backend},
		CatalogProfile: func() CatalogProfile {
			return NewCatalogProfile("openai", "saved-key", upstream.URL+"/v1", "", "", "")
		},
	}
	if limits := srv.cfg.ModelCatalogs.RuntimeBudget(t.Context(), runtime, "saved-model").Limits; limits.Context != 500000 || calls.Load() != 2 {
		t.Fatalf("runtime should reuse the saved catalog, not the draft: limits=%+v calls=%d", limits, calls.Load())
	}
	path := filepath.Join(filepath.Dir(srv.cfg.Settings.ConfigPath()), "model-catalogs", "openai.json")
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var entry cachedCatalog
	if json.Unmarshal(raw, &entry) != nil || strings.Contains(string(raw), "-key") || strings.Contains(string(raw), "not-for-disk") || strings.Contains(string(raw), "draft-model") {
		t.Fatal("unexpected cache contents")
	}
	entry.Updated = time.Now().Add(-catalogTTL)
	saveCatalog(path, entry)
	srv.cfg.ModelCatalogs = NewModelCatalogs(srv.cfg.Settings.ConfigPath()) // Reload disk as after a restart.
	request(auto, 200, `"refreshAfterSeconds":0`)
	if calls.Load() != 2 {
		t.Fatal("expired cache should be immediately available")
	}
	t.Setenv("OPENAI_API_KEY", "changed-key")
	request(auto, 502, "")
	t.Setenv("OPENAI_API_KEY", "saved-key")
	t.Setenv("OPENAI_BASE_URL", upstream.URL+"/other")
	request(auto, 502, "")
	t.Setenv("OPENAI_BASE_URL", upstream.URL+"/v1")
	upstream.Close()
	request(`{"provider":"openai"}`, 502, "")
	request(auto, 200, "saved-model")
}

func TestRuntimeCatalogAccountIsolationAndFailureBackoff(t *testing.T) {
	var account atomic.Value
	account.Store("acct-a")
	var calls atomic.Int32
	var selection atomic.Uint64
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		switch r.Header.Get("Authorization") {
		case "Bearer acct-a":
			_, _ = fmt.Fprint(w, `{"data":[{"id":"gpt-test","context_window":500000}]}`)
		case "Bearer acct-b":
			http.Error(w, "catalog unavailable", http.StatusServiceUnavailable)
		case "Bearer acct-c":
			account.Store("acct-d") // Switch while the upstream response is in flight.
			_, _ = fmt.Fprint(w, `{"data":[{"id":"gpt-test","context_window":300000}]}`)
		case "Bearer acct-d":
			_, _ = fmt.Fprint(w, `{"data":[{"id":"gpt-test","context_window":272000}]}`)
		case "Bearer acct-e":
			if selection.CompareAndSwap(0, 2) { // A → B → A; active account ID alone did not change.
				_, _ = fmt.Fprint(w, `{"data":[{"id":"gpt-test","context_window":123000}]}`)
			} else {
				_, _ = fmt.Fprint(w, `{"data":[{"id":"gpt-test","context_window":272000}]}`)
			}
		default:
			http.Error(w, "unexpected credential", http.StatusUnauthorized)
		}
	}))
	defer upstream.Close()

	profile := openairesponses.OpenAIOAuthProfile()
	backend, err := openairesponses.New(openairesponses.Config{
		BaseURL: upstream.URL, Profile: &profile,
		APIKey: func(context.Context) (string, error) { return account.Load().(string), nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	runtime := ModelRuntime{
		MainLLM: &adkbridge.Bridge{Backend: backend, DefaultModel: "gpt-test", CompactionThreshold: 243000, CompactionRatio: 0.9},
		CatalogProfile: func() CatalogProfile {
			id := account.Load().(string)
			return OAuthCatalogProfile(openaioauth.Status{ActiveAccountID: id, PlanUsageGranted: id != "", AccountSelection: selection.Load()})
		},
	}
	catalogs := NewModelCatalogs(filepath.Join(t.TempDir(), "config.json"))
	for _, tc := range []struct {
		account   string
		window    int64
		threshold int
		calls     int32
	}{
		{"acct-a", 500000, 450000, 1},
		{"acct-b", 0, 243000, 2},
		{"acct-b", 0, 243000, 2}, // Failed discovery is temporarily cached.
		{"acct-a", 500000, 450000, 2},
		{"", 0, 243000, 2}, // Signed out; no fallback to the previous account's catalog.
		{"acct-c", 0, 243000, 3},
		{"acct-d", 272000, 244800, 4},
		{"acct-e", 0, 243000, 5},
		{"acct-e", 272000, 244800, 6},
	} {
		account.Store(tc.account)
		limits := catalogs.RuntimeBudget(t.Context(), runtime, "gpt-test").Limits
		got := runtime.MainLLM.CompactionThresholdFor(limits)
		if limits.Context != tc.window || got != tc.threshold || calls.Load() != tc.calls {
			t.Fatalf("%q: got window=%d threshold=%d calls=%d; want window=%d threshold=%d calls=%d",
				tc.account, limits.Context, got, calls.Load(), tc.window, tc.threshold, tc.calls)
		}
	}
}

func TestRuntimeCatalogKeepsStalePickerSnapshot(t *testing.T) {
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Error(w, "catalog unavailable", http.StatusServiceUnavailable)
	}))
	defer upstream.Close()
	backend, err := openairesponses.New(openairesponses.Config{
		BaseURL: upstream.URL,
		APIKey:  func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	profile := NewCatalogProfile("openai", "fixture", upstream.URL, "", "", "")
	runtime := ModelRuntime{
		MainLLM: &adkbridge.Bridge{Backend: backend, DefaultModel: "gpt-test"},
		CatalogProfile: func() CatalogProfile {
			return profile
		},
	}
	for _, tc := range []struct {
		name    string
		version int
		updated time.Time
		want    bool
	}{
		{"fresh", catalogVersion, time.Now(), true},
		{"expired", catalogVersion, time.Now().Add(-catalogTTL), true},
		{"old schema", 0, time.Now(), false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			catalogs := NewModelCatalogs(filepath.Join(t.TempDir(), "config.json"))
			raw := modelCatalog{Models: []catalogOption{{ID: "gpt-test"}}}
			raw.Models[0].Limits.Context = 500000
			saveCatalog(filepath.Join(catalogs.dir, "openai.json"), cachedCatalog{tc.version, profile.identity, tc.updated, raw})
			if got := catalogs.RuntimeBudget(t.Context(), runtime, "gpt-test").Limits; got.HasInputBudget() != tc.want {
				t.Fatalf("runtime limits=%+v, want known=%t", got, tc.want)
			}
		})
	}
}

func TestRuntimeCatalogConcurrentColdStart(t *testing.T) {
	var calls atomic.Int32
	gate := make(chan struct{})
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		<-gate
		_, _ = fmt.Fprint(w, `{"data":[{"id":"gpt-window","context_window":256000,"aliases":["gpt-alias"]}]}`)
	}))
	defer upstream.Close()
	backend, err := openairesponses.New(openairesponses.Config{BaseURL: upstream.URL, APIKey: func(context.Context) (string, error) { return "fixture", nil }})
	if err != nil {
		t.Fatal(err)
	}
	runtime := ModelRuntime{MainLLM: &adkbridge.Bridge{Backend: backend}}
	c := NewModelCatalogs("")
	results := make(chan int64, 24)
	for range cap(results) {
		go func() { results <- c.RuntimeBudget(t.Context(), runtime, "gpt-window").Limits.Context }()
	}
	close(gate)
	for range cap(results) {
		if got := <-results; got != 256000 {
			t.Fatalf("unexpected window %d", got)
		}
	}
	if got := c.RuntimeBudget(t.Context(), runtime, "gpt-alias").Limits; got.Context != 256000 || got.Source != "cached" {
		t.Fatalf("alias budget: %+v", got)
	}
	if calls.Load() != 1 {
		t.Fatalf("%d probes for one connection", calls.Load())
	}
}

func TestBuiltinLimitsMatchOnlyKnownEndpoints(t *testing.T) {
	for _, tc := range []struct {
		provider, base, id string
		input              int64
	}{
		{"deepseek", "", "deepseek-flash", 1048576}, {"openai", "", "gpt-4.1", 1047576}, {"openai", "https://gateway.example/v1", "gpt-4.1", 0}, {"openai", "", "gpt-4.1-custom", 0}, {"gemini", "", "gemini-2.5-flash", 1048576}, {"gemini", "https://gateway.example", "gemini-2.5-flash", 0},
	} {
		p := NewCatalogProfile(tc.provider, "fixture", tc.base, "", "", "")
		c := modelCatalog{Models: []catalogOption{{ID: tc.id}}}
		picked := c.forPicker(p)
		if got := picked.tokenLimits(tc.id).InputBudget(); got != tc.input || c.tokenLimits(tc.id).HasInputBudget() {
			t.Errorf("%+v: got %d or modified source", tc, got)
		}
	}
}

func TestGeminiPublishedLimits(t *testing.T) {
	profile := NewCatalogProfile("gemini", "fixture", "", "", "", "")
	runtime := ModelRuntime{CatalogProfile: func() CatalogProfile { return profile }}
	for _, tc := range []struct {
		id           string
		remote, want model.TokenLimits
	}{
		{"gemini-4-hydrogen", model.TokenLimits{}, model.TokenLimits{Context: 1048576, Source: "builtin"}},
		{"gemini-4-neon", model.TokenLimits{Output: 9000}, model.TokenLimits{Context: 1048576, Output: 9000, Source: "builtin"}},
		{"gemini-3.8-flash", model.TokenLimits{}, model.TokenLimits{Input: 1048576, Output: 65536, Source: "builtin"}},
		{"gemini-3.1-pro-preview", model.TokenLimits{Input: 8192, Output: 4096}, model.TokenLimits{Input: 8192, Output: 4096, Source: "remote"}},
		{"gemini-4-hydrogen-custom", model.TokenLimits{}, model.TokenLimits{}},
	} {
		catalog := modelCatalog{Models: []catalogOption{{ID: tc.id, Limits: tc.remote}}}
		if got := catalog.limitsFor(runtime, tc.id); got != tc.want {
			t.Errorf("%s runtime limits = %+v, want %+v", tc.id, got, tc.want)
		}
		want := tc.want
		want.Source = ""
		if got := catalog.forPicker(profile).tokenLimits(tc.id); got != want {
			t.Errorf("%s picker limits = %+v, want %+v", tc.id, got, want)
		}
	}
	regional := NewCatalogProfile("gemini", "", "https://us-central1-aiplatform.googleapis.com", "project", "us-central1", "")
	if got := regional.fallback("gemini-4-hydrogen", model.TokenLimits{}); got.Context != 1048576 {
		t.Fatalf("missing regional Vertex fallback: %+v", got)
	}
	gateway := NewCatalogProfile("gemini", "fixture", "https://proxy.example", "", "", "")
	if got := gateway.fallback("gemini-4-hydrogen", model.TokenLimits{}); got.HasInputBudget() {
		t.Fatalf("applied official limits to proxy: %+v", got)
	}
}

func TestCatalogPickerSortPreservesRawModelsAndLimits(t *testing.T) {
	raw := modelCatalog{Default: "recommended", Models: []catalogOption{
		{ID: "gpt-3.5"}, {ID: "gpt-5-2026-01-01"}, {ID: "gpt-4o"}, {ID: "gpt-5"},
		{ID: "gpt-6.1"}, {ID: "o3"}, {ID: "gpt-4.1", Aliases: []string{"recommended"}},
		{ID: "gpt-6.2-preview"}, {ID: "gpt-6.2"}, {ID: "custom"}, {ID: "custom-2"}, {ID: "ft:test"},
	}}
	before, _ := json.Marshal(raw)
	picker := raw.forPicker(NewCatalogProfile("openai", "fixture", "", "", "", ""))
	want := []string{"gpt-4.1", "gpt-6.2", "gpt-6.2-preview", "gpt-6.1", "gpt-5", "gpt-5-2026-01-01", "o3", "gpt-4o", "custom", "custom-2", "gpt-3.5", "ft:test"}
	var got []string
	for _, m := range picker.Models {
		got = append(got, m.ID)
	}
	after, _ := json.Marshal(raw)
	if !slices.Equal(got, want) || picker.Models[0].Limits.Context == 0 || !bytes.Equal(before, after) {
		t.Fatalf("unexpected picker ordering or cache mutation: picker=%v before=%s after=%s", got, before, after)
	}
}

func TestDiscoverModelsDraftEndpointAndSanitizedErrors(t *testing.T) {
	srv, local, _, _ := newTestPhase1Server(t, false)
	var calls atomic.Int32
	var status atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.URL.Path != "/models" || r.Header.Get("Authorization") != "Bearer fixture-draft" {
			t.Error("unexpected draft discovery request")
		}
		switch code := status.Load(); code {
		case 0:
			_, _ = fmt.Fprint(w, `{"data":[{"id":"gpt-6-fixture"}]}`)
		case 200:
			_, _ = fmt.Fprint(w, `{"data":[{"id":"text-embedding-fixture"}]}`)
		default:
			http.Error(w, "private-response fixture-draft", int(code))
		}
	}))
	defer upstream.Close()
	t.Setenv("OPENAI_API_KEY", "fixture-saved")
	t.Setenv("OPENAI_BASE_URL", "http://unused.invalid")
	request := func(key string, wantStatus int, want string) {
		t.Helper()
		body, err := json.Marshal(map[string]any{"provider": "openai", "baseUrl": upstream.URL, "apiKey": key, "preferCache": true})
		if err != nil {
			t.Fatal(err)
		}
		r := httptest.NewRequest(http.MethodPost, "/api/chat/settings/models", bytes.NewReader(body))
		r.Header.Set("Authorization", "Bearer "+local)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, r)
		got := rec.Body.String()
		if rec.Code != wantStatus || !strings.Contains(got, want) || strings.Contains(got, upstream.URL) || strings.Contains(got, "private-response") || strings.Contains(got, "fixture-draft") {
			t.Fatalf("status=%d body=%s, want %d and %q", rec.Code, got, wantStatus, want)
		}
	}
	request(" ", http.StatusBadRequest, "修改 Base URL 后")
	if calls.Load() != 0 {
		t.Fatal("draft URL was contacted without a new key")
	}
	request("fixture-draft", http.StatusOK, "gpt-6-fixture")
	request("fixture-draft", http.StatusOK, "gpt-6-fixture")
	if calls.Load() != 2 {
		t.Fatal("draft response was cached")
	}
	path := filepath.Join(filepath.Dir(srv.cfg.Settings.ConfigPath()), "model-catalogs", "openai.json")
	if _, err := os.Stat(path); !os.IsNotExist(err) {
		t.Fatalf("draft cache should not exist: %v", err)
	}
	for _, tc := range []struct {
		code    int32
		message string
	}{
		{401, "鉴权失败（401）"}, {403, "访问被拒绝（403）"}, {404, "不支持 /models 接口（404）"}, {200, "未发现可用对话模型"},
	} {
		status.Store(tc.code)
		request("fixture-draft", http.StatusBadGateway, tc.message)
	}
}

func TestCatalogErrorMessage(t *testing.T) {
	for _, tc := range []struct {
		err  error
		want string
	}{
		{fmt.Errorf("fixture-url: %w", &openairesponses.CatalogHTTPError{StatusCode: 401}), "鉴权失败（401），请检查 API Key 或重新登录"},
		{&openairesponses.CatalogHTTPError{StatusCode: 403}, "访问被拒绝（403），请检查密钥权限或区域设置"},
		{&openairesponses.CatalogHTTPError{StatusCode: 404}, "当前端点不支持 /models 接口（404），请手动填写模型名"},
		{fmt.Errorf("fixture-url: %w", context.DeadlineExceeded), "拉取模型列表超时，请检查网络连接或代理设置"},
		{model.ErrNoCatalogModels, "未发现可用对话模型，请手动填写模型名"},
		{nil, "未发现可用对话模型，请手动填写模型名"},
		{contracts.E(contracts.ErrInvalidArgument, "Grok base URL must be an absolute HTTPS URL", nil), "Base URL 或连接参数格式无效（Grok/DeepSeek 仅支持 HTTPS 地址），请检查后重试"},
		{fmt.Errorf("fixture-url and fixture-key"), "未能获取可用模型，请检查凭据、地址和网络，或手动填写模型名"},
	} {
		if got := catalogErrorMessage(tc.err); got != tc.want {
			t.Errorf("message=%q, want %q", got, tc.want)
		}
	}
}

func TestDiscoverModelsRejectsDraftEndpointWithoutDraftCredential(t *testing.T) {
	srv, local, _, _ := newTestPhase1Server(t, false)
	t.Setenv("OPENAI_API_KEY", "fixture-saved")
	for _, source := range []string{"openai", "grok", "gemini", "openaiOAuth", "googleAiStudio"} {
		body := fmt.Sprintf(`{"provider":%q,"baseUrl":"https://draft.invalid","apiKey":" "}`, source)
		req := httptest.NewRequest(http.MethodPost, "/api/chat/settings/models", strings.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+local)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusBadRequest || !strings.Contains(rec.Body.String(), "修改 Base URL 后") {
			t.Errorf("%s: status=%d body=%s", source, rec.Code, rec.Body)
		}
	}
}

type goGatewayTransport http.HandlerFunc

func (f goGatewayTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	w := httptest.NewRecorder()
	f(w, req)
	return w.Result(), nil
}

func TestOpenCodeGoCatalogAndLocalUsage(t *testing.T) {
	t.Setenv("OPENCODE_API_KEY", "")
	t.Setenv("OPENCODE_MODEL", "")
	srv, local, _, _ := newTestPhase1Server(t, false)
	remote := strings.Repeat("b", 64)
	srv.SetRemoteRuntime(remote, nil)
	const usagePath = "/api/chat/settings/opencode-go/usage"
	const fixture = "go-private-fixture"
	previous := http.DefaultTransport
	defer func() { http.DefaultTransport = previous }()
	var usageCalls, catalogCalls atomic.Int32
	http.DefaultTransport = goGatewayTransport(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Host != "opencode.ai" || r.URL.Scheme != "https" || r.Method != "GET" || r.Header.Get("Authorization") != "Bearer "+fixture || r.UserAgent() != "Tuka/tukad" {
			t.Error("wrong OpenCode Go request")
		}
		switch r.URL.Path {
		case "/inference/go/v1/usage":
			switch usageCalls.Add(1) {
			case 1:
				fmt.Fprint(w, `{"usage":{"rolling":{"percent":0,"resetsAt":"2026-11-21T15:00:00.000Z"},"weekly":{"percent":35,"resetsAt":"2026-11-23T00:00:00.000Z"},"monthly":{"percent":100,"resetsAt":"2026-12-01T00:00:00.000Z"}},"account":"go-private-fixture"}`)
			case 2:
				fmt.Fprint(w, `{"usage":{"rolling":{"percent":101}}}`)
			default:
				w.WriteHeader(401)
				fmt.Fprint(w, fixture)
			}
		case "/inference/go/v1/models":
			catalogCalls.Add(1)
			fmt.Fprint(w, `{"data":[
    {"id":"deepseek-v4.1-flash","name":"DeepSeek Flash","modalities":{"input":["text","image/png"]},"type":"chat","go":{"monthly_usage":{"go":100}},"capabilities":{"tools":{"supported":true},"reasoning":{"effort":["low","high","max"]}},"limit":{"context":1000000,"output":384000}},
    {"id":"other","type":"chat","modalities":{"input":["text"]},"go":{"monthly_usage":{"go":10}},"capabilities":{"tools":{"supported":true},"reasoning":{"effort":["high","max"],"default":{"type":"effort","value":"max"}}},"limit":{"context":1050000,"input":922000,"output":128000}},
    {"id":"free","type":"chat","go":{"monthly_usage":null},"capabilities":{"tools":{"supported":true}}},
    {"id":"no-tool","type":"chat","go":{"monthly_usage":{"go":10}}},
    {"id":"decision","type":"decision","go":{"monthly_usage":{"go":10}},"capabilities":{"tools":{"supported":true}}}
   ]}`)
		default:
			t.Error("unexpected endpoint")
			w.WriteHeader(404)
		}
	})
	request := func(method, path, body, token string, status int) string {
		t.Helper()
		r := httptest.NewRequest(method, path, strings.NewReader(body))
		r.Header.Set("Authorization", "Bearer "+token)
		rec := httptest.NewRecorder()
		if token == remote {
			srv.RemoteHandler().ServeHTTP(rec, r)
		} else {
			srv.ServeHTTP(rec, r)
		}
		if rec.Code != status || strings.Contains(rec.Body.String(), fixture) {
			t.Fatalf("%s: status=%d want=%d or credential leaked", path, rec.Code, status)
		}
		return rec.Body.String()
	}
	request("GET", usagePath, "", local, 400)
	if err := localsettings.SaveFile(srv.cfg.Settings.ConfigPath(), localsettings.FileConfig{OpenCodeGo: localsettings.ProviderConfig{APIKey: fixture}}); err != nil {
		t.Fatal(err)
	}
	request("GET", usagePath, "", remote, 403)
	srv.cfg.Headless = true
	request("GET", usagePath, "", local, 403)
	srv.cfg.Headless = false
	if got := strings.TrimSpace(request("GET", usagePath, "", local, 200)); got != `{"rolling":0,"weekly":35,"monthly":100,"resetsAt":{"monthly":"2026-12-01T00:00:00Z","rolling":"2026-11-21T15:00:00Z","weekly":"2026-11-23T00:00:00Z"}}` {
		t.Fatalf("unexpected usage projection: %s", got)
	}
	request("GET", usagePath, "", local, 502)
	request("GET", usagePath, "", local, 502)
	profile := openairesponses.OpenCodeGoProfile()
	backend, err := openairesponses.New(openairesponses.Config{Profile: &profile, APIKey: func(context.Context) (string, error) { return fixture, nil }})
	if err != nil {
		t.Fatal(err)
	}
	srv.cfg.OpenAIOAuthActive = true
	srv.cfg.Runtimes = map[string]ModelRuntime{"opencode-go": {MainLLM: &adkbridge.Bridge{Backend: backend, DefaultModel: openairesponses.OpenCodeGoModel}, CatalogProfile: func() CatalogProfile { return NewCatalogProfile("opencode-go", fixture, "", "", "", "") }}}
	// An otherwise fresh v2 cache lacks the gateway's separate input cap.
	rt := srv.cfg.Runtimes["opencode-go"]
	profileID := rt.CatalogProfile()
	srv.cfg.ModelCatalogs.storeLocked(profileID.source, profileID, cachedCatalog{
		Version: 2, Identity: profileID.identity, Updated: time.Now(),
		Catalog: modelCatalog{Models: []catalogOption{{ID: "other", Limits: model.TokenLimits{Context: 1050000}}}},
	})
	got := request("POST", "/api/chat/settings/models", `{"provider":"opencode-go","preferCache":true}`, local, 200)
	var catalog modelCatalog
	if json.Unmarshal([]byte(got), &catalog) != nil || catalog.Source != "opencode-go" || len(catalog.Models) != 2 || catalog.Models[0].ID != openairesponses.OpenCodeGoModel || catalog.Models[0].Limits.Context != 1000000 || catalog.Models[0].Limits.Output != 384000 || !slices.Equal(catalog.Models[0].Levels, []model.ThinkingLevel{"low", "high", "max"}) {
		t.Fatal("unexpected Go catalog")
	}
	if catalog.Models[0].SupportsImages == nil || !*catalog.Models[0].SupportsImages || catalog.Models[1].SupportsImages == nil || *catalog.Models[1].SupportsImages {
		t.Fatal("incorrect image capabilities")
	}
	if catalog.Models[0].Default != model.ThinkingAuto || catalog.Models[1].Default != model.ThinkingMax || catalog.Models[1].Limits.InputBudget() != 922000 {
		t.Fatalf("incorrect defaults or input limit: %+v", catalog.Models)
	}
	budget := srv.cfg.ModelCatalogs.RuntimeBudget(t.Context(), rt, "other")
	if got := budget.Limits.Budget(163840, 0, 0.9, 1); got.Threshold != 829800 || got.MaxOutput != 128000 {
		t.Fatalf("unexpected effective budget: %+v", got)
	}
	request("GET", "/api/chat/model-catalog?provider=opencode-go", "", remote, 200)
	request("PUT", "/api/chat/settings/model-choice", `{"provider":"opencode-go","model":"deepseek-v4.1-flash","thinkingLevel":"medium"}`, remote, 400)
	selected := request("PUT", "/api/chat/settings/model-choice", `{"provider":"opencode-go","model":"other","thinkingLevel":"auto"}`, remote, 200)
	request("PUT", "/api/chat/settings", `{"opencode-go":{"model":"other","thinkingLevel":"low"}}`, local, 400)
	request("PUT", "/api/chat/settings/model-choice", `{"provider":"opencode-go","model":"other","thinkingLevel":"low"}`, remote, 400)
	request("POST", "/api/chat/run_sse", `{"model":"opencode-go","message":"test","chatModel":{"id":"other","thinkingLevel":"low"}}`, local, 400)
	if got := request("GET", "/api/chat/models", "", remote, 200); !strings.Contains(got, `"supportsImages":false`) {
		t.Fatal("text-only model advertised image support")
	}
	if got := request("POST", "/api/chat/run_sse", `{"model":"opencode-go","message":"test","images":[{"name":"image.png"}]}`, local, 400); !strings.Contains(got, "unsupported_capability") {
		t.Fatal("text-only model did not reject the image before upload")
	}
	if !strings.Contains(selected, `"catalogProvider":"opencode-go"`) || !strings.Contains(selected, `"thinkingLevels":["high","max"]`) || catalogCalls.Load() != 1 || usageCalls.Load() != 3 {
		t.Fatalf("switch/cache mismatch: catalogs=%d usage=%d", catalogCalls.Load(), usageCalls.Load())
	}
}

func TestResponsesConnectionCatalogIsolation(t *testing.T) {
	cache := NewModelCatalogs(filepath.Join(t.TempDir(), "config.json"))
	runtimes := map[string]ModelRuntime{}
	for i, effort := range []string{"high", "minimal"} {
		id := "responses-" + strings.Repeat(fmt.Sprint(i), 32)
		credential := "fixture-" + effort
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if r.Header.Get("Authorization") != "Bearer "+credential || r.URL.Path != "/v1/models" {
				t.Error("bad credentials or URL")
			}
			fmt.Fprintf(w, `{"data":[{"id":"org/same:model","context_length":77777,"reasoning":{"supported_efforts":[%q]}}]}`, effort)
		}))
		defer srv.Close()
		profile := openairesponses.ThirdPartyResponsesProfile(id)
		base := srv.URL + "/v1"
		backend, err := openairesponses.New(openairesponses.Config{Profile: &profile, BaseURL: base, Model: "org/same:model", APIKey: func(context.Context) (string, error) { return credential, nil }})
		if err != nil {
			t.Fatal(err)
		}
		runtimes[id] = ModelRuntime{MainLLM: &adkbridge.Bridge{Backend: backend, DefaultModel: "org/same:model"}, CatalogProfile: func() CatalogProfile { return NewCatalogProfile(id, credential, base, "", "", "") }}
	}
	cache.Activate(runtimes)
	for id, rt := range runtimes {
		b := cache.RuntimeBudget(t.Context(), rt, "org/same:model")
		if b.Limits.Context != 77777 || !b.TextOnly || b.SupportsThinking("high") != strings.HasSuffix(id, "0") || b.SupportsThinking("minimal") != strings.HasSuffix(id, "1") || cache.RuntimeBudget(t.Context(), rt, "missing").SupportsThinking("low") {
			t.Fatal("catalogs mixed")
		}
	}
	cache.Activate(nil)
	for id, rt := range runtimes {
		p := rt.CatalogProfile()
		cache.mu.Lock()
		cache.storeLocked(id, p, cachedCatalog{Identity: p.identity})
		cache.mu.Unlock()
		if _, err := os.Stat(filepath.Join(cache.dir, id+".json")); !os.IsNotExist(err) {
			t.Fatal("retired identity repopulated disk cache")
		}
	}
}

func TestThirdPartyDraftCustomCatalogURLDiscovery(t *testing.T) {
	srv, local, _, _ := newTestPhase1Server(t, false)
	var customCalls, defaultCalls atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/public/catalog":
			if r.Header.Get("Authorization") != "" {
				w.WriteHeader(403)
				return
			}
			_, _ = fmt.Fprint(w, `{"data":[{"id":"public-model"}]}`)
		case "/custom/plan-catalog":
			customCalls.Add(1)
			if r.Header.Get("Authorization") != "Bearer draft-plan-key" || r.URL.RawQuery != "tier=pro" {
				w.WriteHeader(http.StatusUnauthorized)
				return
			}
			_, _ = fmt.Fprint(w, `{"data":[{"id":"plan-only-model","context_window":1048576}]}`)
		case "/api/plan/v3/models":
			defaultCalls.Add(1)
			w.WriteHeader(http.StatusUnauthorized)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer upstream.Close()

	post := func(body string) (int, string) {
		t.Helper()
		r := httptest.NewRequest(http.MethodPost, "/api/chat/settings/models", strings.NewReader(body))
		r.Header.Set("Authorization", "Bearer "+local)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, r)
		return rec.Code, rec.Body.String()
	}

	anonymous, _ := json.Marshal(map[string]any{"provider": "third-party-responses", "baseUrl": "https://gateway.example.com/v1", "catalogUrl": upstream.URL + "/public/catalog"})
	if status, body := post(string(anonymous)); status != 200 || !strings.Contains(body, "public-model") {
		t.Fatalf("anonymous discovery: %d %s", status, body)
	}
	catalogURL := upstream.URL + "/custom/plan-catalog?tier=pro"
	baseURL := upstream.URL + "/api/plan/v3"
	body, _ := json.Marshal(map[string]any{
		"provider": "third-party-responses", "baseUrl": baseURL, "apiKey": "draft-plan-key", "catalogUrl": catalogURL, "preferCache": true,
	})
	code, out := post(string(body))
	if code != http.StatusOK || !strings.Contains(out, "plan-only-model") || strings.Contains(out, "draft-plan-key") {
		t.Fatalf("draft custom catalog failed: status=%d body=%s", code, out)
	}
	if defaultCalls.Load() != 0 {
		t.Fatalf("draft default /models contacted %d times", defaultCalls.Load())
	}
	if files, _ := filepath.Glob(filepath.Join(filepath.Dir(srv.cfg.Settings.ConfigPath()), "model-catalogs", "*.json")); len(files) != 0 {
		t.Fatalf("draft custom catalog must not write disk cache: %v", files)
	}

	for _, tc := range []struct {
		name string
		body map[string]any
		want string
	}{
		{"missing draft key", map[string]any{"provider": "third-party-responses", "baseUrl": baseURL, "catalogUrl": catalogURL}, "API Key"},
		{"non-third-party provider", map[string]any{"provider": "openai", "apiKey": "k", "catalogUrl": catalogURL}, "仅三方 Responses"},
		{"saved connection id", map[string]any{"provider": "responses-00000000000000000000000000000000", "catalogUrl": catalogURL}, "仅三方 Responses"},
		{"invalid scheme", map[string]any{"provider": "third-party-responses", "baseUrl": baseURL, "apiKey": "draft-plan-key", "catalogUrl": "http://non-loopback.invalid/models"}, "模型目录 URL 无效"},
		{"userinfo url", map[string]any{"provider": "third-party-responses", "baseUrl": baseURL, "apiKey": "draft-plan-key", "catalogUrl": "https://user@example.com/models"}, "模型目录 URL 无效"},
	} {
		raw, _ := json.Marshal(tc.body)
		before := customCalls.Load()
		code, out := post(string(raw))
		if code != http.StatusBadRequest || !strings.Contains(out, tc.want) {
			t.Errorf("%s: status=%d body=%s, want 400 containing %q", tc.name, code, out, tc.want)
		}
		if customCalls.Load() != before {
			t.Errorf("%s: rejected request still contacted custom catalog", tc.name)
		}
	}

	// WithCatalogURL binds only Responses connection cache identities.
	const connID = "responses-0123456789abcdef0123456789abcdef"
	baseProfile := NewCatalogProfile(connID, "k", baseURL, "", "", "")
	if baseProfile.WithCatalogURL(catalogURL, true).identity == baseProfile.WithCatalogURL(catalogURL, false).identity {
		t.Fatal("anonymous and authenticated snapshots must be isolated")
	}
	if baseProfile.WithCatalogURL("", false).identity != baseProfile.identity {
		t.Fatal("empty CatalogURL must not alter cache identity")
	}
	if baseProfile.WithCatalogURL(catalogURL, false).identity == baseProfile.identity {
		t.Fatal("custom CatalogURL must alter cache identity")
	}
	openAIProfile := NewCatalogProfile("openai", "k", "https://api.openai.com/v1", "", "", "")
	if openAIProfile.WithCatalogURL(catalogURL, false).identity != openAIProfile.identity {
		t.Fatal("WithCatalogURL must ignore non-connection sources")
	}
}

func TestCatalogToolsCacheRoundTrip(t *testing.T) {
	var tools model.CatalogTools
	if err := json.Unmarshal([]byte(`[{"type":"web_search","sources":["doubao"]}]`), &tools); err != nil {
		t.Fatal(err)
	}
	cat := projectCatalog("responses-0123456789abcdef0123456789abcdef", "m", []model.ModelDescriptor{{ID: "m", CatalogTools: tools}})
	raw, err := json.Marshal(cat.forPicker(CatalogProfile{}))
	if err != nil || bytes.Contains(raw, []byte("doubao")) {
		t.Fatal("picker disclosed provider parameters")
	}
	raw, err = json.Marshal(cachedCatalog{Catalog: cat})
	if err != nil {
		t.Fatal(err)
	}
	var cached cachedCatalog
	if err := json.Unmarshal(raw, &cached); err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(cached.Catalog.Models[0].CatalogTools, tools) {
		t.Fatal("lost provider parameters across cache reload")
	}
}
