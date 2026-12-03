package telemetry

import (
	"context"
	"testing"

	sdktrace "go.opentelemetry.io/otel/sdk/trace"
	"go.opentelemetry.io/otel/sdk/trace/tracetest"
)

func TestSpanKindProcessorUsesCanonicalRunIdentityAttributesOnly(t *testing.T) {
	recorder := tracetest.NewSpanRecorder()
	provider := sdktrace.NewTracerProvider(
		sdktrace.WithSpanProcessor(newSpanKindProcessor()),
		sdktrace.WithSpanProcessor(recorder),
	)
	defer func() { _ = provider.Shutdown(context.Background()) }()

	ctx := ContextWithRunInfo(context.Background(), RunInfo{
		AppName: "tuke", AgentName: "agent-a", UserID: "user-a",
		SessionID: "session-a", System: "deepseek",
	})
	_, span := provider.Tracer("test").Start(ctx, "generate_content test")
	span.End()

	spans := recorder.Ended()
	if len(spans) != 1 {
		t.Fatalf("ended spans = %d, want 1", len(spans))
	}
	attrs := spanAttributes(spans[0].Attributes())
	assertStringAttribute(t, attrs, "gen_ai.app.name", "tuke")
	assertStringAttribute(t, attrs, "gen_ai.agent.name", "agent-a")
	assertStringAttribute(t, attrs, "gen_ai.user.id", "user-a")
	assertStringAttribute(t, attrs, "gen_ai.session.id", "session-a")
	for _, alias := range []string{
		"app_name", "app.name", "agent_name", "agent.name", "user.id", "session.id",
	} {
		assertMissingAttribute(t, attrs, alias)
	}
}

func TestSpanKindProcessorClassifiesCompactEventsAsLLM(t *testing.T) {
	recorder := tracetest.NewSpanRecorder()
	provider := sdktrace.NewTracerProvider(
		sdktrace.WithSpanProcessor(newSpanKindProcessor()),
		sdktrace.WithSpanProcessor(recorder),
	)
	defer func() { _ = provider.Shutdown(context.Background()) }()

	_, span := provider.Tracer("test").Start(context.Background(), "compact_events token_threshold")
	span.End()

	spans := recorder.Ended()
	if len(spans) != 1 {
		t.Fatalf("ended spans = %d, want 1", len(spans))
	}
	attrs := spanAttributes(spans[0].Attributes())
	assertStringAttribute(t, attrs, "gen_ai.span.kind", "llm")
}
