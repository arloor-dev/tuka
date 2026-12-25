package openairesponses

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/model"
)

const testConnection = "responses-0123456789abcdef0123456789abcdef"

func TestThirdPartyCatalog(t *testing.T) {
	entries, err := thirdPartyModels([]byte(`{"data":[
 {"id":"vision","input_modalities":["image"],"context_window":1048576,"max_output_tokens":393216,"asi_request_policy":{"reasoning_efforts":["low","high","max","none"],"default_reasoning_effort":"high"}},
 {"id":"org/X~1:free","pricing":{"prompt":"0"},"reasoning":{"supported_efforts":["minimal","none"],"mandatory":true},"top_provider":{"max_completion_tokens":100}},
 {"id":"inferred","supported_parameters":["tools","reasoning_effort"]},
 {"id":"empty","reasoning":{"supported_efforts":[]},"supported_parameters":["tools","reasoning"]},
 {"id":"gpt-6"},{"id":"bad","supported_parameters":["reasoning"]},{"id":"doubao-seedream-5.5"},{"id":"y:batch"},null,{}, {"id":"gpt-6"}]}`))
	if err != nil || len(entries) != 5 {
		t.Fatalf("%v %v", entries, err)
	}
	if !*entries[0].SupportsImages || entries[0].AdvertisedDefaultThinking != "high" || entries[0].TokenLimits.Context != 1048576 || !slices.Equal(entries[0].Capabilities.ThinkingLevels, []model.ThinkingLevel{"off", "low", "high", "max"}) {
		t.Fatal(entries[0])
	}
	if entries[1].ID != "org/X~1:free" || entries[1].TokenLimits.Output != 100 || !slices.Equal(entries[1].Capabilities.ThinkingLevels, []model.ThinkingLevel{"minimal"}) || !entries[2].InferredLevels || len(entries[3].Capabilities.ThinkingLevels)+len(entries[4].Capabilities.ThinkingLevels) != 0 {
		t.Fatal(entries)
	}
}
func TestThirdPartyWire(t *testing.T) {
	b := Backend{profile: ThirdPartyResponsesProfile(testConnection)}
	for _, level := range []model.ThinkingLevel{"auto", "off", "minimal", "low", "medium", "high", "xhigh", "max"} {
		req := model.Request{Model: "org/X:free", Messages: []model.Message{{Role: "system", Content: "hello"}}, Store: true}
		req.Thinking.Level = level
		req.Thinking.PreserveItems = true
		wire, err := b.toWireRequest(req)
		if err != nil {
			t.Fatal(err)
		}
		raw, err := marshalStreamingRequest(wire)
		if err != nil {
			t.Fatal(err)
		}
		var obj map[string]any
		json.Unmarshal(raw, &obj)
		include, _ := obj["include"].([]any)
		if obj["store"] != false || obj["stream"] != true || len(include) != 1 || include[0] != "reasoning.encrypted_content" || obj["input"].([]any)[0].(map[string]any)["role"] != "developer" {
			t.Fatal(string(raw))
		}
		if level == "auto" {
			if obj["reasoning"] != nil {
				t.Fatal(string(raw))
			}
		} else if effort, _ := model.MapThinking("openai", level, false); obj["reasoning"].(map[string]any)["effort"] != effort {
			t.Fatal(string(raw))
		}
	}
}

