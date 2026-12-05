package browseragent

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	"embed"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"log/slog"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/gorilla/websocket"
)

//go:embed extension/*
var embeddedExtensionFS embed.FS

const (
	DefaultRelayAddr = "127.0.0.1:19222"
	ModeExtension    = "extension_bridge"

	relayTokenFileName = "browser-relay-token"
	relayExtDirName    = "browser-extension"

	defaultExtPingInterval        = 15 * time.Second
	defaultExtReadTimeout         = 45 * time.Second
	defaultExtProbeTimeout        = 2500 * time.Millisecond
	defaultTabGroupPrepareTimeout = 4 * time.Second
)

// TabGroupPrepareResult reports the outcome of a prepare_tab_group RPC to the
// connected browser extension.
type TabGroupPrepareResult struct {
	Supported bool   `json:"supported"`
	Found     bool   `json:"found"`
	Reused    bool   `json:"reused,omitempty"`
	Adopted   bool   `json:"adopted,omitempty"`
	GroupID   int    `json:"groupId,omitempty"`
	TargetID  string `json:"targetId,omitempty"`
	Title     string `json:"title,omitempty"`
	Color     string `json:"color,omitempty"`
	Error     string `json:"error,omitempty"`
}

type relayConn struct {
	ws        *websocket.Conn
	writeMu   sync.Mutex
	closeOnce sync.Once
	stateful  atomic.Bool
}

func (c *relayConn) writeText(data []byte) error {
	c.writeMu.Lock()
	defer c.writeMu.Unlock()
	_ = c.ws.SetWriteDeadline(time.Now().Add(15 * time.Second))
	return c.ws.WriteMessage(websocket.TextMessage, data)
}

func (c *relayConn) writePing(payload []byte) error {
	c.writeMu.Lock()
	defer c.writeMu.Unlock()
	return c.ws.WriteControl(websocket.PingMessage, payload, time.Now().Add(5*time.Second))
}

func (c *relayConn) close() {
	c.closeOnce.Do(func() {
		c.writeMu.Lock()
		defer c.writeMu.Unlock()
		_ = c.ws.WriteControl(
			websocket.CloseMessage,
			websocket.FormatCloseMessage(websocket.CloseNormalClosure, "closing"),
			time.Now().Add(time.Second),
		)
		_ = c.ws.Close()
	})
}

// CDPRelay bridges the Tuka Browser Bridge MV3 extension (which uses
// chrome.debugger without any remote debugging approval dialog) to a standard
// loopback CDP WebSocket endpoint consumed by agent-browser.
type CDPRelay struct {
	controlMu           sync.Mutex
	onTakeover          func()
	addr                string
	token               string
	extDir              string
	logger              *slog.Logger
	allowEmptyExtOrigin bool
	extPingInterval     time.Duration
	extReadTimeout      time.Duration

	ln     net.Listener
	server *http.Server

	mu                sync.RWMutex
	extConn           *relayConn
	extBrowser        string
	extVersion        string
	extServerPing     bool
	extTakeoverState  bool
	extNamedTabGroups bool
	activeTabGroup    TabGroupSpec
	takeoverCount     int
	controlRevoked    bool
	controlReleased   bool
	controlLeaseID    string
	extControlLeases  bool
	pendingControl    map[string]chan string
	extLastSeen       time.Time
	everConnected     bool
	cdpConn           *relayConn
	connCh            chan struct{}
	closed            bool

	pingMu       sync.Mutex
	pendingPings map[string]chan struct{}
	pingSeq      atomic.Uint64

	tabGroupMu       sync.Mutex
	pendingTabGroups map[string]chan TabGroupPrepareResult
	tabGroupSeq      atomic.Uint64
}

type relayConfig struct {
	OnTakeover          func()
	Addr                string
	DataDir             string
	Logger              *slog.Logger
	AllowEmptyExtOrigin bool
	ExtPingInterval     time.Duration
	ExtReadTimeout      time.Duration
}

