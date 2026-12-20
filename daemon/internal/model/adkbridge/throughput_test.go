package adkbridge

import (
	"context"
	"encoding/json"
	"math"
	"testing"
	"time"

	"google.golang.org/adk/v2/model"
	"google.golang.org/genai"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/resilience"
)

type scriptedClock struct {
	cur time.Time
}

func newScriptedClock(start time.Time) *scriptedClock {
	return &scriptedClock{cur: start}
}

func (c *scriptedClock) Now() time.Time {
	return c.cur
}

func (c *scriptedClock) Advance(d time.Duration) {
	c.cur = c.cur.Add(d)
}

type scriptedStreamBackend struct {
	id            string
	googleVariant genai.Backend
	streamFn      func(context.Context, tukamodel.Request) tukamodel.EventStream
}

func (b *scriptedStreamBackend) ID() string                  { return b.id }
func (b *scriptedStreamBackend) Kind() tukamodel.BackendKind { return tukamodel.BackendLLM }
func (b *scriptedStreamBackend) DiscoverModels(context.Context) ([]tukamodel.ModelDescriptor, error) {
	return nil, nil
}
func (b *scriptedStreamBackend) Capabilities(context.Context, string) (tukamodel.Capabilities, error) {
	return tukamodel.Capabilities{Streaming: true, ToolCalls: true}, nil
}
func (b *scriptedStreamBackend) Stream(ctx context.Context, req tukamodel.Request) (tukamodel.EventStream, error) {
	return b.streamFn(ctx, req), nil
}
func (b *scriptedStreamBackend) GetGoogleLLMVariant() genai.Backend {
	return b.googleVariant
}