func TestThirdPartyErrorsAndOrigin(t *testing.T) {
	for _, status := range []int{307, 400, 429, 200} {
		t.Run(fmt.Sprint(status), func(t *testing.T) {
			var requests atomic.Int32
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				requests.Add(1)
				if r.URL.Path != "/api/v1/responses" || r.Header.Get("Authorization") != "Bearer fixture-only" || r.Header.Get("session_id") != "" || r.Header.Get("x-opencode-session") != "" || r.Header.Get("X-Client-Request-Id") != "" {
					t.Error("unexpected path or header")
				}
				if status == 307 {
					w.Header().Set("Location", "/unexpected")
				}
				if status == 200 {
					w.Header().Set("Content-Type", "text/event-stream")
					fmt.Fprint(w, "event: error\ndata: {\"type\":\"error\",\"message\":\"private-upstream\"}\n\n")
					return
				}
				http.Error(w, "private-upstream fixture-only", status)
			}))
			defer srv.Close()
			var logs bytes.Buffer
			p := ThirdPartyResponsesProfile(testConnection)
			b := mustBackend(t, Config{Profile: &p, BaseURL: srv.URL + "/api/v1/", Model: "org/x", Logger: slog.New(slog.NewTextHandler(&logs, nil)), APIKey: func(context.Context) (string, error) { return "fixture-only", nil }})
			req := model.Request{RequestID: "client-only", Messages: []model.Message{{Role: "user", Content: "hello"}}, Thinking: model.ThinkingRequest{Level: model.ThinkingLow}}
			stream, err := b.Stream(t.Context(), req)
			if err == nil {
				for _, streamErr := range stream {
					if streamErr != nil {
						err = streamErr
					}
				}
			}
			if err == nil || requests.Load() != 1 {
				t.Fatal("missing error or unexpected retry/redirect")
			}
			for _, s := range []string{"private-upstream", "fixture-only"} {
				if strings.Contains(logs.String()+err.Error(), s) {
					t.Fatal("upstream error or credential exposed")
				}
			}
			var e *contracts.Error
			if !errors.As(err, &e) || (status == 429 && !e.Retryable) || (status == 400 && (e.Retryable || !strings.Contains(e.Message, "自动"))) {
				t.Fatal("wrong retry or recovery advice")
			}
			req.Messages = []model.Message{{Role: "assistant", ReplayProvider: "responses-" + strings.Repeat("b", 32), RawItems: json.RawMessage(`[{"type":"reasoning","encrypted_content":"opaque"}]`)}}
			if _, err = b.Stream(t.Context(), req); err == nil || requests.Load() != 1 {
				t.Fatal("cross-connection replay not rejected before send")
			}
		})
	}
}

func TestThirdPartyLargeMixedCatalog(t *testing.T) {
	var raw strings.Builder
	raw.WriteString(`{"models":[{"id":"private","visibility":"hide"},{"id":"video","architecture":{"output_modalities":["video"]}},{"id":"bad","context_length":"huge"},{"slug":"only","supported_reasoning_levels":[{"effort":"none"},{"effort":"high"}],"reasoning":{"mandatory":true}},{"id":"disabled","reasoning":{"supported_efforts":["none","low"],"default_enabled":false,"default_effort":"low"}}`)
	for i := range 600 {
		fmt.Fprintf(&raw, `,{"id":"org/%d:free","pricing":{},"supported_parameters":["tools","reasoning"],"reasoning":{"supported_efforts":null},"architecture":{"input_modalities":["video"]}}`, i)
	}
	raw.WriteString(`]}`)
	options, err := thirdPartyModels([]byte(raw.String()))
	if err != nil || len(options) != 602 || !slices.Equal(options[0].Capabilities.ThinkingLevels, []model.ThinkingLevel{"high"}) || options[1].AdvertisedDefaultThinking != "off" || !options[601].InferredLevels || *options[601].SupportsImages {
		t.Fatal("unexpected capability projection")
	}
}

