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
)

// RemoteListenerManager supervises the optional second HTTP listener used by
// remote Web/Android clients. Binding failures never impact the primary
// Desktop sidecar channel.
type RemoteListenerManager struct {
	mu       sync.Mutex
	server   *api.Server
	events   *api.EventHub
	logger   *slog.Logger
	baseCtx  context.Context
	httpSrv  *http.Server
	listener net.Listener
	status   api.RemoteStatus
}

func newRemoteListenerManager(baseCtx context.Context, server *api.Server, events *api.EventHub, logger *slog.Logger) *RemoteListenerManager {
	if baseCtx == nil {
		baseCtx = context.Background()
	}
	if logger == nil {
		logger = slog.Default()
	}
	return &RemoteListenerManager{
		server:  server,
		events:  events,
		logger:  logger,
		baseCtx: baseCtx,
		status: api.RemoteStatus{
			State: "disabled",
			Addr:  localsettings.DefaultRemoteAddr,
		},
	}
}

// Status returns a snapshot of the remote listener's current status.
func (m *RemoteListenerManager) Status() api.RemoteStatus {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.status
}

// Apply reconciles the running remote listener with cfg without restarting tukad.
func (m *RemoteListenerManager) Apply(ctx context.Context, cfg localsettings.RemoteAccessConfig) api.RemoteStatus {
	m.mu.Lock()
	defer m.mu.Unlock()

	addr := strings.TrimSpace(cfg.Addr)
	if addr == "" {
		addr = localsettings.DefaultRemoteAddr
	}
	pub := strings.TrimRight(strings.TrimSpace(cfg.PublicBaseURL), "/")

	m.server.SetRemoteRuntime(cfg.Token, cfg.AllowedOrigins)

	if !cfg.Enabled {
		m.stopLocked(ctx)
		m.status = api.RemoteStatus{
			State:         "disabled",
			Enabled:       false,
			Addr:          addr,
			PublicBaseURL: pub,
		}
		m.publishLocked()
		return m.status
	}

	// If already listening on the exact same address, keep the socket open and
	// only refresh metadata/token/CORS.
	if m.httpSrv != nil && m.listener != nil && m.status.State == "listening" && m.status.Addr == addr {
		m.status.PublicBaseURL = pub
		m.publishLocked()
		return m.status
	}

	m.stopLocked(ctx)

	if len(strings.TrimSpace(cfg.Token)) < api.MinimumInternalAPIKeyBytes {
		m.status = api.RemoteStatus{
			State:         "error",
			Enabled:       true,
			Addr:          addr,
			PublicBaseURL: pub,
			LastError:     "远程访问 Token 未生成或长度不足",
		}
		m.publishLocked()
		return m.status
	}

	ln, err := net.Listen("tcp", addr)
	if err != nil {
		m.logger.Warn("remote listener bind failed", "addr", addr, "error", err)
		m.status = api.RemoteStatus{
			State:         "error",
			Enabled:       true,
			Addr:          addr,
			PublicBaseURL: pub,
			LastError:     err.Error(),
		}
		m.publishLocked()
		return m.status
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
	m.listener = ln
	m.httpSrv = srv
	m.status = api.RemoteStatus{
		State:         "listening",
		Enabled:       true,
		Addr:          addr,
		BoundAddr:     boundAddr,
		PublicBaseURL: pub,
	}
	m.logger.Info("tuka remote listener started", "addr", boundAddr)
	m.publishLocked()

	go func(activeSrv *http.Server, activeLn net.Listener) {
		if serveErr := activeSrv.Serve(activeLn); serveErr != nil && !errors.Is(serveErr, http.ErrServerClosed) {
			m.mu.Lock()
			if m.httpSrv == activeSrv {
				m.httpSrv = nil
				m.listener = nil
				m.status.State = "error"
				m.status.BoundAddr = ""
				m.status.LastError = serveErr.Error()
				m.publishLocked()
			}
			m.mu.Unlock()
			m.logger.Warn("remote listener stopped unexpectedly", "error", serveErr)
		}
	}(srv, ln)

	return m.status
}

// Close gracefully shuts down the remote listener if active.
func (m *RemoteListenerManager) Close(ctx context.Context) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.stopLocked(ctx)
}

func (m *RemoteListenerManager) stopLocked(ctx context.Context) {
	if m.httpSrv == nil {
		return
	}
	srv := m.httpSrv
	m.httpSrv = nil
	m.listener = nil
	shutCtx := ctx
	if shutCtx == nil {
		var cancel context.CancelFunc
		shutCtx, cancel = context.WithTimeout(context.Background(), 3*time.Second)
		defer cancel()
	}
	_ = srv.Shutdown(shutCtx)
}

func (m *RemoteListenerManager) publishLocked() {
	if m.events == nil {
		return
	}
	m.events.Publish("remote_status", map[string]any{
		"state":         m.status.State,
		"enabled":       m.status.Enabled,
		"addr":          m.status.Addr,
		"boundAddr":     m.status.BoundAddr,
		"publicBaseUrl": m.status.PublicBaseURL,
		"lastError":     m.status.LastError,
	})
}
