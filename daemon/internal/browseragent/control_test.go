package browseragent

import (
	"context"
	"encoding/json"
	"github.com/gorilla/websocket"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"testing"
	"time"
)

func TestControlRevocationWaitsForAckAndRejectsReconnect(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{Addr: "127.0.0.1:0"})
	if err != nil {
		t.Fatal(err)
	}
	defer relay.Close()
	dialer := websocket.Dialer{HandshakeTimeout: time.Second}
	ext, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{"Origin": {"chrome-extension://control-test"}})
	if err != nil {
		t.Fatal(err)
	}
	defer ext.Close()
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
		c.Close()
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
	c.Close()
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
