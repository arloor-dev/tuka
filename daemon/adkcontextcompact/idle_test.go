package compactionbridge

import (
	"context"
	"errors"
	"maps"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tool/toolauth"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/adk/v2/tuka/compactionbridge/native"
	"google.golang.org/genai"
)

func TestI1HasPendingInteractiveRequest(t *testing.T) {
	base := time.Date(2026, 12, 1, 12, 0, 0, 0, time.UTC)

	makeConfirm := func(id string) *session.Event {
		ev := newTestEvent("c-"+id, "inv-1", "agent", "", "", base, genai.NewContentFromText("confirm", genai.RoleModel))
		ev.Actions.RequestedToolConfirmations = map[string]toolconfirmation.ToolConfirmation{id: {Hint: "approve"}}
		return ev
	}
	makeAuth := func(id string) *session.Event {
		ev := newTestEvent("a-"+id, "inv-1", "agent", "", "", base, genai.NewContentFromText("auth", genai.RoleModel))
		ev.Actions.RequestedAuthConfigs = map[string]toolauth.Config{id: {}}
		return ev
	}
	makeResp := func(id string, partial bool) *session.Event {
		return &session.Event{
			ID: "r-" + id, InvocationID: "inv-1", Author: "user", Timestamp: base.Add(time.Second),
			LLMResponse: model.LLMResponse{
				Partial: partial,
				Content: &genai.Content{
					Role:  genai.RoleUser,
					Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: id, Name: "tool", Response: map[string]any{"ok": true}}}},
				},
			},
		}
	}

	// Build properly typed RequestedToolConfirmations / RequestedAuthConfigs via zero-value map keys.
	t.Run("unanswered tool confirmation", func(t *testing.T) {
		ev := makeConfirm("id-1")
		if !HasPendingInteractiveRequest([]*session.Event{ev}) {
			t.Fatal("expected pending tool confirmation")
		}
	})
	t.Run("unanswered auth config", func(t *testing.T) {
		ev := makeAuth("auth-1")
		if !HasPendingInteractiveRequest([]*session.Event{ev}) {
			t.Fatal("expected pending auth config")
		}
	})
	t.Run("wrong response id stays pending", func(t *testing.T) {
		if !HasPendingInteractiveRequest([]*session.Event{makeConfirm("id-1"), makeResp("other", false)}) {
			t.Fatal("mismatched response id must not satisfy pending request")
		}
	})
	t.Run("partial response stays pending", func(t *testing.T) {
		if !HasPendingInteractiveRequest([]*session.Event{makeConfirm("id-1"), makeResp("id-1", true)}) {
			t.Fatal("partial response must not satisfy pending request")
		}
	})
	t.Run("matching response clears pending", func(t *testing.T) {
		if HasPendingInteractiveRequest([]*session.Event{makeConfirm("id-1"), makeResp("id-1", false)}) {
			t.Fatal("matching non-partial response should clear pending")
		}
		if HasPendingInteractiveRequest([]*session.Event{makeAuth("auth-1"), makeResp("auth-1", false)}) {
			t.Fatal("matching non-partial response should clear pending auth")
		}
	})
}

