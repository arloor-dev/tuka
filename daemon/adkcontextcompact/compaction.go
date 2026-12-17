// Package compactionbridge is the version-pinned adapter to ADK's tail
// retention implementation. ADK v2.10 has no public prompt-count hook.
package compactionbridge

import (
	"context"
	"math"
	"reflect"
	"slices"
	"strings"

	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/trace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/internal/agent/compactionctx"
	"google.golang.org/adk/v2/internal/llminternal"
	"google.golang.org/adk/v2/internal/llminternal/converters"
	"google.golang.org/adk/v2/internal/utils"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/genai"
)

// ContinuationPrompt is the ADK provider suffix for model-ended histories.
const ContinuationPrompt = converters.ContinuationPrompt

// Keep in sync with compactionctx.maxFailuresPerInvocation in ADK v2.10.
const adkCompactionFailureLimit = 3

// Hooks observes local compaction execution. OnStart fires only after ADK has
// selected a non-empty compactable window and is about to invoke the summarizer.
type Hooks struct {
	OnStart func(eventCount int)
}

// Result reports the outcome of one local compaction check.
type Result struct {
	Compacted         bool
	Started           bool
	Discarded         bool
	RetryLimitReached bool
	EventCount        int
	EventID           string
	SummaryText       string
	Err               error
}

// Prefix carries the caller's static prompt prefix and verbatim history into
// the summarizer for cache-safe in-context compaction.
type Prefix struct {
	SystemInstruction *genai.Content
	Tools             []*genai.Tool
	Contents          []*genai.Content
}

type prefixContextKey struct{}

// WithPrefix attaches a cache-safe fork prefix to ctx for downstream summarizers.
func WithPrefix(ctx context.Context, prefix Prefix) context.Context {
	return context.WithValue(ctx, prefixContextKey{}, prefix)
}

// PrefixFromContext returns the fork prefix attached by CompactWithHooks or an
// isolated worker RPC, if any.
func PrefixFromContext(ctx context.Context) (Prefix, bool) {
	p, ok := ctx.Value(prefixContextKey{}).(Prefix)
	return p, ok
}

func usesCacheSafeFork(s compaction.Summarizer) bool {
	aware, ok := s.(interface{ UsesCacheSafeFork() bool })
	return !ok || aware.UsesCacheSafeFork()
}

func (s zeroRetentionSummarizer) UsesCacheSafeFork() bool { return usesCacheSafeFork(s.Summarizer) }
func (s tracedSummarizer) UsesCacheSafeFork() bool        { return usesCacheSafeFork(s.Summarizer) }

type zeroRetentionSummarizer struct {
	compaction.Summarizer
}

func (s zeroRetentionSummarizer) GetGoogleLLMVariant() genai.Backend {
	if summarizer, ok := s.Summarizer.(interface{ GetGoogleLLMVariant() genai.Backend }); ok {
		return summarizer.GetGoogleLLMVariant()
	}
	return genai.BackendUnspecified
}

// RunnerConfig keeps stored summaries enabled but prevents ADK from triggering
// on billing usage before the actual prompt has been assembled. When the caller
// configures EventRetentionSize == 0 (full rewrite), RunnerConfig substitutes a
// placeholder 1 to satisfy ADK Validate() and marks the summarizer so
// CompactWithHooks restores 0 at execution time.
func RunnerConfig(cfg *compaction.Config) *compaction.Config {
	if cfg == nil {
		return nil
	}
	out := *cfg
	out.TokenThreshold = math.MaxInt
	if out.EventRetentionSize == 0 {
		out.EventRetentionSize = 1
		if out.Summarizer != nil {
			out.Summarizer = zeroRetentionSummarizer{Summarizer: out.Summarizer}
		}
	}
	return &out
}

// Compact uses the current request's budget decision while delegating the
// selection, persistence and concurrent-write checks to ADK. Never replace a
// request if its contents were changed by an unfamiliar preprocessor.
func Compact(ctx context.Context, req *model.LLMRequest, budgetUsed, threshold int) bool {
	return CompactWithHooks(ctx, req, budgetUsed, threshold, Hooks{}).Compacted
}

