package api

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/genai"
)

type stubManualSummarizer struct {
	fn func(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error)
}

func (s stubManualSummarizer) SummarizeEvents(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	return s.fn(ctx, events)
}

func appendDialogueTurn(t *testing.T, ctx context.Context, svc session.Service, sess session.Session, userText, modelText string) {
	t.Helper()
	u := session.NewEvent(ctx, "inv-"+userText)
	u.Author = "user"
	u.Content = genai.NewContentFromText(userText, genai.RoleUser)
	if err := svc.AppendEvent(ctx, sess, u); err != nil {
		t.Fatal(err)
	}
	m := session.NewEvent(ctx, "inv-"+userText)
	m.Author = "tuka"
	m.Content = genai.NewContentFromText(modelText, genai.RoleModel)
	if err := svc.AppendEvent(ctx, sess, m); err != nil {
		t.Fatal(err)
	}
}

func TestManualCompactionLifecycleAndGuards(t *testing.T) {
	ctx := context.Background()
	services, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	started := make(chan struct{})
	releaseSummary := make(chan struct{})
	summarizer := stubManualSummarizer{
		fn: func(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
			select {
			case <-started:
			default:
				close(started)
			}
			select {
			case <-releaseSummary:
			case <-ctx.Done():
				return compaction.SummarizeResult{}, ctx.Err()
			}
			return compaction.SummarizeResult{
				Content: genai.NewContentFromText("Conversation Language: Simplified Chinese\n\nManual checkpoint summary.", genai.RoleUser),
			}, nil
		},
	}

	compactor := contextcompact.NewManualCompactor(contextcompact.ManualCompactorConfig{
		Sessions: services.Sessions,
		ResolveModel: func(context.Context, session.Session) (contextcompact.IdleModelTarget, bool) {
			return contextcompact.IdleModelTarget{
				Provider:   "openai",
				Summarizer: summarizer,
				Estimate: func(_ context.Context, events []*session.Event) (int, error) {
					if len(events) == 1 && events[0].Actions.Compaction != nil {
						return 1200, nil
					}
					return 15000, nil
				},
			}, true
		},
	})

	eventsHub := NewEventHub()
	defer eventsHub.Close()
	steer := hitl.NewSteerBroker()
	server, _ := testServer(t, func(c *Config) {
		c.Sessions = services.Sessions
		c.SessionLookup = services.Catalog
		c.ManualCompaction = compactor
		c.Events = eventsHub
		c.Steer = steer
		c.MaxConcurrentRuns = 1
	})

	// Capabilities advertise manualCompaction.
	capReq := httptest.NewRequest(http.MethodGet, "/api/chat/capabilities", nil)
	setTestIdentity(capReq, "owner")
	capW := httptest.NewRecorder()
	server.ServeHTTP(capW, capReq)
	if capW.Code != http.StatusOK || !strings.Contains(capW.Body.String(), `"manualCompaction":true`) {
		t.Fatalf("capabilities unexpected: %d %s", capW.Code, capW.Body.String())
	}

	// Empty session cannot be compacted.
	created, err := services.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	emptyReq := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/chat/compact", nil)
	setTestIdentity(emptyReq, "owner")
	emptyW := httptest.NewRecorder()
	server.ServeHTTP(emptyW, emptyReq)
	if emptyW.Code != http.StatusConflict || !strings.Contains(emptyW.Body.String(), `"nothing_to_compact"`) {
		t.Fatalf("empty compact want 409 nothing_to_compact, got %d %s", emptyW.Code, emptyW.Body.String())
	}

	// Add one dialogue turn.
	appendDialogueTurn(t, ctx, services.Sessions, created.Session, "请分析日志", "已完成分析")

	before := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/chat", nil)
	setTestIdentity(before, "owner")
	beforeW := httptest.NewRecorder()
	server.ServeHTTP(beforeW, before)
	if !strings.Contains(beforeW.Body.String(), `"canCompact":true`) {
		t.Fatal("new dialogue should be compactable")
	}

	// A storage reservation without a registered stream must not admit steering.
	guard := services.Sessions.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
	})
	release, ok := guard.AcquireRun("tuka", "owner", "chat", func() {})
	if !ok {
		t.Fatal("acquire run")
	}
	early := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/chat/steer", strings.NewReader(`{"message":"early"}`))
	setTestIdentity(early, "owner")
	earlyW := httptest.NewRecorder()
	server.ServeHTTP(earlyW, early)
	release()
	if earlyW.Code != http.StatusConflict || len(steer.Pending("owner", "chat")) != 0 {
		t.Fatal("steer admitted without a stream")
	}

	// Stranger cannot compact owner's session.
	strangerReq := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/chat/compact", nil)
	setTestIdentity(strangerReq, "stranger")
	strangerW := httptest.NewRecorder()
	server.ServeHTTP(strangerW, strangerReq)
	if strangerW.Code != http.StatusNotFound {
		t.Fatalf("stranger compact want 404, got %d %s", strangerW.Code, strangerW.Body.String())
	}

	// Manual summaries share the normal run budget, without leaking the session lock on a 429.
	releaseSlot, _, ok := server.admit.tryAcquire(time.Now())
	if !ok {
		t.Fatal("reserve global run slot")
	}
	limited := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/chat/compact", nil)
	setTestIdentity(limited, "owner")
	limitedW := httptest.NewRecorder()
	server.ServeHTTP(limitedW, limited)
	releaseSlot()
	if limitedW.Code != http.StatusTooManyRequests || limitedW.Header().Get("Retry-After") == "" {
		t.Fatalf("expected 429 with retry hint, got %d", limitedW.Code)
	}

	// Trigger manual compaction -> 202 Accepted.
	req := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/chat/compact", nil)
	setTestIdentity(req, "owner")
	w := httptest.NewRecorder()
	server.ServeHTTP(w, req)
	if w.Code != http.StatusAccepted {
		t.Fatalf("compact want 202, got %d %s", w.Code, w.Body.String())
	}
	if !strings.Contains(w.Body.String(), `"status":"compacting"`) {
		t.Fatalf("unexpected 202 payload: %s", w.Body.String())
	}

	select {
	case <-started:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for summarizer start")
	}

	if release, _, ok := server.admit.tryAcquire(time.Now()); ok {
		release()
		t.Fatal("manual summarizer did not hold the shared run slot")
	}

	// Concurrent compact while running -> 409 session_busy.
	busyReq := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/chat/compact", nil)
	setTestIdentity(busyReq, "owner")
	busyW := httptest.NewRecorder()
	server.ServeHTTP(busyW, busyReq)
	if busyW.Code != http.StatusConflict {
		t.Fatalf("busy compact want 409, got %d %s", busyW.Code, busyW.Body.String())
	}

	// Steer during manual compaction -> 409 compacting.
	steerReq := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/chat/steer", strings.NewReader(`{"message":"hello"}`))
	setTestIdentity(steerReq, "owner")
	steerW := httptest.NewRecorder()
	server.ServeHTTP(steerW, steerReq)
	if steerW.Code != http.StatusConflict || !strings.Contains(steerW.Body.String(), `"compacting"`) {
		t.Fatalf("steer during compaction want 409 compacting, got %d %s", steerW.Code, steerW.Body.String())
	}

	// run_events reports live compacting status.
	evReq := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/chat/run_events?cursor=0", nil)
	setTestIdentity(evReq, "owner")
	evW := httptest.NewRecorder()
	server.ServeHTTP(evW, evReq)
	if evW.Code != http.StatusOK || !strings.Contains(evW.Body.String(), `"running":true`) || !strings.Contains(evW.Body.String(), `"trigger":"manual"`) {
		t.Fatalf("run_events unexpected: %d %s", evW.Code, evW.Body.String())
	}

	// Release summarizer and wait for completion.
	close(releaseSummary)
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		if !server.sessionRunning("owner", "chat") {
			break
		}
		time.Sleep(15 * time.Millisecond)
	}
	if server.sessionRunning("owner", "chat") {
		t.Fatal("manual compaction did not finish in time")
	}

	if release, _, ok := server.admit.tryAcquire(time.Now()); !ok {
		t.Fatal("run slot not released after compaction")
	} else {
		release()
	}

	// Stored session contains persisted manual compaction event.
	getReq := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/chat", nil)
	setTestIdentity(getReq, "owner")
	getW := httptest.NewRecorder()
	server.ServeHTTP(getW, getReq)
	if getW.Code != http.StatusOK {
		t.Fatalf("get session failed: %d %s", getW.Code, getW.Body.String())
	}
	var detail struct {
		Events []EventView `json:"events"`
	}
	if err := json.Unmarshal(getW.Body.Bytes(), &detail); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(getW.Body.String(), `"canCompact":false`) {
		t.Fatal("checkpoint without a retained tail should not be compactable")
	}
	var foundManual bool
	for _, ev := range detail.Events {
		for _, p := range ev.Parts {
			if p.Type == "compaction" && p.Status == contracts.CompactionStatusCompleted {
				rec, _ := p.Result.(map[string]any)
				if rec["trigger"] == contracts.CompactionTriggerManual && rec["budgetBefore"] == float64(15000) && rec["budgetAfter"] == float64(1200) {
					foundManual = true
				}
			}
		}
	}
	if !foundManual {
		t.Fatalf("persisted manual compaction event not found in %s", getW.Body.String())
	}

	// Compacting again immediately with no new dialogue returns 409 nothing_to_compact.
	againReq := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/chat/compact", nil)
	setTestIdentity(againReq, "owner")
	againW := httptest.NewRecorder()
	server.ServeHTTP(againW, againReq)
	if againW.Code != http.StatusConflict || !strings.Contains(againW.Body.String(), `"nothing_to_compact"`) {
		t.Fatalf("second compact want 409 nothing_to_compact, got %d %s", againW.Code, againW.Body.String())
	}
}

