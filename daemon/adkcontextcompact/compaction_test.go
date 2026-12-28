package compactionbridge

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"iter"
	"math"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/internal/agent/compactionctx"
	"google.golang.org/adk/v2/internal/llminternal"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type stubSummarizer struct {
	calls atomic.Int32
	fn    func(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error)
}

func (s *stubSummarizer) SummarizeEvents(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	s.calls.Add(1)
	if s.fn != nil {
		return s.fn(ctx, events)
	}
	return compaction.SummarizeResult{
		Content: genai.NewContentFromText("S1 summary", genai.RoleModel),
	}, nil
}

// appendErrService wraps a session.Service and optionally injects an AppendEvent error.
type appendErrService struct {
	session.Service
	err error
}

func (s *appendErrService) AppendEvent(ctx context.Context, sess session.Session, ev *session.Event) error {
	if s.err != nil {
		return s.err
	}
	return s.Service.AppendEvent(ctx, sess, ev)
}

// getFailAfterService fails Get on the call matching failOnCall (1-indexed).
type getFailAfterService struct {
	session.Service
	calls      atomic.Int32
	failOnCall int32
	err        error
}

func (s *getFailAfterService) Get(ctx context.Context, req *session.GetRequest) (*session.GetResponse, error) {
	if s.calls.Add(1) == s.failOnCall {
		return nil, s.err
	}
	return s.Service.Get(ctx, req)
}

func newTestEvent(id, invID, author, branch, scope string, ts time.Time, content *genai.Content) *session.Event {
	return &session.Event{
		ID:             id,
		InvocationID:   invID,
		Author:         author,
		Branch:         branch,
		IsolationScope: scope,
		Timestamp:      ts,
		LLMResponse:    model.LLMResponse{Content: content},
	}
}

func seedBasicHistory(t *testing.T, svc session.Service, sess session.Session) {
	t.Helper()
	ctx := t.Context()
	base := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)
	events := []*session.Event{
		newTestEvent("u1", "inv-1", "user", "", "", base, &genai.Content{
			Role: genai.RoleUser,
			Parts: []*genai.Part{
				genai.NewPartFromText("U1 question"),
				{InlineData: &genai.Blob{MIMEType: "image/png", Data: []byte("img-u1")}},
			},
		}),
		newTestEvent("c1", "inv-1", "agent", "", "", base.Add(time.Second), &genai.Content{
			Role: genai.RoleModel,
			Parts: []*genai.Part{{
				FunctionCall:     &genai.FunctionCall{ID: "call-1", Name: "lookup", Args: map[string]any{"k": "v"}},
				ThoughtSignature: []byte("sig-c1"),
			}},
		}),
		newTestEvent("r1", "inv-1", "agent", "", "", base.Add(2*time.Second), &genai.Content{
			Role: genai.RoleUser,
			Parts: []*genai.Part{{
				FunctionResponse: &genai.FunctionResponse{ID: "call-1", Name: "lookup", Response: map[string]any{"out": "R1"}},
			}},
		}),
		newTestEvent("a1", "inv-1", "agent", "", "", base.Add(3*time.Second), genai.NewContentFromText("A1 answer", genai.RoleModel)),
		newTestEvent("u2", "inv-2", "user", "", "", base.Add(4*time.Second), genai.NewContentFromText("U2 followup", genai.RoleUser)),
		newTestEvent("a2", "inv-2", "agent", "", "", base.Add(5*time.Second), genai.NewContentFromText("A2 answer", genai.RoleModel)),
	}
	for _, ev := range events {
		if err := svc.AppendEvent(ctx, sess, ev); err != nil {
			t.Fatalf("append %s: %v", ev.ID, err)
		}
	}
}

func runWithCompact(t *testing.T, svc session.Service, cfg *compaction.Config, userText string, compactFn func(agent.InvocationContext, *model.LLMRequest) Result) (Result, *model.LLMRequest) {
	t.Helper()
	var (
		gotRes Result
		gotReq *model.LLMRequest
	)
	m := &captureModel{onGenerate: func(ctx context.Context, req *model.LLMRequest) {
		ic := ctx.(agent.InvocationContext)
		cp := *req
		cp.Contents = slices.Clone(req.Contents)
		gotRes = compactFn(ic, &cp)
		gotReq = &cp
	}}
	root, err := llmagent.New(llmagent.Config{
		Name:  "agent",
		Model: m,
	})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{
		AppName:        "app",
		Agent:          root,
		SessionService: svc,
		Compaction:     RunnerConfig(cfg),
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, err := range r.Run(t.Context(), "u1", "s1", genai.NewContentFromText(userText, genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatalf("run: %v", err)
		}
	}
	return gotRes, gotReq
}

type captureModel struct {
	onGenerate func(ctx context.Context, req *model.LLMRequest)
}

func (*captureModel) Name() string                     { return "capture" }
func (*captureModel) Capabilities() model.Capabilities { return model.Capabilities{} }
func (m *captureModel) GenerateContent(ctx context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.onGenerate(ctx, req)
		yield(&model.LLMResponse{
			Content:      genai.NewContentFromText("ok", genai.RoleModel),
			FinishReason: genai.FinishReasonStop,
		}, nil)
	}
}

