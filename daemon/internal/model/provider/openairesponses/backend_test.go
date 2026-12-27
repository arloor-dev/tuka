package openairesponses

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"testing/synctest"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"github.com/arloor/tuka/daemon/internal/model/resilience"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

func TestResponsesRequestTimeout(t *testing.T) {
	for _, tc := range []struct {
		name       string
		configured time.Duration
		override   time.Duration
		want       time.Duration
	}{
		{name: "default", want: 5 * time.Minute},
		{name: "configured default", configured: 3 * time.Minute, want: 3 * time.Minute},
		{name: "request override", configured: 5 * time.Minute, override: 8 * time.Minute, want: 8 * time.Minute},
	} {
		t.Run(tc.name, func(t *testing.T) {
			backend := mustBackend(t, Config{
				APIKey:         func(context.Context) (string, error) { return "fixture", nil },
				RequestTimeout: tc.configured,
				HTTPClient: &http.Client{Transport: roundTripFunc(func(req *http.Request) (*http.Response, error) {
					deadline, ok := req.Context().Deadline()
					remaining := time.Until(deadline)
					if !ok || remaining <= tc.want-time.Second || remaining > tc.want {
						t.Errorf("HTTP request deadline remaining = %v (set=%t), want %v", remaining, ok, tc.want)
					}
					return &http.Response{
						StatusCode: http.StatusOK,
						Body:       io.NopCloser(strings.NewReader("data: {\"type\":\"response.completed\",\"response\":{\"id\":\"response\",\"output\":[]}}\n\n")),
					}, nil
				})},
			})
			stream, err := backend.Stream(context.Background(), tukamodel.Request{
				RequestTimeout: tc.override,
				Messages:       []tukamodel.Message{{Role: "user", Content: "hello"}},
			})
			if err != nil {
				t.Fatal(err)
			}
			for _, err := range stream {
				if err != nil {
					t.Fatal(err)
				}
			}
		})
	}
}

func TestResponsesTemporaryStatusCarriesRetryPolicy(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Retry-After", "3")
		http.Error(writer, "temporarily unavailable", http.StatusBadGateway)
	}))
	defer server.Close()
	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	_, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	var providerErr *contracts.Error
	if !errors.As(err, &providerErr) || providerErr.Code != contracts.ErrUnavailable ||
		!providerErr.Retryable || providerErr.RetryAfter != 3*time.Second {
		t.Fatalf("error = %#v", err)
	}
}

func TestResponsesClientErrorIsInvalidArgumentAndNotRetryable(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "application/json")
		writer.WriteHeader(http.StatusBadRequest)
		_, _ = writer.Write([]byte(`{"error":{"message":"unsupported image","code":"invalid_request_error"}}`))
	}))
	defer server.Close()
	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "deepseek-flash",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	_, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "deepseek-flash", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	var providerErr *contracts.Error
	if !errors.As(err, &providerErr) || providerErr.Code != contracts.ErrInvalidArgument || providerErr.Retryable {
		t.Fatalf("error = %#v", err)
	}
}

func TestResponsesRequestUsesRoleSpecificTextTypesAndDecodesStream(t *testing.T) {
	reasoningItem := json.RawMessage(`{"id":"rs_1","type":"reasoning","summary":[],"encrypted_content":"ciphertext","status":"completed"}`)
	mediaServer := httptest.NewTLSServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "application/pdf")
		_, _ = writer.Write([]byte("pdf-bytes"))
	}))
	defer mediaServer.Close()
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		if request.URL.Path != "/v1/responses" {
			t.Errorf("path = %q, want /v1/responses", request.URL.Path)
		}
		if request.Header.Get("Authorization") != "Bearer fixture-key" {
			t.Errorf("authorization = %q", request.Header.Get("Authorization"))
		}
		var wire map[string]any
		if err := json.NewDecoder(request.Body).Decode(&wire); err != nil {
			t.Errorf("decode request: %v", err)
			return
		}
		if wire["stream"] != true || wire["store"] != false || wire["model"] != "gpt-5.6-test" {
			t.Errorf("request flags = %#v", wire)
		}
		if wire["prompt_cache_key"] != "session-cache-key" {
			t.Errorf("prompt_cache_key = %#v", wire["prompt_cache_key"])
		}
		if _, present := wire["temperature"]; present {
			t.Errorf("temperature must be omitted for reasoning request: %#v", wire["temperature"])
		}
		reasoning := wire["reasoning"].(map[string]any)
		if reasoning["effort"] != "high" || reasoning["summary"] != "auto" {
			t.Errorf("reasoning = %#v", reasoning)
		}
		include := wire["include"].([]any)
		if len(include) != 2 || include[0] != "reasoning.encrypted_content" || include[1] != "web_search_call.action.sources" {
			t.Errorf("include = %#v", include)
		}

		input := wire["input"].([]any)
		if len(input) != 6 {
			t.Fatalf("input len = %d, input = %#v", len(input), input)
		}
		assertMessageContentType(t, input[0], "system", "input_text")
		systemText := input[0].(map[string]any)["content"].([]any)[0].(map[string]any)
		if _, present := systemText["prompt_cache_breakpoint"]; present {
			t.Errorf("system content must not contain a cache breakpoint: %#v", systemText)
		}
		userMessage := input[1].(map[string]any)
		if userMessage["role"] != "user" {
			t.Fatalf("user message = %#v", userMessage)
		}
		userContent := userMessage["content"].([]any)
		if len(userContent) != 3 {
			t.Fatalf("user content = %#v", userContent)
		}
		if userContent[0].(map[string]any)["type"] != "input_text" {
			t.Errorf("user text input = %#v", userContent[0])
		}
		image := userContent[1].(map[string]any)
		if image["type"] != "input_image" || image["image_url"] != "data:image/png;base64,cG5nLWJ5dGVz" || image["detail"] != "high" {
			t.Errorf("image input = %#v", image)
		}
		if _, present := image["file_id"]; present {
			t.Errorf("base64 image unexpectedly contains file_id: %#v", image)
		}
		file := userContent[2].(map[string]any)
		if file["type"] != "input_file" || file["filename"] != "report.pdf" || file["file_data"] != "data:application/pdf;base64,cGRmLWJ5dGVz" {
			t.Errorf("file input = %#v", file)
		}
		if _, present := file["file_url"]; present {
			t.Errorf("OpenAI file input must embed file_data: %#v", file)
		}
		if input[2].(map[string]any)["type"] != "reasoning" {
			t.Errorf("continuation item = %#v", input[2])
		}
		// Regression: ADK's native adapter encoded historical assistant content
		// as input_text, which the Responses API rejects. It must be output_text.
		assertMessageContentType(t, input[3], "assistant", "output_text")
		assistantContent := input[3].(map[string]any)["content"].([]any)[0].(map[string]any)
		if _, present := assistantContent["annotations"]; !present {
			t.Errorf("assistant output_text is missing annotations: %#v", assistantContent)
		}
		if input[4].(map[string]any)["type"] != "function_call" ||
			input[5].(map[string]any)["type"] != "function_call_output" ||
			input[5].(map[string]any)["call_id"] != "old_call" ||
			input[5].(map[string]any)["output"] != `{"result":"old"}` {
			t.Errorf("function items = %#v / %#v", input[4], input[5])
		}
		tools := wire["tools"].([]any)
		if len(tools) != 2 || tools[0].(map[string]any)["type"] != "web_search" {
			t.Fatalf("hosted tools = %#v", tools)
		}
		if _, present := tools[1].(map[string]any)["strict"]; !present {
			t.Errorf("Responses function strict policy must be explicit: %#v", tools[1])
		}

		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_1", "model": "gpt-5.6-test-2026", "status": "in_progress"},
		})
		emitSSE(t, writer, "response.output_item.added", map[string]any{
			"output_index": 0,
			"item":         map[string]any{"id": "rs_2", "type": "reasoning", "summary": []any{}, "status": "in_progress"},
		})
		emitSSE(t, writer, "response.output_item.added", map[string]any{
			"output_index": 1,
			"item":         map[string]any{"id": "msg_1", "type": "message", "role": "assistant", "status": "in_progress", "content": []any{}},
		})
		emitSSE(t, writer, "response.reasoning_summary_text.delta", map[string]any{
			"item_id": "rs_2", "output_index": 0, "delta": "Checked safely.",
		})
		emitSSE(t, writer, "response.output_text.delta", map[string]any{
			"item_id": "msg_1", "output_index": 1, "delta": "Calling tool.",
		})
		emitSSE(t, writer, "response.output_item.added", map[string]any{
			"output_index": 2,
			"item":         map[string]any{"id": "fc_1", "type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": ""},
		})
		emitSSE(t, writer, "response.function_call_arguments.delta", map[string]any{
			"item_id": "fc_1", "output_index": 2, "delta": `{"q":"x"}`,
		})
		emitSSE(t, writer, "response.function_call_arguments.done", map[string]any{
			"item_id": "fc_1", "output_index": 2, "arguments": `{"q":"x"}`,
		})
		emitSSE(t, writer, "response.output_item.done", map[string]any{
			"output_index": 2,
			"item":         map[string]any{"id": "fc_1", "type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": `{"q":"x"}`},
		})
		emitSSE(t, writer, "response.output_item.done", map[string]any{
			"output_index": 0, "item": json.RawMessage(`{"id":"rs_2","type":"reasoning","summary":[],"encrypted_content":"next-ciphertext","status":"completed"}`),
		})
		emitSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_1", "model": "gpt-5.6-test-2026", "status": "completed",
				"output": []any{
					json.RawMessage(`{"id":"rs_2","type":"reasoning","summary":[],"encrypted_content":"next-ciphertext","status":"completed"}`),
					map[string]any{"id": "msg_1", "type": "message", "role": "assistant", "status": "completed", "content": []any{map[string]any{"type": "output_text", "text": "Calling tool."}}},
					map[string]any{"id": "fc_1", "type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": `{"q":"x"}`},
					map[string]any{"id": "fc_duplicate", "type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": `{"q":"x"}`},
				},
				"usage": map[string]any{
					"input_tokens": 100, "output_tokens": 30, "total_tokens": 130,
					"input_tokens_details":  map[string]any{"cached_tokens": 40, "cache_write_tokens": 10},
					"output_tokens_details": map[string]any{"reasoning_tokens": 20},
				},
			},
		})
	}))
	defer server.Close()

	rawItems, err := json.Marshal([]json.RawMessage{reasoningItem})
	if err != nil {
		t.Fatal(err)
	}
	temperature := float32(0.7)
	backend := mustBackend(t, Config{
		BaseURL: server.URL + "/v1", Model: "gpt-5.6-test",
		HTTPClient: mediaServer.Client(),
		APIKey:     func(context.Context) (string, error) { return "fixture-key", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-5.6-test",
		Messages: []tukamodel.Message{
			{Role: "system", Content: "system", CacheBreakpoint: true},
			{Role: "user", Content: "question",
				Images: []tukamodel.ImageInput{{Data: []byte("png-bytes"), MIMEType: "image/png"}},
				Files:  []tukamodel.FileInput{{Name: "report.pdf", URL: mediaServer.URL + "/v1/media/file-token", MIMEType: "application/pdf"}},
			},
			{Role: "assistant", Content: "prior answer", RawItems: rawItems, ToolCalls: []tukamodel.ToolCall{{ID: "old_call", Name: "lookup", Arguments: json.RawMessage(`{"q":"old"}`)}}},
			{Role: "tool", ToolCallID: "old_call", Content: `{"result":"old"}`},
		},
		PromptCacheKey: "session-cache-key",
		HostedTools:    []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}},
		Tools:          []tukamodel.ToolDefinition{{Name: "lookup", Parameters: json.RawMessage(`{"type":"object"}`)}},
		Temperature:    &temperature,
		Thinking: tukamodel.ThinkingRequest{
			Level: tukamodel.ThinkingHigh, Summary: true, PreserveItems: true,
		},
	})
	if err != nil {
		t.Fatal(err)
	}

	var usage *contracts.TokenUsage
	var done *tukamodel.StreamEvent
	var toolCalls int
	var protocolAnomalies int
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		switch event.Type {
		case tukamodel.EventUsage:
			usage = event.Usage
		case tukamodel.EventToolCallEnd:
			toolCalls++
			if event.ToolCall.ID != "call_1" || event.ToolCall.Name != "lookup" || string(event.ToolCall.Arguments) != `{"q":"x"}` {
				t.Errorf("tool call = %#v", event.ToolCall)
			}
		case tukamodel.EventProtocolAnomaly:
			protocolAnomalies++
			if event.Anomaly == nil || event.Anomaly.Code != tukamodel.ProtocolAnomalyDuplicateFunctionCallID {
				t.Errorf("protocol anomaly = %#v", event.Anomaly)
			}
		case tukamodel.EventResponseDone:
			copy := event
			done = &copy
		}
	}
	if toolCalls != 1 {
		t.Fatalf("tool call end count = %d, want 1", toolCalls)
	}
	if protocolAnomalies != 1 {
		t.Fatalf("protocol anomaly count = %d, want 1", protocolAnomalies)
	}
	if usage == nil || usage.InputTokens != 100 || usage.InputUncachedTokens != 60 ||
		usage.OutputTokens != 30 || usage.ReasoningTokens != 20 || usage.CacheReadTokens != 40 || usage.CacheWriteTokens != 10 {
		t.Fatalf("usage = %#v", usage)
	}
	if done == nil || done.ResponseID != "resp_1" || done.Model != "gpt-5.6-test-2026" ||
		done.Finish.Reason != "tool_call" || len(done.OpaqueItems) != 3 ||
		!bytes.Contains(done.OpaqueItems[0], []byte("next-ciphertext")) ||
		!bytes.Contains(done.OpaqueItems[1], []byte("Calling tool.")) ||
		!bytes.Contains(done.OpaqueItems[2], []byte("call_1")) {
		t.Fatalf("done = %#v", done)
	}
}

