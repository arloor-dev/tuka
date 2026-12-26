package adkbridge

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"github.com/arloor/tuka/daemon/internal/turncontext"
	"github.com/arloor/tuka/daemon/internal/work"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/attribute"
	sdktrace "go.opentelemetry.io/otel/sdk/trace"
	"go.opentelemetry.io/otel/sdk/trace/tracetest"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/session/database"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tool/skilltoolset"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
	"gorm.io/driver/sqlite"
)

type recordingSummarizer struct {
	calls int
	err   error
}

func (s *recordingSummarizer) SummarizeEvents(_ context.Context, _ []*session.Event) (compaction.SummarizeResult, error) {
	s.calls++
	if s.err != nil {
		return compaction.SummarizeResult{}, s.err
	}
	return compaction.SummarizeResult{Content: genai.NewContentFromText("compacted history", genai.RoleModel)}, nil
}

// Simulate steering arriving while the summarizer is in flight, before the
// pending main-model request has been sent.
type steeringSummarizer struct {
	recordingSummarizer
	broker *hitl.SteerBroker
	window []string
}

func (s *steeringSummarizer) SummarizeEvents(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	for _, ev := range events {
		s.window = append(s.window, ev.ID)
	}
	if _, err := s.broker.Enqueue("user", "session", "steering during summary"); err != nil {
		return compaction.SummarizeResult{}, err
	}
	return s.recordingSummarizer.SummarizeEvents(ctx, events)
}

func TestCacheGuardCompactionBetweenTurns(t *testing.T) {
	ctx := t.Context()
	store := session.InMemoryService()
	if _, err := store.Create(ctx, &session.CreateRequest{AppName: "testapp", UserID: "user", SessionID: "session"}); err != nil {
		t.Fatal(err)
	}
	usage := &contracts.TokenUsage{InputTokens: 5000}
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "answer"},
		{Type: tukamodel.EventUsage, Usage: usage},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	var anomalies []PromptCacheAnomaly
	bridge := &Bridge{
		Backend: backend, DefaultModel: "fixture-model",
		OnCacheAnomaly: func(a PromptCacheAnomaly) { anomalies = append(anomalies, a) },
	}
	root, err := agentapp.New(agentapp.Config{Name: "testagent", Model: bridge})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{
		AppName: "testapp", Agent: root, SessionService: store,
		Compaction: compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: 10000, Summarizer: &recordingSummarizer{}}),
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, turn := range []struct {
		question string
		compact  bool
		read     int64
		wantMiss bool
	}{
		{question: "first", read: 4000},
		{question: "follow-up", read: 4000},
		{question: "after compaction", compact: true, read: 4000},
		// Even identical consecutive summaries establish distinct baselines.
		{question: "after another compaction", compact: true},
		{question: "ordinary turn", wantMiss: true},
	} {
		if turn.compact {
			// Manual and idle compaction both commit through CompactIdle between runs.
			stored, err := store.Get(ctx, &session.GetRequest{AppName: "testapp", UserID: "user", SessionID: "session"})
			if err != nil {
				t.Fatal(err)
			}
			result := compactionbridge.CompactIdle(ctx, compactionbridge.IdleOptions{
				Sessions: store, Session: stored.Session, Summarizer: &recordingSummarizer{},
			})
			if !result.Compacted || result.EventID == "" {
				t.Fatalf("compaction failed: %+v", result)
			}
		}
		usage.CacheReadTokens = turn.read
		var records []contracts.PromptCacheAnomalyRecord
		for ev, err := range run.Run(ctx, "user", "session", genai.NewContentFromText(turn.question, genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
			if warnings, ok := ev.CustomMetadata[contracts.PromptCacheAnomaliesMetadataKey].([]contracts.PromptCacheAnomalyRecord); ok {
				records = append(records, warnings...)
			}
		}
		if turn.wantMiss {
			if len(records) != 1 || records[0].Code != contracts.CacheAnomalyUnexpectedMiss {
				t.Fatalf("%s: expected a zero hit warning, got %+v", turn.question, records)
			}
		} else if len(records) != 0 {
			t.Fatalf("%s: unexpected cache warning: %+v", turn.question, records)
		}
		if backend.request.PromptCacheKey == "" || backend.request.PromptCacheKey != backend.requests[0].PromptCacheKey {
			t.Fatalf("%s: cache routing key missing or changed", turn.question)
		}
	}
	if len(anomalies) != 1 || anomalies[0].Code != contracts.CacheAnomalyUnexpectedMiss {
		t.Fatalf("expected only the ordinary turn's zero hit warning, got %+v", anomalies)
	}
}

// ADK retains the first global tracer delegate. Reuse its provider across
// -count runs, but register a fresh recorder for each test.
var compactionTracer = sync.OnceValue(func() *sdktrace.TracerProvider {
	provider := sdktrace.NewTracerProvider()
	otel.SetTracerProvider(provider)
	return provider
})

