package localsettings

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func newTestSettingsStore(t *testing.T) (*Store, string) {
	t.Helper()
	dir := t.TempDir()
	path := filepath.Join(dir, "config.json")
	store, err := New(context.Background(), dir, path, nil)
	if err != nil {
		t.Fatal(err)
	}
	return store, path
}

func ptr[T any](v T) *T { return &v }

func TestTunnelConfigLegacyCompatibility(t *testing.T) {
	store, path := newTestSettingsStore(t)
	legacy := `{
  "remoteAccess": {
    "enabled": true,
    "addr": "0.0.0.0:18789",
    "token": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "publicBaseUrl": "https://example.com",
    "allowedOrigins": ["https://web.example.com"]
  }
}`
	if err := os.WriteFile(path, []byte(legacy), 0o600); err != nil {
		t.Fatal(err)
	}
	cfg, err := store.Load(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if cfg.RemoteAccess.Tunnel.Enabled || cfg.RemoteAccess.Tunnel.AccessToken != "" {
		t.Fatalf("legacy config should have zero tunnel: %+v", cfg.RemoteAccess.Tunnel)
	}
	view, err := store.Public(context.Background(), "", "")
	if err != nil {
		t.Fatal(err)
	}
	if view.RemoteAccess.Tunnel == nil || view.RemoteAccess.Tunnel.Enabled || view.RemoteAccess.Tunnel.HasAccessToken {
		t.Fatalf("unexpected tunnel view: %+v", view.RemoteAccess.Tunnel)
	}
	raw, _ := os.ReadFile(path)
	var decoded map[string]any
	if err := json.Unmarshal(raw, &decoded); err != nil {
		t.Fatal(err)
	}
	ra := decoded["remoteAccess"].(map[string]any)
	if _, exists := ra["tunnel"]; exists {
		t.Fatalf("zero tunnel should be omitted on disk: %s", string(raw))
	}
}

func TestTunnelConnectURLRequiresTLS(t *testing.T) {
	for _, scheme := range []string{"https", "wss"} {
		got, err := TunnelConnectURL(scheme + "://relay.example:4580/")
		if err != nil || got != "wss://relay.example:4580/tunnel/v2/connect" {
			t.Fatalf("connect URL = %q, err = %v", got, err)
		}
	}
	for _, raw := range []string{"http://relay.example", "ws://127.0.0.1", "ws://localhost", "http://[::1]"} {
		if _, err := TunnelConnectURL(raw); err == nil {
			t.Fatalf("allowed plaintext handshake to %q", raw)
		}
	}
}

func TestTunnelRequiresExplicitRelayURL(t *testing.T) {
	store, _ := newTestSettingsStore(t)
	ctx := t.Context()
	_, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{Tunnel: &TunnelUpdateRequest{Enabled: ptr(true)}}})
	if !errors.Is(err, ErrInvalidRemoteAccess) {
		t.Fatalf("enabling tunnel without relay URL err = %v", err)
	}
	_, err = store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{Tunnel: &TunnelUpdateRequest{
		Enabled:  ptr(true),
		RelayURL: ptr("https://relay.example"),
	}}})
	if err != nil {
		t.Fatal(err)
	}
	cfg, err := store.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	tun := cfg.Tunnel
	if tun.RelayURL != "https://relay.example" || tun.AccessToken != "" || len(tun.InstanceID) != 64 || tun.Identity == "" {
		t.Fatal("missing auto-generated identity")
	}
	if err = ValidateTunnelRuntime(cfg); err != nil {
		t.Fatal(err)
	}
	view, err := store.Public(ctx, "", "")
	if err != nil {
		t.Fatal(err)
	}
	data, _ := json.Marshal(view)
	if strings.Contains(string(data), tun.Identity) {
		t.Fatal("private identity exposed")
	}
	_, err = store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{Tunnel: &TunnelUpdateRequest{RelayURL: ptr("https://another.example")}}})
	if err != nil {
		t.Fatal(err)
	}
	cfg, err = store.RemoteAccess(ctx)
	if err != nil || cfg.Tunnel.InstanceID != tun.InstanceID || cfg.Tunnel.PublicBaseURL != "https://another.example/i/"+tun.InstanceID {
		t.Fatal("changing relay lost identity")
	}
	cfg.Tunnel.InstanceID = strings.Repeat("0", 64)
	if ValidateTunnelRuntime(cfg) == nil {
		t.Fatal("mismatched pin accepted")
	}
}

func TestStoredLegacyTunnelFailsIndependently(t *testing.T) {
	store, path := newTestSettingsStore(t)
	old := `{"remoteAccess":{"enabled":true,"token":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","tunnel":{"enabled":true,"instanceId":"home-pc","relayUrl":"https://relay.example","secret":"obsolete","publicBaseUrl":"https://relay.example/i/home-pc"}}}`
	if err := os.WriteFile(path, []byte(old), 0600); err != nil {
		t.Fatal(err)
	}
	if err := store.InitTunnelIdentity(); err != nil {
		t.Fatal(err)
	}
	if raw, err := os.ReadFile(path); err != nil || string(raw) != old {
		t.Fatal("startup rewrote legacy tunnel configuration", err)
	}
	cfg, err := store.RemoteAccess(t.Context())
	if err != nil || ValidateLANRuntime(cfg) != nil || ValidateTunnelRuntime(cfg) == nil {
		t.Fatal("invalid tunnel affected LAN", err)
	}
	view, err := store.Public(t.Context(), "", "")
	if err != nil || view.RemoteAccess.Tunnel.InstanceID != "" || view.RemoteAccess.Tunnel.PublicBaseURL != "" {
		t.Fatal("exposed stale identity", err)
	}
}

