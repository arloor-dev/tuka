package api

import (
	"context"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/tunnel"
)

func TestPairingIsolationAndRevocation(t *testing.T) {
	s, admin, _, _ := newTestPhase1Server(t, false)
	s.cfg.WorkDataDir = t.TempDir()
	pin := strings.Repeat("c", 64)
	cfg := localsettings.RemoteAccessConfig{Token: strings.Repeat("d", 64), Tunnel: localsettings.TunnelConfig{Enabled: true, E2EE: true, RelayURL: "https://relay.example", InstanceID: pin}}
	s.SetRemoteRuntime(cfg.Token, nil)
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
	if invoke("Bearer "+cfg.Token, true, "capabilities") != 401 || invoke("Tuka-Instance "+cfg.Token, true, "capabilities") != 401 || invoke(auth, false, "capabilities") != 401 {
		t.Fatal("legacy/v2 cross authentication")
	}
	if invoke(auth, true, "capabilities") != 200 || invoke(auth, true, "remote/devices") != 403 {
		t.Fatal("wrong scope")
	}
	data, err := os.ReadFile(s.grantFile())
	if err != nil || strings.Contains(string(data), pair) {
		t.Fatal("invalid grant storage")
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
	s.paired.pending = pin + "." + pair
	s.paired.expires = time.Now().Add(-time.Second)
	if invoke(auth, true, "capabilities") != 401 {
		t.Fatal("expired invitation accepted")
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
	cfg := localsettings.RemoteAccessConfig{Token: strings.Repeat("d", 64), Tunnel: localsettings.TunnelConfig{Enabled: true, E2EE: true, RelayURL: "https://relay.example", InstanceID: strings.Repeat("c", 64)}}
	before := time.Now()
	s.pairingPayload(cfg, 24*time.Hour)
	if wait := time.Until(s.paired.expires); wait < 23*time.Hour || wait > 24*time.Hour+time.Second || s.paired.expires.Before(before.Add(24*time.Hour)) {
		t.Fatalf("long-lived pairing expiry not applied: %v", wait)
	}
}
