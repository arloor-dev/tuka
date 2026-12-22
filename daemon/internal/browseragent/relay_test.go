package browseragent

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/gorilla/websocket"
)

func TestCDPRelayAuthAndExtensionSync(t *testing.T) {
	dataDir := t.TempDir()
	relay, err := startCDPRelay(relayConfig{
		Addr:    "127.0.0.1:0",
		DataDir: dataDir,
	})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	// Verify embedded extension files and relay-config.json were materialized.
	for _, name := range []string{"manifest.json", "background.js", "cursor-overlay.js", "popup.html", "popup.js", "relay-config.json"} {
		if _, statErr := os.Stat(filepath.Join(relay.ExtensionDir(), name)); statErr != nil {
			t.Fatalf("expected extension file %q: %v", name, statErr)
		}
	}
	rawManifest, err := os.ReadFile(filepath.Join(relay.ExtensionDir(), "manifest.json"))
	if err != nil {
		t.Fatalf("read manifest.json: %v", err)
	}
	var manifest struct {
		Version     string   `json:"version"`
		Permissions []string `json:"permissions"`
	}
	if err := json.Unmarshal(rawManifest, &manifest); err != nil {
		t.Fatalf("unmarshal manifest.json: %v", err)
	}
	if manifest.Version != "0.5.0" {
		t.Fatalf("manifest version = %q, want 0.5.0", manifest.Version)
	}
	hasTabGroups := false
	for _, perm := range manifest.Permissions {
		if perm == "tabGroups" {
			hasTabGroups = true
			break
		}
	}
	if !hasTabGroups {
		t.Fatalf("manifest permissions %v missing tabGroups", manifest.Permissions)
	}
	rawCfg, err := os.ReadFile(filepath.Join(relay.ExtensionDir(), "relay-config.json"))
	if err != nil {
		t.Fatalf("read relay-config.json: %v", err)
	}
	var cfg struct {
		RelayURL string `json:"relayUrl"`
		Token    string `json:"token"`
	}
	if err := json.Unmarshal(rawCfg, &cfg); err != nil {
		t.Fatalf("unmarshal relay-config.json: %v", err)
	}
	if cfg.Token != relay.Token() || cfg.RelayURL != "ws://"+relay.Addr()+"/extension" {
		t.Fatalf("unexpected relay-config.json: %+v", cfg)
	}

	// Token must persist across restarts.
	reloadedToken, err := loadOrCreateRelayToken(dataDir)
	if err != nil || reloadedToken != relay.Token() {
		t.Fatalf("reloaded token = %q (err=%v), want %q", reloadedToken, err, relay.Token())
	}

	// Web page origin must be rejected on /extension.
	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	_, resp, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"https://evil.example"},
	})
	if err == nil || resp == nil || resp.StatusCode != http.StatusForbidden {
		t.Fatalf("expected 403 for web origin on /extension, got err=%v resp=%v", err, resp)
	}

	// Invalid token must be rejected on /extension.
	_, resp, err = dialer.Dial("ws://"+relay.Addr()+"/extension?token=wrong", http.Header{
		"Origin": {"chrome-extension://abcdefghijklmnop"},
	})
	if err == nil || resp == nil || resp.StatusCode != http.StatusUnauthorized {
		t.Fatalf("expected 401 for bad token on /extension, got err=%v resp=%v", err, resp)
	}

	// Non-empty origin must be rejected on /devtools/browser/<token>.
	_, resp, err = dialer.Dial(relay.CDPWebSocketURL(), http.Header{
		"Origin": {"https://evil.example"},
	})
	if err == nil || resp == nil || resp.StatusCode != http.StatusForbidden {
		t.Fatalf("expected 403 for browser origin on CDP endpoint, got err=%v resp=%v", err, resp)
	}

	// When extension is not connected, CDP endpoint returns 503.
	_, resp, err = dialer.Dial(relay.CDPWebSocketURL(), nil)
	if err == nil || resp == nil || resp.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("expected 503 when extension disconnected, got err=%v resp=%v", err, resp)
	}
}

func TestCDPRelayEndToEndWithRealAgentBrowser(t *testing.T) {
	probeMgr := NewManager(ManagerConfig{})
	abBin, err := probeMgr.ResolveAgentBrowserBin()
	probeMgr.Close(context.Background())
	if err != nil {
		t.Skipf("agent-browser not installed: %v", err)
	}

	home := t.TempDir()
	dataDir := t.TempDir()
	edgeUserData := filepath.Join(home, "Library", "Application Support", "Microsoft Edge")
	if err := os.MkdirAll(filepath.Join(edgeUserData, "Default"), 0o700); err != nil {
		t.Fatal(err)
	}
	edgeBin := "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"

	m := NewManager(ManagerConfig{
		goos:            "darwin",
		AgentBrowserBin: abBin,
		EnableRelay:     true,
		RelayAddr:       "127.0.0.1:0",
		DataDir:         dataDir,
		homeDir:         func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == edgeBin || path == abBin {
				return fakeFileInfo{name: filepath.Base(path)}, nil
			}
			return os.Stat(path)
		},
		launchBrowser: func(_ context.Context, _ BrowserSpec, _ string, _ bool, _ []string) (*launchedBrowser, error) {
			return nil, errors.New("must not launch fallback browser when extension is connected")
		},
	})
	defer m.Close(context.Background())

	relay := m.Relay()
	if relay == nil {
		t.Fatal("expected relay to be running")
	}

	// Connect simulated Edge MV3 extension to the relay.
	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://tuka-test-ext"},
	})
	if err != nil {
		t.Fatalf("dial /extension: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	if err := extWS.WriteJSON(map[string]any{
		"type":      "hello",
		"browser":   "edge",
		"userAgent": "Mozilla/5.0 Edg/158.0",
	}); err != nil {
		t.Fatalf("write hello: %v", err)
	}

	// Wait until relay records handshake.
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		if relay.Connected() && relay.BrowserKind() == BrowserEdge {
			break
		}
		time.Sleep(10 * time.Millisecond)
	}
	if !relay.Connected() || relay.BrowserKind() != BrowserEdge {
		t.Fatalf("relay state: connected=%v browser=%q", relay.Connected(), relay.BrowserKind())
	}

	var handledCalls atomic.Int32
	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				ID        *int           `json:"id"`
				Type      string         `json:"type"`
				Method    string         `json:"method"`
				SessionID string         `json:"sessionId"`
				Params    map[string]any `json:"params"`
			}
			if json.Unmarshal(data, &msg) != nil || msg.Method == "" || msg.ID == nil {
				continue
			}
			handledCalls.Add(1)
			var result any = map[string]any{}
			switch msg.Method {
			case "Browser.getVersion":
				result = map[string]any{"protocolVersion": "1.3", "product": "Microsoft Edge (Tuka Bridge)"}
			case "Target.getTargets":
				result = map[string]any{
					"targetInfos": []map[string]any{{
						"targetId": "tab-101",
						"type":     "page",
						"title":    "Extension Edge Tab",
						"url":      "https://example.com/",
					}},
				}
			case "Target.createTarget":
				result = map[string]any{"targetId": "tab-102"}
			case "Target.attachToTarget":
				tid, _ := msg.Params["targetId"].(string)
				if tid == "" {
					tid = "tab-101"
				}
				result = map[string]any{"sessionId": "tuka-s-" + tid}
			case "Runtime.evaluate":
				expr, _ := msg.Params["expression"].(string)
				if strings.Contains(expr, "href") {
					result = map[string]any{"result": map[string]any{"type": "string", "value": "https://example.com/"}}
				} else {
					result = map[string]any{"result": map[string]any{"type": "number", "value": 1}}
				}
			}
			resp := map[string]any{"id": *msg.ID, "result": result}
			if msg.SessionID != "" {
				resp["sessionId"] = msg.SessionID
			}
			_ = extWS.WriteJSON(resp)
		}
	}()

	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()

	sess, bin, err := m.EnsureSession(ctx, "local", "conv-ext", SessionRequest{})
	if err != nil {
		t.Fatalf("EnsureSession: %v", err)
	}
	if sess.Mode != ModeExtension {
		t.Fatalf("Mode = %q, want %q", sess.Mode, ModeExtension)
	}
	if !strings.HasPrefix(sess.ABSession, "tuka-ext-") {
		t.Fatalf("ABSession = %q, want tuka-ext-*", sess.ABSession)
	}

	out, err := m.executeCLI(ctx, sess, bin, SubagentCLIInput{Args: []string{"tab", "list"}}, 1)
	if err != nil || out.ExitCode != 0 {
		t.Fatalf("tab list failed: err=%v exit=%d stdout=%q stderr=%q", err, out.ExitCode, out.Stdout, out.Stderr)
	}
	if !strings.Contains(out.Stdout, "Extension Edge Tab") {
		t.Fatalf("tab list did not route through extension relay: %q", out.Stdout)
	}
	if handledCalls.Load() == 0 {
		t.Fatal("expected extension to receive CDP calls")
	}
}

