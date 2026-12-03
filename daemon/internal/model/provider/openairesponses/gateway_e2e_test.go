package openairesponses

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
)

const (
	liveCodexGatewayBaseURL = "https://us.arloor.dev:8444/v1"
	liveCodexGatewayModel   = "gpt-5.6-sol"
	// Small enough to fire on a cheap padded prompt, large enough that the
	// Codex backend is unlikely to reject it as an invalid threshold.
	liveCompactThreshold = 20480
)

func TestLiveCodexGatewayEndToEnd(t *testing.T) {
	baseURL, key, model := liveCodexGateway(t)
	backend, err := New(Config{
		BaseURL:          baseURL,
		Model:            model,
		CompactThreshold: 200_000,
		MaxOutputTokens:  128_000,
		RequestTimeout:   3 * time.Minute,
		APIKey:           func(context.Context) (string, error) { return key, nil },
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
	if len(wire.ContextManagement) != 1 || wire.ContextManagement[0].Type != "compaction" {
		t.Fatalf("tuke did not attach context_management: %#v", wire.ContextManagement)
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

func TestLiveCodexGatewayServerCompaction(t *testing.T) {
	baseURL, key, model := liveCodexGateway(t)
	threshold := liveCompactThresholdFromEnv(t)
	backend, err := New(Config{
		BaseURL:          baseURL,
		Model:            model,
		CompactThreshold: threshold,
		MaxOutputTokens:  128_000,
		RequestTimeout:   5 * time.Minute,
		APIKey:           func(context.Context) (string, error) { return key, nil },
	})
	if err != nil {
		t.Fatal(err)
	}

	canary := "TUKE_COMPACT_CANARY_7f3a"
	paddingMarker := "record 00000: payload-00000"
	firstUser := oversizedHistory(threshold, canary)
	if !strings.Contains(firstUser, paddingMarker) {
		t.Fatal("test padding is missing its prune marker")
	}

	firstReq := tukemodel.Request{
		Model: model,
		Messages: []tukemodel.Message{{
			Role: "system", Content: "You are a compact-context test agent. Follow the user instructions exactly.",
		}, {
			Role: "user", Content: firstUser,
		}},
		Thinking:       tukemodel.ThinkingRequest{Level: tukemodel.ThinkingLow, PreserveItems: true},
		PromptCacheKey: "tuke-codex-gateway-compaction-e2e",
		Store:          false,
		RequestID:      "tuke-compaction-e2e-1",
	}
	wire, err := backend.toWireRequest(firstReq)
	if err != nil {
		t.Fatal(err)
	}
	if len(wire.ContextManagement) != 1 ||
		wire.ContextManagement[0].Type != "compaction" ||
		!wire.ContextManagement[0].CompactThreshold.Valid() ||
		wire.ContextManagement[0].CompactThreshold.Value != threshold {
		t.Fatalf("context_management = %#v, want compact_threshold=%d", wire.ContextManagement, threshold)
	}

	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Minute)
	defer cancel()
	first := streamTurn(t, ctx, backend, firstReq)
	if !strings.Contains(first.text, "COMPACT_TURN1_OK") {
		t.Fatalf("first turn text %q does not contain COMPACT_TURN1_OK", first.text)
	}
	compactions := compactionItems(first.opaque)
	if len(compactions) == 0 {
		t.Fatalf("first turn did not return a server compaction item; usage=%v opaque=%s",
			first.usage, summarizeOpaque(first.opaque))
	}
	for i, item := range compactions {
		if strings.TrimSpace(item.encrypted) == "" {
			t.Fatalf("compaction[%d] is missing encrypted_content: %s", i, item.raw)
		}
	}
	t.Logf("first turn compacted response_id=%s model=%s usage=%v opaque=%s text=%q",
		first.responseID, first.model, first.usage, summarizeOpaque(first.opaque), first.text)

	rawItems, err := json.Marshal(first.opaque)
	if err != nil {
		t.Fatal(err)
	}
	secondReq := tukemodel.Request{
		Model: model,
		Messages: []tukemodel.Message{
			{Role: "system", Content: "You are a compact-context test agent. Follow the user instructions exactly."},
			{Role: "user", Content: firstUser},
			{Role: "assistant", Content: first.text, RawItems: rawItems},
			{Role: "user", Content: "Reply with exactly the token COMPACT_TURN2_OK and nothing else."},
		},
		Thinking:       tukemodel.ThinkingRequest{Level: tukemodel.ThinkingLow, PreserveItems: true},
		PromptCacheKey: "tuke-codex-gateway-compaction-e2e",
		Store:          false,
		RequestID:      "tuke-compaction-e2e-2",
	}
	wire2, err := backend.toWireRequest(secondReq)
	if err != nil {
		t.Fatal(err)
	}
	payload, err := marshalStreamingRequest(wire2)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(payload), paddingMarker) {
		t.Fatalf("second-turn request retained pre-compaction padding: %s", payload)
	}
	if !strings.Contains(string(payload), `"type":"compaction"`) {
		t.Fatalf("second-turn request is missing the replayed compaction item: %s", payload)
	}
	t.Logf("second-turn pruned payload bytes=%d", len(payload))

	second := streamTurn(t, ctx, backend, secondReq)
	if !strings.Contains(second.text, "COMPACT_TURN2_OK") {
		t.Fatalf("second turn text %q does not contain COMPACT_TURN2_OK", second.text)
	}
	t.Logf("second turn after compaction replay response_id=%s model=%s usage=%v opaque=%s text=%q",
		second.responseID, second.model, second.usage, summarizeOpaque(second.opaque), second.text)
	if first.usage != nil && second.usage != nil &&
		first.usage.InputTokens > 0 && second.usage.InputTokens >= first.usage.InputTokens {
		t.Logf("warning: compacted replay input tokens %d were not smaller than first-turn input %d",
			second.usage.InputTokens, first.usage.InputTokens)
	}
}

func liveCodexGateway(t *testing.T) (baseURL, key, model string) {
	t.Helper()
	if os.Getenv("TUKE_RUN_CODEX_GATEWAY_E2E") != "1" {
		t.Skip("set TUKE_RUN_CODEX_GATEWAY_E2E=1 to hit the deployed Codex gateway")
	}
	baseURL = strings.TrimSpace(os.Getenv("OPENAI_BASE_URL"))
	if baseURL == "" {
		baseURL = liveCodexGatewayBaseURL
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

func liveCompactThresholdFromEnv(t *testing.T) int64 {
	t.Helper()
	raw := strings.TrimSpace(os.Getenv("TUKE_OPENAI_COMPACT_E2E_THRESHOLD"))
	if raw == "" {
		return liveCompactThreshold
	}
	value, err := strconv.ParseInt(raw, 10, 64)
	if err != nil || value < 1 {
		t.Fatalf("TUKE_OPENAI_COMPACT_E2E_THRESHOLD must be a positive integer, got %q", raw)
	}
	return value
}

func oversizedHistory(threshold int64, canary string) string {
	// Unique English-ish lines stay near 4 chars/token, so 8x the threshold
	// is roughly 2x the rendered-token trigger even after framing overhead.
	targetChars := max(int(threshold)*8, 4096)
	var builder strings.Builder
	builder.Grow(targetChars + 256)
	builder.WriteString("Memorize this canary exactly: ")
	builder.WriteString(canary)
	builder.WriteString("\nThe following records are padding to exceed the compact threshold.\n")
	for i := 0; builder.Len() < targetChars; i++ {
		fmt.Fprintf(&builder, "record %05d: payload-%05d-%x\n", i, i, i*17+31)
	}
	builder.WriteString("\nAfter reading all records, reply with exactly the token COMPACT_TURN1_OK and nothing else.\n")
	return builder.String()
}

type compactionOpaque struct {
	raw       string
	encrypted string
	id        string
	createdBy string
}

func compactionItems(opaque []json.RawMessage) []compactionOpaque {
	var items []compactionOpaque
	for _, raw := range opaque {
		var kind struct {
			Type             string `json:"type"`
			ID               string `json:"id"`
			EncryptedContent string `json:"encrypted_content"`
			CreatedBy        string `json:"created_by"`
		}
		if json.Unmarshal(raw, &kind) != nil || kind.Type != "compaction" {
			continue
		}
		items = append(items, compactionOpaque{
			raw:       string(raw),
			encrypted: kind.EncryptedContent,
			id:        kind.ID,
			createdBy: kind.CreatedBy,
		})
	}
	return items
}

func summarizeOpaque(opaque []json.RawMessage) string {
	if len(opaque) == 0 {
		return "[]"
	}
	parts := make([]string, 0, len(opaque))
	for _, raw := range opaque {
		var kind struct {
			Type             string `json:"type"`
			ID               string `json:"id"`
			EncryptedContent string `json:"encrypted_content"`
		}
		if json.Unmarshal(raw, &kind) != nil {
			parts = append(parts, "invalid")
			continue
		}
		parts = append(parts, fmt.Sprintf("%s(id=%s,enc=%d)", kind.Type, kind.ID, len(kind.EncryptedContent)))
	}
	return "[" + strings.Join(parts, " ") + "]"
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
