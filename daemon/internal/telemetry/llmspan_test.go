package telemetry

import (
	"context"
	"reflect"
	"testing"

	"go.opentelemetry.io/otel/attribute"
	sdktrace "go.opentelemetry.io/otel/sdk/trace"
	"go.opentelemetry.io/otel/sdk/trace/tracetest"
	"google.golang.org/adk/v2/model"
	"google.golang.org/genai"

	"github.com/arloor/tuka/daemon/internal/contracts"
)

func TestLLMSpanEnricherRecordsInvocationPromptDeltas(t *testing.T) {
	recorder := tracetest.NewSpanRecorder()
	provider := sdktrace.NewTracerProvider(sdktrace.WithSpanProcessor(recorder))
	defer func() { _ = provider.Shutdown(context.Background()) }()

	enricher := NewLLMSpanEnricher("https://api.deepseek.com")
	info := RunInfo{
		AppName: "tuke", UserID: "user-a", SessionID: "session-a",
		AgentName: "agent-a", System: "deepseek",
	}
	ctx, invocation := provider.Tracer("test").Start(ContextWithRunInfo(context.Background(), info), "invocation")
	defer invocation.End()
	ctx = withTestInvocation(ctx, "invocation-1", "question")

	initial := &model.LLMRequest{Contents: []*genai.Content{
		genai.NewContentFromText("question", genai.RoleUser),
	}}
	firstRef := enrichTestLLMSpan(t, provider, ctx, enricher, initial)

	withToolResult := &model.LLMRequest{Contents: []*genai.Content{
		genai.NewContentFromText("question", genai.RoleUser),
		{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{
			ID: "call-1", Name: "web_search", Args: map[string]any{"query": "tuke"},
		}}}},
		{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{
			ID: "call-1", Name: "web_search", Response: map[string]any{"result": "found"},
		}}}},
	}}
	secondRef := enrichTestLLMSpan(t, provider, ctx, enricher, withToolResult)

	// An unchanged retry/call has an empty prompt delta but still points at its
	// immediate predecessor.
	thirdRef := enrichTestLLMSpan(t, provider, ctx, enricher, withToolResult)

	// A new invocation for the same session starts a fresh baseline at its own
	// UserContent and never references a span from the preceding trace.
	nextTurn := &model.LLMRequest{Contents: append(append([]*genai.Content{}, withToolResult.Contents...),
		genai.NewContentFromText("first answer", genai.RoleModel),
		genai.NewContentFromText("follow-up", genai.RoleUser),
	)}
	nextCtx, nextInvocation := provider.Tracer("test").Start(ContextWithRunInfo(context.Background(), info), "invocation")
	defer nextInvocation.End()
	nextCtx = withTestInvocation(nextCtx, "invocation-2", "follow-up")
	fourthRef := enrichTestLLMSpan(t, provider, nextCtx, enricher, nextTurn)
	if fourthRef.traceID == thirdRef.traceID {
		t.Fatal("new invocation reused the previous trace ID")
	}

	// Another session must not inherit this session's prompt baseline.
	otherInfo := info
	otherInfo.SessionID = "session-b"
	otherCtx, otherInvocation := provider.Tracer("test").Start(ContextWithRunInfo(context.Background(), otherInfo), "invocation")
	defer otherInvocation.End()
	otherCtx = withTestInvocation(otherCtx, "invocation-other", "other question")
	enrichTestLLMSpan(t, provider, otherCtx, enricher, &model.LLMRequest{Contents: []*genai.Content{
		genai.NewContentFromText("other question", genai.RoleUser),
	}})

	// Context compaction rewrites the prefix, so the current prompt becomes a
	// new full baseline instead of being incorrectly treated as an append.
	compacted := &model.LLMRequest{Contents: []*genai.Content{
		genai.NewContentFromText("compacted summary", genai.RoleUser),
	}}
	compactedCtx, compactedInvocation := provider.Tracer("test").Start(ContextWithRunInfo(context.Background(), info), "invocation")
	defer compactedInvocation.End()
	compactedCtx = withTestInvocation(compactedCtx, "invocation-2", "follow-up")
	enrichTestLLMSpan(t, provider, compactedCtx, enricher, compacted)

	spans := recorder.Ended()
	if len(spans) != 6 {
		t.Fatalf("ended spans = %d, want 6", len(spans))
	}

	first := spanAttributes(spans[0].Attributes())
	assertBoolAttribute(t, first, "gen_ai.prompt.is_delta", false)
	assertIntAttribute(t, first, "gen_ai.prompt.delta_start_index", 0)
	assertStringAttribute(t, first, "gen_ai.prompt.0.content", "question")
	assertMissingAttribute(t, first, "gen_ai.prompt.base_trace_id")
	assertMissingAttribute(t, first, "gen_ai.prompt.base_span_id")

	second := spanAttributes(spans[1].Attributes())
	assertBoolAttribute(t, second, "gen_ai.prompt.is_delta", true)
	assertIntAttribute(t, second, "gen_ai.prompt.delta_start_index", 1)
	assertMissingAttribute(t, second, "gen_ai.prompt.base_trace_id")
	assertStringAttribute(t, second, "gen_ai.prompt.base_span_id", firstRef.spanID)
	assertStringAttribute(t, second, "gen_ai.prompt.0.tool_calls.0.id", "call-1")
	assertStringAttribute(t, second, "gen_ai.prompt.1.content", `{"result":"found"}`)
	assertMissingAttribute(t, second, "gen_ai.prompt.2.content")
	// Response-side critical fields remain present alongside the delta prompt.
	assertIntAttribute(t, second, "gen_ai.usage.total_tokens", 26)
	assertIntAttribute(t, second, "gen_ai.usage.uncached_input_tokens", 13)
	assertIntAttribute(t, second, "gen_ai.usage.cache_write_input_tokens", 8)
	assertMissingAttribute(t, second, "gen_ai.usage.reasoning_tokens")
	assertMissingAttribute(t, second, "gen_ai.usage.cache_read_input_tokens")
	assertIntAttribute(t, second, "gen_ai.response.protocol_anomaly_count", 1)
	assertStringSliceAttribute(t, second, "gen_ai.response.protocol_anomaly_types", []string{"duplicate_function_call_id"})
	assertStringAttribute(t, second, "gen_ai.response.model", "provider-model-version")
	assertStringAttribute(t, second, "gen_ai.response.id", "resp-fixture")
	assertMissingAttribute(t, second, "gen_ai.response.finish_reason")

	third := spanAttributes(spans[2].Attributes())
	assertBoolAttribute(t, third, "gen_ai.prompt.is_delta", true)
	assertIntAttribute(t, third, "gen_ai.prompt.delta_start_index", 3)
	assertMissingAttribute(t, third, "gen_ai.prompt.base_trace_id")
	assertStringAttribute(t, third, "gen_ai.prompt.base_span_id", secondRef.spanID)
	assertMissingAttribute(t, third, "gen_ai.prompt.0.content")
	assertMissingAttribute(t, third, "gen_ai.prompt.0.tool_calls.0.id")

	fourth := spanAttributes(spans[3].Attributes())
	assertBoolAttribute(t, fourth, "gen_ai.prompt.is_delta", false)
	assertIntAttribute(t, fourth, "gen_ai.prompt.delta_start_index", 4)
	assertMissingAttribute(t, fourth, "gen_ai.prompt.base_trace_id")
	assertMissingAttribute(t, fourth, "gen_ai.prompt.base_span_id")
	assertStringAttribute(t, fourth, "gen_ai.prompt.0.content", "follow-up")
	assertMissingAttribute(t, fourth, "gen_ai.prompt.1.content")

	fifth := spanAttributes(spans[4].Attributes())
	assertBoolAttribute(t, fifth, "gen_ai.prompt.is_delta", false)
	assertIntAttribute(t, fifth, "gen_ai.prompt.delta_start_index", 0)
	assertStringAttribute(t, fifth, "gen_ai.prompt.0.content", "other question")
	assertMissingAttribute(t, fifth, "gen_ai.prompt.base_trace_id")
	assertMissingAttribute(t, fifth, "gen_ai.prompt.base_span_id")

	sixth := spanAttributes(spans[5].Attributes())
	assertBoolAttribute(t, sixth, "gen_ai.prompt.is_delta", false)
	assertIntAttribute(t, sixth, "gen_ai.prompt.delta_start_index", 0)
	assertMissingAttribute(t, sixth, "gen_ai.prompt.base_trace_id")
	assertMissingAttribute(t, sixth, "gen_ai.prompt.base_span_id")
	assertStringAttribute(t, sixth, "gen_ai.prompt.0.content", "compacted summary")
}

