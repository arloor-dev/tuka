// Package tunnel maintains the outbound WebSocket + yamux connection from a
// desktop tukad to tuka-relay and serves RemoteHandler over each yamux stream.
package tunnel

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"errors"
	"io"
	"log/slog"
	"math/rand/v2"
	"net"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/coder/websocket"
	"github.com/hashicorp/yamux"

	"github.com/arloor/tuka/daemon/internal/hostenv"
	"github.com/arloor/tuka/daemon/internal/localsettings"
)

const (
	handshakeTimeout  = 15 * time.Second
	keepAliveInterval = 20 * time.Second
	streamWindowSize  = 256 * 1024
	initialBackoff    = time.Second
	maxBackoff        = 60 * time.Second
	stableSessionAge  = 60 * time.Second
	credentialRetry   = 30 * time.Second
	shutdownTimeout   = 3 * time.Second
)

// Status is the tunnel runtime snapshot exposed to the API layer.
type Status struct {
	State       string
	RelayURL    string
	InstanceID  string
	ConnectedAt string
	LastError   string
}

// Manager owns the desired tunnel configuration and reconnects in the
// background. Apply only submits state changes and returns a snapshot.
type Manager struct {
	// RootCAs defaults to the system trust store. Set before Apply for a private CA.
	RootCAs *x509.CertPool

	baseCtx context.Context
	handler http.Handler
	logger  *slog.Logger
	onState func(Status)

	mu                sync.Mutex
	cfg               localsettings.TunnelConfig
	initialized       bool
	lastValidationErr string
	gen               uint64
	status            Status
	activeCancel      context.CancelFunc
	activeDone        chan struct{}
	closed            bool
}

// NewManager creates a tunnel manager. The manager starts no goroutines until
// Apply enables the tunnel.
func NewManager(baseCtx context.Context, handler http.Handler, logger *slog.Logger, onState func(Status)) *Manager {
	if baseCtx == nil {
		baseCtx = context.Background()
	}
	if logger == nil {
		logger = slog.Default()
	}
	return &Manager{
		baseCtx: baseCtx,
		handler: handler,
		logger:  logger,
		onState: onState,
		status:  Status{State: "disabled"},
	}
}

// Status returns the current runtime snapshot.
func (m *Manager) Status() Status {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.status
}

// Apply reconciles the desired tunnel configuration with the running session.
// Only changes to enablement, relay URL, instance ID or secret reconnect.
// Apply never waits for network teardown; old sessions are canceled immediately
// and drained asynchronously before the replacement generation starts.
func (m *Manager) Apply(ctx context.Context, full localsettings.RemoteAccessConfig) Status {
	cfg := full.Tunnel
	validationErr := ""
	if cfg.Enabled {
		if err := localsettings.ValidateTunnelRuntime(full); err != nil {
			validationErr = err.Error()
		}
	}
	var (
		oldCancel context.CancelFunc
		oldDone   chan struct{}
		newCancel context.CancelFunc
		newRunCtx context.Context
		newDone   chan struct{}
		newGen    uint64
		emit      bool
		start     bool
	)

	m.mu.Lock()
	if m.closed {
		st := m.status
		m.mu.Unlock()
		return st
	}
	changed := !m.initialized ||
		transportConfigChanged(m.cfg, cfg) ||
		validationErr != m.lastValidationErr
	m.cfg = cfg
	m.lastValidationErr = validationErr
	m.initialized = true
	if changed {
		emit = true
		m.gen++
		newGen = m.gen
		oldCancel = m.activeCancel
		oldDone = m.activeDone
		m.activeCancel = nil
		m.activeDone = nil
		relayURL := strings.TrimSpace(cfg.RelayURL)
		instanceID := strings.TrimSpace(cfg.InstanceID)
		switch {
		case cfg.Enabled && validationErr != "":
			m.status = Status{
				State:      "error",
				RelayURL:   relayURL,
				InstanceID: instanceID,
				LastError:  validationErr,
			}
		case cfg.Enabled:
			runCtx, cancel := context.WithCancel(m.baseCtx)
			newRunCtx = runCtx
			newCancel = cancel
			newDone = make(chan struct{})
			m.activeCancel = newCancel
			m.activeDone = newDone
			m.status = Status{
				State:      "connecting",
				RelayURL:   relayURL,
				InstanceID: instanceID,
			}
			start = true
		default:
			m.status = Status{
				State:      "disabled",
				RelayURL:   relayURL,
				InstanceID: instanceID,
			}
		}
	}
	status := m.status
	cb := m.onState
	m.mu.Unlock()

	if oldCancel != nil {
		oldCancel()
	}
	// Publish the new transition before any replacement run can publish
	// connected/error so callbacks observe states in order.
	if emit && cb != nil {
		cb(status)
	}
	if start {
		go m.transitionAndRun(newRunCtx, newGen, cfg, newDone, oldDone)
	}
	return status
}

