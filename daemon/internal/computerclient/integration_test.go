package computerclient_test

import (
	"context"
	"encoding/json"
	"fmt"
	"iter"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/computeragent"
	"github.com/arloor/tuka/daemon/internal/computerclient"
	"github.com/arloor/tuka/daemon/internal/controlrun"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/modelcontextprotocol/go-sdk/mcp"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func TestMain(m *testing.M) {
	// Native controller stand-in: exercise process execution without touching UI.
	if len(os.Args) > 1 && os.Args[1] == "windows" {
		fmt.Println("wid=42 app=Test title=Fixture")
		os.Exit(0)
	}
	os.Exit(m.Run())
}

type desktopModel struct {
	block   atomic.Bool
	entered chan struct{}
}

func (*desktopModel) Capabilities() model.Capabilities { return model.Capabilities{} }

func (*desktopModel) Name() string { return "fixture" }
func (m *desktopModel) GenerateContent(ctx context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		if m.block.Load() {
			select {
			case m.entered <- struct{}{}:
			default:
			}
			<-ctx.Done()
			yield(nil, ctx.Err())
			return
		}
		for _, content := range req.Contents {
			for _, part := range content.Parts {
				if part.FunctionResponse != nil && part.FunctionResponse.Name == "computer_ctl" {
					yield(&model.LLMResponse{Content: genai.NewContentFromText("Verified fixture window 42.", genai.RoleModel)}, nil)
					return
				}
			}
		}
		yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{genai.NewPartFromFunctionCall("computer_ctl", map[string]any{"args": []string{"windows", "--app", "Test"}})}}}, nil)
	}
}

func TestCLIAndMCPUsePersistentRunnerAndCancel(t *testing.T) {
	if runtime.GOOS != "darwin" && runtime.GOOS != "windows" {
		t.Skip("native controller supports macOS and Windows")
	}
	t.Setenv("TUKA_COMPUTER_OVERLAY", "false")
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()
	executable, _ := os.Executable()
	controls := controlrun.New()
	llm := &desktopModel{entered: make(chan struct{}, 1)}
	tasks, err := computeragent.NewTaskRunner(computeragent.ToolConfig{
		SessionService: services.Sessions, Model: llm,
		ControlRuns: controls, RunLogDir: t.TempDir(),
		Manager: computeragent.NewManager(computeragent.ManagerConfig{ControlBin: executable}),
	})
	if err != nil {
		t.Fatal(err)
	}
	parent, _ := agent.New(agent.Config{Name: "unused"})
	parentRunner, _ := runner.New(runner.Config{AppName: "test", Agent: parent, SessionService: services.Sessions})
	const token = "0123456789abcdef0123456789abcdef"
	server, err := api.NewServer(api.Config{AppName: "test", Runner: parentRunner, DefaultModel: "fixture", Sessions: services.Sessions, InternalAPIKey: token, DefaultUserID: "local", ControlRuns: controls, ComputerTasks: map[string]*computeragent.TaskRunner{"fixture": tasks}})
	if err != nil {
		t.Fatal(err)
	}
	httpServer := httptest.NewServer(server)
	defer httpServer.Close()
	for _, tc := range []struct {
		body, auth string
		status     int
	}{
		{`{"task":"inspect"}`, "", http.StatusUnauthorized},
		{`{"task":""}`, token, http.StatusBadRequest},
		{`{"task":"inspect","extra":true}`, token, http.StatusBadRequest},
		{`{"task":"inspect"} {}`, token, http.StatusBadRequest},
		{`{"task":"inspect","model":"missing"}`, token, http.StatusServiceUnavailable},
	} {
		req, _ := http.NewRequestWithContext(ctx, http.MethodPost, httpServer.URL+"/api/computer/tasks", strings.NewReader(tc.body))
		if tc.auth != "" {
			req.Header.Set("Authorization", "Bearer "+tc.auth)
		}
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		_ = resp.Body.Close()
		if resp.StatusCode != tc.status {
			t.Fatalf("request %s: status %d, want %d", tc.body, resp.StatusCode, tc.status)
		}
	}
	client := &computerclient.Client{URL: httpServer.URL, Token: token}
	output, err := client.Run(ctx, computerclient.TaskInput{Task: "Inspect fixture window", App: "Test"})
	if err != nil {
		t.Fatal(err)
	}
	if output.Partial || output.Steps != 1 || !strings.Contains(output.Summary, "42") {
		t.Fatalf("unexpected output: %+v", output)
	}
	stored, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: output.SubagentAppName, UserID: "local", SessionID: output.SubagentSessionID})
	if err != nil || stored.Session.Events().Len() < 3 {
		t.Fatalf("missing persistent history: %v", err)
	}
	trace, err := os.ReadFile(output.TracePath)
	if err != nil {
		t.Fatalf("missing run trace: %v", err)
	}
	traceText := string(trace)
	for _, eventType := range []string{`"type":"run_start"`, `"type":"command_end"`, `"type":"model_end"`, `"type":"run_end"`} {
		if !strings.Contains(traceText, eventType) {
			t.Fatalf("missing %s in run trace: %s", eventType, traceText)
		}
	}
	runs := controls.Snapshot("local").Runs
	if len(runs) != 1 || runs[0].PID != 0 || runs[0].Status != "completed" || runs[0].Kind != computeragent.ToolName || runs[0].Step != 1 {
		t.Fatalf("desktop run did not complete cleanly in-process: %+v", runs)
	}

	serverPipe, clientPipe := net.Pipe()
	defer func() { _ = serverPipe.Close() }()
	defer func() { _ = clientPipe.Close() }()
	transportServer := &mcp.IOTransport{Reader: serverPipe, Writer: serverPipe}
	transportClient := &mcp.IOTransport{Reader: clientPipe, Writer: clientPipe}
	serverDone := make(chan error, 1)
	go func() { serverDone <- computerclient.RunMCP(ctx, client, transportServer) }()
	mcpClient, err := mcp.NewClient(&mcp.Implementation{Name: "test", Version: "1"}, nil).Connect(ctx, transportClient, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = mcpClient.Close() }()
	tools, err := mcpClient.ListTools(ctx, nil)
	if err != nil || len(tools.Tools) != 2 || tools.Tools[0].Name != "computer_agent" || tools.Tools[1].Name != "computer_status" {
		t.Fatalf("tools/list: %+v %v", tools, err)
	}
	result, err := mcpClient.CallTool(ctx, &mcp.CallToolParams{Name: "computer_agent", Arguments: map[string]any{"task": "Inspect fixture window", "model": "fixture"}})
	if err != nil || result.IsError {
		t.Fatalf("MCP call: %+v %v", result, err)
	}
	data, _ := json.Marshal(result.StructuredContent)
	if err := json.Unmarshal(data, &output); err != nil || output.Steps != 1 {
		t.Fatalf("MCP output: %s %v", data, err)
	}

	llm.block.Store(true)
	for _, stop := range []string{"cancel", "disconnect"} {
		callCtx, cancelCall := context.WithCancel(ctx)
		done := make(chan error, 1)
		go func() {
			_, err := mcpClient.CallTool(callCtx, &mcp.CallToolParams{Name: "computer_agent", Arguments: map[string]any{"task": "Wait for cancellation"}})
			done <- err
		}()
		select {
		case <-llm.entered:
		case <-ctx.Done():
			cancelCall()
			t.Fatal(ctx.Err())
		}
		if stop == "cancel" {
			cancelCall()
		} else {
			_ = clientPipe.Close()
		}
		select {
		case err := <-done:
			if err == nil {
				t.Fatal("cancelled MCP call succeeded")
			}
		case <-ctx.Done():
			cancelCall()
			t.Fatal(ctx.Err())
		}
		cancelCall()
		deadline := time.Now().Add(5 * time.Second)
		want := 3
		if stop == "disconnect" {
			want = 4
		}
		for {
			terminal := 0
			for _, run := range controls.Snapshot("local").Runs {
				if run.Status == "completed" || run.Status == "cancelled" {
					terminal++
				}
			}
			if terminal == want {
				break
			}
			if time.Now().After(deadline) {
				t.Fatalf("runner not cancelled on %s: %+v", stop, controls.Snapshot("local"))
			}
			time.Sleep(10 * time.Millisecond)
		}
	}

	select {
	case err := <-serverDone:
		if err != nil {
			t.Fatalf("disconnect should exit normally: %v", err)
		}
	case <-ctx.Done():
		t.Fatal("MCP server did not exit after disconnect")
	}

}