func TestStreamThroughputTrackerLifecycleAndToolCallDelta(t *testing.T) {
	clock := newScriptedClock(time.Date(2026, 12, 20, 10, 0, 0, 0, time.UTC))
	backend := &scriptedStreamBackend{
		id: "openai",
		streamFn: func(context.Context, tukamodel.Request) tukamodel.EventStream {
			return func(yield func(tukamodel.StreamEvent, error) bool) {
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventResponseStart, ResponseID: "resp-1", Model: "gpt-test"}, nil) {
					return
				}
				clock.Advance(900 * time.Millisecond) // TTFT = 900ms
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventThinkingDelta, Delta: "planning the patch carefully", RawType: "reasoning_content.delta"}, nil) {
					return
				}
				clock.Advance(500 * time.Millisecond)
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, Delta: "Here is the update to the implementation file."}, nil) {
					return
				}
				clock.Advance(500 * time.Millisecond)
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventToolCallStart, ItemID: "fc_1"}, nil) {
					return
				}
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventToolCallDelta, ItemID: "fc_1", Delta: `{"path":"main.go","content":"package main\nfunc main() {}\n"}`}, nil) {
					return
				}
				clock.Advance(1000 * time.Millisecond) // Total decode = 2000ms
				if !yield(tukamodel.StreamEvent{
					Type:   tukamodel.EventToolCallEnd,
					ItemID: "fc_1",
					ToolCall: &tukamodel.ToolCall{
						ID:        "call_1",
						Name:      "Write",
						Arguments: json.RawMessage(`{"path":"main.go","content":"package main\nfunc main() {}\n"}`),
					},
				}, nil) {
					return
				}
				usage := contracts.TokenUsage{
					InputTokens:     1000,
					OutputTokens:    160,
					ReasoningTokens: 40,
					TotalTokens:     1160,
				}
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventUsage, Usage: &usage}, nil) {
					return
				}
				yield(tukamodel.StreamEvent{
					Type:       tukamodel.EventResponseDone,
					ResponseID: "resp-1",
					Model:      "gpt-test",
					Finish:     &tukamodel.Finish{Reason: "tool_call"},
				}, nil)
			}
		},
	}

	bridge := &Bridge{
		Backend:      backend,
		DefaultModel: "gpt-test",
		Role:         "main",
		Now:          clock.Now,
	}

	var snapshots []contracts.LiveLLMMetrics
	ctx := WithLiveMetricsObserver(context.Background(), func(m contracts.LiveLLMMetrics) {
		snapshots = append(snapshots, m)
	})

	req := &model.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("write code", genai.RoleUser)},
	}
	var finalResp *model.LLMResponse
	for resp, err := range bridge.GenerateContent(ctx, req, true) {
		if err != nil {
			t.Fatalf("GenerateContent: %v", err)
		}
		if !resp.Partial {
			finalResp = resp
		}
	}
	if finalResp == nil {
		t.Fatal("expected final non-partial response")
	}

	if got, ok := contracts.MetadataTokenCount(finalResp.CustomMetadata, contracts.UsageDurationMsMetadataKey); !ok || got != 2900 {
		t.Fatalf("duration_ms = (%d, %v), want (2900, true)", got, ok)
	}
	if got, ok := contracts.MetadataTokenCount(finalResp.CustomMetadata, contracts.UsageTTFTMsMetadataKey); !ok || got != 900 {
		t.Fatalf("ttft_ms = (%d, %v), want (900, true)", got, ok)
	}
	if got, ok := contracts.MetadataTokenCount(finalResp.CustomMetadata, contracts.UsageDecodeMsMetadataKey); !ok || got != 2000 {
		t.Fatalf("decode_ms = (%d, %v), want (2000, true)", got, ok)
	}
	if got, ok := contracts.MetadataTokenCount(finalResp.CustomMetadata, contracts.UsageDecodeTokensMetadataKey); !ok || got != 160 {
		t.Fatalf("decode_tokens = (%d, %v), want (160, true)", got, ok)
	}
	if est, _ := finalResp.CustomMetadata[contracts.UsageDecodeEstimatedMetadataKey].(bool); est {
		t.Fatal("authoritative usage should not set decode_estimated=true")
	}

	if len(snapshots) != 4 || snapshots[0].Phase != "thinking" || snapshots[0].TTFTMs != 900 ||
		snapshots[1].Phase != "text" || snapshots[2].Phase != "tool_call" {
		t.Fatalf("expected first thinking delta, text, tool arguments, and done: %+v", snapshots)
	}
	last := snapshots[len(snapshots)-1]
	if last.Phase != "done" || last.Estimated || last.OutputTokens != 160 || last.DecodeTPS != 80.0 || last.TTFTMs != 900 || last.DecodeMs != 2000 {
		t.Fatalf("final snapshot = %+v, want done/authoritative 160 tok @ 80.0 tok/s TTFT=900ms", last)
	}
}