func TestThirdPartyHostedWebSearch(t *testing.T) {
	webSearchItem := json.RawMessage(`{"id":"ws_tp_1","type":"web_search_call","status":"completed","action":{"type":"search","query":"kimi code","sources":[{"type":"url","url":"https://example.com/kimi"}]}}`)
	var captured struct {
		Include []string         `json:"include"`
		Tools   []map[string]any `json:"tools"`
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if err := json.NewDecoder(r.Body).Decode(&captured); err != nil {
			t.Errorf("decode request: %v", err)
		}
		w.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, w, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_tp_search", "model": "kimi-code"},
		})
		emitSSE(t, w, "response.output_item.added", map[string]any{
			"output_index": 0,
			"item":         map[string]any{"id": "ws_tp_1", "type": "web_search_call", "status": "in_progress"},
		})
		emitSSE(t, w, "response.web_search_call.in_progress", map[string]any{
			"item_id": "ws_tp_1", "output_index": 0,
		})
		emitSSE(t, w, "response.web_search_call.searching", map[string]any{
			"item_id": "ws_tp_1", "output_index": 0,
		})
		emitSSE(t, w, "response.web_search_call.completed", map[string]any{
			"item_id": "ws_tp_1", "output_index": 0,
		})
		emitSSE(t, w, "response.output_item.done", map[string]any{
			"output_index": 0, "item": webSearchItem,
		})
		emitSSE(t, w, "response.output_text.delta", map[string]any{
			"item_id": "msg_tp_1", "output_index": 1, "delta": "Kimi result.",
		})
		emitSSE(t, w, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_tp_search", "model": "kimi-code", "status": "completed",
				"output": []any{
					webSearchItem,
					map[string]any{
						"id": "msg_tp_1", "type": "message", "role": "assistant", "status": "completed",
						"content": []any{map[string]any{"type": "output_text", "text": "Kimi result.", "annotations": []any{}}},
					},
				},
			},
		})
	}))
	defer srv.Close()

	p := ThirdPartyResponsesProfile(testConnection)
	b := mustBackend(t, Config{
		Profile: &p, BaseURL: srv.URL + "/v1", Model: "kimi-code",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := b.Stream(t.Context(), model.Request{
		Model:       "kimi-code",
		Messages:    []model.Message{{Role: "user", Content: "search kimi"}},
		Thinking:    model.ThinkingRequest{PreserveItems: true},
		HostedTools: []model.HostedToolDefinition{{Type: model.HostedToolWebSearch}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var done *model.StreamEvent
	var statuses []string
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		if event.Type == model.EventHostedToolStatus && event.HostedTool != nil {
			statuses = append(statuses, event.HostedTool.Name+":"+event.HostedTool.Status)
		}
		if event.Type == model.EventResponseDone {
			copy := event
			done = &copy
		}
	}
	if len(captured.Tools) != 1 || captured.Tools[0]["type"] != "web_search" {
		t.Fatalf("tools = %#v", captured.Tools)
	}
	if slices.Contains(captured.Include, "web_search_call.action.sources") {
		t.Fatalf("third-party should not force web_search_call.action.sources include: %v", captured.Include)
	}
	if !slices.Equal(statuses, []string{"web_search:in_progress", "web_search:searching", "web_search:completed"}) {
		t.Fatalf("statuses = %v", statuses)
	}
	if done == nil || len(done.SearchSources) != 1 || done.SearchSources[0].URL != "https://example.com/kimi" {
		t.Fatalf("done = %#v", done)
	}
	rawItems, err := json.Marshal(done.OpaqueItems)
	if err != nil {
		t.Fatal(err)
	}
	wire, err := b.toWireRequest(model.Request{
		Model: "kimi-code",
		Messages: []model.Message{
			{Role: "assistant", ReplayProvider: testConnection, Content: "Kimi result.", RawItems: rawItems},
			{Role: "user", Content: "follow up"},
		},
		HostedTools: []model.HostedToolDefinition{{Type: model.HostedToolWebSearch}},
	})
	if err != nil {
		t.Fatal(err)
	}
	rawWire, err := json.Marshal(wire)
	if err != nil || strings.Count(string(rawWire), `"type":"web_search_call"`) != 1 {
		t.Fatalf("replay wire = %s err = %v", string(rawWire), err)
	}

	for _, bad := range []model.HostedToolDefinition{
		{Type: model.HostedToolXSearch},
		{Type: model.HostedToolCode},
		{Type: "unknown"},
		{Type: model.HostedToolWebSearch, EnableImageSearch: true},
		{Type: model.HostedToolWebSearch, EnableImageUnderstanding: true},
	} {
		if _, err := b.toWireRequest(model.Request{
			Model:       "kimi-code",
			Messages:    []model.Message{{Role: "user", Content: "hi"}},
			HostedTools: []model.HostedToolDefinition{bad},
		}); err == nil {
			t.Fatalf("expected error for unsupported third-party hosted tool %+v", bad)
		}
	}
}
