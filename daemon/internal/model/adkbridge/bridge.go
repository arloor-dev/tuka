// Package adkbridge contains the one model.LLM implementation used by Tuka.
// It translates ADK/GenAI values to and from the provider-neutral model
// contract; provider wire types never cross this boundary.
package adkbridge

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"iter"
	"log/slog"
	"math"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"

	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/trace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"github.com/arloor/tuka/daemon/internal/turncontext"
)

const DisplaySafeThinkingSummaryMetadataKey = "eventview.display_safe_thinking_summary"

var compactionAttemptSeq atomic.Uint64

const continuationSignaturePrefix = "tuke-provider-continuation-v1:"

type continuationSignature struct {
	Version  int                     `json:"version"`
	Provider string                  `json:"provider"`
	Items    []json.RawMessage       `json:"items,omitempty"`
	Sources  tukamodel.SearchSources `json:"sources,omitempty"`
}

type Bridge struct {
	defaultsMu   sync.RWMutex
	Backend      tukamodel.LLMBackend
	DefaultModel string
	Thinking     tukamodel.ThinkingRequest
	// RequestTimeout overrides the backend's default when positive.
	RequestTimeout time.Duration
	// HostedTools are provider-executed tools made available on every request
	// through this bridge. They are intentionally separate from ADK functions.
	HostedTools         []tukamodel.HostedToolDefinition
	ContextEstimator    *contextusage.Estimator
	CompactionThreshold int
	CompactionRatio     float64
	InputLimitOverride  int64
	FallbackInput       int64
	Logger              *slog.Logger
	Role                string
	ResolveBudget       func(context.Context, string) TurnBudget
	Summary             *Bridge
	CodingWorker        *Bridge
	Worker              *Bridge // shares the main model, with its own execution effort
	Steering            *hitl.SteerBroker
	// ExplicitWorkerThinking distinguishes an explicit auto from the worker default.
	ExplicitWorkerThinking bool
	// AfterCompaction refreshes the assembled request after a foreground
	// summary commits, before consuming steering and measuring the new prefix.
	AfterCompaction func(agent.InvocationContext, *model.LLMRequest) error
	// AttachScreenshots appends transient images for newly delivered results.
	AttachScreenshots func(agent.Context, *model.LLMRequest, []string)
	// Observer, when set, receives one notification per completed
	// GenerateContent call for observability. Nil disables reporting.
	Observer CallObserver
	// Enricher, when set, annotates the active tracing span with the
	// request and final response of each call. Nil disables enrichment.
	Enricher       SpanEnricher
	OnCacheAnomaly func(PromptCacheAnomaly)
	Now            func() time.Time
	cacheGuard     promptCacheGuard
}

// CallObserver is notified once per GenerateContent call, after the
// underlying stream ends, with the normalized model name, accumulated token
// usage and diagnostics, wall-clock duration, and the first error if the call
// failed.
type CallObserver interface {
	ObserveLLMCall(modelName string, stream bool, usage contracts.TokenUsage, diagnostics contracts.LLMCallDiagnostics, duration time.Duration, callErr error)
}

// SpanEnricher annotates the tracing span that wraps a GenerateContent
// call. The request hook runs before the provider stream starts; the
// response hook runs when the final, non-partial response is complete.
type SpanEnricher interface {
	EnrichLLMRequestSpan(ctx context.Context, span trace.Span, request *model.LLMRequest, modelName string, stream bool)
	EnrichLLMResponseSpan(span trace.Span, response *model.LLMResponse)
}

var _ model.LLM = (*Bridge)(nil)

// Defaults returns a concurrency-safe snapshot of the provider's current default
// model and thinking request.
func (b *Bridge) Defaults() (string, tukamodel.ThinkingRequest) {
	if b == nil {
		return "", tukamodel.ThinkingRequest{}
	}
	b.defaultsMu.RLock()
	defer b.defaultsMu.RUnlock()
	return b.DefaultModel, b.Thinking
}

// SetDefaults hot-updates a provider's default model and thinking level for
// subsequent requests without rebuilding the runtime.
func (b *Bridge) SetDefaults(id string, level tukamodel.ThinkingLevel) {
	if b == nil {
		return
	}
	b.defaultsMu.Lock()
	if strings.TrimSpace(id) != "" {
		b.DefaultModel = strings.TrimSpace(id)
	}
	if level != "" {
		b.Thinking.Level = level
	}
	b.defaultsMu.Unlock()
	if b.Summary != nil && b.Summary != b {
		b.Summary.SetDefaults(id, level)
	}
	if b.CodingWorker != nil {
		b.CodingWorker.SetDefaults(id, level)
	}
	if b.Worker != nil {
		b.Worker.SetDefaults(id, "")
	}
}

func (*Bridge) Capabilities() model.Capabilities { return model.Capabilities{} }

func (b *Bridge) Name() string {
	if b.Backend == nil {
		return "tuka/unconfigured"
	}
	return "tuka/" + b.Backend.ID()
}

func (b *Bridge) GetGoogleLLMVariant() genai.Backend {
	if backend, ok := b.Backend.(interface{ GetGoogleLLMVariant() genai.Backend }); ok {
		return backend.GetGoogleLLMVariant()
	}
	return genai.BackendUnspecified
}

// EstimateBudget measures the estimated input token budget for request using
// the same normalization and calibrated ContextEstimator as GenerateContent.
func (b *Bridge) EstimateBudget(ctx context.Context, request *model.LLMRequest) (int, error) {
	if b == nil || b.ContextEstimator == nil || request == nil {
		return 0, nil
	}
	_, canonical, err := b.prepare(ctx, request)
	if err != nil {
		return 0, err
	}
	estimate, err := b.measure(ctx, canonical)
	if err != nil {
		return 0, err
	}
	return estimate.BudgetUsed(), nil
}

