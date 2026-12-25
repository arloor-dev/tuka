package openairesponses

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/model"
)

func TestGatewayParallelSignatures(t *testing.T) {
	for _, p := range []ProviderProfile{OpenCodeGoProfile(), ThirdPartyResponsesProfile(testConnection)} {
		t.Run(p.ID, func(t *testing.T) {
			b := Backend{profile: p}
			w := httptest.NewRecorder()
			// Exercise all three locations for gateway metadata. Completions
			// arrive out of order and some terminal copies omit earlier fields.
			emitSSE(t, w, "response.output_item.added", map[string]any{"output_index": 0, "item": json.RawMessage(`{"type":"function_call","id":"f1","call_id":"c1","name":"lookup","extra_content":{"google":{"thought_signature":"early","ignored":true}}}`)})
			output := []json.RawMessage{
				json.RawMessage(`{"type":"function_call","id":"f1","call_id":"c1","name":"lookup","arguments":"{}"}`),
				json.RawMessage(`{"type":"function_call","call_id":"c2","name":"lookup","arguments":"{}","thought_signature":"late","untrusted":"drop"}`),
				json.RawMessage(`{"type":"function_call","id":"f3","call_id":"c3","name":"lookup","arguments":"{}"}`),
			}
			emitSSE(t, w, "response.output_item.done", map[string]any{"output_index": 2, "item": json.RawMessage(`{"type":"function_call","id":"f3","call_id":"c3","name":"lookup","arguments":"{}","thoughtSignature":"middle"}`)})
			emitSSE(t, w, "response.output_item.done", map[string]any{"output_index": 1, "item": json.RawMessage(`{"type":"function_call","id":"f2","call_id":"c2","name":"lookup","arguments":"{}"}`)})
			emitSSE(t, w, "response.output_item.done", map[string]any{"output_index": 0, "item": output[0]})
			emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{"status": "completed", "output": output[1:]}})
			msg := model.Message{Role: "assistant", ReplayProvider: p.ID}
			for e, err := range b.decode(t.Context(), func() {}, w.Result(), "", "", "", false, false) {
				if err != nil {
					t.Fatal(err)
				}
				switch e.Type {
				case model.EventToolCallEnd:
					msg.ToolCalls = append(msg.ToolCalls, *e.ToolCall)
				case model.EventResponseDone:
					msg.RawItems, err = json.Marshal(e.OpaqueItems)
					if err != nil {
						t.Fatal(err)
					}
				}
			}
			if len(msg.ToolCalls) != 3 || strings.Contains(string(msg.RawItems), "arguments") || strings.Contains(string(msg.RawItems), "untrusted") || strings.Contains(string(msg.RawItems), "ignored") {
				t.Fatalf("unexpected replay state: %+v", msg)
			}
			msg.ToolCalls[0].Arguments = json.RawMessage(`{"updated":true}`)
			for _, filter := range []bool{false, true} {
				if filter {
					msg.ToolCalls = slices.Delete(msg.ToolCalls, 1, 2)
				}
				projected, err := b.PromptInput(model.Request{Messages: []model.Message{msg}})
				if err != nil {
					t.Fatal(err)
				}
				if got := projected.Messages[0]; got.OpaqueReplay != len(msg.ToolCalls) || len(got.ReplayText) != 0 {
					t.Fatalf("wrong signature budget: %+v", got)
				}
				items, err := b.responseInputItems(t.Context(), msg)
				if err != nil {
					t.Fatal(err)
				}
				raw, err := json.Marshal(items)
				if err != nil {
					t.Fatal(err)
				}
				var got []map[string]any
				if err := json.Unmarshal(raw, &got); err != nil {
					t.Fatal(err)
				}
				last := len(got) - 1
				if len(got) != len(msg.ToolCalls) || got[0]["call_id"] != "c1" || !strings.Contains(fmt.Sprint(got[0]["extra_content"]), "thought_signature:early") ||
					got[last]["call_id"] != "c3" || got[last]["thoughtSignature"] != "middle" || got[last]["arguments"] != `{"updated":true}` ||
					(!filter && (got[1]["call_id"] != "c2" || got[1]["thought_signature"] != "late")) ||
					(filter && (strings.Contains(string(raw), "late") || strings.Contains(string(raw), "c2"))) {
					t.Fatalf("filter=%v, replay=%s", filter, raw)
				}
			}
		})
	}
}