func TestCDPRelayExtensionTakeoverClosesActiveCDPClient(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{
		Addr: "127.0.0.1:0",
	})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	ext1, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-one"},
	})
	if err != nil {
		t.Fatalf("dial ext1: %v", err)
	}
	defer func() { _ = ext1.Close() }()

	cdpWS, _, err := dialer.Dial(relay.CDPWebSocketURL(), nil)
	if err != nil {
		t.Fatalf("dial cdp: %v", err)
	}
	defer func() { _ = cdpWS.Close() }()

	cdpClosed := make(chan error, 1)
	go func() {
		_, _, readErr := cdpWS.ReadMessage()
		cdpClosed <- readErr
	}()

	// A new service worker takes over the /extension slot without waiting for ext1 to close first.
	ext2, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-two"},
	})
	if err != nil {
		t.Fatalf("dial ext2: %v", err)
	}
	defer func() { _ = ext2.Close() }()

	select {
	case readErr := <-cdpClosed:
		if readErr == nil {
			t.Fatal("expected active CDP client to be closed when extension reconnects")
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for active CDP client to close after extension takeover")
	}
}

func TestCDPRelayPingExtensionDetectsResponsiveAndHungWorkers(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{
		Addr:            "127.0.0.1:0",
		ExtPingInterval: 10 * time.Second,
		ExtReadTimeout:  30 * time.Second,
	})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-ping-test"},
	})
	if err != nil {
		t.Fatalf("dial /extension: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	if err := extWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.2.1",
		"capabilities": []string{"server_ping"},
	}); err != nil {
		t.Fatalf("write hello: %v", err)
	}

	var dropPongs atomic.Bool
	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				Type string `json:"type"`
				ID   string `json:"id"`
			}
			if json.Unmarshal(data, &msg) == nil && msg.Type == "ping" && !dropPongs.Load() {
				_ = extWS.WriteJSON(map[string]any{"type": "pong", "id": msg.ID})
			}
		}
	}()

	// Wait until hello handshake registers capabilities.
	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		if relay.BrowserKind() == BrowserEdge {
			break
		}
		time.Sleep(10 * time.Millisecond)
	}

	// Responsive worker must pass PingExtension quickly.
	okCtx, okCancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer okCancel()
	if err := relay.PingExtension(okCtx); err != nil {
		t.Fatalf("PingExtension on healthy worker failed: %v", err)
	}

	// Simulate frozen service worker (ignores pings).
	dropPongs.Store(true)
	failCtx, failCancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
	defer failCancel()
	if err := relay.PingExtension(failCtx); err == nil {
		t.Fatal("expected PingExtension to fail on frozen worker")
	}
	if relay.Connected() {
		t.Fatal("expected relay to drop frozen extension connection after probe timeout")
	}
}

func TestCDPRelayStatelessProbeDoesNotEmitClientDisconnected(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{
		Addr: "127.0.0.1:0",
	})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-probe-test"},
	})
	if err != nil {
		t.Fatalf("dial /extension: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	var disconnectCount atomic.Int32
	gotDisconnect := make(chan struct{}, 4)
	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				ID     *int   `json:"id"`
				Type   string `json:"type"`
				Method string `json:"method"`
			}
			if json.Unmarshal(data, &msg) != nil {
				continue
			}
			if msg.Type == "client_disconnected" {
				disconnectCount.Add(1)
				gotDisconnect <- struct{}{}
				continue
			}
			if msg.ID != nil {
				_ = extWS.WriteJSON(map[string]any{"id": *msg.ID, "result": map[string]any{}})
			}
		}
	}()

	// 1) Stateless Browser.getVersion probe should NOT trigger client_disconnected.
	probeWS, _, err := dialer.Dial(relay.CDPWebSocketURL(), nil)
	if err != nil {
		t.Fatalf("dial probe cdp: %v", err)
	}
	_ = probeWS.WriteJSON(map[string]any{"id": 1, "method": "Browser.getVersion"})
	_, _, _ = probeWS.ReadMessage()
	_ = probeWS.Close()
	time.Sleep(150 * time.Millisecond)
	if disconnectCount.Load() != 0 {
		t.Fatalf("stateless Browser.getVersion probe emitted %d client_disconnected events, want 0", disconnectCount.Load())
	}

	// 2) Stateful CDP client MUST emit client_disconnected upon close.
	realWS, _, err := dialer.Dial(relay.CDPWebSocketURL(), nil)
	if err != nil {
		t.Fatalf("dial real cdp: %v", err)
	}
	_ = realWS.WriteJSON(map[string]any{"id": 1, "method": "Target.getTargets"})
	_, _, _ = realWS.ReadMessage()
	_ = realWS.Close()

	select {
	case <-gotDisconnect:
	case <-time.After(2 * time.Second):
		t.Fatal("expected client_disconnected after stateful CDP client closed")
	}
}

func TestCDPRelayWaitConnectedAndReadTimeout(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{
		Addr:            "127.0.0.1:0",
		ExtPingInterval: 100 * time.Millisecond,
		ExtReadTimeout:  250 * time.Millisecond,
	})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	// Connect a silent extension that never responds (no reads -> no pong frames).
	silentWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-silent"},
	})
	if err != nil {
		t.Fatalf("dial silent ext: %v", err)
	}
	defer func() { _ = silentWS.Close() }()

	// Dial may return before the relay has registered the upgraded connection.
	connectedCtx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	if !relay.WaitConnected(connectedCtx) {
		t.Fatal("relay did not register silent extension")
	}

	if !relay.EverConnected() {
		t.Fatal("expected EverConnected() == true")
	}

	// Relay must evict silent extension after ExtReadTimeout.
	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) && relay.Connected() {
		time.Sleep(25 * time.Millisecond)
	}
	if relay.Connected() {
		t.Fatal("expected silent extension to be dropped after ExtReadTimeout")
	}

	// WaitConnected should unblock as soon as a fresh extension reconnects.
	waitDone := make(chan bool, 1)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		defer cancel()
		waitDone <- relay.WaitConnected(ctx)
	}()

	time.Sleep(60 * time.Millisecond)
	freshWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-fresh"},
	})
	if err != nil {
		t.Fatalf("dial fresh ext: %v", err)
	}
	defer func() { _ = freshWS.Close() }()

	if ok := <-waitDone; !ok {
		t.Fatal("expected WaitConnected to return true after extension reconnected")
	}
}

