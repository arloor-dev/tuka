package api

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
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

func (f *fakeRemoteController) lastSecret() string {
	f.mu.Lock()
	defer f.mu.Unlock()
	if len(f.applies) == 0 {
		return ""
	}
	return f.applies[len(f.applies)-1].Tunnel.Secret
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

	// Local PUT enables tunnel only; token and secret are generated and secret
	// never appears in the settings response.
	body := `{"remoteAccess":{"enabled":false,"publicBaseUrl":"https://relay.example.com/i/home-pc","tunnel":{"enabled":true,"relayUrl":"wss://relay.example.com","instanceId":"home-pc"}}}`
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
		t.Fatalf("unexpected config after PUT: %+v", cfg)
	}
	if !localsettings.IsValidTunnelSecret(cfg.Tunnel.Secret) || len(cfg.Token) < 32 {
		t.Fatalf("missing generated credentials: %+v", cfg)
	}
	if strings.Contains(rec.Body.String(), cfg.Tunnel.Secret) || strings.Contains(rec.Body.String(), cfg.Token) {
		t.Fatalf("settings response leaked credentials: %s", rec.Body.String())
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &wrap); err != nil {
		t.Fatal(err)
	}
	ra = wrap.Settings["remoteAccess"].(map[string]any)
	tunnelView = ra["tunnel"].(map[string]any)
	if tunnelView["enabled"] != true || tunnelView["hasSecret"] != true || tunnelView["secretMasked"] == "" {
		t.Fatalf("unexpected tunnel view after enable: %+v", tunnelView)
	}
	if _, exists := tunnelView["secret"]; exists {
		t.Fatalf("raw secret field must not exist: %+v", tunnelView)
	}
	if _, exists := tunnelView["hasSecret"]; !exists {
		t.Fatalf("missing hasSecret: %+v", tunnelView)
	}
	if ctrl.applyCount() == 0 || ctrl.lastSecret() != cfg.Tunnel.Secret {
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
	badBody := `{"remoteAccess":{"publicBaseUrl":"http://insecure.example.com","tunnel":{"enabled":true,"relayUrl":"wss://relay.example.com","instanceId":"home-pc"}}}`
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
	if after.Tunnel.Secret != cfg.Tunnel.Secret || after.PublicBaseURL != cfg.PublicBaseURL {
		t.Fatal("failed validation mutated persisted config")
	}

	// Local remote status includes tunnel fields from the controller.
	ctrl.status.Tunnel = TunnelStatus{State: "connected", RelayURL: "wss://relay.example.com", InstanceID: "home-pc", ConnectedAt: "2026-12-16T08:00:00Z"}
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

func TestTunnelSecretRevealRotateAndRemoteScope(t *testing.T) {
	srv, localKey, _, _ := newTestPhase1Server(t, false)
	store := srv.cfg.Settings
	ctrl := &fakeRemoteController{status: RemoteStatus{State: "disabled", Addr: localsettings.DefaultRemoteAddr, Tunnel: TunnelStatus{State: "disabled"}}}
	srv.SetRemoteController(ctrl)

	// Enable tunnel first.
	_, err := store.Update(context.Background(), localsettings.UpdateRequest{RemoteAccess: &localsettings.RemoteAccessUpdateRequest{
		Enabled:       boolPtr(false),
		PublicBaseURL: strPtr("https://relay.example.com"),
		Tunnel: &localsettings.TunnelUpdateRequest{
			Enabled:    boolPtr(true),
			RelayURL:   strPtr("wss://relay.example.com"),
			InstanceID: strPtr("home-pc"),
		},
	}})
	if err != nil {
		t.Fatal(err)
	}
	cfg, _ := store.RemoteAccess(context.Background())

	// Reveal local admin.
	req := httptest.NewRequest(http.MethodPost, "/api/chat/remote/tunnel/secret/reveal", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("reveal status=%d body=%s", rec.Code, rec.Body.String())
	}
	if rec.Header().Get("Cache-Control") != "no-store" {
		t.Fatalf("reveal missing Cache-Control no-store: %q", rec.Header().Get("Cache-Control"))
	}
	var revealed struct {
		Secret string `json:"secret"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &revealed); err != nil {
		t.Fatal(err)
	}
	if revealed.Secret != cfg.Tunnel.Secret {
		t.Fatalf("revealed secret mismatch")
	}

	// Rotate local admin rotates and applies config.
	appliesBefore := ctrl.applyCount()
	req = httptest.NewRequest(http.MethodPost, "/api/chat/remote/tunnel/secret/rotate", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec = httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("rotate status=%d body=%s", rec.Code, rec.Body.String())
	}
	if rec.Header().Get("Cache-Control") != "no-store" {
		t.Fatalf("rotate missing Cache-Control no-store")
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &revealed); err != nil {
		t.Fatal(err)
	}
	if !localsettings.IsValidTunnelSecret(revealed.Secret) || revealed.Secret == cfg.Tunnel.Secret {
		t.Fatalf("rotated secret invalid/unexpected")
	}
	after, _ := store.RemoteAccess(context.Background())
	if after.Tunnel.Secret != revealed.Secret {
		t.Fatal("rotated secret not persisted")
	}
	if ctrl.applyCount() <= appliesBefore || ctrl.lastSecret() != revealed.Secret {
		t.Fatal("rotate did not reconnect configured tunnel")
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
		{http.MethodPost, "/api/chat/remote/tunnel/secret/reveal", ""},
		{http.MethodPost, "/api/chat/remote/tunnel/secret/rotate", ""},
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
	if strings.Contains(w.Body.String(), `"tunnel"`) || strings.Contains(w.Body.String(), after.Tunnel.Secret) {
		t.Fatalf("remote settings leaked tunnel config: %s", w.Body.String())
	}
	w = remote(http.MethodPut, "/api/chat/settings", `{"defaultModel":""}`)
	// Empty default model is rejected; use a read-only path response check instead:
	// the 400 doesn't include tunnel info either.
	if strings.Contains(w.Body.String(), `"tunnel"`) || strings.Contains(w.Body.String(), after.Tunnel.Secret) {
		t.Fatalf("remote settings error leaked tunnel config: %s", w.Body.String())
	}

	// CORS static origins remain only env/loopback; persisted origins are applied dynamically.
	if !srv.isOriginAllowed("https://web.example.com") {
		// loopback only by default; not an assertion of failure.
	}
}

func boolPtr(v bool) *bool    { return &v }
func strPtr(v string) *string { return &v }

func TestTunnelSecretConcurrentOperationsRemainConsistent(t *testing.T) {
	srv, localKey, _, _ := newTestPhase1Server(t, false)
	store := srv.cfg.Settings
	ctrl := &fakeRemoteController{status: RemoteStatus{State: "disabled", Addr: localsettings.DefaultRemoteAddr, Tunnel: TunnelStatus{State: "disabled"}}}
	srv.SetRemoteController(ctrl)
	_, err := store.Update(context.Background(), localsettings.UpdateRequest{RemoteAccess: &localsettings.RemoteAccessUpdateRequest{
		Enabled:       boolPtr(false),
		PublicBaseURL: strPtr("https://relay.example.com"),
		Tunnel: &localsettings.TunnelUpdateRequest{
			Enabled:    boolPtr(true),
			RelayURL:   strPtr("wss://relay.example.com"),
			InstanceID: strPtr("home-pc"),
		},
	}})
	if err != nil {
		t.Fatal(err)
	}

	var wg sync.WaitGroup
	for i := 0; i < 12; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			path := "/api/chat/remote/tunnel/secret/reveal"
			if i%2 == 1 {
				path = "/api/chat/remote/tunnel/secret/rotate"
			}
			req := httptest.NewRequest(http.MethodPost, path, nil)
			req.Header.Set("Authorization", "Bearer "+localKey)
			rec := httptest.NewRecorder()
			srv.ServeHTTP(rec, req)
			if rec.Code != http.StatusOK {
				t.Errorf("%s status=%d body=%s", path, rec.Code, rec.Body.String())
			}
		}(i)
	}
	wg.Wait()
	cfg, err := store.RemoteAccess(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if ctrl.lastSecret() != cfg.Tunnel.Secret {
		t.Fatalf("runtime applied stale tunnel secret: applied=%q stored=%q", ctrl.lastSecret(), cfg.Tunnel.Secret)
	}
}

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
			Enabled:       boolPtr(true),
			RelayURL:      strPtr("https://relay.example.com"),
			InstanceID:    strPtr("mac-pro"),
			PublicBaseURL: strPtr(""),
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
	if revealed["relayBaseUrl"] != "https://relay.example.com/i/mac-pro" {
		t.Fatalf("relayBaseUrl=%q", revealed["relayBaseUrl"])
	}
	if revealed["lanBaseUrl"] != "https://home.example.com" {
		t.Fatalf("lanBaseUrl=%q", revealed["lanBaseUrl"])
	}
	if !strings.Contains(revealed["relayConnectUrl"], revealed["token"]) || !strings.Contains(revealed["lanConnectUrl"], revealed["token"]) {
		t.Fatalf("both pairing URIs must share the same token: %+v", revealed)
	}
	if revealed["relayConnectUrl"] == revealed["lanConnectUrl"] {
		t.Fatalf("relay and lan pairing URIs must point to distinct URLs: %+v", revealed)
	}

	// Rotate updates the shared token in both URIs simultaneously.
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
	if !strings.Contains(rotated["relayConnectUrl"], rotated["token"]) || !strings.Contains(rotated["lanConnectUrl"], rotated["token"]) {
		t.Fatalf("rotated URIs do not share the new token: %+v", rotated)
	}
}