func TestGatewayMixedReasoningSnapshots(t *testing.T) {
	for _, p := range []ProviderProfile{OpenCodeGoProfile(), ThirdPartyResponsesProfile(testConnection)} {
		t.Run(p.ID, func(t *testing.T) {
			b := Backend{profile: p}
			w := httptest.NewRecorder()
			emitSSE(t, w, "response.output_item.done", map[string]any{"output_index": 0, "item": json.RawMessage(`{"type":"reasoning","id":"r","status":"completed","encrypted_content":"cipher","summary":[],"extension":"keep"}`)})
			emitSSE(t, w, "response.reasoning_text.delta", map[string]any{"output_index": 1, "delta": "private"})
			emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{"status": "completed", "output": json.RawMessage(`[
                {"type":"reasoning","summary":[{"type":"summary_text","text":"summary"}]},
                {"type":"reasoning","content":[{"type":"reasoning_text","text":"private"}]},
                {"type":"reasoning","content":[{"type":"reasoning_text","text":"private"}]}
            ]`)}})
			msg := model.Message{Role: "assistant", ReplayProvider: p.ID}
			var visible []string
			for e, err := range b.decode(t.Context(), func() {}, w.Result(), "", "", "", false, false) {
				if err != nil {
					t.Fatal(err)
				}
				if e.Type == model.EventThinkingDelta {
					visible = append(visible, e.Delta)
				}
				if e.Type == model.EventResponseDone {
					msg.RawItems, err = json.Marshal(e.OpaqueItems)
					if err != nil {
						t.Fatal(err)
					}
				}
			}
			if !slices.Equal(visible, []string{"private", "summary"}) {
				t.Fatalf("unexpected thinking delta %q", visible)
			}
			req := model.Request{Messages: []model.Message{msg}}
			projected, err := b.PromptInput(req)
			if err != nil {
				t.Fatal(err)
			}
			if m := projected.Messages[0]; m.OpaqueReplay != 1 || !slices.Equal(m.ReplayText, []string{"summary", "private", "private"}) {
				t.Fatalf("wrong replay budget: %+v", m)
			}
			wire, err := b.toWireRequest(req)
			if err != nil {
				t.Fatal(err)
			}
			raw, err := json.Marshal(wire.Input.OfInputItemList)
			if err != nil {
				t.Fatal(err)
			}
			var items []map[string]any
			if err := json.Unmarshal(raw, &items); err != nil {
				t.Fatal(err)
			}
			if len(items) != 3 || items[0]["id"] != "r" || items[0]["encrypted_content"] != "cipher" || items[0]["extension"] != "keep" || items[0]["status"] != nil || !strings.Contains(fmt.Sprint(items[0]["summary"]), "summary_text") {
				t.Fatalf("lost reasoning: %s", raw)
			}
		})
	}
}