func startCDPRelay(cfg relayConfig) (*CDPRelay, error) {
	addr := strings.TrimSpace(cfg.Addr)
	if addr == "" {
		addr = DefaultRelayAddr
	}
	host, _, err := net.SplitHostPort(addr)
	if err != nil {
		return nil, fmt.Errorf("invalid browser relay addr %q: %w", addr, err)
	}
	if host != "127.0.0.1" && host != "localhost" && host != "::1" {
		return nil, fmt.Errorf("browser relay addr %q must bind to loopback only", addr)
	}
	logger := cfg.Logger
	if logger == nil {
		logger = slog.Default()
	}
	pingInterval := cfg.ExtPingInterval
	if pingInterval <= 0 {
		pingInterval = defaultExtPingInterval
	}
	readTimeout := cfg.ExtReadTimeout
	if readTimeout <= 0 {
		readTimeout = defaultExtReadTimeout
	}

	token, err := loadOrCreateRelayToken(cfg.DataDir)
	if err != nil {
		return nil, fmt.Errorf("init browser relay token: %w", err)
	}

	ln, err := net.Listen("tcp", addr)
	if err != nil {
		return nil, fmt.Errorf("listen browser relay on %s: %w", addr, err)
	}

	boundAddr := ln.Addr().String()
	extRelayURL := fmt.Sprintf("ws://%s/extension", boundAddr)
	var extDir string
	if strings.TrimSpace(cfg.DataDir) != "" {
		extDir, err = syncExtensionDir(cfg.DataDir, extRelayURL, token)
		if err != nil {
			_ = ln.Close()
			return nil, fmt.Errorf("sync browser extension directory: %w", err)
		}
	}

	r := &CDPRelay{
		onTakeover:          cfg.OnTakeover,
		addr:                boundAddr,
		token:               token,
		extDir:              extDir,
		logger:              logger,
		allowEmptyExtOrigin: cfg.AllowEmptyExtOrigin,
		extPingInterval:     pingInterval,
		extReadTimeout:      readTimeout,
		ln:                  ln,
		connCh:              make(chan struct{}),
		pendingPings:        make(map[string]chan struct{}),
		pendingTabGroups:    make(map[string]chan TabGroupPrepareResult),
	}

	mux := http.NewServeMux()
	mux.HandleFunc("/extension", r.handleExtensionWS)
	mux.HandleFunc("/devtools/browser/", r.handleCDPClientWS)

	r.server = &http.Server{
		Handler:           mux,
		ReadHeaderTimeout: 10 * time.Second,
	}
	go func() {
		if serveErr := r.server.Serve(ln); serveErr != nil && !errors.Is(serveErr, http.ErrServerClosed) {
			r.logger.Warn("browser CDP relay stopped unexpectedly", "error", serveErr)
		}
	}()

	logger.Info("browser CDP extension relay listening",
		"addr", boundAddr,
		"extension_dir", extDir)
	return r, nil
}

// notifyConnStateLocked wakes any goroutine waiting in WaitConnected.
// Caller must hold r.mu.Lock().
func (r *CDPRelay) notifyConnStateLocked() {
	if r.connCh != nil {
		close(r.connCh)
		r.connCh = make(chan struct{})
	}
}

// Connected reports whether the browser extension is currently attached to this relay.
func (r *CDPRelay) Connected() bool {
	if r == nil {
		return false
	}
	r.mu.RLock()
	defer r.mu.RUnlock()
	return !r.closed && r.extConn != nil
}

// EverConnected reports whether the browser extension has connected to this
// relay at least once since startup.
func (r *CDPRelay) EverConnected() bool {
	if r == nil {
		return false
	}
	r.mu.RLock()
	defer r.mu.RUnlock()
	return r.everConnected
}

// WaitConnected blocks until the extension connects (or ctx expires / relay closes).
func (r *CDPRelay) WaitConnected(ctx context.Context) bool {
	if r == nil {
		return false
	}
	for {
		r.mu.RLock()
		if r.closed {
			r.mu.RUnlock()
			return false
		}
		if r.extConn != nil {
			r.mu.RUnlock()
			return true
		}
		ch := r.connCh
		r.mu.RUnlock()

		select {
		case <-ctx.Done():
			return false
		case <-ch:
		}
	}
}

// BrowserKind returns the browser reported by the connected extension ("edge" or "chrome").
func (r *CDPRelay) BrowserKind() string {
	if r == nil {
		return ""
	}
	r.mu.RLock()
	defer r.mu.RUnlock()
	return r.extBrowser
}

// CDPWebSocketURL returns the authenticated loopback CDP WebSocket endpoint
// for agent-browser --cdp.
func (r *CDPRelay) CDPWebSocketURL() string {
	if r == nil {
		return ""
	}
	return fmt.Sprintf("ws://%s/devtools/browser/%s", r.addr, r.token)
}

