package contextcompact

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

type stubIdleSummarizer struct {
	calls atomic.Int32
	fn    func(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error)
}

func (s *stubIdleSummarizer) SummarizeEvents(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	s.calls.Add(1)
	if s.fn != nil {
		return s.fn(ctx, events)
	}
	return compaction.SummarizeResult{
		Content: genai.NewContentFromText("## Handoff\nCompact summary", genai.RoleModel),
	}, nil
}

func testEstimateEvents(events []*session.Event) int {
	const baseOverhead = 1000
	total := baseOverhead
	for _, ev := range events {
		if ev == nil || ev.Content == nil {
			continue
		}
		for _, p := range ev.Content.Parts {
			if p != nil && !p.Thought {
				total += len(p.Text)
			}
		}
	}
	return total
}

func appendTextEvent(t *testing.T, svc session.Service, sess session.Session, invID, author string, role genai.Role, text string, ts time.Time) string {
	t.Helper()
	ev := session.NewEvent(t.Context(), invID)
	ev.Author = author
	ev.Timestamp = ts
	ev.LLMResponse = model.LLMResponse{
		Content: genai.NewContentFromText(text, role),
	}
	if err := svc.AppendEvent(t.Context(), sess, ev); err != nil {
		t.Fatalf("append event %s: %v", invID, err)
	}
	return ev.ID
}

func appendCompactableIdleHistory(t *testing.T, svc session.Service, sess session.Session, idleAt time.Time, earlyEventSize int) []string {
	t.Helper()
	appendTextEvent(t, svc, sess, "inv-1", "user", genai.RoleUser, strings.Repeat("u", earlyEventSize), idleAt.Add(-2*time.Minute))
	appendTextEvent(t, svc, sess, "inv-1", "tuka", genai.RoleModel, strings.Repeat("m", earlyEventSize), idleAt.Add(-time.Minute))
	return []string{
		appendTextEvent(t, svc, sess, "inv-2", "user", genai.RoleUser, strings.Repeat("a", 1500), idleAt.Add(-3*time.Second)),
		appendTextEvent(t, svc, sess, "inv-2", "tuka", genai.RoleModel, strings.Repeat("b", 1500), idleAt.Add(-2*time.Second)),
		appendTextEvent(t, svc, sess, "inv-3", "user", genai.RoleUser, strings.Repeat("c", 1500), idleAt.Add(-time.Second)),
		appendTextEvent(t, svc, sess, "inv-3", "tuka", genai.RoleModel, strings.Repeat("d", 1500), idleAt),
	}
}

func TestIdleCompactionRestoresToolCallThoughtSignature(t *testing.T) {
	ctx := t.Context()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()
	created, err := services.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	signature := []byte("original-gemini-signature")
	now := time.Now().Add(-time.Hour)
	appendTextEvent(t, services.Sessions, created.Session, "inv", "user", genai.RoleUser, "run the probe", now)
	call := session.NewEvent(ctx, "inv")
	call.Author, call.Timestamp = "tuka", now.Add(time.Second)
	call.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
		FunctionCall: &genai.FunctionCall{ID: "probe-1", Name: "probe"}, ThoughtSignature: signature,
	}}}
	result := session.NewEvent(ctx, "inv")
	result.Author, result.Timestamp = "tuka", now.Add(2*time.Second)
	result.Content = &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{
		FunctionResponse: &genai.FunctionResponse{ID: "probe-1", Name: "probe", Response: map[string]any{"output": "done"}},
	}}}
	for _, ev := range []*session.Event{call, result} {
		if err := services.Sessions.AppendEvent(ctx, created.Session, ev); err != nil {
			t.Fatal(err)
		}
	}
	stored, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	summarizer := &stubIdleSummarizer{fn: func(ctx context.Context, _ []*session.Event) (compaction.SummarizeResult, error) {
		prefix, ok := compactionbridge.PrefixFromContext(ctx)
		if !ok || len(prefix.Contents) != 3 || prefix.SystemInstruction != nil || len(prefix.Tools) != 0 {
			t.Fatalf("unexpected idle summary prefix: %+v", prefix)
		}
		part := prefix.Contents[1].Parts[0]
		if part.FunctionCall == nil || part.FunctionCall.ID != "probe-1" || !bytes.Equal(part.ThoughtSignature, signature) {
			t.Fatalf("saved tool signature was not restored: %+v", part)
		}
		if part := prefix.Contents[2].Parts[0]; part.FunctionResponse == nil || part.FunctionResponse.ID != "probe-1" {
			t.Fatalf("matching tool result lost: %+v", part)
		}
		return compaction.SummarizeResult{Content: genai.NewContentFromText("handoff", genai.RoleModel)}, nil
	}}
	res := compactionbridge.CompactIdle(ctx, compactionbridge.IdleOptions{
		Sessions: services.Sessions, Session: stored.Session, Summarizer: summarizer,
	})
	if !res.Compacted || res.Err != nil || summarizer.calls.Load() != 1 {
		t.Fatalf("idle result=%+v, summaries=%d", res, summarizer.calls.Load())
	}
}

