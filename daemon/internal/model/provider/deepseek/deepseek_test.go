package deepseek

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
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
	if DefaultModel != "deepseek-flash" || capabilities.Protocol != tukamodel.ProtocolOpenAIResponses ||
		!capabilities.Streaming || !capabilities.ToolCalls || capabilities.Thinking != tukamodel.Supported ||
		capabilities.MaxContextTokens != DefaultMaxContextTokens || capabilities.Continuation != "client_items" ||
		capabilities.ThinkingReplay != "plain_text_items" || capabilities.CacheWriteUsage {
		t.Fatalf("default=%q capabilities=%#v", DefaultModel, capabilities)
	}
}

func TestFlashIsTheOnlyModel(t *testing.T) {
	type wireRequest struct {
		Model string          `json:"model"`
		Input json.RawMessage `json:"input"`
	}
	requests := make(chan wireRequest, 3)
	server := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/models" {
			_, _ = fmt.Fprint(w, `{"data":[{"id":"deepseek-pro"},{"id":"deepseek-flash","context_window":1048576,"max_output_tokens":393216,"effort":{"supported_levels":["high","max"],"default_level":"high"}}]}`)
			return
		}
		var wire wireRequest
		if err := json.NewDecoder(r.Body).Decode(&wire); err != nil {
			t.Errorf("decode request: %v", err)
			return
		}
		select {
		case requests <- wire:
		default:
			t.Error("unexpected extra upstream request")
		}
		w.Header().Set("Content-Type", "text/event-stream")
		emitDeepSeekSSE(t, w, "response.completed", map[string]any{
			"response": map[string]any{"id": "resp_flash", "model": DefaultModel, "status": "completed"},
		})
	}))
	defer server.Close()

	backend, err := New(Config{
		BaseURL: server.URL, HTTPClient: server.Client(),
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	models, err := backend.DiscoverModels(t.Context())
	if err != nil || len(models) != 1 || models[0].ID != "deepseek-flash" || models[0].TokenLimits.Context != 1048576 || models[0].TokenLimits.Output != 393216 || len(models[0].Capabilities.ThinkingLevels) != 3 {
		t.Fatalf("models = %+v, err = %v; want only deepseek-flash", models, err)
	}
	for _, tc := range []struct {
		name      string
		model     string
		images    []tukamodel.ImageInput
		wantImage string
	}{
		{name: "text defaults to Flash"},
		{name: "inline image uses Flash", model: DefaultModel, images: []tukamodel.ImageInput{{Data: []byte("png-bytes"), MIMEType: "image/png"}}, wantImage: "data:image/png;base64,cG5nLWJ5dGVz"},
		{name: "image URL uses Flash", model: DefaultModel, images: []tukamodel.ImageInput{{URL: "https://example.com/cat.png", MIMEType: "image/png"}}, wantImage: "https://example.com/cat.png"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			stream, err := backend.Stream(t.Context(), tukamodel.Request{
				Model:    tc.model,
				Messages: []tukamodel.Message{{Role: "user", Content: tc.name, Images: tc.images}},
			})
			if err != nil {
				t.Fatal(err)
			}
			for _, eventErr := range stream {
				if eventErr != nil {
					t.Fatal(eventErr)
				}
			}
			select {
			case wire := <-requests:
				if wire.Model != "deepseek-flash" {
					t.Errorf("wire model = %q, want deepseek-flash", wire.Model)
				}
				input := string(wire.Input)
				if got := strings.Contains(input, `"type":"input_image"`); got != (tc.wantImage != "") || !strings.Contains(input, tc.wantImage) {
					t.Errorf("wire input = %s, want image %q", input, tc.wantImage)
				}
			default:
				t.Fatal("no upstream request captured")
			}
		})
	}
	for _, model := range []string{"deepseek-v4-pro", "deepseek-v4-flash-vision-exp"} {
		_, err := backend.Stream(t.Context(), tukamodel.Request{Model: model})
		if contracts.CodeOf(err) != contracts.ErrInvalidArgument {
			t.Errorf("Stream(%q) error = %v, want invalid argument", model, err)
		}
	}
	if len(requests) != 0 {
		t.Fatal("non-Flash request reached the upstream")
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
					searchReplay = item["id"] == "ws_1" && item["results"] != nil && item["action"] != nil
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
			"action":  map[string]any{"type": "search", "query": "latest information"},
			"results": []any{map[string]any{"url": "https://example.com/fixture"}},
		}
		emitDeepSeekSSE(t, writer, "response.output_item.done", map[string]any{"output_index": 0, "item": reasoningItem})
		emitDeepSeekSSE(t, writer, "response.output_item.done", map[string]any{"output_index": 1, "item": searchItem})
		emitDeepSeekSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": fmt.Sprintf("resp_%d", call), "model": DefaultModel, "status": "completed",
				"output": []any{
					reasoningItem, map[string]any{"type": "web_search_call", "id": "ws_1", "status": "completed"},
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
		BaseURL: server.URL, HTTPClient: server.Client(),
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	request := tukamodel.Request{
		Model: DefaultModel, PromptCacheKey: "must-be-omitted",
		Messages:    []tukamodel.Message{{Role: "user", Content: "请搜索最新信息"}},
		HostedTools: []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}},
		Thinking:    tukamodel.ThinkingRequest{Level: tukamodel.ThinkingHigh, Summary: true, PreserveItems: true},
	}
	var replay json.RawMessage
	for attempt := 1; attempt <= 2; attempt++ {
		if len(replay) > 0 {
			request.Messages = []tukamodel.Message{{Role: "assistant", RawItems: replay}, {Role: "user", Content: "继续"}}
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
			case tukamodel.EventThinkingDelta:
				thinking.WriteString(event.Delta)
			case tukamodel.EventTextDelta:
				text.WriteString(event.Delta)
			case tukamodel.EventHostedToolStatus:
				hostedStatus = event.HostedTool != nil && event.HostedTool.Name == "web_search"
			case tukamodel.EventResponseDone:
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

func TestPromptInputCountsPlaintextReasoningReplay(t *testing.T) {
	backend, err := New(Config{APIKey: func(context.Context) (string, error) { return "fixture", nil }})
	if err != nil {
		t.Fatal(err)
	}
	reasoning := strings.Repeat(" replayed reasoning", 1500)
	request := tukamodel.Request{Model: DefaultModel, Messages: []tukamodel.Message{{
		Role: "assistant", Content: "answer",
		RawItems: json.RawMessage(`[
			{"type":"reasoning","id":"rs_1","content":[{"type":"reasoning_text","text":"stale"}]},
			{"type":"reasoning","id":"rs_1","content":[{"type":"reasoning_text","text":"` + reasoning + `"}]}
		]`),
	}}}
	projected, err := backend.PromptInput(request)
	if err != nil {
		t.Fatal(err)
	}
	msg := projected.Messages[0]
	if !slices.Equal(msg.ReplayText, []string{reasoning}) || msg.OpaqueReplay != 0 || len(msg.RawItems) != 0 || len(request.Messages[0].RawItems) == 0 {
		t.Fatal("expected only the final plaintext reasoning item in the accounting projection")
	}
	var estimator contextusage.Estimator
	if got := estimator.Measure(t.Context(), projected); got.BudgetUsed() < 3000 || got.Reserve != 0 {
		t.Fatalf("reasoning replay not counted as plaintext: %+v", got)
	}
}
