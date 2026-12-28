package adkbridge

import (
	"context"
	"encoding/json"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	adkagent "google.golang.org/adk/v2/agent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
)

type recordingBackend struct {
	events   []tukamodel.StreamEvent
	request  tukamodel.Request
	requests []tukamodel.Request
}

func (b *recordingBackend) ID() string                  { return "fixture" }
func (b *recordingBackend) Kind() tukamodel.BackendKind { return tukamodel.BackendLLM }
func (b *recordingBackend) DiscoverModels(context.Context) ([]tukamodel.ModelDescriptor, error) {
	return []tukamodel.ModelDescriptor{{ID: "fixture-model"}}, nil
}
func (b *recordingBackend) Capabilities(context.Context, string) (tukamodel.Capabilities, error) {
	return tukamodel.Capabilities{}, nil
}
func (b *recordingBackend) Stream(_ context.Context, request tukamodel.Request) (tukamodel.EventStream, error) {
	b.request = request
	b.requests = append(b.requests, request)
	return func(yield func(tukamodel.StreamEvent, error) bool) {
		for _, event := range b.events {
			if !yield(event, nil) {
				return
			}
		}
	}, nil
}

func TestBridgeEmitsPartialAndCanonicalFinal(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-1"},
		{Type: tukamodel.EventThinkingStart, RawType: "reasoning_content"},
		{Type: tukamodel.EventThinkingDelta, Delta: "private reasoning", RawType: "reasoning_content.delta"},
		{Type: tukamodel.EventThinkingEnd},
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "final answer"},
		{Type: tukamodel.EventTextEnd},
		{Type: tukamodel.EventUsage, Usage: &contracts.TokenUsage{
			InputTokens: 9, InputUncachedTokens: 6, OutputTokens: 4, ReasoningTokens: 2,
			CacheReadTokens: 3, CacheWriteTokens: 5, TotalTokens: 13,
		}},
		{Type: tukamodel.EventProtocolAnomaly, Anomaly: &tukamodel.ProtocolAnomaly{Code: tukamodel.ProtocolAnomalyDuplicateFunctionCallID}},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}, Citations: []tukamodel.Citation{{
			StartIndex: 6, EndIndex: 12, Title: "Example", URL: "https://example.com/source",
		}}},
	}}
	bridge := &Bridge{
		Backend: backend, DefaultModel: "fixture-model",
		Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingHigh},
	}

	var partialThought, partialText string
	var final *adkmodel.LLMResponse
	for response, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("hello", genai.RoleUser)},
	}, true) {
		if err != nil {
			t.Fatal(err)
		}
		if response.Partial {
			for _, part := range response.Content.Parts {
				if part.Thought {
					partialThought += part.Text
				} else {
					partialText += part.Text
				}
			}
			continue
		}
		final = response
	}

	if partialThought != "private reasoning" || partialText != "final answer" {
		t.Fatalf("partial thought=%q text=%q", partialThought, partialText)
	}
	if final == nil || !final.TurnComplete || final.Partial || len(final.Content.Parts) != 2 {
		t.Fatalf("final=%#v", final)
	}
	if !final.Content.Parts[0].Thought || final.Content.Parts[0].Text != "private reasoning" ||
		final.Content.Parts[1].Thought || final.Content.Parts[1].Text != "final answer" {
		t.Fatalf("canonical parts=%#v", final.Content.Parts)
	}
	if final.UsageMetadata.TotalTokenCount != 13 || final.UsageMetadata.ThoughtsTokenCount != 2 ||
		final.CustomMetadata["response_id"] != "resp-1" ||
		final.CustomMetadata[contracts.UsageInputUncachedTokensMetadataKey] != int64(6) ||
		final.CustomMetadata[contracts.UsageCacheWriteTokensMetadataKey] != int64(5) {
		t.Fatalf("metadata=%#v usage=%#v", final.CustomMetadata, final.UsageMetadata)
	}
	if final.CitationMetadata == nil || len(final.CitationMetadata.Citations) != 1 ||
		final.CitationMetadata.Citations[0].StartIndex != 6 || final.CitationMetadata.Citations[0].EndIndex != 12 ||
		final.CitationMetadata.Citations[0].Title != "Example" ||
		final.CitationMetadata.Citations[0].URI != "https://example.com/source" {
		t.Fatalf("citation metadata=%#v", final.CitationMetadata)
	}
	anomalies, ok := final.CustomMetadata[contracts.ProtocolAnomaliesMetadataKey].(map[string]int64)
	if !ok || anomalies[tukamodel.ProtocolAnomalyDuplicateFunctionCallID] != 1 {
		t.Fatalf("protocol anomalies=%#v", final.CustomMetadata[contracts.ProtocolAnomaliesMetadataKey])
	}
	if backend.request.Model != "fixture-model" || backend.request.Thinking.Level != tukamodel.ThinkingHigh {
		t.Fatalf("canonical request=%#v", backend.request)
	}
}

