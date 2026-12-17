package localsettings

import (
	"context"
	"encoding/json"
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
	if cfg.RemoteAccess.Tunnel.Enabled || cfg.RemoteAccess.Tunnel.Secret != "" {
		t.Fatalf("legacy config should have zero tunnel: %+v", cfg.RemoteAccess.Tunnel)
	}
	view, err := store.Public(context.Background(), "", "")
	if err != nil {
		t.Fatal(err)
	}
	if view.RemoteAccess.Tunnel == nil || view.RemoteAccess.Tunnel.Enabled || view.RemoteAccess.Tunnel.HasSecret {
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

func TestTunnelFourSwitchCombinationsAndCredentialGeneration(t *testing.T) {
	ctx := context.Background()
	store, _ := newTestSettingsStore(t)

	// 1. Only tunnel enabled; token + secret generated, TCP disabled.
	_, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Enabled:       ptr(false),
		PublicBaseURL: ptr("https://relay.example.com"),
		Tunnel: &TunnelUpdateRequest{
			Enabled:    ptr(true),
			RelayURL:   ptr("wss://relay.example.com/"),
			InstanceID: ptr("home-pc"),
		},
	}})
	if err != nil {
		t.Fatal(err)
	}
	cfg, err := store.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if cfg.Enabled || !cfg.Tunnel.Enabled {
		t.Fatalf("unexpected switches: %+v", cfg)
	}
	if len(cfg.Token) < 32 || !IsValidTunnelSecret(cfg.Tunnel.Secret) {
		t.Fatalf("credentials missing/invalid: %+v", cfg)
	}
	if cfg.Token == cfg.Tunnel.Secret {
		t.Fatal("tunnel secret must differ from token")
	}
	if cfg.Tunnel.RelayURL != "wss://relay.example.com" {
		t.Fatalf("relay url not normalized: %q", cfg.Tunnel.RelayURL)
	}
	if cfg.PublicBaseURL != "https://relay.example.com" {
		t.Fatalf("public base url: %q", cfg.PublicBaseURL)
	}

	// Public view must never expose raw token or secret.
	view, err := store.Public(ctx, "", "")
	if err != nil {
		t.Fatal(err)
	}
	if !view.RemoteAccess.Tunnel.Enabled || !view.RemoteAccess.Tunnel.HasSecret || view.RemoteAccess.Tunnel.SecretMasked == "" {
		t.Fatalf("unexpected tunnel view: %+v", view.RemoteAccess.Tunnel)
	}
	encoded, _ := json.Marshal(view)
	if strings.Contains(string(encoded), cfg.Token) || strings.Contains(string(encoded), cfg.Tunnel.Secret) {
		t.Fatalf("public view leaked credentials: %s", string(encoded))
	}

	// 2. TCP only enabled: conflict with publicBaseUrl tunnel rules not applied.
	store2, _ := newTestSettingsStore(t)
	_, err = store2.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Enabled:       ptr(true),
		Addr:          ptr("0.0.0.0:18789"),
		PublicBaseURL: ptr("http://192.168.1.2:18789"),
	}})
	if err != nil {
		t.Fatal(err)
	}
	cfg2, _ := store2.RemoteAccess(ctx)
	if !cfg2.Enabled || cfg2.Tunnel.Enabled || len(cfg2.Token) < 32 || cfg2.Tunnel.Secret != "" {
		t.Fatalf("unexpected tcp-only config: %+v", cfg2)
	}

	// 3. Both enabled.
	_, err = store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{Enabled: ptr(true)}})
	if err != nil {
		t.Fatal(err)
	}
	cfgBoth, _ := store.RemoteAccess(ctx)
	if !cfgBoth.Enabled || !cfgBoth.Tunnel.Enabled {
		t.Fatalf("expected both enabled: %+v", cfgBoth)
	}

	// 4. Disable both: credentials retained on disk.
	_, err = store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Enabled: ptr(false),
		Tunnel:  &TunnelUpdateRequest{Enabled: ptr(false)},
	}})
	if err != nil {
		t.Fatal(err)
	}
	cfgOff, _ := store.RemoteAccess(ctx)
	if cfgOff.Enabled || cfgOff.Tunnel.Enabled {
		t.Fatalf("expected both disabled: %+v", cfgOff)
	}
	if cfgOff.Token != cfgBoth.Token || cfgOff.Tunnel.Secret != cfgBoth.Tunnel.Secret {
		t.Fatal("disabling must preserve stored credentials")
	}
}

