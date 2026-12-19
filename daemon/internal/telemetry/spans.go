package telemetry

import (
	"context"
	"encoding/json"
	"os"
	"strings"
	"sync"

	"go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/attribute"
	sdktrace "go.opentelemetry.io/otel/sdk/trace"
	"go.opentelemetry.io/otel/trace"
	"google.golang.org/genai"
)

// envTraceContent gates prompt/completion content capture, identical to
// veadk's OpenTelemetryConfig.trace_content.
const envTraceContent = "OBSERVABILITY_OPENTELEMETRY_TRACE_CONTENT"

var traceContent = sync.OnceValue(func() bool {
	return strings.ToLower(strings.TrimSpace(os.Getenv(envTraceContent))) != "false"
})

// RunInfo carries the identity attributes APMPlus requires on gen_ai
// spans (veadk's common attributes). It is stored on the run context so the
// span processor can annotate every span of the run.
type RunInfo struct {
	AppName   string
	AgentName string
	UserID    string
	SessionID string
	// System is the model provider, e.g. "deepseek" (gen_ai.system).
	System string
}

type runInfoKey struct{}

// ContextWithRunInfo attaches run identity to ctx.
func ContextWithRunInfo(ctx context.Context, info RunInfo) context.Context {
	return context.WithValue(ctx, runInfoKey{}, info)
}

func runInfoFromContext(ctx context.Context) (RunInfo, bool) {
	info, ok := ctx.Value(runInfoKey{}).(RunInfo)
	return info, ok
}

// spanKindProcessor mirrors veadk's _InMemorySpanProcessor.on_start: it
// classifies ADK spans for APMPlus by span name prefix and stamps the
// common identity attributes carried on the context.
type spanKindProcessor struct{}

func newSpanKindProcessor() sdktrace.SpanProcessor { return spanKindProcessor{} }

func (spanKindProcessor) OnStart(ctx context.Context, span sdktrace.ReadWriteSpan) {
	name := span.Name()
	switch {
	case strings.HasPrefix(name, "invocation"):
		span.SetAttributes(
			attribute.String("gen_ai.operation.name", "chain"),
			attribute.String("gen_ai.span.kind", "workflow"),
		)
	case strings.HasPrefix(name, "invoke_agent"), strings.HasPrefix(name, "agent_run"):
		span.SetAttributes(
			attribute.String("gen_ai.operation.name", "agent"),
			attribute.String("gen_ai.span.kind", "agent"),
		)
	case strings.HasPrefix(name, "generate_content"):
		// Remaining LLM attributes are set by the model bridge, which owns
		// the request and response payloads.
		span.SetAttributes(attribute.String("gen_ai.span.kind", "llm"))
	case strings.HasPrefix(name, "compact_events"):
		// ADK names compaction spans "compact_events <trigger>".
		span.SetAttributes(attribute.String("gen_ai.span.kind", "llm"))
	case strings.HasPrefix(name, "execute_tool") && !strings.Contains(name, "(merged)"):
		span.SetAttributes(attribute.String("gen_ai.span.kind", "tool"))
	}
	info, ok := runInfoFromContext(ctx)
	if !ok {
		return
	}
	attrs := make([]attribute.KeyValue, 0, 12)
	add := func(key, value string) {
		if value != "" {
			attrs = append(attrs, attribute.String(key, value))
		}
	}
	add("gen_ai.app.name", info.AppName)
	add("gen_ai.user.id", info.UserID)
	add("gen_ai.session.id", info.SessionID)
	add("gen_ai.agent.name", info.AgentName)
	add("gen_ai.system", info.System)
	span.SetAttributes(attrs...)
}

func (spanKindProcessor) OnEnd(sdktrace.ReadOnlySpan)      {}
func (spanKindProcessor) Shutdown(context.Context) error   { return nil }
func (spanKindProcessor) ForceFlush(context.Context) error { return nil }

// RunSpans aggregates one user turn, including any subsequent steer runs.
// ADK owns the invocation workflow span for each Runner.Run.
type RunSpans struct {
	turn trace.Span
}