func TestCDPRelayAutoRecoversWedgedAgentBrowserAfterTimeout(t *testing.T) {
	probeMgr := NewManager(ManagerConfig{})
	abBin, err := probeMgr.ResolveAgentBrowserBin()
	probeMgr.Close(context.Background())
	if err != nil {
		t.Skipf("agent-browser not installed: %v", err)
	}

	home := t.TempDir()
	dataDir := t.TempDir()
	edgeUserData := filepath.Join(home, "Library", "Application Support", "Microsoft Edge")
	if err := os.MkdirAll(filepath.Join(edgeUserData, "Default"), 0o700); err != nil {
		t.Fatal(err)
	}
	edgeBin := "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"

	m := NewManager(ManagerConfig{
		goos:            "darwin",
		AgentBrowserBin: abBin,
		EnableRelay:     true,
		RelayAddr:       "127.0.0.1:0",
		DataDir:         dataDir,
		homeDir:         func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == edgeBin || path == abBin {
				return fakeFileInfo{name: filepath.Base(path)}, nil
			}
			return os.Stat(path)
		},
		launchBrowser: func(_ context.Context, _ BrowserSpec, _ string, _ bool, _ []string) (*launchedBrowser, error) {
			return nil, errors.New("must not launch fallback browser when extension is connected")
		},
	})
	defer m.Close(context.Background())

	relay := m.Relay()
	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://tuka-recovery-test"},
	})
	if err != nil {
		t.Fatalf("dial /extension: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	var wsWriteMu sync.Mutex
	writeJSON := func(v any) {
		wsWriteMu.Lock()
		defer wsWriteMu.Unlock()
		_ = extWS.WriteJSON(v)
	}
	writeJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.2.1",
		"capabilities": []string{"server_ping"},
	})

	var (
		tabsMu       sync.Mutex
		tabs         = []map[string]any{{"targetId": "tab-101", "type": "page", "title": "Start", "url": "https://example.com/"}}
		tabSeq       = 101
		hangNavigate atomic.Bool
	)
	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				ID        *int           `json:"id"`
				Type      string         `json:"type"`
				PingID    string         `json:"-"`
				Method    string         `json:"method"`
				SessionID string         `json:"sessionId"`
				Params    map[string]any `json:"params"`
			}
			var rawMap map[string]any
			if json.Unmarshal(data, &rawMap) != nil {
				continue
			}
			if typ, _ := rawMap["type"].(string); typ != "" {
				if typ == "ping" {
					pong := map[string]any{"type": "pong"}
					if pid, ok := rawMap["id"]; ok {
						pong["id"] = pid
					}
					writeJSON(pong)
				}
				continue
			}
			if json.Unmarshal(data, &msg) != nil || msg.Method == "" || msg.ID == nil {
				continue
			}
			var result any = map[string]any{}
			switch msg.Method {
			case "Browser.getVersion":
				result = map[string]any{"protocolVersion": "1.3", "product": "Microsoft Edge (Tuka Bridge)"}
			case "Target.getTargets":
				tabsMu.Lock()
				copyTabs := append([]map[string]any(nil), tabs...)
				tabsMu.Unlock()
				result = map[string]any{"targetInfos": copyTabs}
			case "Target.createTarget":
				tabsMu.Lock()
				tabSeq++
				tid := fmt.Sprintf("tab-%d", tabSeq)
				tabs = append(tabs, map[string]any{"targetId": tid, "type": "page", "title": "", "url": "about:blank"})
				tabsMu.Unlock()
				result = map[string]any{"targetId": tid}
			case "Target.attachToTarget":
				tid, _ := msg.Params["targetId"].(string)
				if tid == "" {
					tid = "tab-101"
				}
				result = map[string]any{"sessionId": "tuka-s-" + tid}
			case "Page.navigate":
				if hangNavigate.Load() {
					// Intentionally drop response to wedge agent-browser daemon.
					continue
				}
				result = map[string]any{"frameId": "f1", "loaderId": "l1"}
			case "Page.getFrameTree":
				result = map[string]any{"frameTree": map[string]any{"frame": map[string]any{"id": "f1", "url": "https://example.com/"}}}
			case "Runtime.evaluate":
				result = map[string]any{"result": map[string]any{"type": "string", "value": "Recovered Page Title"}}
			}
			resp := map[string]any{"id": *msg.ID, "result": result}
			if msg.SessionID != "" {
				resp["sessionId"] = msg.SessionID
			}
			writeJSON(resp)
		}
	}()

	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		if relay.Connected() && relay.BrowserKind() == BrowserEdge {
			break
		}
		time.Sleep(10 * time.Millisecond)
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	sess, bin, err := m.EnsureSession(ctx, "local", "conv-recover", SessionRequest{})
	if err != nil {
		t.Fatalf("EnsureSession: %v", err)
	}

	// Trigger a real CLI timeout by hanging Page.navigate for 2s.
	hangNavigate.Store(true)
	shortSec := 2
	timedOutRes, err := m.executeCLI(ctx, sess, bin, SubagentCLIInput{
		Args:           []string{"open", "https://hang.example/"},
		TimeoutSeconds: &shortSec,
	}, 1)
	if err != nil {
		t.Fatalf("executeCLI timed out call returned unexpected error: %v", err)
	}
	if !timedOutRes.TimedOut {
		t.Fatalf("expected timed_out=true, got %+v", timedOutRes)
	}

	// Without manually reconnecting the extension, the very next command must
	// recover automatically instead of staying wedged forever.
	hangNavigate.Store(false)
	nextSec := 8
	okRes, err := m.executeCLI(ctx, sess, bin, SubagentCLIInput{
		Args:           []string{"get", "title"},
		TimeoutSeconds: &nextSec,
	}, 2)
	if err != nil || okRes.TimedOut || okRes.ExitCode != 0 {
		t.Fatalf("expected follow-up command to auto-recover after timeout, got err=%v res=%+v", err, okRes)
	}
	if !strings.Contains(okRes.Stdout, "Recovered Page Title") {
		t.Fatalf("unexpected stdout after recovery: %q", okRes.Stdout)
	}
}