func TestBridgeRetractsFailedAttemptBeforeRetry(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-failed"},
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "discarded draft"},
		{Type: tukamodel.EventResponseReset, Attempt: 1},
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-success"},
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "canonical answer"},
		{Type: tukamodel.EventTextEnd},
		{Type: tukamodel.EventResponseDone, ResponseID: "resp-success", Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	bridge := &Bridge{Backend: backend, DefaultModel: "fixture-model"}

	var responses []*adkmodel.LLMResponse
	for response, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{}, true) {
		if err != nil {
			t.Fatal(err)
		}
		responses = append(responses, response)
	}
	if len(responses) != 4 || responses[0].Content.Parts[0].Text != "discarded draft" ||
		responses[1].CustomMetadata[contracts.StreamResetMetadataKey] != true ||
		responses[1].CustomMetadata[contracts.ResponseIDMetadataKey] != "resp-failed" ||
		len(responses[1].Content.Parts) != 0 || responses[2].Content.Parts[0].Text != "canonical answer" {
		t.Fatalf("responses=%#v", responses)
	}
	final := responses[3]
	if final.Partial || final.Content.Parts[0].Text != "canonical answer" ||
		final.CustomMetadata[contracts.ResponseIDMetadataKey] != "resp-failed" {
		t.Fatalf("final=%#v", final)
	}
}

func TestBridgeProjectsHostedToolStatusAsTransientPartial(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-search", Model: "gpt-test"},
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: ""},
		{Type: tukamodel.EventHostedToolStatus, HostedTool: &tukamodel.HostedToolStatus{
			Name: "web_search", CallID: "ws-1", Status: "searching",
		}},
		{Type: tukamodel.EventTextDelta, Delta: "answer"},
		{Type: tukamodel.EventTextEnd},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	bridge := &Bridge{Backend: backend, DefaultModel: "gpt-test"}

	var responses []*adkmodel.LLMResponse
	for response, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{}, true) {
		if err != nil {
			t.Fatal(err)
		}
		responses = append(responses, response)
	}
	if len(responses) != 3 {
		t.Fatalf("responses = %#v", responses)
	}
	status, ok := responses[0].CustomMetadata[contracts.HostedToolStatusMetadataKey].(map[string]any)
	if !ok || !responses[0].Partial || len(responses[0].Content.Parts) != 0 ||
		status["name"] != "web_search" || status["call_id"] != "ws-1" || status["status"] != "searching" {
		t.Fatalf("hosted tool response = %#v", responses[0])
	}
	if responses[2].Partial || len(responses[2].Content.Parts) != 1 || responses[2].Content.Parts[0].Text != "answer" {
		t.Fatalf("final response = %#v", responses[2])
	}
	stored, ok := responses[2].CustomMetadata[contracts.HostedToolStatusesMetadataKey].([]map[string]any)
	if !ok || len(stored) != 1 || stored[0]["call_id"] != "ws-1" || stored[0]["part_index"] != 0 {
		t.Fatalf("stored hosted tool statuses = %#v", responses[2].CustomMetadata[contracts.HostedToolStatusesMetadataKey])
	}
}

func TestBridgePreservesOpenTextAcrossHostedToolStatuses(t *testing.T) {
	const first = "See [the "
	const second = "source](https://example.com/source).\n\n```go\nfmt."
	const third = "Println(42)\n```\n"
	const citationEnd = int64(len("See [the source](https://example.com/source)"))
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-grounded"},
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: first},
		{Type: tukamodel.EventHostedToolStatus, HostedTool: &tukamodel.HostedToolStatus{
			Name: "web_search", CallID: "ws-link", Status: "completed",
		}},
		{Type: tukamodel.EventTextDelta, Delta: second},
		{Type: tukamodel.EventHostedToolStatus, HostedTool: &tukamodel.HostedToolStatus{
			Name: "web_search", CallID: "ws-code", Status: "completed",
		}},
		{Type: tukamodel.EventTextDelta, Delta: third},
		{Type: tukamodel.EventTextEnd},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}, Citations: []tukamodel.Citation{{
			StartIndex: 0, EndIndex: citationEnd, URL: "https://example.com/source",
		}}},
	}}
	bridge := &Bridge{Backend: backend, DefaultModel: "fixture-model"}
	var final *adkmodel.LLMResponse
	for response, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{}, true) {
		if err != nil {
			t.Fatal(err)
		}
		if !response.Partial {
			final = response
		}
	}
	if final == nil || len(final.Content.Parts) != 1 || final.Content.Parts[0].Text != first+second+third {
		t.Fatalf("final response = %#v", final)
	}
	if final.CitationMetadata == nil || len(final.CitationMetadata.Citations) != 1 ||
		final.CitationMetadata.Citations[0].StartIndex != 0 || final.CitationMetadata.Citations[0].EndIndex != int32(citationEnd) {
		t.Fatalf("citation metadata = %#v", final.CitationMetadata)
	}
	stored, ok := final.CustomMetadata[contracts.HostedToolStatusesMetadataKey].([]map[string]any)
	if !ok || len(stored) != 2 ||
		stored[0]["call_id"] != "ws-link" || stored[0]["part_index"] != 0 ||
		stored[1]["call_id"] != "ws-code" || stored[1]["part_index"] != 0 {
		t.Fatalf("stored hosted tool statuses = %#v", stored)
	}
}