func assemblyContents(t *testing.T, ic agent.InvocationContext) []*genai.Content {
	t.Helper()
	var req model.LLMRequest
	for _, err := range llminternal.ContentsRequestProcessor(ic, &req, nil) {
		if err != nil {
			t.Fatalf("ContentsRequestProcessor: %v", err)
		}
	}
	return req.Contents
}

func TestF1RunnerConfigAndInvalidContext(t *testing.T) {
	if RunnerConfig(nil) != nil {
		t.Fatal("RunnerConfig(nil) must return nil")
	}
	orig := &compaction.Config{
		TokenThreshold:     12345,
		EventRetentionSize: 4,
		Summarizer:         &stubSummarizer{},
	}
	c1 := RunnerConfig(orig)
	c2 := RunnerConfig(orig)
	if c1 == orig || c2 == orig || c1 == c2 {
		t.Fatal("RunnerConfig must return a fresh copy")
	}
	if orig.TokenThreshold != 12345 || orig.EventRetentionSize != 4 {
		t.Fatalf("original config mutated: %+v", orig)
	}
	if c1.TokenThreshold != math.MaxInt || c1.EventRetentionSize != 1 {
		t.Fatalf("unexpected wrapped config: %+v", c1)
	}

	req := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("hi", genai.RoleUser)}}
	// Non-InvocationContext
	if res := CompactWithHooks(t.Context(), req, 1000, 100, Hooks{}); res != (Result{}) {
		t.Fatalf("non-invocation context returned %+v", res)
	}

	// Disabled runtime / wrong threshold / canceled context
	svc := session.InMemoryService()
	created, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
	if err != nil {
		t.Fatal(err)
	}
	seedBasicHistory(t, svc, created.Session)

	t.Run("disabled compaction", func(t *testing.T) {
		sum := &stubSummarizer{}
		res, _ := runWithCompact(t, svc, nil, "live", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
			return CompactWithHooks(ic, r, 1000, 100, Hooks{})
		})
		if res != (Result{}) || sum.calls.Load() != 0 {
			t.Fatalf("disabled runtime compacted: %+v calls=%d", res, sum.calls.Load())
		}
	})

	t.Run("canceled context", func(t *testing.T) {
		sum := &stubSummarizer{}
		res, _ := runWithCompact(t, svc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
			cctx, cancel := context.WithCancel(ic)
			cancel()
			return CompactWithHooks(ic.WithContext(cctx), r, 1000, 100, Hooks{})
		})
		if res != (Result{}) || sum.calls.Load() != 0 {
			t.Fatalf("canceled context compacted: %+v calls=%d", res, sum.calls.Load())
		}
	})

	t.Run("unwrapped threshold ignored", func(t *testing.T) {
		sum := &stubSummarizer{}
		res, _ := runWithCompact(t, svc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
			rt := compactionctx.New(&compaction.Config{TokenThreshold: 100, Summarizer: sum}, svc)
			return CompactWithHooks(ic.WithContext(compactionctx.ToContext(ic, rt)), r, 1000, 100, Hooks{})
		})
		if res != (Result{}) || sum.calls.Load() != 0 {
			t.Fatalf("non-MaxInt runtime compacted: %+v calls=%d", res, sum.calls.Load())
		}
	})

	t.Run("attempt runtime uses threshold=1 retention=0", func(t *testing.T) {
		freshSvc := session.InMemoryService()
		c, err := freshSvc.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		seedBasicHistory(t, freshSvc, c.Session)
		var sawEvents []string
		sum := &stubSummarizer{fn: func(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
			rt := compactionctx.FromContext(ctx)
			if rt.Config().TokenThreshold != 1 || rt.Config().EventRetentionSize != 0 {
				t.Errorf("attempt config = threshold=%d retention=%d, want 1/0", rt.Config().TokenThreshold, rt.Config().EventRetentionSize)
			}
			for _, ev := range events {
				sawEvents = append(sawEvents, ev.ID)
			}
			return compaction.SummarizeResult{Content: genai.NewContentFromText("S1", genai.RoleModel)}, nil
		}}
		res, _ := runWithCompact(t, freshSvc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
			r.Contents = assemblyContents(t, ic)
			return CompactWithHooks(ic, r, 500, 100, Hooks{})
		})
		if !res.Compacted || sum.calls.Load() != 1 {
			t.Fatalf("expected one compaction, got %+v calls=%d", res, sum.calls.Load())
		}
		// Only one checkpoint should be written.
		stored, err := freshSvc.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		var checkpoints int
		for ev := range stored.Session.Events().All() {
			if ev.Actions.Compaction != nil {
				checkpoints++
			}
		}
		if checkpoints != 1 {
			t.Fatalf("checkpoints = %d, want 1", checkpoints)
		}
		wantWindow := []string{"u1", "c1", "r1", "a1", "u2", "a2"}
		if !slices.Equal(sawEvents, wantWindow) {
			t.Fatalf("summarizer window = %v, want %v", sawEvents, wantWindow)
		}
	})
}