func (m *Manager) transitionAndRun(runCtx context.Context, gen uint64, cfg localsettings.TunnelConfig, done chan struct{}, oldDone chan struct{}) {
	if oldDone != nil {
		waitForDone(nil, oldDone, shutdownTimeout)
	}
	m.mu.Lock()
	current := !m.closed && m.gen == gen
	m.mu.Unlock()
	if !current {
		close(done)
		return
	}
	m.run(runCtx, gen, cfg, done)
}

func transportConfigChanged(a, b localsettings.TunnelConfig) bool {
	return a.E2EE != b.E2EE || a.Identity != b.Identity || a.Enabled != b.Enabled ||
		strings.TrimSpace(a.RelayURL) != strings.TrimSpace(b.RelayURL) ||
		strings.TrimSpace(a.InstanceID) != strings.TrimSpace(b.InstanceID) ||
		strings.TrimSpace(a.Secret) != strings.TrimSpace(b.Secret)
}

func waitForDone(ctx context.Context, done chan struct{}, timeout time.Duration) {
	if done == nil {
		return
	}
	timer := time.NewTimer(timeout)
	defer timer.Stop()
	if ctx == nil {
		select {
		case <-done:
		case <-timer.C:
		}
		return
	}
	select {
	case <-done:
	case <-ctx.Done():
	case <-timer.C:
	}
}

// Close cancels the active tunnel session and waits briefly for cleanup.
func (m *Manager) Close(ctx context.Context) {
	m.mu.Lock()
	if m.closed {
		m.mu.Unlock()
		return
	}
	m.closed = true
	m.gen++
	cancel := m.activeCancel
	done := m.activeDone
	m.activeCancel = nil
	m.activeDone = nil
	m.status = Status{State: "disabled", RelayURL: m.cfg.RelayURL, InstanceID: m.cfg.InstanceID}
	m.mu.Unlock()
	if cancel != nil {
		cancel()
		waitForDone(ctx, done, shutdownTimeout)
	}
}

func (m *Manager) updateStatus(gen uint64, st Status) {
	m.mu.Lock()
	if m.closed || gen != m.gen {
		m.mu.Unlock()
		return
	}
	m.status = st
	cb := m.onState
	m.mu.Unlock()
	if cb != nil {
		cb(st)
	}
}

func (m *Manager) run(ctx context.Context, gen uint64, cfg localsettings.TunnelConfig, done chan struct{}) {
	defer close(done)
	backoff := initialBackoff
	for {
		if ctx.Err() != nil {
			return
		}
		onlineFor, err := m.serveSession(ctx, gen, cfg)
		if ctx.Err() != nil {
			return
		}
		kind, message := classifyError(err)
		delay, next := reconnectDelay(backoff, onlineFor, kind)
		backoff = next
		m.logger.Warn("tuka tunnel disconnected", "kind", kind, "detail", sanitizeDetail(err, cfg.Secret, cfg.InstanceID))
		m.updateStatus(gen, Status{
			State:      "error",
			RelayURL:   strings.TrimSpace(cfg.RelayURL),
			InstanceID: strings.TrimSpace(cfg.InstanceID),
			LastError:  message,
		})
		timer := time.NewTimer(delay)
		select {
		case <-ctx.Done():
			timer.Stop()
			return
		case <-timer.C:
		}
	}
}

func reconnectDelay(backoff, onlineFor time.Duration, kind string) (delay, next time.Duration) {
	// A stable connection resets the very first retry after disconnection.
	if onlineFor >= stableSessionAge {
		backoff = initialBackoff
	}
	next = min(backoff*2, maxBackoff)
	if kind == errorKindCredential {
		backoff = credentialRetry
	}
	// Keep retries spread out even when the exponential backoff has saturated.
	span := backoff / 4
	return min(backoff, maxBackoff-span) + rand.N(span), next
}

var (
	errorKindConfig     = "config"
	errorKindCredential = "credential"
	errorKindTimeout    = "timeout"
	errorKindNetwork    = "network"
	errorKindSession    = "session"
)

type tunnelError struct {
	kind    string
	message string
	err     error
}

