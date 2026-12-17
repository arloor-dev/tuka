package relay

import (
	"context"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/coder/websocket"
	"github.com/hashicorp/yamux"
)

const (
	tunnelConnectPath = "/tunnel/v1/connect"
	relayHealthPath   = "/_relay/healthz"
)

type instanceState struct {
	id         string
	secretHash [32]byte
	sem        chan struct{}
	mu         sync.Mutex
	session    *session
}

func (i *instanceState) currentSession() *session {
	i.mu.Lock()
	defer i.mu.Unlock()
	return i.session
}

// Relay accepts outbound instance tunnels and forwards public HTTP requests
// over the matching yamux session. Sessions live only in memory.
type Relay struct {
	cfg       Config
	logger    *slog.Logger
	ctx       context.Context
	cancel    context.CancelFunc
	globalSem chan struct{}

	instances  map[string]*instanceState
	public     map[string]*session // guarded by lifecycleMu, disjoint from immutable v1 table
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
	if len(cfg.Instances) == 0 {
		cfg.Public = true
	}
	if ctx == nil {
		ctx = context.Background()
	}
	r := &Relay{
		cfg:        cfg,
		logger:     cfg.Logger,
		globalSem:  make(chan struct{}, cfg.MaxGlobalStreams),
		public:     make(map[string]*session),
		pending:    make(chan struct{}, 32),
		clients:    make(map[string]int),
		enrollment: newRateLimiter(60, 24*time.Hour, cfg.RateMaxKeys),
		egress:     budget{bps: 12500000},
		usage:      make(map[string]*budget),
		instances:  make(map[string]*instanceState, len(cfg.Instances)),
		hsGlobal:   newRateLimiter(cfg.RateGlobalPerMinute, time.Minute, cfg.RateMaxKeys),
		hsInstance: newRateLimiter(cfg.RateInstancePerMinute, time.Minute, cfg.RateMaxKeys),
		hsSource:   newRateLimiter(cfg.RateSourcePerMinute, time.Minute, cfg.RateMaxKeys),
	}
	r.ctx, r.cancel = context.WithCancel(ctx)
	seenSecrets := make(map[string]struct{}, len(cfg.Instances))
	for rawID, secret := range cfg.Instances {
		id, err := ValidateInstanceID(rawID)
		if err != nil {
			r.cancel()
			return nil, err
		}
		if !ValidateSecret(secret) {
			r.cancel()
			return nil, fmt.Errorf("instance %q has an invalid secret format", id)
		}
		if _, dup := seenSecrets[secret]; dup {
			r.cancel()
			return nil, fmt.Errorf("duplicate secret for instance %q", id)
		}
		seenSecrets[secret] = struct{}{}
		inst := &instanceState{
			id:         id,
			secretHash: secretHash(secret),
			sem:        make(chan struct{}, cfg.MaxStreamsPerInstance),
		}
		r.instances[id] = inst
	}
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
	start := time.Now()
	rec := &responseRecorder{ResponseWriter: w}
	instanceID := ""
	escaped := req.URL.EscapedPath()
	defer func() {
		status := rec.status
		if status == 0 {
			status = http.StatusOK
		}
		r.logger.Info("relay request",
			"method", req.Method,
			"path", safeLogPath(escaped),
			"status", status,
			"duration_ms", time.Since(start).Milliseconds(),
			"instance", instanceID,
		)
	}()

	if r.shuttingDown.Load() {
		writeRelayError(rec, http.StatusServiceUnavailable, "shutting_down", "relay is shutting down")
		return
	}

	if escaped == relayHealthPath {
		if req.Method != http.MethodGet {
			rec.Header().Set("Allow", http.MethodGet)
			writeRelayError(rec, http.StatusMethodNotAllowed, "method_not_allowed", "method not allowed")
			return
		}
		writeJSON(rec, http.StatusOK, map[string]any{"ok": true})
		return
	}
	if r.cfg.Public && (escaped == "/tunnel/v2/connect" || (strings.HasPrefix(escaped, "/i/") && strings.HasSuffix(escaped, "/e2e"))) {
		r.handlePublic(rec, req, escaped)
		return
	}
	if escaped == tunnelConnectPath {
		r.handleConnect(rec, req)
		return
	}

	inst, decoded, rawPath := r.resolveRoute(escaped)
	if inst == nil {
		writeRelayError(rec, http.StatusNotFound, "not_found", "not found")
		return
	}
	instanceID = inst.id
	sess := inst.currentSession()
	if sess == nil {
		writeRelayError(rec, http.StatusServiceUnavailable, "instance_offline", "tunnel instance offline")
		return
	}

	if !tryAcquire(r.globalSem) {
		writeRelayError(rec, http.StatusServiceUnavailable, "relay_busy", "relay concurrency limit reached")
		return
	}
	defer func() { <-r.globalSem }()
	if !tryAcquire(inst.sem) {
		writeRelayError(rec, http.StatusServiceUnavailable, "instance_busy", "instance concurrency limit reached")
		return
	}
	defer func() { <-inst.sem }()

	if req.ContentLength > r.cfg.MaxBodyBytes {
		writeRelayError(rec, http.StatusRequestEntityTooLarge, "payload_too_large", "request body too large")
		return
	}

	outReq := req.Clone(req.Context())
	outReq.URL.Path = decoded
	outReq.URL.RawPath = rawPath

	state := &proxyState{}
	outReq = outReq.WithContext(context.WithValue(outReq.Context(), proxyStateKey{}, state))
	// Install a connection read deadline only when the request has a body, and
	// clear it as soon as body consumption completes. Bodyless long-lived SSE
	// requests must never inherit a five-minute read deadline.
	if req.Body != nil && req.Body != http.NoBody && req.ContentLength != 0 {
		connCtrl := http.NewResponseController(rec)
		var clearOnce sync.Once
		clearReadDeadline := func() {
			clearOnce.Do(func() { _ = connCtrl.SetReadDeadline(time.Time{}) })
		}
		_ = connCtrl.SetReadDeadline(time.Now().Add(r.cfg.UploadTimeout))
		defer clearReadDeadline()
		outReq.Body = &relayRequestBody{
			rc:             req.Body,
			remaining:      r.cfg.MaxBodyBytes,
			expectedLength: req.ContentLength,
			state:          state,
			onDone:         clearReadDeadline,
		}
	}

	dw := newDeadlineWriter(rec, r.cfg.WriteIdleTimeout)
	sess.proxy.ServeHTTP(dw, outReq)
}

