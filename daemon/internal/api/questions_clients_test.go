package api

import (
	"context"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/hitl"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
)

// Opt-in interoperability fixture: only loopback, dedicated DB, fake model,
// ask_user and the three question/chat routes; no real daemon tools or keys.
func TestQuestionClientFixture(t *testing.T) {
	dir := os.Getenv("TUKA_HITL_FIXTURE_DIR")
	if dir == "" {
		t.Skip("requires native clients")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Minute)
	defer cancel()
	sv, err := rt.NewPersistentServices(ctx, filepath.Join(dir, "fixture.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()
	b := hitl.NewBroker()
	b.Store = hitl.NewStore(sv.DB(), sv.ReadDB(), "fixture", sv.Sessions)
	ask, err := tools.NewAskUserTool(b)
	if err != nil {
		t.Fatal(err)
	}
	m := &askUserTestModel{}
	rows, err := b.Store.Records(ctx, "local", "")
	if err != nil {
		t.Fatal(err)
	}
	if len(rows) > 0 {
		m.step.Store(1)
	}
	a, err := agentapp.New(agentapp.Config{Model: m, Tools: []tool.Tool{ask}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{Agent: a, AppName: "fixture", SessionService: sv.Sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	s, err := NewServer(Config{Runner: r, Sessions: sv.Sessions, AppName: "fixture", Questions: b, DefaultUserID: "local", InternalAPIKey: strings.Repeat("q", 32), WorkspaceDir: dir, DaemonContext: ctx})
	if err != nil {
		t.Fatal(err)
	}
	ln, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	mux := http.NewServeMux()
	for _, route := range []string{"POST /api/chat/run_sse", "GET /api/chat/questions", "GET /api/chat/sessions/{sid}", "POST /api/chat/sessions/{sid}/questions/{qid}/answer"} {
		mux.Handle(route, s)
	}
	srv := &http.Server{Handler: mux, ReadHeaderTimeout: 3 * time.Second}
	defer srv.Close()
	done := make(chan struct{})
	go func() { defer close(done); s.RunQuestionContinuations(ctx) }()
	defer func() { cancel(); <-done }()
	if err = os.WriteFile(filepath.Join(dir, "port"), []byte(strings.Split(ln.Addr().String(), ":")[1]), 0600); err != nil {
		t.Fatal(err)
	}
	go func() { <-ctx.Done(); srv.Close() }()
	if err = srv.Serve(ln); err != http.ErrServerClosed {
		t.Fatal(err)
	}
}
