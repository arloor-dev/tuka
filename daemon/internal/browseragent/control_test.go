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

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/controlrun"
	"github.com/gorilla/websocket"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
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
	testBrowserControlReturn(t, "handover", "")
}

func TestBrowserUnconfirmedHandoverStillFails(t *testing.T) {
	testBrowserControlReturn(t, "handover", "浏览器调试连接尚未释放")
}

func TestBrowserResultSurvivesControlCleanup(t *testing.T) {
	t.Run("confirmed", func(t *testing.T) { testBrowserControlReturn(t, "inline", "") })
	t.Run("detach", func(t *testing.T) { testBrowserControlReturn(t, "inline", "浏览器调试连接尚未释放") })
	t.Run("drain", func(t *testing.T) {
		testBrowserControlReturn(t, "inline", "停止浏览器操作 timed out after 8000ms")
	})
	t.Run("background", func(t *testing.T) {
		testBrowserControlReturn(t, "background", "浏览器调试连接尚未释放: tabs=[37:busy]")
	})
}

func testBrowserControlReturn(t *testing.T, mode, revokeError string) {
	t.Helper()
	handover := mode == "handover"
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
		runCLICommandFn: func(context.Context, string, []string, string, []string) (cliExecResult, error) {
			return cliExecResult{Stdout: "ok"}, nil
		},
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
				if !message.Allow {
					extensionResult <- ext.WriteJSON(map[string]any{"type": "control_result", "id": message.ID, "error": revokeError})
					return
				}
				leaseID = message.ID
				if err := ext.WriteJSON(map[string]any{"type": "control_result", "id": message.ID}); err != nil {
					extensionResult <- err
					return
				}
			case "prepare_tab_group":
				if handover {
					err := ext.WriteJSON(map[string]any{"type": "human_takeover", "id": leaseID, "error": revokeError})
					if err != nil || revokeError == "" {
						extensionResult <- err
						return
					}
					continue
				}
				if err := ext.WriteJSON(map[string]any{"type": "tab_group_result", "id": message.ID}); err != nil {
					extensionResult <- err
					return
				}
			}
		}
	}()

	sessions := session.InMemoryService()
	subModel := &scriptedSubagentModel{}
	delegate, err := NewTool(ToolConfig{Manager: manager, ControlRuns: controls, SessionService: sessions, Model: subModel, RunLogDir: t.TempDir()})
	if err != nil {
		t.Fatal(err)
	}
	parentModel := &scriptedParentModel{background: mode == "background"}
	parent, err := llmagent.New(llmagent.Config{Name: "parent", Model: parentModel, Tools: []tool.Tool{delegate}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "handover_test", Agent: parent, SessionService: sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	if !handover {
		tasks := asynctask.New(nil, sessions, nil)
		tasks.LogRoot = t.TempDir()
		if err := tasks.Recover(ctx); err != nil {
			t.Fatal(err)
		}
		defer tasks.Close(context.Background())
		ctx, _ = tasks.Bind(ctx, asynctask.Owner{App: "handover_test", User: "user", Session: "conversation", Agent: "parent"}, asynctask.Origin{}, true, false)
	}
	var result BrowserAgentOutput
	var receipt string
	for event, err := range r.Run(ctx, "user", "conversation", genai.NewContentFromText("Read the page", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			if handover && revokeError != "" && strings.Contains(err.Error(), "尚未确认调试连接释放") {
				break
			}
			t.Fatal(err)
		}
		if event != nil && event.Content != nil {
			for _, part := range event.Content.Parts {
				if part.FunctionResponse != nil && part.FunctionResponse.Name == ToolName {
					receipt, _ = part.FunctionResponse.Response["task_id"].(string)
					raw, _ := json.Marshal(part.FunctionResponse.Response)
					if err := json.Unmarshal(raw, &result); err != nil {
						t.Fatal(err)
					}
				}
			}
		}
	}
	if err := <-extensionResult; err != nil {
		t.Fatal(err)
	}
	if parentModel.background {
		run := asynctask.Current(ctx)
		response, err := run.Wait(ctx, []string{receipt}, true, 3*time.Second)
		if err != nil {
			t.Fatal(err)
		}
		row := response["tasks"].([]map[string]any)[0]
		public, _ := row["result"].(map[string]any)
		ui, ok := run.M.SubagentToolResult(run.Owner, receipt)
		if !ok || row["status"] != "succeeded" || public["summary"] != ui["summary"] || public["cleanup_error"] != ui["cleanup_error"] {
			t.Fatalf("background receipt lost result: %v", row)
		}
		raw, _ := json.Marshal(ui)
		if err := json.Unmarshal(raw, &result); err != nil {
			t.Fatal(err)
		}
	}
	runs := controls.Snapshot("user").Runs
	if !handover {
		if parentModel.calls != 2 || subModel.calls != 3 || result.Summary != "Page heading is Example Domain." ||
			result.Partial || result.RunID == "" || result.Steps != 2 || len(result.StepRecords) != 2 {
			t.Fatalf("missing or repeated browser result: %+v", result)
		}
		wantStatus := "completed"
		if revokeError != "" {
			wantStatus = "failed"
			label, _, _ := strings.Cut(revokeError, ": ")
			if !strings.Contains(result.CleanupError, label) || !strings.Contains(result.CleanupError, "请勿") || strings.Contains(result.CleanupError, "tabs=") {
				t.Fatalf("missing cleanup warning: %+v", result)
			}
			if !parentModel.background && !strings.Contains(parentModel.seenPromptTexts[1], "cleanup_error") {
				t.Fatal("inline parent lost cleanup warning")
			}
			if conn, _, err := dialer.DialContext(ctx, relay.CDPWebSocketURL(), nil); err == nil {
				conn.Close()
				t.Fatal("unconfirmed cleanup allowed further CDP commands")
			}
		} else if result.CleanupError != "" {
			t.Fatal(result.CleanupError)
		}
		if len(runs) != 1 || runs[0].Status != wantStatus {
			t.Fatal(runs)
		}
		events := readRunLog(t, result.TracePath)
		end := events[len(events)-1]
		out, _ := end.Data["output"].(map[string]any)
		warning, _ := out["cleanup_error"].(string)
		if end.Type != "run_end" || end.Data["status"] != "completed" || out["summary"] != result.Summary || warning != result.CleanupError {
			t.Fatalf("journal disagrees with parent: %+v", end)
		}
		return
	}
	if revokeError != "" {
		if len(runs) != 1 || runs[0].Status != "failed" || !strings.Contains(runs[0].Error, "尚未确认调试连接释放") || subModel.calls != 0 {
			t.Fatalf("unconfirmed handover must fail closed: %+v", runs)
		}
		return
	}
	if ctx.Err() != nil || subModel.calls != 0 || parentModel.calls != 2 {
		t.Fatalf("unexpected execution after handover: context=%v, subagent calls=%d, parent calls=%d", ctx.Err(), subModel.calls, parentModel.calls)
	}
	parentPrompt := parentModel.seenPromptTexts[1]
	if !strings.Contains(parentPrompt, "human_takeover") || !strings.Contains(parentPrompt, "已停止当前浏览器操作") {
		t.Fatal(parentPrompt)
	}
	if len(runs) != 1 || runs[0].Status != "handed_over" {
		t.Fatal(runs)
	}
}