// ExtensionDir returns the materialized unpacked extension path on disk (empty if DataDir was unset).
func (r *CDPRelay) ExtensionDir() string {
	if r == nil {
		return ""
	}
	return r.extDir
}

// Addr returns the bound loopback host:port of the relay.
func (r *CDPRelay) Addr() string {
	if r == nil {
		return ""
	}
	return r.addr
}

// Token returns the shared secret token for this relay.
func (r *CDPRelay) Token() string {
	if r == nil {
		return ""
	}
	return r.token
}

// PingExtension verifies that the currently connected extension service worker
// is responsive. If the probe times out or fails, the stale extension (and any
// associated CDP client) connection is proactively closed so both sides recover.
func (r *CDPRelay) PingExtension(ctx context.Context) error {
	if r == nil {
		return errors.New("browser relay is not initialized")
	}
	if ctx == nil {
		ctx = context.Background()
	}
	if _, hasDeadline := ctx.Deadline(); !hasDeadline {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, defaultExtProbeTimeout)
		defer cancel()
	}

	r.mu.RLock()
	if r.closed || r.extConn == nil || r.controlRevoked {
		r.mu.RUnlock()
		return errors.New("browser extension not connected")
	}
	ext := r.extConn
	supportsServerPing := r.extServerPing
	lastSeen := r.extLastSeen
	r.mu.RUnlock()

	if !supportsServerPing {
		// Backward-compatible liveness check for 0.1.0 extension or test mocks:
		// ensure recent activity and verify TCP/WS transport via RFC 6455 Ping.
		if !lastSeen.IsZero() && time.Since(lastSeen) > r.extReadTimeout {
			r.dropExtensionConn(ext, "extension read deadline exceeded")
			return errors.New("browser extension connection stale")
		}
		if err := ext.writePing([]byte("tuka-probe")); err != nil {
			r.dropExtensionConn(ext, fmt.Sprintf("extension ping write failed: %v", err))
			return err
		}
		return nil
	}

	id := fmt.Sprintf("probe-%d", r.pingSeq.Add(1))
	ch := make(chan struct{})
	r.pingMu.Lock()
	r.pendingPings[id] = ch
	r.pingMu.Unlock()

	cleanup := func() {
		r.pingMu.Lock()
		delete(r.pendingPings, id)
		r.pingMu.Unlock()
	}
	defer cleanup()

	payload, _ := json.Marshal(map[string]string{
		"type": "ping",
		"id":   id,
	})
	if err := ext.writeText(payload); err != nil {
		r.dropExtensionConn(ext, fmt.Sprintf("extension probe write failed: %v", err))
		return fmt.Errorf("extension probe write failed: %w", err)
	}

	select {
	case <-ch:
		// Confirm the same extension connection is still active (chan may also be
		// closed on disconnect).
		r.mu.RLock()
		stillSame := !r.closed && r.extConn == ext
		r.mu.RUnlock()
		if !stillSame {
			return errors.New("browser extension disconnected during probe")
		}
		return nil
	case <-ctx.Done():
		r.dropExtensionConn(ext, "extension probe timed out")
		return fmt.Errorf("browser extension probe timed out: %w", ctx.Err())
	}
}

// BeginTakeover marks a browser automation takeover as active and notifies
// the connected extension so attached tabs display active takeover indicators
// (such as the in-use tab favicon and virtual cursor). Calling the returned
// release function restores the tabs once no active takeovers remain.
func (r *CDPRelay) BeginTakeover() func() {
	if r == nil {
		return func() {}
	}
	r.mu.Lock()
	r.takeoverCount++
	becameActive := r.takeoverCount == 1
	ext := r.extConn
	r.mu.Unlock()

	if becameActive && ext != nil {
		_ = ext.writeText([]byte(`{"type":"takeover_state","active":true}`))
	}

	var once sync.Once
	return func() {
		once.Do(func() {
			r.mu.Lock()
			if r.takeoverCount > 0 {
				r.takeoverCount--
			}
			becameInactive := r.takeoverCount == 0
			extNow := r.extConn
			r.mu.Unlock()

			if becameInactive && extNow != nil {
				_ = extNow.writeText([]byte(`{"type":"takeover_state","active":false}`))
			}
		})
	}
}