func TestGatewayEncryptedIncludeNegotiation(t *testing.T) {
	for _, p := range []ProviderProfile{OpenCodeGoProfile(), ThirdPartyResponsesProfile(testConnection)} {
		t.Run(p.ID, func(t *testing.T) {
			var attempts []string
			client := &http.Client{Transport: roundTripFunc(func(r *http.Request) (*http.Response, error) {
				var req struct {
					Model   string
					Include []string
					Input   json.RawMessage
				}
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
					t.Fatal(err)
				}
				if !strings.Contains(string(req.Input), "replayed-signature") {
					t.Fatal("retry dropped historical signature")
				}
				attempts = append(attempts, req.Model+":"+strings.Join(req.Include, ","))
				w := httptest.NewRecorder()
				switch {
				case req.Model == "other":
					http.Error(w, `{"error":{"param":"reasoning.effort","code":"unsupported_value","message":"unsupported effort"}}`, 400)
				case req.Model == "reject" || len(req.Include) > 0:
					http.Error(w, `{"error":{"param":"include[0]","code":"unsupported_value","message":"unknown include"}}`, 400)
				default:
					w.Header().Set("Content-Type", "text/event-stream")
					emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{"status": "completed", "output": []any{}}})
				}
				return w.Result(), nil
			})}
			b := mustBackend(t, Config{Profile: &p, BaseURL: "https://gateway.invalid/v1", Model: "fixture", HTTPClient: client, APIKey: func(context.Context) (string, error) { return "fixture", nil }})
			for _, id := range []string{"fixture", "fixture", "other", "reject"} {
				req := model.Request{Model: id, Thinking: model.ThinkingRequest{PreserveItems: true}, Messages: []model.Message{
					{Role: "assistant", ReplayProvider: p.ID, RawItems: json.RawMessage(`[{"type":"reasoning","encrypted_content":"replayed-signature"}]`)},
					{Role: "user", Content: "continue"},
				}}
				stream, err := b.Stream(t.Context(), req)
				if (err == nil) != (id == "fixture") {
					t.Fatalf("model=%s error=%v", id, err)
				}
				if err == nil {
					for _, err := range stream {
						if err != nil {
							t.Fatal(err)
						}
					}
				}
			}
			want := []string{"fixture:reasoning.encrypted_content", "fixture:", "fixture:", "other:reasoning.encrypted_content", "reject:reasoning.encrypted_content", "reject:"}
			if !slices.Equal(attempts, want) {
				t.Fatalf("attempts=%q want=%q", attempts, want)
			}
		})
	}
}

func TestRejectsEncryptedInclude(t *testing.T) {
	for _, tc := range []struct {
		body   string
		reject bool
	}{
		{`{"error":{"message":"Unknown parameter: 'include'."}}`, true},
		{`{"error":{"param":"include","code":"unsupported_parameter"}}`, true},
		{`{"detail":[{"type":"extra_forbidden","loc":["body","include"]}]}`, true},
		{`{"error":{"message":"Unsupported values include max and high"}}`, false},
		{`{"error":{"param":"input","message":"Unsupported 'include' in input message"}}`, false},
		{`{"error":{"message":"Invalid request"}}`, false},
		{`{"detail":[{"type":"extra_forbidden","loc":["body","tools",0,"include"]}]}`, false},
	} {
		if rejectsGatewayParameter([]byte(tc.body), "include") != tc.reject {
			t.Errorf("wrong include negotiation for %s", tc.body)
		}
	}
}