// resolveRoute requires an /i/<instanceId>/... prefix, strips it once, and
// applies the business route allowlist. A nil instance means 404.
func (r *Relay) resolveRoute(escaped string) (*instanceState, string, string) {
	rest, prefixed := strings.CutPrefix(escaped, "/i/")
	if !prefixed {
		return nil, "", ""
	}
	idx := strings.IndexByte(rest, '/')
	if idx <= 0 {
		return nil, "", ""
	}
	inst := r.instances[rest[:idx]]
	escaped = rest[idx:]
	if inst == nil || (escaped != "/healthz" && escaped != "/api/chat" && !strings.HasPrefix(escaped, "/api/chat/")) {
		return nil, "", ""
	}
	decoded, err := validForwardPath(escaped)
	if err != nil {
		return nil, "", ""
	}
	return inst, decoded, escaped
}

func validForwardPath(escaped string) (string, error) {
	if escaped == "" || !strings.HasPrefix(escaped, "/") {
		return "", fmt.Errorf("invalid path")
	}
	if strings.ContainsRune(escaped, '\\') {
		return "", fmt.Errorf("invalid path")
	}
	lower := strings.ToLower(escaped)
	if strings.Contains(lower, "%2f") || strings.Contains(lower, "%5c") {
		return "", fmt.Errorf("invalid path")
	}
	if strings.Contains(escaped, "//") {
		return "", fmt.Errorf("ambiguous path")
	}
	decoded, err := url.PathUnescape(escaped)
	if err != nil || !strings.HasPrefix(decoded, "/") {
		return "", fmt.Errorf("invalid path")
	}
	if strings.ContainsRune(decoded, '\\') || strings.Contains(decoded, "//") {
		return "", fmt.Errorf("ambiguous path")
	}
	for _, seg := range strings.Split(decoded, "/") {
		if seg == "." || seg == ".." {
			return "", fmt.Errorf("ambiguous path")
		}
	}
	return decoded, nil
}

