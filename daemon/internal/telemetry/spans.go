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
			attribute.Int64("gen_ai.usage.total_tokens", 0),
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

// RunSpans wraps one agent run with the invocation (workflow) root span
// that veadk/ADK-python emit but adk-go does not (adk-go creates the
// invoke_agent / generate_content / execute_tool spans itself). Methods
// are nil-safe: with telemetry disabled the zero value is a no-op.
type RunSpans struct {
	invocation trace.Span
}

// StartRunSpans opens the invocation root span and records the user input
// on it (gen_ai.input plus gen_ai.user.message events, as in veadk).
func StartRunSpans(ctx context.Context, info RunInfo, userInput string) (context.Context, *RunSpans) {
	tracer := otel.Tracer("tuke")
	ctx, invocation := tracer.Start(ctx, "invocation")
	if traceContent() && userInput != "" {
		content := genai.NewContentFromText(userInput, genai.RoleUser)
		if raw, err := json.Marshal(content); err == nil {
			invocation.SetAttributes(attribute.String("gen_ai.input", string(raw)))
		}
		invocation.AddEvent("gen_ai.user.message", trace.WithAttributes(
			attribute.String("agent_name", info.AgentName),
			attribute.String("app_name", info.AppName),
			attribute.String("user_id", info.UserID),
			attribute.String("session_id", info.SessionID),
		))
		invocation.AddEvent("gen_ai.user.message", trace.WithAttributes(
			attribute.String("parts.0.type", "text"),
			attribute.String("parts.0.content", userInput),
		))
	}
	return ctx, &RunSpans{invocation: invocation}
}

// End records the run outcome and closes the span. totalTokens is the
// accumulated model usage of the whole run; output is the final assistant
// text; runErr is the terminal run error, if any.
func (r *RunSpans) End(totalTokens int64, output string, runErr error) {
	if r == nil || r.invocation == nil {
		return
	}
	if totalTokens > 0 {
		r.invocation.SetAttributes(attribute.Int64("gen_ai.usage.total_tokens", totalTokens))
	}
	if traceContent() && output != "" {
		payload, err := json.Marshal(map[string]any{
			"messages": []any{map[string]any{
				"role":  "model",
				"parts": []any{map[string]any{"type": "text", "content": output}},
			}},
		})
		if err == nil {
			r.invocation.SetAttributes(attribute.String("gen_ai.output", string(payload)))
		}
		r.invocation.AddEvent("gen_ai.choice", trace.WithAttributes(
			attribute.String("message.parts.0.type", "text"),
			attribute.String("message.parts.0.text", output),
		))
	}
	if runErr != nil {
		r.invocation.RecordError(runErr)
	}
	r.invocation.End()
}