func TestTunnelValidationRejectsAndDoesNotPersist(t *testing.T) {
	ctx := context.Background()
	store, path := newTestSettingsStore(t)
	// Establish a valid baseline.
	_, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Enabled:       ptr(false),
		PublicBaseURL: ptr("https://relay.example.com"),
		Tunnel: &TunnelUpdateRequest{
			Enabled:    ptr(true),
			RelayURL:   ptr("wss://relay.example.com"),
			InstanceID: ptr("home-pc"),
		},
	}})
	if err != nil {
		t.Fatal(err)
	}
	before, _ := os.ReadFile(path)
	base, _ := store.RemoteAccess(ctx)

	bad := []RemoteAccessUpdateRequest{
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{RelayURL: ptr("ws://relay.example.com")}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{RelayURL: ptr("http://relay.example.com")}},
		{Tunnel: &TunnelUpdateRequest{RelayURL: ptr("ws://127.0.0.1:4580")}},
		{Tunnel: &TunnelUpdateRequest{RelayURL: ptr("http://localhost:4580")}},
		{Tunnel: &TunnelUpdateRequest{RelayURL: ptr("ws://[::1]:4580")}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{RelayURL: ptr("wss://relay.example.com/path")}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{RelayURL: ptr("wss://user:pass@relay.example.com")}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{RelayURL: ptr("wss://relay.example.com?a=1")}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{RelayURL: ptr("wss://relay.example.com#frag")}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{RelayURL: ptr("wss://")}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{InstanceID: ptr("api")}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{InstanceID: ptr("healthz")}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{InstanceID: ptr("bad id")}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{InstanceID: ptr(strings.Repeat("a", 65))}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{Secret: ptr("not-hex")}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{Secret: ptr(strings.ToUpper(base.Tunnel.Secret))}},
		{PublicBaseURL: ptr("https://relay.example.com"), Tunnel: &TunnelUpdateRequest{Secret: ptr(base.Token)}},
		{PublicBaseURL: ptr("http://relay.example.com"), Tunnel: &TunnelUpdateRequest{}},
		{PublicBaseURL: ptr("https://relay.example.com/i/other-pc"), Tunnel: &TunnelUpdateRequest{}},
		{PublicBaseURL: ptr("https://relay.example.com?x=1"), Tunnel: &TunnelUpdateRequest{}},
		{PublicBaseURL: ptr("https://relay.example.com#x"), Tunnel: &TunnelUpdateRequest{}},
	}
	for i, patch := range bad {
		p := patch
		_, err := store.Update(ctx, UpdateRequest{RemoteAccess: &p})
		if err == nil {
			t.Fatalf("case %d expected validation error for %+v", i, patch)
		}
		if err.Error() == "" {
			t.Fatalf("case %d: empty error", i)
		}
		after, _ := os.ReadFile(path)
		if string(after) != string(before) {
			t.Fatalf("case %d persisted config despite validation failure", i)
		}
	}

	// Allowed variants: HTTPS relay + loopback http publicBaseURL + /i/<id> path.
	_, err = store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		PublicBaseURL: ptr("http://127.0.0.1:8080/i/home-pc/"),
		Tunnel: &TunnelUpdateRequest{
			Enabled:    ptr(true),
			RelayURL:   ptr("https://127.0.0.1:4580/"),
			InstanceID: ptr("home-pc"),
		},
	}})
	if err != nil {
		t.Fatalf("loopback dev config rejected: %v", err)
	}
	cfg, _ := store.RemoteAccess(ctx)
	if cfg.PublicBaseURL != "http://127.0.0.1:8080/i/home-pc" {
		t.Fatalf("public base url not normalized: %q", cfg.PublicBaseURL)
	}
}

