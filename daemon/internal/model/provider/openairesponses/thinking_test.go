package openairesponses

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"reflect"
	"testing"

	tukamodel "github.com/arloor/tuka/daemon/internal/model"
)

func TestAuxiliaryThinkingNegotiation(t *testing.T) {
	for _, tc := range []struct {
		name, code, param, message string
		allow, rejectLow           bool
		want                       []string
		wantError                  bool
	}{
		{"supports off", "", "", "", true, false, []string{"none", "none"}, false},
		{"fallback and cache", "unsupported_value", "reasoning.effort", "Unsupported value: 'none' is not supported with this model. Supported values are: 'low', 'medium', 'high'.", true, false, []string{"none", "low", "low"}, false},
		{"minimum medium", "unsupported_value", "reasoning.effort", "Unsupported value: 'none' is not supported. Supported values are: 'high', 'medium'.", true, false, []string{"none", "medium", "medium"}, false},
		{"strict off", "unsupported_value", "reasoning.effort", "Unsupported value: 'none'. Supported values are: 'low'.", false, false, []string{"none"}, true},
		{"other parameter", "unsupported_value", "temperature", "Unsupported value: 'none'. Supported values are: 'low'.", true, false, []string{"none"}, true},
		{"unknown format", "unsupported_value", "reasoning.effort", "Reasoning is required", true, false, []string{"none"}, true},
		{"bounded retry", "unsupported_value", "reasoning.effort", "Unsupported value: 'none'. Supported values are: 'low'.", true, true, []string{"none", "low"}, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var efforts []string
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				var wire map[string]any
				if err := json.NewDecoder(r.Body).Decode(&wire); err != nil {
					t.Error(err)
					return
				}
				effort := wire["reasoning"].(map[string]any)["effort"].(string)
				efforts = append(efforts, effort)
				if (effort == "none" && tc.code != "") || tc.rejectLow {
					w.WriteHeader(400)
					_ = json.NewEncoder(w).Encode(map[string]any{"error": map[string]string{"code": tc.code, "param": tc.param, "message": tc.message}})
					return
				}
				if _, ok := wire["temperature"]; ok && effort != "none" {
					t.Error("reasoning fallback retained temperature")
				}
				w.Header().Set("Content-Type", "text/event-stream")
				emitSSE(t, w, "response.completed", map[string]any{"response": map[string]any{"id": "resp_test", "status": "completed", "output": []any{}}})
			}))
			defer server.Close()
			b := mustBackend(t, Config{BaseURL: server.URL, Model: "reasoner", APIKey: func(context.Context) (string, error) { return "fixture", nil }})
			temp := float32(0.3)
			req := tukamodel.Request{Model: "reasoner", Messages: []tukamodel.Message{{Role: "user", Content: "title"}}, Temperature: &temp, Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingOff, AllowEnable: tc.allow}}
			calls := 1
			if !tc.wantError {
				calls = 2
			}
			for i := 0; i < calls; i++ {
				events, err := b.Stream(context.Background(), req)
				if (err != nil) != tc.wantError {
					t.Fatalf("error = %v", err)
				}
				if err == nil {
					for _, err := range events {
						if err != nil {
							t.Fatal(err)
						}
					}
				}
			}
			if !reflect.DeepEqual(efforts, tc.want) {
				t.Fatalf("efforts %v, want %v", efforts, tc.want)
			}
			// A learned fallback must never affect another model or a strict request.
			if !tc.wantError && tc.code != "" {
				req.Thinking.AllowEnable = false
				_, err := b.Stream(context.Background(), req)
				if err == nil {
					t.Fatal("strict off unexpectedly used cached fallback")
				}
				req.Thinking.AllowEnable = true
				req.Model = "other-model"
				events, err := b.Stream(context.Background(), req)
				if err != nil {
					t.Fatal(err)
				}
				for _, err := range events {
					if err != nil {
						t.Fatal(err)
					}
				}
				if !reflect.DeepEqual(efforts[len(tc.want):], []string{"none", "none", tc.want[1]}) {
					t.Fatalf("cache isolation: %v", efforts)
				}
			}
		})
	}
}

func TestCatalogEffortOnWire(t *testing.T) {
	for _, tc := range []struct {
		profile ProviderProfile
		id      string
		level   tukamodel.ThinkingLevel
		want    string
	}{
		{DeepSeekProfile(), DeepSeekFlashModel, "off", "none"},
		{DeepSeekProfile(), DeepSeekFlashModel, "low", "low"},
		{DeepSeekProfile(), DeepSeekFlashModel, "max", "max"},
		{GrokProfile(), "grok-4.3", "off", "none"},
		{GrokProfile(), "grok-4.6", "auto", ""},
		{openAIProfile(), "gpt-5", "minimal", "minimal"},
		{openAIProfile(), "gpt-4.1", "auto", ""},
	} {
		b, err := New(Config{Profile: &tc.profile, Model: tc.id, APIKey: func(context.Context) (string, error) { return "fixture", nil }})
		if err != nil {
			t.Fatal(err)
		}
		wire, err := b.toWireRequest(tukamodel.Request{Model: tc.id, Messages: []tukamodel.Message{{Role: "user", Content: "test"}}, Thinking: tukamodel.ThinkingRequest{Level: tc.level}})
		if err != nil || string(wire.Reasoning.Effort) != tc.want {
			t.Errorf("%s %q: got %q err=%v", tc.id, tc.level, wire.Reasoning.Effort, err)
		}
	}
}