func TestLLMSpanEnricherSeparatesPromptFamiliesWithinInvocation(t *testing.T) {
	recorder := tracetest.NewSpanRecorder()
	provider := sdktrace.NewTracerProvider(sdktrace.WithSpanProcessor(recorder))
	defer func() { _ = provider.Shutdown(context.Background()) }()

	enricher := NewLLMSpanEnricher("https://api.deepseek.com")
	info := RunInfo{
		AppName: "tuke", UserID: "user-a", SessionID: "session-a",
		AgentName: "agent-a", System: "deepseek",
	}
	mainRequest := &model.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("question", genai.RoleUser)},
		Config: &genai.GenerateContentConfig{
			SystemInstruction: genai.NewContentFromText("main instruction", genai.RoleUser),
		},
	}
	mainCtx, mainInvocation := provider.Tracer("test").Start(ContextWithRunInfo(context.Background(), info), "invocation")
	defer mainInvocation.End()
	mainCtx = withTestInvocation(mainCtx, "invocation-1", "question")
	mainRef := enrichTestLLMSpan(t, provider, mainCtx, enricher, mainRequest)

	// The compaction/title bridge shares the enricher but has a distinct system
	// instruction. It must not replace the main agent's session baseline.
	auxiliaryRequest := &model.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("history payload", genai.RoleUser)},
		Config: &genai.GenerateContentConfig{
			SystemInstruction: genai.NewContentFromText("summarizer instruction", genai.RoleUser),
		},
	}
	enrichTestLLMSpan(t, provider, mainCtx, enricher, auxiliaryRequest)

	nextMainRequest := &model.LLMRequest{
		Contents: []*genai.Content{
			genai.NewContentFromText("question", genai.RoleUser),
			genai.NewContentFromText("answer", genai.RoleModel),
			genai.NewContentFromText("follow-up", genai.RoleUser),
		},
		Config: mainRequest.Config,
	}
	enrichTestLLMSpan(t, provider, mainCtx, enricher, nextMainRequest)

	spans := recorder.Ended()
	if len(spans) != 3 {
		t.Fatalf("ended spans = %d, want 3", len(spans))
	}
	auxiliary := spanAttributes(spans[1].Attributes())
	assertBoolAttribute(t, auxiliary, "gen_ai.prompt.is_delta", false)
	assertMissingAttribute(t, auxiliary, "gen_ai.prompt.base_span_id")

	nextMain := spanAttributes(spans[2].Attributes())
	assertBoolAttribute(t, nextMain, "gen_ai.prompt.is_delta", true)
	assertIntAttribute(t, nextMain, "gen_ai.prompt.delta_start_index", 1)
	assertMissingAttribute(t, nextMain, "gen_ai.prompt.base_trace_id")
	assertStringAttribute(t, nextMain, "gen_ai.prompt.base_span_id", mainRef.spanID)
	assertStringAttribute(t, nextMain, "gen_ai.prompt.0.content", "answer")
	assertStringAttribute(t, nextMain, "gen_ai.prompt.1.content", "follow-up")
}