func TestBridgePersistsOrderedHostedToolStatusesRelativeToProse(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-interleaved", Model: "gpt-test"},
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "先联网查询。"},
		{Type: tukamodel.EventTextEnd},
		{Type: tukamodel.EventHostedToolStatus, HostedTool: &tukamodel.HostedToolStatus{
			Name: "web_search", CallID: "ws-mid", Status: "searching",
		}},
		{Type: tukamodel.EventHostedToolStatus, HostedTool: &tukamodel.HostedToolStatus{
			Name: "web_search", CallID: "ws-mid", Status: "completed",
		}},
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "结果如下。"},
		{Type: tukamodel.EventTextEnd},
		{Type: tukamodel.EventHostedToolStatus, HostedTool: &tukamodel.HostedToolStatus{
			Name: "web_search", CallID: "ws-tail", Status: "completed",
		}},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	bridge := &Bridge{Backend: backend, DefaultModel: "gpt-test"}

	var final *adkmodel.LLMResponse
	for response, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{}, true) {
		if err != nil {
			t.Fatal(err)
		}
		if !response.Partial {
			final = response
		}
	}
	if final == nil || len(final.Content.Parts) != 2 ||
		final.Content.Parts[0].Text != "先联网查询。" ||
		final.Content.Parts[1].Text != "结果如下。" {
		t.Fatalf("final parts = %#v", final)
	}
	stored, ok := final.CustomMetadata[contracts.HostedToolStatusesMetadataKey].([]map[string]any)
	if !ok || len(stored) != 2 ||
		stored[0]["call_id"] != "ws-mid" || stored[0]["status"] != "completed" || stored[0]["part_index"] != 1 ||
		stored[1]["call_id"] != "ws-tail" || stored[1]["status"] != "completed" || stored[1]["part_index"] != 2 {
		t.Fatalf("stored hosted tool statuses = %#v", final.CustomMetadata[contracts.HostedToolStatusesMetadataKey])
	}
}

func TestBridgeReplaysReasoningAndParallelToolResults(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-2"},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	bridge := &Bridge{Backend: backend, DefaultModel: "deepseek-v4-flash"}
	for _, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{
		Model: bridge.Name(),
		Config: &genai.GenerateContentConfig{
			SystemInstruction: genai.NewContentFromText("be precise", genai.RoleUser),
		},
		Contents: []*genai.Content{
			{
				Role: genai.RoleModel,
				Parts: []*genai.Part{
					{Text: "reasoning that must be replayed", Thought: true},
					{FunctionCall: &genai.FunctionCall{ID: "call-0", Name: "web_search", Args: map[string]any{"query": "first"}}},
					{FunctionCall: &genai.FunctionCall{ID: "call-1", Name: "web_fetch", Args: map[string]any{"url": "https://example.test"}}},
				},
			},
			{
				Role: genai.RoleUser,
				Parts: []*genai.Part{
					{FunctionResponse: &genai.FunctionResponse{ID: "call-0", Name: "web_search", Response: map[string]any{"result": "one"}}},
					{FunctionResponse: &genai.FunctionResponse{ID: "call-1", Name: "web_fetch", Response: map[string]any{"result": "two"}}},
				},
			},
		},
	}, false) {
		if err != nil {
			t.Fatal(err)
		}
	}

	messages := backend.request.Messages
	if backend.request.Model != "deepseek-v4-flash" || len(messages) != 4 {
		t.Fatalf("request=%#v", backend.request)
	}
	if messages[0].Role != "system" || messages[0].Content != "be precise" || !messages[0].CacheBreakpoint {
		t.Fatalf("system=%#v", messages[0])
	}
	if messages[1].Role != "assistant" || messages[1].Thinking != "reasoning that must be replayed" ||
		len(messages[1].ToolCalls) != 2 {
		t.Fatalf("assistant replay=%#v", messages[1])
	}
	for index, id := range []string{"call-0", "call-1"} {
		message := messages[index+2]
		if message.Role != "tool" || message.ToolCallID != id {
			t.Fatalf("tool response %d=%#v", index, message)
		}
	}
}

func TestNormalizeToolHistoryPreservesLateResponseWithRecoveredCall(t *testing.T) {
	lateResponse := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{
		FunctionResponse: &genai.FunctionResponse{
			ID: "late-call", Name: "lookup", Response: map[string]any{"result": "authoritative"},
		},
	}}}
	contents := []*genai.Content{
		genai.NewContentFromText("compacted checkpoint", genai.RoleModel),
		lateResponse,
		genai.NewContentFromText("continue", genai.RoleUser),
	}
	normalized, err := normalizeToolHistory(contents, false)
	if err != nil {
		t.Fatal(err)
	}
	if len(normalized) != 4 || normalized[2] != lateResponse {
		t.Fatalf("normalized history=%#v", normalized)
	}
	recovered := normalized[1]
	if recovered.Role != genai.RoleModel || len(recovered.Parts) != 1 || recovered.Parts[0].FunctionCall == nil ||
		recovered.Parts[0].FunctionCall.ID != "late-call" || recovered.Parts[0].FunctionCall.Name != "lookup" {
		t.Fatalf("missing recovered call before late response: %#v", recovered)
	}
	if got := lateResponse.Parts[0].FunctionResponse.Response["result"]; got != "authoritative" {
		t.Fatalf("late response was changed or discarded: %v", got)
	}
}

