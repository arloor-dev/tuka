package harness

import (
	"context"
	"encoding/json"
	"iter"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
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
		sid, runErr := schedRunner.RunScheduled(context.Background(), "local", "", "早报", "早报 12-15 09", "总结今天行情")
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

	// No UI is listening during the failure. Loading the session must still
	// recover the classified error, not just a stopped run with no reply.
	fail = true
	failedID, err := schedRunner.RunScheduled(t.Context(), "local", "", "早报", "", "模拟失败")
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

type scheduleMetricsBackend struct {
	deltaSent  chan struct{}
	releaseRun chan struct{}
}

func (b *scheduleMetricsBackend) ID() string                  { return "schedule-test" }
func (b *scheduleMetricsBackend) Kind() tukamodel.BackendKind { return tukamodel.BackendLLM }
func (b *scheduleMetricsBackend) DiscoverModels(context.Context) ([]tukamodel.ModelDescriptor, error) {
	return nil, nil
}
func (b *scheduleMetricsBackend) Capabilities(context.Context, string) (tukamodel.Capabilities, error) {
	return tukamodel.Capabilities{Streaming: true}, nil
}
func (b *scheduleMetricsBackend) Stream(context.Context, tukamodel.Request) (tukamodel.EventStream, error) {
	return func(yield func(tukamodel.StreamEvent, error) bool) {
		if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, Delta: "scheduled streaming output"}, nil) {
			return
		}
		close(b.deltaSent)
		<-b.releaseRun
		usage := contracts.TokenUsage{InputTokens: 10, OutputTokens: 20, TotalTokens: 30}
		if !yield(tukamodel.StreamEvent{Type: tukamodel.EventUsage, Usage: &usage}, nil) {
			return
		}
		yield(tukamodel.StreamEvent{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}}, nil)
	}, nil
}

func TestHybridScheduleRunnerPropagatesLiveMetricsToRunEvents(t *testing.T) {
	services, err := tukaruntime.NewPersistentServices(t.Context(), filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	service := services.Sessions

	deltaSent := make(chan struct{})
	releaseRun := make(chan struct{})
	bridge := &adkbridge.Bridge{
		Backend:      &scheduleMetricsBackend{deltaSent: deltaSent, releaseRun: releaseRun},
		DefaultModel: "sched-model",
		Role:         "main",
	}
	fakeAgent, err := agent.New(agent.Config{
		Name: "schedule_metrics_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				req := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("ping", genai.RoleUser)}}
				for resp, err := range bridge.GenerateContent(ctx, req, true) {
					if err != nil {
						yield(nil, err)
						return
					}
					ev := session.NewEvent(ctx, ctx.InvocationID())
					ev.Author = "schedule_metrics_agent"
					ev.LLMResponse = *resp
					if !yield(ev, nil) {
						return
					}
				}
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
	internalKey := strings.Repeat("m", api.MinimumInternalAPIKeyBytes)
	server, err := api.NewServer(api.Config{
		AppName:        "tuka",
		Sessions:       service,
		Runtimes:       map[string]api.ModelRuntime{"grok": {Runner: adkRunner, MainLLM: bridge}},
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
		runtimes:     map[string]api.ModelRuntime{"grok": {Runner: adkRunner, MainLLM: bridge}},
		defaultModel: "grok",
	}
	schedRunner.SetRunObserver(server.ObserveChannelRun)

	done := make(chan error, 1)
	go func() {
		_, runErr := schedRunner.RunScheduled(context.Background(), "local", "", "早报", "早报", "总结")
		done <- runErr
	}()

	select {
	case <-deltaSent:
	case <-time.After(3 * time.Second):
		t.Fatal("scheduled bridge did not emit delta")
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
	var snapshot struct {
		Running     bool                      `json:"running"`
		LiveMetrics *contracts.LiveLLMMetrics `json:"liveMetrics"`
	}
	if rec.Code != http.StatusOK || json.Unmarshal(rec.Body.Bytes(), &snapshot) != nil {
		t.Fatalf("run_events failed: %d %s", rec.Code, rec.Body.String())
	}
	if !snapshot.Running || snapshot.LiveMetrics == nil || snapshot.LiveMetrics.Phase != "text" {
		t.Fatalf("expected liveMetrics phase=text via ObserveChannelRun, got %+v", snapshot)
	}

	close(releaseRun)
	select {
	case runErr := <-done:
		if runErr != nil {
			t.Fatalf("RunScheduled: %v", runErr)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("scheduled run did not finish")
	}
}