func TestEndpointDiscoveryAndPartialMCPResult(t *testing.T) {
	const token = "0123456789abcdef0123456789abcdef"
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "Bearer "+token {
			t.Error("missing auth")
		}
		_ = json.NewEncoder(w).Encode(computeragent.ComputerAgentOutput{Partial: true, StopReason: "timeout", Summary: "Partial evidence"})
	}))
	defer server.Close()
	dir := t.TempDir()
	cleanup, err := computerclient.Publish(dir, strings.TrimPrefix(server.URL, "http://"), token)
	if err != nil {
		t.Fatal(err)
	}
	defer cleanup()
	client := &computerclient.Client{DataDir: dir}
	output, err := client.Run(context.Background(), computerclient.TaskInput{Task: "test"})
	if err != nil || !output.Partial {
		t.Fatalf("discovery failed: %+v %v", output, err)
	}
	a, b := mcp.NewInMemoryTransports()
	ss, err := computerclient.NewMCPServer(client).Connect(context.Background(), a, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = ss.Close() }()
	cs, err := mcp.NewClient(&mcp.Implementation{Name: "test", Version: "1"}, nil).Connect(context.Background(), b, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = cs.Close() }()
	result, err := cs.CallTool(context.Background(), &mcp.CallToolParams{Name: "computer_agent", Arguments: map[string]any{"task": "test"}})
	if err != nil || !result.IsError {
		t.Fatalf("partial reported as success: %+v %v", result, err)
	}
	cleanup()
	if _, err := client.Run(context.Background(), computerclient.TaskInput{Task: "test"}); err == nil {
		t.Fatal("missing endpoint accepted")
	}
	for _, address := range []string{"https://localhost", "http://example.com", "http://localhost/?token=x", "http://user:pass@localhost"} {
		client := &computerclient.Client{URL: address, Token: token}
		if _, err := client.Run(context.Background(), computerclient.TaskInput{Task: "test"}); err == nil {
			t.Fatalf("unsafe URL accepted: %s", address)
		}
	}
}