func TestManualCompactionCanBeCancelled(t *testing.T) {
	ctx := context.Background()
	services, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	started := make(chan struct{})
	summarizer := stubManualSummarizer{
		fn: func(ctx context.Context, _ []*session.Event) (compaction.SummarizeResult, error) {
			close(started)
			<-ctx.Done()
			return compaction.SummarizeResult{}, ctx.Err()
		},
	}
	compactor := contextcompact.NewManualCompactor(contextcompact.ManualCompactorConfig{
		Sessions: services.Sessions,
		ResolveModel: func(context.Context, session.Session) (contextcompact.IdleModelTarget, bool) {
			return contextcompact.IdleModelTarget{Provider: "openai", Summarizer: summarizer}, true
		},
	})
	server, _ := testServer(t, func(c *Config) {
		c.Sessions = services.Sessions
		c.SessionLookup = services.Catalog
		c.ManualCompaction = compactor
	})
	created, err := services.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	appendDialogueTurn(t, ctx, services.Sessions, created.Session, "你好", "你好！")

	req := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/chat/compact", nil)
	setTestIdentity(req, "owner")
	w := httptest.NewRecorder()
	server.ServeHTTP(w, req)
	if w.Code != http.StatusAccepted {
		t.Fatalf("compact want 202, got %d %s", w.Code, w.Body.String())
	}
	select {
	case <-started:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for summarizer start")
	}

	cancelReq := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/chat/cancel", nil)
	setTestIdentity(cancelReq, "owner")
	cancelW := httptest.NewRecorder()
	server.ServeHTTP(cancelW, cancelReq)
	if cancelW.Code != http.StatusNoContent {
		t.Fatalf("cancel want 204, got %d", cancelW.Code)
	}

	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		if !server.sessionRunning("owner", "chat") {
			break
		}
		time.Sleep(15 * time.Millisecond)
	}
	if server.sessionRunning("owner", "chat") {
		t.Fatal("cancelled manual compaction did not stop in time")
	}
	stored, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	for ev := range stored.Session.Events().All() {
		if ev != nil && ev.Actions.Compaction != nil {
			t.Fatalf("cancelled compaction should not persist a compaction event")
		}
	}
}

