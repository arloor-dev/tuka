package telemetry

import (
	"bytes"
	"context"
	"iter"
	"strings"
	"testing"

	"go.opentelemetry.io/otel/trace"
	tracev1 "go.opentelemetry.io/proto/otlp/trace/v1"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/genai"
)

// Exercise ADK's actual streaming/tool loop and exported spans, not just a
// manually named span: upgrades must keep the APMPlus hierarchy and payloads.
func runADKTelemetryFixture(t *testing.T, tele *Telemetry) {
	t.Helper()
	fixture := &adkTelemetryModel{enricher: NewLLMSpanEnricher("https://fixture.invalid")}
	echo, err := functiontool.New(functiontool.Config{
		Name: "compat_echo", Description: "Return a fixture result.",
	}, func(agent.Context, struct{}) (map[string]any, error) {
		return map[string]any{"result": "echo"}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	tracker := NewToolTracker(tele.Metrics)
	a, err := llmagent.New(llmagent.Config{
		Name: "compat_agent", Model: fixture, Tools: []tool.Tool{echo},
		BeforeToolCallbacks: []llmagent.BeforeToolCallback{tracker.BeforeTool},
		AfterToolCallbacks:  []llmagent.AfterToolCallback{tracker.AfterTool},
	})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{
		AppName: "compat", Agent: a, SessionService: session.InMemoryService(), AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	info := RunInfo{AppName: "compat", AgentName: "compat_agent", UserID: "user", SessionID: "chat", System: "fixture"}
	ctx, spans := StartRunSpans(ContextWithRunInfo(context.Background(), info), info, "question")
	defer spans.End(13, "answer", nil)
	for _, err := range r.Run(ctx, "user", "chat", genai.NewContentFromText("question", genai.RoleUser),
		agent.RunConfig{StreamingMode: agent.StreamingModeSSE, MaxLLMCalls: -1}) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if fixture.calls != 2 {
		t.Fatalf("model calls = %d, want tool call and final answer", fixture.calls)
	}
}

type adkTelemetryModel struct {
	calls    int
	enricher *LLMSpanEnricher
}

func (*adkTelemetryModel) Name() string { return "compat_model" }

func (m *adkTelemetryModel) GenerateContent(ctx context.Context, req *model.LLMRequest, stream bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.calls++
		span := trace.SpanFromContext(ctx)
		m.enricher.EnrichLLMRequestSpan(ctx, span, req, m.Name(), stream)
		final := &model.LLMResponse{
			Content:      genai.NewContentFromText("answer", genai.RoleModel),
			TurnComplete: true,
			UsageMetadata: &genai.GenerateContentResponseUsageMetadata{
				PromptTokenCount: 9, CandidatesTokenCount: 4, TotalTokenCount: 13,
			},
		}
		if m.calls == 1 {
			final.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
				FunctionCall: &genai.FunctionCall{ID: "echo-1", Name: "compat_echo", Args: map[string]any{}},
			}}}
			final.TurnComplete = false
		} else if !yield(&model.LLMResponse{
			Content: genai.NewContentFromText("answer", genai.RoleModel), Partial: true,
		}, nil) {
			return
		}
		m.enricher.EnrichLLMResponseSpan(span, final)
		yield(final, nil)
	}
}

func assertADKTelemetryCompatibility(t *testing.T, resources []*tracev1.ResourceSpans) {
	t.Helper()
	var root, agentSpan *tracev1.Span
	var llmSpans, toolSpans []*tracev1.Span
	for _, resource := range resources {
		for _, scope := range resource.ScopeSpans {
			for _, span := range scope.Spans {
				switch {
				case strings.HasPrefix(span.Name, "invoke_workflow"):
					t.Fatalf("ADK introduced a second workflow span: %s", span.Name)
				case span.Name == "invocation":
					root = span
				case strings.HasPrefix(span.Name, "invoke_agent"):
					agentSpan = span
				case strings.HasPrefix(span.Name, "generate_content") && span.Name != "generate_content fixture":
					llmSpans = append(llmSpans, span)
				case strings.HasPrefix(span.Name, "execute_tool"):
					toolSpans = append(toolSpans, span)
				}
			}
		}
	}
	if root == nil || agentSpan == nil || len(llmSpans) != 2 || len(toolSpans) != 1 {
		t.Fatalf("unexpected ADK spans: root=%v agent=%v llm=%d tool=%d", root != nil, agentSpan != nil, len(llmSpans), len(toolSpans))
	}
	if !bytes.Equal(agentSpan.ParentSpanId, root.SpanId) {
		t.Fatal("ADK agent is not directly parented by Tuke's invocation")
	}
	var hasCompletion bool
	for _, span := range llmSpans {
		if !bytes.Equal(span.ParentSpanId, agentSpan.SpanId) {
			t.Fatal("ADK model span is not parented by the agent")
		}
		attrs := map[string]string{}
		for _, attr := range span.Attributes {
			attrs[attr.Key] = attr.Value.GetStringValue()
		}
		if attrs["gen_ai.span.kind"] != "llm" || attrs["gen_ai.user.id"] != "user" {
			t.Fatalf("APMPlus identity/classification missing: %v", attrs)
		}
		hasCompletion = hasCompletion || attrs["gen_ai.completion.0.content"] == "answer"
	}
	if !hasCompletion {
		t.Fatal("streaming completion was lost from the exported model span")
	}
}