func TestCDPRelayTakeoverStateSyncAndRefCount(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{
		Addr: "127.0.0.1:0",
	})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-takeover-test"},
	})
	if err != nil {
		t.Fatalf("dial /extension: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	events := make(chan bool, 8)
	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				Type   string `json:"type"`
				Active bool   `json:"active"`
			}
			if json.Unmarshal(data, &msg) == nil && msg.Type == "takeover_state" {
				events <- msg.Active
			}
		}
	}()

	if err := extWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.3.0",
		"capabilities": []string{"server_ping", "takeover_state"},
	}); err != nil {
		t.Fatalf("write hello: %v", err)
	}

	// Initial hello syncs takeover_state=false when idle.
	select {
	case active := <-events:
		if active {
			t.Fatalf("expected initial takeover_state=false, got true")
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for initial takeover_state sync")
	}

	// Nested BeginTakeover calls should emit true once, and false only after both release.
	end1 := relay.BeginTakeover()
	select {
	case active := <-events:
		if !active {
			t.Fatalf("expected takeover_state=true on BeginTakeover")
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for takeover_state=true")
	}

	end2 := relay.BeginTakeover()
	end1()
	end1() // idempotent double release must not drop refcount twice

	select {
	case active := <-events:
		t.Fatalf("unexpected takeover_state=%v while second takeover is still active", active)
	case <-time.After(150 * time.Millisecond):
	}

	end2()
	select {
	case active := <-events:
		if active {
			t.Fatalf("expected takeover_state=false after final release, got true")
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for takeover_state=false")
	}
}

func TestStepActionNoteSanitizationAndFallback(t *testing.T) {
	tests := []struct {
		name    string
		summary string
		args    []string
		want    string
	}{
		{"normalize", "  切换到\n高写版\t和单可用区\x00  ", []string{"click", "@e61"}, "切换到 高写版 和单可用区"},
		{"fill summary", "输入集群存储容量", []string{"fill", "@e8", "1000"}, "输入集群存储容量"},
		{"type summary", "输入集群存储容量", []string{"type", "1000"}, "输入集群存储容量"},
		{"select summary", "切换到高写版和单可用区", []string{"select", "select[data-mode]", "high-write"}, "切换到高写版和单可用区"},
		{"find summary", "打开集群设置", []string{"find", "role", "button", "click", "--name", "设置"}, "打开集群设置"},
		{"compound click summary", "展开集群配置", []string{"click", `form .row [data-id="cluster"]`}, "展开集群配置"},
		{"fill echo", "输入密码 TopSecretPwd!", []string{"agent-browser", "--json", "fill", "@e9", "TopSecretPwd!"}, "输入 @e9"},
		{"cleaned type echo", "输入 cluster name", []string{"type", "cluster\tname"}, "输入文本"},
		{"keyboard type echo", "输入 private", []string{"keyboard", "type", "private"}, "按键操作"},
		{"keyboard inserttext echo", "输入 ab cd", []string{"keyboard", "inserttext", "ab", "cd"}, "按键操作"},
		{"short input", "输入 100", []string{"type", "100"}, "输入 100"},
		{"cookies", "更新会话", []string{"cookies", "set"}, "更新页面状态"},
		{"storage", "更新偏好", []string{"storage", "local", "set"}, "更新页面状态"},
		{"auth", "保存登录", []string{"auth", "save"}, "更新页面状态"},
		{"truncate", strings.Repeat("测", maxActionNoteRunes+1), []string{"snapshot"}, strings.Repeat("测", maxActionNoteRunes-1) + "…"},
		{"open host only", "", []string{"open", "https://user:pass@example.com:8443/settings?token=private"}, "打开 example.com:8443"},
		{"schemeless host", "", []string{"goto", "example.com/settings"}, "打开 example.com"},
		{"unsupported scheme", "", []string{"navigate", "ftp://example.com"}, "打开网页"},
		{"click ref", "", []string{"click", "@E61"}, "点击 @e61"},
		{"click selector", "", []string{"click", "#details"}, "点击元素"},
		{"select ref", "", []string{"select", "@e2", "high-write"}, "选择 @e2"},
		{"scroll ref", "", []string{"scrollintoview", "@e3"}, "滚动到 @e3"},
		{"scroll direction", "", []string{"scroll", "down"}, "向下滚动"},
		{"screenshot", "", []string{"screenshot", "--annotate"}, "截取页面画面"},
		{"snapshot", "", []string{"snapshot", "-i"}, "读取页面结构"},
		{"press", "", []string{"press", "Enter"}, "按键 Enter"},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			if got := stepActionNote(tt.summary, tt.args); got != tt.want {
				t.Fatalf("stepActionNote(%q, %v) = %q, want %q", tt.summary, tt.args, got, tt.want)
			}
		})
	}
	for _, marker := range []string{"HTTPS://example.com", "Bearer abc", "AUTHORIZATION", "TOKEN=abc", "Password=abc", "Secret=abc", "Cookie=abc"} {
		summary := strings.Repeat("测", maxActionNoteRunes) + " " + marker
		if got := stepActionNote(summary, []string{"snapshot"}); got != "读取页面结构" {
			t.Errorf("summary with marker %q after the cutoff = %q, want fallback", marker, got)
		}
	}
}