func TestIdleWorkerCompactsEligibleSessionAndIsIdempotent(t *testing.T) {
	ctx := t.Context()
	dbPath := filepath.Join(t.TempDir(), "tuka.db")
	services, err := tukaruntime.NewPersistentServices(ctx, dbPath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	now := time.Date(2026, 12, 9, 12, 0, 0, 0, time.UTC)
	idleAt := now.Add(-25 * time.Minute)

	created, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-idle-1",
		State: map[string]any{"modelProvider": "openai"},
	})
	if err != nil {
		t.Fatal(err)
	}
	_ = appendCompactableIdleHistory(t, services.Sessions, created.Session, idleAt, 30_000)

	summarizer := &stubIdleSummarizer{}
	var compactedEvents []IdleCompactedEvent

	worker := NewIdleWorker(IdleWorkerConfig{
		AppName:   "tuka",
		Enabled:   false, // Starts disabled; will be hot-enabled via Apply.
		IdleAfter: 20 * time.Minute,
		MinTokens: 50_000,
		Sessions:  services.Sessions,
		ListCandidates: func(listCtx context.Context, minAt, maxAt time.Time, after *IdleCursor, limit int) ([]IdleSessionCandidate, error) {
			return services.Catalog.ListIdleCandidates(listCtx, "tuka", minAt, maxAt, after, limit)
		},
		ResolveModel: func(_ context.Context, sess session.Session) (IdleModelTarget, bool) {
			provider, _ := sess.State().Get("modelProvider")
			if provider != "openai" {
				return IdleModelTarget{}, false
			}
			return IdleModelTarget{
				Provider:      "openai",
				Summarizer:    summarizer,
				HardThreshold: 200_000,
				Estimate: func(_ context.Context, events []*session.Event) (int, error) {
					return testEstimateEvents(events), nil
				},
			}, true
		},
		OnCompacted: func(evt IdleCompactedEvent) {
			compactedEvents = append(compactedEvents, evt)
		},
		Now: func() time.Time { return now },
	})

	// Disabled worker must not call the summarizer.
	if n := worker.RunOnce(ctx); n != 0 || summarizer.calls.Load() != 0 {
		t.Fatalf("disabled worker compacted %d sessions with %d calls", n, summarizer.calls.Load())
	}

	// Hot-enable at runtime and verify one compaction lands.
	worker.Apply(true, 20*time.Minute, 50_000)
	if n := worker.RunOnce(ctx); n != 1 {
		t.Fatalf("enabled worker compacted %d sessions, want 1", n)
	}
	if summarizer.calls.Load() != 1 {
		t.Fatalf("summarizer calls = %d, want 1", summarizer.calls.Load())
	}
	if len(compactedEvents) != 1 || compactedEvents[0].SessionID != "sess-idle-1" {
		t.Fatalf("unexpected compacted notifications: %+v", compactedEvents)
	}
	if compactedEvents[0].BudgetBefore < 60_000 || compactedEvents[0].BudgetAfter <= 0 || compactedEvents[0].BudgetAfter >= 3_000 {
		t.Fatalf("unexpected before/after budgets: %+v", compactedEvents[0])
	}
	if compactedEvents[0].EventCount != 6 {
		t.Fatalf("compacted %d events, want 6", compactedEvents[0].EventCount)
	}

	// Persisted session must carry the compaction event with durable metadata
	// and preserve the original activity timestamp.
	reloaded, err := services.Sessions.Get(ctx, &session.GetRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-idle-1",
	})
	if err != nil {
		t.Fatal(err)
	}
	if gotActivity := sessionActivityTime(reloaded.Session); !gotActivity.Equal(idleAt) {
		t.Fatalf("activity time changed after idle compaction: got %v, want %v", gotActivity, idleAt)
	}
	var foundCompaction *session.Event
	for ev := range reloaded.Session.Events().All() {
		if ev.Actions.Compaction != nil {
			foundCompaction = ev
		}
	}
	if foundCompaction == nil {
		t.Fatal("expected persisted compaction event")
	}
	rec, ok := foundCompaction.CustomMetadata[contracts.CompactionRecordMetadataKey].(map[string]any)
	if !ok || rec["trigger"] != contracts.CompactionTriggerIdle {
		t.Fatalf("unexpected compaction record metadata: %#v", foundCompaction.CustomMetadata)
	}
	effective := compactionbridge.EffectiveEvents(reloaded.Session)
	if len(effective) != 1 || effective[0].ID != foundCompaction.ID {
		t.Fatalf("expected full idle handoff to leave only the summary event, got %d events", len(effective))
	}

	// Second idle pass after Apply clears the attempt cache must stay idempotent.
	worker.Apply(true, 20*time.Minute, 500)
	if n := worker.RunOnce(ctx); n != 0 || summarizer.calls.Load() != 1 {
		t.Fatalf("second idle pass compacted %d sessions with %d total calls, want 0 and 1", n, summarizer.calls.Load())
	}
}

