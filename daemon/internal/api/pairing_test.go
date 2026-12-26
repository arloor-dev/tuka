package api

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/mcpclient"
	"github.com/arloor/tuka/daemon/internal/tunnel"
)

func TestPairingIsolationAndRevocation(t *testing.T) {
	s, admin, _, _ := newTestPhase1Server(t, false)
	s.cfg.WorkDataDir = t.TempDir()
	cfg := pairingConfig(t, s)
	pin := cfg.Tunnel.InstanceID
	s.SetRemoteRuntime(cfg.Token, nil)
	old, _ := url.Parse(s.pairingPayload(cfg, DefaultPairingTTL)["connectUrl"])
	link := s.pairingPayload(cfg, DefaultPairingTTL)["connectUrl"]
	u, err := url.Parse(link)
	if err != nil || u.Query().Get("v") != "2" || strings.Contains(link, cfg.Token) {
		t.Fatal("invalid v2 pair link")
	}
	pair := u.Query().Get("pair")
	auth := "Bearer t2." + pin + "." + pair + "." + strings.Repeat("e", 64)
	invoke := func(value string, encrypted bool, path string) int {
		req := httptest.NewRequest("GET", "https://tuka.invalid/api/chat/"+path, nil)
		if encrypted {
			req = req.WithContext(context.WithValue(req.Context(), tunnel.DeviceIDKey{}, pin))
		}
		req.Header.Set("Authorization", value)
		rec := httptest.NewRecorder()
		s.RemoteHandler().ServeHTTP(rec, req)
		return rec.Code
	}
	if invoke(strings.Replace(auth, pair, old.Query().Get("pair"), 1), true, "capabilities") != 401 {
		t.Fatal("replaced invitation accepted")
	}
	if invoke("Bearer "+cfg.Token, true, "capabilities") != 401 || invoke("Tuka-Instance "+cfg.Token, true, "capabilities") != 401 || invoke(auth, false, "capabilities") != 401 {
		t.Fatal("LAN/V2 cross authentication")
	}
	if invoke(auth, true, "capabilities") != 200 || invoke(auth, true, "remote/devices") != 403 {
		t.Fatal("wrong scope")
	}
	data, err := os.ReadFile(s.grantFile())
	if err != nil || strings.Contains(string(data), pair) {
		t.Fatal("invalid grant storage")
	}
	var deviceLease asyncLease
	for _, lease := range s.paired.leases {
		deviceLease = lease
	}
	if deviceLease.done == nil || s.asyncRevocation(deviceLease.ref) != deviceLease.done {
		t.Fatal("missing post-request lease")
	}
	s.paired.grants = nil
	if invoke(auth, true, "capabilities") != 200 || invoke(auth[:len(auth)-1]+"f", true, "capabilities") != 401 {
		t.Fatal("lost grant or allowed replay")
	}
	for id := range s.paired.grants {
		req := httptest.NewRequest(http.MethodDelete, "/api/chat/remote/devices/"+id, nil)
		req.Header.Set("Authorization", "Bearer "+admin)
		rec := httptest.NewRecorder()
		s.ServeHTTP(rec, req)
		if rec.Code != 200 {
			t.Fatal(rec.Code)
		}
	}
	if invoke(auth, true, "capabilities") != 401 {
		t.Fatal("revoked device still allowed")
	}
	select {
	case <-deviceLease.done:
	default:
		t.Fatal("device tasks outlived revocation")
	}
	if s.asyncRevocation(deviceLease.ref) != nil {
		t.Fatal("stale parked question lease")
	}
	s.paired.pending = pin + "." + pair
	s.paired.expires = time.Now().Add(-time.Second)
	if invoke(auth, true, "capabilities") != 401 {
		t.Fatal("expired invitation accepted")
	}
}