func TestRunnerCompactionUsesOutgoingPromptNotHistoricalUsage(t *testing.T) {
	provider := compactionTracer()
	recorder := tracetest.NewSpanRecorder()
	provider.RegisterSpanProcessor(recorder)
	t.Cleanup(func() { provider.UnregisterSpanProcessor(recorder) })
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "AGENTS.md"), []byte("workspace sentinel"), 0600); err != nil {
		t.Fatal(err)
	}
	loader := workspace.Loader{Fallback: dir}
	clock := func() time.Time { return time.Date(2026, 12, 8, 12, 0, 0, 0, time.UTC) }
	var smallEstimate, largeEstimate int64
	for _, bill := range []int32{20_000, 200_000} {
		for _, large := range []bool{false, true} {
			ctx := t.Context()
			oldText := "older request sentinel"
			if large {
				oldText += strings.Repeat(" historical material", 1500)
			}
			backend := &recordingBackend{events: []tukamodel.StreamEvent{
				{Type: tukamodel.EventTextStart},
				{Type: tukamodel.EventTextDelta, Delta: "answer"},
				{Type: tukamodel.EventUsage, Usage: &contracts.TokenUsage{InputTokens: int64(bill), OutputTokens: 2, TotalTokens: int64(bill) + 2}},
				{Type: tukamodel.EventResponseDone, Model: "fixture-v1", Finish: &tukamodel.Finish{Reason: "stop"}},
			}}
			estimator := &contextusage.Estimator{}
			broker := hitl.NewSteerBroker()
			if _, err := broker.Enqueue("user", "session", "steering before summary"); err != nil {
				t.Fatal(err)
			}
			var delivered []hitl.SteerMessage
			broker.AddHooks(hitl.SteerHooks{OnDelivered: func(_, _, target string, messages []hitl.SteerMessage) {
				if target != "main" {
					t.Errorf("steering delivered to %q", target)
				}
				delivered = append(delivered, messages...)
			}})
			b := &Bridge{Backend: backend, DefaultModel: "fixture-model", ContextEstimator: estimator, CompactionThreshold: 1600, Steering: broker}
			root, err := agentapp.New(agentapp.Config{Name: "testagent", Model: b, Instruction: "keep these instructions", Now: clock, BeforeModelCallbacks: []llmagent.BeforeModelCallback{
				func(_ agent.Context, req *adkmodel.LLMRequest) (*adkmodel.LLMResponse, error) {
					hitl.InjectSteeringIntoRequest(req, []hitl.SteerMessage{{Text: "one-time steering sentinel"}})
					return nil, nil
				},
				loader.BeforeModel,
			}})
			if err != nil {
				t.Fatal(err)
			}
			store := session.InMemoryService()
			created, err := store.Create(ctx, &session.CreateRequest{AppName: "testapp", UserID: "user", SessionID: "session"})
			if err != nil {
				t.Fatal(err)
			}
			for i, ev := range []*session.Event{
				{ID: "old-user", InvocationID: "old-turn", Author: "user", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText(oldText, genai.RoleUser)}},
				{ID: "old-model", InvocationID: "old-turn", Author: "testagent", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("older answer", genai.RoleModel), UsageMetadata: &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: bill}}},
				{ID: "recent-user", InvocationID: "recent-turn", Author: "user", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("recent question", genai.RoleUser)}},
				{ID: "tool-call", InvocationID: "recent-turn", Author: "testagent", LLMResponse: adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "lookup-id", Name: "lookup", Args: map[string]any{"query": "recent arguments"}}}}}}},
				{ID: "tool-result", InvocationID: "recent-turn", Author: "testagent", LLMResponse: adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "lookup-id", Name: "lookup", Response: map[string]any{"result": "recent result"}}}}}}},
				{ID: "recent-model", InvocationID: "recent-turn", Author: "testagent", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("recent answer", genai.RoleModel)}},
			} {
				ev.Timestamp = time.Unix(int64(i+1), 0)
				if err := store.AppendEvent(ctx, created.Session, ev); err != nil {
					t.Fatal(err)
				}
			}
			summarizer := &steeringSummarizer{broker: broker}
			spanStart := len(recorder.Ended())
			run, err := runner.New(runner.Config{AppName: "testapp", Agent: root, SessionService: store, Compaction: compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: b.CompactionThreshold, Summarizer: summarizer})})
			if err != nil {
				t.Fatal(err)
			}
			var estimate int64
			for ev, err := range run.Run(ctx, "user", "session", genai.NewContentFromText("current question", genai.RoleUser), agent.RunConfig{}) {
				if err != nil {
					t.Fatal(err)
				}
				if ev.UsageMetadata != nil && !ev.Partial {
					if ev.UsageMetadata.PromptTokenCount != bill {
						t.Fatalf("billing count changed: %v", ev.UsageMetadata)
					}
					estimate, _ = contracts.MetadataTokenCount(ev.CustomMetadata, contracts.EstimatedInputTokensMetadataKey)
				}
			}
			var input strings.Builder
			var pairedCall, pairedResult bool
			for _, msg := range backend.request.Messages {
				input.WriteString(msg.Content)
				for _, call := range msg.ToolCalls {
					pairedCall = pairedCall || call.ID == "lookup-id" && strings.Contains(string(call.Arguments), "recent arguments")
				}
				pairedResult = pairedResult || msg.Role == "tool" && msg.ToolCallID == "lookup-id" && strings.Contains(msg.Content, "recent result")
				input.WriteByte('\n')
			}
			sent := input.String()
			wantRecent := !large
			if pairedCall != wantRecent || pairedResult != wantRecent || strings.Contains(sent, "recent answer") != wantRecent {
				t.Fatalf("full rewrite=%v: recent call=%v result=%v answer=%v", large, pairedCall, pairedResult, strings.Contains(sent, "recent answer"))
			}
			if estimate == 0 || len(backend.requests) != 1 {
				t.Fatalf("missing estimate or request: estimate %d, calls %d", estimate, len(backend.requests))
			}
			for _, marker := range []string{"keep these instructions", "current question", "one-time steering sentinel", "steering before summary", "workspace sentinel"} {
				if strings.Count(sent, marker) != 1 {
					t.Fatalf("request lost or duplicated %q", marker)
				}
			}
			var wantDelivered = []string{"steering before summary"}
			if large {
				if !slices.Equal(summarizer.window, []string{"old-user", "old-model", "recent-user", "tool-call", "tool-result", "recent-model"}) {
					t.Fatalf("expected full history including the latest tool pair, got %v", summarizer.window)
				}
				wantDelivered = append(wantDelivered, "steering during summary")
				if strings.Count(sent, "steering during summary") != 1 || strings.Count(sent, "[用户实时补充引导") != 2 {
					t.Fatal("queued steering did not reach the same main request in one block")
				}
				var summarySpan, mainSpan bool
				for _, span := range recorder.Ended()[spanStart:] {
					attrs := make(map[attribute.Key]attribute.Value)
					for _, attr := range span.Attributes() {
						attrs[attr.Key] = attr.Value
					}
					if strings.HasPrefix(span.Name(), "compact_events ") {
						summarySpan = attrs["gen_ai.compaction.token_threshold"].AsInt64() == int64(b.CompactionThreshold) &&
							attrs["tuka.compaction.budget_before_tokens"].AsInt64() >= int64(b.CompactionThreshold)
					}
					if strings.HasPrefix(span.Name(), "generate_content ") {
						mainSpan = attrs["tuka.compaction.budget_after_tokens"].AsInt64() > estimate &&
							attrs["tuka.compaction.budget_after_tokens"].AsInt64() < int64(b.CompactionThreshold)
					}
				}
				if !summarySpan || !mainSpan {
					t.Fatalf("missing compaction budget telemetry: summary span=%v, main span=%v", summarySpan, mainSpan)
				}
				if summarizer.calls != 1 || !strings.Contains(sent, "compacted history") || strings.Contains(sent, "older request sentinel") || estimate >= int64(b.CompactionThreshold) {
					t.Fatalf("expected one compacted request, summary calls=%d, sent estimate=%d", summarizer.calls, estimate)
				}
				if largeEstimate != 0 && estimate != largeEstimate {
					t.Fatalf("billing usage changed post-compaction estimate: %d vs %d", estimate, largeEstimate)
				}
				largeEstimate = estimate
			} else {
				if summarizer.calls != 0 || !strings.Contains(sent, "older request sentinel") {
					t.Fatal("historical billing usage triggered compaction")
				}
				if smallEstimate != 0 && estimate != smallEstimate {
					t.Fatalf("billing usage changed estimate: %d vs %d", estimate, smallEstimate)
				}
				smallEstimate = estimate
			}
			var gotDelivered []string
			for _, msg := range delivered {
				gotDelivered = append(gotDelivered, msg.Text)
			}
			if !slices.Equal(gotDelivered, wantDelivered) || len(broker.Pending("user", "session")) != 0 {
				t.Fatalf("delivered steering = %v, want %v", gotDelivered, wantDelivered)
			}
		}
	}
}

func TestRunnerCompactionStopsAfterThreeFailuresAndResetsNextTurn(t *testing.T) {
	ctx := t.Context()
	summarizer := &recordingSummarizer{err: errors.New("fixture summarizer unavailable")}
	backend := &recordingBackend{}
	b := &Bridge{Backend: backend, DefaultModel: "fixture-model", ContextEstimator: &contextusage.Estimator{}, CompactionThreshold: 160}
	answer := []tukamodel.StreamEvent{
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "answer"},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}
	// Start above budget with no compactable history. Tool rounds build a window
	// later in the same invocation, so early skips must not use a retry slot.
	var attemptsByRound []int
	toolEvents := func(round int) []tukamodel.StreamEvent {
		return []tukamodel.StreamEvent{
			{Type: tukamodel.EventToolCallEnd, ToolCall: &tukamodel.ToolCall{ID: fmt.Sprintf("fixture-%d", round), Name: "fixture_tool", Arguments: []byte(`{}`)}},
			{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "tool_call"}},
		}
	}
	backend.events = toolEvents(0)
	fixtureTool, err := functiontool.New(functiontool.Config{Name: "fixture_tool", Description: "Return a fixture result"}, func(agent.Context, struct{}) (map[string]any, error) {
		attemptsByRound = append(attemptsByRound, summarizer.calls)
		if len(attemptsByRound) == 8 {
			backend.events = answer
		} else {
			backend.events = toolEvents(len(attemptsByRound))
		}
		return map[string]any{"ok": true}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	root, err := llmagent.New(llmagent.Config{Name: "testagent", Model: b, Instruction: strings.Repeat("always over budget ", 200), Tools: []tool.Tool{fixtureTool}})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{
		AppName: "testapp", Agent: root, SessionService: session.InMemoryService(), AutoCreateSession: true,
		Compaction: compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: b.CompactionThreshold, Summarizer: summarizer}),
	})
	if err != nil {
		t.Fatal(err)
	}
	for i, question := range []string{"first question", "next question"} {
		var answered bool
		for ev, err := range run.Run(ctx, "user", "session", genai.NewContentFromText(question, genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
			answered = answered || ev.Content != nil && len(ev.Content.Parts) == 1 && ev.Content.Parts[0].Text == "answer"
		}
		if !answered || summarizer.calls != 3+i {
			t.Fatalf("turn %d: answered=%v, summary calls=%d, attempts by tool round=%v", i+1, answered, summarizer.calls, attemptsByRound)
		}
	}
	if want := []int{0, 1, 2, 3, 3, 3, 3, 3}; !slices.Equal(attemptsByRound, want) {
		t.Fatalf("attempts by tool round = %v, want %v", attemptsByRound, want)
	}
}