func (b *Bridge) GenerateContent(ctx context.Context, request *model.LLMRequest, stream bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		if b.Backend == nil {
			yield(nil, contracts.E(contracts.ErrUnavailable, "model backend is not configured", nil))
			return
		}
		if request == nil {
			yield(nil, contracts.E(contracts.ErrInvalidArgument, "nil ADK request", nil))
			return
		}
		if err := ctx.Err(); err != nil {
			yield(nil, contracts.ContextError("model request", err))
			return
		}
		var preview, delivered []hitl.SteerMessage
		candidate := request
		ic, _ := ctx.(agent.InvocationContext)
		if b.Steering != nil && !hitl.TurnInterruptSteer(ctx) && ic != nil && ic.Session() != nil {
			sess := ic.Session()
			preview = b.Steering.ForInvocation(sess.UserID(), sess.ID(), ic.InvocationID())
			if len(preview) > 0 {
				copy := *request
				copy.Contents = slices.Clone(request.Contents)
				hitl.InjectSteeringIntoRequest(&copy, preview)
				candidate = &copy
			}
		}
		async := asynctask.Current(ctx)
		if b.Role == "worker" || b.Role == "summary" || !async.Allows(ic) {
			async = nil
		}
		batch := async.Peek(ic, 8)
		if batch.Content != nil {
			copy := *candidate
			copy.Contents = append(slices.Clone(candidate.Contents), batch.Content)
			candidate = &copy
		}
		prepareCtx := ctx
		budget, _ := ctx.Value(turnBudgetKey{b}).(*TurnBudget)
		if budget == nil && b.ResolveBudget != nil {
			resolved := b.ResolveBudget(ctx, b.EffectiveModel(ctx, candidate.Model))
			budget = &resolved
			prepareCtx = context.WithValue(ctx, turnBudgetKey{b}, budget)
		}
		normalized, canonical, err := b.prepare(prepareCtx, candidate)
		if err != nil {
			yield(nil, err)
			return
		}
		var estimate contextusage.Estimate
		var compactResult compactionbridge.Result
		var budgetBefore int
		var compactionAttemptID string
		var compactionStreamStopped bool
		threshold := b.CompactionThreshold
		var effective tukamodel.ModelBudget
		if budget != nil {
			effective = b.resolve(budget.Limits, canonical.MaxOutputTokens, b.CompactionThreshold)
			threshold = effective.Threshold
			trace.SpanFromContext(ctx).SetAttributes(attribute.Int64("tuka.input_limit", effective.MaxInput), attribute.Int("tuka.compaction_threshold", threshold))
			if b.Logger != nil && (budget.logged == nil || budget.logged.CompareAndSwap(false, true)) {
				b.Logger.InfoContext(ctx, "model_budget_resolved", "agent", b.Role, "model", canonical.Model, "source", budget.Limits.Source, "context_window", budget.Limits.Context, "input_limit", effective.MaxInput, "output_limit", effective.MaxOutput, "compaction_threshold", threshold)
			}
		}
		currentLimit := effective.MaxInput
		if b.ContextEstimator != nil {
			estimate, err = b.measure(ctx, canonical)
			if err != nil {
				yield(nil, err)
				return
			}
			budgetBefore = estimate.BudgetUsed()
			if budget != nil && budget.AcceptSwitch != nil {
				// Check the assembled history, after ADK applies any compaction
				// checkpoint and before the staged message and choice are committed.
				if budget.TextOnly && slices.ContainsFunc(canonical.Messages, func(m tukamodel.Message) bool { return len(m.Images) > 0 }) {
					if budget.Rejection != nil {
						*budget.Rejection = SwitchRejection{Previous: budget.PreviousModel, Target: canonical.Model}
					}
					yield(nil, contracts.E(contracts.ErrModelSwitchContext, fmt.Sprintf(
						"当前对话包含图片，%s 不支持图片输入。请切回 %s 或选择支持图片的模型。", canonical.Model, budget.PreviousModel), nil))
					return
				}
				previousLimit := b.inputBudget(budget.PreviousLimits)
				if budget.Limits.HasInputBudget() && (!budget.PreviousLimits.HasInputBudget() || currentLimit < previousLimit) &&
					int64(estimate.PromptTokens()) > currentLimit {
					if b.Logger != nil {
						b.Logger.WarnContext(ctx, "model_switch_rejected", "previous_model", budget.PreviousModel, "target_model", canonical.Model, "input_limit", currentLimit, "estimated_input", estimate.PromptTokens())
					}
					if budget.Rejection != nil {
						*budget.Rejection = SwitchRejection{budget.PreviousModel, canonical.Model, estimate.PromptTokens(), currentLimit}
					}
					yield(nil, contracts.E(contracts.ErrModelSwitchContext, fmt.Sprintf(
						"切换到 %s 后，首个请求预计需要 %d 个输入 token，超过该模型可用的 %d 个。请切回刚才的模型 %s。",
						canonical.Model, estimate.PromptTokens(), currentLimit, budget.PreviousModel), nil))
					return
				}
				if err := budget.AcceptSwitch(ic); err != nil {
					yield(nil, err)
					return
				}
				budget.AcceptSwitch = nil // The switch is committed only once, before any compaction or generation.
			}
			if threshold > 0 {
				var hooks compactionbridge.Hooks
				if stream {
					hooks.OnStart = func(eventCount int) {
						compactionAttemptID = nextCompactionAttemptID(ic)
						metadata := compactionStatusMetadata(
							compactionAttemptID,
							contracts.CompactionStatusCompacting,
							"",
							"",
							budgetBefore,
							0,
							threshold,
							eventCount,
						)
						if !yield(&model.LLMResponse{
							Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{}},
							Partial:        true,
							CustomMetadata: metadata,
						}, nil) {
							compactionStreamStopped = true
						}
					}
				}
				// Only the preview contributes to the decision. The stored history
				// and untouched request don't include these unpersisted messages.
				compactCtx := WithHostedToolsOverride(ctx, canonical.HostedTools)
				if key := promptCacheKey(ctx, canonical.Model); key != "" {
					compactCtx = WithPromptCacheKey(compactCtx, key)
				}
				if ic != nil {
					compactCtx = ic.WithContext(compactCtx)
				}
				compactResult = compactionbridge.CompactWithHooks(compactCtx, request, budgetBefore, threshold, hooks)
				if b.Logger != nil && compactResult.Started && !compactResult.Compacted && ctx.Err() == nil {
					outcome := "failed"
					if compactResult.Discarded {
						outcome = "discarded"
					}
					b.Logger.WarnContext(ctx, "context compaction not applied",
						"session_id", ic.Session().ID(), "invocation_id", ic.InvocationID(),
						"outcome", outcome, "events", compactResult.EventCount,
						"retry_limit_reached", compactResult.RetryLimitReached, "error", compactResult.Err)
				}
			}
		}
		if compactionStreamStopped {
			return
		}
		if err := ctx.Err(); err != nil {
			yield(nil, contracts.ContextError("model request", err))
			return
		}
		if compactResult.Compacted && b.AfterCompaction != nil {
			if err := b.AfterCompaction(ic, request); err != nil {
				yield(nil, fmt.Errorf("refresh request after compaction: %w", err))
				return
			}
		}
		if b.Steering != nil && !hitl.TurnInterruptSteer(ctx) && ic != nil && ic.Session() != nil {
			sess := ic.Session()
			delivered, _ = b.Steering.ConsumeForInvocation(sess.UserID(), sess.ID(), ic.InvocationID(), "main")
			hitl.InjectSteeringIntoRequest(request, delivered)
		}
		sentContents := request.Contents
		if compactResult.Compacted || !slices.Equal(preview, delivered) || async != nil {
			var actual model.LLMRequest
			for limit := 8; ; limit /= 2 {
				batch = async.Peek(ic, limit)
				actual = *request
				if batch.Content != nil {
					actual.Contents = append(slices.Clone(request.Contents), batch.Content)
				}
				normalized, canonical, err = b.prepare(prepareCtx, &actual)
				if err != nil {
					yield(nil, err)
					return
				}
				if b.ContextEstimator != nil {
					estimate, err = b.measure(ctx, canonical)
					if err != nil {
						yield(nil, err)
						return
					}
				}
				if batch.Content == nil || currentLimit <= 0 || int64(estimate.PromptTokens()) <= currentLimit {
					break
				}
			}
			// Size the text first so optional screenshots never displace a result.
			sentContents = actual.Contents
			if len(batch.SelectedScreenshots) > 0 && b.AttachScreenshots != nil && (budget == nil || !budget.TextOnly) {
				b.AttachScreenshots(agent.NewContext(ic), &actual, batch.SelectedScreenshots)
				withImages, candidate, err := b.prepare(prepareCtx, &actual)
				var measured contextusage.Estimate
				if err == nil && b.ContextEstimator != nil {
					measured, err = b.measure(ctx, candidate)
				}
				if err == nil && (currentLimit <= 0 || int64(measured.PromptTokens()) <= currentLimit) {
					sentContents = actual.Contents
					normalized, canonical, estimate = withImages, candidate, measured
				}
			}
		}
		if compactResult.Compacted {
			budgetAfter := estimate.BudgetUsed()
			trace.SpanFromContext(ctx).SetAttributes(
				attribute.Int("tuka.compaction.token_threshold", threshold),
				attribute.Int("tuka.compaction.budget_before_tokens", budgetBefore),
				attribute.Int("tuka.compaction.budget_after_tokens", budgetAfter),
			)
			if stream && compactionAttemptID != "" {
				metadata := compactionStatusMetadata(
					compactionAttemptID,
					contracts.CompactionStatusCompleted,
					compactResult.EventID,
					compactResult.SummaryText,
					budgetBefore,
					budgetAfter,
					threshold,
					compactResult.EventCount,
				)
				if !yield(&model.LLMResponse{
					Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{}},
					Partial:        true,
					CustomMetadata: metadata,
				}, nil) {
					return
				}
			}
			// Re-arm the compaction gate if the final request is back under budget.
			if budgetAfter < threshold {
				compactionbridge.Compact(ctx, request, budgetAfter, threshold)
			}
		} else if compactResult.Started && stream && compactionAttemptID != "" {
			metadata := compactionStatusMetadata(
				compactionAttemptID,
				contracts.CompactionStatusFailed,
				"",
				"",
				budgetBefore,
				0,
				threshold,
				compactResult.EventCount,
			)
			if !yield(&model.LLMResponse{
				Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{}},
				Partial:        true,
				CustomMetadata: metadata,
			}, nil) {
				return
			}
		}
		if budget != nil {
			if budget.Limits.HasInputBudget() && b.ContextEstimator != nil && int64(estimate.PromptTokens()) > currentLimit {
				yield(nil, contracts.E(contracts.ErrBudgetExceeded, "上下文压缩后仍超过模型输入上限", nil))
				return
			}
			canonical.MaxOutputTokens = effective.MaxOutput
			// Execution effort is independent of the shared summarizer.
			if b.Role == "worker" {
				canonical.Thinking.Level = budget.WorkerEffort(canonical.Thinking.Level, b.ExplicitWorkerThinking)
			}
			// Old defaults and non-interactive runs may predate the current catalog.
			if !budget.SupportsThinking(canonical.Thinking.Level) {
				canonical.Thinking.Level = tukamodel.ThinkingAuto
			}
		}
		if err := async.Append(ic, batch); err != nil {
			yield(nil, err)
			return
		}
		// Peek won't reissue a persisted notice. A text-only retry must retain
		// its content even when the rejected image came from another tool.
		request.Contents = sentContents
		canonical.RequestTimeout = b.RequestTimeout
		canonical.PromptCacheKey = promptCacheKey(ctx, canonical.Model)
		// Standalone calls (e.g. title generation) have no ADK session. Allocate
		// one isolated routing key per call, before the retry loop.
		if canonical.PromptCacheKey == "" && b.Backend.ID() == "opencode-go" {
			canonical.PromptCacheKey = "tuka-" + rand.Text()
		}
		callStart := time.Now()
		trackCacheGuard := b.Role != "summary"
		var cacheCheck cacheGuardCheck
		if trackCacheGuard {
			// Manual and idle compactions commit between invocations, outside CompactWithHooks.
			compactionID := compactResult.EventID
			if invocation, ok := ctx.(promptCacheContext); ok && compactionID == "" {
				if latest := compactionbridge.LatestCompactionEvent(invocation.Session()); latest != nil {
					compactionID = latest.ID
				}
			}
			cacheCheck = b.cacheGuard.checkBefore(canonical.PromptCacheKey, canonical, promptCacheToolScope(ctx), compactResult.Compacted, compactionID)
		}
		var callErr error
		var usage contracts.TokenUsage
		var diagnostics contracts.LLMCallDiagnostics
		var cacheAnomalyRecords []contracts.PromptCacheAnomalyRecord
		usageSeen := false
		done := false
		cacheRecorded := false
		observedModel := canonical.Model
		for _, anomaly := range cacheCheck.anomalies {
			b.reportCacheAnomaly(ctx, &diagnostics, anomaly)
			cacheAnomalyRecords = append(cacheAnomalyRecords, anomaly.Record())
		}
		defer func() {
			if trackCacheGuard && done && callErr == nil && !cacheRecorded {
				cacheRecorded = true
				if anomaly := b.cacheGuard.recordAfter(canonical.PromptCacheKey, cacheCheck, usage, usageSeen, nil, b.now()); anomaly != nil {
					b.reportCacheAnomaly(ctx, &diagnostics, *anomaly)
				}
			}
			if b.Observer != nil {
				b.Observer.ObserveLLMCall(observedModel, stream, usage, diagnostics, time.Since(callStart), callErr)
			}
		}()
		innerYield := yield
		yield = func(resp *model.LLMResponse, err error) bool {
			if err != nil && callErr == nil {
				callErr = err
			}
			if err == nil && resp != nil && !resp.Partial && resp.ErrorCode == "" && resp.Content != nil {
				resp.CustomMetadata = batch.Mark(resp.CustomMetadata)
			}
			return innerYield(resp, err)
		}
		var activeSpan trace.Span
		if b.Enricher != nil {
			activeSpan = trace.SpanFromContext(ctx)
			b.Enricher.EnrichLLMRequestSpan(ctx, activeSpan, normalized, canonical.Model, stream)
		}
		var content responseContentAccumulator
		var stableResponseID string
		var responseModel string
		var initialInputTokens, contextWindowTokens int64
		partialEmitted := false
		var search searchContinuation
		// 仅重入模型流，不重新消费引导消息、异步通知或压缩钩子。跳出 range
		// 会先关闭上一个 HTTP 流；重用同一事件 ID，避免把进度发成独立终态。
	openStream:
		events, err := b.Backend.Stream(ctx, canonical)
		if err != nil {
			yield(nil, err)
			return
		}
		started := false
		for event, streamErr := range events {
			if streamErr != nil {
				yield(nil, streamErr)
				return
			}
			if done {
				yield(nil, contracts.E(contracts.ErrProviderProtocol, "model backend emitted an event after response_done", nil))
				return
			}
			switch event.Type {
			case tukamodel.EventResponseStart:
				if started {
					yield(nil, contracts.E(contracts.ErrProviderProtocol, "model backend emitted duplicate response_start", nil))
					return
				}
				started = true
				if stableResponseID == "" {
					stableResponseID = event.ResponseID
				}
				responseModel = event.Model
				if responseModel != "" {
					observedModel = responseModel
				}
			case tukamodel.EventThinkingStart:
				_, thinking := b.Defaults()
				content.start(responsePartThinking, thinkingDeltaDisplaySafe(event, thinking))
			case tukamodel.EventThinkingDelta:
				_, thinking := b.Defaults()
				displaySafe := thinkingDeltaDisplaySafe(event, thinking)
				content.append(responsePartThinking, event.Delta, displaySafe)
				if stream && event.Delta != "" {
					partialEmitted = true
					part := &genai.Part{Text: event.Delta, Thought: true}
					markDisplaySafeThinkingSummary(part, displaySafe)
					if !yield(&model.LLMResponse{
						Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{part}},
						Partial:        true,
						CustomMetadata: responseMetadata(stableResponseID, responseModel),
					}, nil) {
						return
					}
				}
			case tukamodel.EventThinkingEnd:
				content.end(responsePartThinking)
			case tukamodel.EventTextStart:
				content.start(responsePartText, false)
			case tukamodel.EventTextDelta:
				content.append(responsePartText, event.Delta, false)
				if stream && event.Delta != "" {
					partialEmitted = true
					if !yield(&model.LLMResponse{
						Content: &genai.Content{
							Role:  genai.RoleModel,
							Parts: []*genai.Part{{Text: event.Delta}},
						},
						Partial:        true,
						CustomMetadata: responseMetadata(stableResponseID, responseModel),
					}, nil) {
						return
					}
				}
			case tukamodel.EventTextEnd:
				content.end(responsePartText)
			case tukamodel.EventToolCallStart:
				content.closeOpen()
			case tukamodel.EventToolCallDelta:
				// The canonical provider validates and emits the complete call at
				// tool_call_end. Partial arguments are intentionally not exposed
				// as an executable ADK FunctionCall.
			case tukamodel.EventToolCallEnd:
				if event.ToolCall == nil {
					yield(nil, contracts.E(contracts.ErrProviderProtocol, "tool_call_end omitted its tool call", nil))
					return
				}
				if err := content.addToolCall(*event.ToolCall); err != nil {
					yield(nil, contracts.E(contracts.ErrProviderProtocol, "decode tool arguments for ADK", err))
					return
				}
			case tukamodel.EventHostedToolStatus:
				if event.HostedTool == nil || event.HostedTool.Name == "" || event.HostedTool.CallID == "" || event.HostedTool.Status == "" {
					yield(nil, contracts.E(contracts.ErrProviderProtocol, "hosted_tool_status omitted required fields", nil))
					return
				}
				content.addHostedTool(*event.HostedTool)
				if stream {
					partialEmitted = true
					metadata := responseMetadata(stableResponseID, responseModel)
					if metadata == nil {
						metadata = make(map[string]any, 1)
					}
					metadata[contracts.HostedToolStatusMetadataKey] = map[string]any{
						"name": event.HostedTool.Name, "call_id": event.HostedTool.CallID, "status": event.HostedTool.Status,
					}
					if !yield(&model.LLMResponse{
						Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{}},
						Partial:        true,
						CustomMetadata: metadata,
					}, nil) {
						return
					}
				}
			case tukamodel.EventUsage:
				if event.Usage == nil {
					yield(nil, contracts.E(contracts.ErrProviderProtocol, "usage event omitted usage", nil))
					return
				}
				usage = event.Usage.Normalized()
				usageSeen = true
				initialInputTokens = event.InitialInputTokens
				contextWindowTokens = event.ContextWindowTokens
			case tukamodel.EventProtocolAnomaly:
				if event.Anomaly == nil || event.Anomaly.Code == "" {
					yield(nil, contracts.E(contracts.ErrProviderProtocol, "protocol_anomaly event omitted its code", nil))
					return
				}
				diagnostics.AddProtocolAnomaly(event.Anomaly.Code)
			case tukamodel.EventResponseReset:
				if done {
					yield(nil, contracts.E(contracts.ErrProviderProtocol, "model backend reset a completed response", nil))
					return
				}
				shouldNotify := stream && partialEmitted
				resetMetadata := responseMetadata(stableResponseID, responseModel)
				if resetMetadata == nil {
					resetMetadata = make(map[string]any, 1)
				}
				resetMetadata[contracts.StreamResetMetadataKey] = true
				// 传输重试只撤销当前请求，不能丢掉此前已完成的搜索与进度。
				content = responseContentAccumulator{segments: content.segments[:search.parts]}
				responseModel = ""
				usage = contracts.TokenUsage{}
				usageSeen = false
				initialInputTokens, contextWindowTokens = 0, 0
				started = false
				partialEmitted = false
				if shouldNotify && !yield(&model.LLMResponse{
					Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{}},
					Partial:        true,
					CustomMetadata: resetMetadata,
				}, nil) {
					return
				}
			case tukamodel.EventResponseDone:
				if event.Finish == nil {
					yield(nil, contracts.E(contracts.ErrProviderProtocol, "response_done omitted finish reason", nil))
					return
				}
				if b.Role == "main" && len(event.SearchContinuation) > 0 {
					if err := search.advance(ctx, b, &canonical, currentLimit, content.segments, event, usage); err != nil {
						yield(nil, err)
						return
					}
					content.closeOpen()
					usage, usageSeen = contracts.TokenUsage{}, false
					initialInputTokens, contextWindowTokens = 0, 0
					goto openStream
				}
				if search.attempts > 0 {
					if err := search.merge(&event, content.segments); err != nil {
						yield(nil, err)
						return
					}
				}
				finish := mapFinish(event.Finish.Reason)
				if stableResponseID == "" {
					stableResponseID = event.ResponseID
				}
				if event.Model != "" {
					responseModel = event.Model
					observedModel = event.Model
				}
				citationMetadata, err := toCitationMetadata(event.Citations)
				if err != nil {
					yield(nil, contracts.E(contracts.ErrProviderProtocol, "convert response citations for ADK", err))
					return
				}
				var sources tukamodel.SearchSources
				for _, c := range event.Citations {
					sources.Add(c.URL, c.Title)
				}
				for _, src := range event.SearchSources {
					sources.Add(src.URL, src.Title)
				}
				var items []json.RawMessage
				if _, thinking := b.Defaults(); thinking.PreserveItems {
					items = event.OpaqueItems
				}
				if len(items) > 0 || len(sources) > 0 {
					signature, err := encodeContinuationSignature(b.Backend.ID(), items, sources.Bounded())
					if err != nil {
						yield(nil, contracts.E(contracts.ErrProviderProtocol, "encode provider continuation items", err))
						return
					}
					content.attachSignature(signature)
				}
				done = true
				if !cacheRecorded && callErr == nil {
					cacheRecorded = true
					if anomaly := b.cacheGuard.recordAfter(canonical.PromptCacheKey, cacheCheck, usage, usageSeen, nil, b.now()); anomaly != nil {
						b.reportCacheAnomaly(ctx, &diagnostics, *anomaly)
						cacheAnomalyRecords = append(cacheAnomalyRecords, anomaly.Record())
					}
				}
				metadata := responseMetadata(stableResponseID, responseModel)
				// 缓存命中诊断只比较单次请求，账单与最终事件则累计所有实际用量。
				if search.attempts > 0 {
					usage.Add(search.usage)
					usageSeen = usageSeen || search.usage.TotalTokens > 0
				}
				if usageSeen {
					if metadata == nil {
						metadata = make(map[string]any, 2)
					}
					metadata[contracts.UsageInputUncachedTokensMetadataKey] = usage.InputUncachedTokens
					metadata[contracts.UsageCacheWriteTokensMetadataKey] = usage.CacheWriteTokens
				}
				if len(diagnostics.ProtocolAnomalies) > 0 {
					if metadata == nil {
						metadata = make(map[string]any, 1)
					}
					anomalies := make(map[string]int64, len(diagnostics.ProtocolAnomalies))
					for code, count := range diagnostics.ProtocolAnomalies {
						anomalies[code] = count
					}
					metadata[contracts.ProtocolAnomaliesMetadataKey] = anomalies
				}
				hostedStatuses := content.hostedToolMetadata()
				if len(hostedStatuses) > 0 {
					if metadata == nil {
						metadata = make(map[string]any, 1)
					}
					metadata[contracts.HostedToolStatusesMetadataKey] = hostedStatuses
				}
				if event.PromptCacheDiagnostics != nil {
					if metadata == nil {
						metadata = make(map[string]any, 1)
					}
					metadata[contracts.PromptCacheDiagnosticsMetadataKey] = event.PromptCacheDiagnostics
				}
				if len(cacheAnomalyRecords) > 0 {
					if metadata == nil {
						metadata = make(map[string]any, 1)
					}
					metadata[contracts.PromptCacheAnomaliesMetadataKey] = slices.Clone(cacheAnomalyRecords)
				}
				if b.ContextEstimator != nil {
					if search.attempts == 0 && event.ModelVersion != "" && len(diagnostics.ProtocolAnomalies) == 0 && len(hostedStatuses) == 0 {
						b.ContextEstimator.Observe(estimate, event.ModelVersion, initialInputTokens)
					}
					if metadata == nil {
						metadata = make(map[string]any, 3)
					}
					metadata[contracts.EstimatedInputTokensMetadataKey] = estimate.PromptTokens()
					metadata[contracts.ContextBudgetMarginTokensMetadataKey] = estimate.BudgetMarginTokens()
				}
				if len(event.CompatibilityNotices) > 0 {
					if metadata == nil {
						metadata = make(map[string]any, 1)
					}
					metadata[contracts.CompatibilityNoticesMetadataKey] = slices.Clone(event.CompatibilityNotices)
				}
				if contextWindowTokens > 0 {
					if metadata == nil {
						metadata = make(map[string]any, 1)
					}
					metadata[contracts.ContextWindowTokensMetadataKey] = contextWindowTokens
				}
				finalResponse := &model.LLMResponse{
					Content:          &genai.Content{Role: genai.RoleModel, Parts: content.parts()},
					CitationMetadata: citationMetadata,
					UsageMetadata: &genai.GenerateContentResponseUsageMetadata{
						PromptTokenCount:        tokenCount(usage.InputTokens),
						CandidatesTokenCount:    tokenCount(usage.OutputTokens),
						ThoughtsTokenCount:      tokenCount(usage.ReasoningTokens),
						CachedContentTokenCount: tokenCount(usage.CacheReadTokens),
						TotalTokenCount:         tokenCount(usage.TotalTokens),
					},
					CustomMetadata: metadata,
					ModelVersion:   responseModel,
					FinishReason:   finish,
					TurnComplete:   true,
				}
				if b.Enricher != nil {
					b.Enricher.EnrichLLMResponseSpan(activeSpan, finalResponse)
				}
				if !yield(finalResponse, nil) {
					return
				}
			case tukamodel.EventError:
				if event.Error != nil {
					yield(nil, event.Error)
				} else {
					yield(nil, contracts.E(contracts.ErrProviderProtocol, "model backend emitted an empty error event", nil))
				}
				return
			default:
				yield(nil, contracts.E(contracts.ErrProviderProtocol, "model backend emitted an unknown stream event", nil))
				return
			}
		}
		if !done {
			yield(nil, contracts.E(contracts.ErrProviderProtocol, "model backend ended before response_done", nil))
		}
	}
}

