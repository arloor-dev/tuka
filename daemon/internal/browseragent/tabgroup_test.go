package browseragent

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/gorilla/websocket"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	adkmodel "google.golang.org/adk/v2/model"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func TestResolveTabGroup(t *testing.T) {
	tests := []struct {
		name      string
		explicit  string
		task      string
		startURL  string
		wantTitle string
	}{
		{
			name:      "explicit chinese intent trimmed",
			explicit:  "  【PR 审查】。\n",
			task:      "查看 GitHub PR",
			startURL:  "https://github.com/org/repo/pull/1",
			wantTitle: "PR 审查",
		},
		{
			name:      "explicit long title truncated cleanly",
			explicit:  "This is a very long tab group title for testing truncation",
			wantTitle: "This is a very",
		},
		{
			name:      "derive from chinese task strips filler and clause",
			task:      "请帮我查询明天北京到上海的机票，并对比价格",
			startURL:  "https://flights.example.com",
			wantTitle: "查询明天北京到上海的机票",
		},
		{
			name:      "derive from english task strips polite prefix and url",
			task:      "Please check https://github.com/arloor/tuka/issues CI status. Then summarize.",
			wantTitle: "check CI status",
		},
		{
			name:      "fallback to startURL host when task is only a url",
			task:      "https://www.github.com/arloor/tuka",
			startURL:  "https://www.github.com/arloor/tuka",
			wantTitle: "github.com",
		},
		{
			name:      "fallback to default when empty",
			wantTitle: "Tuka",
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			got := resolveTabGroup(tc.explicit, tc.task, tc.startURL)
			if got.Title != tc.wantTitle {
				t.Fatalf("resolveTabGroup(%q, %q, %q).Title = %q, want %q",
					tc.explicit, tc.task, tc.startURL, got.Title, tc.wantTitle)
			}
			if !validTabGroupColors[got.Color] {
				t.Fatalf("invalid tab group color %q for title %q", got.Color, got.Title)
			}
			// Color must be deterministic for the same title.
			got2 := resolveTabGroup(tc.explicit, tc.task, tc.startURL)
			if got.Color != got2.Color {
				t.Fatalf("non-deterministic color: %q vs %q", got.Color, got2.Color)
			}
		})
	}

	if def := resolveTabGroup("", "", ""); def.Color != "purple" {
		t.Fatalf("default Tuka color = %q, want purple", def.Color)
	}
}

func TestCDPRelayNamedTabGroupPrepareSyncAndFallback(t *testing.T) {
	relay, err := startCDPRelay(relayConfig{
		Addr: "127.0.0.1:0",
	})
	if err != nil {
		t.Fatalf("startCDPRelay: %v", err)
	}
	defer relay.Close()

	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}

	// 1) Legacy extension without "named_tab_groups" capability returns Supported=false immediately.
	legacyWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-legacy-tg"},
	})
	if err != nil {
		t.Fatalf("dial legacy ext: %v", err)
	}
	if err := legacyWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.3.0",
		"capabilities": []string{"server_ping", "takeover_state", "tab_groups"},
	}); err != nil {
		t.Fatalf("write legacy hello: %v", err)
	}
	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) && relay.BrowserKind() != BrowserEdge {
		time.Sleep(10 * time.Millisecond)
	}

	res, err := relay.PrepareTabGroup(context.Background(), TabGroupSpec{Title: "PR 审查"})
	if err != nil {
		t.Fatalf("legacy PrepareTabGroup err = %v", err)
	}
	if res.Supported {
		t.Fatalf("legacy extension should report Supported=false, got %+v", res)
	}
	_ = legacyWS.Close()

	// 2) Modern extension advertising "named_tab_groups".
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-named-tg"},
	})
	if err != nil {
		t.Fatalf("dial modern ext: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	ctxSynced := make(chan TabGroupSpec, 4)
	var wsWriteMu sync.Mutex
	writeJSON := func(v any) {
		wsWriteMu.Lock()
		defer wsWriteMu.Unlock()
		_ = extWS.WriteJSON(v)
	}

	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				Type  string `json:"type"`
				ID    string `json:"id"`
				Title string `json:"title"`
				Color string `json:"color"`
			}
			if json.Unmarshal(data, &msg) != nil {
				continue
			}
			switch msg.Type {
			case "tab_group_context":
				ctxSynced <- TabGroupSpec{Title: msg.Title, Color: msg.Color}
			case "prepare_tab_group":
				if msg.Title == "PR 审查" {
					writeJSON(map[string]any{
						"type":     "tab_group_result",
						"id":       msg.ID,
						"found":    true,
						"reused":   true,
						"groupId":  42,
						"targetId": "tab-202",
						"title":    msg.Title,
						"color":    msg.Color,
					})
				} else {
					writeJSON(map[string]any{
						"type":  "tab_group_result",
						"id":    msg.ID,
						"found": false,
						"title": msg.Title,
						"color": msg.Color,
					})
				}
			}
		}
	}()

	writeJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "tab_groups", "named_tab_groups"},
	})

	// Because legacy PrepareTabGroup stored activeTabGroup="PR 审查", reconnecting with
	// named_tab_groups must automatically sync tab_group_context.
	select {
	case synced := <-ctxSynced:
		if synced.Title != "PR 审查" {
			t.Fatalf("synced tab_group_context title = %q, want PR 审查", synced.Title)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for tab_group_context sync on hello")
	}

	if !relay.SupportsNamedTabGroups() {
		t.Fatal("expected SupportsNamedTabGroups() == true")
	}

	// Prepare existing group -> Found=true + TargetID.
	resFound, err := relay.PrepareTabGroup(context.Background(), TabGroupSpec{Title: "PR 审查"})
	if err != nil {
		t.Fatalf("PrepareTabGroup existing: %v", err)
	}
	if !resFound.Supported || !resFound.Found || resFound.TargetID != "tab-202" || resFound.GroupID != 42 {
		t.Fatalf("unexpected existing prepare result: %+v", resFound)
	}

	// Prepare brand new group -> Found=false.
	resNew, err := relay.PrepareTabGroup(context.Background(), TabGroupSpec{Title: "机票比价"})
	if err != nil {
		t.Fatalf("PrepareTabGroup new: %v", err)
	}
	if !resNew.Supported || resNew.Found || resNew.Title != "机票比价" {
		t.Fatalf("unexpected new prepare result: %+v", resNew)
	}
}