// SupportsNamedTabGroups reports whether the currently connected extension
// advertises the "named_tab_groups" capability.
func (r *CDPRelay) SupportsNamedTabGroups() bool {
	if r == nil {
		return false
	}
	r.mu.RLock()
	defer r.mu.RUnlock()
	return !r.closed && r.extConn != nil && r.extNamedTabGroups
}

// SetTabGroup updates the active intent tab group context on the relay and
// pushes it to the connected extension if supported.
func (r *CDPRelay) SetTabGroup(spec TabGroupSpec) {
	if r == nil {
		return
	}
	normalized := normalizeTabGroupSpec(spec)
	r.mu.Lock()
	r.activeTabGroup = normalized
	ext := r.extConn
	supported := !r.closed && ext != nil && r.extNamedTabGroups
	r.mu.Unlock()

	if supported {
		payload, _ := json.Marshal(map[string]string{
			"type":  "tab_group_context",
			"title": normalized.Title,
			"color": normalized.Color,
		})
		_ = ext.writeText(payload)
	}
}

// PrepareTabGroup sets the active intent tab group on the connected extension
// and asks it to locate an existing tab in that group (or adopt an unused blank
// placeholder tab). When the connected extension does not support named tab
// groups, it returns Supported=false without error.
func (r *CDPRelay) PrepareTabGroup(ctx context.Context, spec TabGroupSpec) (TabGroupPrepareResult, error) {
	normalized := normalizeTabGroupSpec(spec)
	if r == nil {
		return TabGroupPrepareResult{Supported: false, Title: normalized.Title, Color: normalized.Color}, nil
	}
	if ctx == nil {
		ctx = context.Background()
	}
	if _, hasDeadline := ctx.Deadline(); !hasDeadline {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, defaultTabGroupPrepareTimeout)
		defer cancel()
	}

	r.mu.Lock()
	r.activeTabGroup = normalized
	ext := r.extConn
	supported := !r.closed && ext != nil && r.extNamedTabGroups
	r.mu.Unlock()

	if !supported {
		return TabGroupPrepareResult{
			Supported: false,
			Title:     normalized.Title,
			Color:     normalized.Color,
		}, nil
	}

	id := fmt.Sprintf("tg-%d", r.tabGroupSeq.Add(1))
	ch := make(chan TabGroupPrepareResult, 1)
	r.tabGroupMu.Lock()
	r.pendingTabGroups[id] = ch
	r.tabGroupMu.Unlock()
	defer func() {
		r.tabGroupMu.Lock()
		delete(r.pendingTabGroups, id)
		r.tabGroupMu.Unlock()
	}()

	payload, _ := json.Marshal(map[string]string{
		"type":  "prepare_tab_group",
		"id":    id,
		"title": normalized.Title,
		"color": normalized.Color,
	})
	if err := ext.writeText(payload); err != nil {
		return TabGroupPrepareResult{
			Supported: true,
			Title:     normalized.Title,
			Color:     normalized.Color,
		}, fmt.Errorf("prepare_tab_group write failed: %w", err)
	}

	select {
	case res, ok := <-ch:
		if !ok {
			return TabGroupPrepareResult{
				Supported: true,
				Title:     normalized.Title,
				Color:     normalized.Color,
			}, errors.New("browser extension disconnected during prepare_tab_group")
		}
		res.Supported = true
		if res.Title == "" {
			res.Title = normalized.Title
		}
		if res.Color == "" {
			res.Color = normalized.Color
		}
		if res.Error != "" {
			return res, errors.New(res.Error)
		}
		return res, nil
	case <-ctx.Done():
		return TabGroupPrepareResult{
			Supported: true,
			Title:     normalized.Title,
			Color:     normalized.Color,
		}, fmt.Errorf("prepare_tab_group timed out: %w", ctx.Err())
	}
}

// ResetCDPClient closes the active agent-browser CDP client WebSocket (if any)
// and instructs the extension to detach stale debugger sessions, unblocking any
// agent-browser daemon stuck waiting on a wedged CDP command without requiring
// the user to manually reconnect the extension.
func (r *CDPRelay) ResetCDPClient(reason string) bool {
	if r == nil {
		return false
	}
	r.mu.Lock()
	cdp := r.cdpConn
	r.cdpConn = nil
	ext := r.extConn
	r.mu.Unlock()

	if cdp != nil {
		r.logger.Warn("resetting active CDP client connection", "reason", reason)
		cdp.close()
	}
	if ext != nil {
		_ = ext.writeText([]byte(`{"type":"client_disconnected"}`))
	}
	return cdp != nil
}