func (b *Bridge) now() time.Time {
	if b.Now != nil {
		return b.Now()
	}
	return time.Now()
}

func (b *Bridge) reportCacheAnomaly(ctx context.Context, diagnostics *contracts.LLMCallDiagnostics, anomaly PromptCacheAnomaly) {
	diagnostics.AddCacheAnomaly(anomaly.Code)
	if b.Logger != nil {
		// Explicit cache keys can come from callers, so only log their digest.
		var keyHash string
		if anomaly.CacheKey != "" {
			sum := sha256.Sum256([]byte(anomaly.CacheKey))
			keyHash = fmt.Sprintf("%x", sum[:16])
		}
		b.Logger.WarnContext(ctx, "prompt_cache_anomaly",
			"code", anomaly.Code, "cache_key_hash", keyHash, "model", anomaly.Model,
			"tool_scope", anomaly.ToolScope, "prev_tool_scope", anomaly.PrevToolScope,
			"added_tools", anomaly.AddedTools, "removed_tools", anomaly.RemovedTools,
			"schema_changed_tools", anomaly.SchemaChangedTools, "tools_reordered", anomaly.ToolsReordered,
			"prev_system_bytes", anomaly.PrevSystemBytes, "curr_system_bytes", anomaly.CurrSystemBytes,
			"system_diff_offset", anomaly.SystemDiffOffset, "mutated_history_index", anomaly.MutatedHistoryIndex,
			"input_tokens", anomaly.InputTokens, "cache_read_tokens", anomaly.CacheReadTokens,
			"prev_input_tokens", anomaly.PrevInputTokens, "tail_diverged", anomaly.TailDiverged, "elapsed_ms", anomaly.Elapsed.Milliseconds())
	}
	if b.OnCacheAnomaly != nil {
		b.OnCacheAnomaly(anomaly)
	}
}

