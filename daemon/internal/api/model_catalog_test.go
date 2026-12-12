package api

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/localsettings"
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
			http.Error(w, "sensitive-upstream-error", 401)
			return
		}
		fmt.Fprint(w, `{"data":[{"id":"gpt-5.4"},{"id":"text-embedding-3"},{"id":"gpt-5.4"},{"id":"custom","supported_reasoning_levels":["none","minimal","high"]}]}`)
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
			fmt.Fprint(w, `{"data":[{"id":"saved-model","context_window":500000}],"private":"not-for-disk"}`)
		case "Bearer draft-key":
			fmt.Fprint(w, `{"data":[{"id":"draft-model"},{"id":"saved-model","context_window":80000}]}`)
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
	if limits := srv.cfg.ModelCatalogs.RuntimeLimits(t.Context(), runtime, "saved-model"); limits.Context != 500000 || calls.Load() != 2 {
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
			fmt.Fprint(w, `{"data":[{"id":"gpt-test","context_window":500000}]}`)
		case "Bearer acct-b":
			http.Error(w, "catalog unavailable", http.StatusServiceUnavailable)
		case "Bearer acct-c":
			account.Store("acct-d") // Switch while the upstream response is in flight.
			fmt.Fprint(w, `{"data":[{"id":"gpt-test","context_window":300000}]}`)
		case "Bearer acct-d":
			fmt.Fprint(w, `{"data":[{"id":"gpt-test","context_window":272000}]}`)
		case "Bearer acct-e":
			if selection.CompareAndSwap(0, 2) { // A → B → A; active account ID alone did not change.
				fmt.Fprint(w, `{"data":[{"id":"gpt-test","context_window":123000}]}`)
			} else {
				fmt.Fprint(w, `{"data":[{"id":"gpt-test","context_window":272000}]}`)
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
		MainLLM: &adkbridge.Bridge{Backend: backend, DefaultModel: "gpt-test", CompactionThreshold: 243000, CompactionRatio: 0.9, OmitOutputLimit: true},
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
		limits := catalogs.RuntimeLimits(t.Context(), runtime, "gpt-test")
		got := runtime.MainLLM.CompactionThresholdFor(limits, 16000)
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
			if got := catalogs.RuntimeLimits(t.Context(), runtime, "gpt-test"); got.HasInputBudget() != tc.want {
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
		fmt.Fprint(w, `{"data":[{"id":"gpt-window","context_window":256000,"aliases":["gpt-alias"]}]}`)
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
		go func() { results <- c.RuntimeLimits(t.Context(), runtime, "gpt-window").Context }()
	}
	close(gate)
	for range cap(results) {
		if got := <-results; got != 256000 {
			t.Fatalf("unexpected window %d", got)
		}
	}
	if got := c.RuntimeLimits(t.Context(), runtime, "gpt-alias"); got.Context != 256000 || got.Source != "cached" {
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
		if got := picked.tokenLimits(tc.id).InputBudget(0); got != tc.input || c.tokenLimits(tc.id).HasInputBudget() {
			t.Errorf("%+v: got %d or modified source", tc, got)
		}
	}
}