func TestIdleWorkerDiscardsSummaryOnConcurrentActivity(t *testing.T) {
	ctx := t.Context()
	dbPath := filepath.Join(t.TempDir(), "tuka.db")
	services, err := tukaruntime.NewPersistentServices(ctx, dbPath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	now := time.Date(2026, 12, 9, 12, 0, 0, 0, time.UTC)
	idleAt := now.Add(-30 * time.Minute)

	created, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-race",
		State: map[string]any{"modelProvider": "openai"},
	})
	if err != nil {
		t.Fatal(err)
	}
	appendCompactableIdleHistory(t, services.Sessions, created.Session, idleAt, 30_000)

	summarizer := &stubIdleSummarizer{
		fn: func(callCtx context.Context, _ []*session.Event) (compaction.SummarizeResult, error) {
			// Simulate the user sending a new message while summarization is in flight.
			fresh, getErr := services.Sessions.Get(callCtx, &session.GetRequest{
				AppName: "tuka", UserID: "local", SessionID: "sess-race",
			})
			if getErr != nil {
				return compaction.SummarizeResult{}, getErr
			}
			newEv := session.NewEvent(callCtx, "inv-2")
			newEv.Author = "user"
			newEv.Timestamp = now
			newEv.LLMResponse = model.LLMResponse{
				Content: genai.NewContentFromText("follow-up question", genai.RoleUser),
			}
			if appendErr := services.Sessions.AppendEvent(callCtx, fresh.Session, newEv); appendErr != nil {
				return compaction.SummarizeResult{}, appendErr
			}
			return compaction.SummarizeResult{
				Content: genai.NewContentFromText("stale summary", genai.RoleModel),
			}, nil
		},
	}

	worker := NewIdleWorker(IdleWorkerConfig{
		AppName:   "tuka",
		Enabled:   true,
		IdleAfter: 20 * time.Minute,
		MinTokens: 50_000,
		Sessions:  services.Sessions,
		ListCandidates: func(_ context.Context, _, _ time.Time, _ *IdleCursor, _ int) ([]IdleSessionCandidate, error) {
			return []IdleSessionCandidate{{
				UserID: "local", SessionID: "sess-race", Model: "openai", ActivityAt: idleAt,
			}}, nil
		},
		ResolveModel: func(context.Context, session.Session) (IdleModelTarget, bool) {
			return IdleModelTarget{
				Provider: "openai", Summarizer: summarizer, HardThreshold: 200_000,
				Estimate: func(_ context.Context, events []*session.Event) (int, error) {
					return testEstimateEvents(events), nil
				},
			}, true
		},
		Now: func() time.Time { return now },
	})

	if n := worker.RunOnce(ctx); n != 0 {
		t.Fatalf("raced compaction should have been discarded, got %d", n)
	}
	if summarizer.calls.Load() != 1 {
		t.Fatalf("summarizer calls = %d, want 1", summarizer.calls.Load())
	}
	reloaded, err := services.Sessions.Get(ctx, &session.GetRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-race",
	})
	if err != nil {
		t.Fatal(err)
	}
	for ev := range reloaded.Session.Events().All() {
		if ev.Actions.Compaction != nil {
			t.Fatalf("stale compaction must not be persisted after concurrent activity")
		}
	}
}

