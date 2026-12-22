package harness

import (
	"context"
	"errors"
	"log/slog"
	"net"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/tunnel"
)

const remoteEntryShutdownTimeout = 3 * time.Second

// RemoteListenerManager supervises the optional TCP listener and outbound
// tunnel used by remote Web/Android clients. Failures in one entry never
// impact the primary Desktop sidecar channel or the other remote entry.
type RemoteListenerManager struct {
	applyMu sync.Mutex // serializes Apply/Close; never held while waiting without bound
	mu      sync.Mutex // guards httpSrv/listener/status snapshots only

	server   *api.Server
	events   *api.EventHub
	logger   *slog.Logger
	baseCtx  context.Context
	httpSrv  *http.Server
	listener net.Listener
	status   api.RemoteStatus
	tunnel   *tunnel.Manager
}

func newRemoteListenerManager(baseCtx context.Context, server *api.Server, events *api.EventHub, logger *slog.Logger) *RemoteListenerManager {
	if baseCtx == nil {
		baseCtx = context.Background()
	}
	if logger == nil {
		logger = slog.Default()
	}
	m := &RemoteListenerManager{
		server:  server,
		events:  events,
		logger:  logger,
		baseCtx: baseCtx,
		status: api.RemoteStatus{
			State:  "disabled",
			Addr:   localsettings.DefaultRemoteAddr,
			Tunnel: api.TunnelStatus{State: "disabled"},
		},
	}
	m.tunnel = tunnel.NewManager(baseCtx, server.RemoteHandler(), logger, m.handleTunnelStatus)
	return m
}

// Status returns a snapshot of the remote listener and tunnel status.
func (m *RemoteListenerManager) Status() api.RemoteStatus {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.status
}

// Apply reconciles the running remote entries with cfg without restarting tukad.
func (m *RemoteListenerManager) Apply(ctx context.Context, cfg localsettings.RemoteAccessConfig) api.RemoteStatus {
	m.applyMu.Lock()
	defer m.applyMu.Unlock()

	addr := strings.TrimSpace(cfg.Addr)
	if addr == "" {
		addr = localsettings.DefaultRemoteAddr
	}
	pub := strings.TrimRight(strings.TrimSpace(cfg.PublicBaseURL), "/")

	// Shared business auth and dynamic CORS always refresh, even when neither
	// entry is enabled, so revocations take effect immediately.
	m.server.SetRemoteTerminalEnabled(cfg.TerminalEnabled())
	m.server.SetRemoteRuntime(cfg.Token, cfg.AllowedOrigins)

	m.reconcileTCP(ctx, cfg, addr, pub)
	if m.tunnel != nil {
		// Tunnel status updates are authoritative via handleTunnelStatus so a
		// fast reconnect can never be overwritten by an older Apply snapshot.
		m.tunnel.Apply(ctx, cfg)
	}

	snapshot := m.Status()
	m.publish(snapshot)
	return snapshot
}

func tunnelStatusFrom(st tunnel.Status) api.TunnelStatus {
	return api.TunnelStatus{
		State:       st.State,
		RelayURL:    st.RelayURL,
		InstanceID:  st.InstanceID,
		ConnectedAt: st.ConnectedAt,
		LastError:   st.LastError,
	}
}

