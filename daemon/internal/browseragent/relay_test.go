package browseragent

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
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
	if manifest.Version != "0.4.0" {
		t.Fatalf("manifest version = %q, want 0.4.0", manifest.Version)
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
	defer extWS.Close()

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
						"url":      "https://babi.bytedance.net/",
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
					result = map[string]any{"result": map[string]any{"type": "string", "value": "https://babi.bytedance.net/"}}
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
	defer ext1.Close()

	cdpWS, _, err := dialer.Dial(relay.CDPWebSocketURL(), nil)
	if err != nil {
		t.Fatalf("dial cdp: %v", err)
	}
	defer cdpWS.Close()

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
	defer ext2.Close()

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
	defer extWS.Close()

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
	defer extWS.Close()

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
	defer silentWS.Close()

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
	defer freshWS.Close()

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
	defer extWS.Close()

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
	defer extWS.Close()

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