func TestStreamThroughputTrackerWrappedGeminiAndReasoningAlignment(t *testing.T) {
	wrapProduction := func(raw tukamodel.LLMBackend) tukamodel.LLMBackend {
		guarded, err := resilience.NewRepetitionGuardBackend(raw, resilience.RepetitionGuardConfig{})
		if err != nil {
			t.Fatal(err)
		}
		retrying, err := resilience.NewRetryBackend(guarded, resilience.RetryConfig{})
		if err != nil {
			t.Fatal(err)
		}
		return retrying
	}

	t.Run("wrapped gemini raw thinking sums output and reasoning", func(t *testing.T) {
		clock := newScriptedClock(time.Date(2026, 12, 20, 10, 0, 0, 0, time.UTC))
		raw := &scriptedStreamBackend{
			id:            "gemini",
			googleVariant: genai.BackendVertexAI,
			streamFn: func(context.Context, tukamodel.Request) tukamodel.EventStream {
				return func(yield func(tukamodel.StreamEvent, error) bool) {
					clock.Advance(400 * time.Millisecond)
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventThinkingDelta, Delta: "raw reasoning", RawType: "reasoning_text.delta"}, nil) {
						return
					}
					clock.Advance(1000 * time.Millisecond)
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, Delta: "Final concise answer."}, nil) {
						return
					}
					usage := contracts.TokenUsage{InputTokens: 500, OutputTokens: 20, ReasoningTokens: 60, TotalTokens: 580}
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventUsage, Usage: &usage}, nil) {
						return
					}
					yield(tukamodel.StreamEvent{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}}, nil)
				}
			},
		}
		bridge := &Bridge{Backend: wrapProduction(raw), DefaultModel: "gemini-test", Role: "main", Now: clock.Now}
		if got := bridge.GetGoogleLLMVariant(); got != genai.BackendVertexAI {
			t.Fatalf("wrapped GetGoogleLLMVariant() = %v, want BackendVertexAI", got)
		}
		var last contracts.LiveLLMMetrics
		ctx := WithLiveMetricsObserver(context.Background(), func(m contracts.LiveLLMMetrics) { last = m })
		req := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("hi", genai.RoleUser)}}
		var finalResp *model.LLMResponse
		for resp, err := range bridge.GenerateContent(ctx, req, true) {
			if err != nil {
				t.Fatalf("GenerateContent: %v", err)
			}
			if !resp.Partial {
				finalResp = resp
			}
		}
		if got, _ := contracts.MetadataTokenCount(finalResp.CustomMetadata, contracts.UsageDecodeTokensMetadataKey); got != 80 {
			t.Fatalf("wrapped gemini decode_tokens = %d, want 80", got)
		}
		if last.OutputTokens != 80 || last.DecodeTPS != 80.0 || last.Estimated {
			t.Fatalf("wrapped gemini final snapshot = %+v, want 80 tokens @ 80.0 tok/s", last)
		}
	})

	t.Run("wrapped gemini thought summary aligns visible tokens without subtracting thoughts", func(t *testing.T) {
		clock := newScriptedClock(time.Date(2026, 12, 20, 10, 0, 0, 0, time.UTC))
		raw := &scriptedStreamBackend{
			id:            "gemini",
			googleVariant: genai.BackendVertexAI,
			streamFn: func(context.Context, tukamodel.Request) tukamodel.EventStream {
				return func(yield func(tukamodel.StreamEvent, error) bool) {
					clock.Advance(400 * time.Millisecond) // TTFT = 400ms
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventThinkingDelta, Delta: "summarized thought", RawType: "thought_summary"}, nil) {
						return
					}
					clock.Advance(2000 * time.Millisecond)
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, Delta: "Visible answer starts here."}, nil) {
						return
					}
					clock.Advance(500 * time.Millisecond) // Visible decode = 500ms
					usage := contracts.TokenUsage{InputTokens: 500, OutputTokens: 20, ReasoningTokens: 600, TotalTokens: 1120}
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventUsage, Usage: &usage}, nil) {
						return
					}
					yield(tukamodel.StreamEvent{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}}, nil)
				}
			},
		}
		bridge := &Bridge{Backend: wrapProduction(raw), DefaultModel: "gemini-test", Role: "main", Now: clock.Now}
		var last contracts.LiveLLMMetrics
		ctx := WithLiveMetricsObserver(context.Background(), func(m contracts.LiveLLMMetrics) { last = m })
		req := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("hi", genai.RoleUser)}}
		for _, err := range bridge.GenerateContent(ctx, req, true) {
			if err != nil {
				t.Fatalf("GenerateContent: %v", err)
			}
		}
		// 20 visible tokens over 500ms = 40.0 tok/s (never inflated by 600 internal thought tokens).
		if last.OutputTokens != 20 || last.DecodeMs != 500 || last.DecodeTPS != 40.0 || last.TTFTMs != 400 {
			t.Fatalf("gemini summary snapshot = %+v, want 20 tok / 500ms = 40.0 tok/s TTFT=400ms", last)
		}
	})

	t.Run("openai hidden reasoning does not inflate visible decode tps", func(t *testing.T) {
		clock := newScriptedClock(time.Date(2026, 12, 20, 10, 0, 0, 0, time.UTC))
		raw := &scriptedStreamBackend{
			id: "openai",
			streamFn: func(context.Context, tukamodel.Request) tukamodel.EventStream {
				return func(yield func(tukamodel.StreamEvent, error) bool) {
					// 3 seconds of hidden reasoning before first visible token.
					clock.Advance(3000 * time.Millisecond)
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, Delta: "Concise visible answer."}, nil) {
						return
					}
					clock.Advance(500 * time.Millisecond) // Visible decode = 500ms
					usage := contracts.TokenUsage{InputTokens: 500, OutputTokens: 1020, ReasoningTokens: 1000, TotalTokens: 1520}
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventUsage, Usage: &usage}, nil) {
						return
					}
					yield(tukamodel.StreamEvent{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}}, nil)
				}
			},
		}
		bridge := &Bridge{Backend: raw, DefaultModel: "gpt-test", Role: "main", Now: clock.Now}
		var last contracts.LiveLLMMetrics
		ctx := WithLiveMetricsObserver(context.Background(), func(m contracts.LiveLLMMetrics) { last = m })
		req := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("think", genai.RoleUser)}}
		for _, err := range bridge.GenerateContent(ctx, req, true) {
			if err != nil {
				t.Fatalf("GenerateContent: %v", err)
			}
		}
		// 1020 - 1000 = 20 visible tokens over 500ms = 40.0 tok/s (not 2040 tok/s).
		if last.OutputTokens != 20 || last.DecodeMs != 500 || last.DecodeTPS != 40.0 || last.Estimated {
			t.Fatalf("hidden reasoning snapshot = %+v, want 20 tok / 500ms = 40.0 tok/s", last)
		}
	})
}