func TestRunnerCompactionStreamsLifecycleStatusEvents(t *testing.T) {
	for _, tc := range []struct {
		name       string
		summaryErr error
		wantEnd    string
		reject     bool
	}{
		{name: "completed", wantEnd: contracts.CompactionStatusCompleted},
		{name: "failed", summaryErr: errors.New("summarizer down"), wantEnd: contracts.CompactionStatusFailed},
		{name: "switch rejected before compaction", reject: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			backend := &recordingBackend{events: []tukamodel.StreamEvent{
				{Type: tukamodel.EventTextStart},
				{Type: tukamodel.EventTextDelta, Delta: "answer"},
				{Type: tukamodel.EventResponseDone, Model: "fixture-v1", Finish: &tukamodel.Finish{Reason: "stop"}},
			}}
			b := &Bridge{
				Backend:             backend,
				DefaultModel:        "fixture-model",
				ContextEstimator:    &contextusage.Estimator{},
				CompactionThreshold: 10_000,
				CompactionRatio:     0.8,
			}
			root, err := agentapp.New(agentapp.Config{Name: "testagent", Model: b, Instruction: "keep instructions"})
			if err != nil {
				t.Fatal(err)
			}
			store := session.InMemoryService()
			created, err := store.Create(ctx, &session.CreateRequest{AppName: "testapp", UserID: "user", SessionID: "session-" + tc.name})
			if err != nil {
				t.Fatal(err)
			}
			for i, ev := range []*session.Event{
				{ID: "u1", InvocationID: "t1", Author: "user", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("older "+strings.Repeat("material ", 1500), genai.RoleUser)}},
				{ID: "a1", InvocationID: "t1", Author: "testagent", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("old answer", genai.RoleModel)}},
				{ID: "u2", InvocationID: "t2", Author: "user", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("recent q", genai.RoleUser)}},
				{ID: "a2", InvocationID: "t2", Author: "testagent", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("recent a", genai.RoleModel)}},
			} {
				ev.Timestamp = time.Unix(int64(i+1), 0)
				if err := store.AppendEvent(ctx, created.Session, ev); err != nil {
					t.Fatal(err)
				}
			}
			summarizer := &recordingSummarizer{err: tc.summaryErr}
			run, err := runner.New(runner.Config{
				AppName: "testapp", Agent: root, SessionService: store,
				Compaction: compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: b.CompactionThreshold, Summarizer: summarizer}),
			})
			if err != nil {
				t.Fatal(err)
			}

			var statuses []map[string]any
			var sawAnswer bool
			budget := TurnBudget{Limits: tukamodel.TokenLimits{Input: 1500}}
			if tc.reject {
				budget.PreviousModel = "larger-model"
				budget.PreviousLimits = tukamodel.TokenLimits{Input: 8000}
				budget.AcceptSwitch = func(agent.InvocationContext) error {
					t.Fatal("must not commit an oversized switch")
					return nil
				}
			}
			ctx = b.WithTurnBudget(ctx, budget)
			sawRejection := false
			blocked := false
			for ev, err := range run.Run(ctx, "user", "session-"+tc.name, genai.NewContentFromText("now", genai.RoleUser), agent.RunConfig{
				StreamingMode: agent.StreamingModeSSE,
			}) {
				if err != nil {
					if tc.summaryErr != nil && contracts.CodeOf(err) == contracts.ErrBudgetExceeded {
						blocked = true
						break
					}
					if tc.reject && contracts.CodeOf(err) == contracts.ErrModelSwitchContext {
						sawRejection = true
						break
					}
					t.Fatal(err)
				}
				if raw, ok := ev.CustomMetadata[contracts.CompactionStatusMetadataKey].(map[string]any); ok {
					if sawAnswer {
						t.Fatalf("compaction status arrived after model answer: %#v", raw)
					}
					statuses = append(statuses, raw)
					continue
				}
				if ev.Content != nil && len(ev.Content.Parts) > 0 && ev.Content.Parts[0].Text == "answer" {
					sawAnswer = true
				}
			}
			if tc.reject {
				if !sawRejection || len(backend.requests) != 0 || summarizer.calls != 0 || len(statuses) != 0 {
					t.Fatal("oversized switch must stop before either summarization or the main request")
				}
				return
			}
			if tc.summaryErr != nil {
				if !blocked || sawAnswer || len(backend.requests) != 0 {
					t.Fatal("must block oversized input after failed compression")
				}
			} else if !sawAnswer {
				t.Fatal("expected streamed model answer")
			}
			if len(statuses) != 2 {
				t.Fatalf("expected 2 compaction status updates (compacting + %s), got %d: %#v", tc.wantEnd, len(statuses), statuses)
			}
			if statuses[0]["threshold"] != 1200 || statuses[1]["threshold"] != 1200 {
				t.Fatalf("compaction should use the catalog-derived threshold, got %#v", statuses)
			}
			if statuses[0]["status"] != contracts.CompactionStatusCompacting {
				t.Fatalf("first status = %v, want %q", statuses[0]["status"], contracts.CompactionStatusCompacting)
			}
			if statuses[1]["status"] != tc.wantEnd {
				t.Fatalf("second status = %v, want %q", statuses[1]["status"], tc.wantEnd)
			}
			if statuses[0]["id"] == "" || statuses[0]["id"] != statuses[1]["id"] {
				t.Fatalf("mismatched compaction attempt ids: %#v vs %#v", statuses[0]["id"], statuses[1]["id"])
			}
			if tc.wantEnd == contracts.CompactionStatusCompleted {
				if statuses[1]["text"] != "compacted history" {
					t.Fatalf("completed summary text = %q, want %q", statuses[1]["text"], "compacted history")
				}
				if before, _ := statuses[1]["budget_before"].(int); before <= 0 {
					t.Fatalf("expected positive budget_before, got %#v", statuses[1]["budget_before"])
				}
				if after, _ := statuses[1]["budget_after"].(int); after <= 0 {
					t.Fatalf("expected positive budget_after, got %#v", statuses[1]["budget_after"])
				}
			}
		})
	}
}

func TestWorkerInheritsTurnModelAndIsolatesCompaction(t *testing.T) {
	summary := &Bridge{DefaultModel: "startup", Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingHigh}}
	child := &Bridge{DefaultModel: "startup", Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingLow}, CompactionRatio: 0.9}
	parent := &Bridge{DefaultModel: "startup", Summary: summary, Worker: child}
	child.ResolveBudget = func(_ context.Context, id string) TurnBudget {
		if id != "updated" {
			t.Fatalf("worker unexpectedly queried the catalog for %q", id)
		}
		return TurnBudget{Limits: tukamodel.TokenLimits{Context: 128000}}
	}
	first := parent.WithTurnModel(t.Context(), "model-a", tukamodel.ThinkingMax)
	first = parent.WithTurnBudget(first, TurnBudget{
		Limits:        tukamodel.TokenLimits{Context: 256000, Output: 4096},
		PreviousModel: "old", Rejection: &SwitchRejection{},
		AcceptSwitch: func(agent.InvocationContext) error { t.Fatal("worker committed parent switch"); return nil },
	})
	second := parent.WithTurnModel(t.Context(), "model-b", tukamodel.ThinkingAuto)
	second = parent.WithTurnBudget(second, TurnBudget{Limits: tukamodel.TokenLimits{Context: 500000}, TextOnly: true})
	parent.SetDefaults("updated", tukamodel.ThinkingMedium)
	for _, tc := range []struct {
		ctx   context.Context
		id    string
		level tukamodel.ThinkingLevel
		limit int64
	}{
		{first, "model-a", tukamodel.ThinkingMax, 256000},
		{second, "model-b", tukamodel.ThinkingAuto, 500000},
		{t.Context(), "updated", tukamodel.ThinkingMedium, 128000},
	} {
		ctx, threshold := child.BindWorker(tc.ctx, 8192, 450000)
		if threshold != int(float64(tc.limit)*.9) || child.SummaryLimit(ctx, 8192) != tc.limit {
			t.Fatalf("%s worker threshold=%d, input=%d", tc.id, threshold, child.SummaryLimit(ctx, 8192))
		}
		if budget := ctx.Value(turnBudgetKey{child}).(*TurnBudget); budget.AcceptSwitch != nil || budget.Rejection != nil || budget.PreviousModel != "" || budget.TextOnly != (tc.id == "model-b") {
			t.Fatalf("invalid worker snapshot: %+v", budget)
		}
		if tc.id != "updated" && summary.SummaryLimit(ctx, 8192) != tc.limit {
			t.Fatalf("%s summary lost its budget", tc.id)
		}
		for bridge, level := range map[*Bridge]tukamodel.ThinkingLevel{parent: tc.level, summary: tc.level, child: tukamodel.ThinkingLow} {
			_, req, err := bridge.prepare(ctx, &adkmodel.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("test", genai.RoleUser)}})
			if err != nil || req.Model != tc.id || req.Thinking.Level != level {
				t.Fatalf("expected %s/%s, got %s/%s: %v", tc.id, level, req.Model, req.Thinking.Level, err)
			}
		}
	}
}