func (r *Relay) handleConnect(w http.ResponseWriter, req *http.Request) {
	if req.Method != http.MethodGet {
		w.Header().Set("Allow", http.MethodGet)
		writeRelayError(w, http.StatusMethodNotAllowed, "method_not_allowed", "method not allowed")
		return
	}
	if !r.allowHandshake(req) {
		writeRelayError(w, http.StatusTooManyRequests, "rate_limited", "too many handshake attempts")
		return
	}
	id := strings.TrimSpace(req.Header.Get("X-Tuka-Instance-ID"))
	inst := r.instances[id]
	parts := strings.Fields(req.Header.Get("Authorization"))
	secret := ""
	if len(parts) == 2 && strings.EqualFold(parts[0], "Bearer") {
		secret = parts[1]
	}
	authenticated := false
	if inst != nil && secret != "" {
		provided := secretHash(secret)
		authenticated = subtle.ConstantTimeCompare(provided[:], inst.secretHash[:]) == 1
	}
	if !authenticated {
		writeRelayError(w, http.StatusUnauthorized, "unauthorized", "unauthorized")
		return
	}
	if r.shuttingDown.Load() {
		writeRelayError(w, http.StatusServiceUnavailable, "shutting_down", "relay is shutting down")
		return
	}

	ws, err := websocket.Accept(w, req, &websocket.AcceptOptions{
		CompressionMode: websocket.CompressionDisabled,
	})
	if err != nil {
		r.logger.Warn("tunnel handshake rejected", "instance", inst.id, "reason", "upgrade_failed")
		return
	}
	sessCtx, cancel := context.WithCancel(r.ctx)
	netConn := websocket.NetConn(sessCtx, ws, websocket.MessageBinary)
	// NetConn disables the message limit, so restore it before yamux starts reading.
	ws.SetReadLimit(1 << 20)
	ycfg := yamux.DefaultConfig()
	ycfg.EnableKeepAlive = true
	ycfg.KeepAliveInterval = r.cfg.KeepAliveInterval
	ycfg.MaxStreamWindowSize = r.cfg.StreamWindowSize
	ycfg.LogOutput = io.Discard
	ymx, err := yamux.Client(netConn, ycfg)
	if err != nil {
		cancel()
		_ = ws.Close(websocket.StatusInternalError, "session init failed")
		r.logger.Warn("tunnel session init failed", "instance", inst.id)
		return
	}

	newSess := newSession(r, inst, ws, netConn, ymx, sessCtx, cancel)
	r.lifecycleMu.Lock()
	if r.shuttingDown.Load() {
		r.lifecycleMu.Unlock()
		newSess.close()
		return
	}
	inst.mu.Lock()
	old := inst.session
	inst.session = newSess
	inst.mu.Unlock()
	r.wg.Add(1)
	r.lifecycleMu.Unlock()
	if old != nil {
		old.close()
	}
	go r.superviseSession(newSess)
	r.logger.Info("tunnel connected", "instance", inst.id, "replaced", old != nil)
}

func (r *Relay) superviseSession(s *session) {
	defer r.wg.Done()
	select {
	case <-s.ymx.CloseChan():
	case <-s.ctx.Done():
	}
	s.close()
	if s.source != "" {
		r.lifecycleMu.Lock()
		if r.public[s.instance.id] == s {
			delete(r.public, s.instance.id)
		}
		r.lifecycleMu.Unlock()
		return
	}
	s.instance.mu.Lock()
	stillCurrent := s.instance.session == s
	if stillCurrent {
		s.instance.session = nil
	}
	s.instance.mu.Unlock()
	r.logger.Info("tunnel disconnected", "instance", s.instance.id, "replaced", !stillCurrent)
}