func TestI2WindowSelectionAndShouldSkipEvent(t *testing.T) {
	ctx := t.Context()
	base := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)

	newSessionWithSeed := func(t *testing.T, extra []*session.Event) (session.Service, session.Session) {
		t.Helper()
		svc := session.InMemoryService()
		c, err := svc.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		seed := newTestEvent("seed", "inv-seed", "agent", "", "", base, nil)
		seed.Actions.Compaction = &session.EventCompaction{
			StartTimestamp:   base.Add(-time.Minute),
			EndTimestamp:     base,
			CompactedContent: genai.NewContentFromText("prior summary", genai.RoleUser),
		}
		if err := svc.AppendEvent(ctx, c.Session, seed); err != nil {
			t.Fatal(err)
		}
		for _, ev := range extra {
			if err := svc.AppendEvent(ctx, c.Session, ev); err != nil {
				t.Fatal(err)
			}
		}
		got, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		return svc, got.Session
	}

	t.Run("only old summary declines without call", func(t *testing.T) {
		svc, sess := newSessionWithSeed(t, nil)
		sum := &stubSummarizer{}
		res := CompactIdle(ctx, IdleOptions{Sessions: svc, Session: sess, Summarizer: sum})
		if !res.Declined || res.Compacted || res.EventCount != 0 || sum.calls.Load() != 0 {
			t.Fatalf("unexpected result: %+v calls=%d", res, sum.calls.Load())
		}
	})

	t.Run("all uncovered filtered by ShouldSkipEvent", func(t *testing.T) {
		meta := newTestEvent("meta-1", "metadata-1", "system", "", "", base.Add(time.Second), genai.NewContentFromText("skip me", genai.RoleUser))
		svc, sess := newSessionWithSeed(t, []*session.Event{meta})
		sum := &stubSummarizer{}
		res := CompactIdle(ctx, IdleOptions{
			Sessions:   svc,
			Session:    sess,
			Summarizer: sum,
			ShouldSkipEvent: func(ev *session.Event) bool {
				return ev.ID == "meta-1"
			},
		})
		if !res.Declined || res.Compacted || res.EventCount != 0 || sum.calls.Load() != 0 {
			t.Fatalf("unexpected result: %+v calls=%d", res, sum.calls.Load())
		}
	})

	t.Run("old summary plus new event counts only uncovered non-skipped", func(t *testing.T) {
		meta := newTestEvent("meta-1", "metadata-1", "system", "", "", base.Add(time.Second), genai.NewContentFromText("skip me", genai.RoleUser))
		u2 := newTestEvent("u2", "inv-2", "user", "", "", base.Add(2*time.Second), genai.NewContentFromText("new user turn", genai.RoleUser))
		svc, sess := newSessionWithSeed(t, []*session.Event{meta, u2})
		var sawWindowIDs []string
		sum := &stubSummarizer{fn: func(_ context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
			for _, ev := range events {
				sawWindowIDs = append(sawWindowIDs, ev.ID)
			}
			return compaction.SummarizeResult{Content: genai.NewContentFromText("S2", genai.RoleModel)}, nil
		}}
		res := CompactIdle(ctx, IdleOptions{
			Sessions:   svc,
			Session:    sess,
			Summarizer: sum,
			ShouldSkipEvent: func(ev *session.Event) bool {
				return ev.ID == "meta-1"
			},
		})
		if !res.Compacted || res.EventCount != 1 || sum.calls.Load() != 1 {
			t.Fatalf("unexpected result: %+v calls=%d", res, sum.calls.Load())
		}
		// Policy filtering affects EventCount, not deleting raw events or seed from summarizer input.
		if !slices.Contains(sawWindowIDs, "seed") || !slices.Contains(sawWindowIDs, "meta-1") || !slices.Contains(sawWindowIDs, "u2") {
			t.Fatalf("window missing expected events: %v", sawWindowIDs)
		}
		// Repeat scan declines without calling summarizer again.
		reloaded, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		res2 := CompactIdle(ctx, IdleOptions{Sessions: svc, Session: reloaded.Session, Summarizer: sum})
		if !res2.Declined || res2.Compacted || sum.calls.Load() != 1 {
			t.Fatalf("repeat scan should decline: %+v calls=%d", res2, sum.calls.Load())
		}
	})
}