func TestCatalogBudgetRestrictsWireOutputWithoutShrinkingInputWindow(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}}}}
	b := &Bridge{Backend: backend, DefaultModel: "test", CompactionRatio: .9, CompactionThreshold: 900000, InputLimitOverride: 150000}
	limits := tukamodel.TokenLimits{Input: 160000, Context: 180000, Output: 32768}
	if got := b.CompactionThresholdFor(limits); got != 135000 {
		t.Fatalf("got threshold %d, want 135000", got)
	}
	req := &adkmodel.LLMRequest{Config: &genai.GenerateContentConfig{MaxOutputTokens: 65536}, Contents: []*genai.Content{genai.NewContentFromText("test", genai.RoleUser)}}
	for _, err := range b.GenerateContent(b.WithTurnBudget(t.Context(), TurnBudget{Limits: limits}), req, false) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if backend.request.MaxOutputTokens != 32768 || req.Config.MaxOutputTokens != 65536 {
		t.Fatal("output not clamped on wire or shared request mutated")
	}

	// A shared context window must not subtract default max_output_tokens (e.g. Grok 256k context with 128k max output).
	shared := &Bridge{Backend: backend, DefaultModel: "grok-4.7-build-fast", CompactionRatio: .9, CompactionThreshold: 450000}
	grokBudget := shared.resolve(tukamodel.TokenLimits{Context: 256000}, 128000, shared.CompactionThreshold)
	if grokBudget.MaxInput != 256000 || grokBudget.MaxOutput != 128000 || grokBudget.Threshold != 230400 {
		t.Fatalf("unexpected shared window budget: %+v", grokBudget)
	}
}

