package browseragent

import (
	"context"
	"encoding/json"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/controlrun"
	"github.com/gorilla/websocket"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

func TestControlRevocationWaitsForAckAndRejectsReconnect(t *testing.T) {
	handovers := make(chan struct{}, 2)
	relay, err := startCDPRelay(relayConfig{
		Addr:       "127.0.0.1:0",
		OnTakeover: func() { handovers <- struct{}{} },
	})
	if err != nil {
		t.Fatal(err)
	}
	defer relay.Close()
	dialer := websocket.Dialer{HandshakeTimeout: time.Second}
	ext, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{"Origin": {"chrome-extension://control-test"}})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = ext.Close() }()
	if err := ext.SetReadDeadline(time.Now().Add(3 * time.Second)); err != nil {
		t.Fatal(err)
	}
	if err = ext.WriteJSON(map[string]any{"type": "hello", "browser": "edge", "capabilities": []string{"control_leases", "takeover_state"}}); err != nil {
		t.Fatal(err)
	}
	// Wait for hello processing using the existing state synchronization message.
	for {
		_, data, err := ext.ReadMessage()
		if err != nil {
			t.Fatal(err)
		}
		var m map[string]any
		_ = json.Unmarshal(data, &m)
		if m["type"] == "takeover_state" {
			break
		}
	}
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	done := make(chan error, 1)
	go func() { done <- relay.SetControl(ctx, false) }()
	var id string
	for {
		_, data, err := ext.ReadMessage()
		if err != nil {
			t.Fatal(err)
		}
		var m map[string]any
		_ = json.Unmarshal(data, &m)
		if m["type"] == "control_lease" {
			id = m["id"].(string)
			break
		}
	}
	select {
	case err := <-done:
		t.Fatalf("returned without ack: %v", err)
	default:
	}
	c, resp, err := dialer.Dial(relay.CDPWebSocketURL(), nil)
	if c != nil {
		_ = c.Close()
	}
	if err == nil || resp.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("reconnected while revoked: %v", err)
	}
	if err = ext.WriteJSON(map[string]any{"type": "control_result", "id": id}); err != nil {
		t.Fatal(err)
	}
	if err = <-done; err != nil {
		t.Fatal(err)
	}
	// A new explicit grant is required before reconnecting.
	go func() { done <- relay.SetControl(ctx, true) }()
	for {
		_, data, err := ext.ReadMessage()
		if err != nil {
			t.Fatal(err)
		}
		var m map[string]any
		_ = json.Unmarshal(data, &m)
		if m["type"] == "control_lease" {
			id = m["id"].(string)
			break
		}
	}
	_ = ext.WriteJSON(map[string]any{"type": "control_result", "id": id})
	if err = <-done; err != nil {
		t.Fatal(err)
	}
	c, _, err = dialer.Dial(relay.CDPWebSocketURL(), nil)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = c.Close() }()

	// A stale notice cannot revoke a newly granted control lease.
	if err := ext.WriteJSON(map[string]any{"type": "human_takeover", "id": "stale"}); err != nil {
		t.Fatal(err)
	}
	if err := ext.WriteJSON(map[string]any{"type": "ping", "id": "barrier"}); err != nil {
		t.Fatal(err)
	}
	var pong map[string]any
	if err := ext.ReadJSON(&pong); err != nil || pong["type"] != "pong" || pong["id"] != "barrier" {
		t.Fatal(pong, err)
	}
	select {
	case <-handovers:
		t.Fatal("stale page handover cancelled the current lease")
	default:
	}

	if err := ext.WriteJSON(map[string]any{"type": "human_takeover", "id": id}); err != nil {
		t.Fatal(err)
	}
	select {
	case <-handovers:
	case <-ctx.Done():
		t.Fatal("relay did not report the page handover")
	}
	if err := relay.SetControl(ctx, false); err != nil {
		t.Fatalf("confirmed handover should not require another detach: %v", err)
	}
	if _, _, err := dialer.Dial(relay.CDPWebSocketURL(), nil); err == nil {
		t.Fatal("revoked lease accepted a new CDP connection")
	}
}