func TestResponsesAcceptsAndReplaysHostedWebSearchCall(t *testing.T) {
	webSearchItem := json.RawMessage(`{"id":"ws_1","type":"web_search_call","status":"completed","action":{"type":"search","query":"current market news","sources":[{"type":"url","url":"https://example.com/extra"}]}}`)
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, r *http.Request) {
		var req struct {
			Include []string `json:"include"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil || strings.Join(req.Include, ",") != "reasoning.encrypted_content,web_search_call.action.sources" {
			t.Errorf("include=%v err=%v", req.Include, err)
		}
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_search", "model": "gpt-5.6-test"},
		})
		emitSSE(t, writer, "response.output_item.added", map[string]any{
			"output_index": 0,
			"item":         map[string]any{"id": "ws_1", "type": "web_search_call", "status": "in_progress"},
		})
		emitSSE(t, writer, "response.web_search_call.in_progress", map[string]any{
			"item_id": "ws_1", "output_index": 0,
		})
		emitSSE(t, writer, "response.web_search_call.searching", map[string]any{
			"item_id": "ws_1", "output_index": 0,
		})
		emitSSE(t, writer, "response.web_search_call.completed", map[string]any{
			"item_id": "ws_1", "output_index": 0,
		})
		emitSSE(t, writer, "response.output_item.done", map[string]any{
			"output_index": 0, "item": webSearchItem,
		})
		emitSSE(t, writer, "response.output_item.added", map[string]any{
			"output_index": 1,
			"item": map[string]any{
				"id": "msg_search", "type": "message", "role": "assistant", "status": "in_progress", "content": []any{},
			},
		})
		emitSSE(t, writer, "response.output_text.delta", map[string]any{
			"item_id": "msg_search", "output_index": 1, "delta": "Search-backed answer.",
		})
		emitSSE(t, writer, "response.output_text.annotation.added", map[string]any{
			"item_id": "msg_search", "output_index": 1, "content_index": 0, "annotation_index": 0,
			"annotation": map[string]any{
				"type": "url_citation", "start_index": 0, "end_index": 6,
				"title": "Example", "url": "https://example.com/source",
			},
		})
		emitSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_search", "model": "gpt-5.6-test", "status": "completed",
				"output": []any{
					webSearchItem,
					map[string]any{
						"id": "msg_search", "type": "message", "role": "assistant", "status": "completed",
						"content": []any{map[string]any{"type": "output_text", "text": "Search-backed answer.", "annotations": []any{}}},
					},
				},
			},
		})
	}))
	defer server.Close()

	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-5.6-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-5.6-test", Messages: []tukamodel.Message{{Role: "user", Content: "search"}},
		Thinking: tukamodel.ThinkingRequest{PreserveItems: true}, HostedTools: []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var text string
	var done *tukamodel.StreamEvent
	var hostedStatuses []tukamodel.HostedToolStatus
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		if event.Type == tukamodel.EventTextDelta {
			text += event.Delta
		}
		if event.Type == tukamodel.EventResponseDone {
			copy := event
			done = &copy
		}
		if event.Type == tukamodel.EventHostedToolStatus {
			if event.HostedTool == nil {
				t.Fatal("hosted tool status event omitted payload")
			}
			hostedStatuses = append(hostedStatuses, *event.HostedTool)
		}
	}
	if text != "Search-backed answer." || done == nil || len(done.OpaqueItems) != 2 ||
		string(done.OpaqueItems[0]) != string(webSearchItem) {
		t.Fatalf("text = %q, done = %#v", text, done)
	}
	if len(done.SearchSources) != 1 || done.SearchSources[0].URL != "https://example.com/extra" {
		t.Fatalf("sources=%v", done.SearchSources)
	}
	if len(done.Citations) != 1 || done.Citations[0].StartIndex != 0 || done.Citations[0].EndIndex != 6 ||
		done.Citations[0].Title != "Example" || done.Citations[0].URL != "https://example.com/source" {
		t.Fatalf("citations = %#v", done.Citations)
	}
	if len(hostedStatuses) != 3 {
		t.Fatalf("hosted statuses = %#v", hostedStatuses)
	}
	if hostedStatuses[0].Status != "in_progress" || hostedStatuses[1].Status != "searching" ||
		hostedStatuses[2].Status != "completed" || hostedStatuses[0].Name != "web_search" ||
		hostedStatuses[0].CallID != "ws_1" {
		t.Fatalf("hosted statuses = %#v", hostedStatuses)
	}

	rawItems, err := json.Marshal(done.OpaqueItems)
	if err != nil {
		t.Fatal(err)
	}
	wire, err := backend.toWireRequest(tukamodel.Request{
		Model: "gpt-5.6-test",
		Messages: []tukamodel.Message{
			{Role: "assistant", Content: text, RawItems: rawItems},
			{Role: "user", Content: "follow up"},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	rawWire, err := json.Marshal(wire)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Count(string(rawWire), `"type":"web_search_call"`) != 1 || strings.Contains(string(rawWire), "_call_output") || !strings.Contains(string(rawWire), "https://example.com/extra") ||
		!strings.Contains(string(rawWire), `"id":"ws_1"`) {
		t.Fatalf("request did not replay hosted web search call: %s", rawWire)
	}
}

func TestResponsesDropsInvalidCitationsWithoutDiscardingAnswer(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_citations", "model": "gpt-5.6-test"},
		})
		emitSSE(t, writer, "response.output_text.delta", map[string]any{
			"item_id": "msg_citations", "output_index": 0, "content_index": 0, "delta": "Answer.",
		})
		emitSSE(t, writer, "response.output_text.annotation.added", map[string]any{
			"item_id": "msg_citations", "output_index": 0, "content_index": 0, "annotation_index": 0,
			"annotation": map[string]any{
				"type": "url_citation", "start_index": 2, "end_index": 2,
				"title": "Broken stream citation", "url": "https://example.com/broken-stream",
			},
		})
		emitSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_citations", "model": "gpt-5.6-test", "status": "completed",
				"output": []any{map[string]any{
					"id": "msg_citations", "type": "message", "role": "assistant", "status": "completed",
					"content": []any{map[string]any{
						"type": "output_text", "text": "Answer.",
						"annotations": []any{
							map[string]any{
								"type": "url_citation", "start_index": 0, "end_index": 6,
								"title": "Valid", "url": "https://example.com/valid",
							},
							map[string]any{
								"type": "url_citation", "start_index": 0, "end_index": 99,
								"title": "Out of range", "url": "https://example.com/out-of-range",
							},
							map[string]any{
								"type": "url_citation", "start_index": 0, "end_index": 1,
								"title": "Invalid URL", "url": "javascript:alert(1)",
							},
						},
					}},
				}},
			},
		})
	}))
	defer server.Close()

	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-5.6-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-5.6-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var text string
	var done *tukamodel.StreamEvent
	var invalidCitations int
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		switch event.Type {
		case tukamodel.EventTextDelta:
			text += event.Delta
		case tukamodel.EventProtocolAnomaly:
			if event.Anomaly == nil || event.Anomaly.Code != tukamodel.ProtocolAnomalyInvalidCitation {
				t.Fatalf("protocol anomaly = %#v", event.Anomaly)
			}
			invalidCitations++
		case tukamodel.EventResponseDone:
			copy := event
			done = &copy
		}
	}
	if text != "Answer." || done == nil {
		t.Fatalf("text = %q, done = %#v", text, done)
	}
	if invalidCitations != 3 {
		t.Fatalf("invalid citation anomalies = %d, want 3", invalidCitations)
	}
	if len(done.Citations) != 1 || done.Citations[0].URL != "https://example.com/valid" {
		t.Fatalf("citations = %#v", done.Citations)
	}
}

func TestResponsesRejectsUnknownHostedTool(t *testing.T) {
	backend := mustBackend(t, Config{
		Model:  "gpt-5.6-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	_, err := backend.toWireRequest(tukamodel.Request{
		Model:       "gpt-5.6-test",
		Messages:    []tukamodel.Message{{Role: "user", Content: "hello"}},
		HostedTools: []tukamodel.HostedToolDefinition{{Type: "unknown"}},
	})
	if contracts.CodeOf(err) != contracts.ErrUnsupportedCapability {
		t.Fatalf("error = %v", err)
	}
}

func TestNativeOpenAIRejectsGrokXSearch(t *testing.T) {
	backend := mustBackend(t, Config{
		Model:  "gpt-5.6-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	_, err := backend.toWireRequest(tukamodel.Request{
		Model:       "gpt-5.6-test",
		Messages:    []tukamodel.Message{{Role: "user", Content: "hello"}},
		HostedTools: []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolXSearch}},
	})
	if contracts.CodeOf(err) != contracts.ErrUnsupportedCapability {
		t.Fatalf("error = %v", err)
	}
}

func TestNativeOpenAIRejectsGrokHostedCodeInterpreter(t *testing.T) {
	backend := mustBackend(t, Config{
		Model:  "gpt-5.6-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	_, err := backend.toWireRequest(tukamodel.Request{
		Model:       "gpt-5.6-test",
		Messages:    []tukamodel.Message{{Role: "user", Content: "hello"}},
		HostedTools: []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolCode}},
	})
	if contracts.CodeOf(err) != contracts.ErrUnsupportedCapability {
		t.Fatalf("error = %v", err)
	}
}

func TestResponsesToleratesMissingItemIDsInCompletedResponse(t *testing.T) {
	reasoningWithID := json.RawMessage(`{"id":"rs_compat","type":"reasoning","summary":[],"encrypted_content":"ciphertext","status":"completed"}`)
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_compat", "model": "gpt-5.6-test"},
		})
		emitSSE(t, writer, "response.output_item.added", map[string]any{
			"output_index": 0,
			"item":         map[string]any{"id": "rs_compat", "type": "reasoning", "summary": []any{}, "status": "in_progress"},
		})
		emitSSE(t, writer, "response.output_item.done", map[string]any{
			"output_index": 0, "item": reasoningWithID,
		})
		emitSSE(t, writer, "response.output_item.added", map[string]any{
			"output_index": 1,
			"item":         map[string]any{"id": "msg_compat", "type": "message", "role": "assistant", "status": "in_progress", "content": []any{}},
		})
		emitSSE(t, writer, "response.output_text.delta", map[string]any{
			"item_id": "msg_compat", "output_index": 1, "delta": "compatible",
		})
		emitSSE(t, writer, "response.output_item.done", map[string]any{
			"output_index": 1,
			"item": map[string]any{
				"id": "msg_compat", "type": "message", "role": "assistant", "status": "completed",
				"content": []any{map[string]any{"type": "output_text", "text": "compatible"}},
			},
		})
		emitSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_compat", "model": "gpt-5.6-test", "status": "completed",
				// Some gateways preserve IDs in incremental events but strip
				// them from these terminal copies.
				"output": []any{
					map[string]any{"type": "reasoning", "summary": []any{}, "encrypted_content": "ciphertext", "status": "completed"},
					map[string]any{
						"type": "message", "role": "assistant", "status": "completed",
						"content": []any{map[string]any{"type": "output_text", "text": "compatible"}},
					},
				},
			},
		})
	}))
	defer server.Close()

	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-5.6-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-5.6-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var done *tukamodel.StreamEvent
	var text string
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		if event.Type == tukamodel.EventTextDelta {
			text += event.Delta
		}
		if event.Type == tukamodel.EventResponseDone {
			copy := event
			done = &copy
		}
	}
	if text != "compatible" || done == nil || len(done.OpaqueItems) != 2 ||
		string(done.OpaqueItems[0]) != string(reasoningWithID) || !bytes.Contains(done.OpaqueItems[1], []byte("msg_compat")) {
		t.Fatalf("text = %q, done = %#v", text, done)
	}
}

func TestResponsesToleratesTerminalOnlyFunctionCallWithoutItemID(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_terminal_tool", "model": "gpt-5.6-test"},
		})
		emitSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_terminal_tool", "model": "gpt-5.6-test", "status": "completed",
				"output": []any{map[string]any{
					"type": "function_call", "call_id": "call_terminal", "name": "lookup", "arguments": `{"q":"x"}`,
				}},
			},
		})
	}))
	defer server.Close()

	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-5.6-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-5.6-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var starts, ends, dones int
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		switch event.Type {
		case tukamodel.EventToolCallStart:
			starts++
		case tukamodel.EventToolCallEnd:
			ends++
			if event.ItemID != "" || event.ToolCall.ID != "call_terminal" || event.ToolCall.Name != "lookup" ||
				string(event.ToolCall.Arguments) != `{"q":"x"}` {
				t.Fatalf("tool event = %#v", event)
			}
		case tukamodel.EventResponseDone:
			dones++
		}
	}
	if starts != 1 || ends != 1 || dones != 1 {
		t.Fatalf("starts/ends/dones = %d/%d/%d", starts, ends, dones)
	}
}

func TestResponsesOmitsContextManagement(t *testing.T) {
	backend := mustBackend(t, Config{
		Model:  "gpt-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	wire, err := backend.toWireRequest(tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	raw, err := json.Marshal(wire)
	if err != nil {
		t.Fatal(err)
	}
	var decoded map[string]any
	if err := json.Unmarshal(raw, &decoded); err != nil {
		t.Fatal(err)
	}
	if _, ok := decoded["context_management"]; ok {
		t.Fatalf("context_management should be omitted, got %#v from %s", decoded["context_management"], raw)
	}
}

func TestResponsesIgnoresLegacyCompactionReplay(t *testing.T) {
	for _, profile := range []ProviderProfile{openAIProfile(), OpenAIOAuthProfile()} {
		backend := mustBackend(t, Config{
			Model: "gpt-test", Profile: &profile, APIKey: func(context.Context) (string, error) { return "fixture", nil },
		})
		req := tukamodel.Request{Model: "gpt-test", Messages: []tukamodel.Message{
			{Role: "user", Content: "earlier user message"},
			{Role: "assistant", RawItems: json.RawMessage(`[{"type":"compaction","id":"legacy","encrypted_content":"old-ciphertext"},{"type":"reasoning","id":"rs_1","encrypted_content":"reasoning-ciphertext"}]`)},
			{Role: "user", Content: "follow-up"},
		}}
		wire, err := backend.toWireRequest(req)
		if err != nil {
			t.Fatal(err)
		}
		raw, err := json.Marshal(wire)
		if err != nil {
			t.Fatal(err)
		}
		if strings.Contains(string(raw), "old-ciphertext") || !strings.Contains(string(raw), "reasoning-ciphertext") ||
			!strings.Contains(string(raw), "earlier user message") {
			t.Fatalf("unexpected continuation request: %s", raw)
		}
		counted, err := backend.PromptInput(req)
		if err != nil || len(counted.Messages) != 3 || counted.Messages[1].OpaqueReplay != 1 {
			t.Fatalf("prompt counting disagrees with replay: %+v, err=%v", counted.Messages, err)
		}
	}
}

func TestResponsesIgnoresUnexpectedCompactionOutput(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "text/event-stream")
		item := map[string]any{"type": "compaction", "id": "legacy", "encrypted_content": "ignored"}
		emitSSE(t, w, "response.output_item.added", map[string]any{"output_index": 0, "item": item})
		emitSSE(t, w, "response.output_item.done", map[string]any{"output_index": 0, "item": item})
		emitSSE(t, w, "response.output_text.delta", map[string]any{
			"item_id": "msg-1", "output_index": 1, "content_index": 0, "delta": "valid answer",
		})
		emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{
			"id": "resp-1", "status": "completed", "output": []any{item, map[string]any{
				"type": "message", "id": "msg-1", "role": "assistant",
				"content": []any{map[string]any{"type": "output_text", "text": "valid answer"}},
			}},
		}})
	}))
	defer server.Close()
	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	turn := streamTurn(t, t.Context(), backend, tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
		Thinking: tukamodel.ThinkingRequest{PreserveItems: true},
	})
	if turn.text != "valid answer" || len(turn.opaque) != 1 || !bytes.Contains(turn.opaque[0], []byte("valid answer")) {
		t.Fatalf("unexpected decoded response: %+v", turn)
	}
}

func TestResponsesDescribesNestedGatewayStreamError(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "error", map[string]any{
			"error": map[string]any{
				"type": "upstream_error", "message": "Upstream request failed",
			},
		})
	}))
	defer server.Close()

	var logs bytes.Buffer
	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-test", Logger: slog.New(slog.NewTextHandler(&logs, nil)),
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	for _, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
		}
	}
	var providerErr *contracts.Error
	if contracts.CodeOf(gotErr) != contracts.ErrUnavailable || !errors.As(gotErr, &providerErr) || !providerErr.Retryable ||
		!strings.Contains(gotErr.Error(), "upstream_error") ||
		!strings.Contains(gotErr.Error(), "Upstream request failed") {
		t.Fatalf("error = %v, code = %s", gotErr, contracts.CodeOf(gotErr))
	}
	if logText := logs.String(); !strings.Contains(logText, "OpenAI stream reported an error") ||
		!strings.Contains(logText, "error_code=upstream_error") ||
		!strings.Contains(logText, `error_message="Upstream request failed"`) ||
		!strings.Contains(logText, "model=gpt-test") {
		t.Fatalf("logs = %q", logText)
	}
}

func TestStreamErrorDetailsNeverProducesBlankDescription(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "error", map[string]any{})
	}))
	defer server.Close()
	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	for _, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
		}
	}
	if !strings.Contains(gotErr.Error(), "provider omitted error details") {
		t.Fatalf("error = %v", gotErr)
	}
}

func TestResponsesCleanEOFIsProtocolError(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_truncated", "model": "gpt-test"},
		})
	}))
	defer server.Close()
	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	for _, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
		}
	}
	if contracts.CodeOf(gotErr) != contracts.ErrProviderProtocol {
		t.Fatalf("error = %v, code = %s", gotErr, contracts.CodeOf(gotErr))
	}
	var providerErr *contracts.Error
	if !errors.As(gotErr, &providerErr) || !providerErr.Retryable {
		t.Fatalf("truncated clean EOF should be retryable: %#v", gotErr)
	}
}

type roundTripFunc func(*http.Request) (*http.Response, error)

func (f roundTripFunc) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

type failingReadCloser struct {
	chunks [][]byte
	err    error
}

func (r *failingReadCloser) Read(p []byte) (int, error) {
	if len(r.chunks) > 0 {
		n := copy(p, r.chunks[0])
		if n < len(r.chunks[0]) {
			r.chunks[0] = r.chunks[0][n:]
		} else {
			r.chunks = r.chunks[1:]
		}
		return n, nil
	}
	return 0, r.err
}

func (r *failingReadCloser) Close() error { return nil }

func TestResponsesMidStreamTransportErrorIsUnavailableAndRetryable(t *testing.T) {
	client := &http.Client{
		Transport: roundTripFunc(func(_ *http.Request) (*http.Response, error) {
			return &http.Response{
				StatusCode: http.StatusOK,
				Header:     http.Header{"Content-Type": []string{"text/event-stream"}},
				Body: &failingReadCloser{
					chunks: [][]byte{
						[]byte("event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_drop\",\"model\":\"gpt-test\"}}\n\n"),
					},
					err: io.ErrUnexpectedEOF,
				},
			}, nil
		}),
	}
	backend := mustBackend(t, Config{
		BaseURL: "https://api.example/v1", Model: "gpt-test", HTTPClient: client,
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	for _, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
		}
	}
	var providerErr *contracts.Error
	if !errors.As(gotErr, &providerErr) || providerErr.Code != contracts.ErrUnavailable || !providerErr.Retryable {
		t.Fatalf("error = %#v, want retryable ErrUnavailable", gotErr)
	}
}

func TestResponsesInvalidUTF8RemainsNonRetryableProtocolError(t *testing.T) {
	client := &http.Client{
		Transport: roundTripFunc(func(_ *http.Request) (*http.Response, error) {
			return &http.Response{
				StatusCode: http.StatusOK,
				Header:     http.Header{"Content-Type": []string{"text/event-stream"}},
				Body: io.NopCloser(bytes.NewReader([]byte{
					'd', 'a', 't', 'a', ':', ' ', 0xff, 0xfe, '\n', '\n',
				})),
			}, nil
		}),
	}
	backend := mustBackend(t, Config{
		BaseURL: "https://api.example/v1", Model: "gpt-test", HTTPClient: client,
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	for _, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
		}
	}
	var providerErr *contracts.Error
	if !errors.As(gotErr, &providerErr) || providerErr.Code != contracts.ErrProviderProtocol || providerErr.Retryable {
		t.Fatalf("error = %#v, want non-retryable ErrProviderProtocol", gotErr)
	}
}

func TestResponsesRetriesMidStreamDisconnectAndTruncatedStream(t *testing.T) {
	var attempts atomic.Int32
	client := &http.Client{
		Transport: roundTripFunc(func(_ *http.Request) (*http.Response, error) {
			attempt := attempts.Add(1)
			switch attempt {
			case 1:
				return &http.Response{
					StatusCode: http.StatusOK,
					Header:     http.Header{"Content-Type": []string{"text/event-stream"}},
					Body: &failingReadCloser{
						chunks: [][]byte{
							[]byte("event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-test\"}}\n\n"),
							[]byte("event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_1\",\"output_index\":0,\"delta\":\"partial1\"}\n\n"),
						},
						err: io.ErrUnexpectedEOF,
					},
				}, nil
			case 2:
				// Clean EOF before response.completed
				return &http.Response{
					StatusCode: http.StatusOK,
					Header:     http.Header{"Content-Type": []string{"text/event-stream"}},
					Body: io.NopCloser(strings.NewReader(
						"event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_2\",\"model\":\"gpt-test\"}}\n\n" +
							"event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_2\",\"output_index\":0,\"delta\":\"partial2\"}\n\n",
					)),
				}, nil
			default:
				return &http.Response{
					StatusCode: http.StatusOK,
					Header:     http.Header{"Content-Type": []string{"text/event-stream"}},
					Body: io.NopCloser(strings.NewReader(
						"event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_3\",\"model\":\"gpt-test\"}}\n\n" +
							"event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_3\",\"output_index\":0,\"delta\":\"recovered\"}\n\n" +
							"event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_3\",\"model\":\"gpt-test\",\"status\":\"completed\",\"output\":[{\"id\":\"msg_3\",\"type\":\"message\",\"role\":\"assistant\",\"status\":\"completed\",\"content\":[{\"type\":\"output_text\",\"text\":\"recovered\"}]}]}}\n\n",
					)),
				}, nil
			}
		}),
	}
	base := mustBackend(t, Config{
		BaseURL: "https://api.example/v1", Model: "gpt-test", HTTPClient: client,
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	retrying, err := resilience.NewRetryBackend(base, resilience.RetryConfig{
		MaxAttempts: 3, InitialBackoff: time.Millisecond, MaxBackoff: time.Millisecond,
		Jitter: func(time.Duration) time.Duration { return 0 },
	})
	if err != nil {
		t.Fatal(err)
	}
	stream, err := retrying.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var resets int
	var text strings.Builder
	var done bool
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatalf("unexpected error after retries: %v", streamErr)
		}
		switch event.Type {
		case tukamodel.EventResponseReset:
			resets++
			text.Reset()
		case tukamodel.EventTextDelta:
			text.WriteString(event.Delta)
		case tukamodel.EventResponseDone:
			done = true
		}
	}
	if attempts.Load() != 3 || resets != 2 || !done || text.String() != "recovered" {
		t.Fatalf("attempts=%d resets=%d done=%v text=%q", attempts.Load(), resets, done, text.String())
	}
}

func TestResponsesIgnoresGatewayKeepaliveEvents(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "keepalive", map[string]any{})
		emitSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_keepalive", "model": "gpt-test"},
		})
		emitSSE(t, writer, "keepalive", map[string]any{})
		emitSSE(t, writer, "response.output_text.delta", map[string]any{
			"item_id": "msg_keepalive", "output_index": 0, "delta": "still streaming",
		})
		emitSSE(t, writer, "keepalive", map[string]any{})
		emitSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_keepalive", "model": "gpt-test", "status": "completed",
				"output": []any{map[string]any{
					"id": "msg_keepalive", "type": "message", "role": "assistant", "status": "completed",
					"content": []any{map[string]any{"type": "output_text", "text": "still streaming"}},
				}},
			},
		})
	}))
	defer server.Close()

	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var text string
	var dones int
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		if event.Type == tukamodel.EventTextDelta {
			text += event.Delta
		}
		if event.Type == tukamodel.EventResponseDone {
			dones++
		}
	}
	if text != "still streaming" || dones != 1 {
		t.Fatalf("text = %q, dones = %d", text, dones)
	}
}

func TestResponsesLogsAndIgnoresOtherUnknownEvents(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_unknown", "model": "gpt-test"},
		})
		emitSSE(t, writer, "gateway.unknown", map[string]any{})
		emitSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_unknown", "model": "gpt-test", "status": "completed", "output": []any{},
			},
		})
	}))
	defer server.Close()

	var logs bytes.Buffer
	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-test", Logger: slog.New(slog.NewTextHandler(&logs, nil)),
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var dones int
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		if event.Type == tukamodel.EventResponseDone {
			dones++
		}
	}
	if dones != 1 {
		t.Fatalf("response done count = %d", dones)
	}
	if logText := logs.String(); !strings.Contains(logText, "unsupported OpenAI stream event ignored") ||
		!strings.Contains(logText, "event_type=gateway.unknown") ||
		!strings.Contains(logText, "model=gpt-test") {
		t.Fatalf("logs = %q", logText)
	}
}

func TestResponsesKeepsFirstConflictingDuplicateFunctionCallID(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_duplicate", "model": "gpt-5.6-test"},
		})
		emitSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_duplicate", "model": "gpt-5.6-test", "status": "completed",
				"output": []any{
					map[string]any{"id": "fc_1", "type": "function_call", "call_id": "call_reused", "name": "lookup", "arguments": `{"q":"first"}`},
					map[string]any{"id": "fc_2", "type": "function_call", "call_id": "call_reused", "name": "lookup", "arguments": `{"q":"different"}`},
				},
			},
		})
	}))
	defer server.Close()

	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-5.6-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-5.6-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	var toolCalls, anomalies, dones int
	for event, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
		}
		switch event.Type {
		case tukamodel.EventToolCallEnd:
			toolCalls++
			if string(event.ToolCall.Arguments) != `{"q":"first"}` {
				t.Fatalf("tool call = %#v", event.ToolCall)
			}
		case tukamodel.EventProtocolAnomaly:
			anomalies++
		case tukamodel.EventResponseDone:
			dones++
		}
	}
	if gotErr != nil || toolCalls != 1 || anomalies != 1 || dones != 1 {
		t.Fatalf("error = %v, toolCalls/anomalies/dones = %d/%d/%d", gotErr, toolCalls, anomalies, dones)
	}
}

func TestResponsesToleratesItemIDOutputIndexMismatch(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_item_mismatch", "model": "gpt-5.6-test"},
		})
		emitSSE(t, writer, "response.output_item.added", map[string]any{
			"output_index": 0,
			"item": map[string]any{
				"id": "fc_mismatch", "type": "function_call", "call_id": "call_mismatch",
				"name": "lookup", "arguments": "",
			},
		})
		emitSSE(t, writer, "response.function_call_arguments.delta", map[string]any{
			"item_id": "fc_mismatch", "output_index": 1, "delta": `{"q":"x"}`,
		})
		emitSSE(t, writer, "response.function_call_arguments.done", map[string]any{
			"item_id": "fc_mismatch", "output_index": 1, "arguments": `{"q":"x"}`,
		})
		emitSSE(t, writer, "response.output_item.done", map[string]any{
			"output_index": 1,
			"item": map[string]any{
				"id": "fc_mismatch", "type": "function_call", "call_id": "call_mismatch",
				"name": "lookup", "arguments": `{"q":"x"}`,
			},
		})
		emitSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_item_mismatch", "model": "gpt-5.6-test", "status": "completed",
				"output": []any{map[string]any{
					"type": "function_call", "call_id": "call_mismatch", "name": "lookup", "arguments": `{"q":"x"}`,
				}},
			},
		})
	}))
	defer server.Close()

	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-5.6-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-5.6-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	var toolCalls, dones int
	for event, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
		}
		if event.Type == tukamodel.EventToolCallEnd {
			toolCalls++
		}
		if event.Type == tukamodel.EventResponseDone {
			dones++
		}
	}
	if gotErr != nil || toolCalls != 1 || dones != 1 {
		t.Fatalf("error = %v, toolCalls/dones = %d/%d", gotErr, toolCalls, dones)
	}
}

func TestContextOverflowStatusIsBudgetExceeded(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		http.Error(writer, `{"error":{"message":"maximum context length exceeded","code":"context_length_exceeded"}}`, http.StatusBadRequest)
	}))
	defer server.Close()
	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	_, err := backend.Stream(context.Background(), tukamodel.Request{
		Model: "gpt-test", Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
	})
	var providerErr *contracts.Error
	if !errors.As(err, &providerErr) || providerErr.Code != contracts.ErrBudgetExceeded || providerErr.Retryable {
		t.Fatalf("error = %#v", err)
	}
}

func TestClassifyErrorCodeMapsContextOverflow(t *testing.T) {
	if got := classifyErrorCode("context_length_exceeded"); got != contracts.ErrBudgetExceeded {
		t.Fatalf("code = %s, want budget_exceeded", got)
	}
	if isContextOverflowMessage("invalid_request", "rate limited") {
		t.Fatal("unrelated errors must not look like overflow")
	}
}

func TestExplicitCacheBreakpointIsDisabled(t *testing.T) {
	backend := mustBackend(t, Config{
		Model:  "gpt-5.6-terra",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	capabilities, err := backend.Capabilities(context.Background(), "gpt-5.6-terra")
	if err != nil {
		t.Fatal(err)
	}
	if capabilities.ExplicitCacheControl {
		t.Fatal("OpenAI backend must not advertise explicit cache breakpoints")
	}
	wire, err := backend.toWireRequest(tukamodel.Request{
		Model: "gpt-5.6-terra",
		Messages: []tukamodel.Message{{
			Role: "system", Content: "stable prefix", CacheBreakpoint: true,
		}},
	})
	if err != nil {
		t.Fatal(err)
	}
	raw, err := json.Marshal(wire)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(raw), "prompt_cache_breakpoint") {
		t.Fatalf("unsupported request contains an explicit cache breakpoint: %s", raw)
	}
}

func assertMessageContentType(t *testing.T, raw any, role, contentType string) {
	t.Helper()
	item := raw.(map[string]any)
	content := item["content"].([]any)
	if item["type"] != "message" || item["role"] != role || len(content) != 1 ||
		content[0].(map[string]any)["type"] != contentType {
		t.Errorf("message = %#v, want role=%q content type=%q", item, role, contentType)
	}
}

func emitSSE(t *testing.T, writer http.ResponseWriter, eventType string, fields map[string]any) {
	t.Helper()
	fields["type"] = eventType
	raw, err := json.Marshal(fields)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = fmt.Fprintf(writer, "event: %s\ndata: %s\n\n", eventType, raw)
}

func TestResponseInputItemsEncodesLocalMediaAsDataURI(t *testing.T) {
	const hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	const uri = "tuka-media://" + hash
	profiles := []ProviderProfile{GrokProfile(), openAIProfile(), DeepSeekProfile()}
	for _, profile := range profiles {
		p := profile
		backend := mustBackend(t, Config{
			BaseURL: "https://api.example/v1", Model: "local-media-test",
			APIKey:  func(context.Context) (string, error) { return "k", nil },
			Profile: &p,
			MediaReader: func(_ context.Context, got string) ([]byte, string, error) {
				if got != uri {
					t.Fatalf("unexpected media uri %q", got)
				}
				return []byte("png-bytes"), "image/png", nil
			},
		})
		items, err := backend.responseInputItems(context.Background(), tukamodel.Message{
			Role: "user", Content: "see",
			Images: []tukamodel.ImageInput{{URL: uri, MIMEType: "image/png"}},
		})
		if err != nil {
			t.Fatal(err)
		}
		raw, err := json.Marshal(items)
		if err != nil {
			t.Fatal(err)
		}
		if !strings.Contains(string(raw), "data:image/png;base64,cG5nLWJ5dGVz") {
			t.Fatalf("base64 data URI missing from %s request: %s", p.ID, raw)
		}
	}
}

func TestResponsesClosesTextBeforeHostedSearchAndStartsNewTextAfter(t *testing.T) {
	for _, omitPreambleDone := range []bool{false, true} {
		name := "with_output_item_done"
		if omitPreambleDone {
			name = "without_output_item_done"
		}
		t.Run(name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
				writer.Header().Set("Content-Type", "text/event-stream")
				emitSSE(t, writer, "response.created", map[string]any{
					"response": map[string]any{"id": "resp_interleaved", "model": "grok-4.7-build-fast"},
				})
				emitSSE(t, writer, "response.reasoning_summary_text.delta", map[string]any{
					"item_id": "rs_1", "output_index": 0, "delta": "先整理已知数据。",
				})
				emitSSE(t, writer, "response.output_item.done", map[string]any{
					"output_index": 0,
					"item":         map[string]any{"id": "rs_1", "type": "reasoning", "status": "completed"},
				})
				emitSSE(t, writer, "response.output_item.added", map[string]any{
					"output_index": 1,
					"item":         map[string]any{"id": "msg_1", "type": "message", "role": "assistant", "status": "in_progress", "content": []any{}},
				})
				emitSSE(t, writer, "response.output_text.delta", map[string]any{
					"item_id": "msg_1", "output_index": 1, "delta": "先补几条来源。",
				})
				if !omitPreambleDone {
					emitSSE(t, writer, "response.output_item.done", map[string]any{
						"output_index": 1,
						"item": map[string]any{
							"id": "msg_1", "type": "message", "role": "assistant", "status": "completed",
							"content": []any{map[string]any{"type": "output_text", "text": "先补几条来源。", "annotations": []any{}}},
						},
					})
				}
				emitSSE(t, writer, "response.web_search_call.in_progress", map[string]any{
					"item_id": "ws_1", "output_index": 2,
				})
				emitSSE(t, writer, "response.web_search_call.completed", map[string]any{
					"item_id": "ws_1", "output_index": 2,
				})
				emitSSE(t, writer, "response.output_item.added", map[string]any{
					"output_index": 3,
					"item": map[string]any{
						"id": "ctc_1", "type": "custom_tool_call", "call_id": "xs_call_1",
						"name": "x_keyword_search", "status": "in_progress",
					},
				})
				emitSSE(t, writer, "response.output_item.done", map[string]any{
					"output_index": 3,
					"item": map[string]any{
						"id": "ctc_1", "type": "custom_tool_call", "call_id": "xs_call_1",
						"name": "x_keyword_search", "status": "completed",
					},
				})
				emitSSE(t, writer, "response.output_item.added", map[string]any{
					"output_index": 4,
					"item":         map[string]any{"id": "msg_2", "type": "message", "role": "assistant", "status": "in_progress", "content": []any{}},
				})
				emitSSE(t, writer, "response.output_text.delta", map[string]any{
					"item_id": "msg_2", "output_index": 4, "delta": "最终对比结果如下。",
				})
				emitSSE(t, writer, "response.output_item.done", map[string]any{
					"output_index": 4,
					"item": map[string]any{
						"id": "msg_2", "type": "message", "role": "assistant", "status": "completed",
						"content": []any{map[string]any{"type": "output_text", "text": "最终对比结果如下。", "annotations": []any{}}},
					},
				})
				emitSSE(t, writer, "response.completed", map[string]any{
					"response": map[string]any{
						"id": "resp_interleaved", "model": "grok-4.7-build-fast", "status": "completed",
						"output": []any{
							map[string]any{
								"id": "msg_1", "type": "message", "role": "assistant", "status": "completed",
								"content": []any{map[string]any{"type": "output_text", "text": "先补几条来源。", "annotations": []any{}}},
							},
							map[string]any{
								"id": "msg_2", "type": "message", "role": "assistant", "status": "completed",
								"content": []any{map[string]any{"type": "output_text", "text": "最终对比结果如下。", "annotations": []any{}}},
							},
						},
					},
				})
			}))
			defer server.Close()

			grokProfile := GrokProfile()
			backend := mustBackend(t, Config{
				BaseURL: server.URL, Model: "grok-4.7-build-fast",
				APIKey:  func(context.Context) (string, error) { return "fixture", nil },
				Profile: &grokProfile,
			})
			stream, err := backend.Stream(context.Background(), tukamodel.Request{
				Model:    "grok-4.7-build-fast",
				Messages: []tukamodel.Message{{Role: "user", Content: "compare"}},
				HostedTools: []tukamodel.HostedToolDefinition{
					{Type: tukamodel.HostedToolWebSearch},
					{Type: tukamodel.HostedToolXSearch},
				},
			})
			if err != nil {
				t.Fatal(err)
			}

			var seq []string
			for event, streamErr := range stream {
				if streamErr != nil {
					t.Fatal(streamErr)
				}
				switch event.Type {
				case tukamodel.EventThinkingStart, tukamodel.EventThinkingEnd,
					tukamodel.EventTextStart, tukamodel.EventTextEnd:
					seq = append(seq, string(event.Type))
				case tukamodel.EventTextDelta:
					seq = append(seq, "text:"+event.Delta)
				case tukamodel.EventHostedToolStatus:
					seq = append(seq, fmt.Sprintf("hosted:%s:%s:%s", event.HostedTool.Name, event.HostedTool.CallID, event.HostedTool.Status))
				}
			}
			want := []string{
				"thinking_start",
				"thinking_end",
				"text_start",
				"text:先补几条来源。",
				"text_end",
				"hosted:web_search:ws_1:in_progress",
				"hosted:web_search:ws_1:completed",
				"hosted:x_search:ctc_1:in_progress",
				"hosted:x_search:ctc_1:completed",
				"text_start",
				"text:最终对比结果如下。",
				"text_end",
			}
			if strings.Join(seq, "|") != strings.Join(want, "|") {
				t.Fatalf("event sequence =\n  %v\nwant\n  %v", seq, want)
			}
		})
	}
}

func TestResponsesLateHostedToolCompletionDoesNotSplitOpenText(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_late_ws", "model": "gpt-5.6-test"},
		})
		emitSSE(t, writer, "response.web_search_call.in_progress", map[string]any{
			"item_id": "ws_1", "output_index": 0,
		})
		emitSSE(t, writer, "response.output_text.delta", map[string]any{
			"item_id": "msg_1", "output_index": 1, "delta": "See [the ",
		})
		emitSSE(t, writer, "response.web_search_call.completed", map[string]any{
			"item_id": "ws_1", "output_index": 0,
		})
		emitSSE(t, writer, "response.output_text.delta", map[string]any{
			"item_id": "msg_1", "output_index": 1, "delta": "source](https://example.com).",
		})
		emitSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_late_ws", "model": "gpt-5.6-test", "status": "completed",
				"output": []any{
					map[string]any{
						"id": "msg_1", "type": "message", "role": "assistant", "status": "completed",
						"content": []any{map[string]any{"type": "output_text", "text": "See [the source](https://example.com).", "annotations": []any{}}},
					},
				},
			},
		})
	}))
	defer server.Close()

	backend := mustBackend(t, Config{
		BaseURL: server.URL, Model: "gpt-5.6-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model:       "gpt-5.6-test",
		Messages:    []tukamodel.Message{{Role: "user", Content: "search"}},
		HostedTools: []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}},
	})
	if err != nil {
		t.Fatal(err)
	}

	textStarts, textEnds := 0, 0
	var text strings.Builder
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		switch event.Type {
		case tukamodel.EventTextStart:
			textStarts++
		case tukamodel.EventTextEnd:
			textEnds++
		case tukamodel.EventTextDelta:
			text.WriteString(event.Delta)
		}
	}
	if textStarts != 1 || textEnds != 1 || text.String() != "See [the source](https://example.com)." {
		t.Fatalf("textStarts=%d textEnds=%d text=%q", textStarts, textEnds, text.String())
	}
}

func mustBackend(t *testing.T, config Config) *Backend {
	t.Helper()
	backend, err := New(config)
	if err != nil {
		t.Fatal(err)
	}
	return backend
}

func TestPromptInputDoesNotTokenizeEncryptedReplay(t *testing.T) {
	backend := mustBackend(t, Config{APIKey: func(context.Context) (string, error) { return "fixture", nil }})
	var estimator contextusage.Estimator
	var previous contextusage.Estimate
	for _, encrypted := range []string{"short", strings.Repeat("encrypted", 5000)} {
		req := tukamodel.Request{Messages: []tukamodel.Message{{Role: "assistant", Content: "answer", RawItems: json.RawMessage(`[
			{"type":"reasoning","id":"rs_1","encrypted_content":"provisional"},
			{"type":"reasoning","id":"rs_1","encrypted_content":"` + encrypted + `"}
		]`)}}}
		projected, err := backend.PromptInput(req)
		if err != nil {
			t.Fatal(err)
		}
		est := estimator.Measure(t.Context(), projected)
		if est.Reserve != 128 || previous.Local != 0 && est != previous {
			t.Fatalf("encrypted replay length or provisional snapshot changed estimate: %+v", est)
		}
		previous = est
	}
}

func TestJSONResponseFormatRespectsProviderProfile(t *testing.T) {
	for _, profile := range []ProviderProfile{openAIProfile(), OpenAIOAuthProfile(), DeepSeekProfile(), GrokProfile()} {
		t.Run(profile.DisplayName+"/"+profile.ID+fmt.Sprint(profile.ForceStoreFalse), func(t *testing.T) {
			b := mustBackend(t, Config{APIKey: func(context.Context) (string, error) { return "fixture", nil }, Profile: &profile})
			for _, mime := range []string{"application/json", ""} {
				wire, err := b.toWireRequest(tukamodel.Request{
					Model: "fixture", Messages: []tukamodel.Message{{Role: "user", Content: "Return JSON"}}, ResponseMIMEType: mime,
				})
				if err != nil {
					t.Fatal(err)
				}
				raw, err := marshalStreamingRequest(wire)
				if err != nil {
					t.Fatal(err)
				}
				var body struct {
					Text struct {
						Format struct{ Type string }
					}
				}
				if err := json.Unmarshal(raw, &body); err != nil {
					t.Fatal(err)
				}
				want := ""
				if profile.ID == "openai" && !profile.ForceStoreFalse && mime != "" {
					want = "json_object"
				}
				if body.Text.Format.Type != want {
					t.Fatalf("MIME=%q format=%q want=%q", mime, body.Text.Format.Type, want)
				}
			}
		})
	}
}

func TestStreamIdleTimeout(t *testing.T) {
	const timeout = 400 * time.Millisecond
	for _, silent := range []bool{false, true} {
		name := "active"
		if silent {
			name = "silent"
		}
		t.Run(name, func(t *testing.T) {
			synctest.Test(t, func(t *testing.T) {
				client := &http.Client{Transport: roundTripFunc(func(r *http.Request) (*http.Response, error) {
					_ = r.Body.Close()
					reader, writer := io.Pipe()
					go func() {
						defer func() { _ = writer.CloseWithError(r.Context().Err()) }()
						for range 5 {
							if _, err := io.WriteString(writer, ": heartbeat\n\n"); err != nil {
								return
							}
							if silent {
								<-r.Context().Done()
								return
							}
							select {
							case <-time.After(100 * time.Millisecond):
							case <-r.Context().Done():
								return
							}
						}
						_, _ = io.WriteString(writer, "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"fixture\",\"output\":[]}}\n\n")
					}()
					return &http.Response{
						StatusCode: http.StatusOK, Body: reader,
						Header: http.Header{"Content-Type": {"text/event-stream"}},
					}, nil
				})}
				backend := mustBackend(t, Config{
					Model: "fixture", BaseURL: "https://fixture.invalid", HTTPClient: client,
					APIKey: func(context.Context) (string, error) { return "fixture", nil },
				})
				ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
				defer cancel()
				started := time.Now()
				stream, err := backend.Stream(ctx, tukamodel.Request{
					Model: "fixture", RequestTimeout: timeout,
					Messages: []tukamodel.Message{{Role: "user", Content: "hello"}},
				})
				if err != nil {
					t.Fatal(err)
				}
				var done bool
				for event, streamErr := range stream {
					if streamErr != nil {
						err = streamErr
						break
					}
					done = done || event.Type == tukamodel.EventResponseDone
				}
				if silent {
					var providerErr *contracts.Error
					if done || !errors.As(err, &providerErr) || providerErr.Code != contracts.ErrTimeout || ctx.Err() != nil {
						t.Fatalf("done=%v stream error=%v parent error=%v", done, err, ctx.Err())
					}
				} else if !done || err != nil || time.Since(started) <= timeout {
					t.Fatalf("done=%v stream error=%v elapsed=%v", done, err, time.Since(started))
				}
			})
		})
	}
}

func TestToolChoiceNonePreservesToolsAndHostedTools(t *testing.T) {
	for _, profile := range []ProviderProfile{openAIProfile(), OpenAIOAuthProfile(), DeepSeekProfile(), GrokProfile()} {
		t.Run(profile.DisplayName+"/"+profile.ID+fmt.Sprint(profile.ForceStoreFalse), func(t *testing.T) {
			backend := mustBackend(t, Config{
				BaseURL: "https://example.invalid",
				Model:   "gpt-5.6-test",
				APIKey:  func(context.Context) (string, error) { return "fixture", nil },
				Profile: &profile,
			})
			baseReq := tukamodel.Request{
				Model:       "gpt-5.6-test",
				Messages:    []tukamodel.Message{{Role: "user", Content: "summarize"}},
				HostedTools: []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}},
				Tools:       []tukamodel.ToolDefinition{{Name: "Read", Parameters: json.RawMessage(`{"type":"object"}`)}},
			}

			autoWire, err := backend.toWireRequest(baseReq)
			if err != nil {
				t.Fatal(err)
			}
			autoRaw, err := marshalStreamingRequest(autoWire)
			if err != nil {
				t.Fatal(err)
			}
			var autoPayload map[string]any
			if err := json.Unmarshal(autoRaw, &autoPayload); err != nil {
				t.Fatal(err)
			}
			if _, present := autoPayload["tool_choice"]; present {
				t.Fatalf("default ToolChoiceAuto should omit tool_choice, got %#v", autoPayload["tool_choice"])
			}

			noneReq := baseReq
			noneReq.ToolChoice = tukamodel.ToolChoiceNone
			noneWire, err := backend.toWireRequest(noneReq)
			if err != nil {
				t.Fatal(err)
			}
			noneRaw, err := marshalStreamingRequest(noneWire)
			if err != nil {
				t.Fatal(err)
			}
			var nonePayload map[string]any
			if err := json.Unmarshal(noneRaw, &nonePayload); err != nil {
				t.Fatal(err)
			}
			if nonePayload["tool_choice"] != "none" {
				t.Fatalf("tool_choice = %#v, want \"none\"", nonePayload["tool_choice"])
			}
			tools, _ := nonePayload["tools"].([]any)
			if len(tools) != 2 {
				t.Fatalf("expected hosted web_search + Read function preserved, got %#v", nonePayload["tools"])
			}
		})
	}
}

func TestResponsesOrderedReplay(t *testing.T) {
	for _, profile := range []ProviderProfile{openAIProfile(), OpenAIOAuthProfile()} {
		t.Run(fmt.Sprintf("oauth=%v", profile.ForceStoreFalse), func(t *testing.T) {
			b := mustBackend(t, Config{Profile: &profile, APIKey: func(context.Context) (string, error) { return "fixture", nil }})
			// The reasoning is only available at completion, after the calls.
			// The first phase is only available in item.added, and the final
			// message has no text deltas.
			w := httptest.NewRecorder()
			emitSSE(t, w, "response.output_item.added", map[string]any{"output_index": 0, "item": json.RawMessage(`{"type":"message","id":"m0","role":"assistant","phase":"commentary","content":[]}`)})
			emitSSE(t, w, "response.output_text.delta", map[string]any{"output_index": 0, "item_id": "m0", "delta": "检查中"})
			output := []json.RawMessage{
				json.RawMessage(`{"type":"message","id":"m0","role":"assistant","content":[{"type":"output_text","text":"检查中"}]}`),
				json.RawMessage(`{"type":"reasoning","id":"r","encrypted_content":"cipher","summary":[]}`),
				json.RawMessage(`{"type":"function_call","id":"f1","call_id":"c1","name":"lookup","arguments":"{}"}`),
				json.RawMessage(`{"type":"message","id":"m1","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"完成"}]}`),
				json.RawMessage(`{"type":"function_call","id":"f2","call_id":"c2","name":"lookup","arguments":"{}"}`),
			}
			for _, index := range []int{2, 4} {
				emitSSE(t, w, "response.output_item.done", map[string]any{"output_index": index, "item": output[index]})
			}
			emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{"id": "resp", "status": "completed", "output": output}})
			msg := tukamodel.Message{Role: "assistant"}
			for e, err := range b.decode(t.Context(), func() {}, w.Result(), "", "", "", true, false) {
				if err != nil {
					t.Fatal(err)
				}
				switch e.Type {
				case tukamodel.EventTextDelta:
					msg.Content += e.Delta
				case tukamodel.EventToolCallEnd:
					msg.ToolCalls = append(msg.ToolCalls, *e.ToolCall)
				case tukamodel.EventResponseDone:
					msg.RawItems, err = json.Marshal(e.OpaqueItems)
					if err != nil {
						t.Fatal(err)
					}
				}
			}
			if msg.Content != "检查中完成" || len(msg.ToolCalls) != 2 {
				t.Fatalf("decoded content = %+v", msg)
			}
			msg.SourceNote = "sources"
			msg.Content += msg.SourceNote
			projected, err := b.PromptInput(tukamodel.Request{Messages: []tukamodel.Message{msg}})
			if err != nil {
				t.Fatal(err)
			}
			if got := projected.Messages[0]; got.OpaqueReplay != 1 || got.Content != msg.Content || len(got.ToolCalls) != 2 || len(got.ReplayText) != 0 {
				t.Fatalf("double-counted replay: %+v", got)
			}
			wire, err := b.toWireRequest(tukamodel.Request{Messages: []tukamodel.Message{
				msg,
				{Role: "tool", ToolCallID: "c2", Content: "second"},
				{Role: "tool", ToolCallID: "c1", Content: "first"},
			}})
			if err != nil {
				t.Fatal(err)
			}
			raw, err := json.Marshal(wire.Input.OfInputItemList)
			if err != nil {
				t.Fatal(err)
			}
			var input []struct {
				Type, Phase      string
				EncryptedContent string `json:"encrypted_content"`
				CallID           string `json:"call_id"`
				Content          []struct{ Text string }
			}
			if err := json.Unmarshal(raw, &input); err != nil {
				t.Fatal(err)
			}
			if len(input) != 8 || input[0].Phase != "commentary" || input[0].Content[0].Text != "检查中" ||
				input[1].Type != "reasoning" || input[1].EncryptedContent != "cipher" ||
				input[2].Type != "function_call" || input[2].CallID != "c1" || input[3].Phase != "final_answer" || input[3].Content[0].Text != "完成" ||
				input[4].Type != "function_call" || input[4].CallID != "c2" ||
				input[5].Type != "function_call_output" || input[5].CallID != "c1" ||
				input[6].Type != "function_call_output" || input[6].CallID != "c2" ||
				input[7].Type != "message" || input[7].Content[0].Text != "sources" {
				t.Fatalf("unexpected replay: %s", raw)
			}
			// Dropping a call during history normalization must not revive it.
			msg.ToolCalls = msg.ToolCalls[1:]
			items, err := b.responseInputItems(t.Context(), msg)
			if err != nil {
				t.Fatal(err)
			}
			if len(items) != 5 || items[3].OfFunctionCall == nil || items[3].OfFunctionCall.CallID != "c2" {
				t.Fatalf("unexpected filtered replay: %v", items)
			}
		})
	}
}