func TestF3AppendedContentsAndAdjacentUserMerge(t *testing.T) {
	u1 := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{genai.NewPartFromText("u1")}}
	m1 := &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{genai.NewPartFromText("m1")}}
	u2 := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{genai.NewPartFromText("u2")}}
	extra1 := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{genai.NewPartFromText("t1")}}
	extra2 := &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{genai.NewPartFromText("t2")}}

	t.Run("exact match no tail", func(t *testing.T) {
		suffix, ok := appendedContents([]*genai.Content{u1, m1}, []*genai.Content{u1, m1})
		if !ok || len(suffix) != 0 {
			t.Fatalf("got suffix=%v ok=%v", suffix, ok)
		}
	})

	t.Run("nil and empty boundaries", func(t *testing.T) {
		if suffix, ok := appendedContents(nil, nil); !ok || len(suffix) != 0 {
			t.Fatalf("nil/nil got %v %v", suffix, ok)
		}
		// reflect.DeepEqual(nil, nonNil[:0]) is false in Go, so nil original with
		// non-nil outgoing is conservatively rejected by appendedContents.
		if _, ok := appendedContents(nil, []*genai.Content{extra1}); ok {
			t.Fatalf("expected nil vs non-nil empty slice prefix to be rejected")
		}
		if suffix, ok := appendedContents([]*genai.Content{}, []*genai.Content{extra1}); !ok || len(suffix) != 1 || suffix[0] != extra1 {
			t.Fatalf("[]/[t1] got %v %v", suffix, ok)
		}
		if _, ok := appendedContents([]*genai.Content{u1}, nil); ok {
			t.Fatal("shortened to nil must be rejected")
		}
		if _, ok := appendedContents([]*genai.Content{nil}, []*genai.Content{{Role: genai.RoleUser, Parts: []*genai.Part{genai.NewPartFromText("x")}}}); ok {
			t.Fatal("mutated nil last item must be rejected")
		}
	})

	t.Run("append multiple contents", func(t *testing.T) {
		suffix, ok := appendedContents([]*genai.Content{u1, m1}, []*genai.Content{u1, m1, extra1, extra2})
		if !ok || len(suffix) != 2 || suffix[0] != extra1 || suffix[1] != extra2 {
			t.Fatalf("got suffix=%v ok=%v", suffix, ok)
		}
	})

	t.Run("append parts to last user plus contents", func(t *testing.T) {
		img := &genai.Part{InlineData: &genai.Blob{MIMEType: "image/png", Data: []byte("tail-img")}}
		fr := &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: "x", Name: "f", Response: map[string]any{"ok": true}}}
		extended := &genai.Content{
			Role:  genai.RoleUser,
			Parts: []*genai.Part{genai.NewPartFromText("u2"), img, fr},
		}
		suffix, ok := appendedContents([]*genai.Content{u1, m1, u2}, []*genai.Content{u1, m1, extended, extra2})
		if !ok || len(suffix) != 2 {
			t.Fatalf("got suffix=%v ok=%v", suffix, ok)
		}
		if suffix[0].Role != genai.RoleUser || len(suffix[0].Parts) != 2 || suffix[0].Parts[0] != img || suffix[0].Parts[1] != fr {
			t.Fatalf("unexpected merged tail parts: %+v", suffix[0])
		}
		if suffix[1] != extra2 {
			t.Fatalf("second tail lost: %+v", suffix[1])
		}
	})

	t.Run("rejects unsafe rewrites", func(t *testing.T) {
		mutatedMid := genai.NewContentFromText("changed", genai.RoleUser)
		mutatedModel := &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{genai.NewPartFromText("m1"), genai.NewPartFromText("extra")}}
		cases := []struct {
			name string
			orig []*genai.Content
			out  []*genai.Content
		}{
			{"shortened", []*genai.Content{u1, m1}, []*genai.Content{u1}},
			{"middle mutated", []*genai.Content{u1, m1, u2}, []*genai.Content{mutatedMid, m1, u2}},
			{"last model appended", []*genai.Content{u1, m1}, []*genai.Content{u1, mutatedModel}},
			{"last user role flipped", []*genai.Content{u1}, []*genai.Content{{Role: genai.RoleModel, Parts: []*genai.Part{genai.NewPartFromText("u1"), genai.NewPartFromText("x")}}}},
			{"last user part replaced", []*genai.Content{u2}, []*genai.Content{{Role: genai.RoleUser, Parts: []*genai.Part{genai.NewPartFromText("other"), genai.NewPartFromText("x")}}}},
		}
		for _, tc := range cases {
			if _, ok := appendedContents(tc.orig, tc.out); ok {
				t.Errorf("%s: expected rejection", tc.name)
			}
		}
	})

	t.Run("compact skips rewrite and merges user tail once", func(t *testing.T) {
		svc := session.InMemoryService()
		created, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		seedBasicHistory(t, svc, created.Session)
		sum := &stubSummarizer{fn: func(context.Context, []*session.Event) (compaction.SummarizeResult, error) {
			return compaction.SummarizeResult{Content: genai.NewContentFromText("S1", genai.RoleUser)}, nil
		}}

		// Unsafe rewrite must skip without calling summarizer.
		res, _ := runWithCompact(t, svc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
			r.Contents = []*genai.Content{genai.NewContentFromText("mutated", genai.RoleUser)}
			return CompactWithHooks(ic, r, 500, 100, Hooks{})
		})
		if res.Compacted || res.Started || sum.calls.Load() != 0 {
			t.Fatalf("unsafe rewrite should skip cleanly: %+v calls=%d", res, sum.calls.Load())
		}

		// Valid append of a user tail merges into the trailing user content once.
		var reqAfter *model.LLMRequest
		res, reqAfter = runWithCompact(t, svc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
			base := assemblyContents(t, ic)
			tail := genai.NewContentFromText("T-ephemeral", genai.RoleUser)
			r.Contents = append(slices.Clone(base), tail)
			return CompactWithHooks(ic, r, 500, 100, Hooks{})
		})
		if !res.Compacted || sum.calls.Load() != 1 {
			t.Fatalf("expected compaction, got %+v calls=%d", res, sum.calls.Load())
		}
		// Count occurrences of T-ephemeral in outgoing request and persisted session.
		tailHits := 0
		for _, c := range reqAfter.Contents {
			for _, p := range c.Parts {
				if p.Text == "T-ephemeral" {
					tailHits++
				}
			}
		}
		if tailHits != 1 {
			t.Fatalf("T-ephemeral appeared %d times in outgoing request, want 1", tailHits)
		}
		// After compaction, reqAfter has [S1, T-ephemeral] (merged only if preceding is user).
		// Check T-ephemeral is preserved verbatim without duplicating S1 or previous raw turns.
		last := reqAfter.Contents[len(reqAfter.Contents)-1]
		if last.Role != genai.RoleUser || !slices.ContainsFunc(last.Parts, func(p *genai.Part) bool { return p.Text == "T-ephemeral" }) {
			t.Fatalf("unexpected merged tail content: %+v", last)
		}
		stored, err := svc.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		for ev := range stored.Session.Events().All() {
			if ev.Content != nil {
				for _, p := range ev.Content.Parts {
					if p.Text == "T-ephemeral" {
						t.Fatal("ephemeral tail T-ephemeral leaked into persisted session history")
					}
				}
			}
		}
	})
}