func (m *RemoteListenerManager) reconcileTCP(ctx context.Context, cfg localsettings.RemoteAccessConfig, addr, pub string) {
	if !cfg.Enabled {
		m.stopTCP(ctx, false)
		m.mu.Lock()
		m.status.State = "disabled"
		m.status.Enabled = false
		m.status.Addr = addr
		m.status.BoundAddr = ""
		m.status.PublicBaseURL = pub
		m.status.LastError = ""
		m.mu.Unlock()
		return
	}

	if len(strings.TrimSpace(cfg.Token)) < api.MinimumInternalAPIKeyBytes {
		m.stopTCP(ctx, false)
		m.mu.Lock()
		m.status.State = "error"
		m.status.Enabled = true
		m.status.Addr = addr
		m.status.BoundAddr = ""
		m.status.PublicBaseURL = pub
		m.status.LastError = "远程访问 Token 未生成或长度不足"
		m.mu.Unlock()
		return
	}

	m.mu.Lock()
	keep := m.httpSrv != nil && m.listener != nil && m.status.State == "listening" && m.status.Addr == addr
	if keep {
		m.status.Enabled = true
		m.status.PublicBaseURL = pub
		m.mu.Unlock()
		return
	}
	m.mu.Unlock()

	m.stopTCP(ctx, true)

	ln, err := net.Listen("tcp", addr)
	if err != nil {
		m.logger.Warn("remote listener bind failed", "addr", addr, "error", err)
		m.mu.Lock()
		m.status.State = "error"
		m.status.Enabled = true
		m.status.Addr = addr
		m.status.BoundAddr = ""
		m.status.PublicBaseURL = pub
		m.status.LastError = err.Error()
		m.mu.Unlock()
		return
	}

	boundAddr := ln.Addr().String()
	srv := &http.Server{
		Addr:              boundAddr,
		Handler:           m.server.RemoteHandler(),
		BaseContext:       func(net.Listener) context.Context { return m.baseCtx },
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       2 * time.Minute,
		MaxHeaderBytes:    1 << 20,
		ErrorLog:          slog.NewLogLogger(m.logger.Handler(), slog.LevelError),
	}
	m.mu.Lock()
	m.listener = ln
	m.httpSrv = srv
	m.status.State = "listening"
	m.status.Enabled = true
	m.status.Addr = addr
	m.status.BoundAddr = boundAddr
	m.status.PublicBaseURL = pub
	m.status.LastError = ""
	m.mu.Unlock()
	m.logger.Info("tuka remote listener started", "addr", boundAddr)

	go func(activeSrv *http.Server, activeLn net.Listener) {
		if serveErr := activeSrv.Serve(activeLn); serveErr != nil && !errors.Is(serveErr, http.ErrServerClosed) {
			m.mu.Lock()
			if m.httpSrv == activeSrv {
				m.httpSrv = nil
				m.listener = nil
				m.status.State = "error"
				m.status.BoundAddr = ""
				m.status.LastError = serveErr.Error()
				snapshot := m.status
				m.mu.Unlock()
				m.publish(snapshot)
				m.logger.Warn("remote listener stopped unexpectedly", "error", serveErr)
			} else {
				m.mu.Unlock()
			}
		}
	}(srv, ln)
}

// Close cancels the tunnel and gracefully stops the TCP listener if active.
func (m *RemoteListenerManager) Close(ctx context.Context) {
	m.applyMu.Lock()
	defer m.applyMu.Unlock()
	var wg sync.WaitGroup
	wg.Add(2)
	go func() {
		defer wg.Done()
		m.stopTCP(ctx, true)
	}()
	go func() {
		defer wg.Done()
		if m.tunnel != nil {
			m.tunnel.Close(ctx)
		}
	}()
	wg.Wait()
}

func (m *RemoteListenerManager) stopTCP(ctx context.Context, wait bool) {
	m.mu.Lock()
	srv, ln := m.httpSrv, m.listener
	m.httpSrv = nil
	m.listener = nil
	m.mu.Unlock()
	if srv == nil {
		return
	}
	// Release the port before Apply returns, even if Serve hasn't registered
	// the listener with http.Server yet. Shutdown drains existing requests.
	if ln != nil {
		_ = ln.Close()
	}
	if !wait {
		go shutdownHTTPServer(srv, ctx)
		return
	}
	shutdownHTTPServer(srv, ctx)
}

func shutdownHTTPServer(srv *http.Server, ctx context.Context) {
	parent := context.Background()
	if ctx != nil {
		parent = context.WithoutCancel(ctx)
	}
	shutCtx, cancel := context.WithTimeout(parent, remoteEntryShutdownTimeout)
	defer cancel()
	if err := srv.Shutdown(shutCtx); err != nil {
		_ = srv.Close()
	}
}

func (m *RemoteListenerManager) handleTunnelStatus(st tunnel.Status) {
	m.mu.Lock()
	m.status.Tunnel = tunnelStatusFrom(st)
	snapshot := m.status
	m.mu.Unlock()
	m.publish(snapshot)
}

func (m *RemoteListenerManager) publish(st api.RemoteStatus) {
	if m.events == nil {
		return
	}
	m.events.PublishLocalAdmin("remote_status", map[string]any{
		"state":         st.State,
		"enabled":       st.Enabled,
		"addr":          st.Addr,
		"boundAddr":     st.BoundAddr,
		"publicBaseUrl": st.PublicBaseURL,
		"lastError":     st.LastError,
		"tunnel":        st.Tunnel,
	})
}