func TestStreamThroughputTrackerToolDedupAndEstimatedFallback(t *testing.T) {
	clock := newScriptedClock(time.Date(2026, 12, 20, 10, 0, 0, 0, time.UTC))
	argsJSON := `{"path":"src/main.go","content":"package main\nfunc main() { println(\"hello world\") }\n"}`
	backend := &scriptedStreamBackend{
		id: "openai",
		streamFn: func(context.Context, tukamodel.Request) tukamodel.EventStream {
			return func(yield func(tukamodel.StreamEvent, error) bool) {
				clock.Advance(300 * time.Millisecond)
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventToolCallStart, ItemID: "fc_1"}, nil) {
					return
				}
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventToolCallDelta, ItemID: "fc_1", Delta: argsJSON}, nil) {
					return
				}
				clock.Advance(1000 * time.Millisecond)
				// OpenAI Responses uses ItemID="fc_1" while ToolCall.ID="call_1".
				if !yield(tukamodel.StreamEvent{
					Type:   tukamodel.EventToolCallEnd,
					ItemID: "fc_1",
					ToolCall: &tukamodel.ToolCall{
						ID:        "call_1",
						Name:      "Write",
						Arguments: json.RawMessage(argsJSON),
					},
				}, nil) {
					return
				}
				// Omit EventUsage so tracker falls back to local tokenizer and sets DecodeEstimated=true.
				yield(tukamodel.StreamEvent{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "tool_call"}}, nil)
			}
		},
	}

	bridge := &Bridge{Backend: backend, DefaultModel: "gpt-test", Role: "main", Now: clock.Now}
	var last contracts.LiveLLMMetrics
	ctx := WithLiveMetricsObserver(context.Background(), func(m contracts.LiveLLMMetrics) { last = m })
	req := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("write", genai.RoleUser)}}
	var finalResp *model.LLMResponse
	for resp, err := range bridge.GenerateContent(ctx, req, true) {
		if err != nil {
			t.Fatalf("GenerateContent: %v", err)
		}
		if !resp.Partial {
			finalResp = resp
		}
	}

	est, ok := finalResp.CustomMetadata[contracts.UsageDecodeEstimatedMetadataKey].(bool)
	if !ok || !est {
		t.Fatalf("expected decode_estimated=true when usage omitted, got (%v, %v)", est, ok)
	}
	if !last.Estimated {
		t.Fatalf("expected live done snapshot Estimated=true, got %+v", last)
	}
	// Args were ~21 tokens; double-counting would exceed 40 tokens.
	if last.OutputTokens <= 10 || last.OutputTokens >= 35 {
		t.Fatalf("expected single-counted tool args (~20 tok), got %d", last.OutputTokens)
	}
}

