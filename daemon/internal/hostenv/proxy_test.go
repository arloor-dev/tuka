package hostenv

import (
	"net/http"
	"net/url"
	"testing"
	"time"

	"golang.org/x/net/http/httpproxy"
)

func resetProxyStateForTest(t *testing.T) {
	t.Helper()
	prevEnabled := systemProxyEnabled.Load()
	prevLoader := sysProxyLoader
	prevNow := proxyNow

	systemProxyEnabled.Store(false)
	invalidateSystemProxyCache()
	notifyProxyEnvChanged()

	t.Cleanup(func() {
		systemProxyEnabled.Store(prevEnabled)
		sysProxyLoader = prevLoader
		proxyNow = prevNow
		invalidateSystemProxyCache()
		notifyProxyEnvChanged()
	})
}

func TestProxyFromEnvironmentTracksRuntimeEnvChanges(t *testing.T) {
	resetProxyStateForTest(t)

	for _, key := range []string{"HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy"} {
		t.Setenv(key, "")
	}

	req, err := http.NewRequest(http.MethodGet, "https://auth.openai.com/.well-known/openid-configuration", nil)
	if err != nil {
		t.Fatal(err)
	}

	// 1. Initial call with empty environment (would permanently lock stdlib http.ProxyFromEnvironment).
	got, err := ProxyFromEnvironment(req)
	if err != nil {
		t.Fatalf("initial ProxyFromEnvironment error: %v", err)
	}
	if got != nil {
		t.Fatalf("initial proxy = %v, want nil", got)
	}

	// 2. Async login-shell / registry hydration later populates lowercase https_proxy.
	t.Setenv("https_proxy", "http://127.0.0.1:6152")
	got, err = ProxyFromEnvironment(req)
	if err != nil {
		t.Fatalf("after hydration ProxyFromEnvironment error: %v", err)
	}
	if got == nil || got.String() != "http://127.0.0.1:6152" {
		t.Fatalf("after hydration proxy = %v, want http://127.0.0.1:6152", got)
	}

	// 3. NO_PROXY dynamically bypasses matching host.
	t.Setenv("NO_PROXY", "openai.com")
	got, err = ProxyFromEnvironment(req)
	if err != nil {
		t.Fatalf("with NO_PROXY error: %v", err)
	}
	if got != nil {
		t.Fatalf("with NO_PROXY proxy = %v, want nil", got)
	}

	// 4. Clearing https_proxy falls back to all_proxy (SOCKS5).
	t.Setenv("NO_PROXY", "")
	t.Setenv("https_proxy", "")
	t.Setenv("all_proxy", "socks5://127.0.0.1:6153")
	got, err = ProxyFromEnvironment(req)
	if err != nil {
		t.Fatalf("with all_proxy error: %v", err)
	}
	if got == nil || got.String() != "socks5://127.0.0.1:6153" {
		t.Fatalf("with all_proxy = %v, want socks5://127.0.0.1:6153", got)
	}

	// 5. Loopback requests remain direct even when proxy is set.
	loopReq, _ := http.NewRequest(http.MethodGet, "http://127.0.0.1:18789/healthz", nil)
	got, err = ProxyFromEnvironment(loopReq)
	if err != nil {
		t.Fatalf("loopback error: %v", err)
	}
	if got != nil {
		t.Fatalf("loopback proxy = %v, want nil", got)
	}
}