func TestFirstTurnFullRewriteResumesAfterToolWithoutSuffix(t *testing.T) {
	const (
		task    = "inspect the fixture"
		payload = "large tool result "
		handoff = "fixture inspected"
	)
	db, err := sql.Open(sqlite.DriverName, filepath.Join(t.TempDir(), "session.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	store, err := database.NewSessionService(sqlite.Dialector{Conn: db})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.AutoMigrate(store); err != nil {
		t.Fatal(err)
	}
	dir, extra := t.TempDir(), t.TempDir()
	loader := workspace.Loader{Fallback: dir}
	wsPlugin, err := loader.Plugin(store)
	if err != nil {
		t.Fatal(err)
	}
	skills, err := skilltoolset.New(t.Context(), skilltoolset.Config{Source: loader.SkillSource(nil)})
	if err != nil {
		t.Fatal(err)
	}
	skillDir := filepath.Join(dir, ".agents", "skills", "fixture")
	if err := os.MkdirAll(skillDir, 0700); err != nil {
		t.Fatal(err)
	}
	editWorkspace := func(version string) error {
		if err := os.WriteFile(filepath.Join(dir, "AGENTS.md"), []byte("rules-"+version), 0600); err != nil {
			return err
		}
		return os.WriteFile(filepath.Join(skillDir, "SKILL.md"), []byte("---\nname: fixture\ndescription: catalog-"+version+"\n---\nbody"), 0600)
	}
	if err := editWorkspace("v1"); err != nil {
		t.Fatal(err)
	}
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventToolCallEnd, ToolCall: &tukamodel.ToolCall{ID: "read-1", Name: "read_fixture", Arguments: []byte(`{}`)}},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "tool_call"}},
	}}
	reads := 0
	read, err := functiontool.New(functiontool.Config{Name: "read_fixture", Description: "Read the fixture"}, func(agent.Context, struct{}) (map[string]any, error) {
		reads++
		if reads == 1 {
			if err := editWorkspace("v2"); err != nil {
				return nil, err
			}
			backend.events = []tukamodel.StreamEvent{
				{Type: tukamodel.EventToolCallEnd, ToolCall: &tukamodel.ToolCall{ID: "read-2", Name: "read_fixture", Arguments: []byte(`{}`)}},
				{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "tool_call"}},
			}
			return map[string]any{"content": strings.Repeat(payload, 2000)}, nil
		}
		if err := os.Remove(extra); err != nil {
			return nil, err
		}
		if err := editWorkspace("v3"); err != nil {
			return nil, err
		}
		backend.events = []tukamodel.StreamEvent{
			{Type: tukamodel.EventTextStart},
			{Type: tukamodel.EventTextDelta, Delta: "done"},
			{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
		}
		return map[string]any{"content": "short"}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	summaryBackend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: handoff},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	summary := &Bridge{Backend: summaryBackend, DefaultModel: "fixture-model", Role: "summary"}
	summarizer, err := contextcompact.NewSummarizer(contextcompact.Config{Model: summary})
	if err != nil {
		t.Fatal(err)
	}
	var anomalies []PromptCacheAnomaly
	main := &Bridge{
		Backend: backend, DefaultModel: "fixture-model", Summary: summary,
		ContextEstimator: &contextusage.Estimator{}, CompactionThreshold: 4096,
		AfterCompaction: agentapp.AfterCompaction(loader, store, skills),
		OnCacheAnomaly:  func(a PromptCacheAnomaly) { anomalies = append(anomalies, a) },
	}
	root, err := agentapp.New(agentapp.Config{
		Name: "main", Instruction: "static instruction", Model: main, Tools: []tool.Tool{read},
		Toolsets: []tool.Toolset{skills}, BeforeModelCallbacks: []llmagent.BeforeModelCallback{loader.BeforeModel, work.BeforeModel},
	})
	if err != nil {
		t.Fatal(err)
	}
	input, err := plugin.New(plugin.Config{Name: "input", OnUserMessageCallback: turncontext.MarkInput,
		BeforeRunCallback: func(ctx agent.InvocationContext) (*genai.Content, error) {
			if ctx.UserContent().Parts[0].Text != task {
				return nil, nil
			}
			e := session.NewEvent(ctx, "metadata-memory-"+ctx.InvocationID())
			e.Author = ctx.Agent().Name()
			e.Content = turncontext.BeforeInput(ctx.InvocationID(), "memory fixture")
			return nil, store.AppendEvent(ctx, ctx.Session(), e)
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{
		AppName: "testapp", Agent: root, SessionService: store, AutoCreateSession: true,
		PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{input, wsPlugin}},
		Compaction: compactionbridge.RunnerConfig(&compaction.Config{
			TokenThreshold: main.CompactionThreshold, EventRetentionSize: 0, Summarizer: summarizer,
		}),
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, err := range run.Run(work.Begin(t.Context(), nil), "user", "session", genai.NewContentFromText(task, genai.RoleUser), agent.RunConfig{MaxLLMCalls: 3},
		runner.WithStateDelta(map[string]any{workspace.RootsKey: []string{dir, extra}})) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if reads != 2 || len(backend.requests) != 3 || len(summaryBackend.requests) != 1 {
		t.Fatalf("main calls=%d, summary calls=%d; want 3 and 1", len(backend.requests), len(summaryBackend.requests))
	}
	for _, messages := range [][]tukamodel.Message{backend.requests[0].Messages, summaryBackend.request.Messages} {
		if len(messages) < 3 || messages[1].Content != "memory fixture" || messages[2].Content != task {
			t.Fatal("main and summary fork must share the same context-before-input prefix")
		}
	}
	if !slices.ContainsFunc(summaryBackend.request.Messages, func(m tukamodel.Message) bool {
		return m.Role == "tool" && strings.Contains(m.Content, payload)
	}) {
		t.Fatal("summary request did not include the tool result")
	}

	// On turn one the live user instruction precedes the summary. With no
	// request-only suffix, the ADK provider adapter must supply the final user turn.
	var messages []tukamodel.Message
	var roles []string
	var text strings.Builder
	for _, m := range backend.requests[1].Messages {
		if m.Role == "system" {
			continue
		}
		if len(m.ToolCalls) != 0 || strings.Contains(m.Content, payload) {
			t.Fatal("compacted tool exchange leaked into the resumed request")
		}
		messages = append(messages, m)
		roles = append(roles, m.Role)
		text.WriteString(m.Content)
	}
	if !slices.Equal(roles, []string{"user", "assistant", "user"}) {
		t.Fatalf("resumed roles = %v, want [user assistant user]", roles)
	}
	if messages[0].Content != task || strings.Count(text.String(), task) != 1 ||
		!strings.Contains(messages[1].Content, handoff) || strings.Count(text.String(), handoff) != 1 ||
		messages[2].Content != compactionbridge.ContinuationPrompt {
		t.Fatal("expected one original instruction, one summary and a non-empty continuation")
	}
	// A second post-compaction request shares everything through the summary,
	// but the request-only continuation must not appear in the tool history.
	first, next := backend.requests[1], backend.requests[2]
	prefix := first.Messages[:len(first.Messages)-1]
	if len(next.Messages) <= len(prefix) || !reflect.DeepEqual(prefix, next.Messages[:len(prefix)]) ||
		!reflect.DeepEqual(first.Tools, next.Tools) || first.PromptCacheKey == "" || first.PromptCacheKey != next.PromptCacheKey ||
		next.Messages[len(prefix)].Role != "assistant" || slices.ContainsFunc(next.Messages, func(m tukamodel.Message) bool { return m.Content == compactionbridge.ContinuationPrompt }) {
		t.Fatal("post-compaction prefix changed or continuation leaked into history")
	}

	// The fork uses v1. The very first resumed call must already use v2.
	// Neither a subsequent tool step nor reopening the session may pick up v3.
	for _, err := range run.Run(work.Begin(t.Context(), nil), "user", "session", genai.NewContentFromText("follow up", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatal(err)
		}
	}
	before := backend.requests[0].Messages[0].Content
	if !strings.Contains(before, "rules-v1") || !strings.Contains(before, "catalog-v1") || summaryBackend.request.Messages[0].Content != before {
		t.Fatal("summary fork did not retain the original system prefix")
	}
	want := strings.NewReplacer("rules-v1", "rules-v2", "catalog-v1", "catalog-v2").Replace(before)
	for i, req := range backend.requests[1:] {
		if req.Messages[0].Content != want || req.PromptCacheKey != first.PromptCacheKey || !reflect.DeepEqual(req.Tools, first.Tools) {
			t.Errorf("resumed call %d has a stale or unstable workspace prefix", i+1)
		}
	}
	// After the second tool moves a root, only the dynamic tail changes.
	n := len(next.Messages)
	if next.Messages[n-2].Role != "tool" || next.Messages[n-1].Role != "user" || !strings.Contains(next.Messages[n-1].Content, "[Tuka workspace update") ||
		len(backend.requests[3].Messages) != n+2 || !reflect.DeepEqual(backend.requests[3].Messages[:n], next.Messages) {
		t.Fatal("the post-tool notice was misplaced, duplicated or lost during SQLite replay")
	}
	if len(anomalies) != 0 {
		t.Errorf("unexpected cache anomaly after foreground compaction: %s", anomalies[0].Code)
	}
	stored, err := store.Get(t.Context(), &session.GetRequest{AppName: "testapp", UserID: "user", SessionID: "session"})
	if err != nil {
		t.Fatal(err)
	}
	var snapshots int
	for e := range stored.Session.Events().All() {
		if workspace.IsSnapshot(e) {
			snapshots++
		}
	}
	if snapshots != 3 || len(summaryBackend.requests) != 1 {
		t.Fatalf("got %d snapshots and %d summaries, want 3 and 1", snapshots, len(summaryBackend.requests))
	}
}

func TestFullRewriteCacheSafeForkMatchesMainPrefixAndHostedTools(t *testing.T) {
	ctx := t.Context()
	mainBackend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "main-reply"},
		{Type: tukamodel.EventResponseDone, Model: "fixture-model", Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	summaryBackend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "Conversation Language: Simplified Chinese\n\n## Background, Project Context & User Goal\n完整交接。"},
		{Type: tukamodel.EventResponseDone, Model: "fixture-model", Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	var summaryAnomalies []PromptCacheAnomaly
	hosted := []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}}
	summaryBridge := &Bridge{
		Backend:          summaryBackend,
		DefaultModel:     "fixture-model",
		Role:             "summary",
		ContextEstimator: &contextusage.Estimator{},
		OnCacheAnomaly:   func(a PromptCacheAnomaly) { summaryAnomalies = append(summaryAnomalies, a) },
	}
	mainBridge := &Bridge{
		Backend:             mainBackend,
		DefaultModel:        "fixture-model",
		Role:                "main",
		HostedTools:         hosted,
		Summary:             summaryBridge,
		ContextEstimator:    &contextusage.Estimator{},
		CompactionThreshold: 1200,
	}
	summarizer, err := contextcompact.NewSummarizer(contextcompact.Config{Model: summaryBridge})
	if err != nil {
		t.Fatal(err)
	}
	dummyTool, err := functiontool.New(functiontool.Config{Name: "Read", Description: "read file"}, func(_ agent.Context, args struct {
		Path string `json:"path"`
	}) (map[string]any, error) {
		return map[string]any{"content": args.Path}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	root, err := agentapp.New(agentapp.Config{
		Name:        "main",
		Model:       mainBridge,
		Instruction: "static root instruction",
		Tools:       []tool.Tool{dummyTool},
		Now:         func() time.Time { return time.Date(2026, 12, 12, 12, 0, 0, 0, time.UTC) },
	})
	if err != nil {
		t.Fatal(err)
	}
	store := session.InMemoryService()
	created, err := store.Create(ctx, &session.CreateRequest{AppName: "main", UserID: "u1", SessionID: "s-fork"})
	if err != nil {
		t.Fatal(err)
	}
	// Seed an older large turn that stays under threshold until turn 2 pushes over.
	older := session.NewEvent(ctx, "inv-1")
	older.Author = "user"
	older.Content = genai.NewContentFromText("turn1: "+strings.Repeat("历史详情 ", 700), genai.RoleUser)
	if err := store.AppendEvent(ctx, created.Session, older); err != nil {
		t.Fatal(err)
	}
	olderReply := session.NewEvent(ctx, "inv-1")
	olderReply.Author = "main"
	olderReply.Content = genai.NewContentFromText("turn1-answer", genai.RoleModel)
	if err := store.AppendEvent(ctx, created.Session, olderReply); err != nil {
		t.Fatal(err)
	}

	run, err := runner.New(runner.Config{
		AppName:        "main",
		Agent:          root,
		SessionService: store,
		Compaction: compactionbridge.RunnerConfig(&compaction.Config{
			TokenThreshold:     1200,
			EventRetentionSize: 0,
			Summarizer:         summarizer,
		}),
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, runErr := range run.Run(ctx, "u1", "s-fork", genai.NewContentFromText("turn2: current question", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatal(runErr)
		}
	}
	if len(summaryBackend.requests) != 1 || len(mainBackend.requests) != 1 {
		t.Fatalf("summary=%d main=%d, want 1 and 1", len(summaryBackend.requests), len(mainBackend.requests))
	}
	if len(summaryAnomalies) != 0 {
		t.Fatalf("summary bridge should not emit cache anomalies, got %+v", summaryAnomalies)
	}
	sumReq := summaryBackend.requests[0]
	mainReq := mainBackend.requests[0]
	if sumReq.PromptCacheKey == "" || sumReq.PromptCacheKey != mainReq.PromptCacheKey {
		t.Fatalf("PromptCacheKey mismatch: summary=%q main=%q", sumReq.PromptCacheKey, mainReq.PromptCacheKey)
	}
	if sumReq.ToolChoice != tukamodel.ToolChoiceNone {
		t.Fatalf("summary ToolChoice = %q, want %q", sumReq.ToolChoice, tukamodel.ToolChoiceNone)
	}
	if mainReq.ToolChoice != tukamodel.ToolChoiceAuto {
		t.Fatalf("main ToolChoice = %q, want auto", mainReq.ToolChoice)
	}
	if !slices.Equal(sumReq.HostedTools, hosted) || !slices.Equal(mainReq.HostedTools, hosted) {
		t.Fatalf("HostedTools mismatch: summary=%+v main=%+v", sumReq.HostedTools, mainReq.HostedTools)
	}
	if len(sumReq.Tools) != len(mainReq.Tools) || len(sumReq.Tools) != 1 || sumReq.Tools[0].Name != "Read" {
		t.Fatalf("Tools mismatch: summary=%+v main=%+v", sumReq.Tools, mainReq.Tools)
	}
	// Summary request must contain system + turn1 + turn1-answer + turn2 (liveHead) + compaction prompt.
	var sawLiveHead, sawCompactionPrompt bool
	for _, m := range sumReq.Messages {
		if strings.Contains(m.Content, "turn2: current question") {
			sawLiveHead = true
		}
		if m.Role == "user" && strings.Contains(m.Content, "Context Compaction Request") {
			sawCompactionPrompt = true
		}
	}
	if !sawLiveHead || !sawCompactionPrompt {
		t.Fatalf("summary missing liveHead=%v or compactionPrompt=%v", sawLiveHead, sawCompactionPrompt)
	}
	// Resumed main request must have compacted summary + liveHead, with old turn1 fully replaced.
	var sawSummaryInMain, sawOldTurnInMain, sawLiveHeadInMain bool
	for _, m := range mainReq.Messages {
		if m.Role == "assistant" && strings.Contains(m.Content, "完整交接") {
			sawSummaryInMain = true
		}
		if strings.Contains(m.Content, "turn1: ") {
			sawOldTurnInMain = true
		}
		if m.Role == "user" && strings.Contains(m.Content, "turn2: current question") {
			sawLiveHeadInMain = true
		}
	}
	if !sawSummaryInMain || sawOldTurnInMain || !sawLiveHeadInMain {
		t.Fatalf("resumed main request unexpected: summary=%v old=%v liveHead=%v", sawSummaryInMain, sawOldTurnInMain, sawLiveHeadInMain)
	}
}

func TestFullRewriteSummarizesOnlyTheSelectedBranch(t *testing.T) {
	for _, selectedBranch := range []string{"parent", "parent.child"} {
		t.Run(selectedBranch, func(t *testing.T) {
			ctx := t.Context()
			summaryBackend := &recordingBackend{events: []tukamodel.StreamEvent{
				{Type: tukamodel.EventTextStart},
				{Type: tukamodel.EventTextDelta, Delta: "handoff"},
				{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
			}}
			summaryBridge := &Bridge{Backend: summaryBackend, DefaultModel: "fixture-model", Role: "summary"}
			summarizer, err := contextcompact.NewSummarizer(contextcompact.Config{Model: summaryBridge})
			if err != nil {
				t.Fatal(err)
			}
			otherBranch := "parent.child"
			if selectedBranch == otherBranch {
				otherBranch = "parent"
			}
			mainBackend := &recordingBackend{events: summaryBackend.events}
			child, err := llmagent.New(llmagent.Config{
				Name: "child", Instruction: "branch fixture system instruction",
				Model: &Bridge{
					Backend: mainBackend, DefaultModel: "fixture-model", Summary: summaryBridge,
					ContextEstimator: &contextusage.Estimator{}, CompactionThreshold: 100,
				},
			})
			if err != nil {
				t.Fatal(err)
			}
			root, err := agent.New(agent.Config{
				Name: "parent", SubAgents: []agent.Agent{child},
				Run: func(ic agent.InvocationContext) iter.Seq2[*session.Event, error] {
					branch := "parent.child"
					return child.Run(ic.WithICDelta(&agent.InvocationContextDelta{Agent: &child, Branch: &branch}))
				},
			})
			if err != nil {
				t.Fatal(err)
			}
			store := session.InMemoryService()
			created, err := store.Create(ctx, &session.CreateRequest{AppName: "parent", UserID: "u", SessionID: "s"})
			if err != nil {
				t.Fatal(err)
			}
			oldTime := time.Now().Add(-time.Hour)
			for i, branch := range []string{selectedBranch, otherBranch} {
				ev := session.NewEvent(ctx, fmt.Sprintf("inv-%d", i))
				ev.Author, ev.Branch, ev.Timestamp = "user", branch, oldTime.Add(time.Duration(i)*time.Minute)
				text := "excluded branch text"
				if i == 0 {
					text = "selected branch text " + strings.Repeat("history ", 500)
				}
				ev.Content = genai.NewContentFromText(text, genai.RoleUser)
				if err := store.AppendEvent(ctx, created.Session, ev); err != nil {
					t.Fatal(err)
				}
			}
			run, err := runner.New(runner.Config{
				AppName: "parent", Agent: root, SessionService: store,
				Compaction: compactionbridge.RunnerConfig(&compaction.Config{
					TokenThreshold: 100, EventRetentionSize: 0, Summarizer: summarizer,
				}),
			})
			if err != nil {
				t.Fatal(err)
			}
			for _, err := range run.Run(ctx, "u", "s", genai.NewContentFromText("live head", genai.RoleUser), agent.RunConfig{}) {
				if err != nil {
					t.Fatal(err)
				}
			}
			if len(summaryBackend.requests) != 1 || len(mainBackend.requests) != 1 {
				t.Fatalf("summary requests=%d, main requests=%d, want one each", len(summaryBackend.requests), len(mainBackend.requests))
			}
			sumMessages := summaryBackend.requests[0].Messages
			if !slices.ContainsFunc(sumMessages, func(m tukamodel.Message) bool { return strings.Contains(m.Content, "selected branch text") }) {
				t.Fatal("summary missed the selected branch")
			}
			if slices.ContainsFunc(sumMessages, func(m tukamodel.Message) bool {
				return strings.Contains(m.Content, "excluded branch text") || strings.Contains(m.Content, "live head")
			}) {
				t.Fatal("summary included content outside the selected window")
			}
			if !slices.ContainsFunc(mainBackend.requests[0].Messages, func(m tukamodel.Message) bool {
				return strings.Contains(m.Content, "excluded branch text")
			}) {
				t.Fatal("the other branch was not visible to the child agent")
			}
		})
	}
}

func TestCompactedWorkReplay(t *testing.T) {
	for _, foreground := range []bool{true, false} {
		t.Run(fmt.Sprintf("foreground=%t", foreground), func(t *testing.T) {
			ctx := t.Context()
			store := session.InMemoryService()
			created, err := store.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "user", SessionID: "session"})
			if err != nil {
				t.Fatal(err)
			}
			for i, c := range []*genai.Content{
				genai.NewContentFromText(strings.Repeat("large request ", 4000), genai.RoleUser),
				{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "todo", Name: "update_todos", Args: map[string]any{"todos": []any{map[string]any{"id": "t1", "content": "verify work", "status": "pending"}}}}}}},
				{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "todo", Name: "update_todos", Response: map[string]any{"active": true}}}}},
				genai.NewContentFromText("old answer", genai.RoleModel),
			} {
				e := &session.Event{ID: fmt.Sprint(i), InvocationID: "old", Timestamp: time.Unix(int64(i+1), 0), Author: "testagent", LLMResponse: adkmodel.LLMResponse{Content: c}}
				if i == 0 {
					e.Author = "user"
				}
				if err := store.AppendEvent(ctx, created.Session, e); err != nil {
					t.Fatal(err)
				}
			}
			summary := &recordingSummarizer{}
			if !foreground {
				result := compactionbridge.CompactIdle(ctx, compactionbridge.IdleOptions{Session: created.Session, Sessions: store, Summarizer: summary})
				if !result.Compacted {
					t.Fatalf("compaction failed: %+v", result)
				}
			}
			backend := &recordingBackend{events: []tukamodel.StreamEvent{
				{Type: tukamodel.EventTextStart}, {Type: tukamodel.EventTextDelta, Delta: "answer"},
				{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
			}}
			b := &Bridge{Backend: backend, DefaultModel: "fixture", Role: "main", ContextEstimator: &contextusage.Estimator{}, CompactionThreshold: 4096}
			root, err := agentapp.New(agentapp.Config{Name: "testagent", Model: b, BeforeModelCallbacks: []llmagent.BeforeModelCallback{work.BeforeModel}})
			if err != nil {
				t.Fatal(err)
			}
			run, err := runner.New(runner.Config{AppName: "app", Agent: root, SessionService: store, Compaction: compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: b.CompactionThreshold, Summarizer: summary})})
			if err != nil {
				t.Fatal(err)
			}
			var first []tukamodel.Message
			for _, question := range []string{"/plan\ncontinue", "next"} {
				stored, err := store.Get(ctx, &session.GetRequest{AppName: "app", UserID: "user", SessionID: "session"})
				if err != nil {
					t.Fatal(err)
				}
				input := genai.NewContentFromText(question, genai.RoleUser)
				if work.IsPlanMessage(question) {
					input = genai.NewContentFromText("/plan\n", genai.RoleUser)
					input.Parts = append(input.Parts, genai.NewPartFromText("continue"))
				}
				for _, err := range run.Run(work.Begin(ctx, stored.Session), "user", "session", input, agent.RunConfig{}) {
					if err != nil {
						t.Fatal(err)
					}
				}
				msgs := backend.request.Messages
				for i, msg := range msgs {
					if strings.Contains(msg.Content, "verify work") {
						t.Fatalf("unexpected synthetic work checkpoint at %d: %+v", i, msg)
					}
				}
				if summary.calls != 1 || msgs[len(msgs)-1].Content != question {
					t.Fatalf("got %d summaries, %d messages, last=%q", summary.calls, len(msgs), msgs[len(msgs)-1].Content)
				}
				if first != nil && (len(msgs) <= len(first) || !reflect.DeepEqual(first, msgs[:len(first)])) {
					t.Fatal("compacted prefix changed after reload")
				}
				first = msgs
			}
		})
	}
}

