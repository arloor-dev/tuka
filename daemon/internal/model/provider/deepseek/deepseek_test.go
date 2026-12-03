package deepseek

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"

	tukemodel "github.com/arloor/tuka/daemon/internal/model"
)

func TestDefaultsAndCapabilities(t *testing.T) {
	backend, err := New(Config{
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	capabilities, err := backend.Capabilities(context.Background(), DefaultModel)
	if err != nil {
		t.Fatal(err)
	}
	if DefaultModel != "deepseek-v4-flash" || capabilities.Protocol != tukemodel.ProtocolOpenAIResponses ||
		DefaultVisionModel != "deepseek-v4-flash-vision-exp" ||
		!capabilities.Streaming || !capabilities.ToolCalls || capabilities.Thinking != tukemodel.Supported ||
		capabilities.MaxContextTokens != DefaultMaxContextTokens || capabilities.Continuation != "client_items" ||
		capabilities.ThinkingReplay != "plain_text_items" || capabilities.CacheWriteUsage {
		t.Fatalf("default=%q vision=%q capabilities=%#v", DefaultModel, DefaultVisionModel, capabilities)
	}
}

func TestImageInputSwitchesToVisionModel(t *testing.T) {
	var gotModel string
	server := httptest.NewTLSServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		var wire map[string]any
		if err := json.NewDecoder(request.Body).Decode(&wire); err != nil {
			t.Errorf("decode request: %v", err)
			return
		}
		gotModel, _ = wire["model"].(string)
		writer.Header().Set("Content-Type", "text/event-stream")
		emitDeepSeekSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_vision", "model": DefaultVisionModel, "status": "in_progress"},
		})
		emitDeepSeekSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_vision", "model": DefaultVisionModel, "status": "completed",
				"output": []any{
					map[string]any{"id": "msg_1", "type": "message", "role": "assistant", "status": "completed", "content": []any{map[string]any{"type": "output_text", "text": "图里是一只猫。", "annotations": []any{}}}},
				},
				"usage": map[string]any{"input_tokens": 20, "output_tokens": 8, "total_tokens": 28},
			},
		})
	}))
	defer server.Close()

	backend, err := New(Config{
		BaseURL: server.URL, Model: DefaultModel, HTTPClient: server.Client(),
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}

	stream, err := backend.Stream(context.Background(), tukemodel.Request{
		Model: DefaultModel,
		Messages: []tukemodel.Message{{
			Role:    "user",
			Content: "描述这张图片",
			Images:  []tukemodel.ImageInput{{Data: []byte("png-bytes"), MIMEType: "image/png"}},
		}},
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, eventErr := range stream {
		if eventErr != nil {
			t.Fatal(eventErr)
		}
	}
	if gotModel != DefaultVisionModel {
		t.Fatalf("model = %q, want %q", gotModel, DefaultVisionModel)
	}

	gotModel = ""
	stream, err = backend.Stream(context.Background(), tukemodel.Request{
		Model: DefaultModel,
		Messages: []tukemodel.Message{
			{Role: "user", Content: "先聊文字"},
			{Role: "assistant", Content: "好"},
			{Role: "user", Content: "再看这张图", Images: []tukemodel.ImageInput{{URL: "https://example.com/cat.png", MIMEType: "image/png"}}},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, eventErr := range stream {
		if eventErr != nil {
			t.Fatal(eventErr)
		}
	}
	if gotModel != DefaultVisionModel {
		t.Fatalf("mid-conversation model = %q, want %q", gotModel, DefaultVisionModel)
	}

	gotModel = ""
	stream, err = backend.Stream(context.Background(), tukemodel.Request{
		Model:    DefaultModel,
		Messages: []tukemodel.Message{{Role: "user", Content: "只发文字"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	for event, eventErr := range stream {
		if eventErr != nil {
			t.Fatal(eventErr)
		}
		_ = event
	}
	if gotModel != DefaultModel {
		t.Fatalf("text-only model = %q, want %q", gotModel, DefaultModel)
	}
}

func TestResponsesRequestDecodingAndStatelessReplay(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewTLSServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		call := calls.Add(1)
		if request.URL.Path != "/responses" {
			t.Errorf("path = %q, want /responses", request.URL.Path)
		}
		var wire map[string]any
		if err := json.NewDecoder(request.Body).Decode(&wire); err != nil {
			t.Errorf("decode request: %v", err)
			return
		}
		for _, unsupported := range []string{"store", "include", "prompt_cache_key", "context_management"} {
			if _, exists := wire[unsupported]; exists {
				t.Errorf("DeepSeek request unexpectedly contains %s: %#v", unsupported, wire[unsupported])
			}
		}
		reasoning, _ := wire["reasoning"].(map[string]any)
		if reasoning["effort"] != "high" {
			t.Errorf("reasoning = %#v", reasoning)
		}
		if _, exists := reasoning["summary"]; exists {
			t.Errorf("DeepSeek reasoning summary must be omitted: %#v", reasoning)
		}
		tools, _ := wire["tools"].([]any)
		if len(tools) != 1 || tools[0].(map[string]any)["type"] != "web_search" {
			t.Errorf("hosted tools = %#v", tools)
		}
		if call == 2 {
			input, _ := wire["input"].([]any)
			var reasoningReplay, searchReplay bool
			for _, raw := range input {
				item, _ := raw.(map[string]any)
				switch item["type"] {
				case "reasoning":
					reasoningReplay = item["id"] == "rs_1" && len(item["content"].([]any)) == 1
				case "web_search_call":
					searchReplay = item["id"] == "ws_1"
				}
			}
			if !reasoningReplay || !searchReplay {
				t.Errorf("missing stateless replay items: %#v", input)
			}
		}

		writer.Header().Set("Content-Type", "text/event-stream")
		emitDeepSeekSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": fmt.Sprintf("resp_%d", call), "model": DefaultModel, "status": "in_progress"},
		})
		emitDeepSeekSSE(t, writer, "response.output_item.added", map[string]any{
			"output_index": 0, "item": map[string]any{"id": "rs_1", "type": "reasoning", "content": []any{}, "status": "in_progress"},
		})
		emitDeepSeekSSE(t, writer, "response.reasoning_text.delta", map[string]any{
			"item_id": "rs_1", "output_index": 0, "delta": "需要搜索最新信息。",
		})
		emitDeepSeekSSE(t, writer, "response.web_search_call.searching", map[string]any{
			"item_id": "ws_1", "output_index": 1,
		})
		emitDeepSeekSSE(t, writer, "response.output_text.delta", map[string]any{
			"item_id": "msg_1", "output_index": 2, "delta": "搜索完成。",
		})
		reasoningItem := map[string]any{
			"id": "rs_1", "type": "reasoning", "status": "completed",
			"content": []any{map[string]any{"type": "reasoning_text", "text": "需要搜索最新信息。"}},
		}
		searchItem := map[string]any{
			"id": "ws_1", "type": "web_search_call", "status": "completed",
			"action": map[string]any{"type": "search", "query": "latest information"},
		}
		emitDeepSeekSSE(t, writer, "response.output_item.done", map[string]any{"output_index": 0, "item": reasoningItem})
		emitDeepSeekSSE(t, writer, "response.output_item.done", map[string]any{"output_index": 1, "item": searchItem})
		emitDeepSeekSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": fmt.Sprintf("resp_%d", call), "model": DefaultModel, "status": "completed",
				"output": []any{
					reasoningItem, searchItem,
					map[string]any{"id": "msg_1", "type": "message", "role": "assistant", "status": "completed", "content": []any{map[string]any{"type": "output_text", "text": "搜索完成。", "annotations": []any{}}}},
				},
				"usage": map[string]any{
					"input_tokens": 30, "output_tokens": 10, "total_tokens": 40,
					"input_tokens_details":  map[string]any{"cached_tokens": 5},
					"output_tokens_details": map[string]any{"reasoning_tokens": 4},
				},
			},
		})
	}))
	defer server.Close()

	backend, err := New(Config{
		BaseURL: server.URL, Model: DefaultModel, HTTPClient: server.Client(),
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	request := tukemodel.Request{
		Model: DefaultModel, PromptCacheKey: "must-be-omitted",
		Messages:    []tukemodel.Message{{Role: "user", Content: "请搜索最新信息"}},
		HostedTools: []tukemodel.HostedToolDefinition{{Type: tukemodel.HostedToolWebSearch}},
		Thinking:    tukemodel.ThinkingRequest{Level: tukemodel.ThinkingHigh, Summary: true, PreserveItems: true},
	}
	var replay json.RawMessage
	for attempt := 1; attempt <= 2; attempt++ {
		if len(replay) > 0 {
			request.Messages = []tukemodel.Message{{Role: "assistant", RawItems: replay}, {Role: "user", Content: "继续"}}
		}
		stream, streamErr := backend.Stream(context.Background(), request)
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		var thinking, text strings.Builder
		var hostedStatus bool
		for event, eventErr := range stream {
			if eventErr != nil {
				t.Fatal(eventErr)
			}
			switch event.Type {
			case tukemodel.EventThinkingDelta:
				thinking.WriteString(event.Delta)
			case tukemodel.EventTextDelta:
				text.WriteString(event.Delta)
			case tukemodel.EventHostedToolStatus:
				hostedStatus = event.HostedTool != nil && event.HostedTool.Name == "web_search"
			case tukemodel.EventResponseDone:
				replay, _ = json.Marshal(event.OpaqueItems)
			}
		}
		if thinking.String() != "需要搜索最新信息。" || text.String() != "搜索完成。" || !hostedStatus {
			t.Fatalf("thinking=%q text=%q hosted=%v", thinking.String(), text.String(), hostedStatus)
		}
		var replayItems []json.RawMessage
		if json.Unmarshal(replay, &replayItems) != nil || len(replayItems) != 2 {
			t.Fatalf("replay = %s", replay)
		}
	}
}

func emitDeepSeekSSE(t *testing.T, writer http.ResponseWriter, eventType string, fields map[string]any) {
	t.Helper()
	fields["type"] = eventType
	payload, err := json.Marshal(fields)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = fmt.Fprintf(writer, "event: %s\ndata: %s\n\n", eventType, payload)
}

func TestRejectsInsecureBaseURL(t *testing.T) {
	_, err := New(Config{
		BaseURL: "http://deepseek.invalid",
		APIKey:  func(context.Context) (string, error) { return "fixture", nil },
	})
	if err == nil {
		t.Fatal("expected insecure DeepSeek base URL to be rejected")
	}
}
