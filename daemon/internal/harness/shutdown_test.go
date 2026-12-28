package harness

import (
	"bufio"
	"bytes"
	"context"
	"io"
	"iter"
	"log/slog"
	"net/http"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/terminal"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
)

func TestAppShutdownWithOpenStreams(t *testing.T) {
	const appName = "shutdown_test"
	runStarted := make(chan struct{})
	fake, err := agent.New(agent.Config{
		Name: "blocking_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				close(runStarted)
				<-ctx.Done()
				yield(nil, ctx.Err())
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	sessions := session.InMemoryService()
	run, err := runner.New(runner.Config{
		AppName: appName, Agent: fake, SessionService: sessions, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}

	const token = "shutdown-test-token-123456789012345"
	apiCtx, cancelAPI := context.WithCancel(t.Context())
	defer cancelAPI()
	eventsHub := api.NewEventHub()
	server, err := api.NewServer(api.Config{
		AppName: appName, Runner: run, Sessions: sessions,
		InternalAPIKey: token, DefaultUserID: "local", Events: eventsHub,
		DaemonContext: apiCtx,
		FeishuStatus:  func() (string, string) { return "disabled", "" },
	})
	if err != nil {
		t.Fatal(err)
	}

	// Keep a request open whose only exit is cancellation of the HTTP base context.
	mux := http.NewServeMux()
	mux.Handle("/", server)
	mux.HandleFunc("GET /wait-for-shutdown", func(w http.ResponseWriter, r *http.Request) {
		w.(http.Flusher).Flush()
		<-r.Context().Done()
	})
	ready := make(chan string, 1)
	app := &App{
		Addr: "127.0.0.1:0", Handler: mux, AppName: appName, logger: slog.Default(),
		eventHub: eventsHub, cancelAPIRuns: cancelAPI,
		onReady: func(addr string) { ready <- addr },
	}
	defer app.Close(t.Context())
	resourcesClosed := false
	app.addCloser(func(context.Context) { resourcesClosed = true })

	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	stopped := make(chan error, 1)
	go func() { stopped <- app.Run(ctx) }()

	var addr string
	select {
	case addr = <-ready:
	case err := <-stopped:
		t.Fatalf("App.Run exited before listening: %v", err)
	case <-time.After(5 * time.Second):
		t.Fatal("daemon did not start")
	}
	client := &http.Client{Timeout: 5 * time.Second}
	open := func(method, path, body string) *bufio.Reader {
		t.Helper()
		req, err := http.NewRequestWithContext(t.Context(), method, "http://"+addr+path, strings.NewReader(body))
		if err != nil {
			t.Fatal(err)
		}
		req.Header.Set("Authorization", "Bearer "+token)
		req.Header.Set("Content-Type", "application/json")
		resp, err := client.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = resp.Body.Close() })
		if resp.StatusCode != http.StatusOK {
			t.Fatalf("%s returned %s", path, resp.Status)
		}
		return bufio.NewReader(resp.Body)
	}

	events := open(http.MethodGet, "/api/chat/events", "")
	if line, err := events.ReadString('\n'); err != nil || line != "event: feishu_status\n" {
		t.Fatalf("initial SSE frame: %q, %v", line, err)
	}
	open(http.MethodGet, "/wait-for-shutdown", "")
	open(http.MethodPost, "/api/chat/run_sse", `{"message":"hello"}`)
	select {
	case <-runStarted:
	case <-time.After(5 * time.Second):
		t.Fatal("chat run did not start")
	}

	const limit = 750 * time.Millisecond
	start := time.Now()
	cancel()
	select {
	case err := <-stopped:
		if err != nil {
			t.Fatalf("App.Run shutdown: %v", err)
		}
	case <-time.After(limit):
		t.Fatal("App.Run did not shut down with streams still connected")
	}
	if _, err := io.Copy(io.Discard, events); err != nil {
		t.Fatalf("global event stream ended with %v, want EOF", err)
	}
	closeCtx, cancelClose := context.WithTimeout(context.Background(), limit)
	defer cancelClose()
	app.Close(closeCtx)
	if !resourcesClosed {
		t.Fatal("App.Close did not run resource cleanup")
	}
	elapsed := time.Since(start)
	if elapsed >= limit {
		t.Fatalf("daemon shutdown and cleanup took %v", elapsed)
	}
	t.Logf("daemon shutdown and cleanup took %v", elapsed)
}

func TestTerminalShutdownDrainsHTTPBeforeCancel(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("uses a Unix PTY fixture")
	}
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	m := terminal.NewManager(terminal.Options{Command: []string{"/bin/cat"}})
	defer m.CloseAll(t.Context())
	s, err := m.Create(root, "test", terminal.Size{Cols: 80, Rows: 24})
	if err != nil {
		t.Fatal(err)
	}
	key := strings.Repeat("t", 64)
	server, err := api.NewServer(api.Config{
		AppName: "test", Sessions: session.InMemoryService(), Terminals: m,
		InternalAPIKey: key, DefaultUserID: "local", Headless: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	ready := make(chan string, 1)
	app := &App{Handler: server, Addr: "127.0.0.1:0", logger: slog.Default(), terminals: m, onReady: func(addr string) { ready <- addr }}
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	stopped := make(chan error, 1)
	go func() { stopped <- app.Run(ctx) }()
	var addr string
	select {
	case addr = <-ready:
	case err := <-stopped:
		t.Fatal(err)
	case <-time.After(5 * time.Second):
		t.Fatal("startup timeout")
	}
	client := http.Client{Timeout: 5 * time.Second}
	req, err := http.NewRequestWithContext(t.Context(), "GET", "http://"+addr+"/api/chat/terminals/"+s.Info().ID+"/stream", nil)
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Authorization", "Tuka-Instance "+key)
	req.Header.Set("X-Terminal-Protocol", "2")
	resp, err := client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	cancel()
	data, err := io.ReadAll(resp.Body)
	if err != nil || !bytes.HasSuffix(data, []byte(`"reason":"daemon_shutdown"}`)) {
		t.Fatalf("missing terminal shutdown frame: status %d, err %v", resp.StatusCode, err)
	}
	select {
	case err := <-stopped:
		if err != nil || len(m.List()) != 0 {
			t.Fatalf("shutdown: %v", err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("terminal stalled shutdown")
	}
}