type testSpanRef struct {
	traceID string
	spanID  string
}

type testInvocationContext struct {
	context.Context
	invocationID string
	userContent  *genai.Content
}

func (c testInvocationContext) InvocationID() string        { return c.invocationID }
func (c testInvocationContext) UserContent() *genai.Content { return c.userContent }

func withTestInvocation(ctx context.Context, invocationID, userMessage string) context.Context {
	return testInvocationContext{
		Context: ctx, invocationID: invocationID,
		userContent: genai.NewContentFromText(userMessage, genai.RoleUser),
	}
}

func TestLLMSpanEnricherStartsNewInvocationAtCurrentUserContent(t *testing.T) {
	recorder := tracetest.NewSpanRecorder()
	provider := sdktrace.NewTracerProvider(sdktrace.WithSpanProcessor(recorder))
	defer func() { _ = provider.Shutdown(context.Background()) }()

	enricher := NewLLMSpanEnricher("https://api.deepseek.com")
	info := RunInfo{
		AppName: "tuke", UserID: "user-a", SessionID: "session-a",
		AgentName: "agent-a", System: "deepseek",
	}
	baseCtx := ContextWithRunInfo(context.Background(), info)
	firstCtx := withTestInvocation(baseCtx, "invocation-1", "first question")
	firstRequest := &model.LLMRequest{Contents: []*genai.Content{
		genai.NewContentFromText("first question", genai.RoleUser),
	}}
	firstRef := enrichTestLLMSpan(t, provider, firstCtx, enricher, firstRequest)

	// Session replay normalized an earlier tool response, so the historical
	// prefix is no longer byte-identical to the preceding LLM request. The new
	// invocation boundary must still prevent the old conversation and tool
	// activity from being reported again.
	secondCtx := withTestInvocation(baseCtx, "invocation-2", "follow-up")
	secondRequest := &model.LLMRequest{Contents: []*genai.Content{
		genai.NewContentFromText("first question", genai.RoleUser),
		{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{
			ID: "call-1", Name: "web_search", Args: map[string]any{"query": "first"},
		}}}},
		{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{
			ID: "call-1", Name: "web_search", Response: map[string]any{"result": "normalized shape"},
		}}}},
		genai.NewContentFromText("first answer", genai.RoleModel),
		genai.NewContentFromText("follow-up", genai.RoleUser),
	}}
	secondRef := enrichTestLLMSpan(t, provider, secondCtx, enricher, secondRequest)

	spans := recorder.Ended()
	if len(spans) != 2 {
		t.Fatalf("ended spans = %d, want 2", len(spans))
	}
	second := spanAttributes(spans[1].Attributes())
	assertBoolAttribute(t, second, "gen_ai.prompt.is_delta", false)
	assertIntAttribute(t, second, "gen_ai.prompt.delta_start_index", 4)
	assertMissingAttribute(t, second, "gen_ai.prompt.base_trace_id")
	assertMissingAttribute(t, second, "gen_ai.prompt.base_span_id")
	assertStringAttribute(t, second, "gen_ai.prompt.0.content", "follow-up")
	assertMissingAttribute(t, second, "gen_ai.prompt.1.content")
	events := spans[1].Events()
	if len(events) != 1 || events[0].Name != "gen_ai.user.message" {
		t.Fatalf("request events = %#v, want one gen_ai.user.message", events)
	}
	assertStringAttribute(t, spanAttributes(events[0].Attributes), "content", "follow-up")
	if secondRef.traceID == firstRef.traceID {
		t.Fatal("new invocation reused the preceding trace ID")
	}
}