func TestGatewayThinkingDisplay(t *testing.T) {
	for _, p := range []ProviderProfile{ThirdPartyResponsesProfile(testConnection), OpenCodeGoProfile()} {
		t.Run(p.ID, func(t *testing.T) {
			b := Backend{profile: p}
			w := httptest.NewRecorder()
			emitSSE(t, w, "response.reasoning_summary_text.delta", map[string]any{"output_index": 0, "item_id": "r0", "delta": " "})
			emitSSE(t, w, "response.reasoning_text.delta", map[string]any{"output_index": 0, "item_id": "r0", "delta": "stream"})
			emitSSE(t, w, "response.reasoning_summary_text.delta", map[string]any{"output_index": 0, "item_id": "r0", "delta": "duplicate"})
			emitSSE(t, w, "response.reasoning_text.delta", map[string]any{"output_index": 0, "item_id": "r0", "delta": "ed"})
			emitSSE(t, w, "response.reasoning_summary_text.delta", map[string]any{"output_index": 1, "item_id": "r1", "delta": "part"})
			emitSSE(t, w, "response.reasoning_text.delta", map[string]any{"output_index": 1, "item_id": "r1", "delta": "duplicate"})
			emitSSE(t, w, "response.reasoning_summary_text.done", map[string]any{"output_index": 1, "item_id": "r1", "text": "partial"})
			emitSSE(t, w, "response.reasoning_summary_part.done", map[string]any{"output_index": 1, "item_id": "r1", "summary_index": 1, "part": map[string]string{"type": "summary_text", "text": "next"}})
			output := []json.RawMessage{
				json.RawMessage(`{"type":"reasoning","id":"r0","summary":[{"type":"summary_text","text":"duplicate"}]}`),
				json.RawMessage(`{"type":"reasoning","id":"r1","summary":[{"type":"summary_text","text":"partial"},{"type":"summary_text","text":"next"}]}`),
				json.RawMessage(`{"type":"reasoning","id":"r2","summary":[{"type":"summary_text","text":"item"}]}`),
				json.RawMessage(`{"type":"reasoning","id":"r3","summary":[{"type":"summary_text","text":"terminal"}]}`),
				json.RawMessage(`{"type":"reasoning","id":"r4","summary":[],"encrypted_content":"secret","content":[{"type":"reasoning_text","text":"private"}]}`),
			}
			for i := range 3 {
				emitSSE(t, w, "response.output_item.done", map[string]any{"output_index": i, "item": output[i]})
			}
			emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{"status": "completed", "output": output}})
			var parts []string
			open := false
			for e, err := range b.decode(t.Context(), func() {}, w.Result(), "", "", "", false, false) {
				if err != nil {
					t.Fatal(err)
				}
				switch e.Type {
				case model.EventThinkingStart:
					if open {
						t.Fatal("nested thinking start")
					}
					open = true
					parts = append(parts, "")
				case model.EventThinkingDelta:
					if !open || e.Index != len(parts)-1 || strings.Contains(e.RawType, "summary") != (e.Index != 0) {
						t.Fatalf("bad thinking event %+v", e)
					}
					parts[e.Index] += e.Delta
				case model.EventThinkingEnd:
					if !open {
						t.Fatal("extra thinking end")
					}
					open = false
				}
			}
			if open || !slices.Equal(parts, []string{"streamed", "partial\n\nnext", "item", "terminal"}) {
				t.Fatalf("unexpected thoughts: %q", parts)
			}
		})
	}
}