func TestTunnelConnectURLRequiresTLS(t *testing.T) {
	for _, scheme := range []string{"https", "wss"} {
		got, err := TunnelConnectURL(scheme + "://relay.example:4580/")
		if err != nil || got != "wss://relay.example:4580/tunnel/v1/connect" {
			t.Fatalf("connect URL = %q, err = %v", got, err)
		}
	}
	for _, raw := range []string{"http://relay.example", "ws://127.0.0.1", "ws://localhost", "http://[::1]"} {
		if _, err := TunnelConnectURL(raw); err == nil {
			t.Fatalf("allowed plaintext handshake to %q", raw)
		}
	}
}

func TestTunnelPreconfigureWhileDisabled(t *testing.T) {
	ctx := t.Context()
	store, _ := newTestSettingsStore(t)
	old, err := store.EnsureTunnelSecret(ctx)
	if err != nil {
		t.Fatal(err)
	}
	secret := strings.Repeat("b", 64)
	_, err = store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Enabled:       ptr(false),
		PublicBaseURL: ptr("https://example.com/i/desk"),
		Tunnel: &TunnelUpdateRequest{
			Enabled:    ptr(false),
			RelayURL:   ptr("wss://example.com/"),
			InstanceID: ptr("desk"),
			Secret:     &secret,
		},
	}})
	if err != nil {
		t.Fatal(err)
	}
	cfg, err := store.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if cfg.Tunnel.Enabled || cfg.Tunnel.RelayURL != "wss://example.com" || cfg.Tunnel.InstanceID != "desk" ||
		cfg.Tunnel.Secret != secret || cfg.Tunnel.Secret == old.Tunnel.Secret {
		t.Fatal("saving a disabled tunnel lost the preconfigured endpoint or imported secret")
	}
	_, err = store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Tunnel: &TunnelUpdateRequest{Enabled: ptr(true)},
	}})
	if err != nil {
		t.Fatal(err)
	}
	enabled, err := store.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if !enabled.Tunnel.Enabled || enabled.Tunnel.Secret != secret {
		t.Fatal("enabling the tunnel did not reuse the imported secret")
	}
}

func TestTunnelDisableAlwaysSaves(t *testing.T) {
	ctx := context.Background()
	store, path := newTestSettingsStore(t)
	stale := `{
  "remoteAccess": {
    "enabled": false,
    "publicBaseUrl": "http://bad.example.com/weird",
    "tunnel": {
      "enabled": true,
      "relayUrl": "http://bad.example.com/path",
      "instanceId": "bad id!",
      "secret": "not-hex"
    }
  }
}`
	if err := os.WriteFile(path, []byte(stale), 0o600); err != nil {
		t.Fatal(err)
	}
	_, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Tunnel: &TunnelUpdateRequest{Enabled: ptr(false)},
	}})
	if err != nil {
		t.Fatalf("disabling tunnel with stale invalid fields should save: %v", err)
	}
	cfg, _ := store.RemoteAccess(ctx)
	if cfg.Tunnel.Enabled {
		t.Fatalf("tunnel should be disabled: %+v", cfg)
	}
}