type promptCacheContext interface {
	Session() session.Session
	Agent() agent.Agent
}

type promptCacheKeyContextKey struct{}

// WithPromptCacheKey supplies a cache key for calls outside a chat invocation.
func WithPromptCacheKey(ctx context.Context, key string) context.Context {
	if key == "" {
		return ctx
	}
	return context.WithValue(ctx, promptCacheKeyContextKey{}, key)
}

func promptCacheKey(ctx context.Context, modelName string) string {
	if key, _ := ctx.Value(promptCacheKeyContextKey{}).(string); key != "" {
		return key
	}
	invocation, ok := ctx.(promptCacheContext)
	if !ok {
		return ""
	}
	value, currentAgent := invocation.Session(), invocation.Agent()
	if value == nil || value.ID() == "" || modelName == "" || currentAgent == nil || currentAgent.Name() == "" {
		return ""
	}
	digest := sha256.Sum256([]byte(value.AppName() + "\x00" + value.UserID() + "\x00" + value.ID() +
		"\x00" + modelName + "\x00" + currentAgent.Name()))
	// A 128-bit digest keeps the key compact while preventing session/user IDs
	// and the model/agent cache-routing dimensions from being disclosed.
	return fmt.Sprintf("tuke-session-v2:%x", digest[:16])
}

