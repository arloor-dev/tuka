package api

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"sync"
	"testing"

	"github.com/arloor/tuka/daemon/internal/localsettings"
)

type fakeRemoteController struct {
	mu      sync.Mutex
	status  RemoteStatus
	applies []localsettings.RemoteAccessConfig
}

func (f *fakeRemoteController) Status() RemoteStatus {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.status
}

func (f *fakeRemoteController) Apply(_ context.Context, cfg localsettings.RemoteAccessConfig) RemoteStatus {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.applies = append(f.applies, cfg)
	st := f.status
	st.Enabled = cfg.Enabled
	st.Addr = cfg.Addr
	st.PublicBaseURL = cfg.PublicBaseURL
	if cfg.Tunnel.Enabled {
		if st.Tunnel.State == "" || st.Tunnel.State == "disabled" {
			st.Tunnel = TunnelStatus{State: "connecting", RelayURL: cfg.Tunnel.RelayURL, InstanceID: cfg.Tunnel.InstanceID}
		}
	} else {
		st.Tunnel = TunnelStatus{State: "disabled", RelayURL: cfg.Tunnel.RelayURL, InstanceID: cfg.Tunnel.InstanceID}
	}
	f.status = st
	return st
}

func (f *fakeRemoteController) applyCount() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return len(f.applies)
}

func (f *fakeRemoteController) lastAccessToken() string {
	f.mu.Lock()
	defer f.mu.Unlock()
	if len(f.applies) == 0 {
		return ""
	}
	return f.applies[len(f.applies)-1].Tunnel.AccessToken
}