func TestSubagentIntentTabGroupSwitchingWithRealAgentBrowser(t *testing.T) {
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
		"Origin": {"chrome-extension://tuka-intent-groups-e2e"},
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

	type mockTab struct {
		targetID string
		url      string
		title    string
		group    string
		bridge   bool
	}
	var (
		stateMu      sync.Mutex
		activeGroup  = "Tuka"
		nextTabNum   = 101
		tabs         = []*mockTab{{targetID: "tab-101", url: "https://user-mail.example/", title: "User Mail", group: ""}}
		sessionToTab = map[string]string{}
	)

	findTab := func(targetID string) *mockTab {
		for _, tb := range tabs {
			if tb.targetID == targetID {
				return tb
			}
		}
		return nil
	}

	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			var raw map[string]any
			if json.Unmarshal(data, &raw) != nil {
				continue
			}
			if typ, _ := raw["type"].(string); typ != "" {
				switch typ {
				case "ping":
					pong := map[string]any{"type": "pong"}
					if pid, ok := raw["id"]; ok {
						pong["id"] = pid
					}
					writeJSON(pong)
				case "tab_group_context":
					stateMu.Lock()
					if title, _ := raw["title"].(string); title != "" {
						activeGroup = title
					}
					stateMu.Unlock()
				case "prepare_tab_group":
					reqID, _ := raw["id"].(string)
					title, _ := raw["title"].(string)
					color, _ := raw["color"].(string)
					stateMu.Lock()
					activeGroup = title
					var matched *mockTab
					for _, tb := range tabs {
						if tb.group == title {
							matched = tb
						}
					}
					adopted := false
					if matched == nil {
						for _, tb := range tabs {
							if tb.bridge && (tb.url == "" || tb.url == "about:blank") && (tb.group == "" || tb.group == "Tuka") {
								tb.group = title
								matched = tb
								adopted = true
								break
							}
						}
					}
					stateMu.Unlock()

					if matched != nil {
						writeJSON(map[string]any{
							"type":     "tab_group_result",
							"id":       reqID,
							"found":    true,
							"reused":   true,
							"adopted":  adopted,
							"groupId":  1,
							"targetId": matched.targetID,
							"title":    title,
							"color":    color,
						})
					} else {
						writeJSON(map[string]any{
							"type":  "tab_group_result",
							"id":    reqID,
							"found": false,
							"title": title,
							"color": color,
						})
					}
				}
				continue
			}

			var msg struct {
				ID        *int           `json:"id"`
				Method    string         `json:"method"`
				SessionID string         `json:"sessionId"`
				Params    map[string]any `json:"params"`
			}
			if json.Unmarshal(data, &msg) != nil || msg.Method == "" || msg.ID == nil {
				continue
			}

			var result any = map[string]any{}
			stateMu.Lock()
			switch msg.Method {
			case "Browser.getVersion":
				result = map[string]any{"protocolVersion": "1.3", "product": "Microsoft Edge (Tuka Bridge)"}
			case "Target.getTargets":
				infos := make([]map[string]any, 0, len(tabs))
				for _, tb := range tabs {
					infos = append(infos, map[string]any{
						"targetId": tb.targetID,
						"type":     "page",
						"title":    tb.title,
						"url":      tb.url,
					})
				}
				result = map[string]any{"targetInfos": infos}
			case "Target.createTarget":
				nextTabNum++
				tid := fmt.Sprintf("tab-%d", nextTabNum)
				u, _ := msg.Params["url"].(string)
				if u == "" {
					u = "about:blank"
				}
				tabs = append(tabs, &mockTab{
					targetID: tid,
					url:      u,
					title:    "",
					group:    activeGroup,
					bridge:   true,
				})
				result = map[string]any{"targetId": tid}
			case "Target.attachToTarget":
				tid, _ := msg.Params["targetId"].(string)
				if tid == "" {
					tid = tabs[0].targetID
				}
				sid := "tuka-s-" + tid
				sessionToTab[sid] = tid
				result = map[string]any{"sessionId": sid}
			case "Page.navigate":
				if tid := sessionToTab[msg.SessionID]; tid != "" {
					if tb := findTab(tid); tb != nil {
						if u, _ := msg.Params["url"].(string); u != "" {
							tb.url = u
							tb.title = "Title for " + u
						}
					}
				}
				result = map[string]any{"frameId": "f1", "loaderId": "l1"}
				sid := msg.SessionID
				go func() {
					time.Sleep(15 * time.Millisecond)
					writeJSON(map[string]any{"method": "Page.domContentEventFired", "params": map[string]any{"timestamp": 1}, "sessionId": sid})
					writeJSON(map[string]any{"method": "Page.loadEventFired", "params": map[string]any{"timestamp": 2}, "sessionId": sid})
				}()
			case "Page.getFrameTree":
				curURL := "about:blank"
				if tid := sessionToTab[msg.SessionID]; tid != "" {
					if tb := findTab(tid); tb != nil {
						curURL = tb.url
					}
				}
				result = map[string]any{"frameTree": map[string]any{"frame": map[string]any{"id": "f1", "url": curURL}}}
			case "Runtime.evaluate":
				curURL := "about:blank"
				curTitle := ""
				if tid := sessionToTab[msg.SessionID]; tid != "" {
					if tb := findTab(tid); tb != nil {
						curURL = tb.url
						curTitle = tb.title
					}
				}
				expr, _ := msg.Params["expression"].(string)
				switch {
				case strings.Contains(expr, "readyState"):
					result = map[string]any{"result": map[string]any{"type": "string", "value": "complete"}}
				case strings.Contains(expr, "title"):
					result = map[string]any{"result": map[string]any{"type": "string", "value": curTitle}}
				case strings.Contains(expr, "href") || strings.Contains(expr, "location"):
					result = map[string]any{"result": map[string]any{"type": "string", "value": curURL}}
				default:
					result = map[string]any{"result": map[string]any{"type": "number", "value": 1}}
				}
			}
			stateMu.Unlock()

			resp := map[string]any{"id": *msg.ID, "result": result}
			if msg.SessionID != "" {
				resp["sessionId"] = msg.SessionID
			}
			writeJSON(resp)
		}
	}()

	writeJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "tab_groups", "named_tab_groups"},
	})

	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) && !relay.SupportsNamedTabGroups() {
		time.Sleep(10 * time.Millisecond)
	}
	if !relay.SupportsNamedTabGroups() {
		t.Fatal("extension failed to register named_tab_groups capability")
	}

	subModel := &intentAwareSubagentModel{}
	persistent, err := tukaruntime.NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })
	parentSessions := persistent.Sessions
	browserTool, err := NewTool(ToolConfig{SessionService: parentSessions,
		Manager: m,
		Model:   subModel,
	})
	if err != nil {
		t.Fatalf("NewTool: %v", err)
	}

	parentModel := &multiIntentParentModel{
		turns: []map[string]any{
			{"task": "查看 GitHub PR", "url": "https://github.com/arloor/tuka/pull/1", "tab_group": "PR 审查"},
			{"task": "查询上海机票", "url": "https://flights.example.com/sha", "tab_group": "机票比价"},
			{"task": "回到刚才的 PR 检查状态", "tab_group": "PR 审查"},
		},
	}
	parentAgent, err := llmagent.New(llmagent.Config{
		Name:  "parent_intent_test",
		Model: parentModel,
		Tools: []adktool.Tool{browserTool},
	})
	if err != nil {
		t.Fatalf("llmagent.New: %v", err)
	}
	parentRunner, err := runner.New(runner.Config{
		AppName:           "tuka_intent_test",
		Agent:             parentAgent,
		SessionService:    parentSessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	for i, prompt := range []string{"Turn 1 PR", "Turn 2 Flights", "Turn 3 Back to PR"} {
		for _, runErr := range parentRunner.Run(
			ctx,
			"local",
			"conv-intent",
			genai.NewContentFromText(prompt, genai.RoleUser),
			agent.RunConfig{},
		) {
			if runErr != nil {
				t.Fatalf("turn %d failed: %v", i+1, runErr)
			}
		}
	}

	stateMu.Lock()
	defer stateMu.Unlock()

	var prTabs, flightTabs, userTabs []*mockTab
	for _, tb := range tabs {
		switch tb.group {
		case "PR 审查":
			prTabs = append(prTabs, tb)
		case "机票比价":
			flightTabs = append(flightTabs, tb)
		case "":
			userTabs = append(userTabs, tb)
		default:
			t.Errorf("unexpected leftover tab group %q on tab %s (%s)", tb.group, tb.targetID, tb.url)
		}
	}

	if len(userTabs) != 1 || userTabs[0].url != "https://user-mail.example/" {
		t.Fatalf("user's existing tab was disturbed: %+v", userTabs)
	}
	if len(prTabs) != 1 || prTabs[0].url != "https://github.com/arloor/tuka/pull/1" {
		t.Fatalf("expected exactly 1 reused tab in 'PR 审查' at PR URL, got %+v", prTabs)
	}
	if len(flightTabs) != 1 || flightTabs[0].url != "https://flights.example.com/sha" {
		t.Fatalf("expected exactly 1 tab in '机票比价' at flights URL, got %+v", flightTabs)
	}

	// Verify Turn 3 returned to the PR tab without overwriting the flights tab.
	if len(parentModel.toolResponses) != 3 {
		t.Fatalf("expected 3 tool responses, got %d", len(parentModel.toolResponses))
	}
	if !strings.Contains(parentModel.toolResponses[2], `"tab_group":"PR 审查"`) ||
		!strings.Contains(parentModel.toolResponses[2], "https://github.com/arloor/tuka/pull/1") {
		t.Fatalf("turn 3 did not resume PR tab group: %s", parentModel.toolResponses[2])
	}
}

type intentAwareSubagentModel struct{}

func (*intentAwareSubagentModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }

func (*intentAwareSubagentModel) Name() string { return "intent-subagent" }

func (m *intentAwareSubagentModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		// If we already executed a tool in this subagent run, summarize and finish.
		for _, c := range req.Contents {
			for _, p := range c.Parts {
				if p.FunctionResponse != nil {
					yield(&adkmodel.LLMResponse{
						Content:      genai.NewContentFromText("Completed browser check.", genai.RoleModel),
						TurnComplete: true,
					}, nil)
					return
				}
			}
		}
		// Extract starting URL from the initial user prompt if present.
		var targetURL string
		for _, c := range req.Contents {
			for _, p := range c.Parts {
				for _, line := range strings.Split(p.Text, "\n") {
					if strings.HasPrefix(line, "起始 URL：") {
						rest := strings.TrimPrefix(line, "起始 URL：")
						if idx := strings.Index(rest, "（"); idx > 0 {
							targetURL = strings.TrimSpace(rest[:idx])
						}
					}
				}
			}
		}
		args := []any{"get", "url"}
		if targetURL != "" {
			args = []any{"open", targetURL}
		}
		yield(&adkmodel.LLMResponse{
			Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
				FunctionCall: &genai.FunctionCall{
					ID:   "sub-call-1",
					Name: "agent_browser",
					Args: map[string]any{"args": args},
				},
			}}},
		}, nil)
	}
}

type multiIntentParentModel struct {
	turns         []map[string]any
	turnIdx       int
	toolResponses []string
}

func (*multiIntentParentModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }

func (*multiIntentParentModel) Name() string { return "multi-intent-parent" }

func (m *multiIntentParentModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		// Check if the last message is a FunctionResponse from browser_agent.
		if len(req.Contents) > 0 {
			last := req.Contents[len(req.Contents)-1]
			for _, p := range last.Parts {
				if p.FunctionResponse != nil && p.FunctionResponse.Name == ToolName {
					raw, _ := json.Marshal(p.FunctionResponse.Response)
					m.toolResponses = append(m.toolResponses, string(raw))
					yield(&adkmodel.LLMResponse{
						Content:      genai.NewContentFromText("Turn complete.", genai.RoleModel),
						TurnComplete: true,
					}, nil)
					return
				}
			}
		}
		idx := m.turnIdx
		m.turnIdx++
		yield(&adkmodel.LLMResponse{
			Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
				FunctionCall: &genai.FunctionCall{
					ID:   fmt.Sprintf("parent-call-%d", idx+1),
					Name: ToolName,
					Args: m.turns[idx],
				},
			}}},
		}, nil)
	}
}