func (r *CDPRelay) dropExtensionConn(target *relayConn, reason string) {
	if target == nil {
		return
	}
	r.mu.Lock()
	var activeCDP *relayConn
	if r.extConn == target {
		r.extConn = nil
		r.extBrowser = ""
		r.extVersion = ""
		r.extServerPing = false
		r.extTakeoverState = false
		r.extNamedTabGroups = false
		activeCDP = r.cdpConn
		r.cdpConn = nil
		r.notifyConnStateLocked()
	}
	r.mu.Unlock()

	r.logger.Warn("dropping unhealthy browser extension connection", "reason", reason)
	target.close()
	if activeCDP != nil {
		activeCDP.close()
	}
	r.cancelPendingPings()
	r.cancelPendingTabGroups()
}

func (r *CDPRelay) cancelPendingPings() {
	r.pingMu.Lock()
	pending := r.pendingPings
	r.pendingPings = make(map[string]chan struct{})
	r.pingMu.Unlock()
	for _, ch := range pending {
		close(ch)
	}
}

func (r *CDPRelay) resolvePendingPing(id string) {
	if id == "" {
		return
	}
	r.pingMu.Lock()
	ch, ok := r.pendingPings[id]
	if ok {
		delete(r.pendingPings, id)
	}
	r.pingMu.Unlock()
	if ok {
		close(ch)
	}
}

func (r *CDPRelay) cancelPendingTabGroups() {
	r.tabGroupMu.Lock()
	pending := r.pendingTabGroups
	r.pendingTabGroups = make(map[string]chan TabGroupPrepareResult)
	r.tabGroupMu.Unlock()
	for _, ch := range pending {
		close(ch)
	}
}

func (r *CDPRelay) resolvePendingTabGroup(id string, res TabGroupPrepareResult) {
	if id == "" {
		return
	}
	r.tabGroupMu.Lock()
	ch, ok := r.pendingTabGroups[id]
	if ok {
		delete(r.pendingTabGroups, id)
	}
	r.tabGroupMu.Unlock()
	if ok {
		ch <- res
		close(ch)
	}
}

// Close shuts down the relay server and closes any active WebSocket connections.
func (r *CDPRelay) Close() {
	if r == nil {
		return
	}
	r.mu.Lock()
	if r.closed {
		r.mu.Unlock()
		return
	}
	r.closed = true
	ext := r.extConn
	cdp := r.cdpConn
	r.extConn = nil
	r.cdpConn = nil
	r.notifyConnStateLocked()
	r.mu.Unlock()

	r.cancelPendingPings()
	r.cancelPendingTabGroups()
	if cdp != nil {
		cdp.close()
	}
	if ext != nil {
		ext.close()
	}
	if r.server != nil {
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		_ = r.server.Shutdown(ctx)
		cancel()
	}
}

func (r *CDPRelay) validToken(candidate string) bool {
	if len(candidate) != len(r.token) || len(r.token) == 0 {
		return false
	}
	return subtle.ConstantTimeCompare([]byte(candidate), []byte(r.token)) == 1
}