func TestI5IdleRacesAndBarriers(t *testing.T) {
	ctx := t.Context()
	base := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)

	setup := func(t *testing.T) (session.Service, session.Session) {
		t.Helper()
		svc := session.InMemoryService()
		c, err := svc.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		seedBasicHistory(t, svc, c.Session)
		got, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		return svc, got.Session
	}

	for _, tc := range []struct {
		name      string
		appendAt  time.Time
		replaceID bool
	}{
		{"append inside range", base.Add(2 * time.Second), false},
		{"append outside range", base.Add(time.Minute), false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			svc, sess := setup(t)
			entered := make(chan struct{})
			proceed := make(chan struct{})
			done := make(chan IdleResult, 1)
			var released atomic.Int32
			sum := &stubSummarizer{fn: func(context.Context, []*session.Event) (compaction.SummarizeResult, error) {
				close(entered)
				<-proceed
				return compaction.SummarizeResult{Content: genai.NewContentFromText("stale", genai.RoleModel)}, nil
			}}
			go func() {
				done <- CompactIdle(ctx, IdleOptions{
					Sessions:   svc,
					Session:    sess,
					Summarizer: sum,
					AcquireCommit: func() (func(), bool) {
						return func() { released.Add(1) }, true
					},
				})
			}()
			<-entered
			fresh, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
			if err != nil {
				t.Fatal(err)
			}
			newEv := newTestEvent("concurrent-ev", "inv-race", "user", "", "", tc.appendAt, genai.NewContentFromText("survive", genai.RoleUser))
			if err := svc.AppendEvent(ctx, fresh.Session, newEv); err != nil {
				t.Fatal(err)
			}
			close(proceed)
			res := <-done
			if !res.Raced || res.Compacted || res.Declined || res.Err != nil {
				t.Fatalf("expected Raced, got %+v", res)
			}
			if released.Load() != 1 {
				t.Fatalf("release called %d times, want 1", released.Load())
			}
			reloaded, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
			if err != nil {
				t.Fatal(err)
			}
			if LatestCompactionEvent(reloaded.Session) != nil {
				t.Fatal("stale summary persisted after race")
			}
			found := false
			for ev := range reloaded.Session.Events().All() {
				if ev.ID == "concurrent-ev" {
					found = true
				}
			}
			if !found {
				t.Fatal("concurrent event was lost")
			}
		})
	}

	t.Run("window detects same count replaced ID", func(t *testing.T) {
		orig := []*session.Event{
			newTestEvent("a", "inv-1", "user", "", "", base, genai.NewContentFromText("a", genai.RoleUser)),
			newTestEvent("b", "inv-1", "agent", "", "", base.Add(time.Second), genai.NewContentFromText("b", genai.RoleModel)),
		}
		replaced := []*session.Event{
			newTestEvent("a", "inv-1", "user", "", "", base, genai.NewContentFromText("a", genai.RoleUser)),
			newTestEvent("b2", "inv-1", "agent", "", "", base.Add(time.Second), genai.NewContentFromText("b2", genai.RoleModel)),
		}
		if native.WindowMatches(eventRefs(orig), eventRefs(replaced), 0, 0, true) {
			t.Fatal("same-count replaced ID must be detected as changed")
		}
	})

	t.Run("AcquireCommit declined yields Raced without release", func(t *testing.T) {
		svc, sess := setup(t)
		res := CompactIdle(ctx, IdleOptions{
			Sessions:   svc,
			Session:    sess,
			Summarizer: &stubSummarizer{},
			AcquireCommit: func() (func(), bool) {
				return func() { t.Error("release must not be called when AcquireCommit returns false") }, false
			},
		})
		if !res.Raced || res.Compacted || res.Declined || res.Err != nil {
			t.Fatalf("expected Raced, got %+v", res)
		}
	})

	t.Run("cancel after summary returns Err without persisting", func(t *testing.T) {
		svc, sess := setup(t)
		cctx, cancel := context.WithCancel(ctx)
		sum := &stubSummarizer{fn: func(context.Context, []*session.Event) (compaction.SummarizeResult, error) {
			cancel()
			return compaction.SummarizeResult{Content: genai.NewContentFromText("valid", genai.RoleModel)}, nil
		}}
		res := CompactIdle(cctx, IdleOptions{Sessions: svc, Session: sess, Summarizer: sum})
		if !errors.Is(res.Err, context.Canceled) || res.Compacted || res.Declined || res.Raced {
			t.Fatalf("expected context.Canceled Err, got %+v", res)
		}
		reloaded, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		if LatestCompactionEvent(reloaded.Session) != nil {
			t.Fatal("canceled compaction persisted summary")
		}
	})
}