func TestBridgeSendsRecoveredCallBeforeLateResponse(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "response-after-recovery"},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	bridge := &Bridge{Backend: backend, DefaultModel: "fixture-model"}
	request := &adkmodel.LLMRequest{Contents: []*genai.Content{
		genai.NewContentFromText("compacted checkpoint", genai.RoleModel),
		{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{
			ID: "late-call", Name: "lookup", Response: map[string]any{"result": "authoritative"},
		}}}},
	}}
	for _, err := range bridge.GenerateContent(context.Background(), request, false) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if len(backend.request.Messages) != 3 {
		t.Fatalf("provider messages=%#v", backend.request.Messages)
	}
	callMessage := backend.request.Messages[1]
	responseMessage := backend.request.Messages[2]
	if callMessage.Role != "assistant" || len(callMessage.ToolCalls) != 1 ||
		callMessage.ToolCalls[0].ID != "late-call" || callMessage.ToolCalls[0].Name != "lookup" ||
		responseMessage.Role != "tool" || responseMessage.ToolCallID != "late-call" ||
		!strings.Contains(responseMessage.Content, "authoritative") {
		t.Fatalf("provider did not receive recovered call then real response: %#v", backend.request.Messages)
	}
}

func TestNormalizeToolHistoryClosesDanglingCallAndKeepsCleanPrefixStable(t *testing.T) {
	clean := []*genai.Content{
		{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "done", Name: "lookup"}}}},
		{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "done", Name: "lookup"}}}},
	}
	if normalized, err := normalizeToolHistory(clean, false); err != nil || &normalized[0] != &clean[0] {
		t.Fatal("clean history must pass through unchanged")
	}

	dangling := append([]*genai.Content(nil), clean...)
	dangling = append(dangling, &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
		FunctionCall: &genai.FunctionCall{ID: "dead", Name: "lookup"},
	}}})
	normalized, err := normalizeToolHistory(dangling, false)
	if err != nil {
		t.Fatal(err)
	}
	if len(normalized) != 4 || normalized[0] != clean[0] || normalized[1] != clean[1] || normalized[2] != dangling[2] {
		t.Fatalf("normalized history did not preserve original prefix: %#v", normalized)
	}
	abort := normalized[3]
	if abort.Role != genai.RoleUser || len(abort.Parts) != 1 || abort.Parts[0].FunctionResponse == nil ||
		abort.Parts[0].FunctionResponse.ID != "dead" || abort.Parts[0].FunctionResponse.Response["error"] != abortedToolCallMessage {
		t.Fatalf("missing aborted response: %#v", abort)
	}
}

type cacheSession struct {
	appName string
	userID  string
	id      string
}

func (s cacheSession) AppName() string         { return s.appName }
func (s cacheSession) UserID() string          { return s.userID }
func (s cacheSession) ID() string              { return s.id }
func (cacheSession) State() session.State      { return nil }
func (cacheSession) Events() session.Events    { return nil }
func (cacheSession) LastUpdateTime() time.Time { return time.Time{} }

type cacheContext struct {
	context.Context
	session session.Session
	agent   adkagent.Agent
}

func (c cacheContext) Session() session.Session { return c.session }
func (c cacheContext) Agent() adkagent.Agent    { return c.agent }

func newCacheAgent(t *testing.T, name string) adkagent.Agent {
	t.Helper()
	value, err := adkagent.New(adkagent.Config{Name: name})
	if err != nil {
		t.Fatal(err)
	}
	return value
}

func TestBridgeUsesPrivacySafeStableSessionModelAgentPromptCacheKey(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-cache"},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	bridge := &Bridge{Backend: backend, DefaultModel: "fixture-model"}
	cacheAgent := newCacheAgent(t, "research-agent")
	ctx := cacheContext{Context: context.Background(), session: cacheSession{
		appName: "tuka", userID: "private-user", id: "session-123",
	}, agent: cacheAgent}

	for _, err := range bridge.GenerateContent(ctx, &adkmodel.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("hello", genai.RoleUser)},
	}, false) {
		if err != nil {
			t.Fatal(err)
		}
	}

	key := backend.request.PromptCacheKey
	if key == "" || key != promptCacheKey(ctx, "fixture-model") || strings.Contains(key, "private-user") ||
		strings.Contains(key, "session-123") || strings.Contains(key, "fixture-model") || strings.Contains(key, "research-agent") {
		t.Fatalf("prompt cache key = %q", key)
	}
	other := cacheContext{Context: context.Background(), session: cacheSession{
		appName: "tuka", userID: "private-user", id: "session-456",
	}, agent: cacheAgent}
	if promptCacheKey(other, "fixture-model") == key {
		t.Fatal("different sessions must not share a prompt cache key")
	}
	if promptCacheKey(ctx, "other-model") == key {
		t.Fatal("different models must not share a prompt cache key")
	}
	otherAgent := cacheContext{Context: context.Background(), session: ctx.session, agent: newCacheAgent(t, "writer-agent")}
	if promptCacheKey(otherAgent, "fixture-model") == key {
		t.Fatal("different agents must not share a prompt cache key")
	}
}