func (r *CDPRelay) handleExtensionWS(w http.ResponseWriter, req *http.Request) {
	origin := strings.TrimSpace(req.Header.Get("Origin"))
	allowedOrigin := strings.HasPrefix(origin, "chrome-extension://") ||
		strings.HasPrefix(origin, "extension://") ||
		(origin == "" && r.allowEmptyExtOrigin)
	if !allowedOrigin {
		http.Error(w, "forbidden origin", http.StatusForbidden)
		return
	}
	if !r.validToken(strings.TrimSpace(req.URL.Query().Get("token"))) {
		http.Error(w, "unauthorized", http.StatusUnauthorized)
		return
	}

	upgrader := websocket.Upgrader{
		CheckOrigin: func(*http.Request) bool { return true },
	}
	ws, err := upgrader.Upgrade(w, req, nil)
	if err != nil {
		return
	}
	ws.SetReadLimit(32 << 20) // 32 MiB for large screenshots/DOM snapshots

	conn := &relayConn{ws: ws}
	now := time.Now()
	_ = ws.SetReadDeadline(now.Add(r.extReadTimeout))
	ws.SetPongHandler(func(string) error {
		t := time.Now()
		_ = ws.SetReadDeadline(t.Add(r.extReadTimeout))
		r.mu.Lock()
		if r.extConn == conn {
			r.extLastSeen = t
		}
		r.mu.Unlock()
		return nil
	})

	r.mu.Lock()
	if r.closed {
		r.mu.Unlock()
		conn.close()
		return
	}
	prev := r.extConn
	// When a new extension service worker replaces an older connection, its
	// in-memory sessionToTab/attachedTabs maps are empty. Always close any
	// existing CDP client so agent-browser reconnects cleanly instead of sending
	// stale sessionIds to the new service worker.
	prevCDP := r.cdpConn
	r.cdpConn = nil
	r.extConn = conn
	r.extBrowser = ""
	r.extVersion = ""
	r.extServerPing = false
	r.extTakeoverState = false
	r.extNamedTabGroups = false
	r.extLastSeen = now
	r.everConnected = true
	r.notifyConnStateLocked()
	r.mu.Unlock()
	if prev != nil {
		prev.close()
	}
	if prevCDP != nil {
		prevCDP.close()
	}

	r.logger.Info("browser extension connected to CDP relay", "origin", origin)

	stopPing := make(chan struct{})
	go func() {
		ticker := time.NewTicker(r.extPingInterval)
		defer ticker.Stop()
		for {
			select {
			case <-stopPing:
				return
			case <-ticker.C:
				r.mu.RLock()
				isCurrent := !r.closed && r.extConn == conn
				useAppPing := r.extServerPing
				r.mu.RUnlock()
				if !isCurrent {
					return
				}
				var pingErr error
				if useAppPing {
					pingErr = conn.writeText([]byte(`{"type":"ping"}`))
				} else {
					pingErr = conn.writePing([]byte("keepalive"))
				}
				if pingErr != nil {
					conn.close()
					return
				}
			}
		}
	}()

	var exitErr error
	defer func() {
		close(stopPing)
		r.mu.Lock()
		var activeCDP *relayConn
		wasCurrent := r.extConn == conn
		if wasCurrent {
			r.extConn = nil
			r.extBrowser = ""
			r.extVersion = ""
			r.extServerPing = false
			r.extTakeoverState = false
			r.extNamedTabGroups = false
			activeCDP = r.cdpConn
			r.cdpConn = nil
			r.notifyConnStateLocked()
		}
		r.mu.Unlock()
		conn.close()
		if activeCDP != nil {
			activeCDP.close()
		}
		if wasCurrent {
			r.cancelPendingPings()
			r.cancelPendingTabGroups()
		}
		if exitErr != nil {
			r.logger.Info("browser extension disconnected from CDP relay", "error", exitErr)
		} else {
			r.logger.Info("browser extension disconnected from CDP relay")
		}
	}()

	for {
		msgType, data, readErr := ws.ReadMessage()
		if readErr != nil {
			exitErr = readErr
			return
		}
		seen := time.Now()
		_ = ws.SetReadDeadline(seen.Add(r.extReadTimeout))
		r.mu.Lock()
		if r.extConn == conn {
			r.extLastSeen = seen
		}
		r.mu.Unlock()

		if msgType != websocket.TextMessage {
			continue
		}
		var ctrl struct {
			Type         string   `json:"type"`
			ID           string   `json:"id"`
			Browser      string   `json:"browser"`
			Version      string   `json:"version"`
			Capabilities []string `json:"capabilities"`
			Found        bool     `json:"found"`
			Reused       bool     `json:"reused"`
			Adopted      bool     `json:"adopted"`
			GroupID      int      `json:"groupId"`
			TargetID     string   `json:"targetId"`
			Title        string   `json:"title"`
			Color        string   `json:"color"`
			Error        string   `json:"error"`
		}
		if json.Unmarshal(data, &ctrl) == nil && ctrl.Type != "" {
			switch ctrl.Type {
			case "ping":
				if ctrl.ID != "" {
					resp, _ := json.Marshal(map[string]string{"type": "pong", "id": ctrl.ID})
					_ = conn.writeText(resp)
				} else {
					_ = conn.writeText([]byte(`{"type":"pong"}`))
				}
			case "pong":
				if ctrl.ID != "" {
					r.resolvePendingPing(ctrl.ID)
				}
			case "human_takeover":
				r.mu.Lock()
				if r.extConn != conn || ctrl.ID == "" || ctrl.ID != r.controlLeaseID {
					r.mu.Unlock()
					continue
				}
				r.controlLeaseID = ""
				r.controlRevoked = true
				cdp := r.cdpConn
				r.cdpConn = nil
				// Publish release only after cancelling the task. Otherwise its
				// cleanup could release the shared slot before the callback runs.
				if r.onTakeover != nil {
					r.onTakeover()
				}
				r.controlReleased = ctrl.Error == ""
				r.mu.Unlock()
				if cdp != nil {
					cdp.close()
				}
			case "control_result":
				r.mu.Lock()
				if ch := r.pendingControl[ctrl.ID]; r.extConn == conn && ch != nil {
					select {
					case ch <- ctrl.Error:
					default:
					}
				}
				r.mu.Unlock()
			case "tab_group_result":
				if ctrl.ID != "" {
					r.resolvePendingTabGroup(ctrl.ID, TabGroupPrepareResult{
						Supported: true,
						Found:     ctrl.Found,
						Reused:    ctrl.Reused,
						Adopted:   ctrl.Adopted,
						GroupID:   ctrl.GroupID,
						TargetID:  strings.TrimSpace(ctrl.TargetID),
						Title:     strings.TrimSpace(ctrl.Title),
						Color:     strings.TrimSpace(ctrl.Color),
						Error:     strings.TrimSpace(ctrl.Error),
					})
				}
			case "hello":
				b := strings.ToLower(strings.TrimSpace(ctrl.Browser))
				if b != BrowserEdge && b != BrowserChrome {
					b = BrowserEdge
				}
				supportsServerPing := false
				supportsTakeoverState := false
				supportsNamedTabGroups := false
				supportsControlLeases := false
				for _, capName := range ctrl.Capabilities {
					switch strings.ToLower(strings.TrimSpace(capName)) {
					case "server_ping":
						supportsServerPing = true
					case "takeover_state":
						supportsTakeoverState = true
					case "control_leases":
						supportsControlLeases = true
					case "named_tab_groups":
						supportsNamedTabGroups = true
					}
				}
				r.mu.Lock()
				var syncTakeoverActive *bool
				var syncTabGroup *TabGroupSpec
				if r.extConn == conn {
					r.extBrowser = b
					r.extVersion = strings.TrimSpace(ctrl.Version)
					r.extServerPing = supportsServerPing
					r.extTakeoverState = supportsTakeoverState
					r.extNamedTabGroups = supportsNamedTabGroups
					r.extControlLeases = supportsControlLeases
					if supportsTakeoverState {
						active := r.takeoverCount > 0
						syncTakeoverActive = &active
					}
					if supportsNamedTabGroups && r.activeTabGroup.Title != "" {
						tg := r.activeTabGroup
						syncTabGroup = &tg
					}
					r.notifyConnStateLocked()
				}
				r.mu.Unlock()
				if syncTakeoverActive != nil {
					if *syncTakeoverActive {
						_ = conn.writeText([]byte(`{"type":"takeover_state","active":true}`))
					} else {
						_ = conn.writeText([]byte(`{"type":"takeover_state","active":false}`))
					}
				}
				if syncTabGroup != nil {
					payload, _ := json.Marshal(map[string]string{
						"type":  "tab_group_context",
						"title": syncTabGroup.Title,
						"color": syncTabGroup.Color,
					})
					_ = conn.writeText(payload)
				}
				r.logger.Info("browser extension handshake completed",
					"browser", b,
					"version", strings.TrimSpace(ctrl.Version),
					"server_ping", supportsServerPing,
					"takeover_state", supportsTakeoverState,
					"named_tab_groups", supportsNamedTabGroups)
			}
			continue
		}

		r.mu.RLock()
		client := r.cdpConn
		r.mu.RUnlock()
		if client != nil {
			if writeErr := client.writeText(data); writeErr != nil {
				client.close()
			}
		}
	}
}