func enrichTestLLMSpan(
	t *testing.T,
	provider *sdktrace.TracerProvider,
	ctx context.Context,
	enricher *LLMSpanEnricher,
	request *model.LLMRequest,
) testSpanRef {
	t.Helper()
	requestCtx, span := provider.Tracer("test").Start(ctx, "generate_content test")
	if invocation, ok := ctx.(promptInvocationContext); ok {
		requestCtx = testInvocationContext{
			Context: requestCtx, invocationID: invocation.InvocationID(), userContent: invocation.UserContent(),
		}
	}
	enricher.EnrichLLMRequestSpan(requestCtx, span, request, "deepseek-v4-flash", true)
	enricher.EnrichLLMResponseSpan(span, &model.LLMResponse{
		FinishReason: genai.FinishReasonStop,
		ModelVersion: "provider-model-version",
		CustomMetadata: map[string]any{
			"response_id": "resp-fixture",
			contracts.UsageInputUncachedTokensMetadataKey: float64(13),
			contracts.UsageCacheWriteTokensMetadataKey:    int64(8),
			contracts.ProtocolAnomaliesMetadataKey: map[string]int64{
				"duplicate_function_call_id": 1,
			},
		},
		UsageMetadata: &genai.GenerateContentResponseUsageMetadata{
			PromptTokenCount: 21, CandidatesTokenCount: 5, ThoughtsTokenCount: 2, TotalTokenCount: 26,
		},
	})
	spanContext := span.SpanContext()
	ref := testSpanRef{traceID: spanContext.TraceID().String(), spanID: spanContext.SpanID().String()}
	span.End()
	return ref
}

func spanAttributes(attrs []attribute.KeyValue) map[string]attribute.Value {
	result := make(map[string]attribute.Value, len(attrs))
	for _, attr := range attrs {
		result[string(attr.Key)] = attr.Value
	}
	return result
}

func assertStringAttribute(t *testing.T, attrs map[string]attribute.Value, key, want string) {
	t.Helper()
	value, ok := attrs[key]
	if !ok || value.AsString() != want {
		t.Fatalf("attribute %s = %v, want %q", key, value.AsInterface(), want)
	}
}

func assertBoolAttribute(t *testing.T, attrs map[string]attribute.Value, key string, want bool) {
	t.Helper()
	value, ok := attrs[key]
	if !ok || value.AsBool() != want {
		t.Fatalf("attribute %s = %v, want %t", key, value.AsInterface(), want)
	}
}

func assertIntAttribute(t *testing.T, attrs map[string]attribute.Value, key string, want int64) {
	t.Helper()
	value, ok := attrs[key]
	if !ok || value.AsInt64() != want {
		t.Fatalf("attribute %s = %v, want %d", key, value.AsInterface(), want)
	}
}

func assertStringSliceAttribute(t *testing.T, attrs map[string]attribute.Value, key string, want []string) {
	t.Helper()
	value, ok := attrs[key]
	if !ok || !reflect.DeepEqual(value.AsStringSlice(), want) {
		t.Fatalf("attribute %s = %v, want %v", key, value.AsInterface(), want)
	}
}

func assertMissingAttribute(t *testing.T, attrs map[string]attribute.Value, key string) {
	t.Helper()
	if value, ok := attrs[key]; ok {
		t.Fatalf("attribute %s = %v, want missing", key, value.AsInterface())
	}
}