func TestIdleWorkerSkipsSmallOrIneffectiveCompaction(t *testing.T) {
	ctx := t.Context()
	dbPath := filepath.Join(t.TempDir(), "tuka.db")
	services, err := tukaruntime.NewPersistentServices(ctx, dbPath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	now := time.Date(2026, 12, 9, 12, 0, 0, 0, time.UTC)
	idleAt := now.Add(-25 * time.Minute)

	// Small session under minTokens must be skipped without calling summarizer.
	small, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-small",
		State: map[string]any{"modelProvider": "openai"},
	})
	if err != nil {
		t.Fatal(err)
	}
	appendTextEvent(t, services.Sessions, small.Session, "inv-1", "user", genai.RoleUser, "hi", idleAt.Add(-time.Minute))
	appendTextEvent(t, services.Sessions, small.Session, "inv-1", "tuka", genai.RoleModel, "hello", idleAt)

	// Large session whose summary does not shrink by >=10% must not be persisted.
	large, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-no-gain",
		State: map[string]any{"modelProvider": "openai"},
	})
	if err != nil {
		t.Fatal(err)
	}
	appendCompactableIdleHistory(t, services.Sessions, large.Session, idleAt, 30_000)

	summarizer := &stubIdleSummarizer{
		fn: func(_ context.Context, _ []*session.Event) (compaction.SummarizeResult, error) {
			// Summary is just as large as the original history -> should be discarded.
			return compaction.SummarizeResult{
				Content: genai.NewContentFromText(strings.Repeat("s", 64_000), genai.RoleModel),
			}, nil
		},
	}

	worker := NewIdleWorker(IdleWorkerConfig{
		AppName:   "tuka",
		Enabled:   true,
		IdleAfter: 20 * time.Minute,
		MinTokens: 50_000,
		Sessions:  services.Sessions,
		ListCandidates: func(listCtx context.Context, minAt, maxAt time.Time, after *IdleCursor, limit int) ([]IdleSessionCandidate, error) {
			return services.Catalog.ListIdleCandidates(listCtx, "tuka", minAt, maxAt, after, limit)
		},
		ResolveModel: func(context.Context, session.Session) (IdleModelTarget, bool) {
			return IdleModelTarget{
				Provider: "openai", Summarizer: summarizer, HardThreshold: 200_000,
				Estimate: func(_ context.Context, events []*session.Event) (int, error) {
					return testEstimateEvents(events), nil
				},
			}, true
		},
		Now: func() time.Time { return now },
	})

	if n := worker.RunOnce(ctx); n != 0 {
		t.Fatalf("expected 0 compactions, got %d", n)
	}
	if summarizer.calls.Load() != 1 {
		t.Fatalf("expected summarizer called only for large session (1), got %d", summarizer.calls.Load())
	}

	// Verify activity state key is untouched for both sessions.
	reloaded, err := services.Sessions.Get(ctx, &session.GetRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-no-gain",
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := reloaded.Session.State().Get(sessioncatalog.ActivityTimeStateKey); err != nil {
		t.Fatalf("expected activity state key preserved: %v", err)
	}
	for ev := range reloaded.Session.Events().All() {
		if ev.Actions.Compaction != nil {
			t.Fatal("ineffective compaction should not have been persisted")
		}
	}
}

func TestIdleWorkerFindsEligibleCandidates(t *testing.T) {
	for _, tc := range []struct {
		name          string
		idleAfter     time.Duration
		candidateAge  time.Duration
		smallSessions int
		wantPages     int
	}{
		{"past the first page", 20 * time.Minute, 45 * time.Minute, 35, 2},
		{"24 hour delay", 1440 * time.Minute, 24*time.Hour + 15*time.Minute, 0, 1},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = services.Close() }()

			now := time.Date(2026, 12, 9, 12, 0, 0, 0, time.UTC)
			idleAt := now.Add(-tc.candidateAge)
			for i := range tc.smallSessions {
				small, err := services.Sessions.Create(ctx, &session.CreateRequest{
					AppName: "tuka", UserID: "local", SessionID: fmt.Sprintf("small-%02d", i),
				})
				if err != nil {
					t.Fatal(err)
				}
				appendTextEvent(t, services.Sessions, small.Session, "inv-1", "user", genai.RoleUser, "hi", idleAt.Add(time.Minute))
			}
			large, err := services.Sessions.Create(ctx, &session.CreateRequest{
				AppName: "tuka", UserID: "local", SessionID: "eligible",
			})
			if err != nil {
				t.Fatal(err)
			}
			appendCompactableIdleHistory(t, services.Sessions, large.Session, idleAt, 30_000)

			summarizer := &stubIdleSummarizer{}
			pages := 0
			compactedSession := ""
			worker := NewIdleWorker(IdleWorkerConfig{
				AppName: "tuka", Enabled: true, IdleAfter: tc.idleAfter, MinTokens: 50_000,
				Sessions: services.Sessions,
				ListCandidates: func(listCtx context.Context, minAt, maxAt time.Time, after *IdleCursor, limit int) ([]IdleSessionCandidate, error) {
					pages++
					if !minAt.Before(maxAt) || idleAt.Before(minAt) || idleAt.After(maxAt) {
						t.Fatalf("scan window [%v, %v] does not include %v", minAt, maxAt, idleAt)
					}
					return services.Catalog.ListIdleCandidates(listCtx, "tuka", minAt, maxAt, after, limit)
				},
				ResolveModel: func(context.Context, session.Session) (IdleModelTarget, bool) {
					return IdleModelTarget{
						Summarizer: summarizer,
						Estimate: func(_ context.Context, events []*session.Event) (int, error) {
							return testEstimateEvents(events), nil
						},
					}, true
				},
				OnCompacted: func(evt IdleCompactedEvent) { compactedSession = evt.SessionID },
				Now:         func() time.Time { return now },
			})
			if n := worker.RunOnce(ctx); n != 1 || summarizer.calls.Load() != 1 || compactedSession != "eligible" {
				t.Fatalf("compacted %d sessions with %d calls, last session %q", n, summarizer.calls.Load(), compactedSession)
			}
			if pages != tc.wantPages {
				t.Fatalf("listed %d pages, want %d", pages, tc.wantPages)
			}
		})
	}
}

