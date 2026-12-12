package hostenv

import (
	"net/http"
	"net/url"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"golang.org/x/net/http/httpproxy"
)

const systemProxyCacheTTL = 5 * time.Second

type proxyEnvSnapshot struct {
	httpProxy  string
	httpsProxy string
	allProxy   string
	noProxy    string
}

func readProxyEnvSnapshot() proxyEnvSnapshot {
	return proxyEnvSnapshot{
		httpProxy:  firstNonEmptyEnv("HTTP_PROXY", "http_proxy"),
		httpsProxy: firstNonEmptyEnv("HTTPS_PROXY", "https_proxy"),
		allProxy:   firstNonEmptyEnv("ALL_PROXY", "all_proxy"),
		noProxy:    firstNonEmptyEnv("NO_PROXY", "no_proxy"),
	}
}

func firstNonEmptyEnv(keys ...string) string {
	for _, key := range keys {
		if val := strings.TrimSpace(os.Getenv(key)); val != "" {
			return val
		}
	}
	return ""
}

func (s proxyEnvSnapshot) hasProxy() bool {
	return s.httpProxy != "" || s.httpsProxy != "" || s.allProxy != ""
}

func (s proxyEnvSnapshot) toConfig() httpproxy.Config {
	httpProxy := s.httpProxy
	if httpProxy == "" {
		httpProxy = s.allProxy
	}
	httpsProxy := s.httpsProxy
	if httpsProxy == "" {
		httpsProxy = s.allProxy
	}
	return httpproxy.Config{
		HTTPProxy:  httpProxy,
		HTTPSProxy: httpsProxy,
		NoProxy:    s.noProxy,
	}
}

var (
	proxyEnvMu    sync.RWMutex
	cachedEnvSnap proxyEnvSnapshot
	cachedEnvFn   func(*url.URL) (*url.URL, error)
	cachedEnvInit bool

	systemProxyEnabled atomic.Bool

	sysProxyMu        sync.RWMutex
	sysProxyLoadMu    sync.Mutex
	sysProxyFetchedAt time.Time
	sysProxyCfg       httpproxy.Config
	sysProxyNoProxy   string
	sysProxyFn        func(*url.URL) (*url.URL, error)
	sysProxyLoader    = loadSystemProxyPlatform
	proxyNow          = time.Now

	managedTransportsMu sync.Mutex
	managedTransports   []*http.Transport
)

// InstallDefaultHTTPProxy replaces http.DefaultTransport's static
// http.ProxyFromEnvironment (which permanently caches the initial process
// environment via sync.Once) with the dynamic ProxyFromEnvironment resolver.
func InstallDefaultHTTPProxy() {
	if tr, ok := http.DefaultTransport.(*http.Transport); ok && tr != nil {
		tr.Proxy = ProxyFromEnvironment
	}
}

// EnableSystemProxyFallback enables OS system-proxy fallback (macOS scutil,
// Windows Internet Settings registry, Linux GNOME/KDE desktop settings) when
// no proxy environment variables are set. Called automatically by hostenv.Start
// for local non-headless tukad runs.
func EnableSystemProxyFallback() {
	if !systemProxyEnabled.Swap(true) {
		invalidateSystemProxyCache()
	}
}

// RegisterProxyTransport registers an *http.Transport whose idle connections
// should be closed if asynchronous hostenv hydration updates proxy settings.
func RegisterProxyTransport(tr *http.Transport) {
	if tr == nil {
		return
	}
	managedTransportsMu.Lock()
	defer managedTransportsMu.Unlock()
	for _, existing := range managedTransports {
		if existing == tr {
			return
		}
	}
	managedTransports = append(managedTransports, tr)
}

// ProxyFromEnvironment resolves the outbound proxy for req dynamically from
// the current process environment (HTTP_PROXY/HTTPS_PROXY/ALL_PROXY/NO_PROXY),
// falling back to OS system proxy settings when enabled and no env proxy is set.
func ProxyFromEnvironment(req *http.Request) (*url.URL, error) {
	if req == nil || req.URL == nil {
		return nil, nil
	}
	return ProxyURL(req.URL)
}

