// Package compactionbridge binds tuka-harness compaction policy to the
// pinned session codec, request projection and summarizer.
package compactionbridge

import (
	"context"
	"errors"
	"math"
	"reflect"
	"slices"
	"strings"

	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/trace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/internal/agent/compactionctx"
	"google.golang.org/adk/v2/internal/compactioninternal"
	"google.golang.org/adk/v2/internal/llminternal"
	"google.golang.org/adk/v2/internal/llminternal/converters"
	"google.golang.org/adk/v2/internal/utils"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tuka/compactionbridge/native"
	"google.golang.org/genai"
)

// ContinuationPrompt is the ADK provider suffix for model-ended histories.
const ContinuationPrompt = converters.ContinuationPrompt

// Hooks observes local compaction execution. OnStart fires only after ADK has
// selected a non-empty compactable window and is about to invoke the summarizer.
type Hooks struct {
	OnStart func(eventCount int)
}

// Result reports the outcome of one local compaction check.
type Result struct {
	Compacted   bool
	Started     bool
	Discarded   bool
	EventCount  int
	EventID     string
	SummaryText string
	Err         error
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

// RunnerConfig enables summary replay but defers triggering to CompactWithHooks.
// Preserve the historical config marker in callbacks. Foreground compaction
// always runs with zero retention, protecting only the live user input.
func RunnerConfig(cfg *compaction.Config) *compaction.Config {
	if cfg == nil {
		return nil
	}
	out := *cfg
	out.TokenThreshold = math.MaxInt
	out.EventRetentionSize = 1
	return &out
}

// Compact uses the current request's budget without rewriting a prefix
// modified by an unfamiliar preprocessor.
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
	gate := native.BeginCompaction(ctx, ic.Agent().Name(), ic.Branch(), ic.IsolationScope(), budgetUsed, threshold)
	if gate == nil {
		return Result{}
	}
	var original model.LLMRequest
	for _, err := range llminternal.ContentsRequestProcessor(ic, &original, nil) {
		if err != nil {
			gate.NoWindow()
			return Result{}
		}
	}
	suffix, ok := appendedContents(original.Contents, req.Contents)
	if !ok {
		gate.NoWindow()
		return Result{}
	}
	var result Result
	// Retain SDK event selection, exact summary format and telemetry. Only
	// the kernel may authorize a paid attempt, a write, or a later retry.
	forced := *rt.Config()
	forced.TokenThreshold = 1
	forced.EventRetentionSize = 0
	var prefix Prefix
	if req.Config != nil {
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
	svc := rt.SessionService()
	sess := compactioninternal.UnwrapSession(ic.Session())
	before := compactioninternal.KnownEventIDs(sess)
	originalRefs := eventRefs(collectSessionEvents(sess))
	attempt := compactionctx.New(&forced, svc)
	attemptCtx := ic.WithContext(compactionctx.ToContext(ctx, attempt))
	summary, finish, err := compactioninternal.TailRetention(attemptCtx, &forced, sess, compactioninternal.TurnScope{
		InvocationID: ic.InvocationID(), Branch: ic.Branch(), IsolationScope: ic.IsolationScope(),
	}, func([]*session.Event) int { return 1 }, nil)
	if err != nil || summary == nil {
		if result.Started || err != nil {
			gate.Discard()
		} else {
			gate.NoWindow()
		}
		return result
	}
	if ctx.Err() != nil {
		finish(nil, "turn ended before compaction commit")
		gate.Discard()
		return result
	}
	latest, err := compactioninternal.ReloadSession(ctx, svc, sess)
	if err != nil {
		finish(err, "")
		gate.Discard()
		return result
	}
	currentRefs := eventRefs(collectSessionEvents(latest))
	window := summary.Actions.Compaction
	if window == nil || compactioninternal.RangeRacedSince(latest, before, summary) ||
		!native.WindowMatches(originalRefs, currentRefs, window.StartTimestamp.UnixMicro(), window.EndTimestamp.UnixMicro(), false) ||
		!compactioninternal.SanitizeSummary(summary) || !gate.Validated() {
		finish(nil, "stale or invalid compaction window")
		gate.Discard()
		result.Discarded = true
		return result
	}
	// A write error may be post-commit. Do not retry it or discard the
	// original in-flight request. Recovery uses the persisted event.
	if err := svc.AppendEvent(withCommitFence(ctx, currentRefs), sess, summary); err != nil {
		result.Discarded = errors.Is(err, ErrWindowChanged)
		finish(err, "")
		gate.Discard()
		return result
	}
	finish(nil, "")
	gate.Committed()
	rt.MarkCompacted()
	// Preserve late events that landed inside the summary's range while
	// appending. This repair must outlive a cancelled generation.
	repairCtx, cancel := compactioninternal.RepairContext(ctx)
	defer cancel()
	if current, err := compactioninternal.ReloadSession(repairCtx, svc, sess); err == nil {
		if correction := compactioninternal.RepairAfterAppend(summary, before, current); correction != nil {
			if err := svc.AppendEvent(repairCtx, sess, correction); err != nil {
				gate.Discard()
				result.Err = err
			}
		}
	} else {
		gate.Discard()
		result.Err = err
	}
	var compacted model.LLMRequest
	for _, err := range llminternal.ContentsRequestProcessor(ic, &compacted, nil) {
		if err != nil {
			gate.Discard()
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
	prefix := s.prefix
	if len(s.original) > 0 && windowMatchesInvocation(s.invocation, events) {
		// Reuse the verbatim prompt, including the live head, only when the
		// summary and every visible content event share the invocation's scope.
		prefix.Contents = s.original
	} else {
		prefix.Contents = resolveWindowContents(s.invocation.Session(), events)
	}
	ctx = s.invocation.WithContext(WithPrefix(ctx, prefix))
	span.SetAttributes(attribute.String("tuka.compaction.mode", "cache_safe_fork"))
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