func TestCloseDoesNotTreatNonzeroExitAsSuccessfulHandover(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX helper")
	}
	path := filepath.Join(t.TempDir(), "fake-agent-browser")
	if err := os.WriteFile(path, []byte("#!/bin/sh\nexit 4\n"), 0700); err != nil {
		t.Fatal(err)
	}
	if err := defaultCloseABSession(context.Background(), path, "test", os.Environ()); err == nil {
		t.Fatal("nonzero close exit reported as success")
	}
}

func TestBrowserPageHandoverReturnsToParentConversation(t *testing.T) {
	controls := controlrun.New()
	home := t.TempDir()
	if err := os.Mkdir(filepath.Join(home, "Default"), 0o700); err != nil {
		t.Fatal(err)
	}
	exe := filepath.Join(home, "fixture.exe")
	if err := os.WriteFile(exe, nil, 0o700); err != nil {
		t.Fatal(err)
	}
	manager := NewManager(ManagerConfig{
		OnTakeover:       controls.HandoverBrowser,
		EnableRelay:      true,
		RelayAddr:        "127.0.0.1:0",
		PreferredBrowser: BrowserEdge,
		ExecutablePath:   exe,
		UserDataDir:      home,
		AgentBrowserBin:  exe,
		connectSession:   func(context.Context, string, string, string, bool, []string) error { return nil },
		closeABSession:   func(context.Context, string, string, []string) error { return nil },
	})
	defer manager.Close(context.Background())
	relay := manager.relay
	if relay == nil {
		t.Fatal("manager failed to start relay")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	dialer := websocket.Dialer{HandshakeTimeout: time.Second}
	ext, _, err := dialer.DialContext(ctx, "ws://"+relay.Addr()+"/extension?token="+relay.Token(),
		http.Header{"Origin": {"chrome-extension://handover-test"}})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = ext.Close() }()
	if err := ext.WriteJSON(map[string]any{"type": "hello", "browser": "edge", "capabilities": []string{
		"control_leases", "takeover_state", "named_tab_groups",
	}}); err != nil {
		t.Fatal(err)
	}
	if err := ext.SetReadDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatal(err)
	}
	var hello map[string]any
	if err := ext.ReadJSON(&hello); err != nil || hello["type"] != "takeover_state" {
		t.Fatal(hello, err)
	}
	extensionResult := make(chan error, 1)
	go func() {
		var leaseID string
		for {
			var message struct {
				Type  string `json:"type"`
				ID    string `json:"id"`
				Allow bool   `json:"allow"`
			}
			if err := ext.ReadJSON(&message); err != nil {
				extensionResult <- err
				return
			}
			switch message.Type {
			case "control_lease":
				if message.Allow {
					leaseID = message.ID
				}
				if err := ext.WriteJSON(map[string]any{"type": "control_result", "id": message.ID}); err != nil {
					extensionResult <- err
					return
				}
			case "prepare_tab_group":
				extensionResult <- ext.WriteJSON(map[string]any{"type": "human_takeover", "id": leaseID})
				return
			}
		}
	}()

	sessions := session.InMemoryService()
	subModel := &loopingSubagentModel{}
	delegate, err := NewTool(ToolConfig{Manager: manager, ControlRuns: controls, SessionService: sessions, Model: subModel, RunLogDir: t.TempDir()})
	if err != nil {
		t.Fatal(err)
	}
	parentModel := &scriptedParentModel{}
	parent, err := llmagent.New(llmagent.Config{Name: "parent", Model: parentModel, Tools: []tool.Tool{delegate}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "handover_test", Agent: parent, SessionService: sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	for _, err := range r.Run(ctx, "user", "conversation", genai.NewContentFromText("Read the page", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if err := <-extensionResult; err != nil {
		t.Fatal(err)
	}
	if ctx.Err() != nil || subModel.calls != 0 || parentModel.calls != 2 {
		t.Fatalf("unexpected execution after handover: context=%v, subagent calls=%d, parent calls=%d", ctx.Err(), subModel.calls, parentModel.calls)
	}
	parentPrompt := parentModel.seenPromptTexts[1]
	if !strings.Contains(parentPrompt, "human_takeover") || !strings.Contains(parentPrompt, "已停止当前浏览器操作") {
		t.Fatal(parentPrompt)
	}
	runs := controls.Snapshot("user").Runs
	if len(runs) != 1 || runs[0].Status != "handed_over" {
		t.Fatal(runs)
	}
}