func TestBridgeKeepsCachePrefixAndToolOrderStableAcrossCalls(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-stable"},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	bridge := &Bridge{
		Backend: backend, DefaultModel: "fixture-model",
		HostedTools: []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}},
	}
	config := &genai.GenerateContentConfig{
		SystemInstruction: genai.NewContentFromText("stable system", genai.RoleUser),
		Tools: []*genai.Tool{{FunctionDeclarations: []*genai.FunctionDeclaration{
			{Name: "first_tool", ParametersJsonSchema: map[string]any{"type": "object"}},
			{Name: "second_tool", ParametersJsonSchema: map[string]any{"type": "object"}},
		}}},
	}
	ctx := cacheContext{Context: context.Background(), session: cacheSession{
		appName: "tuka", userID: "user", id: "stable-session",
	}, agent: newCacheAgent(t, "stable-agent")}
	for _, question := range []string{"first question", "second question"} {
		for _, err := range bridge.GenerateContent(ctx, &adkmodel.LLMRequest{
			Config: config, Contents: []*genai.Content{genai.NewContentFromText(question, genai.RoleUser)},
		}, false) {
			if err != nil {
				t.Fatal(err)
			}
		}
	}
	if len(backend.requests) != 2 {
		t.Fatalf("requests = %d, want 2", len(backend.requests))
	}
	first, second := backend.requests[0], backend.requests[1]
	if first.PromptCacheKey == "" || first.PromptCacheKey != second.PromptCacheKey {
		t.Fatalf("cache keys = %q / %q", first.PromptCacheKey, second.PromptCacheKey)
	}
	if len(first.Messages) == 0 || len(second.Messages) == 0 ||
		!reflect.DeepEqual(first.Messages[0], second.Messages[0]) || !first.Messages[0].CacheBreakpoint {
		t.Fatalf("system prefixes differ: %#v / %#v", first.Messages, second.Messages)
	}
	if !reflect.DeepEqual(first.Tools, second.Tools) ||
		len(first.Tools) != 2 || first.Tools[0].Name != "first_tool" || first.Tools[1].Name != "second_tool" {
		t.Fatalf("tool order differs: %#v / %#v", first.Tools, second.Tools)
	}
	if !reflect.DeepEqual(first.HostedTools, second.HostedTools) || len(first.HostedTools) != 1 ||
		first.HostedTools[0].Type != tukamodel.HostedToolWebSearch {
		t.Fatalf("hosted tool order differs: %#v / %#v", first.HostedTools, second.HostedTools)
	}
}

func TestBridgePersistsAndReplaysOpaqueProviderReasoning(t *testing.T) {
	opaque := json.RawMessage(`{"id":"rs_1","type":"reasoning","encrypted_content":"ciphertext"}`)
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-openai", Model: "gpt-test-2026"},
		{Type: tukamodel.EventToolCallEnd, ToolCall: &tukamodel.ToolCall{
			ID: "call-1", Name: "lookup", Arguments: json.RawMessage(`{"q":"x"}`),
		}},
		{Type: tukamodel.EventResponseDone, ResponseID: "resp-openai", Model: "gpt-test-2026",
			Finish: &tukamodel.Finish{Reason: "tool_call"}, OpaqueItems: []json.RawMessage{opaque}},
	}}
	bridge := &Bridge{
		Backend: backend, DefaultModel: "gpt-test",
		Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingHigh, PreserveItems: true},
	}

	var final *adkmodel.LLMResponse
	for response, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("use the tool", genai.RoleUser)},
	}, false) {
		if err != nil {
			t.Fatal(err)
		}
		final = response
	}
	if final == nil || final.ModelVersion != "gpt-test-2026" || len(final.Content.Parts) != 1 ||
		final.Content.Parts[0].FunctionCall == nil || len(final.Content.Parts[0].ThoughtSignature) == 0 {
		t.Fatalf("final = %#v", final)
	}

	backend.events = []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-next"},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}
	for _, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{
		Contents: []*genai.Content{
			final.Content,
			{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{
				ID: "call-1", Name: "lookup", Response: map[string]any{"result": "ok"},
			}}}},
		},
	}, false) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if len(backend.request.Messages) != 2 || len(backend.request.Messages[0].RawItems) == 0 {
		t.Fatalf("replayed request = %#v", backend.request)
	}
	var replayed []json.RawMessage
	if err := json.Unmarshal(backend.request.Messages[0].RawItems, &replayed); err != nil {
		t.Fatal(err)
	}
	if len(replayed) != 1 || string(replayed[0]) != string(opaque) {
		t.Fatalf("replayed opaque items = %s", backend.request.Messages[0].RawItems)
	}
}

func TestBridgePreservesOpaqueReasoningWithoutVisibleText(t *testing.T) {
	opaque := json.RawMessage(`{"id":"rs_only","type":"reasoning","encrypted_content":"ciphertext"}`)
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-opaque-only"},
		{Type: tukamodel.EventResponseDone, ResponseID: "resp-opaque-only",
			Finish: &tukamodel.Finish{Reason: "stop"}, OpaqueItems: []json.RawMessage{opaque}},
	}}
	bridge := &Bridge{
		Backend: backend, DefaultModel: "gpt-test",
		Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingHigh, PreserveItems: true},
	}

	var final *adkmodel.LLMResponse
	for response, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("reason", genai.RoleUser)},
	}, false) {
		if err != nil {
			t.Fatal(err)
		}
		final = response
	}
	if final == nil || len(final.Content.Parts) != 1 || final.Content.Parts[0].Text != "" ||
		!final.Content.Parts[0].Thought || len(final.Content.Parts[0].ThoughtSignature) == 0 {
		t.Fatalf("opaque-only final = %#v", final)
	}

	backend.events = []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-next"},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}
	for _, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{
		Contents: []*genai.Content{final.Content, genai.NewContentFromText("continue", genai.RoleUser)},
	}, false) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if len(backend.request.Messages) != 2 || backend.request.Messages[0].Content != "" ||
		backend.request.Messages[0].Thinking != "" {
		t.Fatalf("opaque-only replay = %#v", backend.request.Messages)
	}
	var replayed []json.RawMessage
	if err := json.Unmarshal(backend.request.Messages[0].RawItems, &replayed); err != nil {
		t.Fatal(err)
	}
	if len(replayed) != 1 || string(replayed[0]) != string(opaque) {
		t.Fatalf("opaque-only replayed items = %s", backend.request.Messages[0].RawItems)
	}
}