func TestEffectiveMaxIdleAgeKeepsAWindowWithAnExplicitMaximum(t *testing.T) {
	for _, tc := range []struct {
		scanInterval time.Duration
		maxIdleAge   time.Duration
		wantWindow   time.Duration
	}{
		{10 * time.Second, 24 * time.Hour, time.Minute},
		{2 * time.Minute, 23 * time.Hour, 4 * time.Minute},
	} {
		settings := normalizeIdleSettings(true, 24*time.Hour, 50_000, tc.scanInterval, tc.maxIdleAge)
		if got := effectiveMaxIdleAge(settings) - settings.idleAfter; got != tc.wantWindow {
			t.Errorf("maximum %v and scan interval %v yielded window %v, want %v", tc.maxIdleAge, tc.scanInterval, got, tc.wantWindow)
		}
	}
}

func TestIdleWorkerApplyCancelsOldScanAndDiscardsItsAttempt(t *testing.T) {
	ctx := t.Context()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()
	now := time.Date(2026, 12, 9, 12, 0, 0, 0, time.UTC)
	created, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "newly-eligible",
	})
	if err != nil {
		t.Fatal(err)
	}
	appendCompactableIdleHistory(t, services.Sessions, created.Session, now.Add(-25*time.Minute), 8_000)

	summarizer := &stubIdleSummarizer{}
	started := make(chan context.Context, 1)
	pauseEstimate := true
	worker := NewIdleWorker(IdleWorkerConfig{
		AppName: "tuka", Enabled: true, IdleAfter: 20 * time.Minute, MinTokens: 50_000,
		Sessions: services.Sessions,
		ListCandidates: func(listCtx context.Context, minAt, maxAt time.Time, after *IdleCursor, limit int) ([]IdleSessionCandidate, error) {
			return services.Catalog.ListIdleCandidates(listCtx, "tuka", minAt, maxAt, after, limit)
		},
		ResolveModel: func(context.Context, session.Session) (IdleModelTarget, bool) {
			return IdleModelTarget{
				Summarizer: summarizer,
				Estimate: func(estCtx context.Context, events []*session.Event) (int, error) {
					if pauseEstimate {
						pauseEstimate = false
						started <- estCtx
						<-estCtx.Done()
						// Return a result despite cancellation so the old threshold's
						// skip path tries to record an attempt.
					}
					return testEstimateEvents(events), nil
				},
			}, true
		},
		Now: func() time.Time { return now },
	})

	oldScanCtx, cancel := context.WithCancel(ctx)
	defer cancel()
	done := make(chan int, 1)
	go func() { done <- worker.RunOnce(oldScanCtx) }()
	var estimateCtx context.Context
	select {
	case estimateCtx = <-started:
	case <-time.After(5 * time.Second):
		t.Fatal("old scan did not reach the estimator")
	}
	worker.Apply(true, 20*time.Minute, 10_000)
	if estimateCtx.Err() != context.Canceled {
		t.Fatal("Apply did not cancel the in-flight scan")
	}
	select {
	case n := <-done:
		if n != 0 || summarizer.calls.Load() != 0 {
			t.Fatalf("old scan compacted %d sessions with %d calls", n, summarizer.calls.Load())
		}
	case <-time.After(5 * time.Second):
		t.Fatal("old scan did not exit after cancellation")
	}
	if len(worker.attempted) != 0 {
		t.Fatalf("old scan recorded attempts in the new generation: %+v", worker.attempted)
	}
	if n := worker.RunOnce(ctx); n != 1 || summarizer.calls.Load() != 1 {
		t.Fatalf("new scan compacted %d sessions with %d calls, want 1 and 1", n, summarizer.calls.Load())
	}
}

func TestNormalizeIdleSettingsDefaults(t *testing.T) {
	if DefaultIdleMinTokens != 85_000 {
		t.Fatalf("DefaultIdleMinTokens = %d, want 85000", DefaultIdleMinTokens)
	}
	settings := normalizeIdleSettings(true, 0, 0, 0, 0)
	if settings.idleAfter != 20*time.Minute {
		t.Fatalf("default idleAfter = %v, want 20m", settings.idleAfter)
	}
	if settings.minTokens != DefaultIdleMinTokens {
		t.Fatalf("default minTokens = %d, want %d", settings.minTokens, DefaultIdleMinTokens)
	}
}

