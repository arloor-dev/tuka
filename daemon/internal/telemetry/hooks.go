package telemetry

import (
	"encoding/json"
	"log/slog"
	"sync"
	"time"

	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/trace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/tool"

	"github.com/arloor/tuka/daemon/internal/contracts"
)

// LLMObserver receives one notification per completed model call from the
// ADK bridge and records the APMPlus LLM series. system identifies the
// model provider (gen_ai_system); serverAddress is the provider API base.
type LLMObserver struct {
	metrics       *Metrics
	system        string
	serverAddress string
	logger        *slog.Logger
}

// NewLLMObserver builds the bridge observer. A nil Metrics yields a no-op
// observer, so callers can wire it without checking whether telemetry is
// enabled.
func NewLLMObserver(metrics *Metrics, system, serverAddress string, logger *slog.Logger) *LLMObserver {
	return &LLMObserver{metrics: metrics, system: system, serverAddress: serverAddress, logger: logger}
}

// ObserveLLMCall implements adkbridge.CallObserver. Token metrics require
// provider usage metadata; protocol anomalies are logged and metered
// independently.
func (o *LLMObserver) ObserveLLMCall(modelName string, stream bool, usage contracts.TokenUsage, diagnostics contracts.LLMCallDiagnostics, duration time.Duration, callErr error) {
	if o == nil {
		return
	}
	if o.logger != nil {
		for anomalyType, count := range diagnostics.ProtocolAnomalies {
			if count > 0 {
				o.logger.Warn("LLM provider protocol anomaly suppressed",
					"model", modelName, "stream", stream,
					"anomaly_type", anomalyType, "count", count)
			}
		}
		switch {
		case callErr != nil:
			o.logger.Warn("LLM call failed",
				"model", modelName, "stream", stream,
				"duration_ms", duration.Milliseconds(), "error", callErr)
		case usage.InputTokens <= 0 && usage.OutputTokens <= 0 && usage.TotalTokens <= 0:
			o.logger.Warn("LLM call completed without usage metadata",
				"model", modelName, "stream", stream, "duration_ms", duration.Milliseconds())
		}
	}
	if o.metrics == nil {
		return
	}
	o.metrics.RecordLLMCall(o.system, o.serverAddress, modelName, stream, usage, diagnostics, duration.Seconds(), callErr)
}

// ToolTracker measures tool executions through the llmagent tool callbacks
// and records the APMPlus tool series. ADK invokes before and after
// callbacks on the same tool context, so calls correlate by invocation ID
// and function call ID.
type ToolTracker struct {
	metrics *Metrics

	mu      sync.Mutex
	pending map[string]pendingToolCall
}

type pendingToolCall struct {
	start      time.Time
	inputBytes int
}

// NewToolTracker builds the tracker. A nil Metrics yields a no-op tracker.
func NewToolTracker(metrics *Metrics) *ToolTracker {
	return &ToolTracker{metrics: metrics, pending: make(map[string]pendingToolCall)}
}

// BeforeTool implements llmagent.BeforeToolCallback. It annotates the
// execute_tool span with the veadk-aligned input attributes and records
// the call start. It never alters the tool call.
func (t *ToolTracker) BeforeTool(ctx agent.Context, toolTool tool.Tool, args map[string]any) (map[string]any, error) {
	if t == nil || t.metrics == nil {
		return nil, nil
	}
	if traceContent() && toolTool.Name() != "mcp_search" && toolTool.Name() != "mcp_call" {
		if span := trace.SpanFromContext(ctx); span.IsRecording() {
			input := jsonString(args)
			span.SetAttributes(
				attribute.String("gen_ai.tool.input", input),
				attribute.String("gen_ai.input", input),
			)
		}
	}
	t.mu.Lock()
	t.pending[toolCallKey(ctx)] = pendingToolCall{start: time.Now(), inputBytes: jsonLen(args)}
	t.mu.Unlock()
	return nil, nil
}

// AfterTool implements llmagent.AfterToolCallback. It annotates the
// execute_tool span with the output attributes and records the APMPlus
// tool metrics. It never alters the tool result.
func (t *ToolTracker) AfterTool(ctx agent.Context, toolTool tool.Tool, args, result map[string]any, err error) (map[string]any, error) {
	if t == nil || t.metrics == nil {
		return nil, nil
	}
	if traceContent() && toolTool.Name() != "mcp_search" && toolTool.Name() != "mcp_call" {
		if span := trace.SpanFromContext(ctx); span.IsRecording() {
			output := jsonString(result)
			span.SetAttributes(
				attribute.String("gen_ai.tool.output", output),
				attribute.String("gen_ai.output", output),
			)
		}
	}
	key := toolCallKey(ctx)
	t.mu.Lock()
	pending, ok := t.pending[key]
	delete(t.pending, key)
	t.mu.Unlock()
	if !ok {
		// The before callback short-circuited the call; nothing ran.
		return nil, nil
	}
	t.metrics.RecordToolCall(toolTool.Name(), time.Since(pending.start).Seconds(), pending.inputBytes, jsonLen(result))
	return nil, nil
}

func toolCallKey(ctx agent.Context) string {
	return ctx.InvocationID() + "\x00" + ctx.FunctionCallID()
}

func jsonLen(value map[string]any) int {
	raw, err := json.Marshal(value)
	if err != nil {
		return 0
	}
	return len(raw)
}
