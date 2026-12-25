package api

import (
	"context"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

// One offline runner shared by the platform UI tests. Its shell-named fixture
// only writes fixed bytes and waits for cancellation; it cannot run commands.
func TestAsyncNativeClientFixture(t *testing.T) {
	dir := os.Getenv("TUKA_ASYNC_FIXTURE_DIR")
	if dir == "" {
		t.Skip("requires native clients")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Minute)
	defer cancel()
	svc, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "fixture.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	hub := NewEventHub()
	defer hub.Close()
	m := asynctask.New(svc.DB(), svc.Sessions, hub.PublishAsyncTask)
	if err = m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(context.Background())
	sh, err := functiontool.New(functiontool.Config{Name: "shell", Description: "fixture"}, func(c agent.Context, in struct{}) (map[string]any, error) {
		return asynctask.Start(c, "shell", in, 0, nil, func(bg context.Context, capture *asynctask.Capture) (asynctask.Result, error) {
			capture.Limit(4096)
			capture.Started()
			io.WriteString(capture.Writer(false), "READY-native")
			io.WriteString(capture.Writer(true), "fixture-stderr")
			<-bg.Done()
			return asynctask.Result{}, bg.Err()
		})
	})
	if err != nil {
		t.Fatal(err)
	}
	a, err := agentapp.New(agentapp.Config{Model: &adkbridge.Bridge{Backend: &shellTaskBackend{metadataLoopBackend: metadataLoopBackend{rounds: 1}, args: `{}`}, DefaultModel: "fixture"}, Tools: []tool.Tool{sh}})
	if err != nil {
		t.Fatal(err)
	}
	s := serverWithAgent(t, a, svc.Sessions, func(c *Config) {
		c.DefaultModel = "fixture"
		c.DefaultUserID = "local"
		c.InternalAPIKey = strings.Repeat("q", 32)
		c.Events = hub
		c.Async = m
		c.WorkspaceDir = t.TempDir()
		c.DaemonContext = ctx
	})
	if _, err := svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "local", SessionID: "chat"}); err != nil {
		t.Fatal(err)
	}
	mux := http.NewServeMux()
	for _, route := range []string{"GET /api/chat/capabilities", "GET /api/chat/events", "POST /api/chat/run_sse", "GET /api/chat/sessions/chat/async-tasks", "GET /api/chat/sessions/chat/async-tasks/{id}/output", "POST /api/chat/sessions/chat/async-tasks/{id}/cancel"} {
		mux.Handle(route, s)
	}
	srv := httptest.NewServer(mux)
	defer srv.Close()
	defer srv.CloseClientConnections()
	port := srv.Listener.Addr().(*net.TCPAddr).Port
	if err = os.WriteFile(filepath.Join(dir, "port"), []byte(fmt.Sprint(port)), 0600); err != nil {
		t.Fatal(err)
	}
	for {
		select {
		case <-ctx.Done():
			return
		case <-time.After(250 * time.Millisecond):
			if _, err = os.Stat(filepath.Join(dir, "done")); err == nil {
				return
			}
		}
	}
}
