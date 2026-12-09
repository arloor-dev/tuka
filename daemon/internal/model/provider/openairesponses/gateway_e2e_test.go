package openairesponses

import (
	"context"
	"encoding/json"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
)

const liveCodexGatewayModel = "gpt-5.6-sol"

func TestLiveCodexGatewayEndToEnd(t *testing.T) {
	baseURL, key, model := liveCodexGateway(t)
	backend, err := New(Config{
		BaseURL:         baseURL,
		Model:           model,
		MaxOutputTokens: 128_000,
		RequestTimeout:  3 * time.Minute,
		APIKey:          func(context.Context) (string, error) { return key, nil },
	})
	if err != nil {
		t.Fatal(err)
	}

	wire, err := backend.toWireRequest(tukemodel.Request{
		Model: model,
		Messages: []tukemodel.Message{{
			Role: "user", Content: "Reply with exactly the token GATEWAY_E2E_OK and nothing else.",
		}},
		Thinking:       tukemodel.ThinkingRequest{Level: tukemodel.ThinkingLow, PreserveItems: true},
		PromptCacheKey: "tuke-codex-gateway-e2e",
		Store:          false,
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(wire.ContextManagement) != 0 {
		t.Fatalf("unexpected context_management: %#v", wire.ContextManagement)
	}
	if !wire.Store.Valid() || wire.Store.Value {
		t.Fatalf("store = %#v, want false", wire.Store)
	}

	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
	defer cancel()
	first := streamTurn(t, ctx, backend, tukemodel.Request{
		Model: model,
		Messages: []tukemodel.Message{{
			Role: "user", Content: "Reply with exactly the token GATEWAY_E2E_OK and nothing else.",
		}},
		Thinking:       tukemodel.ThinkingRequest{Level: tukemodel.ThinkingLow, PreserveItems: true},
		PromptCacheKey: "tuke-codex-gateway-e2e",
		Store:          false,
		RequestID:      "tuke-e2e-1",
	})
	if !strings.Contains(first.text, "GATEWAY_E2E_OK") {
		t.Fatalf("first turn text %q does not contain GATEWAY_E2E_OK", first.text)
	}
	t.Logf("first turn ok response_id=%s model=%s usage=%v opaque=%d text=%q",
		first.responseID, first.model, first.usage, len(first.opaque), first.text)

	rawItems, err := json.Marshal(first.opaque)
	if err != nil {
		t.Fatal(err)
	}
	secondReq := tukemodel.Request{
		Model: model,
		Messages: []tukemodel.Message{
			{Role: "user", Content: "Reply with exactly the token GATEWAY_E2E_OK and nothing else."},
			{Role: "assistant", Content: first.text, RawItems: rawItems},
			{Role: "user", Content: "Reply with exactly the token GATEWAY_E2E_TURN2 and nothing else."},
		},
		Thinking:       tukemodel.ThinkingRequest{Level: tukemodel.ThinkingLow, PreserveItems: true},
		PromptCacheKey: "tuke-codex-gateway-e2e",
		Store:          false,
		RequestID:      "tuke-e2e-2",
	}
	if wire2, err := backend.toWireRequest(secondReq); err != nil {
		t.Fatal(err)
	} else if payload, err := marshalStreamingRequest(wire2); err != nil {
		t.Fatal(err)
	} else {
		t.Logf("second-turn tuke payload: %s", payload)
	}
	second := streamTurn(t, ctx, backend, secondReq)
	if !strings.Contains(second.text, "GATEWAY_E2E_TURN2") {
		t.Fatalf("second turn text %q does not contain GATEWAY_E2E_TURN2", second.text)
	}
	t.Logf("second turn ok response_id=%s model=%s usage=%v opaque=%d text=%q",
		second.responseID, second.model, second.usage, len(second.opaque), second.text)
}

func liveCodexGateway(t *testing.T) (baseURL, key, model string) {
	t.Helper()
	if os.Getenv("TUKE_RUN_CODEX_GATEWAY_E2E") != "1" {
		t.Skip("set TUKE_RUN_CODEX_GATEWAY_E2E=1 to hit the deployed Codex gateway")
	}
	baseURL = strings.TrimSpace(os.Getenv("OPENAI_BASE_URL"))
	if baseURL == "" {
		t.Fatal("OPENAI_BASE_URL is required")
	}
	key = strings.TrimSpace(os.Getenv("OPENAI_API_KEY"))
	if key == "" {
		t.Fatal("OPENAI_API_KEY is required")
	}
	model = strings.TrimSpace(os.Getenv("OPENAI_MODEL"))
	if model == "" {
		model = liveCodexGatewayModel
	}
	return baseURL, key, model
}

type liveTurn struct {
	responseID string
	model      string
	text       string
	opaque     []json.RawMessage
	usage      *contracts.TokenUsage
}

func streamTurn(t *testing.T, ctx context.Context, backend *Backend, req tukemodel.Request) liveTurn {
	t.Helper()
	stream, err := backend.Stream(ctx, req)
	if err != nil {
		t.Fatalf("stream: %v", err)
	}
	var out liveTurn
	var text strings.Builder
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatalf("stream event: %v", streamErr)
		}
		if event.ResponseID != "" {
			out.responseID = event.ResponseID
		}
		if event.Model != "" {
			out.model = event.Model
		}
		switch event.Type {
		case tukemodel.EventTextDelta:
			text.WriteString(event.Delta)
		case tukemodel.EventResponseDone:
			out.opaque = append([]json.RawMessage(nil), event.OpaqueItems...)
			if event.Usage != nil {
				copyUsage := *event.Usage
				out.usage = &copyUsage
			}
			if event.Finish != nil && event.Finish.Reason != "" && event.Finish.Reason != "stop" && event.Finish.Reason != "completed" {
				t.Fatalf("unexpected finish reason %q", event.Finish.Reason)
			}
		case tukemodel.EventError:
			t.Fatalf("provider error: %+v", event.Error)
		}
	}
	out.text = strings.TrimSpace(text.String())
	if out.responseID == "" {
		t.Fatal("stream ended without response id")
	}
	if out.text == "" {
		t.Fatal("stream ended without visible text")
	}
	return out
}