func TestF4WindowMatchesInvocationAndResolveContents(t *testing.T) {
	base := time.Date(2026, 12, 1, 12, 0, 0, 0, time.UTC)
	svc := session.InMemoryService()
	created, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
	if err != nil {
		t.Fatal(err)
	}
	sig := []byte("sig-orig")
	events := []*session.Event{
		newTestEvent("anc", "inv-0", "user", "root", "", base, genai.NewContentFromText("ancestor", genai.RoleUser)),
		newTestEvent("sib", "inv-0", "user", "root.other", "", base.Add(time.Second), genai.NewContentFromText("sibling", genai.RoleUser)),
		newTestEvent("priv", "inv-0", "user", "root.child", "other-scope", base.Add(2*time.Second), genai.NewContentFromText("private-scope", genai.RoleUser)),
		newTestEvent("meta", "metadata-1", "system", "root", "", base.Add(3*time.Second), genai.NewContentFromText("metadata-note", genai.RoleUser)),
		{
			ID: "part", InvocationID: "inv-0", Author: "agent", Branch: "root", Timestamp: base.Add(4 * time.Second),
			LLMResponse: model.LLMResponse{Partial: true, Content: genai.NewContentFromText("partial-chunk", genai.RoleModel)},
		},
		newTestEvent("c1", "inv-1", "agent", "root.child", "", base.Add(5*time.Second), &genai.Content{
			Role: genai.RoleModel,
			Parts: []*genai.Part{{
				FunctionCall:     &genai.FunctionCall{ID: "fc-1", Name: "f"},
				ThoughtSignature: sig,
			}},
		}),
		newTestEvent("seed", "inv-1", "agent", "root.child", "", base.Add(6*time.Second), genai.NewContentFromText("ignored raw", genai.RoleModel)),
	}
	events[len(events)-1].Actions.Compaction = &session.EventCompaction{
		StartTimestamp:   base.Add(6 * time.Second),
		EndTimestamp:     base.Add(6 * time.Second),
		CompactedContent: genai.NewContentFromText("SEED_SUMMARY", genai.RoleUser),
	}
	for _, ev := range events {
		if err := svc.AppendEvent(t.Context(), created.Session, ev); err != nil {
			t.Fatal(err)
		}
	}
	stored, err := svc.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
	if err != nil {
		t.Fatal(err)
	}

	// Build a stripped window copy (simulating ADK snapshot omitting thought signature & seed content).
	strippedCall := *events[5]
	strippedCall.Content = &genai.Content{
		Role:  genai.RoleModel,
		Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "fc-1", Name: "f"}}},
	}
	strippedSeed := *events[6]
	strippedSeed.Actions = session.EventActions{Compaction: &session.EventCompaction{
		StartTimestamp:   base.Add(6 * time.Second),
		EndTimestamp:     base.Add(6 * time.Second),
		CompactedContent: genai.NewContentFromText("stripped", genai.RoleUser),
	}}
	resolved := resolveWindowContents(stored.Session, []*session.Event{events[4], &strippedCall, &strippedSeed})
	if len(resolved) != 2 {
		t.Fatalf("resolveWindowContents len = %d, want 2 (partial filtered)", len(resolved))
	}
	if !bytes.Equal(resolved[0].Parts[0].ThoughtSignature, sig) {
		t.Fatalf("expected original ThoughtSignature restored, got %q", resolved[0].Parts[0].ThoughtSignature)
	}
	if resolved[1].Parts[0].Text != "SEED_SUMMARY" {
		t.Fatalf("expected seed summary content, got %q", resolved[1].Parts[0].Text)
	}

	// Run real InvocationContext to verify windowMatchesInvocation rejects ancestor content.
	var gotPrefix Prefix
	sum := &stubSummarizer{fn: func(ctx context.Context, _ []*session.Event) (compaction.SummarizeResult, error) {
		gotPrefix, _ = PrefixFromContext(ctx)
		return compaction.SummarizeResult{Content: genai.NewContentFromText("S", genai.RoleModel)}, nil
	}}
	child, err := agent.New(agent.Config{
		Name: "child",
		Run: func(ic agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				childIC := ic.WithICDelta(&agent.InvocationContextDelta{Branch: ptr("root.child")})
				fork := tracedSummarizer{Summarizer: sum, invocation: childIC, original: []*genai.Content{events[0].Content, events[2].Content}}
				if _, err := fork.SummarizeEvents(ic, []*session.Event{&strippedCall, &strippedSeed}); err != nil {
					yield(nil, err)
					return
				}
				if windowMatchesInvocation(childIC, []*session.Event{events[5]}) {
					t.Error("windowMatchesInvocation must return false when visible ancestor branch has content")
				}
				if windowMatchesInvocation(childIC, []*session.Event{events[0]}) {
					t.Error("windowMatchesInvocation must return false for event on another branch")
				}
				if windowMatchesInvocation(childIC, []*session.Event{events[2]}) {
					t.Error("windowMatchesInvocation must return false for event in another scope")
				}
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "app", Agent: child, SessionService: svc, Compaction: RunnerConfig(&compaction.Config{TokenThreshold: 100, Summarizer: sum})})
	if err != nil {
		t.Fatal(err)
	}
	for _, err := range r.Run(t.Context(), "u1", "s1", genai.NewContentFromText("go", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if len(gotPrefix.Contents) != 2 || !bytes.Equal(gotPrefix.Contents[0].Parts[0].ThoughtSignature, sig) || gotPrefix.Contents[1].Parts[0].Text != "SEED_SUMMARY" {
		t.Fatal("child summary prefix must contain only the restored call and seed")
	}

	// Same branch & scope with only metadata/partial on ancestor branch must match.
	svc2 := session.InMemoryService()
	c2, err := svc2.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s2"})
	if err != nil {
		t.Fatal(err)
	}
	metaAnc := newTestEvent("ma", "metadata-x", "system", "", "", base, genai.NewContentFromText("meta", genai.RoleUser))
	partAnc := &session.Event{ID: "pa", InvocationID: "inv-0", Author: "agent", Branch: "", Timestamp: base.Add(time.Second), LLMResponse: model.LLMResponse{Partial: true, Content: genai.NewContentFromText("p", genai.RoleModel)}}
	childEv := newTestEvent("ce", "inv-1", "user", "", "", base.Add(2*time.Second), genai.NewContentFromText("child", genai.RoleUser))
	for _, ev := range []*session.Event{metaAnc, partAnc, childEv} {
		if err := svc2.AppendEvent(t.Context(), c2.Session, ev); err != nil {
			t.Fatal(err)
		}
	}
	// Verify transcription event on ancestor branch disables verbatim reuse.
	txAnc := newTestEvent("tx", "inv-2", "user", "root", "", base.Add(3*time.Second), nil)
	txAnc.InputTranscription = &genai.Transcription{Text: "spoken"}
	matchedBefore, matchedAfter := false, true
	checker, err := agent.New(agent.Config{
		Name: "checker",
		Run: func(ic agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				b := ic.Branch()
				sameBranch := newTestEvent("ce2", "inv-1", "user", b, ic.IsolationScope(), base.Add(2*time.Second), genai.NewContentFromText("child", genai.RoleUser))
				if err := svc2.AppendEvent(ic, ic.Session(), sameBranch); err != nil {
					yield(nil, err)
					return
				}
				// Also verify metadata/partial on ancestor branch does not break match.
				sub := ic.WithICDelta(&agent.InvocationContextDelta{Branch: ptr("root.child")})
				subEv := newTestEvent("sub-ev", "inv-1", "user", "root.child", ic.IsolationScope(), base.Add(2*time.Second), genai.NewContentFromText("sub", genai.RoleUser))
				matchedBefore = windowMatchesInvocation(ic, []*session.Event{childEv, sameBranch})
				if !matchedBefore {
					t.Logf("ic.Branch()=%q ic.IsolationScope()=%q", b, ic.IsolationScope())
				}
				if err := svc2.AppendEvent(ic, ic.Session(), txAnc); err != nil {
					yield(nil, err)
					return
				}
				matchedAfter = windowMatchesInvocation(sub, []*session.Event{subEv})
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	r2, err := runner.New(runner.Config{AppName: "app", Agent: checker, SessionService: svc2})
	if err != nil {
		t.Fatal(err)
	}
	for _, err := range r2.Run(t.Context(), "u1", "s2", genai.NewContentFromText("go", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if !matchedBefore || matchedAfter {
		t.Fatalf("transcription ancestor match: before=%v after=%v, want true then false", matchedBefore, matchedAfter)
	}
}

func TestF6CompactionStopsAfterFailureOrDiscard(t *testing.T) {
	svc := session.InMemoryService()
	created, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
	if err != nil {
		t.Fatal(err)
	}
	seedBasicHistory(t, svc, created.Session)

	t.Run("failure blocks further attempts until the next invocation", func(t *testing.T) {
		sum := &stubSummarizer{fn: func(context.Context, []*session.Event) (compaction.SummarizeResult, error) {
			return compaction.SummarizeResult{}, errors.New("boom")
		}}
		var results []Result
		var starts int
		runWithCompact(t, svc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
			base := assemblyContents(t, ic)
			for range 5 {
				CompactWithHooks(ic, r, 50, 100, Hooks{})
				cp := &model.LLMRequest{Contents: slices.Clone(base)}
				results = append(results, CompactWithHooks(ic, cp, 500, 100, Hooks{
					OnStart: func(int) { starts++ },
				}))
			}
			return results[len(results)-1]
		})
		if sum.calls.Load() != 1 || starts != 1 {
			t.Fatalf("calls=%d starts=%d, want 1/1", sum.calls.Load(), starts)
		}
		if res := results[0]; res.Compacted || !res.Started || res.Discarded || res.Err == nil {
			t.Fatalf("unexpected failure: %+v", res)
		}
		for i, res := range results[1:] {
			if res != (Result{}) {
				t.Fatalf("blocked attempt %d should return zero Result, got %+v", i+2, res)
			}
		}
		// Next turn resets gate.
		sum.fn = nil
		res, _ := runWithCompact(t, svc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "next", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
			cp := &model.LLMRequest{Contents: assemblyContents(t, ic)}
			return CompactWithHooks(ic, cp, 500, 100, Hooks{})
		})
		if !res.Compacted || sum.calls.Load() != 2 {
			t.Fatalf("next turn did not recover: %+v calls=%d", res, sum.calls.Load())
		}
	})

	t.Run("discard blocks further attempts even after recovery", func(t *testing.T) {
		svcD := session.InMemoryService()
		cD, err := svcD.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		seedBasicHistory(t, svcD, cD.Session)
		sum := &stubSummarizer{fn: func(ctx context.Context, _ []*session.Event) (compaction.SummarizeResult, error) {
			// Append concurrent event inside range so ADK discards the summary without failing the attempt gate.
			fresh, gErr := svcD.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
			if gErr != nil {
				return compaction.SummarizeResult{}, gErr
			}
			extra := newTestEvent(fmt.Sprintf("race-%d", time.Now().UnixNano()), "race-inv", "user", "", "", time.Date(2026, 12, 1, 10, 0, 2, 0, time.UTC), genai.NewContentFromText("concurrent", genai.RoleUser))
			if aErr := svcD.AppendEvent(ctx, fresh.Session, extra); aErr != nil {
				return compaction.SummarizeResult{}, aErr
			}
			return compaction.SummarizeResult{Content: genai.NewContentFromText("stale", genai.RoleModel)}, nil
		}}
		var results []Result
		runWithCompact(t, svcD, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live", func(ic agent.InvocationContext, _ *model.LLMRequest) Result {
			base := assemblyContents(t, ic)
			for i := range 5 {
				// Falling below threshold must not re-arm a discarded summary.
				low := &model.LLMRequest{Contents: slices.Clone(base)}
				_ = CompactWithHooks(ic, low, 50, 100, Hooks{})
				cp := &model.LLMRequest{Contents: append(slices.Clone(base), genai.NewContentFromText(fmt.Sprintf("live-%d", i), genai.RoleUser))}
				results = append(results, CompactWithHooks(ic, cp, 500, 100, Hooks{}))
			}
			return results[len(results)-1]
		})
		if sum.calls.Load() != 1 {
			t.Fatalf("discarded calls = %d, want 1", sum.calls.Load())
		}
		if res := results[0]; res.Compacted || !res.Started || !res.Discarded || res.Err != nil {
			t.Fatalf("unexpected discard: %+v", res)
		}
		for i, res := range results[1:] {
			if res != (Result{}) {
				t.Fatalf("post-discard attempt %d got %+v, want zero", i+2, res)
			}
		}
	})
}

func TestF7CommitOutcomesAndPersistenceFailure(t *testing.T) {
	t.Run("empty and thought-only summary produce no checkpoint", func(t *testing.T) {
		for _, tc := range []struct {
			name    string
			content *genai.Content
		}{
			{"empty text", &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: ""}}}},
			{"thought only", &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "secret thought", Thought: true}}}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				svc := session.InMemoryService()
				created, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
				if err != nil {
					t.Fatal(err)
				}
				seedBasicHistory(t, svc, created.Session)
				sum := &stubSummarizer{fn: func(context.Context, []*session.Event) (compaction.SummarizeResult, error) {
					return compaction.SummarizeResult{Content: tc.content}, nil
				}}
				res, _ := runWithCompact(t, svc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live", func(ic agent.InvocationContext, _ *model.LLMRequest) Result {
					cp := &model.LLMRequest{Contents: assemblyContents(t, ic)}
					return CompactWithHooks(ic, cp, 500, 100, Hooks{})
				})
				if res.Compacted || !res.Started {
					t.Fatalf("unexpected result for %s: %+v", tc.name, res)
				}
				if LatestCompactionEvent(created.Session) != nil {
					t.Fatalf("invalid summary must not be stored")
				}
			})
		}
	})

	t.Run("pre-write AppendEvent failure stores nothing and degrades cleanly", func(t *testing.T) {
		baseSvc := session.InMemoryService()
		created, err := baseSvc.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		seedBasicHistory(t, baseSvc, created.Session)
		failing := &appendErrService{Service: baseSvc, err: errors.New("disk full")}
		sum := &stubSummarizer{}
		// Only fail the compaction write, not the initial runner Get/event appends.
		res, _ := runWithCompact(t, baseSvc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
			rt := compactionctx.FromContext(ic)
			customRT := compactionctx.New(rt.Config(), failing)
			customIC := ic.WithContext(compactionctx.ToContext(ic, customRT))
			r.Contents = assemblyContents(t, ic)
			return CompactWithHooks(customIC, r, 500, 100, Hooks{})
		})
		// ADK CompactionRequestProcessor degrades append failures instead of yielding them,
		// so CompactWithHooks observes Compacted=false, Started=true, Discarded=false, Err=nil.
		if res.Compacted || !res.Started || res.Discarded || res.Err != nil || res.EventID != "" {
			t.Fatalf("unexpected result on append failure: %+v", res)
		}
		t.Logf("pre-write AppendEvent failure result: %+v", res)
		stored, err := baseSvc.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		if LatestCompactionEvent(stored.Session) != nil {
			t.Fatal("failed AppendEvent must not persist a checkpoint")
		}
	})

	t.Run("display text strips Thought and trims whitespace", func(t *testing.T) {
		comp := &session.EventCompaction{
			CompactedContent: &genai.Content{
				Role: genai.RoleModel,
				Parts: []*genai.Part{
					{Text: "hidden thought", Thought: true},
					{Text: "  \n  "},
					{Text: "  First section.  "},
					{Text: "  Second section. "},
				},
			},
		}
		if got := compactionSummaryText(comp); got != "First section.\n\nSecond section." {
			t.Fatalf("compactionSummaryText = %q", got)
		}
		// Compare against LatestCompactionEvent roundtrip.
		svc := session.InMemoryService()
		created, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		seedBasicHistory(t, svc, created.Session)
		sum := &stubSummarizer{fn: func(context.Context, []*session.Event) (compaction.SummarizeResult, error) {
			return compaction.SummarizeResult{Content: comp.CompactedContent}, nil
		}}
		res, _ := runWithCompact(t, svc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live", func(ic agent.InvocationContext, _ *model.LLMRequest) Result {
			cp := &model.LLMRequest{Contents: assemblyContents(t, ic)}
			return CompactWithHooks(ic, cp, 500, 100, Hooks{})
		})
		if !res.Compacted || res.EventID == "" || res.SummaryText != "First section.\n\nSecond section." {
			t.Fatalf("unexpected compaction result: %+v", res)
		}
		stored, err := svc.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
		if err != nil {
			t.Fatal(err)
		}
		latest := LatestCompactionEvent(stored.Session)
		if latest == nil || latest.ID != res.EventID {
			t.Fatalf("EventID mismatch: got %q latest=%+v", res.EventID, latest)
		}
	})
}