func TestStreamThroughputTrackerHostedToolPauseAndReset(t *testing.T) {
	clock := newScriptedClock(time.Date(2026, 12, 20, 10, 0, 0, 0, time.UTC))
	backend := &scriptedStreamBackend{
		id: "openai",
		streamFn: func(context.Context, tukamodel.Request) tukamodel.EventStream {
			return func(yield func(tukamodel.StreamEvent, error) bool) {
				clock.Advance(300 * time.Millisecond)
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, Delta: "stale attempt"}, nil) {
					return
				}
				clock.Advance(200 * time.Millisecond)
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventResponseReset}, nil) {
					return
				}
				// Fresh attempt starts here.
				clock.Advance(600 * time.Millisecond) // TTFT = 600ms
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, Delta: "Running code now..."}, nil) {
					return
				}
				clock.Advance(500 * time.Millisecond)
				if !yield(tukamodel.StreamEvent{
					Type:       tukamodel.EventHostedToolStatus,
					HostedTool: &tukamodel.HostedToolStatus{Name: "code_interpreter", CallID: "ci-1", Status: "in_progress"},
				}, nil) {
					return
				}
				clock.Advance(1500 * time.Millisecond)
				// Transition to interpreting must KEEP decode timing paused.
				if !yield(tukamodel.StreamEvent{
					Type:       tukamodel.EventHostedToolStatus,
					HostedTool: &tukamodel.HostedToolStatus{Name: "code_interpreter", CallID: "ci-1", Status: "interpreting"},
				}, nil) {
					return
				}
				clock.Advance(2500 * time.Millisecond)
				if !yield(tukamodel.StreamEvent{
					Type:       tukamodel.EventHostedToolStatus,
					HostedTool: &tukamodel.HostedToolStatus{Name: "code_interpreter", CallID: "ci-1", Status: "completed"},
				}, nil) {
					return
				}
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, Delta: "Done interpreting and writing summary."}, nil) {
					return
				}
				clock.Advance(500 * time.Millisecond) // Active decode = 500 + 500 = 1000ms
				usage := contracts.TokenUsage{InputTokens: 100, OutputTokens: 50, TotalTokens: 150}
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventUsage, Usage: &usage}, nil) {
					return
				}
				yield(tukamodel.StreamEvent{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}}, nil)
			}
		},
	}

	bridge := &Bridge{Backend: backend, DefaultModel: "gpt-test", Role: "main", Now: clock.Now}
	var finalResp *model.LLMResponse
	req := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("search", genai.RoleUser)}}
	for resp, err := range bridge.GenerateContent(context.Background(), req, true) {
		if err != nil {
			t.Fatalf("GenerateContent: %v", err)
		}
		if !resp.Partial {
			finalResp = resp
		}
	}
	if got, _ := contracts.MetadataTokenCount(finalResp.CustomMetadata, contracts.UsageTTFTMsMetadataKey); got != 600 {
		t.Fatalf("ttft_ms after reset = %d, want 600", got)
	}
	if got, _ := contracts.MetadataTokenCount(finalResp.CustomMetadata, contracts.UsageDecodeMsMetadataKey); got != 1000 {
		t.Fatalf("decode_ms excluding in_progress+interpreting pause = %d, want 1000", got)
	}
}