func TestIdleWorkerBlacklistsSessionAfterCompactionError(t *testing.T) {
	ctx := t.Context()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	now := time.Date(2026, 12, 9, 12, 0, 0, 0, time.UTC)
	badIdleAt := now.Add(-25 * time.Minute)
	goodIdleAt := now.Add(-30 * time.Minute)

	badSess, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-bad",
		State: map[string]any{"modelProvider": "bad-model"},
	})
	if err != nil {
		t.Fatal(err)
	}
	appendCompactableIdleHistory(t, services.Sessions, badSess.Session, badIdleAt, 30_000)

	goodSess, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-good",
		State: map[string]any{"modelProvider": "good-model"},
	})
	if err != nil {
		t.Fatal(err)
	}
	appendCompactableIdleHistory(t, services.Sessions, goodSess.Session, goodIdleAt, 30_000)

	badSummarizer := &stubIdleSummarizer{
		fn: func(context.Context, []*session.Event) (compaction.SummarizeResult, error) {
			return compaction.SummarizeResult{}, errors.New("upstream compaction failure")
		},
	}
	goodSummarizer := &stubIdleSummarizer{}
	var badEstimateCalls atomic.Int32

	worker := NewIdleWorker(IdleWorkerConfig{
		AppName:   "tuka",
		Enabled:   true,
		IdleAfter: 20 * time.Minute,
		MinTokens: 50_000,
		Sessions:  services.Sessions,
		ListCandidates: func(listCtx context.Context, minAt, maxAt time.Time, after *IdleCursor, limit int) ([]IdleSessionCandidate, error) {
			return services.Catalog.ListIdleCandidates(listCtx, "tuka", minAt, maxAt, after, limit)
		},
		ResolveModel: func(_ context.Context, sess session.Session) (IdleModelTarget, bool) {
			provider, _ := sess.State().Get("modelProvider")
			if provider == "bad-model" {
				return IdleModelTarget{
					Provider:      "bad-model",
					Summarizer:    badSummarizer,
					HardThreshold: 200_000,
					Estimate: func(_ context.Context, events []*session.Event) (int, error) {
						badEstimateCalls.Add(1)
						return testEstimateEvents(events), nil
					},
				}, true
			}
			return IdleModelTarget{
				Provider:      "good-model",
				Summarizer:    goodSummarizer,
				HardThreshold: 200_000,
				Estimate: func(_ context.Context, events []*session.Event) (int, error) {
					return testEstimateEvents(events), nil
				},
			}, true
		},
		Now: func() time.Time { return now },
	})

	// First pass: sess-bad errors and gets blacklisted; sess-good still compacts.
	if n := worker.RunOnce(ctx); n != 1 {
		t.Fatalf("first RunOnce compacted %d sessions, want 1", n)
	}
	if badSummarizer.calls.Load() != 1 || goodSummarizer.calls.Load() != 1 {
		t.Fatalf("summarizer calls bad=%d good=%d, want 1 and 1", badSummarizer.calls.Load(), goodSummarizer.calls.Load())
	}
	estimatesAfterFirst := badEstimateCalls.Load()

	// Later pass well past any cooldown: sess-bad remains skipped without even re-estimating.
	now = now.Add(30 * time.Minute)
	if n := worker.RunOnce(ctx); n != 0 {
		t.Fatalf("second RunOnce compacted %d sessions, want 0", n)
	}
	if badSummarizer.calls.Load() != 1 || badEstimateCalls.Load() != estimatesAfterFirst {
		t.Fatalf("blacklisted session was retried: summarizer=%d estimate=%d (was %d)",
			badSummarizer.calls.Load(), badEstimateCalls.Load(), estimatesAfterFirst)
	}

	// Even after new activity refreshes the session timestamp and Apply updates settings,
	// the blacklisted session must remain skipped.
	reloaded, err := services.Sessions.Get(ctx, &session.GetRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-bad",
	})
	if err != nil {
		t.Fatal(err)
	}
	appendTextEvent(t, services.Sessions, reloaded.Session, "inv-4", "user", genai.RoleUser, strings.Repeat("x", 10_000), now)
	now = now.Add(25 * time.Minute)
	worker.Apply(true, 15*time.Minute, 30_000)
	if n := worker.RunOnce(ctx); n != 0 {
		t.Fatalf("post-activity RunOnce compacted %d sessions, want 0", n)
	}
	if badSummarizer.calls.Load() != 1 || badEstimateCalls.Load() != estimatesAfterFirst {
		t.Fatalf("blacklisted session was retried after new activity/Apply: summarizer=%d estimate=%d (was %d)",
			badSummarizer.calls.Load(), badEstimateCalls.Load(), estimatesAfterFirst)
	}
}