func TestBridgeRejectsBackendCleanEOF(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventTextDelta, Delta: "truncated"},
	}}
	bridge := &Bridge{Backend: backend, DefaultModel: "fixture-model"}
	var gotErr error
	for _, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{}, true) {
		if err != nil {
			gotErr = err
		}
	}
	if contracts.CodeOf(gotErr) != contracts.ErrProviderProtocol {
		t.Fatalf("error=%v code=%s", gotErr, contracts.CodeOf(gotErr))
	}
}

func TestBridgeRejectsNullToolArguments(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-null-tool"},
		{Type: tukamodel.EventToolCallEnd, ToolCall: &tukamodel.ToolCall{
			ID: "call-null", Name: "web_search", Arguments: []byte("null"),
		}},
	}}
	bridge := &Bridge{Backend: backend, DefaultModel: "fixture-model"}
	var gotErr error
	for _, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{}, true) {
		if err != nil {
			gotErr = err
		}
	}
	if contracts.CodeOf(gotErr) != contracts.ErrProviderProtocol {
		t.Fatalf("error=%v code=%s", gotErr, contracts.CodeOf(gotErr))
	}
}

type observedCall struct {
	model       string
	stream      bool
	usage       contracts.TokenUsage
	diagnostics contracts.LLMCallDiagnostics
	duration    time.Duration
	err         error
}

type recordingObserver struct{ calls []observedCall }

func (o *recordingObserver) ObserveLLMCall(modelName string, stream bool, usage contracts.TokenUsage, diagnostics contracts.LLMCallDiagnostics, duration time.Duration, callErr error) {
	o.calls = append(o.calls, observedCall{model: modelName, stream: stream, usage: usage, diagnostics: diagnostics, duration: duration, err: callErr})
}

func TestBridgeNotifiesObserverOnSuccess(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-obs"},
		{Type: tukamodel.EventTextDelta, Delta: "answer"},
		{Type: tukamodel.EventUsage, Usage: &contracts.TokenUsage{InputTokens: 9, OutputTokens: 4, TotalTokens: 13}},
		{Type: tukamodel.EventProtocolAnomaly, Anomaly: &tukamodel.ProtocolAnomaly{Code: tukamodel.ProtocolAnomalyDuplicateFunctionCallID}},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	observer := &recordingObserver{}
	bridge := &Bridge{Backend: backend, DefaultModel: "fixture-model", Observer: observer}

	for _, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("hello", genai.RoleUser)},
	}, true) {
		if err != nil {
			t.Fatal(err)
		}
	}

	if len(observer.calls) != 1 {
		t.Fatalf("observer calls=%d, want 1", len(observer.calls))
	}
	call := observer.calls[0]
	if call.model != "fixture-model" || !call.stream || call.err != nil ||
		call.usage.InputTokens != 9 || call.usage.OutputTokens != 4 ||
		call.diagnostics.ProtocolAnomalies[tukamodel.ProtocolAnomalyDuplicateFunctionCallID] != 1 || call.duration < 0 {
		t.Fatalf("observed call=%+v", call)
	}
}

func TestBridgeNotifiesObserverOnError(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventTextDelta, Delta: "truncated"},
	}}
	observer := &recordingObserver{}
	bridge := &Bridge{Backend: backend, DefaultModel: "fixture-model", Observer: observer}

	var gotErr error
	for _, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{}, false) {
		if err != nil {
			gotErr = err
		}
	}
	if gotErr == nil {
		t.Fatal("expected stream error")
	}
	if len(observer.calls) != 1 {
		t.Fatalf("observer calls=%d, want 1", len(observer.calls))
	}
	call := observer.calls[0]
	if contracts.CodeOf(call.err) != contracts.ErrProviderProtocol || call.usage.TotalTokens != 0 || call.stream {
		t.Fatalf("observed call=%+v", call)
	}
}

func TestBridgePersistsPromptCacheDiagnosticsMetadata(t *testing.T) {
	diag := &tukamodel.PromptCacheDiagnostics{
		Type:                     "cache_miss",
		Reason:                   "input_changed",
		CacheMissedTokens:        1200,
		ComparisonReusableTokens: 4000,
	}
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "resp-diag", Model: "gpt-6.2-sol"},
		{Type: tukamodel.EventTextDelta, Delta: "ok"},
		{Type: tukamodel.EventResponseDone, ResponseID: "resp-diag", Model: "gpt-6.2-sol",
			Finish: &tukamodel.Finish{Reason: "stop"}, PromptCacheDiagnostics: diag},
	}}
	bridge := &Bridge{Backend: backend, DefaultModel: "gpt-6.2-sol"}

	var final *adkmodel.LLMResponse
	for response, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("hi", genai.RoleUser)},
	}, false) {
		if err != nil {
			t.Fatal(err)
		}
		final = response
	}
	if final == nil {
		t.Fatal("expected final response")
	}
	got, ok := final.CustomMetadata[contracts.PromptCacheDiagnosticsMetadataKey].(*tukamodel.PromptCacheDiagnostics)
	if !ok || got.Type != "cache_miss" || got.Reason != "input_changed" || got.CacheMissedTokens != 1200 {
		t.Fatalf("prompt cache diagnostics metadata = %#v", final.CustomMetadata[contracts.PromptCacheDiagnosticsMetadataKey])
	}
}