func TestStreamThroughputTrackerShortOutputAndRoleExclusion(t *testing.T) {
	clock := newScriptedClock(time.Date(2026, 12, 20, 10, 0, 0, 0, time.UTC))
	makeBackend := func(decodeDur time.Duration, outTokens int64) *scriptedStreamBackend {
		return &scriptedStreamBackend{
			id: "openai",
			streamFn: func(context.Context, tukamodel.Request) tukamodel.EventStream {
				return func(yield func(tukamodel.StreamEvent, error) bool) {
					clock.Advance(200 * time.Millisecond)
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, Delta: "OK"}, nil) {
						return
					}
					clock.Advance(decodeDur)
					usage := contracts.TokenUsage{InputTokens: 50, OutputTokens: outTokens, TotalTokens: 50 + outTokens}
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventUsage, Usage: &usage}, nil) {
						return
					}
					yield(tukamodel.StreamEvent{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}}, nil)
				}
			},
		}
	}

	var last contracts.LiveLLMMetrics
	mainBridge := &Bridge{Backend: makeBackend(20*time.Millisecond, 2), DefaultModel: "gpt-test", Role: "main", Now: clock.Now}
	ctx := WithLiveMetricsObserver(context.Background(), func(m contracts.LiveLLMMetrics) { last = m })
	req := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("ok", genai.RoleUser)}}
	for _, err := range mainBridge.GenerateContent(ctx, req, true) {
		if err != nil {
			t.Fatalf("GenerateContent: %v", err)
		}
	}
	if last.Phase != "done" || last.DecodeTPS != 0 {
		t.Fatalf("short output should suppress TPS, got %+v", last)
	}

	for _, role := range []string{"summary", "worker"} {
		called := false
		b := &Bridge{Backend: makeBackend(500*time.Millisecond, 50), DefaultModel: "gpt-test", Role: role, Now: clock.Now}
		roleCtx := WithLiveMetricsObserver(context.Background(), func(contracts.LiveLLMMetrics) { called = true })
		for _, err := range b.GenerateContent(roleCtx, req, true) {
			if err != nil {
				t.Fatalf("GenerateContent(%s): %v", role, err)
			}
		}
		if called {
			t.Fatalf("role %q must not emit live metrics to main observer", role)
		}
	}
}

func TestLiveThroughputUsesCumulativeActiveTime(t *testing.T) {
	start := time.Unix(1, 0)
	var frames []contracts.LiveLLMMetrics
	tracker := streamThroughputTracker{start: start, observe: func(m contracts.LiveLLMMetrics) {
		frames = append(frames, m)
	}}
	first := start.Add(time.Second)
	tracker.delta(first, "thinking", "one two three four five six seven eight nine ten")
	tracker.delta(first.Add(100*time.Millisecond), "text", " next")
	tracker.toolDelta(first.Add(399*time.Millisecond), "fc_1", " argument")
	if len(frames) != 1 || frames[0].TTFTMs != 1000 || frames[0].DecodeTPS != 0 {
		t.Fatalf("expected immediate TTFT and throttled phase changes: %+v", frames)
	}
	tracker.delta(first.Add(400*time.Millisecond), "text", " more")
	if len(frames) != 2 || frames[1].DecodeTPS <= 0 || !frames[1].Estimated {
		t.Fatalf("missing first estimate: %+v", frames)
	}
	tracker.hostedTool(first.Add(time.Second), "in_progress")
	tracker.hostedTool(first.Add(3*time.Second), "interpreting")
	tracker.hostedTool(first.Add(5*time.Second), "completed")
	if len(frames) != 2 {
		t.Fatalf("hosted tool generated redundant updates: %+v", frames)
	}
	tracker.delta(first.Add(8*time.Second), "text", " end")
	if len(frames) != 3 {
		t.Fatalf("missing resumed output: %+v", frames)
	}
	m := frames[2]
	if m.DecodeMs != 4000 || m.OutputTokens <= frames[1].OutputTokens ||
		m.DecodeTPS != math.Round(float64(m.OutputTokens)*10/4)/10 {
		t.Fatalf("want all tokens over 4 active seconds, got %+v", m)
	}
	tracker.reset(first.Add(9 * time.Second))
	tracker.delta(first.Add(9100*time.Millisecond), "text", "retry")
	if len(frames) != 5 || frames[3].Phase != "prefill" || frames[4].TTFTMs != 100 ||
		frames[4].DecodeTPS != 0 || frames[4].OutputTokens >= m.OutputTokens {
		t.Fatalf("retry retained stale estimates: %+v", frames)
	}
}