func TestResponsesParallelResultReplay(t *testing.T) {
	for _, p := range []ProviderProfile{openAIProfile(), OpenCodeGoProfile(), ThirdPartyResponsesProfile(testConnection), DeepSeekProfile(), GrokProfile()} {
		t.Run(p.ID, func(t *testing.T) {
			var n int
			client := &http.Client{Transport: roundTripFunc(func(r *http.Request) (*http.Response, error) {
				n++
				w := httptest.NewRecorder()
				w.Header().Set("Content-Type", "text/event-stream")
				if n == 1 {
					// A gateway may complete the last call first.
					calls := []json.RawMessage{
						json.RawMessage(`{"type":"function_call","id":"f1","call_id":"a","name":"lookup","arguments":"{}","extra_content":{"google":{"thought_signature":"fixture-sig"}}}`),
						json.RawMessage(`{"type":"function_call","id":"f2","call_id":"b","name":"lookup","arguments":"{}"}`),
						json.RawMessage(`{"type":"function_call","id":"f3","call_id":"c","name":"lookup","arguments":"{}"}`),
					}
					emitSSE(t, w, "response.output_item.done", map[string]any{"output_index": 2, "item": calls[2]})
					emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{"status": "completed", "output": calls}})
					return w.Result(), nil
				}
				var req struct {
					Input []struct {
						Type   string
						CallID string `json:"call_id"`
						Output json.RawMessage
						Extra  json.RawMessage `json:"extra_content"`
					}
				}
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil || len(req.Input) != 7 {
					t.Fatalf("request: %+v, err=%v", req, err)
				}
				for i, id := range []string{"a", "b", "c"} {
					call, result := req.Input[i+1], req.Input[i+4]
					if call.Type != "function_call" || call.CallID != id || result.Type != "function_call_output" || result.CallID != id {
						t.Errorf("wrong call/result pair %d: %+v %+v", i, call, result)
					}
					if strings.Contains(string(call.Extra), "fixture-sig") != (p.isGateway() && i == 0) {
						t.Errorf("signature on %s: %s", id, call.Extra)
					}
					switch id {
					case "a":
						var media []struct {
							Type, Text string
							Image      string `json:"image_url"`
						}
						if json.Unmarshal(result.Output, &media) != nil || len(media) != 2 || media[0].Type != "input_text" || media[0].Text != `{"value":"first"}` || media[1].Type != "input_image" || media[1].Image != "data:image/png;base64,aW1hZ2U=" {
							t.Errorf("tool output: %s", result.Output)
						}
					case "b":
						if !strings.Contains(string(result.Output), "failed") {
							t.Errorf("error lost: %s", result.Output)
						}
					case "c":
						if !strings.Contains(string(result.Output), "aborted") {
							t.Errorf("missing abort: %s", result.Output)
						}
					}
				}
				emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{"status": "completed", "output": []any{}}})
				return w.Result(), nil
			})}
			model := p.FixedModel
			if model == "" {
				model = "fixture"
			}
			b := mustBackend(t, Config{Profile: &p, BaseURL: "https://gateway.invalid/v1", Model: model, HTTPClient: client, APIKey: func(context.Context) (string, error) { return "fixture", nil }})
			bridge := &adkbridge.Bridge{Backend: b, DefaultModel: model, Thinking: tukamodel.ThinkingRequest{PreserveItems: true}}
			req := &adkmodel.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("start", genai.RoleUser)}}
			for resp, err := range bridge.GenerateContent(t.Context(), req, false) {
				if err != nil {
					t.Fatal(err)
				}
				if !resp.Partial {
					req.Contents = append(req.Contents, resp.Content)
				}
			}
			req.Contents = append(req.Contents, &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{
				{FunctionResponse: &genai.FunctionResponse{ID: "b", Name: "lookup", Response: map[string]any{"error": "failed"}}},
				{FunctionResponse: &genai.FunctionResponse{ID: "a", Name: "lookup", Response: map[string]any{"value": "first"}, Parts: []*genai.FunctionResponsePart{genai.NewFunctionResponsePartFromBytes([]byte("image"), "image/png")}}},
				{FunctionResponse: &genai.FunctionResponse{ID: "a", Name: "lookup", Response: map[string]any{"value": "duplicate"}}},
			}})
			for _, err := range bridge.GenerateContent(t.Context(), req, false) {
				if err != nil {
					t.Fatal(err)
				}
			}
			if n != 2 {
				t.Fatalf("requests=%d", n)
			}
		})
	}
}

