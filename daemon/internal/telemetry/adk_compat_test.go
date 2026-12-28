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
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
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
	sessions := session.InMemoryService()
	r, err := runner.New(runner.Config{
		AppName: "compat", Agent: a, SessionService: sessions, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	info := RunInfo{AppName: "compat", AgentName: "compat_agent", UserID: "user", SessionID: "chat", System: "fixture"}
	ctx, spans := StartRunSpans(ContextWithRunInfo(context.Background(), info), info, "question")
	var total int64
	for _, input := range []string{"question", "steer-input-canary"} {
		for e, err := range r.Run(ctx, "user", "chat", genai.NewContentFromText(input, genai.RoleUser), agent.RunConfig{StreamingMode: agent.StreamingModeSSE, MaxLLMCalls: -1}) {
			if err != nil {
				t.Fatal(err)
			}
			if e != nil && !e.Partial && e.UsageMetadata != nil {
				total += int64(e.UsageMetadata.TotalTokenCount)
			}
		}
	}
	spans.End(total, "answer", nil)
	saved, err := sessions.Get(ctx, &session.GetRequest{AppName: "compat", UserID: "user", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	var calls, results int
	for ev := range saved.Session.Events().All() {
		if ev.Partial {
			t.Fatal("partial persisted")
		}
		for range ev.FunctionCalls() {
			calls++
		}
		for range ev.FunctionResponses() {
			results++
		}
	}
	if fixture.calls != 3 || calls != 1 || results != 1 || total != 39 {
		t.Fatalf("model calls=%d tool calls=%d results=%d usage=%d", fixture.calls, calls, results, total)
	}
}

type adkTelemetryModel struct {
	calls    int
	enricher *LLMSpanEnricher
}

func (*adkTelemetryModel) Capabilities() model.Capabilities { return model.Capabilities{} }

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
			if !yield(&model.LLMResponse{Content: final.Content, Partial: true}, nil) {
				return
			}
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
	var turn *tracev1.Span
	roots, agents := map[string]*tracev1.Span{}, map[string]*tracev1.Span{}
	var llmSpans, toolSpans []*tracev1.Span
	for _, resource := range resources {
		for _, scope := range resource.ScopeSpans {
			for _, span := range scope.Spans {
				switch {
				case strings.HasPrefix(span.Name, "invoke_workflow"):
					t.Fatalf("ADK introduced a second workflow span: %s", span.Name)
				case span.Name == "tuka.turn":
					if turn != nil || scope.Scope.GetName() != "tuka" {
						t.Fatal("unexpected turn scope/count")
					}
					turn = span
				case span.Name == "invocation":
					if roots[string(span.SpanId)] != nil || scope.Scope.GetName() == "tuka" {
						t.Fatal("duplicate or application-owned invocation")
					}
					roots[string(span.SpanId)] = span
				case strings.HasPrefix(span.Name, "invoke_agent"):
					agents[string(span.SpanId)] = span
				case strings.HasPrefix(span.Name, "generate_content") && span.Name != "generate_content fixture":
					llmSpans = append(llmSpans, span)
				case strings.HasPrefix(span.Name, "execute_tool"):
					toolSpans = append(toolSpans, span)
				}
			}
		}
	}
	if turn == nil || len(roots) != 2 || len(agents) != 2 || len(llmSpans) != 3 || len(toolSpans) != 1 {
		t.Fatalf("turn=%v invocations=%d agents=%d model=%d tools=%d", turn != nil, len(roots), len(agents), len(llmSpans), len(toolSpans))
	}
	var tokens int64
	for _, attr := range turn.Attributes {
		if attr.Key == "gen_ai.span.kind" {
			t.Fatal("turn must not be a workflow")
		}
		if attr.Key == "gen_ai.usage.total_tokens" {
			tokens = attr.Value.GetIntValue()
		}
	}
	if tokens != 39 {
		t.Fatalf("turn usage: %d", tokens)
	}
	for _, a := range agents {
		root := roots[string(a.ParentSpanId)]
		if root == nil || !bytes.Equal(root.ParentSpanId, turn.SpanId) {
			t.Fatal("expected tuka.turn → ADK invocation → agent")
		}
		delete(roots, string(a.ParentSpanId))
	}
	var hasCompletion bool
	for _, span := range llmSpans {
		if agents[string(span.ParentSpanId)] == nil {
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
	if hasCompletion != traceContent() {
		t.Fatal("streaming completion was lost from the exported model span")
	}
}