func TestEnsureAndRotateTunnelSecret(t *testing.T) {
	ctx := context.Background()
	store, _ := newTestSettingsStore(t)
	cfg, err := store.EnsureTunnelSecret(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if !IsValidTunnelSecret(cfg.Tunnel.Secret) {
		t.Fatalf("invalid ensured secret: %q", cfg.Tunnel.Secret)
	}
	again, err := store.EnsureTunnelSecret(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if again.Tunnel.Secret != cfg.Tunnel.Secret {
		t.Fatal("EnsureTunnelSecret should keep existing valid secret")
	}
	rotated, err := store.RotateTunnelSecret(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if !IsValidTunnelSecret(rotated.Tunnel.Secret) || rotated.Tunnel.Secret == cfg.Tunnel.Secret {
		t.Fatal("RotateTunnelSecret did not generate a fresh secret")
	}
	if rotated.Tunnel.Secret == rotated.Token {
		t.Fatal("rotated secret must differ from token")
	}
	loaded, err := store.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if loaded.Tunnel.Secret != rotated.Tunnel.Secret {
		t.Fatal("rotated secret was not persisted")
	}
}

func TestValidateTunnelRuntime(t *testing.T) {
	cfg := RemoteAccessConfig{
		Token:         strings.Repeat("t", 64),
		PublicBaseURL: "https://relay.example.com/i/home-pc",
		Tunnel: TunnelConfig{
			Enabled:    true,
			RelayURL:   "wss://relay.example.com",
			InstanceID: "home-pc",
			Secret:     strings.Repeat("b", 64),
		},
	}
	if err := ValidateTunnelRuntime(cfg); err != nil {
		t.Fatalf("valid config rejected: %v", err)
	}
	cfg.Tunnel.Secret = cfg.Token
	if err := ValidateTunnelRuntime(cfg); err == nil {
		t.Fatal("secret equal to token must fail")
	}
	cfg.Tunnel.Secret = strings.Repeat("b", 64)
	cfg.Tunnel.Enabled = false
	if err := ValidateTunnelRuntime(cfg); err != nil {
		t.Fatalf("disabled tunnel should skip runtime validation: %v", err)
	}
}

func TestTunnelExplicitDisableIgnoresInvalidReplacementFields(t *testing.T) {
	ctx := context.Background()
	store, _ := newTestSettingsStore(t)
	_, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Enabled:       ptr(false),
		PublicBaseURL: ptr("https://relay.example.com"),
		Tunnel: &TunnelUpdateRequest{
			Enabled:    ptr(true),
			RelayURL:   ptr("wss://relay.example.com"),
			InstanceID: ptr("home-pc"),
		},
	}})
	if err != nil {
		t.Fatal(err)
	}
	base, _ := store.RemoteAccess(ctx)
	// Explicit disable ignores malformed replacement drafts and keeps valid creds.
	_, err = store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Tunnel: &TunnelUpdateRequest{
			Enabled:    ptr(false),
			RelayURL:   ptr("wss://user:pass@evil.example.com/path?x=1"),
			InstanceID: ptr("bad id!"),
			Secret:     ptr("not-hex"),
		},
	}})
	if err != nil {
		t.Fatalf("explicit disable should not fail on invalid replacement fields: %v", err)
	}
	cfg, _ := store.RemoteAccess(ctx)
	if cfg.Tunnel.Enabled {
		t.Fatal("tunnel should be disabled")
	}
	if cfg.Tunnel.RelayURL != base.Tunnel.RelayURL || cfg.Tunnel.InstanceID != base.Tunnel.InstanceID || cfg.Tunnel.Secret != base.Tunnel.Secret {
		t.Fatalf("explicit disable replaced valid credentials: got %+v want %+v", cfg.Tunnel, base.Tunnel)
	}

	// Stale invalid persisted fields are sanitized while disabling.
	store2, path2 := newTestSettingsStore(t)
	stale := `{"remoteAccess":{"enabled":false,"token":"` + strings.Repeat("a", 64) + `","tunnel":{"enabled":true,"relayUrl":"wss://u:p@bad.example.com/?x=1","instanceId":"bad id","secret":"not-hex"}}}`
	if err := os.WriteFile(path2, []byte(stale), 0o600); err != nil {
		t.Fatal(err)
	}
	_, err = store2.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Tunnel: &TunnelUpdateRequest{Enabled: ptr(false)},
	}})
	if err != nil {
		t.Fatalf("disabling stale invalid config failed: %v", err)
	}
	cfg2, _ := store2.RemoteAccess(ctx)
	if cfg2.Tunnel.Enabled || cfg2.Tunnel.RelayURL != "" || cfg2.Tunnel.InstanceID != "" || cfg2.Tunnel.Secret != "" {
		t.Fatalf("stale invalid tunnel fields were not sanitized: %+v", cfg2.Tunnel)
	}
}