func (r *Relay) allowHandshake(req *http.Request) bool {
	if !r.hsGlobal.allow("global") {
		return false
	}
	id := strings.TrimSpace(req.Header.Get("X-Tuka-Instance-ID"))
	if id == "" || len(id) > 128 {
		id = "_invalid"
	}
	if !r.hsInstance.allow(id) {
		return false
	}
	source := handshakeSourceIP(req, r.cfg.TrustProxy)
	if !r.hsSource.allow(source) {
		return false
	}
	return true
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

type proxyStateKey struct{}

type proxyState struct {
	tooLarge      atomic.Bool
	uploadTimeout atomic.Bool
}

type relayRequestBody struct {
	rc             io.ReadCloser
	remaining      int64
	read           int64
	expectedLength int64
	state          *proxyState
	onDone         func()
}

func (b *relayRequestBody) finish() {
	if b.onDone != nil {
		b.onDone()
	}
}

func (b *relayRequestBody) Read(p []byte) (int, error) {
	n, err := b.rc.Read(p)
	if n > 0 {
		if int64(n) > b.remaining {
			b.state.tooLarge.Store(true)
			b.finish()
			return 0, errBodyTooLarge
		}
		b.remaining -= int64(n)
		b.read += int64(n)
		if b.expectedLength >= 0 && b.read >= b.expectedLength {
			b.finish()
		}
	}
	if err != nil {
		b.finish()
		if err != io.EOF && isTimeoutError(err) {
			b.state.uploadTimeout.Store(true)
			return n, errBodyTimeout
		}
	}
	return n, err
}

func (b *relayRequestBody) Close() error {
	b.finish()
	return b.rc.Close()
}

func (r *Relay) handleProxyError(w http.ResponseWriter, req *http.Request, err error) {
	if dw, ok := w.(*deadlineWriter); ok && dw.wroteHeader {
		// Response was already streaming (e.g. SSE). Let ReverseProxy abort the
		// response rather than appending a JSON error.
		return
	}
	state, _ := req.Context().Value(proxyStateKey{}).(*proxyState)
	if state != nil {
		if state.tooLarge.Load() || errors.Is(err, errBodyTooLarge) {
			writeRelayError(w, http.StatusRequestEntityTooLarge, "payload_too_large", "request body too large")
			return
		}
		if state.uploadTimeout.Load() || errors.Is(err, errBodyTimeout) {
			writeRelayError(w, http.StatusRequestTimeout, "request_timeout", "request body timeout")
			return
		}
	}
	if errors.Is(err, errOpenStreamTimeout) || errors.Is(err, errOpenStreamLimit) {
		writeRelayError(w, http.StatusBadGateway, "upstream_unavailable", "upstream unavailable")
		return
	}
	if errors.Is(err, context.DeadlineExceeded) || isTimeoutError(err) {
		writeRelayError(w, http.StatusGatewayTimeout, "upstream_timeout", "upstream timeout")
		return
	}
	writeRelayError(w, http.StatusBadGateway, "bad_gateway", "bad gateway")
}

func isTimeoutError(err error) bool {
	var ne net.Error
	return errors.As(err, &ne) && ne.Timeout()
}

type responseRecorder struct {
	http.ResponseWriter
	status      int
	wroteHeader bool
}

func isInformationalStatus(code int) bool {
	return code >= 100 && code < 200 && code != http.StatusSwitchingProtocols
}

func (r *responseRecorder) WriteHeader(code int) {
	if isInformationalStatus(code) {
		r.ResponseWriter.WriteHeader(code)
		return
	}
	if r.wroteHeader {
		return
	}
	r.wroteHeader = true
	r.status = code
	r.ResponseWriter.WriteHeader(code)
}

func (r *responseRecorder) Write(p []byte) (int, error) {
	if !r.wroteHeader {
		r.WriteHeader(http.StatusOK)
	}
	return r.ResponseWriter.Write(p)
}

func (r *responseRecorder) Unwrap() http.ResponseWriter { return r.ResponseWriter }

type deadlineWriter struct {
	http.ResponseWriter
	rc          *http.ResponseController
	timeout     time.Duration
	wroteHeader bool
}

func newDeadlineWriter(w http.ResponseWriter, timeout time.Duration) *deadlineWriter {
	return &deadlineWriter{
		ResponseWriter: w,
		rc:             http.NewResponseController(w),
		timeout:        timeout,
	}
}

func (w *deadlineWriter) touch() {
	if w.timeout > 0 {
		_ = w.rc.SetWriteDeadline(time.Now().Add(w.timeout))
	}
}

func (w *deadlineWriter) WriteHeader(code int) {
	if isInformationalStatus(code) {
		w.ResponseWriter.WriteHeader(code)
		return
	}
	if w.wroteHeader {
		return
	}
	w.wroteHeader = true
	w.touch()
	w.ResponseWriter.WriteHeader(code)
}

func (w *deadlineWriter) Write(p []byte) (int, error) {
	if !w.wroteHeader {
		w.WriteHeader(http.StatusOK)
	}
	w.touch()
	return w.ResponseWriter.Write(p)
}

func (w *deadlineWriter) Flush() {
	w.touch()
	_ = w.rc.Flush()
}

func (w *deadlineWriter) Unwrap() http.ResponseWriter { return w.ResponseWriter }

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

func safeLogPath(escaped string) string {
	if escaped == "" {
		return "/"
	}
	if idx := strings.IndexByte(escaped, '?'); idx >= 0 {
		escaped = escaped[:idx]
	}
	if len(escaped) > 256 {
		escaped = escaped[:256]
	}
	return escaped
}