func responseMetadata(responseID, responseModel string) map[string]any {
	if responseID == "" && responseModel == "" {
		return nil
	}
	metadata := make(map[string]any, 2)
	if responseID != "" {
		metadata[contracts.ResponseIDMetadataKey] = responseID
	}
	if responseModel != "" {
		metadata["response_model"] = responseModel
	}
	return metadata
}

func toCitationMetadata(citations []tukamodel.Citation) (*genai.CitationMetadata, error) {
	if len(citations) == 0 {
		return nil, nil
	}
	metadata := &genai.CitationMetadata{Citations: make([]*genai.Citation, 0, len(citations))}
	for _, citation := range citations {
		if citation.StartIndex < 0 || citation.EndIndex <= citation.StartIndex ||
			citation.EndIndex > math.MaxInt32 || strings.TrimSpace(citation.URL) == "" {
			return nil, fmt.Errorf("invalid citation range or URL")
		}
		metadata.Citations = append(metadata.Citations, &genai.Citation{
			StartIndex: int32(citation.StartIndex),
			EndIndex:   int32(citation.EndIndex),
			Title:      strings.TrimSpace(citation.Title),
			URI:        strings.TrimSpace(citation.URL),
		})
	}
	return metadata, nil
}

func encodeContinuationSignature(provider string, items []json.RawMessage, sources tukamodel.SearchSources) ([]byte, error) {
	payload, err := json.Marshal(continuationSignature{Version: 1, Provider: provider, Items: items, Sources: sources})
	if err != nil {
		return nil, err
	}
	return append([]byte(continuationSignaturePrefix), payload...), nil
}

func parseContinuationSignature(signature []byte) (*continuationSignature, error) {
	if !bytes.HasPrefix(signature, []byte(continuationSignaturePrefix)) {
		return nil, nil
	}
	var envelope continuationSignature
	if err := json.Unmarshal(signature[len(continuationSignaturePrefix):], &envelope); err != nil {
		return nil, err
	}
	if envelope.Version != 1 || envelope.Provider == "" || (len(envelope.Items) == 0 && len(envelope.Sources) == 0) {
		return nil, fmt.Errorf("invalid provider continuation signature")
	}
	return &envelope, nil
}

// StoredSearchSources returns only public search metadata, never opaque provider items.
func StoredSearchSources(content *genai.Content) tukamodel.SearchSources {
	if content != nil && content.Role == genai.RoleModel {
		for _, part := range content.Parts {
			if part == nil {
				continue
			}
			if env, err := parseContinuationSignature(part.ThoughtSignature); err == nil && env != nil && len(env.Sources) > 0 {
				return env.Sources
			}
		}
	}
	return nil
}

// ContinuationProvider exposes only the provider identity from Tuka's opaque
// persistence envelope. Product code uses it to keep pre-model-lock sessions
// on their original backend without inspecting or exposing provider payloads.
func ContinuationProvider(signature []byte) (string, bool) {
	envelope, err := parseContinuationSignature(signature)
	if err != nil || envelope == nil {
		return "", false
	}
	return envelope.Provider, true
}

// HistoryProvider recovers the binding of a legacy session before continuation
// envelopes are replayed or removed by a rollback.
func HistoryProvider(events session.Events, defaultProvider string) string {
	for index := events.Len() - 1; index >= 0; index-- {
		event := events.At(index)
		if event == nil || event.Content == nil {
			continue
		}
		for _, part := range event.Content.Parts {
			if part == nil {
				continue
			}
			if provider, ok := ContinuationProvider(part.ThoughtSignature); ok {
				return provider
			}
		}
	}
	return defaultProvider
}

// StoredWebSearchStatuses recovers display statuses from persisted model
// content without exposing the provider's search payload or reasoning.
func StoredWebSearchStatuses(content *genai.Content) []tukamodel.HostedToolStatus {
	if content == nil || content.Role != genai.RoleModel {
		return nil
	}
	var statuses []tukamodel.HostedToolStatus
	seen := make(map[string]bool)
	for _, part := range content.Parts {
		if part == nil {
			continue
		}
		envelope, err := parseContinuationSignature(part.ThoughtSignature)
		if err != nil || envelope == nil {
			continue
		}
		for _, raw := range envelope.Items {
			var item struct {
				Type   string `json:"type"`
				ID     string `json:"id"`
				Status string `json:"status"`
			}
			if err := json.Unmarshal(raw, &item); err != nil || item.Type != "web_search_call" ||
				item.ID == "" || item.Status == "" || seen[item.ID] {
				continue
			}
			seen[item.ID] = true
			statuses = append(statuses, tukamodel.HostedToolStatus{
				Name: string(tukamodel.HostedToolWebSearch), CallID: item.ID, Status: item.Status,
			})
		}
	}
	return statuses
}

func tokenCount(value int64) int32 {
	if value <= 0 {
		return 0
	}
	if value > math.MaxInt32 {
		return math.MaxInt32
	}
	return int32(value)
}

type responsePartKind uint8

const (
	responsePartThinking responsePartKind = iota
	responsePartText
	responsePartToolCall
	responsePartHostedTool
)

type responsePart struct {
	kind       responsePartKind
	text       strings.Builder
	call       *genai.FunctionCall
	hostedTool *tukamodel.HostedToolStatus
	safe       bool
	signature  []byte
}

type responseContentAccumulator struct {
	// Hosted tool insertions can move segments while a text builder is still open.
	segments  []*responsePart
	openIndex int
	hasOpen   bool
}

func (a *responseContentAccumulator) start(kind responsePartKind, safe bool) {
	a.closeOpen()
	a.segments = append(a.segments, &responsePart{kind: kind, safe: safe})
	a.openIndex = len(a.segments) - 1
	a.hasOpen = true
}

func (a *responseContentAccumulator) append(kind responsePartKind, delta string, safe bool) {
	if !a.hasOpen || a.segments[a.openIndex].kind != kind ||
		(kind == responsePartThinking && a.segments[a.openIndex].safe != safe) {
		a.start(kind, safe)
	}
	a.segments[a.openIndex].text.WriteString(delta)
}

func (a *responseContentAccumulator) end(kind responsePartKind) {
	if a.hasOpen && a.segments[a.openIndex].kind == kind {
		a.hasOpen = false
	}
}

func (a *responseContentAccumulator) closeOpen() { a.hasOpen = false }

func (a *responseContentAccumulator) addToolCall(call tukamodel.ToolCall) error {
	if call.ID == "" || call.Name == "" {
		return fmt.Errorf("tool call is missing id or name")
	}
	var arguments map[string]any
	if err := json.Unmarshal(call.Arguments, &arguments); err != nil {
		return fmt.Errorf("tool %q: arguments must be a JSON object: %w", call.ID, err)
	}
	if arguments == nil {
		return fmt.Errorf("tool %q: arguments must be a JSON object", call.ID)
	}
	a.closeOpen()
	a.segments = append(a.segments, &responsePart{
		kind: responsePartToolCall,
		call: &genai.FunctionCall{ID: call.ID, Name: call.Name, Args: arguments},
	})
	return nil
}

func (a *responseContentAccumulator) addHostedTool(status tukamodel.HostedToolStatus) {
	for _, segment := range a.segments {
		if segment.kind == responsePartHostedTool && segment.hostedTool != nil &&
			segment.hostedTool.CallID == status.CallID && segment.hostedTool.Name == status.Name {
			segment.hostedTool.Status = status.Status
			return
		}
	}
	segment := &responsePart{
		kind:       responsePartHostedTool,
		hostedTool: &status,
	}
	if a.hasOpen && a.segments[a.openIndex].kind == responsePartText {
		// Keep Markdown and citation spans together across hosted tool updates.
		// A hosted tool arriving while a text segment is still open (such as
		// Gemini grounding metadata attached to a late text chunk) grounded
		// that open text block and belongs immediately before it rather than
		// after the completed answer.
		a.segments = slices.Insert(a.segments, a.openIndex, segment)
		a.openIndex++
		return
	}
	a.closeOpen()
	a.segments = append(a.segments, segment)
}

func (a *responseContentAccumulator) hostedToolMetadata() []map[string]any {
	var out []map[string]any
	partIdx := 0
	for _, segment := range a.segments {
		switch segment.kind {
		case responsePartThinking:
			if segment.text.Len() == 0 && len(segment.signature) == 0 {
				continue
			}
			partIdx++
		case responsePartText:
			if segment.text.Len() > 0 {
				partIdx++
			}
		case responsePartToolCall:
			if segment.call != nil {
				partIdx++
			}
		case responsePartHostedTool:
			if segment.hostedTool != nil {
				out = append(out, map[string]any{
					"name":       segment.hostedTool.Name,
					"call_id":    segment.hostedTool.CallID,
					"status":     segment.hostedTool.Status,
					"part_index": partIdx,
				})
			}
		}
	}
	return out
}