func TestI6IdleWriteFailuresAndMetadataMerge(t *testing.T) {
	ctx := t.Context()
	setup := func(t *testing.T) (session.Service, session.Session) {
		t.Helper()
		svc := session.InMemoryService()
		c, err := svc.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		seedBasicHistory(t, svc, c.Session)
		got, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		return svc, got.Session
	}

	t.Run("reload failure", func(t *testing.T) {
		svc, sess := setup(t)
		failSvc := &getFailAfterService{Service: svc, failOnCall: 1, err: errors.New("reload broken")}
		var released atomic.Int32
		res := CompactIdle(ctx, IdleOptions{
			Sessions:      failSvc,
			Session:       sess,
			Summarizer:    &stubSummarizer{},
			AcquireCommit: func() (func(), bool) { return func() { released.Add(1) }, true },
		})
		if res.Err == nil || !strings.Contains(res.Err.Error(), "reload broken") || res.Compacted || released.Load() != 1 {
			t.Fatalf("unexpected result: %+v released=%d", res, released.Load())
		}
	})

	t.Run("non-prose summaries rejected by TailRetention", func(t *testing.T) {
		for _, tc := range []struct {
			name    string
			content *genai.Content
		}{
			{"thought only", &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "thought", Thought: true}}}},
			{"function call only", &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "c1", Name: "f"}}}}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				svc, sess := setup(t)
				sum := &stubSummarizer{fn: func(context.Context, []*session.Event) (compaction.SummarizeResult, error) {
					return compaction.SummarizeResult{Content: tc.content}, nil
				}}
				res := CompactIdle(ctx, IdleOptions{Sessions: svc, Session: sess, Summarizer: sum})
				if res.Compacted || res.Err == nil || !strings.Contains(res.Err.Error(), "summary content is empty") {
					t.Fatalf("%s: expected empty-summary Err, got %+v", tc.name, res)
				}
			})
		}
	})

	t.Run("PrepareCommit rejects cleanly", func(t *testing.T) {
		svc, sess := setup(t)
		var released atomic.Int32
		res := CompactIdle(ctx, IdleOptions{
			Sessions:      svc,
			Session:       sess,
			Summarizer:    &stubSummarizer{},
			AcquireCommit: func() (func(), bool) { return func() { released.Add(1) }, true },
			PrepareCommit: func(session.Session, *session.Event, []*session.Event) (map[string]any, bool) {
				return nil, false
			},
		})
		if !res.Declined || res.Compacted || res.Err != nil || released.Load() != 1 {
			t.Fatalf("unexpected result: %+v released=%d", res, released.Load())
		}
		if LatestCompactionEvent(sess) != nil {
			t.Fatal("rejected PrepareCommit must not mutate session")
		}
	})

	t.Run("AppendEvent failure releases lock and reports Err", func(t *testing.T) {
		svc, sess := setup(t)
		failSvc := &appendErrService{Service: svc, err: errors.New("write failed")}
		var released atomic.Int32
		res := CompactIdle(ctx, IdleOptions{
			Sessions:      failSvc,
			Session:       sess,
			Summarizer:    &stubSummarizer{},
			AcquireCommit: func() (func(), bool) { return func() { released.Add(1) }, true },
		})
		if res.Err == nil || !strings.Contains(res.Err.Error(), "write failed") || res.Compacted || released.Load() != 1 {
			t.Fatalf("unexpected result: %+v released=%d", res, released.Load())
		}
	})

	t.Run("normal commit preserves existing CustomMetadata keys and merges new ones", func(t *testing.T) {
		svc, sess := setup(t)
		res := CompactIdle(ctx, IdleOptions{
			Sessions:   svc,
			Session:    sess,
			Summarizer: &stubSummarizer{},
			PrepareCommit: func(_ session.Session, summary *session.Event, effectiveAfter []*session.Event) (map[string]any, bool) {
				if len(effectiveAfter) != 1 {
					t.Errorf("effectiveAfter len = %d, want 1", len(effectiveAfter))
				}
				if summary.CustomMetadata == nil {
					summary.CustomMetadata = make(map[string]any)
				}
				summary.CustomMetadata["existing_key"] = "keep-me"
				return map[string]any{
					"compaction_record": map[string]any{
						"trigger":       "idle",
						"budget_before": 1000,
						"budget_after":  200,
						"event_count":   6,
					},
				}, true
			},
		})
		if !res.Compacted || res.EventID == "" {
			t.Fatalf("unexpected result: %+v", res)
		}
		reloaded, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		latest := LatestCompactionEvent(reloaded.Session)
		if latest == nil || latest.ID != res.EventID {
			t.Fatalf("EventID mismatch: %q vs %+v", res.EventID, latest)
		}
		if latest.CustomMetadata["existing_key"] != "keep-me" {
			t.Fatalf("existing CustomMetadata key lost: %#v", latest.CustomMetadata)
		}
		rec, ok := latest.CustomMetadata["compaction_record"].(map[string]any)
		if !ok || !maps.Equal(rec, map[string]any{"trigger": "idle", "budget_before": 1000, "budget_after": 200, "event_count": 6}) {
			t.Fatalf("unexpected compaction_record: %#v", latest.CustomMetadata["compaction_record"])
		}
	})
}