func TestProxySystemFallbackAndEnvPrecedence(t *testing.T) {
	resetProxyStateForTest(t)

	for _, key := range []string{"HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy"} {
		t.Setenv(key, "")
	}

	now := time.Date(2026, 12, 12, 4, 0, 0, 0, time.UTC)
	proxyNow = func() time.Time { return now }

	loadCalls := 0
	currentSysCfg := httpproxy.Config{
		HTTPProxy:  "http://127.0.0.1:7890",
		HTTPSProxy: "http://127.0.0.1:7890",
		NoProxy:    ".local,10.0.0.0/8",
	}
	sysProxyLoader = func() httpproxy.Config {
		loadCalls++
		return currentSysCfg
	}

	target, _ := url.Parse("https://auth.openai.com/api/accounts/oauth/token")

	// Disabled by default (e.g. headless mode / hermetic tests): system proxy is not queried.
	got, err := ProxyURL(target)
	if err != nil || got != nil || loadCalls != 0 {
		t.Fatalf("disabled fallback: got=%v err=%v loadCalls=%d", got, err, loadCalls)
	}

	// Enable fallback (local desktop mode).
	EnableSystemProxyFallback()
	got, err = ProxyURL(target)
	if err != nil || got == nil || got.String() != "http://127.0.0.1:7890" {
		t.Fatalf("enabled fallback: got=%v err=%v", got, err)
	}
	if loadCalls != 1 {
		t.Fatalf("loadCalls = %d, want 1", loadCalls)
	}

	// Cached within TTL.
	got, err = ProxyURL(target)
	if err != nil || got == nil || got.String() != "http://127.0.0.1:7890" || loadCalls != 1 {
		t.Fatalf("cached fallback: got=%v err=%v loadCalls=%d", got, err, loadCalls)
	}

	// System proxy exceptions work, and env NO_PROXY merges with system exceptions.
	localTarget, _ := url.Parse("https://printer.local/")
	if gotLocal, _ := ProxyURL(localTarget); gotLocal != nil {
		t.Fatalf("system no_proxy target got=%v, want nil", gotLocal)
	}
	t.Setenv("NO_PROXY", "corp.example")
	corpTarget, _ := url.Parse("https://api.corp.example/")
	if gotCorp, _ := ProxyURL(corpTarget); gotCorp != nil {
		t.Fatalf("env NO_PROXY merged target got=%v, want nil", gotCorp)
	}
	t.Setenv("NO_PROXY", "")

	// Explicit env proxy takes precedence over system proxy.
	t.Setenv("HTTPS_PROXY", "http://127.0.0.1:6152")
	got, err = ProxyURL(target)
	if err != nil || got == nil || got.String() != "http://127.0.0.1:6152" {
		t.Fatalf("env precedence: got=%v err=%v", got, err)
	}
	t.Setenv("HTTPS_PROXY", "")

	// After TTL expires, toggled-off system proxy is reflected immediately.
	currentSysCfg = httpproxy.Config{}
	now = now.Add(systemProxyCacheTTL + time.Second)
	got, err = ProxyURL(target)
	if err != nil || got != nil {
		t.Fatalf("after system proxy disabled: got=%v err=%v", got, err)
	}
	if loadCalls != 2 {
		t.Fatalf("loadCalls after TTL = %d, want 2", loadCalls)
	}
}

func TestParseScutilProxyOutput(t *testing.T) {
	raw := `<dictionary> {
  ExceptionsList : <array> {
    0 : *.local
    1 : 169.254/16
    2 : 127.0.0.1
  }
  HTTPEnable : 1
  HTTPPort : 6152
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 6152
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSPort : 6153
  SOCKSProxy : 127.0.0.1
}`
	cfg := parseScutilProxyOutput(raw)
	if cfg.HTTPProxy != "http://127.0.0.1:6152" {
		t.Fatalf("HTTPProxy = %q", cfg.HTTPProxy)
	}
	if cfg.HTTPSProxy != "http://127.0.0.1:6152" {
		t.Fatalf("HTTPSProxy = %q", cfg.HTTPSProxy)
	}
	if cfg.NoProxy != ".local,169.254.0.0/16,127.0.0.1" {
		t.Fatalf("NoProxy = %q", cfg.NoProxy)
	}

	socksOnly := `<dictionary> {
  HTTPEnable : 0
  HTTPSEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 1080
  SOCKSProxy : ::1
}`
	cfgSocks := parseScutilProxyOutput(socksOnly)
	if cfgSocks.HTTPProxy != "socks5://[::1]:1080" || cfgSocks.HTTPSProxy != "socks5://[::1]:1080" {
		t.Fatalf("socks-only cfg = %#v", cfgSocks)
	}
}