func (a *responseContentAccumulator) attachSignature(signature []byte) {
	if len(signature) == 0 {
		return
	}
	// ADK deliberately carries ThoughtSignature on function calls through the
	// tool loop, so prefer the first call. Text-only responses retain it on the
	// first persisted part for the next user turn.
	for _, segment := range a.segments {
		if segment.kind == responsePartToolCall {
			segment.signature = append([]byte(nil), signature...)
			return
		}
	}
	for _, segment := range a.segments {
		if segment.text.Len() > 0 {
			segment.signature = append([]byte(nil), signature...)
			return
		}
	}
	a.segments = append(a.segments, &responsePart{kind: responsePartThinking, signature: append([]byte(nil), signature...)})
}

func (a *responseContentAccumulator) parts() []*genai.Part {
	parts := make([]*genai.Part, 0, len(a.segments))
	for _, segment := range a.segments {
		switch segment.kind {
		case responsePartThinking:
			if segment.text.Len() == 0 && len(segment.signature) == 0 {
				continue
			}
			part := &genai.Part{Text: segment.text.String(), Thought: true, ThoughtSignature: segment.signature}
			markDisplaySafeThinkingSummary(part, segment.safe)
			parts = append(parts, part)
		case responsePartText:
			if segment.text.Len() > 0 {
				parts = append(parts, &genai.Part{Text: segment.text.String(), ThoughtSignature: segment.signature})
			}
		case responsePartToolCall:
			if segment.call != nil {
				parts = append(parts, &genai.Part{FunctionCall: segment.call, ThoughtSignature: segment.signature})
			}
		}
	}
	return parts
}

func markDisplaySafeThinkingSummary(part *genai.Part, safe bool) {
	if !safe || part == nil {
		return
	}
	part.PartMetadata = map[string]any{DisplaySafeThinkingSummaryMetadataKey: true}
}

func thinkingDeltaDisplaySafe(event tukamodel.StreamEvent, request tukamodel.ThinkingRequest) bool {
	return request.Summary && strings.Contains(strings.ToLower(event.RawType), "summary")
}

func (b *Bridge) measure(ctx context.Context, req tukamodel.Request) (contextusage.Estimate, error) {
	if p, ok := b.Backend.(tukamodel.PromptInputNormalizer); ok {
		var err error
		req, err = p.PromptInput(req)
		if err != nil {
			return contextusage.Estimate{}, err
		}
	}
	return b.ContextEstimator.Measure(ctx, req), nil
}

type turnModelKey struct{ bridge *Bridge }
type turnModel struct {
	id    string
	level tukamodel.ThinkingLevel
}

type turnBudgetKey struct{ bridge *Bridge }

type SwitchRejection struct {
	Previous, Target string
	Estimated        int
	Limit            int64
}

// TurnBudget snapshots catalog limits for one run. A switch is checked on its
// first fully assembled prompt, before history can be compacted.
type TurnBudget struct {
	CatalogTools   tukamodel.CatalogTools
	logged         *atomic.Bool
	Rejection      *SwitchRejection
	Limits         tukamodel.TokenLimits
	TextOnly       bool
	ThinkingLevels []tukamodel.ThinkingLevel // nil: unknown, empty: model default only
	WorkerThinking tukamodel.ThinkingLevel   // optional override for multi-step workers
	PreviousLimits tukamodel.TokenLimits
	PreviousModel  string
	AcceptSwitch   func(agent.InvocationContext) error
}

func (budget TurnBudget) SupportsThinking(level tukamodel.ThinkingLevel) bool {
	return level == "" || level == tukamodel.ThinkingAuto || budget.ThinkingLevels == nil || slices.Contains(budget.ThinkingLevels, level)
}

// WorkerEffort only applies the catalog preference when the user didn't choose an effort.
func (budget TurnBudget) WorkerEffort(level tukamodel.ThinkingLevel, explicit bool) tukamodel.ThinkingLevel {
	if !explicit && budget.WorkerThinking != "" {
		return budget.WorkerThinking
	}
	return level
}

func (b *Bridge) WithTurnBudget(ctx context.Context, budget TurnBudget) context.Context {
	budget.logged = new(atomic.Bool)
	if b.Summary != nil {
		ctx = b.Summary.WithTurnBudget(ctx, TurnBudget{Limits: budget.Limits, ThinkingLevels: budget.ThinkingLevels})
	}
	if b.CodingWorker != nil {
		ctx = b.CodingWorker.WithTurnBudget(ctx, TurnBudget{Limits: budget.Limits, TextOnly: budget.TextOnly, ThinkingLevels: budget.ThinkingLevels})
	}
	if b.Worker != nil {
		// Reuse the selected model's capabilities without the main session's
		// pending switch, rejection state or commit callback.
		ctx = b.Worker.WithTurnBudget(ctx, TurnBudget{
			Limits: budget.Limits, TextOnly: budget.TextOnly,
			ThinkingLevels: budget.ThinkingLevels, WorkerThinking: budget.WorkerThinking,
		})
	}
	return context.WithValue(ctx, turnBudgetKey{b}, &budget)
}

// BindDefault snapshots non-interactive runs (scheduled tasks and Feishu).
func (b *Bridge) BindDefault(ctx context.Context) context.Context {
	if b == nil || b.ResolveBudget == nil {
		return ctx
	}
	modelID, thinking := b.Defaults()
	if origin, ok := hitl.TurnOrigin(ctx); ok && origin.Model == "" {
		origin.Model, origin.Thinking = modelID, string(thinking.Level)
		ctx = hitl.WithOrigin(ctx, origin)
	}
	if modelID != "" {
		ctx = b.WithTurnModel(ctx, modelID, thinking.Level)
	}
	return b.WithTurnBudget(ctx, b.ResolveBudget(ctx, modelID))
}

// BindWorker freezes the turn selection for a run, including standalone
// workers started without a parent turn. Compaction uses the main summary bridge.
func (b *Bridge) BindWorker(ctx context.Context, output int32, fallback int) (context.Context, int) {
	choice, _ := ctx.Value(turnModelKey{b}).(turnModel)
	if choice.id == "" {
		id, thinking := b.Defaults()
		choice = turnModel{id, thinking.Level}
		ctx = b.WithTurnModel(ctx, id, thinking.Level)
	}
	budget, _ := ctx.Value(turnBudgetKey{b}).(*TurnBudget)
	if budget == nil {
		if b.ResolveBudget == nil {
			return ctx, fallback
		}
		resolved := b.ResolveBudget(ctx, choice.id)
		budget = &resolved
		ctx = b.WithTurnBudget(ctx, resolved)
	}
	effective := b.resolve(budget.Limits, int64(output), fallback)
	if b.Logger != nil {
		b.Logger.InfoContext(ctx, "worker_budget_resolved", "model", choice.id, "source", budget.Limits.Source, "input_limit", effective.MaxInput, "compaction_threshold", effective.Threshold)
	}
	return ctx, effective.Threshold
}

func (b *Bridge) SummaryLimit(ctx context.Context, _ int64) int64 {
	if budget, _ := ctx.Value(turnBudgetKey{b}).(*TurnBudget); budget != nil && budget.Limits.HasInputBudget() {
		return b.inputBudget(budget.Limits)
	}
	return -1
}

func (b *Bridge) resolve(l tukamodel.TokenLimits, output int64, fallback int) tukamodel.ModelBudget {
	return l.Budget(output, b.InputLimitOverride, b.CompactionRatio, fallback)
}
func (b *Bridge) inputBudget(l tukamodel.TokenLimits) int64 {
	return b.resolve(l, 0, b.CompactionThreshold).MaxInput
}
func (b *Bridge) CompactionThresholdFor(l tukamodel.TokenLimits) int {
	return b.resolve(l, 0, b.CompactionThreshold).Threshold
}

// WithTurnModel scopes the model to this turn's main, summary and automation
// calls. Only the main and summary calls share the selected reasoning effort.
func (b *Bridge) WithTurnModel(ctx context.Context, id string, level tukamodel.ThinkingLevel) context.Context {
	if b.Summary != nil {
		summaryLevel := level
		if b.Backend != nil && tukamodel.IsResponsesConnection(b.Backend.ID()) {
			summaryLevel = tukamodel.ThinkingAuto
		}
		ctx = b.Summary.WithTurnModel(ctx, id, summaryLevel)
	}
	if b.CodingWorker != nil {
		ctx = b.CodingWorker.WithTurnModel(ctx, id, level)
	}
	if b.Worker != nil {
		_, thinking := b.Worker.Defaults()
		ctx = b.Worker.WithTurnModel(ctx, id, thinking.Level)
	}
	return context.WithValue(ctx, turnModelKey{b}, turnModel{id, level})
}