func TestHostedReplaySnapshotIdentity(t *testing.T) {
	previous := json.RawMessage(`{"type":"web_search_call","id":"ws","encrypted_content":"first","action":{"type":"search","sources":[{"url":"https://example.com/one"}]}}`)
	for _, other := range []json.RawMessage{
		json.RawMessage(`{"type":"web_search_call","id":"other"}`),
		json.RawMessage(`{"type":"code_interpreter_call","id":"ws"}`),
	} {
		if merged := mergeReplaySnapshots(previous, other); !bytes.Equal(merged, other) {
			t.Fatalf("cross-item state: %s", merged)
		}
	}
	raw, _ := json.Marshal([]json.RawMessage{previous, json.RawMessage(`{"type":"web_search_call","id":"ws","encrypted_content":"second","action":{"type":"search","query":"final"}}`)})
	b := Backend{profile: openAIProfile()}
	items, err := b.responseInputItems(t.Context(), tukamodel.Message{Role: "assistant", RawItems: raw})
	if err != nil {
		t.Fatal(err)
	}
	got, _ := json.Marshal(items)
	if len(items) != 1 || !strings.Contains(string(got), "https://example.com/one") || !strings.Contains(string(got), "final") || !strings.Contains(string(got), "second") || strings.Contains(string(got), "first") {
		t.Fatalf("bad replay: %s", got)
	}
}

func TestResponsesToolFileReplay(t *testing.T) {
	msg := tukamodel.Message{Role: "tool", ToolCallID: "c", Content: "{}", ToolMedia: []tukamodel.ToolMedia{{MIMEType: "application/pdf", Name: "report.pdf", Data: []byte("pdf")}}}
	b := Backend{profile: openAIProfile()}
	items, err := b.responseInputItems(t.Context(), msg)
	if err != nil {
		t.Fatal(err)
	}
	raw, _ := json.Marshal(items)
	if !strings.Contains(string(raw), `"type":"input_file"`) || !strings.Contains(string(raw), "report.pdf") || !strings.Contains(string(raw), "data:application/pdf;base64,cGRm") {
		t.Fatalf("file missing: %s", raw)
	}
	b.profile = DeepSeekProfile()
	if _, err = b.responseInputItems(t.Context(), msg); contracts.CodeOf(err) != contracts.ErrUnsupportedCapability {
		t.Fatalf("expected unsupported file, got %v", err)
	}
}