func TestCoverageRangeExcludedAndOverlappingCheckpoints(t *testing.T) {
	ctx := t.Context()
	svc := session.InMemoryService()
	c, err := svc.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s-range"})
	if err != nil {
		t.Fatal(err)
	}
	base := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)
	events := []*session.Event{
		newTestEvent("before", "inv-0", "user", "", "", base.Add(-time.Second), genai.NewContentFromText("BEFORE", genai.RoleUser)),
		newTestEvent("start", "inv-1", "user", "", "", base, genai.NewContentFromText("START", genai.RoleUser)),
		newTestEvent("excluded-X", "inv-1", "agent", "", "", base.Add(time.Second), genai.NewContentFromText("EXCLUDED_X", genai.RoleModel)),
		newTestEvent("mid", "inv-1", "agent", "", "", base.Add(2*time.Second), genai.NewContentFromText("MID", genai.RoleModel)),
		newTestEvent("end", "inv-1", "agent", "", "", base.Add(3*time.Second), genai.NewContentFromText("END", genai.RoleModel)),
		newTestEvent("same-ts-diff-inv", "inv-2", "user", "", "", base.Add(3*time.Second), genai.NewContentFromText("SAME_TS", genai.RoleUser)),
		newTestEvent("after-N", "inv-3", "user", "", "", base.Add(4*time.Second), genai.NewContentFromText("AFTER_N", genai.RoleUser)),
	}
	for _, ev := range events {
		if err := svc.AppendEvent(ctx, c.Session, ev); err != nil {
			t.Fatal(err)
		}
	}
	// Checkpoint 1: covers [base, base+3s], excludes excluded-X by EventRef{InvocationID, Timestamp}.
	cp1 := newTestEvent("cp-1", "comp-1", "agent", "", "", base.Add(3*time.Second), nil)
	cp1.Actions.Compaction = &session.EventCompaction{
		StartTimestamp:   base,
		EndTimestamp:     base.Add(3 * time.Second),
		ExcludedEvents:   []session.EventRef{{InvocationID: "inv-1", Timestamp: base.Add(time.Second)}},
		CompactedContent: genai.NewContentFromText("SUMMARY_1", genai.RoleUser),
	}
	if err := svc.AppendEvent(ctx, c.Session, cp1); err != nil {
		t.Fatal(err)
	}

	got, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s-range"})
	if err != nil {
		t.Fatal(err)
	}
	eff := EffectiveEvents(got.Session)
	texts := eventTexts(eff)
	if !slices.Equal(texts, []string{"BEFORE", "SUMMARY_1", "EXCLUDED_X", "AFTER_N"}) {
		t.Fatalf("single checkpoint effective history: %v", texts)
	}

	// Verify ExcludedEvents does NOT exclude same-timestamp different-InvocationID or same-InvocationID different-timestamp.
	sameTsEv := newTestEvent("same-ts-x", "inv-other", "user", "", "", base.Add(time.Second), genai.NewContentFromText("SAME_TS_OTHER_INV", genai.RoleUser))
	sameInvEv := newTestEvent("same-inv-x", "inv-1", "user", "", "", base.Add(1500*time.Millisecond), genai.NewContentFromText("SAME_INV_OTHER_TS", genai.RoleUser))
	checkSvc := session.InMemoryService()
	cc, err := checkSvc.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s-ref"})
	if err != nil {
		t.Fatal(err)
	}
	for _, ev := range []*session.Event{events[2], sameTsEv, sameInvEv, cp1} {
		if err := checkSvc.AppendEvent(ctx, cc.Session, ev); err != nil {
			t.Fatal(err)
		}
	}
	refGot, err := checkSvc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s-ref"})
	if err != nil {
		t.Fatal(err)
	}
	refTexts := eventTexts(EffectiveEvents(refGot.Session))
	if !slices.Equal(refTexts, []string{"EXCLUDED_X", "SUMMARY_1"}) {
		t.Fatalf("EventRef exclusion precision mismatch: %v", refTexts)
	}

	// Checkpoint 2 subsumes Checkpoint 1 completely ([base-1s, base+3s], still excluding excluded-X).
	cp2 := newTestEvent("cp-2", "comp-2", "agent", "", "", base.Add(5*time.Second), nil)
	cp2.Actions.Compaction = &session.EventCompaction{
		StartTimestamp:   base.Add(-time.Second),
		EndTimestamp:     base.Add(3 * time.Second),
		ExcludedEvents:   []session.EventRef{{InvocationID: "inv-1", Timestamp: base.Add(time.Second)}},
		CompactedContent: genai.NewContentFromText("SUMMARY_2", genai.RoleUser),
	}
	if err := svc.AppendEvent(ctx, c.Session, cp2); err != nil {
		t.Fatal(err)
	}
	got2, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s-range"})
	if err != nil {
		t.Fatal(err)
	}
	texts2 := eventTexts(EffectiveEvents(got2.Session))
	if !slices.Equal(texts2, []string{"SUMMARY_2", "EXCLUDED_X", "AFTER_N"}) {
		t.Fatalf("overlapping checkpoint effective history: %v", texts2)
	}
}

func eventTexts(events []*session.Event) []string {
	var out []string
	for _, ev := range events {
		if ev == nil || ev.Content == nil {
			continue
		}
		for _, p := range ev.Content.Parts {
			if p != nil && p.Text != "" {
				out = append(out, p.Text)
			}
		}
	}
	return out
}
