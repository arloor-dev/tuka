package adkbridge

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"slices"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// Pick maximal adjacent spans of complete turns. A checkpoint, partial
// event, unmatched snapshot or other extra content breaks the span. Each
// new span is independently seeded up to (but excluding) its first input.
func replayContinuous(ctx context.Context, rows []recordedEvent, turns []replayModel, report *replayReport) error {
	var stream []*genai.Content
	var positions []int
	starts := map[*genai.Content]int{}
	for i, row := range rows {
		if row.Incomplete || row.Checkpoint != nil {
			stream = append(stream, nil)
		} else if row.Content != nil {
			starts[row.Content] = len(stream)
			stream = append(stream, row.Content)
		} else {
			continue
		}
		positions = append(positions, i)
	}
	type match struct {
		turn replayModel
		end  int
	}
	matches := map[int]match{}
	for _, turn := range turns {
		start, ok := starts[turn.input]
		if !ok {
			continue
		}
		want := append([]*genai.Content{turn.input}, turn.snapshots...)
		for _, step := range turn.steps {
			want = append(want, step.content)
			if step.results != nil {
				want = append(want, step.results)
			}
		}
		end := start + len(want)
		// Pointers refer to the same decoded events. Never join two
		// otherwise identical messages from different locations.
		if end <= len(stream) && slices.Equal(want, stream[start:end]) {
			matches[start] = match{turn, end}
		}
	}
	before := report.ContinuousSpans
	for i := 0; i < len(stream); {
		start := i
		var group []replayModel
		for matches[i].end > i {
			group = append(group, matches[i].turn)
			i = matches[i].end
		}
		if len(group) == 0 {
			i++
			continue
		}
		if len(group) == 1 {
			continue
		}
		if err := replaySpan(ctx, rows[:positions[start]], stream[start:i], group, report); err != nil {
			return err
		}
		if start == 0 && i == len(stream) {
			report.ContinuousFullSessions++
		}
	}
	if report.ContinuousSpans > before {
		report.ContinuousSessions++
	}
	return nil
}

// One Runner, tool set, memory store and agent. Every request must exactly
// equal the cold projection obtained from the separately restored turn.
// The next generation must also preserve all previously sent contents.
func replaySpan(ctx context.Context, prior []recordedEvent, want []*genai.Content, turns []replayModel, report *replayReport) error {
	m := &replayModel{}
	known := map[string]bool{}
	var tools []tool.Tool
	for _, turn := range turns {
		for _, step := range turn.steps {
			for _, p := range step.content.Parts {
				if f := p.FunctionCall; f != nil && !known[f.Name] {
					known[f.Name] = true
					tools = append(tools, replayTool{name: f.Name, model: m})
				}
			}
		}
	}
	saved, err := json.Marshal(want)
	if err != nil {
		return errors.New("chain_input")
	}
	a, err := llmagent.New(llmagent.Config{Name: "recorded", Model: m, Tools: tools})
	if err != nil {
		return errors.New("chain_agent")
	}
	store := session.InMemoryService()
	p, err := m.contextPlugin(store)
	if err != nil {
		return errors.New("chain_plugin")
	}
	seeded, hasCheckpoint, err := seedRecordedPrefix(ctx, store, prior)
	if err != nil {
		return err
	}
	cfg := runner.Config{AppName: "offline", Agent: a, SessionService: store, AutoCreateSession: true, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{p}}}
	sum := &recordingSummarizer{err: errReplayMismatch}
	if hasCheckpoint {
		cfg.Compaction = compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: 1 << 30, Summarizer: sum})
	}
	r, err := runner.New(cfg)
	if err != nil {
		return errors.New("chain_runner")
	}
	prefix := replayPrefix{}
	seen := map[string]bool{}
	generations, calls := 0, 0
	for _, turn := range turns {
		*m = turn
		m.prefix = &prefix
		id := ""
		for e, err := range r.Run(ctx, "user", "case", turn.input, agent.RunConfig{MaxLLMCalls: len(turn.steps)}, runner.WithYieldUserMessage()) {
			if err != nil || e == nil || e.Partial {
				if m.failure != "" {
					return errors.New(m.failure)
				}
				return errors.New("chain_run")
			}
			if id == "" {
				if e.Author != "user" || e.InvocationID == "" || seen[e.InvocationID] {
					return errors.New("chain_invocation")
				}
				id = e.InvocationID
				seen[id] = true
			}
			if e.InvocationID != id {
				return errors.New("chain_wrong_invocation")
			}
		}
		if m.next != len(turn.steps) {
			return errors.New("chain_steps")
		}
		generations += m.next
		for _, step := range turn.steps {
			for _, entry := range step.calls {
				if !entry.used.Load() {
					return errors.New("chain_missing_call")
				}
				calls++
			}
		}
	}
	stored, err := store.Get(ctx, &session.GetRequest{AppName: "offline", UserID: "user", SessionID: "case"})
	if err != nil {
		return errors.New("chain_read")
	}
	var actual []*genai.Content
	history := stored.Session.Events()
	if history.Len() != seeded+len(want) || sum.calls != 0 {
		return errors.New("chain_count")
	}
	for i := seeded; i < history.Len(); i++ {
		actual = append(actual, history.At(i).Content)
	}
	if encoded, err := json.Marshal(actual); err != nil || !bytes.Equal(saved, encoded) {
		return errors.New("chain_history")
	}
	report.ContinuousSpans++
	if seeded > 0 {
		report.ContinuousRestoredSpans++
	}
	if hasCheckpoint {
		report.ContinuousAfterCheckpoint++
	}
	report.ContinuousTurns += len(turns)
	report.ContinuousSteps += generations
	report.ContinuousCalls += calls
	report.PrefixExtensions += generations - 1
	report.LongestConversation = max(report.LongestConversation, len(turns))
	return nil
}