func TestCDPRelayActionNotePushAndReconnectSync(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{
		Addr: "127.0.0.1:0",
	})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dial := func() *websocket.Conn {
		t.Helper()
		dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
		ws, _, dialErr := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
			"Origin": {"chrome-extension://ext-action-note-test"},
		})
		if dialErr != nil {
			t.Fatalf("dial /extension: %v", dialErr)
		}
		return ws
	}

	// 1. Legacy extension without action_note capability should not receive action_note frames.
	legacyWS := dial()
	legacyNotes := make(chan string, 4)
	legacyReady := make(chan struct{}, 1)
	go func() {
		for {
			_, data, readErr := legacyWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				Type string `json:"type"`
				Text string `json:"text"`
			}
			if json.Unmarshal(data, &msg) == nil {
				if msg.Type == "takeover_state" {
					select {
					case legacyReady <- struct{}{}:
					default:
					}
				}
				if msg.Type == "action_note" {
					legacyNotes <- msg.Text
				}
			}
		}
	}()
	if err := legacyWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.3.0",
		"capabilities": []string{"server_ping", "takeover_state"},
	}); err != nil {
		t.Fatalf("write legacy hello: %v", err)
	}
	select {
	case <-legacyReady:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for legacy hello sync")
	}
	if relay.SupportsActionNotes() {
		t.Fatal("expected SupportsActionNotes=false for legacy extension")
	}
	relay.SetActionNote("不应该发给旧扩展")
	select {
	case text := <-legacyNotes:
		t.Fatalf("legacy extension unexpectedly received action_note %q", text)
	case <-time.After(120 * time.Millisecond):
	}
	_ = legacyWS.Close()

	// 2. Modern extension receives live action_note updates and reconnect sync while takeover is active.
	endTakeover := relay.BeginTakeover()
	relay.SetActionNote("切换到高写版和单可用区")

	extWS := dial()
	notes := make(chan string, 8)
	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				Type string `json:"type"`
				Text string `json:"text"`
			}
			if json.Unmarshal(data, &msg) == nil && msg.Type == "action_note" {
				notes <- msg.Text
			}
		}
	}()
	if err := extWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "action_note"},
	}); err != nil {
		t.Fatalf("write hello: %v", err)
	}

	select {
	case text := <-notes:
		if text != "切换到高写版和单可用区" {
			t.Fatalf("synced action_note = %q, want 切换到高写版和单可用区", text)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for reconnect action_note sync")
	}
	if !relay.SupportsActionNotes() {
		t.Fatal("expected SupportsActionNotes=true")
	}

	relay.SetActionNote("输入集群存储容量")
	select {
	case text := <-notes:
		if text != "输入集群存储容量" {
			t.Fatalf("pushed action_note = %q, want 输入集群存储容量", text)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for pushed action_note")
	}

	// Ending takeover clears the cached note so a future reconnect does not replay stale text.
	endTakeover()
	_ = extWS.Close()

	extWS2 := dial()
	defer func() { _ = extWS2.Close() }()
	notes2 := make(chan string, 4)
	ready2 := make(chan struct{}, 1)
	go func() {
		for {
			_, data, readErr := extWS2.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				Type string `json:"type"`
				Text string `json:"text"`
			}
			if json.Unmarshal(data, &msg) == nil {
				if msg.Type == "takeover_state" {
					select {
					case ready2 <- struct{}{}:
					default:
					}
				}
				if msg.Type == "action_note" {
					notes2 <- msg.Text
				}
			}
		}
	}()
	if err := extWS2.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "action_note"},
	}); err != nil {
		t.Fatalf("write second hello: %v", err)
	}
	select {
	case <-ready2:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for second hello sync")
	}
	select {
	case text := <-notes2:
		t.Fatalf("unexpected stale action_note %q replayed after takeover ended", text)
	case <-time.After(150 * time.Millisecond):
	}

	// 3. Extensions with control_leases on a control-leased run:
	// - First grant a lease on extWS2 so leaseRequired is true, then disconnect to simulate reconnect.
	// - CDP clients are rejected while a replacement socket lacks a fresh control lease.
	// - EnsureControlLease called right after socket registration waits for hello handshake.
	// - Neither active takeover_state nor action_note is sent before the grant.
	// - Once control_result is acknowledged, takeover_state=true is replayed BEFORE action_note.
	_ = extWS2.Close()
	deadline := time.Now().Add(2 * time.Second)
	for relay.Connected() && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if relay.Connected() {
		t.Fatal("timed out waiting for previous extension socket to disconnect")
	}

	// Establish initial leaseRequired=true on a control_leases extension before disconnecting.
	initialLeaseWS := dial()
	initialGrantIDs := make(chan string, 2)
	go func() {
		for {
			_, data, readErr := initialLeaseWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				Type  string `json:"type"`
				ID    string `json:"id"`
				Allow bool   `json:"allow"`
			}
			if json.Unmarshal(data, &msg) == nil && msg.Type == "control_lease" && msg.Allow {
				initialGrantIDs <- msg.ID
			}
		}
	}()
	if err := initialLeaseWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "control_leases", "action_note"},
	}); err != nil {
		t.Fatalf("write initial lease hello: %v", err)
	}
	initCtx, initCancel := context.WithTimeout(context.Background(), 3*time.Second)
	initDone := make(chan error, 1)
	go func() { initDone <- relay.SetControl(initCtx, true) }()
	var initialLeaseID string
	select {
	case initialLeaseID = <-initialGrantIDs:
		if err := initialLeaseWS.WriteJSON(map[string]any{"type": "control_result", "id": initialLeaseID}); err != nil {
			t.Fatalf("write initial control_result: %v", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for initial control_lease")
	}
	if err := <-initDone; err != nil {
		t.Fatalf("initial SetControl(true): %v", err)
	}
	initCancel()

	endLeaseTakeover := relay.BeginTakeover()
	defer endLeaseTakeover()
	relay.SetActionNote("等待重新授权后展示")

	// Simulate worker disconnect mid-run.
	_ = initialLeaseWS.Close()
	deadline = time.Now().Add(2 * time.Second)
	for relay.Connected() && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if relay.Connected() {
		t.Fatal("timed out waiting for initial lease socket to disconnect")
	}

	// Legacy control_leases extension WITHOUT control_lease_recovery must be rejected
	// by EnsureControlLease so recovery cannot resume after a missed handover.
	legacyLeaseWS := dial()
	if err := legacyLeaseWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "control_leases", "action_note"},
	}); err != nil {
		t.Fatalf("write legacy lease hello: %v", err)
	}
	legacyCtx, legacyCancel := context.WithTimeout(context.Background(), 2*time.Second)
	if err := relay.EnsureControlLease(legacyCtx); err == nil {
		legacyCancel()
		t.Fatal("expected EnsureControlLease to reject extension without control_lease_recovery capability")
	}
	legacyCancel()
	_ = legacyLeaseWS.Close()
	deadline = time.Now().Add(2 * time.Second)
	for relay.Connected() && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if relay.Connected() {
		t.Fatal("timed out waiting for legacy lease socket to disconnect")
	}

	leaseWS := dial()
	defer func() { _ = leaseWS.Close() }()
	waitConnCtx, waitConnCancel := context.WithTimeout(context.Background(), 2*time.Second)
	if !relay.WaitConnected(waitConnCtx) {
		waitConnCancel()
		t.Fatal("timed out waiting for replacement extension socket registration")
	}
	waitConnCancel()

	// CDP client must be refused on the ungranted replacement socket during active takeover.
	cdpDialer := websocket.Dialer{HandshakeTimeout: time.Second}
	if c, resp, dialErr := cdpDialer.Dial(relay.CDPWebSocketURL(), nil); dialErr == nil {
		_ = c.Close()
		t.Fatal("CDP client unexpectedly connected before replacement socket received a control grant")
	} else if resp == nil || resp.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("expected 503 before control grant, got resp=%v err=%v", resp, dialErr)
	}

	type orderedFrame struct {
		typ    string
		active bool
		text   string
	}
	orderedFrames := make(chan orderedFrame, 8)
	type recoveryGrantMsg struct {
		id              string
		previousLeaseID string
	}
	leaseGrantIDs := make(chan recoveryGrantMsg, 4)
	go func() {
		for {
			_, data, readErr := leaseWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				Type            string `json:"type"`
				ID              string `json:"id"`
				Allow           bool   `json:"allow"`
				PreviousLeaseID string `json:"previousLeaseId"`
				Active          bool   `json:"active"`
				Text            string `json:"text"`
			}
			if json.Unmarshal(data, &msg) != nil {
				continue
			}
			switch msg.Type {
			case "control_lease":
				if msg.Allow {
					leaseGrantIDs <- recoveryGrantMsg{id: msg.ID, previousLeaseID: msg.PreviousLeaseID}
				}
			case "takeover_state", "action_note":
				orderedFrames <- orderedFrame{typ: msg.Type, active: msg.Active, text: msg.Text}
			}
		}
	}()

	// Start EnsureControlLease BEFORE hello arrives to verify handshake waiting.
	grantCtx, grantCancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer grantCancel()
	grantDone := make(chan error, 1)
	go func() { grantDone <- relay.EnsureControlLease(grantCtx) }()

	if err := leaseWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "control_leases", "control_lease_recovery", "action_note"},
	}); err != nil {
		t.Fatalf("write control_leases hello: %v", err)
	}

	var grantMsg recoveryGrantMsg
	select {
	case grantMsg = <-leaseGrantIDs:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for control_lease grant after hello")
	}
	if grantMsg.previousLeaseID != initialLeaseID {
		t.Fatalf("recovery previousLeaseId = %q, want %q", grantMsg.previousLeaseID, initialLeaseID)
	}

	// Neither active takeover_state nor action_note should arrive before control_result ack.
	select {
	case f := <-orderedFrames:
		t.Fatalf("frame %+v was sent prematurely before control_result ack", f)
	case <-time.After(100 * time.Millisecond):
	}

	if err := leaseWS.WriteJSON(map[string]any{"type": "control_result", "id": grantMsg.id}); err != nil {
		t.Fatalf("write control_result: %v", err)
	}
	if err := <-grantDone; err != nil {
		t.Fatalf("EnsureControlLease: %v", err)
	}

	var replayed []orderedFrame
	for len(replayed) < 2 {
		select {
		case f := <-orderedFrames:
			replayed = append(replayed, f)
		case <-time.After(2 * time.Second):
			t.Fatalf("timed out waiting for takeover_state + action_note replay; got %+v", replayed)
		}
	}
	if replayed[0].typ != "takeover_state" || !replayed[0].active {
		t.Fatalf("first replayed frame = %+v, want takeover_state active=true", replayed[0])
	}
	if replayed[1].typ != "action_note" || replayed[1].text != "等待重新授权后展示" {
		t.Fatalf("second replayed frame = %+v, want action_note 等待重新授权后展示", replayed[1])
	}

	// Once granted, CDP clients can connect again.
	cdpConn, _, cdpErr := cdpDialer.Dial(relay.CDPWebSocketURL(), nil)
	if cdpErr != nil {
		t.Fatalf("expected CDP client to connect after control grant: %v", cdpErr)
	}
	_ = cdpConn.Close()
}