func TestGatewaySummaryNegotiation(t *testing.T) {
	for _, p := range []ProviderProfile{OpenCodeGoProfile(), ThirdPartyResponsesProfile(testConnection)} {
		t.Run(p.ID, func(t *testing.T) {
			var attempts []string
			client := &http.Client{Transport: roundTripFunc(func(r *http.Request) (*http.Response, error) {
				var req struct {
					Model     string
					Reasoning struct{ Effort, Summary string }
					Include   []string
					Input     json.RawMessage
				}
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
					t.Fatal(err)
				}
				if req.Reasoning.Effort != "high" || !strings.Contains(string(req.Input), "sig") {
					t.Fatal("lost reasoning effort or history")
				}
				attempts = append(attempts, fmt.Sprintf("%s/%s/%d", req.Model, req.Reasoning.Summary, len(req.Include)))
				w := httptest.NewRecorder()
				switch {
				case req.Model == "bad-effort":
					http.Error(w, `{"error":{"param":"reasoning.effort","code":"unsupported_value"}}`, 400)
				case req.Model == "both" && len(req.Include) > 0:
					http.Error(w, `{"error":{"param":"include","code":"unsupported_parameter"}}`, 400)
				case req.Model == "both" && req.Reasoning.Summary != "":
					http.Error(w, `{"detail":[{"loc":["body","reasoning","summary"],"type":"extra_forbidden"}]}`, 422)
				case req.Model == "always" || req.Reasoning.Summary != "":
					http.Error(w, `{"error":{"param":"reasoning.summary","code":"unsupported_parameter"}}`, 400)
				default:
					w.Header().Set("Content-Type", "text/event-stream")
					emitSSE(t, w, "response.reasoning_text.delta", map[string]any{"delta": "visible"})
					emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{"status": "completed", "output": []any{}}})
				}
				return w.Result(), nil
			})}
			b := mustBackend(t, Config{Profile: &p, BaseURL: "https://gateway.invalid/v1", Model: "fixture", HTTPClient: client, APIKey: func(context.Context) (string, error) { return "fixture", nil }})
			req := model.Request{Thinking: model.ThinkingRequest{Summary: true, PreserveItems: true}, Messages: []model.Message{
				{Role: "assistant", ReplayProvider: p.ID, RawItems: json.RawMessage(`[{"type":"reasoning","encrypted_content":"sig"}]`)},
				{Role: "user", Content: "next"},
			}}
			for _, level := range []model.ThinkingLevel{model.ThinkingAuto, model.ThinkingOff} {
				req.Thinking.Level = level
				wire, err := b.toWireRequest(req)
				if err != nil || wire.Reasoning.Summary != "" {
					t.Fatalf("%s requested summary or failed: %v", level, err)
				}
			}
			req.Thinking.Level = model.ThinkingHigh
			for _, id := range []string{"fixture", "fixture", "both", "bad-effort", "always"} {
				req.Model = id
				stream, err := b.Stream(t.Context(), req)
				if id == "bad-effort" || id == "always" {
					if err == nil {
						t.Fatalf("ignored rejection for %s", id)
					}
					continue
				}
				if err != nil {
					t.Fatal(err)
				}
				var text string
				for event, err := range stream {
					if err != nil {
						t.Fatal(err)
					}
					if event.Type == model.EventThinkingDelta {
						text += event.Delta
					}
				}
				if text != "visible" {
					t.Fatalf("lost plaintext after fallback: %q", text)
				}
			}
			want := []string{"fixture/auto/1", "fixture//1", "fixture//1", "both/auto/1", "both/auto/0", "both//0", "bad-effort/auto/1", "always/auto/1", "always//1"}
			if !slices.Equal(attempts, want) {
				t.Fatalf("requests=%q want=%q", attempts, want)
			}
		})
	}
}

