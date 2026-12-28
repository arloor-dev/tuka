package api

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"iter"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

// Model-level fixture: both the reference runner and the native harness must
// build the request, stream the preview and persist the final answer.
type nativeQueueModel struct{}

func (nativeQueueModel) Name() string                     { return "native-queue" }
func (nativeQueueModel) Capabilities() model.Capabilities { return model.Capabilities{} }
func (nativeQueueModel) GenerateContent(ctx context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		if len(req.Contents) == 0 {
			yield(nil, fmt.Errorf("missing queue input"))
			return
		}
		last := req.Contents[len(req.Contents)-1]
		if last == nil || len(last.Parts) == 0 {
			yield(nil, fmt.Errorf("empty queue input"))
			return
		}
		prompt := last.Parts[len(last.Parts)-1].Text
		reply := "done"
		switch {
		case prompt == "hold" || prompt == "steer-hold":
			<-ctx.Done()
			return
		case prompt == "stream-fast":
			for _, chunk := range []string{"chunk-1 ", "chunk-2 "} {
				if !yield(&model.LLMResponse{Partial: true, Content: genai.NewContentFromText(chunk, genai.RoleModel)}, nil) {
					return
				}
				select {
				case <-ctx.Done():
					return
				case <-time.After(60 * time.Millisecond):
				}
			}
			reply = "chunk-1 chunk-2 done"
		case strings.HasPrefix(prompt, "steer:"):
			reply = "steered:" + strings.TrimPrefix(prompt, "steer:")
		}
		yield(&model.LLMResponse{TurnComplete: true, Content: genai.NewContentFromText(reply, genai.RoleModel)}, nil)
	}
}

// Only a loopback test process. Never expose production routes, credentials,
// models or tools. The separate file rendezvous is not part of the API.
func TestSessionRunNativeFixture(t *testing.T) {
	dir := os.Getenv("TUKA_RUN_FIXTURE_DIR")
	if dir == "" {
		t.Skip("requires isolated native harness")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 14*time.Minute)
	defer cancel()
	db, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "fixture.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "")
	hub := NewEventHub()
	defer hub.Close()
	steer := hitl.NewSteerBroker()
	fake, err := agentapp.New(agentapp.Config{Name: "fixture", Model: nativeQueueModel{}})
	if err != nil {
		t.Fatal(err)
	}
	var secret [32]byte
	if _, err = rand.Read(secret[:]); err != nil {
		t.Fatal(err)
	}
	token := hex.EncodeToString(secret[:])
	s := serverWithAgent(t, fake, db.Sessions, func(cfg *Config) {
		cfg.InternalAPIKey = token
		cfg.DefaultUserID = "local"
		cfg.SessionLookup = db.Catalog
		cfg.SessionCatalog = db.Catalog
		cfg.Events = hub
		cfg.Steer = steer
		cfg.SessionRuns = c
		cfg.EnableSessionRuns = true
		cfg.WorkspaceDir = t.TempDir()
		cfg.DaemonContext = ctx
	})
	fixtureSubmission(t, s, "local", "before-create", RunInput{Message: "recover me"})
	end, err := s.StartSessionRuns(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer end()
	if _, err = db.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "local", SessionID: "chat", State: map[string]any{"title": "fixture"}}); err != nil {
		t.Fatal(err)
	}
	if os.Getenv("TUKA_RUN_SEED") == "1" {
		for _, message := range []string{"hold", "queued"} {
			r := httptest.NewRequest("POST", "/api/chat/submissions", strings.NewReader(fmt.Sprintf(`{"operationId":%q,"issuedAt":%d,"sessionId":"chat","historyEpoch":0,"message":%q}`, message, time.Now().UnixMilli(), message)))
			r.Header.Set("Authorization", "Bearer "+token)
			w := httptest.NewRecorder()
			s.ServeHTTP(w, r)
			if w.Code != 202 {
				t.Fatalf("seed: %d", w.Code)
			}
		}
	}
	mux := http.NewServeMux()
	for _, route := range []string{
		"GET /api/chat/sessions",
		"GET /api/chat/sessions/{sid}",
		"GET /api/chat/questions",
		"GET /api/chat/capabilities",
		"GET /api/chat/events",
		"POST /api/chat/submissions",
		"GET /api/chat/pending-sessions",
		"GET /api/chat/operations/{op}",
		"POST /api/chat/operations/{op}/cancel",
		"GET /api/chat/sessions/{sid}/run-state",
		"GET /api/chat/sessions/{sid}/run_events",
		"GET /api/chat/sessions/{sid}/run-stream",
		"POST /api/chat/sessions/{sid}/queue-actions",
		"POST /api/chat/sessions/{sid}/steer",
		"POST /api/chat/sessions/{sid}/cancel",
		"POST /api/chat/sessions/{sid}/compact",
		"POST /api/chat/sessions/{sid}/rollback",
		"GET /api/chat/sessions/{sid}/side-chats",
		"POST /api/chat/sessions/{sid}/side-chats",
		"PATCH /api/chat/sessions/{sid}",
		"DELETE /api/chat/sessions/{sid}",
	} {
		mux.Handle(route, s)
	}
	srv := httptest.NewServer(mux)
	defer srv.Close()
	defer srv.CloseClientConnections()
	b, _ := json.Marshal(map[string]any{"port": srv.Listener.Addr().(*net.TCPAddr).Port, "token": token})
	if err = os.WriteFile(filepath.Join(dir, "handoff.tmp"), b, 0600); err != nil {
		t.Fatal(err)
	}
	if err = os.Rename(filepath.Join(dir, "handoff.tmp"), filepath.Join(dir, "handoff")); err != nil {
		t.Fatal(err)
	}
	defer os.Remove(filepath.Join(dir, "handoff"))
	tick := time.NewTicker(100 * time.Millisecond)
	defer tick.Stop()
	for {
		select {
		case <-ctx.Done():
			t.Fatal("fixture timed out")
		case <-tick.C:
			if _, err = os.Stat(filepath.Join(dir, "done")); err == nil {
				return
			}
		}
	}
}