func TestTunnelIndependentPublicBaseURLCoexistsWithLANAndAutoFollowsInstanceID(t *testing.T) {
	ctx := context.Background()
	store, _ := newTestSettingsStore(t)

	// Enable both public relay (leaving tunnel.publicBaseUrl empty for auto-derive)
	// and LAN listener with an HTTP LAN address.
	_, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Enabled:       ptr(true),
		Addr:          ptr("0.0.0.0:18789"),
		PublicBaseURL: ptr("http://192.168.1.10:18789"),
		Tunnel: &TunnelUpdateRequest{
			Enabled:       ptr(true),
			RelayURL:      ptr("https://relay.example.com/"),
			InstanceID:    ptr("home-pc"),
			PublicBaseURL: ptr(""),
		},
	}})
	if err != nil {
		t.Fatalf("simultaneous relay + lan save failed: %v", err)
	}
	cfg, err := store.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if cfg.PublicBaseURL != "http://192.168.1.10:18789" {
		t.Fatalf("lan publicBaseUrl=%q want http://192.168.1.10:18789", cfg.PublicBaseURL)
	}
	if cfg.Tunnel.PublicBaseURL != "https://relay.example.com/i/home-pc" {
		t.Fatalf("auto-derived tunnel publicBaseUrl=%q want https://relay.example.com/i/home-pc", cfg.Tunnel.PublicBaseURL)
	}
	if err := ValidateTunnelRuntime(cfg); err != nil {
		t.Fatalf("ValidateTunnelRuntime rejected coexisting config: %v", err)
	}

	// Updating instanceId automatically updates the auto-derived tunnel publicBaseUrl.
	_, err = store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Enabled:       ptr(false),
		PublicBaseURL: ptr("http://192.168.1.10:18789"),
		Tunnel: &TunnelUpdateRequest{
			Enabled:       ptr(true),
			RelayURL:      ptr("https://relay.example.com"),
			InstanceID:    ptr("mac-mini"),
			PublicBaseURL: ptr("https://relay.example.com/i/home-pc"),
		},
	}})
	if err != nil {
		t.Fatalf("updating instanceId failed: %v", err)
	}
	cfg2, err := store.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if cfg2.Tunnel.PublicBaseURL != "https://relay.example.com/i/mac-mini" {
		t.Fatalf("tunnel publicBaseUrl did not follow instanceId: %q", cfg2.Tunnel.PublicBaseURL)
	}
	if err := ValidateTunnelRuntime(cfg2); err != nil {
		t.Fatalf("ValidateTunnelRuntime rejected updated config: %v", err)
	}
}

func TestZeroConfigRelayIdentity(t *testing.T) {
	store, _ := newTestSettingsStore(t)
	ctx := t.Context()
	_, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{Tunnel: &TunnelUpdateRequest{Enabled: ptr(true)}}})
	if err != nil {
		t.Fatal(err)
	}
	cfg, err := store.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	tun := cfg.Tunnel
	if !tun.E2EE || tun.RelayURL != DefaultRelayURL || tun.Secret != "" || len(tun.InstanceID) != 64 || tun.Identity == "" {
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
	_, err = store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{Tunnel: &TunnelUpdateRequest{E2EE: ptr(false)}}})
	if err == nil {
		t.Fatal("silent downgrade")
	}
}