func TestMinimalEndToEndSecondCompactionSeedsS1Once(t *testing.T) {
	svc := session.InMemoryService()
	created, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
	if err != nil {
		t.Fatal(err)
	}
	seedBasicHistory(t, svc, created.Session)

	var windows [][]string
	var secondPrefixS1 int
	var secondWindowCompactionCount int
	sumCount := 0
	sum := &stubSummarizer{fn: func(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
		sumCount++
		var ids []string
		for _, ev := range events {
			ids = append(ids, ev.ID)
			if sumCount == 2 && ev.Actions.Compaction != nil {
				secondWindowCompactionCount++
			}
		}
		if sumCount == 2 {
			prefix, ok := PrefixFromContext(ctx)
			if !ok {
				t.Errorf("second compaction missing Prefix in context")
			} else {
				secondPrefixS1 = countText(prefix.Contents, "S1 summary")
			}
		}
		windows = append(windows, ids)
		return compaction.SummarizeResult{
			Content: genai.NewContentFromText(fmt.Sprintf("S%d summary", sumCount), genai.RoleModel),
		}, nil
	}}

	// First compaction: S1 covers u1..a2.
	res1, req1 := runWithCompact(t, svc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live1", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
		r.Contents = append(slices.Clone(assemblyContents(t, ic)), genai.NewContentFromText("T1", genai.RoleUser))
		return CompactWithHooks(ic, r, 500, 100, Hooks{})
	})
	if !res1.Compacted || res1.SummaryText != "S1 summary" {
		t.Fatalf("first compaction failed: %+v", res1)
	}
	// Verify T1 is in req1 once.
	t1Count := countText(req1.Contents, "T1")
	if t1Count != 1 {
		t.Fatalf("T1 count in req1 = %d, want 1", t1Count)
	}

	// Append U3 after reopening.
	stored, err := svc.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
	if err != nil {
		t.Fatal(err)
	}
	u3 := newTestEvent("u3", "inv-3", "user", "", "", time.Date(2026, 12, 1, 10, 1, 0, 0, time.UTC), genai.NewContentFromText("U3 question", genai.RoleUser))
	if err := svc.AppendEvent(t.Context(), stored.Session, u3); err != nil {
		t.Fatal(err)
	}

	// Second compaction: S2 should receive S1 as seed exactly once and drop S1 from effective history.
	res2, req2 := runWithCompact(t, svc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live2", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
		r.Contents = assemblyContents(t, ic)
		return CompactWithHooks(ic, r, 500, 100, Hooks{})
	})
	if !res2.Compacted || res2.SummaryText != "S2 summary" {
		t.Fatalf("second compaction failed: %+v", res2)
	}
	if secondWindowCompactionCount != 1 || secondPrefixS1 != 1 {
		t.Fatalf("second compaction seed: windowCompactions=%d prefixS1Count=%d windows=%v", secondWindowCompactionCount, secondPrefixS1, windows)
	}
	t.Logf("second compaction seed: windowCompactions=%d prefixS1Count=%d windows=%v", secondWindowCompactionCount, secondPrefixS1, windows)
	if countText(req2.Contents, "T1") != 0 {
		t.Fatal("ephemeral T1 reappeared after restart")
	}
	if countText(req2.Contents, "S1 summary") != 0 || countText(req2.Contents, "S2 summary") != 1 {
		t.Fatalf("req2 summaries unexpected: %+v", req2.Contents)
	}
	reloaded, err := svc.Get(t.Context(), &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
	if err != nil {
		t.Fatal(err)
	}
	effective := EffectiveEvents(reloaded.Session)
	var effTexts []string
	for _, ev := range effective {
		if ev.Content != nil {
			for _, p := range ev.Content.Parts {
				if p.Text != "" {
					effTexts = append(effTexts, p.Text)
				}
			}
		}
	}
	if !slices.Equal(effTexts, []string{"S2 summary", "live2", "ok"}) {
		t.Fatalf("effective history after S2 = %v, want [S2 summary live2 ok]", effTexts)
	}
	// Raw events remain intact.
	var rawIDs []string
	for ev := range reloaded.Session.Events().All() {
		rawIDs = append(rawIDs, ev.ID)
	}
	for _, id := range []string{"u1", "c1", "r1", "a1", "u2", "a2", res1.EventID, "u3", res2.EventID} {
		if !slices.Contains(rawIDs, id) {
			t.Errorf("raw history lost event %q (got %v)", id, rawIDs)
		}
	}
	if !slices.Equal(windows[0], []string{"u1", "c1", "r1", "a1", "u2", "a2"}) {
		t.Fatalf("first window = %v", windows[0])
	}
}