func TestCDPRelayRecoveryGrantRequiresMatchingLease(t *testing.T) {
	for _, tc := range []struct {
		name          string
		humanTakeover bool
		workerLease   func(string) string
	}{
		{name: "same worker", workerLease: func(initial string) string { return initial }},
		{name: "wrong lease", workerLease: func(string) string { return "other-lease" }},
		{name: "fresh worker", workerLease: func(string) string { return "" }},
		{name: "human takeover", humanTakeover: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			handovers := make(chan struct{}, 1)
			relay, err := startCDPRelay(relayConfig{
				Addr:       "127.0.0.1:0",
				OnTakeover: func() { handovers <- struct{}{} },
			})
			if err != nil {
				t.Fatal(err)
			}
			defer relay.Close()

			dialer := websocket.Dialer{HandshakeTimeout: 2 * time.Second}
			connect := func() *websocket.Conn {
				t.Helper()
				ws, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
					"Origin": {"chrome-extension://ext-lease-recovery-test"},
				})
				if err != nil {
					t.Fatal(err)
				}
				t.Cleanup(func() { _ = ws.Close() })
				if err := ws.WriteJSON(map[string]any{
					"type":         "hello",
					"capabilities": []string{"control_leases", "control_lease_recovery"},
				}); err != nil {
					t.Fatal(err)
				}
				return ws
			}

			type grant struct {
				Type            string `json:"type"`
				ID              string `json:"id"`
				Allow           bool   `json:"allow"`
				Recovery        bool   `json:"recovery"`
				PreviousLeaseID string `json:"previousLeaseId"`
			}
			readGrant := func(ws *websocket.Conn) grant {
				t.Helper()
				var msg grant
				_ = ws.SetReadDeadline(time.Now().Add(2 * time.Second))
				if err := ws.ReadJSON(&msg); err != nil {
					t.Fatalf("read control_lease: %v", err)
				}
				if msg.Type != "control_lease" || msg.ID == "" || !msg.Allow {
					t.Fatalf("unexpected control grant: %+v", msg)
				}
				return msg
			}
			reply := func(ws *websocket.Conn, id, rejection string) {
				t.Helper()
				if err := ws.WriteJSON(map[string]string{"type": "control_result", "id": id, "error": rejection}); err != nil {
					t.Fatal(err)
				}
			}

			initial := connect()
			ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
			defer cancel()
			controlDone := make(chan error, 1)
			go func() { controlDone <- relay.SetControl(ctx, true) }()
			initialGrant := readGrant(initial)
			if initialGrant.Recovery {
				t.Fatalf("unexpected initial recovery grant: %+v", initialGrant)
			}
			reply(initial, initialGrant.ID, "")
			if err := <-controlDone; err != nil {
				t.Fatalf("initial grant: %v", err)
			}
			_ = initial.Close()
			reconnected := connect()

			wantCDP := false
			if tc.humanTakeover {
				if err := reconnected.WriteJSON(map[string]string{"type": "human_takeover", "id": initialGrant.ID}); err != nil {
					t.Fatal(err)
				}
				select {
				case <-handovers:
				case <-ctx.Done():
					t.Fatal("recent lease handover did not invoke OnTakeover")
				}
				if err := relay.EnsureControlLease(ctx); err == nil || !strings.Contains(err.Error(), "用户接管") {
					t.Fatalf("EnsureControlLease after handover = %v, want takeover rejection", err)
				}
			} else {
				go func() { controlDone <- relay.EnsureControlLease(ctx) }()
				recovery := readGrant(reconnected)
				if !recovery.Recovery || recovery.PreviousLeaseID != initialGrant.ID {
					t.Fatalf("recovery grant = %+v, want previous lease %q", recovery, initialGrant.ID)
				}
				wantCDP = tc.workerLease(initialGrant.ID) == recovery.PreviousLeaseID
				const mismatch = "租约不匹配"
				rejection := ""
				if !wantCDP {
					rejection = mismatch
				}
				reply(reconnected, recovery.ID, rejection)
				if err := <-controlDone; wantCDP && err != nil || !wantCDP && (err == nil || err.Error() != mismatch) {
					t.Fatalf("EnsureControlLease = %v, want extension response %q", err, rejection)
				}
			}

			cdp, resp, err := dialer.Dial(relay.CDPWebSocketURL(), nil)
			if err == nil {
				_ = cdp.Close()
			}
			if wantCDP && err != nil || !wantCDP && (resp == nil || resp.StatusCode != http.StatusServiceUnavailable) {
				t.Fatalf("CDP dial = %v, response %v, want allowed = %t", err, resp, wantCDP)
			}
		})
	}
}

// waitForQueuedCDPRequest confirms the relay has mapped the request while the
// extension writer is held. Only then can a reply to its wire ID reach the client.
func waitForQueuedCDPRequest(t *testing.T, ext, client *websocket.Conn, wireID, clientID int64) {
	t.Helper()
	_ = client.SetReadDeadline(time.Now().Add(2 * time.Second))
	type response struct {
		id  int64
		err error
	}
	replied := make(chan response, 1)
	go func() {
		var msg struct {
			ID int64 `json:"id"`
		}
		err := client.ReadJSON(&msg)
		replied <- response{msg.ID, err}
	}()

	tick := time.NewTicker(5 * time.Millisecond)
	defer tick.Stop()
	reply := map[string]any{"id": wireID, "result": map[string]any{}}
	for {
		if err := ext.WriteJSON(reply); err != nil {
			t.Fatalf("write queued request probe: %v", err)
		}
		select {
		case got := <-replied:
			if got.err != nil || got.id != clientID {
				t.Fatalf("queued request probe = %+v, want client id %d", got, clientID)
			}
			_ = client.SetReadDeadline(time.Time{})
			return
		case <-tick.C:
		}
	}
}