func TestParseWindowsInternetSettings(t *testing.T) {
	// Disabled
	if cfg := parseWindowsInternetSettings(0, "127.0.0.1:7890", ""); cfg.HTTPProxy != "" || cfg.HTTPSProxy != "" {
		t.Fatalf("disabled windows proxy = %#v", cfg)
	}

	// Single server format (Clash / v2rayN default)
	cfg := parseWindowsInternetSettings(1, "127.0.0.1:7890", "localhost;127.*;10.*;192.168.*;*.corp.internal;<local>")
	if cfg.HTTPProxy != "http://127.0.0.1:7890" || cfg.HTTPSProxy != "http://127.0.0.1:7890" {
		t.Fatalf("single server cfg = %#v", cfg)
	}
	if cfg.NoProxy != "localhost,127.0.0.0/8,10.0.0.0/8,192.168.0.0/16,.corp.internal" {
		t.Fatalf("NoProxy = %q", cfg.NoProxy)
	}

	// Per-scheme format
	cfgPerScheme := parseWindowsInternetSettings(1, "http=127.0.0.1:8080;https=127.0.0.1:8443;socks=127.0.0.1:1080", "*.local")
	if cfgPerScheme.HTTPProxy != "http://127.0.0.1:8080" || cfgPerScheme.HTTPSProxy != "http://127.0.0.1:8443" {
		t.Fatalf("per-scheme cfg = %#v", cfgPerScheme)
	}

	// SOCKS-only per-scheme format
	cfgSocks := parseWindowsInternetSettings(1, "socks=127.0.0.1:1080", "")
	if cfgSocks.HTTPProxy != "socks5://127.0.0.1:1080" || cfgSocks.HTTPSProxy != "socks5://127.0.0.1:1080" {
		t.Fatalf("socks-only windows cfg = %#v", cfgSocks)
	}
}

func TestParseLinuxDesktopProxies(t *testing.T) {
	// GNOME gsettings
	gnome := parseGSettingsProxy(
		"'manual'",
		"'127.0.0.1'", 7890,
		"'127.0.0.1'", 7890,
		"'127.0.0.1'", 7891,
		"['localhost', '127.0.0.0/8', '*.internal']",
	)
	if gnome.HTTPProxy != "http://127.0.0.1:7890" || gnome.HTTPSProxy != "http://127.0.0.1:7890" {
		t.Fatalf("gnome cfg = %#v", gnome)
	}
	if gnome.NoProxy != "localhost,127.0.0.0/8,.internal" {
		t.Fatalf("gnome NoProxy = %q", gnome.NoProxy)
	}

	if none := parseGSettingsProxy("'none'", "'127.0.0.1'", 7890, "'127.0.0.1'", 7890, "", 0, "@as []"); none.HTTPProxy != "" {
		t.Fatalf("gnome mode=none should return empty cfg, got %#v", none)
	}

	// KDE kioslaverc
	kio := `[Proxy Settings]
ProxyType=1
httpProxy=http://127.0.0.1 7890
httpsProxy=http://127.0.0.1 7890
socksProxy=socks5://127.0.0.1 7891
NoProxyFor=localhost,127.0.0.1,*.lan
ReversedException=false
`
	kde := parseKioslavercProxy(kio)
	if kde.HTTPProxy != "http://127.0.0.1:7890" || kde.HTTPSProxy != "http://127.0.0.1:7890" {
		t.Fatalf("kde cfg = %#v", kde)
	}
	if kde.NoProxy != "localhost,127.0.0.1,.lan" {
		t.Fatalf("kde NoProxy = %q", kde.NoProxy)
	}

	kioDisabled := `[Proxy Settings]
ProxyType=0
httpProxy=http://127.0.0.1 7890
`
	if disabled := parseKioslavercProxy(kioDisabled); disabled.HTTPProxy != "" {
		t.Fatalf("kde ProxyType=0 should return empty cfg, got %#v", disabled)
	}
}
