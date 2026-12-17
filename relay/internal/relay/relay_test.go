package relay

import (
	"bytes"
	"context"
	"log/slog"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"
)

type syncBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (b *syncBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.Write(p)
}

func (b *syncBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.String()
}

func newTestRelay(t *testing.T, cfg Config) (*Relay, *httptest.Server, *syncBuffer) {
	t.Helper()
	logs := &syncBuffer{}
	cfg.Logger = slog.New(slog.NewJSONHandler(logs, nil))
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)
	r, err := New(ctx, cfg)
	if err != nil {
		t.Fatal(err)
	}
	ts := httptest.NewServer(r.Handler())
	t.Cleanup(func() {
		shutCtx, shutCancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer shutCancel()
		r.Shutdown(shutCtx)
		ts.Close()
	})
	return r, ts, logs
}

func TestRelayConfiguration(t *testing.T) {
	if _, err := New(t.Context(), Config{}); err == nil {
		t.Fatal("accepted empty config")
	}
	token := strings.Repeat("x", 20)
	id := strings.Repeat("a", 64)
	env := map[string]string{}
	get := func(k string) string { return env[k] }
	for _, raw := range []string{"", "invalid", "bad.name=" + token, "a=short", "a=" + token + " ", "a=" + token + "\x01", "a=" + token + ",b=" + token, "a=" + token + ",a=" + token + "2"} {
		env["TUKA_RELAY_ACCESS_TOKENS"] = raw
		if _, err := ConfigFromEnv(get, nil); err == nil || strings.Contains(err.Error(), token) {
			t.Fatal("accepted or leaked invalid configuration")
		}
	}
	env["TUKA_RELAY_ACCESS_TOKENS"] = "a=" + token + ",b=" + token + "2"
	env["TUKA_RELAY_ALLOWED_IDS"] = id + "," + id
	cfg, err := ConfigFromEnv(get, nil)
	if err != nil || cfg.AllowAnonymous || len(cfg.AccessTokens) != 2 || len(cfg.AllowedIDs) != 1 {
		t.Fatal("invalid settings", err)
	}
	env["TUKA_RELAY_ALLOWED_IDS"] = strings.ToUpper(id)
	if _, err := ConfigFromEnv(get, nil); err == nil {
		t.Fatal("uppercase id")
	}
	clear(env)
	env["TUKA_RELAY_ALLOW_ANONYMOUS"] = "true"
	if cfg, err := ConfigFromEnv(get, nil); err != nil || !cfg.AllowAnonymous {
		t.Fatal("anonymous opt-in failed")
	}
}

func TestRoutesAndPreUpgradeAuth(t *testing.T) {
	token := strings.Repeat("x", 20)
	clientPath := "/i/" + strings.Repeat("a", 64) + "/e2e"
	r, _, logs := newTestRelay(t, Config{AccessTokens: map[string]string{"desk": token}})
	for _, tc := range []struct {
		method, path string
		auth         []string
		want         int
	}{
		{"GET", relayHealthPath, nil, 200},
		{"POST", relayHealthPath, nil, 405},
		{"GET", "/tunnel/v1/connect", nil, 404},
		{"GET", "/i/home-pc/api/chat/models", nil, 404},
		{"GET", clientPath, []string{""}, 404},
		{"GET", clientPath + "?x", nil, 404},
		{"GET", tunnelConnectPath + "?", nil, 404},
		{"POST", tunnelConnectPath, nil, 404},
		{"GET", tunnelConnectPath, nil, 401},
		{"GET", tunnelConnectPath, []string{"Bearer " + token + "wrong"}, 401},
		{"GET", tunnelConnectPath, []string{token}, 401},
		{"GET", tunnelConnectPath, []string{"Bearer " + token, "Bearer " + token}, 401},
	} {
		req := httptest.NewRequest(tc.method, tc.path, nil)
		req.Header["Authorization"] = tc.auth
		rec := httptest.NewRecorder()
		r.Handler().ServeHTTP(rec, req)
		if rec.Code != tc.want || strings.Contains(rec.Body.String(), token) {
			t.Fatalf("%s got %d", tc.path, rec.Code)
		}
		if tc.want == 401 && strings.TrimSpace(rec.Body.String()) != `{"error":{"code":"unauthorized","message":"unauthorized"}}` {
			t.Fatal("wrong auth response")
		}
	}
	if strings.Contains(logs.String(), token) {
		t.Fatal("leaked token")
	}
}

func TestAnonymousDoesNotAcceptInvalidCredentials(t *testing.T) {
	r, _, _ := newTestRelay(t, Config{AllowAnonymous: true})
	req := httptest.NewRequest("GET", tunnelConnectPath, nil)
	req.Header.Set("Authorization", "Bearer invalid")
	rec := httptest.NewRecorder()
	r.Handler().ServeHTTP(rec, req)
	if rec.Code != 401 {
		t.Fatal("anonymous fallback bypassed authorization")
	}
	req.Header.Del("Authorization")
	req.Header.Set("Origin", "https://web.example")
	rec = httptest.NewRecorder()
	r.Handler().ServeHTTP(rec, req)
	if rec.Code != 404 {
		t.Fatal("browser registration allowed")
	}
}
