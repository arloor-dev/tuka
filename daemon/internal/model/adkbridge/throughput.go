package adkbridge

import (
	"context"
	"math"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
)

const liveMetricsInterval = 400 * time.Millisecond

type liveMetricsObserverKey struct{}

// WithLiveMetricsObserver receives snapshots synchronously on the model stream.
func WithLiveMetricsObserver(ctx context.Context, observer func(contracts.LiveLLMMetrics)) context.Context {
	return context.WithValue(ctx, liveMetricsObserverKey{}, observer)
}

// The bridge consumes events serially. Only output deltas drive live updates.
type streamThroughputTracker struct {
	observe                  func(contracts.LiveLLMMetrics)
	start, first, lastUpdate time.Time
	pauseStart               time.Time
	paused                   time.Duration
	// Active decode time before the first visible text or tool argument.
	visibleOffset           time.Duration
	hasVisible, rawThinking bool
	toolDeltas              map[string]bool
	pending                 strings.Builder
	tokens                  int64
}

func (t *streamThroughputTracker) reset(now time.Time) {
	if t.observe != nil && !t.first.IsZero() {
		t.observe(contracts.LiveLLMMetrics{Phase: "prefill"})
	}
	*t = streamThroughputTracker{start: now, observe: t.observe}
}

func (t *streamThroughputTracker) hostedTool(now time.Time, status string) {
	switch status {
	case "searching", "in_progress", "interpreting":
		if !t.first.IsZero() && t.pauseStart.IsZero() {
			t.pauseStart = now
		}
	default:
		t.resume(now)
	}
}

func (t *streamThroughputTracker) resume(now time.Time) {
	if !t.pauseStart.IsZero() {
		t.paused += now.Sub(t.pauseStart)
		t.pauseStart = time.Time{}
	}
}

func (t *streamThroughputTracker) toolDelta(now time.Time, id, delta string) {
	if delta == "" {
		return
	}
	if id != "" {
		if t.toolDeltas == nil {
			t.toolDeltas = make(map[string]bool)
		}
		t.toolDeltas[id] = true
	}
	t.delta(now, "tool_call", delta)
}

func (t *streamThroughputTracker) toolEnd(now time.Time, id string, call tukamodel.ToolCall) {
	// Some providers only supply arguments in the completed call.
	if !t.toolDeltas[id] && !t.toolDeltas[call.ID] {
		t.delta(now, "tool_call", call.Name+string(call.Arguments))
	}
}

func (t *streamThroughputTracker) delta(now time.Time, phase, text string) {
	if text == "" {
		return
	}
	t.resume(now)
	if t.first.IsZero() {
		t.first = now
	}
	active := now.Sub(t.first) - t.paused
	if !t.hasVisible && phase != "thinking" {
		t.hasVisible = true
		t.visibleOffset = active
	}
	t.pending.WriteString(text)
	if t.observe == nil || (!t.lastUpdate.IsZero() && now.Sub(t.lastUpdate) < liveMetricsInterval) {
		return
	}
	t.lastUpdate = now
	t.observe(t.snapshot(phase, t.estimate(), active, true))
}

func (t *streamThroughputTracker) estimate() int64 {
	t.tokens += int64(contextusage.CountTokens(t.pending.String()))
	t.pending.Reset()
	return t.tokens
}

func (t *streamThroughputTracker) snapshot(phase string, tokens int64, active time.Duration, estimated bool) contracts.LiveLLMMetrics {
	m := contracts.LiveLLMMetrics{
		Phase: phase, Estimated: estimated, OutputTokens: tokens,
		DecodeMs: max(0, active.Milliseconds()),
	}
	if !t.first.IsZero() {
		m.TTFTMs = max(0, t.first.Sub(t.start).Milliseconds())
	}
	if m.DecodeMs >= 100 && tokens >= 4 {
		m.DecodeTPS = math.Round(float64(tokens)*10000/float64(m.DecodeMs)) / 10
	}
	return m
}

func (t *streamThroughputTracker) finish(now time.Time, usage contracts.TokenUsage, gemini bool) contracts.LiveLLMMetrics {
	t.resume(now)
	var active time.Duration
	if !t.first.IsZero() {
		active = now.Sub(t.first) - t.paused
	}

	// Match the timed interval to the provider's token accounting. Gemini
	// reports reasoning separately, OpenAI-compatible providers include it.
	tokens := usage.OutputTokens
	estimated := usage.OutputTokens <= 0 && usage.ReasoningTokens <= 0
	switch {
	case estimated:
		tokens = t.estimate()
	case usage.ReasoningTokens > 0 && t.rawThinking:
		if gemini {
			tokens += usage.ReasoningTokens
		} else {
			tokens = max(tokens, usage.ReasoningTokens)
		}
	case usage.ReasoningTokens > 0:
		// A summary doesn't time hidden reasoning. Count only visible output.
		if !gemini {
			tokens -= usage.ReasoningTokens
		}
		active -= t.visibleOffset
		if !t.hasVisible || tokens <= 0 || active <= 0 {
			tokens, active = 0, 0
		}
	}
	m := t.snapshot("done", tokens, active, estimated)
	if t.observe != nil {
		t.observe(m)
	}
	return m
}