func TestIdleWorkerBlacklistsSessionAfterEstimateError(t *testing.T) {
	ctx := t.Context()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	now := time.Date(2026, 12, 9, 12, 0, 0, 0, time.UTC)
	idleAt := now.Add(-25 * time.Minute)

	created, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-est-err",
		State: map[string]any{"modelProvider": "openai"},
	})
	if err != nil {
		t.Fatal(err)
	}
	appendCompactableIdleHistory(t, services.Sessions, created.Session, idleAt, 30_000)

	summarizer := &stubIdleSummarizer{}
	var estimateCalls atomic.Int32
	worker := NewIdleWorker(IdleWorkerConfig{
		AppName:   "tuka",
		Enabled:   true,
		IdleAfter: 20 * time.Minute,
		MinTokens: 50_000,
		Sessions:  services.Sessions,
		ListCandidates: func(listCtx context.Context, minAt, maxAt time.Time, after *IdleCursor, limit int) ([]IdleSessionCandidate, error) {
			return services.Catalog.ListIdleCandidates(listCtx, "tuka", minAt, maxAt, after, limit)
		},
		ResolveModel: func(context.Context, session.Session) (IdleModelTarget, bool) {
			return IdleModelTarget{
				Provider:   "openai",
				Summarizer: summarizer,
				Estimate: func(context.Context, []*session.Event) (int, error) {
					estimateCalls.Add(1)
					return 0, errors.New("estimate failed")
				},
			}, true
		},
		Now: func() time.Time { return now },
	})

	if n := worker.RunOnce(ctx); n != 0 || estimateCalls.Load() != 1 || summarizer.calls.Load() != 0 {
		t.Fatalf("first RunOnce compacted=%d estimates=%d summarizer=%d", n, estimateCalls.Load(), summarizer.calls.Load())
	}

	now = now.Add(20 * time.Minute)
	worker.Apply(true, 15*time.Minute, 30_000)
	if n := worker.RunOnce(ctx); n != 0 || estimateCalls.Load() != 1 || summarizer.calls.Load() != 0 {
		t.Fatalf("second RunOnce should skip blacklisted session: compacted=%d estimates=%d summarizer=%d",
			n, estimateCalls.Load(), summarizer.calls.Load())
	}
}

func TestIdleWorkerDoesNotBlacklistOnContextCancellation(t *testing.T) {
	ctx := t.Context()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	now := time.Date(2026, 12, 9, 12, 0, 0, 0, time.UTC)
	idleAt := now.Add(-25 * time.Minute)

	created, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-cancel",
		State: map[string]any{"modelProvider": "openai"},
	})
	if err != nil {
		t.Fatal(err)
	}
	appendCompactableIdleHistory(t, services.Sessions, created.Session, idleAt, 30_000)

	cancelCtx, cancel := context.WithCancel(ctx)
	firstCall := true
	summarizer := &stubIdleSummarizer{
		fn: func(callCtx context.Context, _ []*session.Event) (compaction.SummarizeResult, error) {
			if firstCall {
				firstCall = false
				cancel()
				return compaction.SummarizeResult{}, callCtx.Err()
			}
			return compaction.SummarizeResult{
				Content: genai.NewContentFromText("## Handoff\nCompact summary", genai.RoleModel),
			}, nil
		},
	}

	worker := NewIdleWorker(IdleWorkerConfig{
		AppName:   "tuka",
		Enabled:   true,
		IdleAfter: 20 * time.Minute,
		MinTokens: 50_000,
		Sessions:  services.Sessions,
		ListCandidates: func(listCtx context.Context, minAt, maxAt time.Time, after *IdleCursor, limit int) ([]IdleSessionCandidate, error) {
			return services.Catalog.ListIdleCandidates(listCtx, "tuka", minAt, maxAt, after, limit)
		},
		ResolveModel: func(context.Context, session.Session) (IdleModelTarget, bool) {
			return IdleModelTarget{
				Provider:      "openai",
				Summarizer:    summarizer,
				HardThreshold: 200_000,
				Estimate: func(_ context.Context, events []*session.Event) (int, error) {
					return testEstimateEvents(events), nil
				},
			}, true
		},
		Now: func() time.Time { return now },
	})

	if n := worker.RunOnce(cancelCtx); n != 0 {
		t.Fatalf("canceled RunOnce compacted %d sessions, want 0", n)
	}
	if n := worker.RunOnce(ctx); n != 1 || summarizer.calls.Load() != 2 {
		t.Fatalf("subsequent RunOnce compacted %d sessions with %d calls, want 1 and 2", n, summarizer.calls.Load())
	}
}