func countText(contents []*genai.Content, target string) int {
	n := 0
	for _, c := range contents {
		if c == nil {
			continue
		}
		for _, p := range c.Parts {
			if p != nil && strings.Contains(p.Text, target) {
				n++
			}
		}
	}
	return n
}

func ptr[T any](v T) *T { return &v }

func TestRejectsConcurrentEventWithExistingInvocationAndTimestamp(t *testing.T) {
	svc := session.InMemoryService()
	req := &session.GetRequest{AppName: "app", UserID: "u1", SessionID: "s1"}
	created, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
	if err != nil {
		t.Fatal(err)
	}
	seedBasicHistory(t, svc, created.Session)
	sum := &stubSummarizer{fn: func(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
		fresh, err := svc.Get(ctx, req)
		if err != nil {
			return compaction.SummarizeResult{}, err
		}
		known := events[0]
		extra := newTestEvent("extra", known.InvocationID, "user", "", "", known.Timestamp, genai.NewContentFromText("late", genai.RoleUser))
		if err := svc.AppendEvent(ctx, fresh.Session, extra); err != nil {
			return compaction.SummarizeResult{}, err
		}
		return compaction.SummarizeResult{Content: genai.NewContentFromText("stale", genai.RoleModel)}, nil
	}}
	result, _ := runWithCompact(t, svc, &compaction.Config{TokenThreshold: 100, Summarizer: sum}, "live", func(ic agent.InvocationContext, r *model.LLMRequest) Result {
		r.Contents = assemblyContents(t, ic)
		first := CompactWithHooks(ic, r, 200, 100, Hooks{})
		if second := CompactWithHooks(ic, r, 200, 100, Hooks{}); second.Started {
			t.Fatal("discarded attempt retried")
		}
		return first
	})
	fresh, err := svc.Get(t.Context(), req)
	if err != nil || !result.Discarded || !result.Started || result.Compacted || sum.calls.Load() != 1 || LatestCompactionEvent(fresh.Session) != nil {
		t.Fatalf("timestamp tie: %+v err=%v", result, err)
	}
}