func TestTunnelExplicitUpgradeFromV1ToV2(t *testing.T) {
	ctx := t.Context()

	// Helper to create an active V1 store alongside an active LAN listener.
	setupV1 := func(t *testing.T) *Store {
		t.Helper()
		store, _ := newTestSettingsStore(t)
		_, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
			Enabled:       ptr(true),
			Addr:          ptr("0.0.0.0:18789"),
			PublicBaseURL: ptr("http://192.168.1.10:18789"),
			Tunnel: &TunnelUpdateRequest{
				Enabled:       ptr(true),
				RelayURL:      ptr("https://self.example.com"),
				InstanceID:    ptr("home-pc"),
				PublicBaseURL: ptr(""),
			},
		}})
		if err != nil {
			t.Fatalf("setup v1 failed: %v", err)
		}
		return store
	}

	// 1. Clearing instanceId without explicit e2ee=true must reject instead of silently upgrading.
	store := setupV1(t)
	if _, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Tunnel: &TunnelUpdateRequest{
			Enabled:    ptr(true),
			RelayURL:   ptr("https://self.example.com"),
			InstanceID: ptr(""),
		},
	}}); err == nil {
		t.Fatal("clearing v1 instanceId without e2ee=true should fail validation")
	}
	stillV1, err := store.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if stillV1.Tunnel.E2EE || stillV1.Tunnel.InstanceID != "home-pc" || !IsValidTunnelSecret(stillV1.Tunnel.Secret) {
		t.Fatalf("failed v1 edit should not mutate config: %+v", stillV1.Tunnel)
	}

	// 2. Explicit upgrade to official relay clears secret, generates identity, and keeps LAN untouched.
	if _, err := store.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Tunnel: &TunnelUpdateRequest{
			E2EE:          ptr(true),
			Enabled:       ptr(true),
			RelayURL:      ptr(""),
			PublicBaseURL: ptr(""),
		},
	}}); err != nil {
		t.Fatalf("upgrade to official v2 failed: %v", err)
	}
	upgraded, err := store.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if !upgraded.Enabled || upgraded.Addr != "0.0.0.0:18789" || upgraded.PublicBaseURL != "http://192.168.1.10:18789" {
		t.Fatalf("upgrade modified LAN settings: %+v", upgraded)
	}
	if !upgraded.Tunnel.E2EE || !upgraded.Tunnel.Enabled || upgraded.Tunnel.RelayURL != DefaultRelayURL ||
		upgraded.Tunnel.Secret != "" || len(upgraded.Tunnel.InstanceID) != 64 || upgraded.Tunnel.Identity == "" ||
		upgraded.Tunnel.PublicBaseURL != DefaultRelayURL+"/i/"+upgraded.Tunnel.InstanceID {
		t.Fatalf("unexpected upgraded official v2 tunnel: %+v", upgraded.Tunnel)
	}
	if err := ValidateTunnelRuntime(upgraded); err != nil {
		t.Fatalf("upgraded official v2 failed runtime validation: %v", err)
	}

	// 3. Explicit upgrade keeping self-hosted relay preserves its URL and derives /i/<id>.
	storeSelf := setupV1(t)
	if _, err := storeSelf.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Tunnel: &TunnelUpdateRequest{
			E2EE:          ptr(true),
			Enabled:       ptr(true),
			RelayURL:      ptr("https://self.example.com"),
			PublicBaseURL: ptr(""),
		},
	}}); err != nil {
		t.Fatalf("upgrade keeping self-hosted relay failed: %v", err)
	}
	selfCfg, err := storeSelf.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if !selfCfg.Tunnel.E2EE || selfCfg.Tunnel.RelayURL != "https://self.example.com" ||
		selfCfg.Tunnel.Secret != "" || selfCfg.Tunnel.PublicBaseURL != "https://self.example.com/i/"+selfCfg.Tunnel.InstanceID {
		t.Fatalf("unexpected self-hosted v2 tunnel: %+v", selfCfg.Tunnel)
	}

	// 4. Explicit upgrade while disabling must still generate identity and clear v1 secret.
	storeDisable := setupV1(t)
	if _, err := storeDisable.Update(ctx, UpdateRequest{RemoteAccess: &RemoteAccessUpdateRequest{
		Tunnel: &TunnelUpdateRequest{
			E2EE:     ptr(true),
			Enabled:  ptr(false),
			RelayURL: ptr(""),
		},
	}}); err != nil {
		t.Fatalf("upgrade while disabling failed: %v", err)
	}
	disCfg, err := storeDisable.RemoteAccess(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if !disCfg.Tunnel.E2EE || disCfg.Tunnel.Enabled || disCfg.Tunnel.Secret != "" ||
		len(disCfg.Tunnel.InstanceID) != 64 || disCfg.Tunnel.Identity == "" || disCfg.Tunnel.RelayURL != DefaultRelayURL {
		t.Fatalf("upgrade while disabling left half-migrated state: %+v", disCfg.Tunnel)
	}
}