func TestI4IdleWorkerEventCountAndSavingsBoundaries(t *testing.T) {
	runCase := func(t *testing.T, events int, estUncovered, estBase, estAfter int) (int, int32) {
		t.Helper()
		ctx := t.Context()
		services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
		if err != nil {
			t.Fatal(err)
		}
		defer func() { _ = services.Close() }()
		now := time.Date(2026, 12, 9, 12, 0, 0, 0, time.UTC)
		idleAt := now.Add(-25 * time.Minute)
		created, err := services.Sessions.Create(ctx, &session.CreateRequest{
			AppName: "tuka", UserID: "local", SessionID: "s",
			State: map[string]any{"modelProvider": "openai"},
		})
		if err != nil {
			t.Fatal(err)
		}
		for i := range events {
			role, author := genai.Role(genai.RoleUser), "user"
			if i%2 == 1 {
				role, author = genai.RoleModel, "tuka"
			}
			appendTextEvent(t, services.Sessions, created.Session, fmt.Sprintf("inv-%d", i), author, role, "msg", idleAt.Add(time.Duration(i)*time.Second))
		}
		sum := &stubIdleSummarizer{}
		worker := NewIdleWorker(IdleWorkerConfig{
			AppName: "tuka", Enabled: true, IdleAfter: 20 * time.Minute, MinTokens: 1000,
			Sessions: services.Sessions,
			ListCandidates: func(listCtx context.Context, minAt, maxAt time.Time, after *IdleCursor, limit int) ([]IdleSessionCandidate, error) {
				return services.Catalog.ListIdleCandidates(listCtx, "tuka", minAt, maxAt, after, limit)
			},
			ResolveModel: func(context.Context, session.Session) (IdleModelTarget, bool) {
				return IdleModelTarget{
					Provider: "openai", Summarizer: sum,
					Estimate: func(_ context.Context, evs []*session.Event) (int, error) {
						if len(evs) == 0 {
							return estBase, nil
						}
						if len(evs) == 1 && evs[0].Actions.Compaction != nil {
							return estAfter, nil
						}
						return estUncovered, nil
					},
				}, true
			},
			Now: func() time.Time { return now },
		})
		return worker.RunOnce(ctx), sum.calls.Load()
	}

	// MinTokens=1000 -> minNewTokens = max(1, min(1000/4, 10000)) = 250 (since <2000 -> min(2000, 1000/2) = 500).
	// Specifically: 1000/4=250 < 2000 -> minNewTokens = min(2000, 500) = 500.
	t.Run("event count 1 rejected", func(t *testing.T) {
		n, calls := runCase(t, 1, 1000, 0, 100)
		if n != 0 || calls != 0 {
			t.Fatalf("got compacted=%d calls=%d, want 0/0", n, calls)
		}
	})
	t.Run("event count 2 allowed", func(t *testing.T) {
		n, calls := runCase(t, 2, 1000, 0, 100)
		if n != 1 || calls != 1 {
			t.Fatalf("got compacted=%d calls=%d, want 1/1", n, calls)
		}
	})
	t.Run("delta below minNewTokens rejected", func(t *testing.T) {
		n, calls := runCase(t, 2, 1000, 501, 100) // delta = 499 < 500
		if n != 0 || calls != 0 {
			t.Fatalf("got compacted=%d calls=%d, want 0/0", n, calls)
		}
	})
	t.Run("delta equal minNewTokens allowed", func(t *testing.T) {
		n, calls := runCase(t, 2, 1000, 500, 100) // delta = 500 == 500
		if n != 1 || calls != 1 {
			t.Fatalf("got compacted=%d calls=%d, want 1/1", n, calls)
		}
	})
	t.Run("budget 1000 saving 99 rejected", func(t *testing.T) {
		n, calls := runCase(t, 2, 1000, 0, 901)
		if n != 0 || calls != 1 {
			t.Fatalf("got compacted=%d calls=%d, want 0/1", n, calls)
		}
	})
	t.Run("budget 1000 saving 100 allowed", func(t *testing.T) {
		n, calls := runCase(t, 2, 1000, 0, 900)
		if n != 1 || calls != 1 {
			t.Fatalf("got compacted=%d calls=%d, want 1/1", n, calls)
		}
	})
	t.Run("budget 1000 saving 101 allowed", func(t *testing.T) {
		n, calls := runCase(t, 2, 1000, 0, 899)
		if n != 1 || calls != 1 {
			t.Fatalf("got compacted=%d calls=%d, want 1/1", n, calls)
		}
	})
}
