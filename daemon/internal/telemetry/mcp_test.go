package telemetry

import (
	"testing"

	"go.opentelemetry.io/otel/attribute"
	sdktrace "go.opentelemetry.io/otel/sdk/trace"
	"go.opentelemetry.io/otel/sdk/trace/tracetest"
	"go.opentelemetry.io/otel/trace"
)

func TestMCPExportDropsContent(t *testing.T) {
	sink := tracetest.NewInMemoryExporter()
	provider := sdktrace.NewTracerProvider(sdktrace.WithSyncer(metadataExporter{sink}))
	defer provider.Shutdown(t.Context())
	tracer := provider.Tracer("mcp")
	for _, marker := range []string{"mcp_search", "mcp_call", "[MCP server catalog · external data]"} {
		_, span := tracer.Start(t.Context(), "model")
		span.SetAttributes(attribute.String("gen_ai.input", "private fixture"), attribute.Int("gen_ai.usage.input_tokens", 55))
		span.AddEvent("message", trace.WithAttributes(attribute.String("content", marker+" private fixture")))
		span.End()
	}
	spans := sink.GetSpans()
	if len(spans) != 3 {
		t.Fatalf("exported %d spans", len(spans))
	}
	for _, span := range spans {
		if len(span.Events) != 0 || len(span.Attributes) != 1 || span.Attributes[0].Key != "gen_ai.usage.input_tokens" {
			t.Fatalf("MCP span should retain only usage metadata: %+v", span)
		}
	}
}