// EffectiveModel returns the model ID that will be sent for ctx and requestModel.
func (b *Bridge) EffectiveModel(ctx context.Context, requestModel string) string {
	if b == nil {
		return strings.TrimSpace(requestModel)
	}
	if ctx != nil {
		if choice, ok := ctx.Value(turnModelKey{b}).(turnModel); ok && strings.TrimSpace(choice.id) != "" {
			return strings.TrimSpace(choice.id)
		}
	}
	if m := strings.TrimSpace(requestModel); m != "" && m != b.Name() {
		return m
	}
	modelID, _ := b.Defaults()
	return strings.TrimSpace(modelID)
}

type hostedToolsContextKey struct{}
type hostedToolsOverride struct {
	tools []tukamodel.HostedToolDefinition
}

// WithHostedToolsOverride overrides a bridge's HostedTools for calls under ctx
// so foreground compaction inherits the invoking agent's exact HostedTools
// prefix without mutating the shared summary bridge.
func WithHostedToolsOverride(ctx context.Context, tools []tukamodel.HostedToolDefinition) context.Context {
	return context.WithValue(ctx, hostedToolsContextKey{}, hostedToolsOverride{tools: slices.Clone(tools)})
}

func (b *Bridge) prepare(ctx context.Context, request *model.LLMRequest) (*model.LLMRequest, tukamodel.Request, error) {
	normalized := *request
	defaultModel, thinking := b.Defaults()
	if choice, ok := ctx.Value(turnModelKey{b}).(turnModel); ok {
		normalized.Model = choice.id
		thinking.Level = choice.level
	} else if normalized.Model == "" || normalized.Model == b.Name() {
		normalized.Model = defaultModel
	}
	// Keep request in ADK storage order for compaction's append-only check.
	normalized.Contents = normalizeToolHistory(turncontext.ForModel(asynctask.VisibleContents(ctx, request.Contents)), b.Backend != nil && b.Backend.ID() == "gemini")
	// ADK 2.10 delegates continuation to providers. Never modify shared history.
	for _, tail := range slices.Backward(normalized.Contents) {
		if tail == nil || len(tail.Parts) == 0 {
			continue
		}
		if tail.Role == genai.RoleModel {
			normalized.Contents = append(slices.Clip(normalized.Contents), genai.NewContentFromText(compactionbridge.ContinuationPrompt, genai.RoleUser))
		}
		break
	}
	canonical, err := toRequest(&normalized, defaultModel, thinking)
	if override, ok := ctx.Value(hostedToolsContextKey{}).(hostedToolsOverride); ok {
		canonical.HostedTools = override.tools
	} else if budget, _ := ctx.Value(turnBudgetKey{b}).(*TurnBudget); b.Role == "main" && budget != nil && budget.CatalogTools != nil {
		canonical.HostedTools = budget.CatalogTools.Merge(b.HostedTools)
	} else {
		canonical.HostedTools = b.HostedTools
	}
	// toRequest owns the slice. Leave ADK declarations and shared history intact.
	if b.Backend != nil && tukamodel.IsResponsesConnection(b.Backend.ID()) && slices.ContainsFunc(canonical.HostedTools, func(t tukamodel.HostedToolDefinition) bool { return t.Type == tukamodel.HostedToolWebSearch }) {
		canonical.Tools = slices.DeleteFunc(canonical.Tools, func(t tukamodel.ToolDefinition) bool { return t.Name == "web_search" })
	}
	return &normalized, canonical, err
}

func toRequest(request *model.LLMRequest, defaultModel string, thinking tukamodel.ThinkingRequest) (tukamodel.Request, error) {
	if request == nil {
		return tukamodel.Request{}, contracts.E(contracts.ErrInvalidArgument, "nil ADK request", nil)
	}
	modelName := request.Model
	if modelName == "" {
		modelName = defaultModel
	}
	if modelName == "" {
		return tukamodel.Request{}, contracts.E(contracts.ErrInvalidArgument, "model is required", nil)
	}
	out := tukamodel.Request{Model: modelName, Thinking: thinking, Store: false}
	if request.Config != nil {
		out.MaxOutputTokens = int64(request.Config.MaxOutputTokens)
		out.ResponseMIMEType = request.Config.ResponseMIMEType
		out.Temperature = request.Config.Temperature
		if request.Config.ToolConfig != nil &&
			request.Config.ToolConfig.FunctionCallingConfig != nil &&
			request.Config.ToolConfig.FunctionCallingConfig.Mode == genai.FunctionCallingConfigModeNone {
			out.ToolChoice = tukamodel.ToolChoiceNone
		}
		if request.Config.SystemInstruction != nil {
			systemStart := len(out.Messages)
			messages, err := contentToMessages(request.Config.SystemInstruction, "system")
			if err != nil {
				return tukamodel.Request{}, fmt.Errorf("convert system instruction: %w", err)
			}
			out.Messages = append(out.Messages, messages...)
			if len(out.Messages) > systemStart {
				// Keep implicit caching enabled for the growing tool loop, while
				// pinning a stable explicit breakpoint after the system prefix.
				out.Messages[len(out.Messages)-1].CacheBreakpoint = true
			}
		}
		for _, tool := range request.Config.Tools {
			if tool == nil {
				continue
			}
			if len(tool.FunctionDeclarations) == 0 || hasNonFunctionTool(tool) {
				return tukamodel.Request{}, contracts.E(contracts.ErrUnsupportedCapability, "non-function ADK tools are unsupported by this model protocol", nil)
			}
			for _, function := range tool.FunctionDeclarations {
				if function == nil {
					continue
				}
				if function.Name == "" {
					return tukamodel.Request{}, contracts.E(contracts.ErrInvalidArgument, "tool function name is required", nil)
				}
				schema := function.ParametersJsonSchema
				if schema == nil {
					schema = function.Parameters
				}
				raw, err := marshalToolSchema(schema)
				if err != nil {
					return tukamodel.Request{}, fmt.Errorf("marshal tool schema for %q: %w", function.Name, err)
				}
				out.Tools = append(out.Tools, tukamodel.ToolDefinition{
					Name: function.Name, Description: function.Description, Parameters: raw,
				})
			}
		}
	}
	for _, content := range request.Contents {
		if content == nil {
			continue
		}
		messages, err := contentToMessages(content, content.Role)
		if err != nil {
			return tukamodel.Request{}, fmt.Errorf("convert ADK content: %w", err)
		}
		out.Messages = append(out.Messages, messages...)
	}
	return out, nil
}

func hasNonFunctionTool(tool *genai.Tool) bool {
	if tool == nil {
		return false
	}
	raw, err := json.Marshal(tool)
	if err != nil {
		return true
	}
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(raw, &fields); err != nil {
		return true
	}
	delete(fields, "functionDeclarations")
	return len(fields) != 0
}

func marshalToolSchema(schema any) (json.RawMessage, error) {
	if schema == nil {
		return json.RawMessage(`{"type":"object","additionalProperties":false}`), nil
	}
	raw, err := json.Marshal(schema)
	if err != nil {
		return nil, err
	}
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	var normalized any
	if err := decoder.Decode(&normalized); err != nil {
		return nil, err
	}
	normalizeSchemaTypes(normalized)
	return json.Marshal(normalized)
}

func normalizeSchemaTypes(schema any) {
	switch value := schema.(type) {
	case map[string]any:
		for key, child := range value {
			if key == "type" {
				value[key] = normalizeSchemaType(child)
			}
			normalizeSchemaTypes(value[key])
		}
	case []any:
		for _, child := range value {
			normalizeSchemaTypes(child)
		}
	}
}

func normalizeSchemaType(value any) any {
	switch schemaType := value.(type) {
	case string:
		switch schemaType {
		case "STRING", "NUMBER", "INTEGER", "BOOLEAN", "ARRAY", "OBJECT", "NULL":
			return strings.ToLower(schemaType)
		default:
			return schemaType
		}
	case []any:
		for index, item := range schemaType {
			schemaType[index] = normalizeSchemaType(item)
		}
	}
	return value
}