func TestCDPRelayCDPForwardSerializedWithLeaseGate(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{Addr: "127.0.0.1:0"})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-cdp-gate-test"},
	})
	if err != nil {
		t.Fatalf("dial /extension: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	extFrames := make(chan string, 16)
	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			extFrames <- string(data)
		}
	}()

	if err := extWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "control_leases", "control_lease_recovery", "action_note"},
	}); err != nil {
		t.Fatalf("write hello: %v", err)
	}
	deadline := time.Now().Add(2 * time.Second)
	for !relay.SupportsActionNotes() && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if !relay.SupportsActionNotes() {
		t.Fatal("extension hello did not complete")
	}

	// Connect a CDP client while leaseRequired is still false.
	cdpWS, _, err := dialer.Dial(relay.CDPWebSocketURL(), nil)
	if err != nil {
		t.Fatalf("dial cdp: %v", err)
	}
	defer func() { _ = cdpWS.Close() }()

	// Hold ext.writeSem so both the CDP forwarder and SetControl(true) serialize
	// through the extension write slot, proving a pre-checked CDP frame cannot
	// slip past leaseRequired being raised.
	relay.mu.RLock()
	ext := relay.extConn
	relay.mu.RUnlock()
	if err := ext.acquireWrite(context.Background()); err != nil {
		t.Fatalf("acquireWrite: %v", err)
	}

	if err := cdpWS.WriteMessage(websocket.TextMessage, []byte(`{"id":99,"method":"Page.navigate","params":{"url":"https://example.com"}}`)); err != nil {
		ext.releaseWrite()
		t.Fatalf("write cdp msg: %v", err)
	}
	waitForQueuedCDPRequest(t, extWS, cdpWS, 1, 99)

	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	grantDone := make(chan error, 1)
	go func() {
		grantDone <- relay.SetControl(ctx, true)
	}()
	// The HTTP lease gate must reject a new client before the extension can
	// receive or acknowledge the grant.
	gateDeadline := time.Now().Add(2 * time.Second)
	for {
		probeURL := strings.Replace(relay.CDPWebSocketURL(), "ws://", "http://", 1)
		response, err := http.Get(probeURL)
		if err != nil {
			t.Fatalf("probe lease gate: %v", err)
		}
		_ = response.Body.Close()
		if response.StatusCode == http.StatusServiceUnavailable {
			break
		}
		if time.Now().After(gateDeadline) {
			t.Fatal("SetControl(true) did not raise the lease gate")
		}
		time.Sleep(5 * time.Millisecond)
	}
	ext.releaseWrite()

	var leaseID string
	for leaseID == "" {
		select {
		case raw := <-extFrames:
			var msg struct {
				Type   string          `json:"type"`
				ID     json.RawMessage `json:"id"`
				Method string          `json:"method"`
			}
			if json.Unmarshal([]byte(raw), &msg) == nil {
				if msg.Method == "Page.navigate" {
					t.Fatalf("stale CDP command slipped past lease gate: %s", raw)
				}
				if msg.Type == "control_lease" {
					_ = json.Unmarshal(msg.ID, &leaseID)
				}
			}
		case <-time.After(2 * time.Second):
			t.Fatal("timed out waiting for control_lease")
		}
	}
	_ = cdpWS.SetReadDeadline(time.Now().Add(time.Second))
	_, _, readErr := cdpWS.ReadMessage()
	if readErr == nil || errors.Is(readErr, os.ErrDeadlineExceeded) {
		t.Fatalf("old CDP connection should close while the lease is gated, got %v", readErr)
	}
	if err := extWS.WriteJSON(map[string]any{"type": "control_result", "id": leaseID}); err != nil {
		t.Fatalf("write control_result: %v", err)
	}
	if err := <-grantDone; err != nil {
		t.Fatalf("SetControl(true): %v", err)
	}
	// Ensure no stale Page.navigate frame arrived right after control_lease either.
	select {
	case raw := <-extFrames:
		if strings.Contains(raw, "Page.navigate") {
			t.Fatalf("stale CDP command arrived after control_lease: %s", raw)
		}
	case <-time.After(80 * time.Millisecond):
	}
}

func TestRelayConnWriteTextContextInterruptsStalledWrite(t *testing.T) {
	upgrader := websocket.Upgrader{CheckOrigin: func(r *http.Request) bool { return true }}
	serverDone := make(chan struct{})
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		conn, err := upgrader.Upgrade(w, r, nil)
		if err != nil {
			return
		}
		defer func() { _ = conn.Close() }()
		// Intentionally do not read so TCP backpressure stalls client writes.
		<-serverDone
	}))
	defer func() {
		close(serverDone)
		srv.Close()
	}()

	wsURL := "ws" + strings.TrimPrefix(srv.URL, "http")
	ws, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("dial test ws: %v", err)
	}
	if tc, ok := ws.UnderlyingConn().(*net.TCPConn); ok {
		_ = tc.SetWriteBuffer(4096)
	}
	rc := newRelayConn(ws)
	defer rc.close()

	// Write a large payload so WriteMessage blocks on kernel send-buffer backpressure,
	// then cancel ctx and verify writeTextContext returns promptly instead of hanging 15s.
	payload := []byte(strings.Repeat("x", 16*1024*1024))
	ctx, cancel := context.WithCancel(context.Background())
	time.AfterFunc(60*time.Millisecond, cancel)

	start := time.Now()
	writeErr := rc.writeTextContext(ctx, payload)
	elapsed := time.Since(start)
	if !errors.Is(writeErr, context.Canceled) {
		t.Fatalf("writeTextContext error = %v, want context.Canceled", writeErr)
	}
	if elapsed > 2*time.Second {
		t.Fatalf("writeTextContext took %v to abort stalled write, want < 2s", elapsed)
	}
}