func TestContinuationOnlyOnRequestCopy(t *testing.T) {
	b := &Bridge{DefaultModel: "fixture"}
	summary := genai.NewContentFromText("summary", genai.RoleModel)
	user := genai.NewContentFromText("steer", genai.RoleUser)
	shared := []*genai.Content{summary, user}
	for _, tc := range []struct {
		input []*genai.Content
		want  int
	}{{nil, 0}, {shared[:1], 1}, {shared, 0}, {[]*genai.Content{summary, nil}, 1}, {[]*genai.Content{{Role: genai.RoleUser, Parts: []*genai.Part{{InlineData: &genai.Blob{MIMEType: "image/png", Data: []byte{1}}}}}}, 0}} {
		req := &adkmodel.LLMRequest{Contents: tc.input}
		for range 2 {
			normalized, _, err := b.prepare(t.Context(), req)
			if err != nil {
				t.Fatal(err)
			}
			if len(normalized.Contents) != len(tc.input)+tc.want || shared[1] != user {
				t.Fatal("incorrect or shared continuation")
			}
			req = normalized
		}
	}
}

func TestWorkerExplicitThinkingOverridesCatalogPreference(t *testing.T) {
	for _, tc := range []struct {
		level    tukamodel.ThinkingLevel
		explicit bool
		want     tukamodel.ThinkingLevel
	}{
		{tukamodel.ThinkingAuto, false, tukamodel.ThinkingLow},
		{tukamodel.ThinkingAuto, true, tukamodel.ThinkingAuto},
		{tukamodel.ThinkingHigh, true, tukamodel.ThinkingHigh},
		{tukamodel.ThinkingXHigh, true, tukamodel.ThinkingAuto},
	} {
		backend := &recordingBackend{events: []tukamodel.StreamEvent{{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}}}}
		b := &Bridge{Backend: backend, DefaultModel: "test", Role: "worker", Thinking: tukamodel.ThinkingRequest{Level: tc.level}, ExplicitWorkerThinking: tc.explicit}
		ctx := b.WithTurnBudget(t.Context(), TurnBudget{WorkerThinking: tukamodel.ThinkingLow, ThinkingLevels: []tukamodel.ThinkingLevel{tukamodel.ThinkingLow, tukamodel.ThinkingHigh}})
		req := &adkmodel.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("test", genai.RoleUser)}}
		for _, err := range b.GenerateContent(ctx, req, false) {
			if err != nil {
				t.Fatal(err)
			}
		}
		if got := backend.request.Thinking.Level; got != tc.want {
			t.Errorf("%s explicit=%v got %s, want %s", tc.level, tc.explicit, got, tc.want)
		}
	}
}