func TestManualCompactionRejectsNonShrinkingCheckpoints(t *testing.T) {
	for _, tt := range []struct {
		name     string
		after    int
		fail     bool
		wantCode string
	}{
		{"equal", 1000, false, "no_compaction_savings"},
		{"growth", 1001, false, "no_compaction_savings"},
		{"small saving", 999, false, ""},
		{"internal error", 0, true, "internal"},
	} {
		t.Run(tt.name, func(t *testing.T) {
			ctx := t.Context()
			services, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer services.Close()
			svc := services.Sessions
			created, err := svc.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"})
			if err != nil {
				t.Fatal(err)
			}
			appendDialogueTurn(t, ctx, svc, created.Session, "hello", "world")
			target := contextcompact.IdleModelTarget{
				Summarizer: stubManualSummarizer{fn: func(context.Context, []*session.Event) (compaction.SummarizeResult, error) {
					if tt.fail {
						return compaction.SummarizeResult{}, errors.New("summary failed")
					}
					return compaction.SummarizeResult{Content: genai.NewContentFromText("summary", genai.RoleUser)}, nil
				}},
				Estimate: func(_ context.Context, events []*session.Event) (int, error) {
					if len(events) == 1 && events[0].Actions.Compaction != nil {
						return tt.after, nil
					}
					return 1000, nil
				},
			}
			server, _ := testServer(t, func(c *Config) {
				c.Sessions = svc
				c.ManualCompaction = contextcompact.NewManualCompactor(contextcompact.ManualCompactorConfig{
					Sessions: svc,
					ResolveModel: func(context.Context, session.Session) (contextcompact.IdleModelTarget, bool) {
						return target, true
					},
				})
			})
			req := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/chat/compact", nil)
			setTestIdentity(req, "owner")
			w := httptest.NewRecorder()
			server.ServeHTTP(w, req)
			if w.Code != http.StatusAccepted {
				t.Fatal(w.Body.String())
			}
			deadline := time.Now().Add(5 * time.Second)
			for server.sessionRunning("owner", "chat") {
				if time.Now().After(deadline) {
					t.Fatal("compaction did not settle")
				}
				time.Sleep(10 * time.Millisecond)
			}
			last := server.runs.lastError("owner", "chat")
			if tt.wantCode == "" && last != nil || tt.wantCode != "" && (last == nil || last.Code != tt.wantCode) {
				t.Fatalf("unexpected error: %+v", last)
			}
			if tt.fail && !strings.Contains(last.Message, "手动压缩") {
				t.Fatalf("wrong failure message: %s", last.Message)
			}
			stored, err := svc.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"})
			if err != nil {
				t.Fatal(err)
			}
			want := 2
			if tt.wantCode == "" {
				want++
			}
			if got := stored.Session.Events().Len(); got != want {
				t.Fatalf("got %d persisted events, want %d", got, want)
			}
		})
	}
}