func TestRelayPairedManagement(t *testing.T) {
	s, _, _, _ := newTestPhase1Server(t, false)
	s.cfg.WorkDataDir = t.TempDir()
	s.cfg.MCP = mcpclient.New(t.TempDir() + "/data")
	defer s.cfg.MCP.Close(context.Background())
	s.cfg.UserHeader = "X-Custom-User"
	s.cfg.Runtimes = map[string]ModelRuntime{"deepseek": {}}
	s.SetRemoteController(&fakeRemoteController{status: RemoteStatus{State: "disabled"}})
	cfg := pairingConfig(t, s)
	pin := cfg.Tunnel.InstanceID
	s.SetRemoteRuntime(cfg.Token, nil)
	for _, client := range []string{"Desktop", "Android", "Web", "Unknown", ""} {
		t.Run("client="+client, func(t *testing.T) {
			link, err := url.Parse(s.pairingPayload(cfg, DefaultPairingTTL)["connectUrl"])
			if err != nil {
				t.Fatal(err)
			}
			auth := "Bearer t2." + pin + "." + link.Query().Get("pair") + "." + strings.Repeat("d", 64)
			send := func(method, path, body string, headers http.Header, want int) []byte {
				t.Helper()
				req := httptest.NewRequest(method, "https://tuka.invalid/api/chat/"+path, strings.NewReader(body))
				req = req.WithContext(context.WithValue(req.Context(), tunnel.DeviceIDKey{}, pin))
				req.Header.Set("Authorization", auth)
				for k, values := range headers {
					for _, v := range values {
						req.Header.Add(k, v)
					}
				}
				rec := httptest.NewRecorder()
				s.RemoteHandler().ServeHTTP(rec, req)
				if rec.Code != want {
					t.Fatalf("%s %s status=%d want %d", method, path, rec.Code, want)
				}
				return rec.Body.Bytes()
			}
			// Ambiguous credentials must not consume the single-use invitation.
			for _, key := range []string{defaultUserHeader, s.cfg.UserHeader, "Authorization"} {
				send("GET", "capabilities", "", http.Header{key: {"local"}}, 401)
			}
			for _, suffix := range []string{"?ticket=test", "?token=test"} {
				send("GET", "capabilities"+suffix, "", nil, 401)
			}
			if s.paired.pending == "" {
				t.Fatal("invalid request consumed the invitation")
			}
			h := http.Header{}
			if client != "" {
				h.Set("X-Tuka-Client", client)
			}
			var caps struct{ Permissions, Features map[string]bool }
			if err := json.Unmarshal(send("GET", "capabilities", "", h, 200), &caps); err != nil {
				t.Fatal(err)
			}
			for _, key := range []string{"editSettings", "browseDirectories", "manageRemoteAccess"} {
				if !caps.Permissions[key] {
					t.Fatalf("missing permission %q", key)
				}
			}
			if caps.Permissions["manageMcp"] || !caps.Features["mcpTools"] {
				t.Fatal("paired clients may use MCP but cannot manage it")
			}
			send("GET", "mcp/servers", "", nil, 403)
			send("POST", "mcp/servers/import", "invalid", nil, 403)
			// Reload persisted grants without a client label, as after an upgrade.
			s.paired.grants = nil
			send("GET", "workspace/directories", "", nil, 200)
			send("GET", "remote/status", "", nil, 200)
			send("GET", "remote/devices", "", nil, 403)
			for id := range s.paired.grants {
				send("DELETE", "remote/devices/"+id, "", nil, 403)
				break
			}
			send("POST", "remote/token/reveal", "", nil, 403)
			send("POST", "remote/token/rotate", "", nil, 403)
			current, err := s.cfg.Settings.RemoteAccess(t.Context())
			if err != nil || current.Token != cfg.Token {
				t.Fatal("denied rotation changed the shared credential")
			}
			var before struct{ Settings localsettings.PublicView }
			if err := json.Unmarshal(send("GET", "settings", "", nil, 200), &before); err != nil || before.Settings.Revision == "" {
				t.Fatalf("read settings: %v", err)
			}
			if tunnel := before.Settings.RemoteAccess.Tunnel; tunnel == nil || len(tunnel.Devices) != 0 {
				t.Fatal("expected tunnel settings without the device list")
			}
			body := `{"memory":{"enabled":` + strconv.FormatBool(!before.Settings.Memory.Enabled) + `}}`
			match := http.Header{"If-Match": {before.Settings.Revision}}
			send("PUT", "settings", body, nil, 409)
			send("PUT", "settings", body, match, 200)
			send("PUT", "settings", body, match, 409)
			const model = `{"defaultModel":"deepseek"}`
			send("PUT", "settings", model, match, 409)
			send("PUT", "settings", `{"defaultModel":"deepseek","memory":{"enabled":true}}`, nil, 409)
			send("PUT", "settings", model, nil, 200)
		})
	}
}

func TestParsePairingTTL(t *testing.T) {
	for _, tc := range []struct {
		raw     string
		want    time.Duration
		wantErr bool
	}{
		{"5m", 5 * time.Minute, false},
		{"24h", 24 * time.Hour, false},
		{"1m", time.Minute, false},
		{"720h", 30 * 24 * time.Hour, false},
		{"30s", 0, true},
		{"721h", 0, true},
		{"forever", 0, true},
		{"", 0, true},
	} {
		got, err := ParsePairingTTL(tc.raw)
		if (err != nil) != tc.wantErr || (!tc.wantErr && got != tc.want) {
			t.Fatalf("ParsePairingTTL(%q) = %v, %v", tc.raw, got, err)
		}
	}
	s, _, _, _ := newTestPhase1Server(t, false)
	cfg := pairingConfig(t, s)
	before := time.Now()
	s.pairingPayload(cfg, 24*time.Hour)
	if wait := time.Until(s.paired.expires); wait < 23*time.Hour || wait > 24*time.Hour+time.Second || s.paired.expires.Before(before.Add(24*time.Hour)) {
		t.Fatalf("long-lived pairing expiry not applied: %v", wait)
	}
}

func pairingConfig(t *testing.T, s *Server) localsettings.RemoteAccessConfig {
	t.Helper()
	if _, err := s.cfg.Settings.Update(t.Context(), localsettings.UpdateRequest{RemoteAccess: &localsettings.RemoteAccessUpdateRequest{Tunnel: &localsettings.TunnelUpdateRequest{Enabled: boolPtr(true), RelayURL: strPtr("https://relay.example")}}}); err != nil {
		t.Fatal(err)
	}
	cfg, err := s.cfg.Settings.RemoteAccess(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	return cfg
}