func TestF2ThresholdBoundaries(t *testing.T) {
	measureOutgoing := func(t *testing.T, bill int32) int {
		t.Helper()
		ctx := t.Context()
		backend := &recordingBackend{events: []tukamodel.StreamEvent{
			{Type: tukamodel.EventTextStart},
			{Type: tukamodel.EventTextDelta, Delta: "ok"},
			{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
		}}
		b := &Bridge{Backend: backend, DefaultModel: "fixture", ContextEstimator: &contextusage.Estimator{}, CompactionThreshold: 0}
		root, err := agentapp.New(agentapp.Config{Name: "agent", Model: b, Instruction: "sys"})
		if err != nil {
			t.Fatal(err)
		}
		store := session.InMemoryService()
		c, err := store.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u", SessionID: "s"})
		if err != nil {
			t.Fatal(err)
		}
		for i, ev := range []*session.Event{
			{ID: "u1", InvocationID: "t1", Author: "user", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText(strings.Repeat("history ", 40), genai.RoleUser)}},
			{ID: "a1", InvocationID: "t1", Author: "agent", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("answer", genai.RoleModel), UsageMetadata: &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: bill}}},
		} {
			ev.Timestamp = time.Unix(int64(i+1), 0)
			if err := store.AppendEvent(ctx, c.Session, ev); err != nil {
				t.Fatal(err)
			}
		}
		run, err := runner.New(runner.Config{AppName: "app", Agent: root, SessionService: store})
		if err != nil {
			t.Fatal(err)
		}
		for _, err := range run.Run(ctx, "u", "s", genai.NewContentFromText("now", genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		est, err := b.measure(ctx, backend.request)
		if err != nil {
			t.Fatal(err)
		}
		if est.BudgetUsed() <= 0 {
			t.Fatal("failed to measure outgoing budget")
		}
		return est.BudgetUsed()
	}

	budget := measureOutgoing(t, 200_000)
	for _, tc := range []struct {
		name      string
		threshold int
		bill      int32
		wantCalls int
	}{
		{"disabled threshold", 0, 200_000, 0},
		{"T-1 triggers (budget > T)", budget - 1, 10, 1},
		{"T triggers (budget == T)", budget, 10, 1},
		{"T+1 skips (budget < T)", budget + 1, 200_000, 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			backend := &recordingBackend{events: []tukamodel.StreamEvent{
				{Type: tukamodel.EventTextStart},
				{Type: tukamodel.EventTextDelta, Delta: "ok"},
				{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
			}}
			b := &Bridge{Backend: backend, DefaultModel: "fixture", ContextEstimator: &contextusage.Estimator{}, CompactionThreshold: tc.threshold}
			root, err := agentapp.New(agentapp.Config{Name: "agent", Model: b, Instruction: "sys"})
			if err != nil {
				t.Fatal(err)
			}
			store := session.InMemoryService()
			c, err := store.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u", SessionID: "s"})
			if err != nil {
				t.Fatal(err)
			}
			for i, ev := range []*session.Event{
				{ID: "u1", InvocationID: "t1", Author: "user", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText(strings.Repeat("history ", 40), genai.RoleUser)}},
				{ID: "a1", InvocationID: "t1", Author: "agent", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("answer", genai.RoleModel), UsageMetadata: &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: tc.bill}}},
			} {
				ev.Timestamp = time.Unix(int64(i+1), 0)
				if err := store.AppendEvent(ctx, c.Session, ev); err != nil {
					t.Fatal(err)
				}
			}
			sum := &recordingSummarizer{}
			cfg := runner.Config{AppName: "app", Agent: root, SessionService: store}
			if tc.threshold > 0 {
				cfg.Compaction = compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: tc.threshold, Summarizer: sum})
			}
			run, err := runner.New(cfg)
			if err != nil {
				t.Fatal(err)
			}
			for _, err := range run.Run(ctx, "u", "s", genai.NewContentFromText("now", genai.RoleUser), agent.RunConfig{}) {
				if err != nil {
					t.Fatal(err)
				}
			}
			if sum.calls != tc.wantCalls {
				t.Fatalf("%s (budget=%d T=%d bill=%d): summary calls=%d, want %d", tc.name, budget, tc.threshold, tc.bill, sum.calls, tc.wantCalls)
			}
		})
	}
}

func TestF7PostWriteCallbackFailureDoesNotDuplicateCheckpoint(t *testing.T) {
	ctx := t.Context()
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "ok"},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	cbCalls := 0
	b := &Bridge{
		Backend:             backend,
		DefaultModel:        "fixture",
		ContextEstimator:    &contextusage.Estimator{},
		CompactionThreshold: 100,
		AfterCompaction: func(agent.InvocationContext, *adkmodel.LLMRequest) error {
			cbCalls++
			return errors.New("refresh boom")
		},
	}
	root, err := agentapp.New(agentapp.Config{Name: "agent", Model: b, Instruction: "sys"})
	if err != nil {
		t.Fatal(err)
	}
	store := session.InMemoryService()
	c, err := store.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	for i, ev := range []*session.Event{
		{ID: "u1", InvocationID: "t1", Author: "user", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText(strings.Repeat("payload ", 80), genai.RoleUser)}},
		{ID: "a1", InvocationID: "t1", Author: "agent", LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("answer", genai.RoleModel)}},
	} {
		ev.Timestamp = time.Unix(int64(i+1), 0)
		if err := store.AppendEvent(ctx, c.Session, ev); err != nil {
			t.Fatal(err)
		}
	}
	sum := &recordingSummarizer{}
	run, err := runner.New(runner.Config{
		AppName: "app", Agent: root, SessionService: store,
		Compaction: compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: 100, Summarizer: sum}),
	})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	for _, err := range run.Run(ctx, "u", "s", genai.NewContentFromText("now", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			gotErr = err
		}
	}
	if gotErr == nil || !strings.Contains(gotErr.Error(), "refresh boom") || cbCalls != 1 || sum.calls != 1 {
		t.Fatalf("expected post-write callback error once: err=%v cb=%d sum=%d", gotErr, cbCalls, sum.calls)
	}
	// Reload confirms the checkpoint was persisted once (not rolled back, not duplicated).
	stored, err := store.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	checkpoints := 0
	for ev := range stored.Session.Events().All() {
		if ev.Actions.Compaction != nil {
			checkpoints++
		}
	}
	if checkpoints != 1 {
		t.Fatalf("persisted checkpoints = %d, want 1", checkpoints)
	}
}