func TestRelayAccessTokenUpdates(t *testing.T) {
	store, _ := newTestSettingsStore(t)
	token := strings.Repeat("x", 24)
	patch := &TunnelUpdateRequest{Enabled: ptr(false), RelayURL: ptr("https://Relay.Example:443/"), AccessToken: ptr(" " + token + " ")}
	req := UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{Tunnel: patch}}
	if _, err := store.Update(t.Context(), req); err != nil {
		t.Fatal(err)
	}
	saved, err := store.Load(t.Context())
	old := saved.RemoteAccess.Tunnel
	if err != nil || old.Enabled || old.AccessToken != token || old.RelayURL != "https://relay.example" || !IsValidHex64(old.InstanceID) {
		t.Fatal("preconfiguration failed", err)
	}
	patch.RelayURL = ptr("https://other.example")
	for _, v := range []*string{nil, ptr(""), ptr("  " + token)} {
		patch.AccessToken = v
		if !errors.Is(validateRemoteSecrets(saved, req), ErrRemoteSecret) {
			t.Fatal("credential redirect allowed")
		}
	}
	patch.AccessToken = ptr(token + "2")
	if err := validateRemoteSecrets(saved, req); err != nil {
		t.Fatal(err)
	}
	patch.AccessToken = nil
	patch.ClearAccessToken = true
	if err := validateRemoteSecrets(saved, req); err != nil {
		t.Fatal(err)
	}
	*patch = TunnelUpdateRequest{Enabled: ptr(true), AccessToken: ptr(" ")}
	if _, err := store.Update(t.Context(), req); err != nil {
		t.Fatal(err)
	}
	for _, v := range []string{"a b", "a\nb", "a\x00b"} {
		patch.AccessToken = ptr(v)
		if _, err := store.Update(t.Context(), req); !errors.Is(err, ErrInvalidRemoteAccess) {
			t.Fatal("invalid token accepted")
		}
	}
	*patch = TunnelUpdateRequest{Enabled: ptr(false), RelayURL: ptr("http://bad"), AccessToken: ptr("bad token")}
	if _, err := store.Update(t.Context(), req); err != nil {
		t.Fatal(err)
	}
	cfg, err := store.RemoteAccess(t.Context())
	if err != nil || cfg.Tunnel != old {
		t.Fatal("disable changed saved fields")
	}
	*patch = TunnelUpdateRequest{AccessToken: ptr(token + "2"), ClearAccessToken: true}
	if _, err := store.Update(t.Context(), req); err != nil {
		t.Fatal(err)
	}
	cfg, err = store.RemoteAccess(t.Context())
	if err != nil || cfg.Tunnel.AccessToken != "" {
		t.Fatal("token not cleared")
	}

	*patch = TunnelUpdateRequest{Enabled: ptr(true), AccessToken: &token}
	if _, err := store.Update(t.Context(), req); err != nil {
		t.Fatal(err)
	}
	*patch = TunnelUpdateRequest{Enabled: ptr(false), RelayURL: ptr(""), ClearAccessToken: true}
	if _, err := store.Update(t.Context(), req); err != nil {
		t.Fatal(err)
	}
	cfg, err = store.RemoteAccess(t.Context())
	old.AccessToken = ""
	if err != nil || cfg.Tunnel != old {
		t.Fatal("disabling with explicit clear should remove only the saved relay token")
	}
}

func TestAllowRemoteTerminalPersistence(t *testing.T) {
	store, _ := newTestSettingsStore(t)
	ctx := t.Context()
	for _, value := range []*bool{nil, ptr(false), ptr(true)} {
		if value != nil {
			if _, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{AllowRemoteTerminal: value}}); err != nil {
				t.Fatal(err)
			}
			// An unrelated remote settings save must preserve an explicit false.
			if _, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{Addr: ptr(DefaultRemoteAddr)}}); err != nil {
				t.Fatal(err)
			}
		}
		cfg, err := store.RemoteAccess(ctx)
		if err != nil {
			t.Fatal(err)
		}
		want := value == nil || *value
		if (cfg.AllowRemoteTerminal == nil) != (value == nil) || cfg.TerminalEnabled() != want {
			t.Fatal("terminal policy changed on disk")
		}
		view, err := store.Public(ctx, "", "")
		if err != nil || view.RemoteAccess.AllowRemoteTerminal == nil || *view.RemoteAccess.AllowRemoteTerminal != want {
			t.Fatalf("wrong effective policy: %v", err)
		}
	}
}
