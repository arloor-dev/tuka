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
)

type relayConn struct {
	ws      *websocket.Conn
	writeMu sync.Mutex
}

func (c *relayConn) writeText(data []byte) error {
	c.writeMu.Lock()
	defer c.writeMu.Unlock()
	_ = c.ws.SetWriteDeadline(time.Now().Add(15 * time.Second))
	return c.ws.WriteMessage(websocket.TextMessage, data)
}

func (c *relayConn) close() {
	c.writeMu.Lock()
	defer c.writeMu.Unlock()
	_ = c.ws.WriteControl(
		websocket.CloseMessage,
		websocket.FormatCloseMessage(websocket.CloseNormalClosure, "closing"),
		time.Now().Add(time.Second),
	)
	_ = c.ws.Close()
}

// CDPRelay bridges the Tuka Browser Bridge MV3 extension (which uses
// chrome.debugger without any remote debugging approval dialog) to a standard
// loopback CDP WebSocket endpoint consumed by agent-browser.
type CDPRelay struct {
	addr                string
	token               string
	extDir              string
	logger              *slog.Logger
	allowEmptyExtOrigin bool

	ln     net.Listener
	server *http.Server

	mu         sync.RWMutex
	extConn    *relayConn
	extBrowser string
	cdpConn    *relayConn
	closed     bool
}

type relayConfig struct {
	Addr                string
	DataDir             string
	Logger              *slog.Logger
	AllowEmptyExtOrigin bool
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
		addr:                boundAddr,
		token:               token,
		extDir:              extDir,
		logger:              logger,
		allowEmptyExtOrigin: cfg.AllowEmptyExtOrigin,
		ln:                  ln,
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

// Connected reports whether the browser extension is currently attached to this relay.
func (r *CDPRelay) Connected() bool {
	if r == nil {
		return false
	}
	r.mu.RLock()
	defer r.mu.RUnlock()
	return !r.closed && r.extConn != nil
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
	r.mu.Unlock()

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
	r.mu.Lock()
	if r.closed {
		r.mu.Unlock()
		conn.close()
		return
	}
	prev := r.extConn
	r.extConn = conn
	r.extBrowser = ""
	r.mu.Unlock()
	if prev != nil {
		prev.close()
	}

	r.logger.Info("browser extension connected to CDP relay", "origin", origin)

	defer func() {
		r.mu.Lock()
		var activeCDP *relayConn
		if r.extConn == conn {
			r.extConn = nil
			r.extBrowser = ""
			activeCDP = r.cdpConn
			r.cdpConn = nil
		}
		r.mu.Unlock()
		conn.close()
		if activeCDP != nil {
			activeCDP.close()
		}
		r.logger.Info("browser extension disconnected from CDP relay")
	}()

	for {
		msgType, data, readErr := ws.ReadMessage()
		if readErr != nil {
			return
		}
		if msgType != websocket.TextMessage {
			continue
		}
		var ctrl struct {
			Type    string `json:"type"`
			Browser string `json:"browser"`
		}
		if json.Unmarshal(data, &ctrl) == nil && ctrl.Type != "" {
			switch ctrl.Type {
			case "ping":
				_ = conn.writeText([]byte(`{"type":"pong"}`))
			case "hello":
				b := strings.ToLower(strings.TrimSpace(ctrl.Browser))
				if b != BrowserEdge && b != BrowserChrome {
					b = BrowserEdge
				}
				r.mu.Lock()
				if r.extConn == conn {
					r.extBrowser = b
				}
				r.mu.Unlock()
				r.logger.Info("browser extension handshake completed", "browser", b)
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
	hasExt := !r.closed && r.extConn != nil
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
	if r.closed || r.extConn == nil {
		r.mu.Unlock()
		client.close()
		return
	}
	prev := r.cdpConn
	r.cdpConn = client
	r.mu.Unlock()
	if prev != nil {
		prev.close()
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
		if isCurrent && ext != nil {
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
		r.mu.RLock()
		ext := r.extConn
		r.mu.RUnlock()
		if ext == nil {
			return
		}
		if writeErr := ext.writeText(data); writeErr != nil {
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