func TestThirdPartyPromptCacheKeyNegotiation(t *testing.T) {
	var attempts []string
	client := &http.Client{Transport: roundTripFunc(func(r *http.Request) (*http.Response, error) {
		var req struct {
			Model          string
			PromptCacheKey string `json:"prompt_cache_key"`
			Include        []string
			Input          json.RawMessage
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			t.Fatal(err)
		}
		if !strings.Contains(string(req.Input), "replayed-signature") {
			t.Fatal("retry dropped historical signature")
		}
		attempts = append(attempts, fmt.Sprintf("%s:%s:%d", req.Model, req.PromptCacheKey, len(req.Include)))
		w := httptest.NewRecorder()
		switch {
		case req.Model == "supported":
			w.Header().Set("Content-Type", "text/event-stream")
			emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{"status": "completed", "output": []any{}}})
		case req.Model == "volcengine" && req.PromptCacheKey != "":
			http.Error(w, `{"error":{"code":"InvalidParameter","message":"unknown field \"prompt_cache_key\""}}`, 400)
		case req.Model == "fastapi" && (len(req.Include) > 0 || req.PromptCacheKey != ""):
			var detail []map[string]any
			if len(req.Include) > 0 {
				detail = append(detail, map[string]any{"type": "extra_forbidden", "loc": []any{"body", "include"}})
			}
			if req.PromptCacheKey != "" {
				detail = append(detail, map[string]any{"type": "extra_forbidden", "loc": []any{"body", "prompt_cache_key"}})
			}
			w.WriteHeader(http.StatusUnprocessableEntity)
			_ = json.NewEncoder(w).Encode(map[string]any{"detail": detail})
		case req.Model == "other":
			http.Error(w, `{"error":{"param":"reasoning.effort","code":"unsupported_value","message":"unsupported effort"}}`, 400)
		case req.Model == "reject":
			http.Error(w, `{"error":{"param":"prompt_cache_key","code":"unknown_parameter","message":"Unknown parameter: 'prompt_cache_key'."}}`, 400)
		default:
			w.Header().Set("Content-Type", "text/event-stream")
			emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{"status": "completed", "output": []any{}}})
		}
		return w.Result(), nil
	})}
	p := ThirdPartyResponsesProfile(testConnection)
	b := mustBackend(t, Config{Profile: &p, BaseURL: "https://gateway.invalid/v1", Model: "supported", HTTPClient: client, APIKey: func(context.Context) (string, error) { return "fixture", nil }})
	for _, id := range []string{"supported", "volcengine", "volcengine", "fastapi", "fastapi", "other", "reject"} {
		req := model.Request{
			Model:          id,
			PromptCacheKey: "sess-key",
			Thinking:       model.ThinkingRequest{PreserveItems: true},
			Messages: []model.Message{
				{Role: "assistant", ReplayProvider: p.ID, RawItems: json.RawMessage(`[{"type":"reasoning","encrypted_content":"replayed-signature"}]`)},
				{Role: "user", Content: "continue"},
			},
		}
		stream, err := b.Stream(t.Context(), req)
		wantOK := id == "supported" || id == "volcengine" || id == "fastapi"
		if (err == nil) != wantOK {
			t.Fatalf("model=%s error=%v", id, err)
		}
		if err == nil {
			for _, err := range stream {
				if err != nil {
					t.Fatal(err)
				}
			}
		}
	}
	want := []string{
		"supported:sess-key:1",
		"volcengine:sess-key:1", "volcengine::1", "volcengine::1",
		"fastapi:sess-key:1", "fastapi:sess-key:0", "fastapi::0", "fastapi::0",
		"other:sess-key:1",
		"reject:sess-key:1", "reject::1",
	}
	if !slices.Equal(attempts, want) {
		t.Fatalf("attempts=%q want=%q", attempts, want)
	}

	// OpenCode Go uses its dedicated x-opencode-session header and must still omit body prompt_cache_key.
	oc := OpenCodeGoProfile()
	ocBackend := mustBackend(t, Config{Profile: &oc, APIKey: func(context.Context) (string, error) { return "fixture", nil }})
	wire, err := ocBackend.toWireRequest(model.Request{
		Model:          OpenCodeGoModel,
		PromptCacheKey: "sess-key",
		Messages:       []model.Message{{Role: "user", Content: "hello"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	if wire.PromptCacheKey.Value != "" {
		t.Fatalf("opencode-go sent prompt_cache_key = %q", wire.PromptCacheKey.Value)
	}
}

func TestRejectsPromptCacheKey(t *testing.T) {
	for _, tc := range []struct {
		body   string
		reject bool
	}{
		{`{"error":{"message":"Unknown parameter: 'prompt_cache_key'."}}`, true},
		{`{"error":{"code":"InvalidParameter","message":"unknown field \"prompt_cache_key\""}}`, true},
		{`{"error":{"param":"prompt_cache_key","code":"unsupported_parameter"}}`, true},
		{`{"error":{"param":"prompt_cache_key","code":"unknown_field"}}`, true},
		{`{"detail":[{"type":"extra_forbidden","loc":["body","prompt_cache_key"]}]}`, true},
		{`{"detail":[{"type":"extra_forbidden","loc":["body","include"]},{"type":"extra_forbidden","loc":["body","prompt_cache_key"]}]}`, true},
		{`{"error":{"message":"Invalid prompt_cache_key format"}}`, false},
		{`{"error":{"param":"input","message":"Unsupported 'prompt_cache_key' in input message"}}`, false},
		{`{"error":{"message":"Invalid request"}}`, false},
		{`{"detail":[{"type":"extra_forbidden","loc":["body","tools",0,"prompt_cache_key"]}]}`, false},
	} {
		if rejectsGatewayParameter([]byte(tc.body), "prompt_cache_key") != tc.reject {
			t.Errorf("wrong prompt_cache_key negotiation for %s", tc.body)
		}
	}
}