func contentToMessages(content *genai.Content, fallbackRole string) ([]tukamodel.Message, error) {
	if content == nil {
		return nil, nil
	}
	role := content.Role
	if fallbackRole == "system" {
		role = "system"
	} else if role == "" {
		role = fallbackRole
	}
	if role == "" {
		role = genai.RoleUser
	}
	if role == genai.RoleModel {
		role = "assistant"
	}
	switch role {
	case "system", "user", "assistant", "tool":
	default:
		return nil, contracts.E(contracts.ErrInvalidArgument, fmt.Sprintf("unsupported content role %q", role), nil)
	}

	message := tukamodel.Message{Role: role}
	var toolMessages []tukamodel.Message
	for _, part := range content.Parts {
		if part == nil {
			continue
		}
		if len(part.ThoughtSignature) > 0 {
			env, err := parseContinuationSignature(part.ThoughtSignature)
			if err != nil {
				return nil, contracts.E(contracts.ErrProviderProtocol, "decode provider continuation signature", err)
			}
			if env != nil && role == "assistant" && len(env.Sources) > 0 {
				data, _ := json.Marshal(env.Sources)
				message.SourceNote = searchSourcesPrefix + string(data)
			}
			if env != nil && len(env.Items) > 0 {
				rawItems, err := json.Marshal(env.Items)
				if err != nil {
					return nil, err
				}
				if len(message.RawItems) > 0 && (message.ReplayProvider != env.Provider || !bytes.Equal(message.RawItems, rawItems)) {
					return nil, contracts.E(contracts.ErrProviderProtocol, "content contains conflicting provider continuation signatures", nil)
				}
				message.RawItems = rawItems
				message.ReplayProvider = env.Provider
			}
		}
		switch {
		case part.FunctionCall != nil:
			arguments := part.FunctionCall.Args
			if arguments == nil {
				arguments = map[string]any{}
			}
			raw, err := marshalCanonicalJSON(arguments)
			if err != nil {
				return nil, fmt.Errorf("marshal function call %q arguments: %w", part.FunctionCall.ID, err)
			}
			message.ToolCalls = append(message.ToolCalls, tukamodel.ToolCall{
				ID: part.FunctionCall.ID, Name: part.FunctionCall.Name, Arguments: raw,
			})
		case part.FunctionResponse != nil:
			response := part.FunctionResponse.Response
			if asynctask.IsSubagentTool(part.FunctionResponse.Name) {
				response = asynctask.SubagentModelResult(response)
			}
			if response == nil {
				response = map[string]any{}
			}
			raw, err := marshalCanonicalJSON(response)
			if err != nil {
				return nil, fmt.Errorf("marshal function response %q: %w", part.FunctionResponse.ID, err)
			}
			var media []tukamodel.ToolMedia
			for _, attachment := range part.FunctionResponse.Parts {
				if attachment == nil || (attachment.InlineData == nil) == (attachment.FileData == nil) {
					return nil, contracts.E(contracts.ErrInvalidArgument, "invalid tool result attachment", nil)
				}
				m := tukamodel.ToolMedia{MediaProcessing: string(attachment.MediaProcessing)}
				if blob := attachment.InlineData; blob != nil {
					m.Data, m.MIMEType, m.Name = blob.Data, blob.MIMEType, blob.DisplayName
				} else {
					file := attachment.FileData
					m.URL, m.MIMEType, m.Name = file.FileURI, file.MIMEType, file.DisplayName
				}
				if m.MIMEType == "" || (len(m.Data) == 0 && m.URL == "") {
					return nil, contracts.E(contracts.ErrInvalidArgument, "empty tool result attachment or MIME type", nil)
				}
				media = append(media, m)
			}
			toolMessages = append(toolMessages, tukamodel.Message{
				ToolMedia:  media,
				Role:       "tool",
				ToolCallID: part.FunctionResponse.ID,
				Name:       part.FunctionResponse.Name,
				Content:    string(raw),
			})
		case part.InlineData != nil:
			if role != "user" {
				return nil, contracts.E(contracts.ErrUnsupportedCapability, "file input is only supported in user messages", nil)
			}
			mimeType := strings.TrimSpace(part.InlineData.MIMEType)
			if len(part.InlineData.Data) == 0 || !strings.HasPrefix(mimeType, "image/") {
				return nil, contracts.E(contracts.ErrUnsupportedCapability, "inline document data is unsupported", nil)
			}
			message.Images = append(message.Images, tukamodel.ImageInput{
				Data: part.InlineData.Data, MIMEType: mimeType,
			})
		case part.FileData != nil:
			if role != "user" {
				return nil, contracts.E(contracts.ErrUnsupportedCapability, "file input is only supported in user messages", nil)
			}
			mimeType := strings.TrimSpace(part.FileData.MIMEType)
			fileURL := strings.TrimSpace(part.FileData.FileURI)
			if fileURL == "" || mimeType == "" {
				return nil, contracts.E(contracts.ErrInvalidArgument, "invalid URL file data", nil)
			}
			if strings.HasPrefix(mimeType, "image/") {
				message.Images = append(message.Images, tukamodel.ImageInput{
					URL: fileURL, MIMEType: mimeType,
				})
			} else {
				message.Files = append(message.Files, tukamodel.FileInput{
					Name: part.FileData.DisplayName, URL: fileURL, MIMEType: mimeType,
				})
			}
		case hasUnsupportedPartData(part):
			return nil, contracts.E(contracts.ErrUnsupportedCapability, "non-text ADK content is unsupported by this model protocol", nil)
		case part.Thought:
			message.Thinking += part.Text
		default:
			message.Content += part.Text
		}
	}

	message.Content += message.SourceNote
	// A provider response can carry opaque continuation items without
	// displayable thinking or text. Preserve its
	// ThoughtSignature even when there is no displayable thinking or text.
	hasRegularContent := message.Content != "" || message.Thinking != "" || len(message.ToolCalls) > 0 || len(message.RawItems) > 0 || len(message.Images) > 0 || len(message.Files) > 0
	if len(toolMessages) == 0 {
		if !hasRegularContent {
			return nil, nil
		}
		return []tukamodel.Message{message}, nil
	}
	// OpenAI Chat requires one tool message per tool_call_id. ADK can group
	// parallel FunctionResponses into one user Content, so expand them.
	if !hasRegularContent {
		return toolMessages, nil
	}
	if len(message.ToolCalls) > 0 {
		return append([]tukamodel.Message{message}, toolMessages...), nil
	}
	return append(toolMessages, message), nil
}

func marshalCanonicalJSON(v any) ([]byte, error) {
	raw, err := json.Marshal(v)
	if err != nil || !needsCanonicalJSON(v) {
		return raw, err
	}
	var normalized any
	if err := json.Unmarshal(raw, &normalized); err != nil {
		return nil, err
	}
	return json.Marshal(normalized)
}

func needsCanonicalJSON(v any) bool {
	switch value := v.(type) {
	case nil, bool, string, float64:
		return false
	case map[string]any:
		for _, item := range value {
			if needsCanonicalJSON(item) {
				return true
			}
		}
		return false
	case []any:
		for _, item := range value {
			if needsCanonicalJSON(item) {
				return true
			}
		}
		return false
	default:
		return true
	}
}

func hasUnsupportedPartData(part *genai.Part) bool {
	return part.VideoMetadata != nil ||
		part.ExecutableCode != nil || part.CodeExecutionResult != nil ||
		part.ToolCall != nil || part.ToolResponse != nil || part.MediaResolution != nil
}

func mapFinish(reason string) genai.FinishReason {
	switch reason {
	case "stop":
		return genai.FinishReasonStop
	case "length", "max_output_tokens":
		return genai.FinishReasonMaxTokens
	case "content_filter":
		return genai.FinishReasonSafety
	case "tool_call":
		return genai.FinishReasonOther
	default:
		return genai.FinishReasonOther
	}
}

func nextCompactionAttemptID(ic agent.InvocationContext) string {
	seq := compactionAttemptSeq.Add(1)
	if ic != nil && strings.TrimSpace(ic.InvocationID()) != "" {
		return fmt.Sprintf("compaction:%s:%d", strings.TrimSpace(ic.InvocationID()), seq)
	}
	return fmt.Sprintf("compaction:%d", seq)
}

func compactionStatusMetadata(
	attemptID, status, eventID, summaryText string,
	budgetBefore, budgetAfter, threshold, eventCount int,
) map[string]any {
	payload := map[string]any{
		"id":     attemptID,
		"status": status,
	}
	if eventID != "" {
		payload["event_id"] = eventID
	}
	if summaryText != "" {
		payload["text"] = summaryText
	}
	if budgetBefore > 0 {
		payload["budget_before"] = budgetBefore
	}
	if budgetAfter > 0 {
		payload["budget_after"] = budgetAfter
	}
	if threshold > 0 {
		payload["threshold"] = threshold
	}
	if eventCount > 0 {
		payload["event_count"] = eventCount
	}
	return map[string]any{
		contracts.CompactionStatusMetadataKey: payload,
	}
}

// DetachedTurn copies only immutable model selection and limits. In particular
// no staged input, main agent capability, or parent session crosses this edge.
func (b *Bridge) DetachedTurn(ctx context.Context) func(context.Context) context.Context {
	choice, ok := ctx.Value(turnModelKey{b}).(turnModel)
	if !ok {
		id, thinking := b.Defaults()
		choice = turnModel{id, thinking.Level}
	}
	var budget TurnBudget
	source, hasBudget := ctx.Value(turnBudgetKey{b}).(*TurnBudget)
	if hasBudget && source != nil {
		budget = TurnBudget{Limits: source.Limits, TextOnly: source.TextOnly, ThinkingLevels: slices.Clone(source.ThinkingLevels), WorkerThinking: source.WorkerThinking}
	}
	return func(bg context.Context) context.Context {
		bg = b.WithTurnModel(bg, choice.id, choice.level)
		if hasBudget {
			bg = b.WithTurnBudget(bg, budget)
		}
		return bg
	}
}