func (e *tunnelError) Error() string {
	if e.err != nil {
		return e.message + ": " + e.err.Error()
	}
	return e.message
}

func (e *tunnelError) Unwrap() error { return e.err }

func classifyError(err error) (string, string) {
	if err == nil {
		return errorKindNetwork, "隧道连接已断开"
	}
	var te *tunnelError
	if errors.As(err, &te) {
		return te.kind, te.message
	}
	switch {
	case errors.Is(err, context.DeadlineExceeded):
		return errorKindTimeout, "连接 Relay 超时"
	case errors.Is(err, context.Canceled):
		return errorKindNetwork, "隧道连接已停止"
	case errors.Is(err, websocket.ErrMessageTooBig):
		return errorKindSession, "隧道 WebSocket 消息超过 1 MiB"
	case errors.Is(err, io.EOF), errors.Is(err, net.ErrClosed), errors.Is(err, yamux.ErrSessionShutdown):
		return errorKindNetwork, "隧道连接已断开"
	default:
		var netErr net.Error
		if errors.As(err, &netErr) && netErr.Timeout() {
			return errorKindTimeout, "连接 Relay 超时"
		}
		return errorKindNetwork, "隧道连接中断"
	}
}

func sanitizeDetail(err error, secret, instanceID string) string {
	if err == nil {
		return ""
	}
	text := err.Error()
	if secret != "" {
		text = strings.ReplaceAll(text, secret, "[redacted]")
	}
	if len(text) > 400 {
		text = text[:400]
	}
	return text
}