func TestBridgePassesResponseMIMETypeAndExplicitCacheKey(t *testing.T) {
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart, ResponseID: "fixture"},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	bridge := &Bridge{Backend: backend, DefaultModel: "fixture-model"}
	invocation := cacheContext{Context: t.Context(), session: cacheSession{
		appName: "tuka", userID: "private-user", id: "session",
	}, agent: newCacheAgent(t, "assistant")}
	const cacheKey = "tuka-memory-v1:fixture"
	if fallback := promptCacheKey(WithPromptCacheKey(invocation, ""), "fixture-model"); fallback == "" || fallback != promptCacheKey(invocation, "fixture-model") {
		t.Fatal("empty override should preserve the chat cache key")
	}
	ctx := WithPromptCacheKey(invocation, cacheKey)
	for _, err := range bridge.GenerateContent(ctx, &adkmodel.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("Return JSON", genai.RoleUser)},
		Config:   &genai.GenerateContentConfig{ResponseMIMEType: "application/json"},
	}, false) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if got := backend.request; got.PromptCacheKey != cacheKey || got.ResponseMIMEType != "application/json" {
		t.Fatalf("key=%q MIME type=%q", got.PromptCacheKey, got.ResponseMIMEType)
	}
}

func TestSearchSourcesSurviveNextRequest(t *testing.T) {
	for _, preserve := range []bool{true, false} {
		backend := &recordingBackend{events: []tukamodel.StreamEvent{
			{Type: tukamodel.EventResponseStart, ResponseID: "search"},
			{Type: tukamodel.EventTextStart}, {Type: tukamodel.EventTextDelta, Delta: "answer"}, {Type: tukamodel.EventTextEnd},
			{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}, OpaqueItems: []json.RawMessage{json.RawMessage(`{"id":"ws","type":"web_search_call"}`)}, SearchSources: tukamodel.SearchSources{{URL: "https://example.org/detail"}, {URL: "https://example.org/detail", Title: "Details"}, {URL: "https://user@example.org/invalid"}}},
		}}
		bridge := &Bridge{Backend: backend, DefaultModel: "fixture-model", Thinking: tukamodel.ThinkingRequest{PreserveItems: preserve}}
		req := &adkmodel.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("search", genai.RoleUser)}}
		var answer *genai.Content
		for resp, err := range bridge.GenerateContent(context.Background(), req, false) {
			if err != nil {
				t.Fatal(err)
			}
			if !resp.Partial {
				answer = resp.Content
			}
		}
		if answer == nil || answer.Parts[0].Text != "answer" {
			t.Fatalf("visible answer changed: %v", answer)
		}
		req.Contents = append(req.Contents, answer, genai.NewContentFromText("verify", genai.RoleUser))
		for _, err := range bridge.GenerateContent(context.Background(), req, false) {
			if err != nil {
				t.Fatal(err)
			}
		}
		msg := backend.request.Messages[1]
		if strings.Count(msg.Content, "https://example.org/detail") != 1 || !strings.Contains(msg.Content, "Details") || !strings.Contains(msg.Content, "web_fetch") || strings.Contains(msg.Content, "invalid") || (len(msg.RawItems) > 0) != preserve {
			t.Fatalf("preserve=%v message=%+v", preserve, msg)
		}
	}
}

func TestNormalizeToolHistoryParallelRepair(t *testing.T) {
	call := &genai.Content{Role: genai.RoleModel}
	for _, id := range []string{"a", "b", "c"} {
		call.Parts = append(call.Parts, &genai.Part{FunctionCall: &genai.FunctionCall{ID: id, Name: "lookup"}})
	}
	call.Parts[0].ThoughtSignature = []byte("signed")
	a := &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: "a", Name: "lookup", Response: map[string]any{"value": "first"}}}
	b := &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: "b", Name: "lookup", Response: map[string]any{"error": "failed"}}}
	duplicate := &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: "a", Name: "lookup", Response: map[string]any{"value": "duplicate"}}}
	text := genai.NewPartFromText("steering")
	image := genai.NewPartFromBytes([]byte("image"), "image/png")
	next := &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{call.Parts[0]}}
	last := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{duplicate}}
	history := []*genai.Content{call, {Role: genai.RoleUser, Parts: []*genai.Part{b, text}},
		{Role: genai.RoleUser, Parts: []*genai.Part{a, duplicate, image}}, next, last}
	before, _ := json.Marshal(history)
	got, err := normalizeToolHistory(history, false)
	if err != nil {
		t.Fatal(err)
	}
	after, _ := json.Marshal(history)
	if string(before) != string(after) {
		t.Fatal("mutated durable history")
	}
	if len(got) != 6 || got[0] != call || len(got[1].Parts) != 3 || got[1].Parts[0] != a || got[1].Parts[1] != b ||
		got[1].Parts[2].FunctionResponse.ID != "c" || got[1].Parts[2].FunctionResponse.Response["error"] != abortedToolCallMessage ||
		!reflect.DeepEqual(got[2].Parts, []*genai.Part{text}) || !reflect.DeepEqual(got[3].Parts, []*genai.Part{image}) || got[4] != next || got[5] != last {
		raw, _ := json.Marshal(got)
		t.Fatalf("bad repair %s", raw)
	}
	if again, err := normalizeToolHistory(got, false); err != nil || &again[0] != &got[0] {
		t.Fatal("second pass changed repaired history")
	}
}