// ProxyURL resolves the outbound proxy for target dynamically from the current
// process environment, falling back to OS system proxy settings when enabled
// and no env proxy is set.
func ProxyURL(target *url.URL) (*url.URL, error) {
	if target == nil {
		return nil, nil
	}
	snap := readProxyEnvSnapshot()
	if snap.hasProxy() {
		return envProxyFunc(snap)(target)
	}
	if systemProxyEnabled.Load() {
		if fn := systemProxyFunc(snap.noProxy); fn != nil {
			return fn(target)
		}
	}
	return nil, nil
}

func envProxyFunc(snap proxyEnvSnapshot) func(*url.URL) (*url.URL, error) {
	proxyEnvMu.RLock()
	if cachedEnvInit && cachedEnvSnap == snap && cachedEnvFn != nil {
		fn := cachedEnvFn
		proxyEnvMu.RUnlock()
		return fn
	}
	proxyEnvMu.RUnlock()

	cfg := snap.toConfig()
	fn := cfg.ProxyFunc()

	proxyEnvMu.Lock()
	cachedEnvSnap = snap
	cachedEnvFn = fn
	cachedEnvInit = true
	proxyEnvMu.Unlock()
	return fn
}

func systemProxyFunc(envNoProxy string) func(*url.URL) (*url.URL, error) {
	now := proxyNow()

	sysProxyMu.RLock()
	fresh := !sysProxyFetchedAt.IsZero() && now.Sub(sysProxyFetchedAt) < systemProxyCacheTTL
	if fresh && sysProxyNoProxy == envNoProxy {
		fn := sysProxyFn
		sysProxyMu.RUnlock()
		return fn
	}
	sysProxyMu.RUnlock()

	sysProxyLoadMu.Lock()
	defer sysProxyLoadMu.Unlock()

	now = proxyNow()
	sysProxyMu.RLock()
	fresh = !sysProxyFetchedAt.IsZero() && now.Sub(sysProxyFetchedAt) < systemProxyCacheTTL
	cachedCfg := sysProxyCfg
	if fresh && sysProxyNoProxy == envNoProxy {
		fn := sysProxyFn
		sysProxyMu.RUnlock()
		return fn
	}
	sysProxyMu.RUnlock()

	cfg := cachedCfg
	if !fresh {
		loader := sysProxyLoader
		if loader != nil {
			cfg = loader()
		} else {
			cfg = httpproxy.Config{}
		}
	}

	merged := cfg
	if strings.TrimSpace(envNoProxy) != "" {
		merged.NoProxy = mergeNoProxy(cfg.NoProxy, envNoProxy)
	}

	var fn func(*url.URL) (*url.URL, error)
	if merged.HTTPProxy != "" || merged.HTTPSProxy != "" {
		fn = merged.ProxyFunc()
	}

	sysProxyMu.Lock()
	sysProxyCfg = cfg
	sysProxyNoProxy = envNoProxy
	sysProxyFn = fn
	if !fresh {
		sysProxyFetchedAt = now
	}
	sysProxyMu.Unlock()
	return fn
}

func invalidateSystemProxyCache() {
	sysProxyMu.Lock()
	sysProxyFetchedAt = time.Time{}
	sysProxyCfg = httpproxy.Config{}
	sysProxyNoProxy = ""
	sysProxyFn = nil
	sysProxyMu.Unlock()
}

func isProxyEnvKey(key string) bool {
	switch strings.ToUpper(strings.TrimSpace(key)) {
	case "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY":
		return true
	default:
		return false
	}
}

func notifyProxyEnvChanged() {
	proxyEnvMu.Lock()
	cachedEnvInit = false
	cachedEnvFn = nil
	proxyEnvMu.Unlock()

	if tr, ok := http.DefaultTransport.(*http.Transport); ok && tr != nil {
		tr.CloseIdleConnections()
	}
	managedTransportsMu.Lock()
	transports := append([]*http.Transport(nil), managedTransports...)
	managedTransportsMu.Unlock()
	for _, tr := range transports {
		tr.CloseIdleConnections()
	}
}