// StartRunSpans opens the turn root span and records the user input
// on it (gen_ai.input plus gen_ai.user.message events, as in veadk).
func StartRunSpans(ctx context.Context, info RunInfo, userInput string) (context.Context, *RunSpans) {
	tracer := otel.Tracer("tuka")
	ctx, turn := tracer.Start(ctx, "tuka.turn")
	if traceContent() && userInput != "" {
		content := genai.NewContentFromText(userInput, genai.RoleUser)
		if raw, err := json.Marshal(content); err == nil {
			turn.SetAttributes(attribute.String("gen_ai.input", string(raw)))
		}
		turn.AddEvent("gen_ai.user.message", trace.WithAttributes(
			attribute.String("agent_name", info.AgentName),
			attribute.String("app_name", info.AppName),
			attribute.String("user_id", info.UserID),
			attribute.String("session_id", info.SessionID),
		))
		turn.AddEvent("gen_ai.user.message", trace.WithAttributes(
			attribute.String("parts.0.type", "text"),
			attribute.String("parts.0.content", userInput),
		))
	}
	return ctx, &RunSpans{turn: turn}
}

// End records the run outcome and closes the span. totalTokens is the
// accumulated model usage of the whole run; output is the final assistant
// text; runErr is the terminal run error, if any.
func (r *RunSpans) End(totalTokens int64, output string, runErr error) {
	if r == nil || r.turn == nil {
		return
	}
	if totalTokens > 0 {
		r.turn.SetAttributes(attribute.Int64("gen_ai.usage.total_tokens", totalTokens))
	}
	if traceContent() && output != "" {
		payload, err := json.Marshal(map[string]any{
			"messages": []any{map[string]any{
				"role":  "model",
				"parts": []any{map[string]any{"type": "text", "content": output}},
			}},
		})
		if err == nil {
			r.turn.SetAttributes(attribute.String("gen_ai.output", string(payload)))
		}
		r.turn.AddEvent("gen_ai.choice", trace.WithAttributes(
			attribute.String("message.parts.0.type", "text"),
			attribute.String("message.parts.0.text", output),
		))
	}
	if runErr != nil {
		r.turn.RecordError(runErr)
	}
	r.turn.End()
}

// ADK has its own capture setting and records exceptions independently.
// Enforce the local no-content policy at the last boundary before OTLP,
// retaining usage, routing and status but no arbitrary strings or stack traces.
type metadataExporter struct{ sdktrace.SpanExporter }
type metadataSpan struct{ sdktrace.ReadOnlySpan }

func (e metadataExporter) ExportSpans(ctx context.Context, spans []sdktrace.ReadOnlySpan) error {
	safe := make([]sdktrace.ReadOnlySpan, len(spans))
	for i, s := range spans {
		safe[i] = s
		if !traceContent() || containsMCP(s) {
			safe[i] = metadataSpan{s}
		}
	}
	return e.SpanExporter.ExportSpans(ctx, safe)
}
func (s metadataSpan) Events() []sdktrace.Event { return nil }
func (s metadataSpan) Status() sdktrace.Status {
	return sdktrace.Status{Code: s.ReadOnlySpan.Status().Code}
}
func (s metadataSpan) Attributes() []attribute.KeyValue {
	var attrs []attribute.KeyValue
	for _, a := range s.ReadOnlySpan.Attributes() {
		switch a.Key {
		case "gen_ai.operation.name", "gen_ai.span.kind", "gen_ai.app.name",
			"gen_ai.user.id", "gen_ai.session.id", "gen_ai.agent.name",
			"gen_ai.system", "gen_ai.provider.name", "gen_ai.request.model",
			"gen_ai.response.model", "gen_ai.request.type", "gen_ai.tool.name",
			"gen_ai.prompt.base_span_id", "server.address", "error.type":
		default:
			if a.Value.Type() == attribute.STRING || a.Value.Type() == attribute.STRINGSLICE {
				continue
			}
		}
		attrs = append(attrs, a)
	}
	return attrs
}

// ADK and provider spans can include serialized tool calls in message events.
func containsMCP(s sdktrace.ReadOnlySpan) bool {
	matches := func(v string) bool {
		return strings.Contains(v, "mcp_call") || strings.Contains(v, "mcp_search") || strings.Contains(v, "[MCP server catalog")
	}
	check := func(attrs []attribute.KeyValue) bool {
		for _, a := range attrs {
			if matches(a.Value.Emit()) {
				return true
			}
		}
		return false
	}
	if matches(s.Name()) || check(s.Attributes()) {
		return true
	}
	for _, event := range s.Events() {
		if matches(event.Name) || check(event.Attributes) {
			return true
		}
	}
	return false
}
