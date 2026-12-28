package harness

import (
	"bytes"
	"context"
	"encoding/json"
	"iter"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/channels/weixin"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/weixinstate"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func TestHybridScheduleRunnerLocalMirrorsEventsToRunEventsEndpoint(t *testing.T) {
	services, err := tukaruntime.NewPersistentServices(t.Context(), filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	service := services.Sessions
	partialSent := make(chan struct{})
	releaseRun := make(chan struct{})
	fail := false
	fakeAgent, err := agent.New(agent.Config{
		Name: "schedule_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				if fail {
					yield(nil, context.DeadlineExceeded)
					return
				}
				partial := session.NewEvent(ctx, ctx.InvocationID())
				partial.Author = "schedule_agent"
				partial.LLMResponse = model.LLMResponse{
					Content: genai.NewContentFromText("正在生成早报", genai.RoleModel),
					Partial: true,
				}
				if !yield(partial, nil) {
					return
				}
				close(partialSent)
				<-releaseRun
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "schedule_agent"
				final.LLMResponse = model.LLMResponse{
					Content:      genai.NewContentFromText("今日早报完成", genai.RoleModel),
					TurnComplete: true,
				}
				yield(final, nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	adkRunner, err := runner.New(runner.Config{
		AppName: "tuka", Agent: fakeAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}

	internalKey := strings.Repeat("k", api.MinimumInternalAPIKeyBytes)
	server, err := api.NewServer(api.Config{
		AppName:        "tuka",
		Sessions:       service,
		Runtimes:       map[string]api.ModelRuntime{"grok": {Runner: adkRunner}},
		DefaultModel:   "grok",
		InternalAPIKey: internalKey,
		DefaultUserID:  "local",
	})
	if err != nil {
		t.Fatal(err)
	}

	schedRunner := &hybridScheduleRunner{
		appName:      "tuka",
		sessions:     service,
		runtimes:     map[string]api.ModelRuntime{"grok": {Runner: adkRunner}},
		defaultModel: "grok",
	}
	schedRunner.SetRunObserver(server.ObserveChannelRun)

	type runResult struct {
		sessionID string
		err       error
	}
	done := make(chan runResult, 1)
	go func() {
		sid, runErr := schedRunner.RunScheduled(context.Background(), "test", "local", "", "早报", "早报 12-15 09", "总结今天行情")
		done <- runResult{sessionID: sid, err: runErr}
	}()

	select {
	case <-partialSent:
	case <-time.After(3 * time.Second):
		t.Fatal("scheduled run did not emit partial event")
	}

	listResp, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: "local"})
	if err != nil || len(listResp.Sessions) != 1 {
		t.Fatalf("sessions = %v err = %v", listResp, err)
	}
	sid := listResp.Sessions[0].ID()

	req := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/"+sid+"/run_events", nil)
	req.Header.Set("Authorization", "Bearer "+internalKey)
	rec := httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("run_events status=%d body=%s", rec.Code, rec.Body.String())
	}
	var snapshot struct {
		Events     []api.EventView `json:"events"`
		NextCursor uint64          `json:"nextCursor"`
		Running    bool            `json:"running"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &snapshot); err != nil {
		t.Fatal(err)
	}
	if !snapshot.Running || len(snapshot.Events) != 2 {
		t.Fatalf("live snapshot = %#v", snapshot)
	}
	if snapshot.Events[0].Author != "user" || snapshot.Events[0].ID == "" ||
		len(snapshot.Events[0].Parts) == 0 || !strings.Contains(snapshot.Events[0].Parts[0].Text, "早报") {
		t.Fatalf("expected backfilled user prompt event first, got %#v", snapshot.Events[0])
	}
	if !snapshot.Events[1].Partial || len(snapshot.Events[1].Parts) == 0 || snapshot.Events[1].Parts[0].Text != "正在生成早报" {
		t.Fatalf("expected live partial event second, got %#v", snapshot.Events[1])
	}

	deleteReq := httptest.NewRequest(http.MethodDelete, "/api/chat/sessions/"+sid, nil)
	deleteReq.Header.Set("Authorization", "Bearer "+internalKey)
	deleteRec := httptest.NewRecorder()
	server.ServeHTTP(deleteRec, deleteReq)
	close(releaseRun)
	if deleteRec.Code != http.StatusConflict || !strings.Contains(deleteRec.Body.String(), "session_busy") {
		t.Errorf("delete active scheduled session: status=%d body=%s", deleteRec.Code, deleteRec.Body.String())
	}
	select {
	case res := <-done:
		if res.err != nil || res.sessionID != sid {
			t.Fatalf("run result = %#v want sid=%q", res, sid)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("scheduled run did not finish")
	}

	t.Run("auxiliary Weixin cooldown only warns", func(t *testing.T) {
		acct := weixinstate.Account{OwnerUserID: "local", AccountID: "bot", ILinkUserID: "peer", BotToken: "fixture", PausedUntil: time.Now().Add(time.Hour)}
		if err := services.WeixinState.SaveAccount(t.Context(), acct); err != nil {
			t.Fatal(err)
		}
		wx, err := weixin.New(weixin.Config{AppName: "tuka", Sessions: service, State: services.WeixinState})
		if err != nil {
			t.Fatal(err)
		}
		mirror := hybridScheduleRunner{appName: "tuka", sessions: service, weixin: wx}
		var log bytes.Buffer
		old := slog.Default()
		defer slog.SetDefault(old)
		slog.SetDefault(slog.New(slog.NewTextHandler(&log, nil)))
		mirror.pushWeixinFromSession(t.Context(), "local", "早报", sid)
		if !strings.Contains(log.String(), "WARN") || !strings.Contains(log.String(), "-14") {
			t.Fatal(log.String())
		}
	})
	// No UI is listening during the failure. Loading the session must still
	// recover the classified error, not just a stopped run with no reply.
	fail = true
	failedID, err := schedRunner.RunScheduled(t.Context(), "test", "local", "", "早报", "", "模拟失败")
	if err == nil || failedID == "" {
		t.Fatalf("expected a failed scheduled turn, got %q: %v", failedID, err)
	}
	req = httptest.NewRequest(http.MethodGet, "/api/chat/sessions/"+failedID, nil)
	req.Header.Set("Authorization", "Bearer "+internalKey)
	rec = httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	var detail struct {
		Running      bool           `json:"running"`
		LastRunError *api.ErrorView `json:"lastRunError"`
	}
	if rec.Code != http.StatusOK || json.Unmarshal(rec.Body.Bytes(), &detail) != nil ||
		detail.Running || detail.LastRunError == nil || detail.LastRunError.Code != "timeout" {
		t.Fatalf("failed schedule recovery: %d %s", rec.Code, rec.Body)
	}
}