// serveSession reports only time spent online, excluding handshake and shutdown.
func (m *Manager) serveSession(ctx context.Context, gen uint64, cfg localsettings.TunnelConfig) (time.Duration, error) {
	relayURL := strings.TrimSpace(cfg.RelayURL)
	instanceID := strings.TrimSpace(cfg.InstanceID)
	secret := strings.TrimSpace(cfg.Secret)
	connectURL, err := localsettings.TunnelConnectURL(relayURL)
	if err != nil {
		return 0, &tunnelError{kind: errorKindConfig, message: "隧道 Relay 地址无效", err: err}
	}
	if _, err := localsettings.ValidateTunnelInstanceID(instanceID); err != nil {
		return 0, &tunnelError{kind: errorKindConfig, message: "隧道实例 ID 无效", err: err}
	}
	if cfg.E2EE {
		connectURL = strings.TrimSuffix(connectURL, "/tunnel/v1/connect") + "/tunnel/v2/connect"
	} else if !localsettings.IsValidTunnelSecret(secret) {
		return 0, &tunnelError{kind: errorKindConfig, message: "隧道密钥无效", err: nil}
	}

	sessionCtx, sessionCancel := context.WithCancel(ctx)
	defer sessionCancel()

	transport := &http.Transport{
		Proxy:               hostenv.ProxyFromEnvironment,
		TLSClientConfig:     &tls.Config{MinVersion: tls.VersionTLS12, RootCAs: m.RootCAs},
		TLSHandshakeTimeout: handshakeTimeout,
		ForceAttemptHTTP2:   false,
		DisableKeepAlives:   true,
		DialContext: (&net.Dialer{
			Timeout:   handshakeTimeout,
			KeepAlive: 30 * time.Second,
		}).DialContext,
	}
	defer transport.CloseIdleConnections()
	httpClient := &http.Client{
		Transport: transport,
		CheckRedirect: func(*http.Request, []*http.Request) error {
			return http.ErrUseLastResponse
		},
	}
	header := http.Header{}
	if !cfg.E2EE {
		header.Set("Authorization", "Bearer "+secret)
		header.Set("X-Tuka-Instance-ID", instanceID)
	}

	dialCtx, dialCancel := context.WithTimeout(sessionCtx, handshakeTimeout)
	ws, resp, dialErr := websocket.Dial(dialCtx, connectURL, &websocket.DialOptions{
		HTTPClient: httpClient,
		HTTPHeader: header,
	})
	dialCancel()
	if dialErr != nil {
		if sessionCtx.Err() != nil {
			return 0, sessionCtx.Err()
		}
		statusCode := 0
		if resp != nil {
			statusCode = resp.StatusCode
		}
		if cfg.E2EE && (statusCode == 401 || statusCode == 403 || statusCode == 404) {
			return 0, &tunnelError{kind: errorKindConfig, message: "中继不支持加密注册或拒绝连接", err: dialErr}
		}
		if statusCode == http.StatusUnauthorized || statusCode == http.StatusForbidden {
			return 0, &tunnelError{kind: errorKindCredential, message: "隧道鉴权失败，请检查实例 ID 与密钥", err: dialErr}
		}
		if statusCode == http.StatusNotFound {
			return 0, &tunnelError{kind: errorKindConfig, message: "Relay 未配置该实例或路由不存在", err: dialErr}
		}
		if statusCode == http.StatusTooManyRequests {
			return 0, &tunnelError{kind: errorKindNetwork, message: "Relay 握手限流，稍后重试", err: dialErr}
		}
		if resp != nil && resp.Body != nil {
			_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 1024))
			_ = resp.Body.Close()
		}
		if errors.Is(dialErr, context.DeadlineExceeded) || errors.Is(dialCtx.Err(), context.DeadlineExceeded) {
			return 0, &tunnelError{kind: errorKindTimeout, message: "连接 Relay 超时", err: dialErr}
		}
		var certErr *tls.CertificateVerificationError
		if errors.As(dialErr, &certErr) {
			return 0, &tunnelError{kind: errorKindConfig, message: "Relay TLS 证书校验失败", err: dialErr}
		}
		return 0, &tunnelError{kind: errorKindNetwork, message: "无法连接 Relay", err: dialErr}
	}
	var inner *tls.Config
	if cfg.E2EE {
		inner, err = authenticateDevice(sessionCtx, ws, cfg)
		if err != nil {
			ws.CloseNow()
			return 0, &tunnelError{kind: errorKindCredential, message: "加密中继注册失败，请检查服务地址、版本及配额", err: err}
		}
	}
	wsConn := websocket.NetConn(sessionCtx, ws, websocket.MessageBinary)
	// NetConn disables the message limit, so restore it before yamux starts reading.
	ws.SetReadLimit(1 << 20)

	ycfg := yamux.DefaultConfig()
	ycfg.EnableKeepAlive = true
	ycfg.KeepAliveInterval = keepAliveInterval
	ycfg.MaxStreamWindowSize = streamWindowSize
	ycfg.LogOutput = io.Discard
	session, err := yamux.Server(wsConn, ycfg)
	if err != nil {
		_ = ws.CloseNow()
		_ = wsConn.Close()
		return 0, &tunnelError{kind: errorKindSession, message: "隧道会话初始化失败", err: err}
	}

	httpSrv := &http.Server{
		Handler:           m.handler,
		BaseContext:       func(net.Listener) context.Context { return sessionCtx },
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       2 * time.Minute,
		MaxHeaderBytes:    1 << 20,
		ErrorLog:          slog.NewLogLogger(m.logger.Handler(), slog.LevelError),
	}
	if inner != nil {
		httpSrv.BaseContext = func(net.Listener) context.Context { return context.WithValue(sessionCtx, DeviceIDKey{}, instanceID) }
		httpSrv.TLSConfig = inner
		httpSrv.HTTP2 = &http.HTTP2Config{MaxConcurrentStreams: 32}
		httpSrv.Handler = http.MaxBytesHandler(m.handler, 64<<20)
	}
	serveDone := make(chan error, 1)
	go func() {
		if inner != nil {
			serveDone <- httpSrv.ServeTLS(session, "", "")
		} else {
			serveDone <- httpSrv.Serve(session)
		}
	}()
	connectedAt := time.Now()
	m.updateStatus(gen, Status{
		State:       "connected",
		RelayURL:    relayURL,
		InstanceID:  instanceID,
		ConnectedAt: connectedAt.UTC().Format(time.RFC3339),
	})

	var serveErr error
	select {
	case <-sessionCtx.Done():
		serveErr = sessionCtx.Err()
	case serveErr = <-serveDone:
		if serveErr == nil || errors.Is(serveErr, http.ErrServerClosed) {
			serveErr = yamux.ErrSessionShutdown
		}
	}

	onlineFor := time.Since(connectedAt)
	// Tear down: stop accepting new streams, bounded graceful drain, then force
	// close active streams (SSE included) before closing the yamux session.
	shutdownCtx, shutdownCancel := context.WithTimeout(context.Background(), shutdownTimeout)
	_ = httpSrv.Shutdown(shutdownCtx)
	shutdownCancel()
	_ = httpSrv.Close()
	sessionCancel()
	_ = ws.CloseNow()
	_ = session.Close()
	_ = wsConn.Close()
	if ctx.Err() != nil {
		return onlineFor, ctx.Err()
	}
	return onlineFor, serveErr
}

// Compile-time check that yamux.Session satisfies net.Listener.
var _ net.Listener = (*yamux.Session)(nil)
