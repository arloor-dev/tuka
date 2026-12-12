package api

import (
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
			fmt.Fprint(w, `{"data":[{"id":"saved-model"}],"private":"not-for-disk"}`)
		case "Bearer draft-key":
			fmt.Fprint(w, `{"data":[{"id":"draft-model"}]}`)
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
