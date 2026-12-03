package browseragent

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"strings"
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
	for _, name := range []string{"manifest.json", "background.js", "popup.html", "popup.js", "relay-config.json"} {
		if _, statErr := os.Stat(filepath.Join(relay.ExtensionDir(), name)); statErr != nil {
			t.Fatalf("expected extension file %q: %v", name, statErr)
		}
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