func isStatelessCDPProbe(data []byte) bool {
	var msg struct {
		Method    string `json:"method"`
		SessionID string `json:"sessionId"`
	}
	if json.Unmarshal(data, &msg) != nil {
		return false
	}
	return msg.SessionID == "" && msg.Method == "Browser.getVersion"
}

func (r *CDPRelay) handleCDPClientWS(w http.ResponseWriter, req *http.Request) {
	// Reject any web-page Origin to prevent cross-site local CDP hijacking.
	if strings.TrimSpace(req.Header.Get("Origin")) != "" {
		http.Error(w, "forbidden origin", http.StatusForbidden)
		return
	}
	pathToken := strings.TrimPrefix(req.URL.Path, "/devtools/browser/")
	if !r.validToken(strings.TrimSpace(pathToken)) {
		http.Error(w, "unauthorized", http.StatusUnauthorized)
		return
	}

	r.mu.RLock()
	hasExt := !r.closed && r.extConn != nil && !r.controlRevoked
	r.mu.RUnlock()
	if !hasExt {
		http.Error(w, "browser extension not connected", http.StatusServiceUnavailable)
		return
	}

	upgrader := websocket.Upgrader{
		CheckOrigin: func(*http.Request) bool { return true },
	}
	ws, err := upgrader.Upgrade(w, req, nil)
	if err != nil {
		return
	}
	ws.SetReadLimit(32 << 20)

	client := &relayConn{ws: ws}
	r.mu.Lock()
	if r.closed || r.extConn == nil || r.controlRevoked {
		r.mu.Unlock()
		client.close()
		return
	}
	prev := r.cdpConn
	r.cdpConn = client
	extOnConnect := r.extConn
	r.mu.Unlock()
	if prev != nil {
		prev.close()
		if prev.stateful.Load() && extOnConnect != nil {
			_ = extOnConnect.writeText([]byte(`{"type":"client_disconnected"}`))
		}
	}

	defer func() {
		r.mu.Lock()
		isCurrent := r.cdpConn == client
		if isCurrent {
			r.cdpConn = nil
		}
		ext := r.extConn
		r.mu.Unlock()
		client.close()
		if isCurrent && client.stateful.Load() && ext != nil {
			_ = ext.writeText([]byte(`{"type":"client_disconnected"}`))
		}
	}()

	for {
		msgType, data, readErr := ws.ReadMessage()
		if readErr != nil {
			return
		}
		if msgType != websocket.TextMessage {
			continue
		}
		if !isStatelessCDPProbe(data) {
			client.stateful.Store(true)
		}
		r.mu.RLock()
		ext := r.extConn
		revoked := r.controlRevoked
		r.mu.RUnlock()
		if ext == nil || revoked {
			return
		}
		if writeErr := ext.writeText(data); writeErr != nil {
			r.dropExtensionConn(ext, fmt.Sprintf("forward CDP message failed: %v", writeErr))
			return
		}
	}
}