func TestCDPRelayRevokeDropsExtensionWhenWriterStalled(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{Addr: "127.0.0.1:0"})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-revoke-stalled-writer"},
	})
	if err != nil {
		t.Fatalf("dial /extension: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	extClosed := make(chan struct{})
	leaseCh := make(chan string, 2)
	go func() {
		defer close(extClosed)
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				Type  string `json:"type"`
				ID    string `json:"id"`
				Allow bool   `json:"allow"`
			}
			if json.Unmarshal(data, &msg) == nil && msg.Type == "control_lease" && msg.Allow {
				leaseCh <- msg.ID
			}
		}
	}()

	if err := extWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "control_leases", "control_lease_recovery", "action_note"},
	}); err != nil {
		t.Fatalf("write hello: %v", err)
	}
	deadline := time.Now().Add(2 * time.Second)
	for !relay.SupportsActionNotes() && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}

	grantCtx, cancelGrant := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancelGrant()
	grantDone := make(chan error, 1)
	go func() { grantDone <- relay.SetControl(grantCtx, true) }()
	select {
	case id := <-leaseCh:
		if err := extWS.WriteJSON(map[string]any{"type": "control_result", "id": id}); err != nil {
			t.Fatalf("write control_result: %v", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for control_lease grant")
	}
	if err := <-grantDone; err != nil {
		t.Fatalf("SetControl(true): %v", err)
	}

	// Simulate a stalled CDP writer holding ext.writeSem when revocation runs.
	relay.mu.RLock()
	ext := relay.extConn
	relay.mu.RUnlock()
	if err := ext.acquireWrite(context.Background()); err != nil {
		t.Fatalf("acquireWrite: %v", err)
	}
	defer ext.releaseWrite()

	revokeCtx, cancelRevoke := context.WithTimeout(context.Background(), 80*time.Millisecond)
	defer cancelRevoke()
	if err := relay.SetControl(revokeCtx, false); err == nil {
		t.Fatal("expected SetControl(false) to return timeout error when writer is stalled")
	}

	// Revocation failure must immediately drop the extension socket so no
	// stalled frame can later be delivered to an active extension.
	if relay.Connected() {
		t.Fatal("expected relay to drop extension connection when revocation write fails")
	}
	select {
	case <-extClosed:
	case <-time.After(2 * time.Second):
		t.Fatal("expected extension socket to be closed immediately after revocation write failure")
	}
}

func TestCDPRelayRevokeDropsExtensionOnPreHelloTimeout(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{Addr: "127.0.0.1:0"})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-revoke-pre-hello"},
	})
	if err != nil {
		t.Fatalf("dial /extension: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	extClosed := make(chan struct{})
	go func() {
		defer close(extClosed)
		for {
			if _, _, readErr := extWS.ReadMessage(); readErr != nil {
				return
			}
		}
	}()

	// Wait for extension socket to register without sending hello.
	deadline := time.Now().Add(2 * time.Second)
	for !relay.Connected() && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if !relay.Connected() {
		t.Fatal("expected extension to connect")
	}

	revokeCtx, cancel := context.WithTimeout(context.Background(), 80*time.Millisecond)
	defer cancel()
	if err := relay.SetControl(revokeCtx, false); err == nil {
		t.Fatal("expected SetControl(false) to time out waiting for hello")
	}
	if relay.Connected() {
		t.Fatal("expected relay to drop extension connection on pre-hello revocation timeout")
	}
	select {
	case <-extClosed:
	case <-time.After(2 * time.Second):
		t.Fatal("expected extension socket to close immediately on pre-hello revocation timeout")
	}
}

func TestCDPRelayRetiredCDPClientRejectedAfterReplacement(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{Addr: "127.0.0.1:0"})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-retired-cdp-test"},
	})
	if err != nil {
		t.Fatalf("dial /extension: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	extFrames := make(chan string, 16)
	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			extFrames <- string(data)
		}
	}()
	if err := extWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "action_note"},
	}); err != nil {
		t.Fatalf("write hello: %v", err)
	}
	deadline := time.Now().Add(2 * time.Second)
	for !relay.SupportsActionNotes() && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	// Drain the initial takeover_state hello replay frame before starting cdp1.
	select {
	case raw := <-extFrames:
		if !strings.Contains(raw, `"takeover_state"`) {
			t.Fatalf("unexpected initial frame before cdp1: %s", raw)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for initial takeover_state hello replay")
	}

	// Hold the extension writer while client1 queues a frame, then replace client1.
	cdp1, _, err := dialer.Dial(relay.CDPWebSocketURL(), nil)
	if err != nil {
		t.Fatalf("dial cdp1: %v", err)
	}
	defer func() { _ = cdp1.Close() }()

	relay.mu.RLock()
	ext := relay.extConn
	relay.mu.RUnlock()
	if err := ext.acquireWrite(context.Background()); err != nil {
		t.Fatalf("acquireWrite: %v", err)
	}
	if err := cdp1.WriteMessage(websocket.TextMessage, []byte(`{"id":77,"method":"Target.createTarget","params":{"url":"about:blank"}}`)); err != nil {
		ext.releaseWrite()
		t.Fatalf("write cdp1 frame: %v", err)
	}
	waitForQueuedCDPRequest(t, extWS, cdp1, 1, 77)

	cdp2, _, err := dialer.Dial(relay.CDPWebSocketURL(), nil)
	if err != nil {
		t.Fatalf("dial replacement CDP client: %v", err)
	}
	defer func() { _ = cdp2.Close() }()
	_ = cdp1.SetReadDeadline(time.Now().Add(time.Second))
	_, _, readErr := cdp1.ReadMessage()
	if readErr == nil || errors.Is(readErr, os.ErrDeadlineExceeded) {
		t.Fatalf("old CDP connection should close on replacement, got %v", readErr)
	}
	ext.releaseWrite()

	// Push an action_note synchronization barrier and inspect every frame up to it.
	relay.SetActionNote("sync-barrier")
	barrierSeen := false
	barrierDeadline := time.After(2 * time.Second)
	for !barrierSeen {
		select {
		case raw := <-extFrames:
			if strings.Contains(raw, "Target.createTarget") {
				t.Fatalf("retired CDP client frame reached extension: %s", raw)
			}
			if strings.Contains(raw, "sync-barrier") {
				barrierSeen = true
			}
		case <-barrierDeadline:
			t.Fatal("timed out waiting for sync-barrier frame")
		}
	}
}

func TestCDPRelayDelayedProbeReplyDoesNotCrossToReplacementClient(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{Addr: "127.0.0.1:0"})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-delayed-probe-test"},
	})
	if err != nil {
		t.Fatalf("dial /extension: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	type extReq struct {
		ID     int64  `json:"id"`
		Method string `json:"method"`
	}
	extReqs := make(chan extReq, 8)
	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			var req extReq
			if json.Unmarshal(data, &req) == nil && req.Method != "" && req.ID > 0 {
				extReqs <- req
			}
		}
	}()

	if err := extWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "action_note"},
	}); err != nil {
		t.Fatalf("write hello: %v", err)
	}
	deadline := time.Now().Add(2 * time.Second)
	for !relay.SupportsActionNotes() && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}

	// 1. Client 1 sends a stateless Browser.getVersion probe with id=1 and closes
	// before the extension replies.
	probeWS, _, err := dialer.Dial(relay.CDPWebSocketURL(), nil)
	if err != nil {
		t.Fatalf("dial probeWS: %v", err)
	}
	if err := probeWS.WriteJSON(map[string]any{"id": 1, "method": "Browser.getVersion"}); err != nil {
		t.Fatalf("write probe: %v", err)
	}
	var probeReq extReq
	select {
	case probeReq = <-extReqs:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for probe request on extension")
	}
	_ = probeWS.Close()

	// 2. Client 2 connects and sends Target.getTargets reusing id=1.
	client2, _, err := dialer.Dial(relay.CDPWebSocketURL(), nil)
	if err != nil {
		t.Fatalf("dial client2: %v", err)
	}
	defer func() { _ = client2.Close() }()
	if err := client2.WriteJSON(map[string]any{"id": 1, "method": "Target.getTargets"}); err != nil {
		t.Fatalf("write client2 req: %v", err)
	}
	var req2 extReq
	select {
	case req2 = <-extReqs:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for client2 request on extension")
	}
	if req2.ID == probeReq.ID {
		t.Fatalf("expected distinct wire IDs across CDP clients, both got %d", req2.ID)
	}

	// 3. Extension sends the delayed probe reply FIRST, then client2's reply.
	// Client 2 must drop the retired probe reply and receive only its own Target.getTargets reply with id=1.
	if err := extWS.WriteJSON(map[string]any{
		"id":     probeReq.ID,
		"result": map[string]any{"product": "stale-probe-reply"},
	}); err != nil {
		t.Fatalf("write stale probe reply: %v", err)
	}
	if err := extWS.WriteJSON(map[string]any{
		"id":     req2.ID,
		"result": map[string]any{"targetInfos": []any{}},
	}); err != nil {
		t.Fatalf("write client2 reply: %v", err)
	}

	_ = client2.SetReadDeadline(time.Now().Add(2 * time.Second))
	_, respBytes, err := client2.ReadMessage()
	if err != nil {
		t.Fatalf("read client2 reply: %v", err)
	}
	if strings.Contains(string(respBytes), "stale-probe-reply") {
		t.Fatalf("client2 received retired probe reply: %s", respBytes)
	}
	var got struct {
		ID     int            `json:"id"`
		Result map[string]any `json:"result"`
	}
	if err := json.Unmarshal(respBytes, &got); err != nil {
		t.Fatalf("unmarshal client2 reply: %v", err)
	}
	if got.ID != 1 {
		t.Fatalf("client2 restored id = %d, want 1", got.ID)
	}
	if _, ok := got.Result["targetInfos"]; !ok {
		t.Fatalf("client2 reply missing targetInfos: %s", respBytes)
	}
}