func TestTunnelSettingsAPIAndRedaction(t *testing.T) {
	srv, localKey, _, _ := newTestPhase1Server(t, false)
	store := srv.cfg.Settings
	ctrl := &fakeRemoteController{status: RemoteStatus{State: "disabled", Addr: localsettings.DefaultRemoteAddr, Tunnel: TunnelStatus{State: "disabled"}}}
	srv.SetRemoteController(ctrl)

	// Local GET includes tunnel view (disabled by default).
	req := httptest.NewRequest(http.MethodGet, "/api/chat/settings", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("get settings status=%d body=%s", rec.Code, rec.Body.String())
	}
	var wrap struct {
		Settings map[string]any `json:"settings"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &wrap); err != nil {
		t.Fatal(err)
	}
	ra := wrap.Settings["remoteAccess"].(map[string]any)
	tunnelView, ok := ra["tunnel"].(map[string]any)
	if !ok || tunnelView["enabled"] != false {
		t.Fatalf("missing/disabled tunnel view: %+v", ra)
	}

	body := `{"remoteAccess":{"enabled":false,"tunnel":{"enabled":true,"relayUrl":"wss://relay.example.com","accessToken":"test-only-access-token"}}}`
	req = httptest.NewRequest(http.MethodPut, "/api/chat/settings", strings.NewReader(body))
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec = httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("put settings status=%d body=%s", rec.Code, rec.Body.String())
	}
	cfg, err := store.RemoteAccess(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if !cfg.Tunnel.Enabled || cfg.Enabled {
		t.Fatal("unexpected config after PUT")
	}
	if cfg.Tunnel.AccessToken != "test-only-access-token" || cfg.Tunnel.Identity == "" || len(cfg.Token) < 32 {
		t.Fatal("missing generated credentials")
	}
	if strings.Contains(rec.Body.String(), cfg.Tunnel.AccessToken) || strings.Contains(rec.Body.String(), cfg.Token) {
		t.Fatal("settings response leaked credentials")
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &wrap); err != nil {
		t.Fatal(err)
	}
	ra = wrap.Settings["remoteAccess"].(map[string]any)
	tunnelView = ra["tunnel"].(map[string]any)
	if tunnelView["enabled"] != true || tunnelView["hasAccessToken"] != true || tunnelView["accessTokenMasked"] != "tes••••oken" {
		t.Fatalf("unexpected tunnel view after enable: %+v", tunnelView)
	}
	if _, exists := tunnelView["accessToken"]; exists {
		t.Fatal("unexpected raw access token field")
	}
	if ctrl.applyCount() == 0 || ctrl.lastAccessToken() != cfg.Tunnel.AccessToken {
		t.Fatalf("remote controller was not applied with persisted config: count=%d", ctrl.applyCount())
	}
	var putResp map[string]any
	if err := json.Unmarshal(rec.Body.Bytes(), &putResp); err != nil {
		t.Fatal(err)
	}
	remotePayload, ok := putResp["remote"].(map[string]any)
	if !ok {
		t.Fatalf("missing remote status in save response: %s", rec.Body.String())
	}
	remoteTunnel, ok := remotePayload["tunnel"].(map[string]any)
	if !ok || remoteTunnel["state"] != "connecting" {
		t.Fatalf("unexpected remote tunnel status: %+v", remotePayload)
	}

	// Invalid config maps to 400 invalid_argument and does not change stored config.
	badBody := `{"remoteAccess":{"tunnel":{"enabled":true,"relayUrl":"http://insecure.example.com"}}}`
	req = httptest.NewRequest(http.MethodPut, "/api/chat/settings", strings.NewReader(badBody))
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec = httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("invalid config status=%d body=%s", rec.Code, rec.Body.String())
	}
	var errResp struct {
		Code string `json:"code"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &errResp); err != nil || errResp.Code != "invalid_argument" {
		t.Fatalf("invalid config error body=%s", rec.Body.String())
	}
	after, _ := store.RemoteAccess(context.Background())
	if after.Tunnel.AccessToken != cfg.Tunnel.AccessToken || after.PublicBaseURL != cfg.PublicBaseURL {
		t.Fatal("failed validation mutated persisted config")
	}

	// Local remote status includes tunnel fields from the controller.
	ctrl.status.Tunnel = TunnelStatus{State: "connected", RelayURL: "wss://relay.example.com", InstanceID: cfg.Tunnel.InstanceID, ConnectedAt: "2026-12-16T08:00:00Z"}
	req = httptest.NewRequest(http.MethodGet, "/api/chat/remote/status", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec = httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("status=%d", rec.Code)
	}
	var statusWrap struct {
		Remote RemoteStatus `json:"remote"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &statusWrap); err != nil {
		t.Fatal(err)
	}
	if statusWrap.Remote.Tunnel.State != "connected" || statusWrap.Remote.Tunnel.ConnectedAt == "" || statusWrap.Remote.State != "disabled" {
		t.Fatalf("unexpected remote status payload: %+v", statusWrap.Remote)
	}
}

func TestRemovedTunnelRoutesAndRemoteScope(t *testing.T) {
	srv, localKey, _, _ := newTestPhase1Server(t, false)
	store := srv.cfg.Settings
	ctrl := &fakeRemoteController{status: RemoteStatus{State: "disabled", Addr: localsettings.DefaultRemoteAddr, Tunnel: TunnelStatus{State: "disabled"}}}
	srv.SetRemoteController(ctrl)

	// Enable tunnel first.
	_, err := store.Update(context.Background(), localsettings.UpdateRequest{RemoteAccess: &localsettings.RemoteAccessUpdateRequest{
		Enabled:       boolPtr(false),
		PublicBaseURL: strPtr("https://relay.example.com"),
		Tunnel: &localsettings.TunnelUpdateRequest{
			Enabled:     boolPtr(true),
			RelayURL:    strPtr("wss://relay.example.com"),
			AccessToken: strPtr("test-only-access-token"),
		},
	}})
	if err != nil {
		t.Fatal(err)
	}
	cfg, _ := store.RemoteAccess(context.Background())
	for _, op := range []string{"reveal", "rotate"} {
		req := httptest.NewRequest(http.MethodPost, "/api/chat/remote/tunnel/secret/"+op, nil)
		req.Header.Set("Authorization", "Bearer "+localKey)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusNotFound {
			t.Fatalf("removed route %s: %d", op, rec.Code)
		}
	}
	// Remote scope: remote settings must omit tunnel; management endpoints 403.
	srv.SetRemoteRuntime(cfg.Token, nil)
	remote := func(method, path, body string) *httptest.ResponseRecorder {
		r := httptest.NewRequest(method, path, strings.NewReader(body))
		r.Header.Set("Authorization", "Bearer "+cfg.Token)
		w := httptest.NewRecorder()
		srv.RemoteHandler().ServeHTTP(w, r)
		return w
	}
	for _, tc := range []struct{ method, path, body string }{
		{http.MethodGet, "/api/chat/remote/status", ""},
		{http.MethodPost, "/api/chat/remote/token/reveal", ""},
		{http.MethodPost, "/api/chat/remote/token/rotate", ""},
		{http.MethodPut, "/api/chat/settings", `{"remoteAccess":{"enabled":false}}`},
	} {
		w := remote(tc.method, tc.path, tc.body)
		if w.Code != http.StatusForbidden {
			t.Fatalf("remote %s %s status=%d want 403 body=%s", tc.method, tc.path, w.Code, w.Body.String())
		}
	}

	// Remote GET settings omits tunnel config; PUT response (if permitted for
	// default model) also omits tunnel.
	w := remote(http.MethodGet, "/api/chat/settings", "")
	if w.Code != http.StatusOK {
		t.Fatalf("remote get settings status=%d body=%s", w.Code, w.Body.String())
	}
	if strings.Contains(w.Body.String(), `"tunnel"`) || strings.Contains(w.Body.String(), cfg.Tunnel.AccessToken) {
		t.Fatal("remote settings leaked tunnel config")
	}
	w = remote(http.MethodPut, "/api/chat/settings", `{"defaultModel":""}`)
	// Empty default model is rejected; use a read-only path response check instead:
	// the 400 doesn't include tunnel info either.
	if strings.Contains(w.Body.String(), `"tunnel"`) || strings.Contains(w.Body.String(), cfg.Tunnel.AccessToken) {
		t.Fatal("remote settings error leaked tunnel config")
	}

}

func boolPtr(v bool) *bool    { return &v }
func strPtr(v string) *string { return &v }

func TestRemoteTokenRevealAndRotateReturnIndependentRelayAndLANPairingURIs(t *testing.T) {
	srv, localKey, _, _ := newTestPhase1Server(t, false)
	store := srv.cfg.Settings
	ctrl := &fakeRemoteController{status: RemoteStatus{State: "listening", Enabled: true, Addr: "0.0.0.0:18789", BoundAddr: "0.0.0.0:18789", Tunnel: TunnelStatus{State: "connected"}}}
	srv.SetRemoteController(ctrl)

	_, err := store.Update(context.Background(), localsettings.UpdateRequest{RemoteAccess: &localsettings.RemoteAccessUpdateRequest{
		Enabled:       boolPtr(true),
		Addr:          strPtr("0.0.0.0:18789"),
		PublicBaseURL: strPtr("https://home.example.com"),
		Tunnel: &localsettings.TunnelUpdateRequest{
			Enabled:  boolPtr(true),
			RelayURL: strPtr("https://relay.example.com"),
		},
	}})
	if err != nil {
		t.Fatal(err)
	}

	req := httptest.NewRequest(http.MethodPost, "/api/chat/remote/token/reveal", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("reveal status=%d body=%s", rec.Code, rec.Body.String())
	}
	if rec.Header().Get("Cache-Control") != "no-store" {
		t.Fatalf("reveal missing Cache-Control no-store")
	}
	var revealed map[string]string
	if err := json.Unmarshal(rec.Body.Bytes(), &revealed); err != nil {
		t.Fatal(err)
	}
	cfg, _ := store.RemoteAccess(t.Context())
	if revealed["relayBaseUrl"] != "https://relay.example.com/i/"+cfg.Tunnel.InstanceID {
		t.Fatalf("relayBaseUrl=%q", revealed["relayBaseUrl"])
	}
	if revealed["lanBaseUrl"] != "https://home.example.com" {
		t.Fatalf("lanBaseUrl=%q", revealed["lanBaseUrl"])
	}
	relay, _ := url.Parse(revealed["relayConnectUrl"])
	lan, _ := url.Parse(revealed["lanConnectUrl"])
	if relay.Query().Get("v") != "2" || relay.Query().Has("token") || !localsettings.IsValidHex64(relay.Query().Get("pair")) || lan.Query().Get("v") != "1" || lan.Query().Get("token") != cfg.Token {
		t.Fatal("incorrect pairing credentials")
	}

	req = httptest.NewRequest(http.MethodPost, "/api/chat/remote/token/rotate", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec = httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("rotate status=%d body=%s", rec.Code, rec.Body.String())
	}
	var rotated map[string]string
	if err := json.Unmarshal(rec.Body.Bytes(), &rotated); err != nil {
		t.Fatal(err)
	}
	if rotated["token"] == revealed["token"] || len(rotated["token"]) < 32 {
		t.Fatalf("rotate did not change token")
	}
	if strings.Contains(rotated["relayConnectUrl"], rotated["token"]) || rotated["relayConnectUrl"] == revealed["relayConnectUrl"] || !strings.Contains(rotated["lanConnectUrl"], rotated["token"]) {
		t.Fatal("incorrect rotated links")
	}
}
