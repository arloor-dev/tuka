// Package compactionbridge is the version-pinned adapter to ADK's tail
// retention implementation. ADK v2.8 has no public prompt-count hook.
package compactionbridge

import (
	"context"
	"math"
	"reflect"
	"slices"

	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/trace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/internal/agent/compactionctx"
	"google.golang.org/adk/v2/internal/llminternal"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/genai"
)

// Keep in sync with compactionctx.maxFailuresPerInvocation in ADK v2.8.
const adkCompactionFailureLimit = 3

// RunnerConfig keeps stored summaries enabled but prevents ADK from triggering
// on billing usage before the actual prompt has been assembled.
func RunnerConfig(cfg *compaction.Config) *compaction.Config {
	if cfg == nil {
		return nil
	}
	out := *cfg
	out.TokenThreshold = math.MaxInt
	return &out
}

// Compact uses the current request's budget decision while delegating the
// selection, persistence and concurrent-write checks to ADK. Never replace a
// request if its contents were changed by an unfamiliar preprocessor.
func Compact(ctx context.Context, req *model.LLMRequest, budgetUsed, threshold int) bool {
	ic, ok := ctx.(agent.InvocationContext)
	if !ok || ic.Session() == nil || ctx.Err() != nil {
		return false
	}
	rt := compactionctx.FromContext(ctx)
	if !rt.Enabled() || rt.Config().TokenThreshold != math.MaxInt {
		return false
	}
	gate := rt.GateFor("tuka-current-prompt:"+ic.Agent().Name(), ic.Branch(), ic.IsolationScope())
	if budgetUsed < threshold {
		gate.Recovered()
		return false
	}
	if !gate.AllowAt() {
		return false
	}
	var original model.LLMRequest
	for _, err := range llminternal.ContentsRequestProcessor(ic, &original, nil) {
		if err != nil {
			return false
		}
	}
	suffix, ok := appendedContents(original.Contents, req.Contents)
	if !ok {
		return false
	}

	// The threshold was already checked above. Use a short-lived runtime to
	// enter the native compaction procedure without exposing its usage-based
	// threshold or progress gate to the rest of the invocation.
	forced := *rt.Config()
	forced.TokenThreshold = 1
	forced.Summarizer = tracedSummarizer{Summarizer: forced.Summarizer, threshold: threshold, budgetUsed: budgetUsed}
	attempt := compactionctx.New(&forced, rt.SessionService())
	attemptGate := attempt.GateFor(ic.Agent().Name(), ic.Branch(), ic.IsolationScope())
	// The processor degrades failures instead of yielding them. Leave one
	// failure slot so a real failure closes this private gate; no window or a
	// concurrent discard leaves it open and doesn't consume an outer retry.
	for range adkCompactionFailureLimit - 1 {
		attemptGate.Failed()
	}
	attemptCtx := ic.WithContext(compactionctx.ToContext(ctx, attempt))
	for _, err := range llminternal.CompactionRequestProcessor(attemptCtx, nil, nil) {
		if err != nil {
			gate.Failed()
			return false
		}
	}
	if !attempt.AlreadyCompacted() {
		if !attemptGate.AllowAt() {
			gate.Failed()
		}
		return false
	}
	rt.MarkCompacted()
	gate.RecordAt(budgetUsed)
	var compacted model.LLMRequest
	for _, err := range llminternal.ContentsRequestProcessor(ic, &compacted, nil) {
		if err != nil {
			return false
		}
	}
	req.Contents = compacted.Contents
	if len(suffix) > 0 && suffix[0] != nil {
		if n := len(req.Contents); n > 0 && req.Contents[n-1] != nil && req.Contents[n-1].Role == genai.RoleUser && suffix[0].Role == genai.RoleUser {
			last := *req.Contents[n-1]
			last.Parts = append(slices.Clone(last.Parts), suffix[0].Parts...)
			req.Contents[n-1] = &last
			suffix = suffix[1:]
		}
		req.Contents = append(req.Contents, suffix...)
	}
	return true
}

// BeforeModel may append prompt material. Preserve only append-only changes;
// an unknown rewrite is not safe to replay after compaction.
func appendedContents(original, outgoing []*genai.Content) ([]*genai.Content, bool) {
	n := len(original)
	if len(outgoing) < n {
		return nil, false
	}
	if reflect.DeepEqual(original, outgoing[:n]) {
		return outgoing[n:], true
	}
	if n == 0 || !reflect.DeepEqual(original[:n-1], outgoing[:n-1]) {
		return nil, false
	}
	a, b := original[n-1], outgoing[n-1]
	if a == nil || b == nil || a.Role != genai.RoleUser || b.Role != a.Role || len(a.Parts) >= len(b.Parts) || !reflect.DeepEqual(a.Parts, b.Parts[:len(a.Parts)]) {
		return nil, false
	}
	return append([]*genai.Content{{Role: b.Role, Parts: b.Parts[len(a.Parts):]}}, outgoing[n:]...), true
}

// ADK initializes this span with the forced threshold. Replace it with the
// threshold that actually triggered the summary before invoking the model.
type tracedSummarizer struct {
	compaction.Summarizer
	threshold, budgetUsed int
}

func (s tracedSummarizer) SummarizeEvents(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	span := trace.SpanFromContext(ctx)
	span.SetAttributes(
		attribute.Int("gen_ai.compaction.token_threshold", s.threshold),
		attribute.Int("tuke.compaction.budget_before_tokens", s.budgetUsed),
	)
	if typ := reflect.TypeOf(s.Summarizer); typ != nil {
		for typ.Kind() == reflect.Pointer {
			typ = typ.Elem()
		}
		span.SetAttributes(attribute.String("gen_ai.compaction.summarizer_type", typ.Name()))
	}
	return s.Summarizer.SummarizeEvents(ctx, events)
}

func (s tracedSummarizer) GetGoogleLLMVariant() genai.Backend {
	if summarizer, ok := s.Summarizer.(interface{ GetGoogleLLMVariant() genai.Backend }); ok {
		return summarizer.GetGoogleLLMVariant()
	}
	return genai.BackendUnspecified
}