func TestI3ManualCompactionSingleEventAndMissingEstimator(t *testing.T) {
	for _, tc := range []struct {
		name     string
		estimate func(context.Context, []*session.Event) (int, error)
	}{
		{"nil estimator", nil},
		{"error estimator", func(context.Context, []*session.Event) (int, error) { return 0, errors.New("est down") }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			services, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "s.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer services.Close()
			c, err := services.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"})
			if err != nil {
				t.Fatal(err)
			}
			ev := session.NewEvent(ctx, "inv-1")
			ev.Author = "user"
			ev.Content = genai.NewContentFromText("only one event", genai.RoleUser)
			if err := services.Sessions.AppendEvent(ctx, c.Session, ev); err != nil {
				t.Fatal(err)
			}
			compactor := contextcompact.NewManualCompactor(contextcompact.ManualCompactorConfig{
				Sessions: services.Sessions,
				ResolveModel: func(context.Context, session.Session) (contextcompact.IdleModelTarget, bool) {
					return contextcompact.IdleModelTarget{
						Provider: "openai",
						Summarizer: stubManualSummarizer{fn: func(context.Context, []*session.Event) (compaction.SummarizeResult, error) {
							return compaction.SummarizeResult{Content: genai.NewContentFromText("manual single summary", genai.RoleUser)}, nil
						}},
						Estimate: tc.estimate,
					}, true
				},
			})
			stored, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"})
			if err != nil {
				t.Fatal(err)
			}
			plan, err := compactor.Prepare(ctx, stored.Session)
			if err != nil {
				t.Fatalf("Prepare failed: %v", err)
			}
			if plan.EventCount != 1 {
				t.Fatalf("EventCount=%d want 1", plan.EventCount)
			}
			res := compactor.Execute(ctx, plan)
			if !res.Compacted || res.Err != nil || res.EventID == "" {
				t.Fatalf("Execute failed: %+v", res)
			}
		})
	}
}
