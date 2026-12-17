package relay

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"maps"
	"net"
	"net/http"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const tunnelConnectPath = "/tunnel/v2/connect"
const relayHealthPath = "/_relay/healthz"

// Relay bridges encrypted streams to authenticated device sessions.
type Relay struct {
	cfg       Config
	tokens    map[string][sha256.Size]byte
	ctx       context.Context
	cancel    context.CancelFunc
	globalSem chan struct{}

	public     map[string]*session // guarded by lifecycleMu
	pending    chan struct{}
	clients    map[string]int
	enrollment *rateLimiter
	egress     budget
	usage      map[string]*budget

	hsGlobal   *rateLimiter
	hsInstance *rateLimiter
	hsSource   *rateLimiter

	shuttingDown atomic.Bool
	lifecycleMu  sync.Mutex
	wg           sync.WaitGroup
}

// New creates a relay server. ctx bounds the lifetime of accepted tunnel
// sessions; canceling it or calling Shutdown closes every active session.
func New(ctx context.Context, cfg Config) (*Relay, error) {
	cfg.applyDefaults()
	hashes, err := cfg.authHashes()
	if err != nil {
		return nil, err
	}
	cfg.AccessTokens = nil
	cfg.AllowedIDs = maps.Clone(cfg.AllowedIDs)
	if ctx == nil {
		ctx = context.Background()
	}
	r := &Relay{cfg: cfg, tokens: hashes, public: make(map[string]*session)}
	if cfg.AllowAnonymous {
		r.globalSem = make(chan struct{}, cfg.MaxGlobalStreams)
		r.pending = make(chan struct{}, 32)
		r.clients = make(map[string]int)
		r.enrollment = newRateLimiter(60, 24*time.Hour, cfg.RateMaxKeys)
		r.egress.bps = 12500000
		r.usage = make(map[string]*budget)
		r.hsGlobal = newRateLimiter(cfg.RateGlobalPerMinute, time.Minute, cfg.RateMaxKeys)
		r.hsInstance = newRateLimiter(cfg.RateInstancePerMinute, time.Minute, cfg.RateMaxKeys)
		r.hsSource = newRateLimiter(cfg.RateSourcePerMinute, time.Minute, cfg.RateMaxKeys)
	}
	r.ctx, r.cancel = context.WithCancel(ctx)
	return r, nil
}

// Handler returns the HTTP handler for relay traffic and health checks.
func (r *Relay) Handler() http.Handler {
	return http.HandlerFunc(r.serveHTTP)
}

// Shutdown stops accepting new sessions and closes active sessions, waiting up
// to ctx for supervision goroutines to exit.
func (r *Relay) Shutdown(ctx context.Context) {
	// Stop admission under lifecycleMu before waiting so a handshake cannot
	// register and wg.Add concurrently with wg.Wait.
	r.lifecycleMu.Lock()
	r.shuttingDown.Store(true)
	if r.cancel != nil {
		r.cancel()
	}
	r.lifecycleMu.Unlock()
	done := make(chan struct{})
	go func() {
		r.wg.Wait()
		close(done)
	}()
	if ctx == nil {
		<-done
		return
	}
	select {
	case <-done:
	case <-ctx.Done():
	}
}

func (r *Relay) serveHTTP(w http.ResponseWriter, req *http.Request) {
	escaped := req.URL.EscapedPath()
	if r.shuttingDown.Load() {
		writeRelayError(w, http.StatusServiceUnavailable, "shutting_down", "relay is shutting down")
		return
	}

	if escaped == relayHealthPath {
		if req.Method != http.MethodGet {
			w.Header().Set("Allow", http.MethodGet)
			writeRelayError(w, http.StatusMethodNotAllowed, "method_not_allowed", "method not allowed")
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{"ok": true})
		return
	}
	if escaped == tunnelConnectPath || (strings.HasPrefix(escaped, "/i/") && strings.HasSuffix(escaped, "/e2e")) {
		r.handlePublic(w, req, escaped)
		return
	}
	http.NotFound(w, req)
}

func (r *Relay) superviseSession(s *session) {
	defer r.wg.Done()
	select {
	case <-s.ymx.CloseChan():
	case <-s.ctx.Done():
	}
	s.close()
	r.lifecycleMu.Lock()
	if r.public[s.id] == s {
		delete(r.public, s.id)
	}
	r.lifecycleMu.Unlock()
}

func handshakeSourceIP(req *http.Request, trustProxy bool) string {
	if trustProxy {
		if source := forwardedSourceIP(req); source != "" {
			return source
		}
	}
	if host, _, err := net.SplitHostPort(strings.TrimSpace(req.RemoteAddr)); err == nil && host != "" {
		return host
	}
	if addr := strings.TrimSpace(req.RemoteAddr); addr != "" {
		return addr
	}
	return "_unknown"
}

func forwardedSourceIP(req *http.Request) string {
	if raw := strings.TrimSpace(req.Header.Get("X-Forwarded-For")); raw != "" {
		first := raw
		if idx := strings.IndexByte(raw, ','); idx >= 0 {
			first = raw[:idx]
		}
		first = strings.TrimSpace(first)
		if net.ParseIP(first) != nil {
			return first
		}
	}
	if raw := strings.TrimSpace(req.Header.Get("X-Real-IP")); raw != "" {
		if net.ParseIP(raw) != nil {
			return raw
		}
	}
	return ""
}

func tryAcquire(sem chan struct{}) bool {
	select {
	case sem <- struct{}{}:
		return true
	default:
		return false
	}
}

func writeRelayError(w http.ResponseWriter, status int, code, message string) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]any{
		"error": map[string]string{"code": code, "message": message},
	})
}

func writeJSON(w http.ResponseWriter, status int, payload any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(payload)
}