func TestNormalizeToolHistoryDuplicateOrphan(t *testing.T) {
	part := &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: "late", Name: "lookup", Response: map[string]any{"value": 42}}}
	got, err := normalizeToolHistory([]*genai.Content{{Role: genai.RoleUser, Parts: []*genai.Part{part, part}}}, false)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 2 || len(got[0].Parts) != 1 || len(got[1].Parts) != 1 || got[1].Parts[0] != part {
		t.Fatalf("duplicate recovered: %+v", got)
	}
}

func TestNormalizeToolHistoryLateAndCurrentResults(t *testing.T) {
	a := &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: "a", Name: "lookup", Response: map[string]any{"value": 42}}}
	late := &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: "late", Name: "lookup", Response: map[string]any{"value": "preserved"}}}
	history := []*genai.Content{
		{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "a", Name: "lookup"}, ThoughtSignature: []byte("signed")}}},
		{Role: genai.RoleUser, Parts: []*genai.Part{a, late, late}},
	}
	for _, native := range []bool{false, true} {
		got, err := normalizeToolHistory(history, native)
		if err != nil {
			t.Fatal(err)
		}
		if len(got) < 3 || got[0] != history[0] || len(got[1].Parts) != 1 || got[1].Parts[0] != a {
			t.Fatalf("late result separated real pair: %v", got)
		}
		if native {
			if len(got) != 3 || len(got[2].Parts) != 1 || !strings.Contains(got[2].Parts[0].Text, "preserved") || got[2].Parts[0].FunctionCall != nil {
				t.Fatalf("unsigned recovery: %v", got)
			}
		} else if len(got) != 4 || got[2].Parts[0].FunctionCall.ID != "late" || len(got[3].Parts) != 1 || got[3].Parts[0] != late {
			t.Fatalf("late pair: %v", got)
		}
	}
}

func TestNormalizeToolHistoryLateResultReplacesAbort(t *testing.T) {
	call := &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "a", Name: "lookup"}}}}
	history, err := normalizeToolHistory([]*genai.Content{call}, false)
	if err != nil {
		t.Fatal(err)
	}
	result := &genai.FunctionResponse{ID: "a", Response: map[string]any{"value": 42}}
	history = append(history, &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: result}}})
	got, err := normalizeToolHistory(history, false)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 2 || got[1].Parts[0].FunctionResponse.Name != "lookup" || got[1].Parts[0].FunctionResponse.Response["value"] != 42 || result.Name != "" {
		t.Fatalf("late result: %+v", got)
	}
}

func TestSubagentToolMessagesKeepEvidenceWithoutTrace(t *testing.T) {
	dir := t.TempDir()
	a, b, foreign := filepath.Join(dir, "shot-1.png"), filepath.Join(dir, "crop-2.png"), filepath.Join(dir, "shot-foreign.png")
	for _, name := range []string{"browser_agent", "computer_agent", "coding_agent"} {
		result := map[string]any{"summary": strings.Repeat("done", 4000), "partial": true, "stop_reason": "timeout", "steps": 10, "usage": 42, "step_records": []string{"read"}, "verification": "cmd", "compaction": true}
		if name == "coding_agent" {
			result["changed_files"] = []string{"main.go"}
			result["blockers"] = []string{"timeout"}
		} else {
			result["screenshots"] = []any{a, b}
			result["screenshot_details"] = []any{map[string]any{"path": foreign}, map[string]any{"path": a, "label": "page"}}
			result["selected_screenshots"] = []any{b, foreign, a}
		}
		content := &genai.Content{Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{Name: name, ID: "1", Response: result}}}}
		before, _ := json.Marshal(content)
		msgs, err := contentToMessages(content, "user")
		if err != nil || len(msgs) != 1 {
			t.Fatal(err)
		}
		after, _ := json.Marshal(content)
		if string(before) != string(after) {
			t.Fatal("changed source event")
		}
		var got map[string]any
		if err := json.Unmarshal([]byte(msgs[0].Content), &got); err != nil {
			t.Fatal(err)
		}
		if got["summary"] != result["summary"] || got["partial"] != true || got["stop_reason"] != "timeout" {
			t.Fatal("lost report")
		}
		for _, k := range []string{"screenshots", "steps", "usage", "step_records", "verification", "compaction"} {
			if _, exists := got[k]; exists {
				t.Errorf("%s leaked %s", name, k)
			}
		}
		if name == "coding_agent" {
			if got["changed_files"] == nil || got["blockers"] == nil {
				t.Fatal("lost coding result")
			}
			continue
		}
		if !reflect.DeepEqual(got["screenshot_details"], []any{map[string]any{"path": a, "label": "page"}, map[string]any{"path": b}}) || !reflect.DeepEqual(asynctask.SelectedScreenshots(got), []string{b, a}) {
			t.Fatalf("bad evidence: %v", got["screenshot_details"])
		}
	}
}
