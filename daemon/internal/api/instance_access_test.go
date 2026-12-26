package api

import (
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

func TestInstanceAccess(t *testing.T) {
	s, _, _, _ := newTestPhase1Server(t, false)
	key := strings.Repeat("c", 64)
	s.SetRemoteRuntime(key, nil)
	revision := ""
	call := func(method, path, auth, body string, code int, delegated bool) *httptest.ResponseRecorder {
		t.Helper()
		r := httptest.NewRequest(method, "/api/chat/"+path, strings.NewReader(body))
		r.Header.Set("Authorization", auth+" "+key)
		if revision != "" {
			r.Header.Set("If-Match", revision)
		}
		if delegated {
			r.Header.Set(defaultUserHeader, "local")
		}
		rec := httptest.NewRecorder()
		s.RemoteHandler().ServeHTTP(rec, r)
		if rec.Code != code {
			t.Fatalf("%s want %d got %d", path, code, rec.Code)
		}
		return rec
	}
	const direct = "Tuka-Instance"
	call("GET", "workspace/directories", "Bearer", "", 403, true)
	call("GET", "workspace/directories", direct, "", 401, true)
	call("GET", "workspace/directories", direct, "", 200, false)
	call("POST", "remote/token/reveal", direct, "", 403, false)
	const routing = `{"subagentModels":{"coding":{"provider":"openai"}}}`
	call("PUT", "settings", "Bearer", routing, 403, false)
	call("PUT", "settings", direct, routing, 409, false)
	call("PUT", "settings/subagent-models", "Bearer", `{"coding":{"provider":"openai"}}`, 404, false)
	body := `{"openai":{"apiKey":"sentinel-provider-credential"}}`
	call("PUT", "settings", "Bearer", body, 403, true)
	call("PUT", "settings", direct, body, 409, false)
	var initial struct{ Settings struct{ Revision string } }
	if err := json.Unmarshal(call("GET", "settings", direct, "", 200, false).Body.Bytes(), &initial); err != nil {
		t.Fatal(err)
	}
	revision = initial.Settings.Revision
	rec := call("PUT", "settings", direct, body, 200, false)
	if strings.Contains(rec.Body.String(), "sentinel-provider-credential") {
		t.Fatal("secret exposed")
	}
	var out struct{ Settings struct{ Revision string } }
	if json.Unmarshal(rec.Body.Bytes(), &out) != nil || out.Settings.Revision == "" {
		t.Fatal("missing revision")
	}
	call("PUT", "settings", direct, body, 409, false)
	call("PUT", "settings", direct, `{"defaultModel":"openai"}`, 409, false)
	revision = out.Settings.Revision
	call("PUT", "settings", direct, `{"openai":{"baseUrl":"https://other.invalid/v1"}}`, 400, false)
	for _, suffix := range []string{"?ticket=test", "?token=test", ""} {
		r := httptest.NewRequest("GET", "/api/chat/workspace/directories"+suffix, nil)
		r.Header.Set("Authorization", direct+" "+key)
		if suffix == "" {
			r.Header.Add("Authorization", "Bearer "+key)
		}
		w := httptest.NewRecorder()
		s.RemoteHandler().ServeHTTP(w, r)
		if w.Code != 401 {
			t.Fatalf("ambiguous authorization accepted: %d", w.Code)
		}
	}
	msg := fmt.Sprintf(`{"expectedBootId":%q,"requestId":"a"}`, s.bootID)
	call("POST", "instance/restart", direct, msg, 403, false)
	done := make(chan struct{})
	s.cfg.RestartEngine = func() { close(done) }
	s.writes.RLock()
	call("POST", "instance/restart", direct, msg, 409, false)
	s.writes.RUnlock()
	call("POST", "instance/restart", direct, msg, 202, false)
	call("POST", "instance/restart", direct, msg, 409, false)
	select {
	case <-done:
		call("PUT", "settings", direct, body, 409, false)
	case <-time.After(time.Second):
		t.Fatal("not restarted")
	}
}