func loadOrCreateRelayToken(dataDir string) (string, error) {
	if strings.TrimSpace(dataDir) != "" {
		tokenPath := filepath.Join(dataDir, relayTokenFileName)
		if raw, err := os.ReadFile(tokenPath); err == nil {
			if existing := strings.TrimSpace(string(raw)); len(existing) >= 32 {
				return existing, nil
			}
		}
		token, err := generateRelayToken()
		if err != nil {
			return "", err
		}
		if err := os.MkdirAll(dataDir, 0o700); err != nil {
			return "", err
		}
		if err := os.WriteFile(tokenPath, []byte(token+"\n"), 0o600); err != nil {
			return "", err
		}
		return token, nil
	}
	return generateRelayToken()
}

func generateRelayToken() (string, error) {
	var buf [24]byte
	if _, err := rand.Read(buf[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(buf[:]), nil
}

func syncExtensionDir(dataDir, relayURL, token string) (string, error) {
	extDir := filepath.Join(dataDir, relayExtDirName)
	if err := os.MkdirAll(extDir, 0o700); err != nil {
		return "", err
	}

	entries, err := fs.ReadDir(embeddedExtensionFS, "extension")
	if err != nil {
		return "", err
	}
	for _, entry := range entries {
		if entry.IsDir() {
			continue
		}
		data, readErr := embeddedExtensionFS.ReadFile("extension/" + entry.Name())
		if readErr != nil {
			return "", readErr
		}
		dst := filepath.Join(extDir, entry.Name())
		if writeErr := os.WriteFile(dst, data, 0o644); writeErr != nil {
			return "", writeErr
		}
	}

	cfgRaw, err := json.MarshalIndent(map[string]string{
		"relayUrl": relayURL,
		"token":    token,
	}, "", "  ")
	if err != nil {
		return "", err
	}
	cfgPath := filepath.Join(extDir, "relay-config.json")
	if err := os.WriteFile(cfgPath, append(cfgRaw, '\n'), 0o600); err != nil {
		return "", err
	}
	return extDir, nil
}