func TestCrossPathCompactionFlows(t *testing.T) {
	newRunner := func(t *testing.T, store session.Service, threshold int, sum compaction.Summarizer, backend *recordingBackend) *runner.Runner {
		t.Helper()
		b := &Bridge{Backend: backend, DefaultModel: "fixture", ContextEstimator: &contextusage.Estimator{}, CompactionThreshold: threshold}
		root, err := agentapp.New(agentapp.Config{Name: "agent", Model: b, Instruction: "sys"})
		if err != nil {
			t.Fatal(err)
		}
		run, err := runner.New(runner.Config{
			AppName: "app", Agent: root, SessionService: store,
			Compaction: compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: threshold, Summarizer: sum}),
		})
		if err != nil {
			t.Fatal(err)
		}
		return run
	}
	reply := []tukamodel.StreamEvent{
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "ok"},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}

	t.Run("foreground then manual then continue", func(t *testing.T) {
		ctx := t.Context()
		db, store := openCompatSQLite(t, filepath.Join(t.TempDir(), "s.db"))
		defer db.Close()
		c, err := store.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u", SessionID: "s"})
		if err != nil {
			t.Fatal(err)
		}
		if err := store.AppendEvent(ctx, c.Session, &session.Event{ID: "u0", InvocationID: "inv0", Author: "user", Timestamp: time.Unix(1, 0), LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText(strings.Repeat("big ", 120), genai.RoleUser)}}); err != nil {
			t.Fatal(err)
		}
		if err := store.AppendEvent(ctx, c.Session, &session.Event{ID: "a0", InvocationID: "inv0", Author: "agent", Timestamp: time.Unix(2, 0), LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("old", genai.RoleModel)}}); err != nil {
			t.Fatal(err)
		}

		backend := &recordingBackend{events: reply}
		sum := &recordingSummarizer{}
		run := newRunner(t, store, 100, sum, backend)
		for _, err := range run.Run(ctx, "u", "s", genai.NewContentFromText("turn1", genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		if sum.calls != 1 {
			t.Fatalf("foreground calls=%d want 1", sum.calls)
		}
		stored, err := store.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u", SessionID: "s"})
		if err != nil {
			t.Fatal(err)
		}
		manual := contextcompact.NewManualCompactor(contextcompact.ManualCompactorConfig{
			Sessions: store,
			ResolveModel: func(context.Context, session.Session) (contextcompact.IdleModelTarget, bool) {
				return contextcompact.IdleModelTarget{Summarizer: sum}, true
			},
		})
		plan, err := manual.Prepare(ctx, stored.Session)
		if err != nil {
			t.Fatalf("manual prepare: %v", err)
		}
		if res := manual.Execute(ctx, plan); !res.Compacted {
			t.Fatalf("manual execute: %+v", res)
		}
		// Continue with high threshold (no extra compaction).
		run2 := newRunner(t, store, 100_000, sum, backend)
		for _, err := range run2.Run(ctx, "u", "s", genai.NewContentFromText("turn2", genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		if sum.calls != 2 {
			t.Fatalf("total summary calls=%d want 2", sum.calls)
		}
		if !slices.ContainsFunc(backend.request.Messages, func(m tukamodel.Message) bool { return strings.Contains(m.Content, "compacted history") }) {
			t.Fatal("resumed request missing summary")
		}
	})

	t.Run("idle then restart then foreground", func(t *testing.T) {
		ctx := t.Context()
		dbPath := filepath.Join(t.TempDir(), "s.db")
		db1, store1 := openCompatSQLite(t, dbPath)
		c, err := store1.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u", SessionID: "s"})
		if err != nil {
			t.Fatal(err)
		}
		if err := store1.AppendEvent(ctx, c.Session, &session.Event{ID: "u0", InvocationID: "inv0", Author: "user", Timestamp: time.Unix(1, 0), LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText(strings.Repeat("big ", 120), genai.RoleUser)}}); err != nil {
			t.Fatal(err)
		}
		if err := store1.AppendEvent(ctx, c.Session, &session.Event{ID: "a0", InvocationID: "inv0", Author: "agent", Timestamp: time.Unix(2, 0), LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("old", genai.RoleModel)}}); err != nil {
			t.Fatal(err)
		}
		stored, err := store1.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u", SessionID: "s"})
		if err != nil {
			t.Fatal(err)
		}
		sum := &recordingSummarizer{}
		if res := compactionbridge.CompactIdle(ctx, compactionbridge.IdleOptions{Sessions: store1, Session: stored.Session, Summarizer: sum}); !res.Compacted {
			t.Fatalf("idle compact failed: %+v", res)
		}
		if err := db1.Close(); err != nil {
			t.Fatal(err)
		}

		// Reopen DB (simulating restart) and trigger foreground compaction after new turn.
		db2, store2 := openCompatSQLite(t, dbPath)
		defer db2.Close()
		backend := &recordingBackend{events: reply}
		resume := newRunner(t, store2, 100_000, sum, backend)
		for _, err := range resume.Run(ctx, "u", "s", genai.NewContentFromText(strings.Repeat("resumed ", 120), genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		if sum.calls != 1 || !slices.ContainsFunc(backend.request.Messages, func(m tukamodel.Message) bool { return strings.Contains(m.Content, "compacted history") }) {
			t.Fatal("restarted request did not reuse the idle checkpoint")
		}
		run := newRunner(t, store2, 100, sum, backend)
		for _, err := range run.Run(ctx, "u", "s", genai.NewContentFromText(strings.Repeat("new ", 120), genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		// The completed turn since restart is now eligible for foreground compaction.
		if sum.calls != 2 {
			t.Fatalf("unexpected summary calls after restart: %d", sum.calls)
		}
		if !slices.ContainsFunc(backend.request.Messages, func(m tukamodel.Message) bool { return strings.Contains(m.Content, "compacted history") }) {
			t.Fatal("restarted foreground request missing idle summary")
		}
	})

	t.Run("manual cancel then continue", func(t *testing.T) {
		ctx := t.Context()
		db, store := openCompatSQLite(t, filepath.Join(t.TempDir(), "s.db"))
		defer db.Close()
		c, err := store.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u", SessionID: "s"})
		if err != nil {
			t.Fatal(err)
		}
		if err := store.AppendEvent(ctx, c.Session, &session.Event{ID: "u0", InvocationID: "inv0", Author: "user", Timestamp: time.Unix(1, 0), LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("keep-me", genai.RoleUser)}}); err != nil {
			t.Fatal(err)
		}
		if err := store.AppendEvent(ctx, c.Session, &session.Event{ID: "a0", InvocationID: "inv0", Author: "agent", Timestamp: time.Unix(2, 0), LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("old-reply", genai.RoleModel)}}); err != nil {
			t.Fatal(err)
		}
		cctx, cancel := context.WithCancel(ctx)
		cancel()
		sum := &recordingSummarizer{}
		manual := contextcompact.NewManualCompactor(contextcompact.ManualCompactorConfig{
			Sessions: store,
			ResolveModel: func(context.Context, session.Session) (contextcompact.IdleModelTarget, bool) {
				return contextcompact.IdleModelTarget{Summarizer: sum}, true
			},
		})
		stored, _ := store.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u", SessionID: "s"})
		plan, err := manual.Prepare(ctx, stored.Session)
		if err != nil {
			t.Fatal(err)
		}
		res := manual.Execute(cctx, plan)
		if res.Compacted || !errors.Is(res.Err, context.Canceled) {
			t.Fatalf("expected canceled manual compaction, got %+v", res)
		}
		backend := &recordingBackend{events: reply}
		run := newRunner(t, store, 100_000, sum, backend)
		for _, err := range run.Run(ctx, "u", "s", genai.NewContentFromText("continue", genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		if !slices.ContainsFunc(backend.request.Messages, func(m tukamodel.Message) bool { return strings.Contains(m.Content, "keep-me") }) {
			t.Fatal("canceled manual compaction dropped original history")
		}
	})
}