// CompactWithHooks runs local compaction like Compact while reporting lifecycle
// hooks and the stored summary details for live UI status notifications.
func CompactWithHooks(ctx context.Context, req *model.LLMRequest, budgetUsed, threshold int, hooks Hooks) Result {
	ic, ok := ctx.(agent.InvocationContext)
	if !ok || ic.Session() == nil || ctx.Err() != nil {
		return Result{}
	}
	rt := compactionctx.FromContext(ctx)
	if !rt.Enabled() || rt.Config().TokenThreshold != math.MaxInt {
		return Result{}
	}
	gate := rt.GateFor("tuka-current-prompt:"+ic.Agent().Name(), ic.Branch(), ic.IsolationScope())
	if budgetUsed < threshold {
		gate.Recovered()
		return Result{}
	}
	discardGate := rt.GateFor("tuka-discard:"+ic.Agent().Name(), ic.Branch(), ic.IsolationScope())
	if !gate.AllowAt() || !discardGate.AllowAt() {
		return Result{}
	}
	var original model.LLMRequest
	for _, err := range llminternal.ContentsRequestProcessor(ic, &original, nil) {
		if err != nil {
			return Result{}
		}
	}
	suffix, ok := appendedContents(original.Contents, req.Contents)
	if !ok {
		return Result{}
	}

	var result Result
	// The threshold was already checked above. Use a short-lived runtime to
	// enter the native compaction procedure without exposing its usage-based
	// threshold or progress gate to the rest of the invocation.
	forced := *rt.Config()
	forced.TokenThreshold = 1
	if wrapped, ok := forced.Summarizer.(zeroRetentionSummarizer); ok {
		forced.EventRetentionSize = 0
		forced.Summarizer = wrapped.Summarizer
	}
	var prefix Prefix
	if usesCacheSafeFork(forced.Summarizer) && req.Config != nil {
		prefix.SystemInstruction = req.Config.SystemInstruction
		prefix.Tools = req.Config.Tools
	}
	forced.Summarizer = tracedSummarizer{
		Summarizer: forced.Summarizer,
		threshold:  threshold,
		budgetUsed: budgetUsed,
		invocation: ic,
		prefix:     prefix,
		original:   original.Contents,
		retention:  forced.EventRetentionSize,
		onStart: func(eventCount int) {
			result.Started = true
			result.EventCount = eventCount
			if hooks.OnStart != nil {
				hooks.OnStart(eventCount)
			}
		},
		onError: func(err error) {
			result.Err = err
		},
	}
	attempt := compactionctx.New(&forced, rt.SessionService())
	attemptGate := attempt.GateFor(ic.Agent().Name(), ic.Branch(), ic.IsolationScope())
	// The processor degrades failures instead of yielding them. Leave one
	// failure slot so a real failure closes this private gate. ADK leaves
	// it open for both an empty window and a discarded summary.
	for range adkCompactionFailureLimit - 1 {
		attemptGate.Failed()
	}
	baseCtx := compactionctx.ToContext(ctx, attempt)
	attemptCtx := ic.WithContext(baseCtx)
	for _, err := range llminternal.CompactionRequestProcessor(attemptCtx, nil, nil) {
		if err != nil {
			gate.Failed()
			if result.Err == nil {
				result.Err = err
			}
			return result
		}
	}
	if !attempt.AlreadyCompacted() {
		if !attemptGate.AllowAt() {
			gate.Failed()
			result.RetryLimitReached = !gate.AllowAt()
		} else if result.Started && ctx.Err() == nil {
			// A permanently stale live handle would otherwise pay for another
			// summary on every tool round. Keep ADK's real failure budget separate.
			result.Discarded = true
			discardGate.Failed()
			result.RetryLimitReached = !discardGate.AllowAt()
		}
		return result
	}
	rt.MarkCompacted()
	gate.RecordAt(budgetUsed)
	var compacted model.LLMRequest
	for _, err := range llminternal.ContentsRequestProcessor(ic, &compacted, nil) {
		if err != nil {
			if result.Err == nil {
				result.Err = err
			}
			return result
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
	result.Compacted = true
	if latest := LatestCompactionEvent(ic.Session()); latest != nil {
		result.EventID = latest.ID
		result.SummaryText = compactionSummaryText(latest.Actions.Compaction)
	}
	return result
}

// LatestCompactionEvent returns the last compaction recorded in the session, if any.
func LatestCompactionEvent(sess session.Session) *session.Event {
	if sess == nil {
		return nil
	}
	events := sess.Events()
	if events == nil {
		return nil
	}
	for i := events.Len() - 1; i >= 0; i-- {
		ev := events.At(i)
		if ev != nil && ev.Actions.Compaction != nil {
			return ev
		}
	}
	return nil
}

func compactionSummaryText(comp *session.EventCompaction) string {
	if comp == nil || comp.CompactedContent == nil {
		return ""
	}
	var parts []string
	for _, part := range comp.CompactedContent.Parts {
		if part != nil && !part.Thought && strings.TrimSpace(part.Text) != "" {
			parts = append(parts, strings.TrimSpace(part.Text))
		}
	}
	return strings.Join(parts, "\n\n")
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
	invocation            agent.InvocationContext
	prefix                Prefix
	original              []*genai.Content
	retention             int
	onStart               func(eventCount int)
	onError               func(err error)
}

func (s tracedSummarizer) SummarizeEvents(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	if s.onStart != nil {
		s.onStart(len(events))
	}
	span := trace.SpanFromContext(ctx)
	span.SetAttributes(
		attribute.Int("gen_ai.compaction.token_threshold", s.threshold),
		attribute.Int("tuka.compaction.budget_before_tokens", s.budgetUsed),
	)
	if typ := reflect.TypeOf(s.Summarizer); typ != nil {
		for typ.Kind() == reflect.Pointer {
			typ = typ.Elem()
		}
		span.SetAttributes(attribute.String("gen_ai.compaction.summarizer_type", typ.Name()))
	}
	mode := "legacy"
	if s.UsesCacheSafeFork() {
		mode = "cache_safe_fork"
		prefix := s.prefix
		if s.retention == 0 && len(s.original) > 0 && windowMatchesInvocation(s.invocation, events) {
			// Reuse the verbatim prompt, including the live head, only when the
			// summary and every visible content event share the invocation's scope.
			prefix.Contents = s.original
		} else {
			prefix.Contents = resolveWindowContents(s.invocation.Session(), events)
		}
		ctx = s.invocation.WithContext(WithPrefix(ctx, prefix))
	}
	span.SetAttributes(attribute.String("tuka.compaction.mode", mode))
	res, err := s.Summarizer.SummarizeEvents(ctx, events)
	if err != nil && s.onError != nil {
		s.onError(err)
	}
	return res, err
}

func windowMatchesInvocation(ic agent.InvocationContext, window []*session.Event) bool {
	branch, scope := ic.Branch(), ic.IsolationScope()
	for _, ev := range window {
		if ev == nil || ev.Branch != branch || ev.IsolationScope != scope {
			return false
		}
	}
	for _, ev := range EffectiveEvents(ic.Session()) {
		if ev == nil || ev.Partial || strings.HasPrefix(ev.InvocationID, "metadata-") ||
			ev.IsolationScope != scope || ev.Branch == branch ||
			!utils.EventBelongsToBranch(branch, ev.Branch) {
			continue
		}
		if (ev.Content != nil && ev.Content.Role != "" && len(ev.Content.Parts) > 0) ||
			ev.InputTranscription != nil || ev.OutputTranscription != nil {
			return false
		}
	}
	return true
}

func (s tracedSummarizer) GetGoogleLLMVariant() genai.Backend {
	if summarizer, ok := s.Summarizer.(interface{ GetGoogleLLMVariant() genai.Backend }); ok {
		return summarizer.GetGoogleLLMVariant()
	}
	return genai.BackendUnspecified
}
