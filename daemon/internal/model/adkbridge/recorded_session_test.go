package adkbridge

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"hash"
	"iter"
	"os"
	"reflect"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/turncontext"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// Only scripts/harness-replay.py opens the read-only DB. The child receives
// local ordinal numbers, flags and recorded contents via a pipe. There is no
// live provider, tool, file resolver, app session or network in here.
type recordedEvent struct {
	Provider         string
	Invocation       int
	User, Incomplete bool
	LongRunning      []string
	Content          *genai.Content
	Timestamp        time.Time
	Checkpoint       *session.EventCompaction
	Usage            *genai.GenerateContentResponseUsageMetadata
}

type replayReport struct {
	ContinuousSpans, ContinuousFullSessions, ContinuousRestoredSpans, ContinuousAfterCheckpoint int
	ContinuousSessions, ContinuousTurns, ContinuousSteps, ContinuousCalls                       int
	PrefixExtensions, LongestConversation                                                       int
	WireProfiles                                                                                map[string]int
	StateBindings, LegacyBindings, UnboundProbes                                                int
	Sessions, Events, Invocations, Contents, Calls, Receipts, SignedParts, ProjectedMessages    int
	RunnableSessions, Runnable, Steps, Executed, ParallelBatches                                int
	Excluded                                                                                    map[string]int
	Confirmations, MatchedAnchors, ResumedConfirmations, CancelledConfirmations                 int
	WithPrefix, PrefixEvents, FragmentBatches, FragmentCalls                                    int
	StoppedAfterInput, StoppedAfterBatch, BoundarySteps, BoundaryCalls                          int
	SnapshotTurns, SnapshotEvents                                                               int
	CheckpointSessions, CheckpointProbes, CheckpointHoles, CheckpointPrefixes                   int
	RetainedTextEvents                                                                          int
	UsageEvents, VerifiedUsage, RestoredUsage                                                   int
	WireRequests, WireItems, MediaPlaceholders                                                  int
}

type replayCall struct {
	call    *genai.FunctionCall
	receipt *genai.FunctionResponse
	used    *atomic.Bool
	resume  bool
}

type replayPrefix struct {
	size int
	body []byte
}

type replayModel struct {
	cold          [][sha256.Size]byte
	prefix        *replayPrefix
	input         *genai.Content
	snapshots     []*genai.Content
	steps         []replayStep
	next          int
	pending       map[string]replayCall
	requests      hash.Hash
	failure       string
	expectSummary *genai.Content
	retainedText  []*genai.Content
	wire          *replayReport
	provider      string
}

type replayStep struct {
	usage   *genai.GenerateContentResponseUsageMetadata
	content *genai.Content
	results *genai.Content
	calls   map[string]replayCall
}

func (m *replayModel) Name() string                      { return "offline" }
func (*replayModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }

var errReplayMismatch = errors.New("replay mismatch")

func (m *replayModel) GenerateContent(ctx context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		if m.next >= len(m.steps) || len(req.Contents) == 0 {
			m.failure = "empty_request"
			yield(nil, errReplayMismatch)
			return
		}
		if m.wire != nil {
			if err := replayWire(ctx, req, m.provider, m.requests, m.wire); err != nil {
				m.failure = err.Error()
				yield(nil, errReplayMismatch)
				return
			}
		}
		prev := m.input
		if m.next > 0 {
			// SDK-local IDs remain in persistent history but are removed from model input.
			prev = m.steps[m.next-1].results
			out := &genai.Content{Role: prev.Role, Parts: slices.Clone(prev.Parts)}
			for i, p := range out.Parts {
				if fr := p.FunctionResponse; fr != nil && strings.HasPrefix(fr.ID, "adk-") {
					part, reply := *p, *fr
					reply.ID = ""
					part.FunctionResponse = &reply
					out.Parts[i] = &part
				}
			}
			prev = out
		}
		// Each request must include the preceding receipt, in declaration
		// order. Hash the full projected prefix for the cross-run comparison.
		ordered := turncontext.ForModel(req.Contents)
		request, err := json.Marshal(ordered)
		if err != nil {
			m.failure = "request_projection"
			yield(nil, errReplayMismatch)
			return
		}
		if p := m.prefix; p != nil {
			if m.next >= len(m.cold) || sha256.Sum256(request) != m.cold[m.next] {
				m.failure = "chain_restored_mismatch"
				yield(nil, errReplayMismatch)
				return
			}
			if len(ordered) <= p.size {
				m.failure = "chain_truncated"
				yield(nil, errReplayMismatch)
				return
			}
			if p.size > 0 {
				previous, err := json.Marshal(ordered[:p.size])
				if err != nil || !bytes.Equal(p.body, previous) {
					m.failure = "chain_rewrote_prefix"
					yield(nil, errReplayMismatch)
					return
				}
			}
			p.size, p.body = len(ordered), request
		} else if m.cold != nil {
			m.cold = append(m.cold, sha256.Sum256(request))
		}
		actual := ordered[len(ordered)-1]
		if m.next == 0 && m.expectSummary != nil && !slices.ContainsFunc(ordered, func(c *genai.Content) bool {
			return c != nil && reflect.DeepEqual(c.Parts, m.expectSummary.Parts)
		}) {
			m.failure = "checkpoint_not_replayed"
			yield(nil, errReplayMismatch)
			return
		}
		if m.next == 0 && len(m.retainedText) > 0 {
			// Check the original, uncompressed text events by value, not
			// just the hole count. Exclude the synthetic follow-up and
			// consume each match once if the same text occurs repeatedly.
			candidates := slices.Clone(ordered[:len(ordered)-1])
			for _, want := range m.retainedText {
				i := slices.IndexFunc(candidates, func(c *genai.Content) bool {
					return c != nil && reflect.DeepEqual(c, want)
				})
				if i < 0 {
					m.failure = "checkpoint_text_lost"
					yield(nil, errReplayMismatch)
					return
				}
				candidates[i] = nil
			}
		}
		if n := len(m.snapshots); m.next == 0 && n != 0 {
			if len(ordered) <= n || !reflect.DeepEqual(ordered[len(ordered)-n-1:len(ordered)-1], m.snapshots) {
				m.failure = "snapshot_order"
				yield(nil, errReplayMismatch)
				return
			}
		}
		wantBytes, _ := json.Marshal(prev)
		gotBytes, _ := json.Marshal(actual)
		m.requests.Write(request)
		m.requests.Write([]byte{'\n'})
		if !bytes.Equal(wantBytes, gotBytes) {
			m.failure = "receipt"
			for i, p := range actual.Parts {
				if i >= len(prev.Parts) || p.FunctionResponse == nil || prev.Parts[i].FunctionResponse == nil {
					continue
				}
				a, b := p.FunctionResponse, prev.Parts[i].FunctionResponse
				if a.ID != b.ID {
					m.failure = "receipt_order"
					break
				}
				if a.Name != b.Name {
					m.failure = "receipt_name"
					break
				}
				if !reflect.DeepEqual(a.Response, b.Response) {
					m.failure = "receipt_value"
					if a.Response["error"] != nil {
						m.failure = "receipt_error"
					}
					break
				}
			}
			if m.next == 0 {
				m.failure = "user_input"
			} else if len(actual.Parts) != len(prev.Parts) {
				m.failure = "receipt_size"
			} else if actual.Role != prev.Role {
				m.failure = "receipt_role"
			} else if actual.Parts[0].FunctionResponse == nil {
				m.failure = "receipt_kind"
			} else if actual.Parts[0].FunctionResponse.ID != prev.Parts[0].FunctionResponse.ID {
				m.failure = "receipt_id"
			}
			yield(nil, errReplayMismatch)
			return
		}
		step := m.steps[m.next]
		m.pending = step.calls
		m.next++
		yield(&adkmodel.LLMResponse{Content: step.content, UsageMetadata: step.usage, TurnComplete: true}, nil)
	}
}

type replayTool struct {
	name  string
	model *replayModel
}

func (t replayTool) Name() string      { return t.name }
func (replayTool) Description() string { return "recorded response" }
func (replayTool) IsLongRunning() bool { return false }
func (t replayTool) Declaration() *genai.FunctionDeclaration {
	return &genai.FunctionDeclaration{Name: t.name}
}
func (t replayTool) ProcessRequest(_ agent.Context, req *adkmodel.LLMRequest) error {
	if req.Tools == nil {
		req.Tools = map[string]any{}
	}
	req.Tools[t.name] = t
	return nil
}
func (t replayTool) Run(ctx agent.Context, args any) (map[string]any, error) {
	entry, ok := t.model.pending[ctx.FunctionCallID()]
	if !ok || entry.call.Name != t.name || entry.receipt == nil || entry.used.Swap(true) {
		return nil, errReplayMismatch
	}
	if entry.resume && (ctx.ToolConfirmation() == nil || !ctx.ToolConfirmation().Confirmed || ctx.InvocationID() != "parked") {
		return nil, errReplayMismatch
	}
	want := entry.call.Args
	if want == nil {
		want = map[string]any{}
	}
	if !reflect.DeepEqual(want, args) {
		return nil, errReplayMismatch
	}
	return entry.receipt.Response, nil
}

// Select by recorded structure before running either kernel. Never turn an
// unknown side effect into a mock success or fabricate a missing result.
func (m *replayModel) load(events []recordedEvent) string {
	for _, e := range events {
		if e.Incomplete {
			return "incomplete"
		}
		c := e.Content
		if c == nil {
			continue
		}
		if e.User {
			if m.input != nil || len(m.steps) != 0 {
				return "control"
			}
			m.input = c
			continue
		}
		if c.Role == genai.RoleModel {
			if len(m.steps) > 0 {
				last := m.steps[len(m.steps)-1]
				if last.results == nil {
					return "non_tool_continuation"
				}
			}
			step := replayStep{content: c, usage: e.Usage, calls: map[string]replayCall{}}
			for _, p := range c.Parts {
				if p == nil {
					return "empty_part"
				}
				if f := p.FunctionCall; f != nil {
					if f.Name == toolconfirmation.FunctionCallName {
						return "confirmation"
					}
					if _, ok := step.calls[f.ID]; ok || f.ID == "" || f.Name == "" {
						return "ambiguous_call"
					}
					step.calls[f.ID] = replayCall{call: f, used: new(atomic.Bool)}
				}
			}
			m.steps = append(m.steps, step)
			continue
		}
		if len(m.steps) == 0 && !e.User && c.Role == genai.RoleUser && m.input == nil {
			return "auxiliary_context"
		}
		if len(m.steps) == 0 || c.Role != genai.RoleUser {
			return "extra_input"
		}
		s := &m.steps[len(m.steps)-1]
		if s.results != nil || len(c.Parts) == 0 || len(c.Parts) != len(s.calls) {
			return "external_event"
		}
		for _, p := range c.Parts {
			if p == nil || p.FunctionResponse == nil {
				return "extra_input"
			}
			f := p.FunctionResponse
			row, ok := s.calls[f.ID]
			if !ok || row.receipt != nil || row.call.Name != f.Name || f.Response == nil || len(f.Parts) != 0 {
				return "unmatched_receipt"
			}
			row.receipt = f
			s.calls[f.ID] = row
		}
		s.results = c
	}
	if m.input == nil {
		if len(m.steps) == 0 {
			return "metadata_only"
		}
		return "missing_input"
	}
	for _, p := range m.input.Parts {
		if p == nil || p.FunctionCall != nil || p.FunctionResponse != nil {
			return "control"
		}
	}
	if len(m.steps) == 0 {
		return "input_boundary"
	}
	last := m.steps[len(m.steps)-1]
	if len(last.calls) != 0 {
		if last.results != nil {
			return "receipt_boundary"
		}
		return "unfinished_batch"
	}
	if !slices.ContainsFunc(last.content.Parts, func(p *genai.Part) bool { return !p.Thought }) {
		return "thought_only"
	}
	return ""
}

func seedRecordedPrefix(ctx context.Context, store session.Service, prefix []recordedEvent) (int, bool, error) {
	seeded := 0
	hasCheckpoint := false
	if len(prefix) != 0 {
		// Seed the original historical contents in chronological order. Only
		// local ordinals cross the boundary, never user or session identities.
		record, err := store.Create(ctx, &session.CreateRequest{AppName: "offline", UserID: "user", SessionID: "case"})
		if err != nil {
			return 0, false, errors.New("seed_session")
		}
		for _, row := range prefix {
			if (row.Content == nil && row.Checkpoint == nil) || row.Incomplete {
				continue
			}
			ev := session.NewEvent(ctx, fmt.Sprintf("previous-%d", row.Invocation))
			ev.Author = "recorded"
			if row.User {
				ev.Author = "user"
			}
			ev.Content = row.Content
			if !row.Timestamp.IsZero() {
				ev.Timestamp = row.Timestamp
			}
			ev.LongRunningToolIDs = row.LongRunning
			ev.UsageMetadata = row.Usage
			if row.Checkpoint != nil {
				hasCheckpoint = true
				ev.Author = "system"
				ev.Actions.Compaction = row.Checkpoint
			}
			ev.TurnComplete = true
			if err = store.AppendEvent(ctx, record.Session, ev); err != nil {
				return 0, false, errors.New("seed_event")
			}
			seeded++
		}
	}
	return seeded, hasCheckpoint, nil
}

func (m *replayModel) contextPlugin(store session.Service) (*plugin.Plugin, error) {
	return plugin.New(plugin.Config{Name: "recorded_context", BeforeRunCallback: func(ic agent.InvocationContext) (*genai.Content, error) {
		for i, content := range m.snapshots {
			ev := session.NewEvent(ic, fmt.Sprintf("snapshot-%s-%d", ic.InvocationID(), i))
			ev.Author, ev.Content = "recorded", content
			if err := store.AppendEvent(ic, ic.Session(), ev); err != nil {
				return nil, err
			}
		}
		return nil, nil
	}})
}

func (m *replayModel) run(ctx context.Context, report *replayReport, prefix []recordedEvent) error {
	known := map[string]bool{}
	var tools []tool.Tool
	expected := []*genai.Content{m.input}
	usage := []*genai.GenerateContentResponseUsageMetadata{nil}
	for _, s := range m.steps {
		expected = append(expected, s.content)
		usage = append(usage, s.usage)
		if s.results != nil {
			expected = append(expected, s.results)
			usage = append(usage, nil)
		}
		if len(s.calls) > 1 {
			report.ParallelBatches++
		}
		for _, p := range s.content.Parts {
			if f := p.FunctionCall; f != nil && !known[f.Name] {
				tools = append(tools, replayTool{name: f.Name, model: m})
				known[f.Name] = true
			}
		}
	}
	// Keep an independent copy. A kernel mutating a supplied Part must fail.
	before, err := json.Marshal(expected)
	if err != nil {
		return errReplayMismatch
	}
	a, err := llmagent.New(llmagent.Config{Name: "recorded", Model: m, Tools: tools})
	if err != nil {
		return errors.New("descriptor")
	}
	store := session.InMemoryService()
	seeded, hasCheckpoint, err := seedRecordedPrefix(ctx, store, prefix)
	if err != nil {
		return err
	}
	if seeded > 0 {
		report.WithPrefix++
		report.PrefixEvents += seeded
	}
	cfg := runner.Config{AppName: "offline", Agent: a, SessionService: store, AutoCreateSession: true}
	// Use the production summary replay path. Never generate a new summary.
	sum := &recordingSummarizer{err: errReplayMismatch}
	if hasCheckpoint {
		cfg.Compaction = compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: 1 << 30, Summarizer: sum})
		report.CheckpointPrefixes++
	}
	if len(m.snapshots) > 0 {
		// Copy only recorded BeforeRun snapshots, never read a live workspace.
		p, err := m.contextPlugin(store)
		if err != nil {
			return errors.New("snapshot_plugin")
		}
		cfg.PluginConfig = runner.PluginConfig{Plugins: []*plugin.Plugin{p}}
	}
	r, err := runner.New(cfg)
	if err != nil {
		return errors.New("runner")
	}
	var got []*genai.Content
	for e, err := range r.Run(ctx, "user", "case", m.input, agent.RunConfig{MaxLLMCalls: len(m.steps) + 1}, runner.WithYieldUserMessage()) {
		if err != nil || e == nil || e.Partial {
			if m.failure != "" {
				return errors.New(m.failure)
			}
			return errors.New("execution")
		}
		if len(got) >= len(usage) || !reflect.DeepEqual(usage[len(got)], e.UsageMetadata) {
			return errors.New("usage_mismatch")
		}
		if e.UsageMetadata != nil {
			report.VerifiedUsage++
			if json.NewEncoder(m.requests).Encode(e.UsageMetadata) != nil {
				return errors.New("usage_digest")
			}
		}
		got = append(got, e.Content)
		// Inject a consumer disconnect exactly at the last recorded boundary.
		// No model response is invented to complete an interrupted history.
		if len(got) == len(expected) && (len(m.steps) == 0 || m.steps[len(m.steps)-1].results != nil) {
			break
		}
	}
	if sum.calls != 0 {
		return errors.New("unexpected_summary")
	}
	if m.next != len(m.steps) || len(got) != len(expected) {
		return errors.New("steps")
	}
	for _, step := range m.steps {
		for _, call := range step.calls {
			if !call.used.Load() {
				return errors.New("missing_execution")
			}
			report.Executed++
		}
	}
	out, err := json.Marshal(got)
	if err != nil || !bytes.Equal(before, out) {
		return errors.New("emitted_content")
	}
	stored, err := store.Get(ctx, &session.GetRequest{AppName: "offline", UserID: "user", SessionID: "case"})
	if err != nil || stored.Session.Events().Len() != seeded+len(got)+len(m.snapshots) {
		return errors.New("event_count")
	}
	if m.wire != nil {
		i := 0
		for _, row := range prefix {
			if (row.Content == nil && row.Checkpoint == nil) || row.Incomplete {
				continue
			}
			event := stored.Session.Events().At(i)
			if !reflect.DeepEqual(event.UsageMetadata, row.Usage) {
				return errors.New("restored_usage")
			}
			if row.Usage != nil {
				m.wire.RestoredUsage++
			}
			i++
		}
	}
	if len(m.snapshots) > 0 {
		got = slices.Insert(got, 1, m.snapshots...)
		usage = slices.Insert(usage, 1, make([]*genai.GenerateContentResponseUsageMetadata, len(m.snapshots))...)
		report.SnapshotTurns++
		report.SnapshotEvents += len(m.snapshots)
	}
	for i, content := range got {
		event := stored.Session.Events().At(seeded + i)
		if !reflect.DeepEqual(event.UsageMetadata, usage[i]) {
			return errors.New("stored_usage")
		}
		if !reflect.DeepEqual(event.Content, content) {
			return errors.New("stored_content")
		}
	}
	report.Runnable++
	report.Steps += m.next
	return nil
}

// Exercise the acknowledgement boundary separately from a tool batch. The
// two ask_user receipts have the same original call ID. Only an actual
// matched user answer and the second recorded receipt allow this replay.
func replayConfirmation(ctx context.Context, rows []recordedEvent, digest hash.Hash, report *replayReport) (bool, error) {
	if len(rows) != 5 || !rows[3].User {
		return false, nil
	}
	for i, r := range rows {
		if r.Incomplete || (i != 3 && r.User) || r.Content == nil || r.Invocation != rows[0].Invocation {
			return false, nil
		}
	}
	var ask *genai.FunctionCall
	for _, p := range rows[0].Content.Parts {
		if p != nil && p.FunctionCall != nil && p.FunctionCall.Name == "ask_user" {
			if ask != nil {
				return false, nil
			}
			ask = p.FunctionCall
		}
	}
	for _, r := range rows[1:] {
		if len(r.Content.Parts) != 1 || r.Content.Parts[0] == nil {
			return false, nil
		}
	}
	pending := rows[1].Content.Parts[0].FunctionResponse
	question := rows[2].Content.Parts[0].FunctionCall
	answer := rows[3].Content.Parts[0].FunctionResponse
	receipt := rows[4].Content.Parts[0].FunctionResponse
	if ask == nil || pending == nil || question == nil || answer == nil || receipt == nil ||
		question.Name != toolconfirmation.FunctionCallName || answer.Name != question.Name || answer.ID != question.ID ||
		!slices.Contains(rows[2].LongRunning, question.ID) ||
		pending.Name != ask.Name || pending.ID != ask.ID || receipt.Name != ask.Name || receipt.ID != ask.ID || receipt.Response == nil {
		return false, nil
	}
	// The API closes cancellations by appending these two events directly.
	// A negative control never enters either runner or calls a mock tool.
	confirmed, ok := answer.Response["confirmed"].(bool)
	if !ok {
		return false, nil
	}
	if !confirmed {
		if receipt.Response["status"] != hitl.StatusCancelled {
			return false, errors.New("cancellation_receipt")
		}
		report.CancelledConfirmations++
		return false, nil
	}
	store := session.InMemoryService()
	created, err := store.Create(ctx, &session.CreateRequest{AppName: "offline", UserID: "user", SessionID: "question"})
	if err != nil {
		return false, errors.New("confirmation_seed")
	}
	for _, row := range rows[:3] {
		e := session.NewEvent(ctx, "parked")
		e.Author = "recorded"
		e.Content = row.Content
		e.TurnComplete = true
		e.LongRunningToolIDs = row.LongRunning
		if err := store.AppendEvent(ctx, created.Session, e); err != nil {
			return false, errors.New("confirmation_seed")
		}
	}
	// Feed a synthetic final marker only after the first request following
	// the resume has been checked against the stored answered receipt.
	used := new(atomic.Bool)
	m := &replayModel{
		requests: digest, next: 1,
		pending: map[string]replayCall{ask.ID: {call: ask, receipt: receipt, used: used, resume: true}},
		steps:   []replayStep{{results: rows[4].Content}, {content: genai.NewContentFromText("control end", genai.RoleModel)}},
	}
	a, err := llmagent.New(llmagent.Config{Name: "recorded", Model: m, Tools: []tool.Tool{replayTool{name: ask.Name, model: m}}})
	if err != nil {
		return false, errors.New("confirmation_descriptor")
	}
	r, err := runner.New(runner.Config{AppName: "offline", Agent: a, SessionService: store})
	if err != nil {
		return false, errors.New("confirmation_runner")
	}
	got := 0
	for e, err := range r.Run(ctx, "user", "question", rows[3].Content, agent.RunConfig{MaxLLMCalls: 1}, runner.WithYieldUserMessage()) {
		if err != nil || e == nil || e.Partial || e.InvocationID != "parked" {
			if m.failure != "" {
				return false, errors.New("confirmation_" + m.failure)
			}
			return false, errors.New("confirmation_execution")
		}
		if got < 2 {
			want, _ := json.Marshal(rows[got+3].Content)
			actual, err := json.Marshal(e.Content)
			if err != nil || !bytes.Equal(want, actual) {
				return false, errors.New("confirmation_event")
			}
		}
		got++
	}
	if got != 3 || m.next != 2 || !used.Load() {
		return false, errors.New("confirmation_count")
	}
	return true, nil
}

func replaySession(ctx context.Context, rows []recordedEvent, report *replayReport, digest hash.Hash) error {
	contents := make([]*genai.Content, 0, len(rows))
	byID := map[int][]recordedEvent{}
	startAt := map[int]int{}
	originals := map[int]map[string]*genai.FunctionCall{}
	var order []int
	sawCheckpoint := false
	for index, row := range rows {
		if row.Usage != nil {
			report.UsageEvents++
		}
		if cp := row.Checkpoint; cp != nil {
			if row.Incomplete || cp.CompactedContent == nil || cp.EndTimestamp.Before(cp.StartTimestamp) {
				return errors.New("invalid_checkpoint")
			}
			// Observe this checkpoint even if it is the last event or was
			// later subsumed. This separate probe is never counted as a turn.
			model := replayModel{
				input:         genai.NewContentFromText("checkpoint probe", genai.RoleUser),
				steps:         []replayStep{{content: genai.NewContentFromText("checkpoint probed", genai.RoleModel)}},
				expectSummary: cp.CompactedContent, requests: digest,
			}
			for _, ref := range cp.ExcludedEvents {
				for _, prior := range rows[:index] {
					if prior.Incomplete || prior.Content == nil || !ref.Timestamp.Equal(prior.Timestamp) || ref.InvocationID != fmt.Sprintf("previous-%d", prior.Invocation) {
						continue
					}
					parts := prior.Content.Parts
					if len(parts) == 1 && parts[0] != nil && parts[0].Text != "" && !parts[0].Thought {
						model.retainedText = append(model.retainedText, prior.Content)
					}
				}
			}
			if err := model.run(ctx, &replayReport{}, rows[:index+1]); err != nil {
				return err
			}
			report.CheckpointProbes++
			report.CheckpointHoles += len(cp.ExcludedEvents)
			report.RetainedTextEvents += len(model.retainedText)
			if !sawCheckpoint {
				report.CheckpointSessions++
				sawCheckpoint = true
			}
		}
		if _, ok := byID[row.Invocation]; !ok {
			order = append(order, row.Invocation)
			startAt[row.Invocation] = index
			originals[row.Invocation] = map[string]*genai.FunctionCall{}
		}
		byID[row.Invocation] = append(byID[row.Invocation], row)
		if row.Content == nil {
			continue
		}
		contents = append(contents, row.Content)
		for _, p := range row.Content.Parts {
			if p == nil {
				continue
			}
			if fc := p.FunctionCall; fc != nil {
				report.Calls++
				if fc.Name != toolconfirmation.FunctionCallName {
					originals[row.Invocation][fc.ID] = fc
				} else {
					report.Confirmations++
					if index >= 2 && index+2 < len(rows) {
						ok, err := replayConfirmation(ctx, rows[index-2:index+3], digest, report)
						if err != nil {
							return err
						}
						if ok {
							report.ResumedConfirmations++
						}
					}
					original, err := toolconfirmation.OriginalCallFrom(fc)
					if err == nil && original != nil && original.ID != "" {
						anchor := originals[row.Invocation][original.ID]
						if anchor != nil && anchor.Name == "ask_user" && original.Name == anchor.Name {
							args, err1 := json.Marshal(original.Args)
							want, err2 := json.Marshal(anchor.Args)
							if err1 == nil && err2 == nil && bytes.Equal(args, want) {
								report.MatchedAnchors++
							}
						}
					}
				}
			}
			if p.FunctionResponse != nil {
				report.Receipts++
			}
			if len(p.ThoughtSignature) > 0 {
				report.SignedParts++
			}
		}
	}
	report.Sessions++
	report.Events += len(rows)
	report.Invocations += len(order)
	report.Contents += len(contents)
	before, err := json.Marshal(contents)
	if err != nil {
		return errors.New("input")
	}
	for _, native := range []bool{false, true} {
		ordered := turncontext.ForModel(contents)
		projected, err := normalizeToolHistory(ordered, native)
		if err != nil {
			return errors.New("history_repair")
		}
		for _, c := range projected {
			if native {
				if json.NewEncoder(digest).Encode(c) != nil {
					return errors.New("native")
				}
				continue
			}
			messages, err := contentToMessages(c, genai.RoleUser)
			if err != nil || json.NewEncoder(digest).Encode(messages) != nil {
				return errors.New("projection")
			}
			report.ProjectedMessages += len(messages)
		}
	}
	after, err := json.Marshal(contents)
	if err != nil || !bytes.Equal(before, after) {
		return errors.New("mutated_history")
	}
	// Validate a deterministic next request even when the last invocation
	// ended at a recorded boundary. This probe has no registered tools.
	probe := replayModel{
		provider: rows[0].Provider,
		input:    genai.NewContentFromText("terminal request probe", genai.RoleUser),
		steps:    []replayStep{{content: genai.NewContentFromText("probe ok", genai.RoleModel)}},
		wire:     report, requests: digest,
	}
	if err := probe.run(ctx, &replayReport{}, rows); err != nil {
		return err
	}
	started := report.Runnable
	var continuous []replayModel
	for _, id := range order {
		m := replayModel{requests: digest}
		why := m.load(byID[id])
		start := startAt[id]
		if (why == "" || why == "receipt_boundary") && rows[start].Content == m.input {
			// Snapshot events have separate invocation IDs. Only include a
			// contiguous, explicitly paired group identified by the same
			// production ordering rule used during request construction.
			for _, row := range rows[start+1:] {
				if row.Content == nil || row.Incomplete || row.User || row.Invocation == id {
					break
				}
				pair := turncontext.ForModel([]*genai.Content{m.input, row.Content})
				if pair[1] != m.input {
					break
				}
				m.snapshots = append(m.snapshots, row.Content)
			}
		}
		if why != "" {
			report.Excluded[why]++
			if why == "input_boundary" || why == "receipt_boundary" {
				var counts replayReport
				if err := m.run(ctx, &counts, rows[:start]); err != nil {
					return err
				}
				if why == "input_boundary" {
					report.StoppedAfterInput++
				} else {
					report.StoppedAfterBatch++
				}
				report.VerifiedUsage += counts.VerifiedUsage
				report.CheckpointPrefixes += counts.CheckpointPrefixes
				report.BoundarySteps += counts.Steps
				report.BoundaryCalls += counts.Executed
				report.SnapshotTurns += counts.SnapshotTurns
				report.SnapshotEvents += counts.SnapshotEvents
				continue
			}
			// Recover only *complete* independent tool batches in a rejected
			// invocation. An explicit synthetic envelope asks for one model
			// step and observes the following request. Never fill in results.
			events := byID[id]
			for i := 0; i+1 < len(events); i++ {
				call, receipt := events[i], events[i+1]
				if call.User || receipt.User || call.Content == nil || call.Content.Role != genai.RoleModel || receipt.Content == nil || receipt.Content.Role != genai.RoleUser {
					continue
				}
				fragment := replayModel{requests: digest}
				cause := fragment.load([]recordedEvent{
					{User: true, Content: genai.NewContentFromText("batch start", genai.RoleUser)},
					call, receipt,
					{Content: genai.NewContentFromText("batch end", genai.RoleModel)},
				})
				if cause != "" || len(fragment.steps) != 2 || len(fragment.steps[0].calls) == 0 {
					continue
				}
				var counts replayReport
				if err := fragment.run(ctx, &counts, nil); err != nil {
					return err
				}
				report.VerifiedUsage += counts.VerifiedUsage
				report.FragmentBatches++
				report.FragmentCalls += counts.Executed
			}
			continue
		}
		m.cold = make([][sha256.Size]byte, 0, len(m.steps))
		if err := m.run(ctx, report, rows[:startAt[id]]); err != nil {
			return err
		}
		// Independent call counters: the first pass consumed every
		// recorded receipt once already.
		turn := replayModel{requests: digest, snapshots: m.snapshots, cold: m.cold}
		if turn.load(byID[id]) != "" {
			return errors.New("changed_turn")
		}
		continuous = append(continuous, turn)
	}
	if len(continuous) > 1 {
		if err := replayContinuous(ctx, rows, continuous, report); err != nil {
			return err
		}
	}
	if rechecked, err := json.Marshal(contents); err != nil || !bytes.Equal(before, rechecked) {
		return errors.New("mutated_prefix")
	}
	if started != report.Runnable {
		report.RunnableSessions++
	}
	return nil
}

func TestHarnessRecordedSessions(t *testing.T) {
	report := replayReport{Excluded: map[string]int{}}
	digest := sha256.New()
	if os.Getenv("TUKA_REPLAY_STDIN") != "1" {
		// The default suite uses only synthetic inputs.
		rows := []recordedEvent{
			{User: true, Content: genai.NewContentFromText("example", genai.RoleUser)},
			{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				{ThoughtSignature: []byte("sig"), FunctionCall: &genai.FunctionCall{ID: "x", Name: "a", Args: map[string]any{"q": "one"}}},
				{FunctionCall: &genai.FunctionCall{ID: "y", Name: "b", Args: map[string]any{"q": "two"}}},
			}}},
			{Content: &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{
				{FunctionResponse: &genai.FunctionResponse{ID: "x", Name: "a", Response: map[string]any{"result": "one"}}},
				{FunctionResponse: &genai.FunctionResponse{ID: "y", Name: "b", Response: map[string]any{"result": "two"}}},
			}}},
			{Content: genai.NewContentFromText("done", genai.RoleModel)},
		}
		if err := replaySession(t.Context(), rows, &report, digest); err != nil || report.Runnable != 1 || report.Executed != 2 || report.Steps != 2 || report.ParallelBatches != 1 {
			t.Fatalf("synthetic replay failed (%v)", err)
		}
		next := []recordedEvent{{Invocation: 1, User: true, Content: genai.NewContentFromText("follow up", genai.RoleUser)}, {Invocation: 1, Content: genai.NewContentFromText("answer", genai.RoleModel)}}
		series := append(rows, next...)
		summary := replayReport{Excluded: map[string]int{}}
		if err := replaySession(t.Context(), series, &summary, digest); err != nil || summary.WithPrefix != 1 || summary.PrefixEvents != 4 || summary.Runnable != 2 || summary.ContinuousSessions != 1 || summary.ContinuousTurns != 2 || summary.ContinuousFullSessions != 1 || summary.ContinuousSpans != 1 || summary.PrefixExtensions != 2 || summary.ContinuousCalls != 2 {
			t.Fatalf("prefix replay failed (%v)", err)
		}
		// A mismatch between independent restoration and a live run is
		// distinct from both implementations rewriting the same prefix.
		request := &adkmodel.LLMRequest{Contents: []*genai.Content{rows[0].Content, next[0].Content}}
		encoded, err := json.Marshal(request.Contents)
		if err != nil {
			t.Fatal(err)
		}
		for _, why := range []string{"chain_restored_mismatch", "chain_rewrote_prefix", "chain_truncated"} {
			probe := replayModel{
				requests: digest, input: next[0].Content, steps: []replayStep{{content: next[1].Content}},
				prefix: &replayPrefix{size: 1, body: []byte("changed")},
				cold:   [][sha256.Size]byte{sha256.Sum256(encoded)},
			}
			if why == "chain_restored_mismatch" {
				probe.cold[0][0] ^= 1
			}
			if why == "chain_truncated" {
				probe.prefix.size = 2
			}
			for _, err := range probe.GenerateContent(t.Context(), request, false) {
				if !errors.Is(err, errReplayMismatch) {
					t.Fatal("accepted altered history")
				}
			}
			if probe.failure != why || probe.next != 0 {
				t.Fatalf("missed %s: %s", why, probe.failure)
			}
		}
		base := time.Unix(100, 0)
		checkpoint := session.EventCompaction{
			StartTimestamp: base, EndTimestamp: base.Add(time.Second),
			CompactedContent: genai.NewContentFromText("compressed", genai.RoleModel),
			ExcludedEvents:   []session.EventRef{{InvocationID: "previous-0", Timestamp: base.Add(time.Second)}},
		}
		for i := range rows {
			rows[i].Timestamp = base
		}
		rows[3].Timestamp = base.Add(time.Second)
		rows[3].Usage = &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 23, CandidatesTokenCount: 7, TotalTokenCount: 30, CachedContentTokenCount: 16}
		series = slices.Concat(rows, []recordedEvent{{Invocation: 2, Timestamp: base.Add(2 * time.Second), Checkpoint: &checkpoint}}, next)
		summary = replayReport{Excluded: map[string]int{}}
		if err := replaySession(t.Context(), series, &summary, digest); err != nil || summary.CheckpointPrefixes != 1 || summary.CheckpointProbes != 1 || summary.CheckpointHoles != 1 || summary.RetainedTextEvents != 1 || summary.VerifiedUsage != 1 || summary.WireRequests != 1 || summary.RestoredUsage != 1 {
			t.Fatalf("checkpoint or usage replay failed (%v)", err)
		}
		last := []recordedEvent{{Invocation: 3, User: true, Content: genai.NewContentFromText("next", genai.RoleUser)}, {Invocation: 3, Content: genai.NewContentFromText("end", genai.RoleModel)}}
		summary = replayReport{Excluded: map[string]int{}}
		if err := replaySession(t.Context(), slices.Concat(series, last), &summary, digest); err != nil || summary.ContinuousSpans != 1 || summary.ContinuousAfterCheckpoint != 1 || summary.ContinuousTurns != 2 || summary.ContinuousFullSessions != 0 {
			t.Fatalf("restored chain: %v", err)
		}
		summary = replayReport{Excluded: map[string]int{}}
		if err := replaySession(t.Context(), rows[1:3], &summary, digest); err != nil || summary.Runnable != 0 || summary.FragmentBatches != 1 || summary.FragmentCalls != 2 {
			t.Fatalf("fragment replay failed (%v)", err)
		}
		summary = replayReport{Excluded: map[string]int{}}
		if err := replaySession(t.Context(), rows[:2], &summary, digest); err != nil || summary.Runnable != 0 || summary.FragmentBatches != 0 {
			t.Fatalf("unfinished call executed (%v)", err)
		}
		summary = replayReport{Excluded: map[string]int{}}
		if err := replaySession(t.Context(), rows[:1], &summary, digest); err != nil || summary.StoppedAfterInput != 1 || summary.BoundarySteps != 0 {
			t.Fatalf("input boundary allowed a generation (%v)", err)
		}
		input := genai.NewContentFromText("input with paired context", genai.RoleUser)
		input.Parts[0].PartMetadata = map[string]any{"tuka.turn.input.v1": "inv"}
		paired := []recordedEvent{
			{User: true, Content: input},
			{Invocation: 1, Content: turncontext.BeforeInput("inv", "workspace")},
			{Invocation: 2, Content: turncontext.BeforeInput("inv", "memory")},
		}
		paired = append(paired, rows[1:3]...)
		if err := replaySession(t.Context(), paired, &summary, digest); err != nil || summary.StoppedAfterBatch != 1 || summary.BoundaryCalls != 2 || summary.BoundarySteps != 1 || summary.SnapshotEvents != 2 || summary.SnapshotTurns != 1 || summary.Runnable != 0 {
			t.Fatalf("paired history did not stop at the last receipt (%v)", err)
		}
		call := &genai.FunctionCall{Name: "ask_user", ID: "question", Args: map[string]any{"prompt": "sample"}}
		parked := &genai.FunctionCall{Name: toolconfirmation.FunctionCallName, ID: "approval", Args: map[string]any{"originalFunctionCall": call}}
		confirmed := []recordedEvent{
			{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: call}}}},
			{Content: &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{Name: call.Name, ID: call.ID, Response: map[string]any{"status": "waiting"}}}}}},
			{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: parked}}}, LongRunning: []string{parked.ID}},
			{User: true, Content: &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{Name: parked.Name, ID: parked.ID, Response: map[string]any{"confirmed": true}}}}}},
			{Content: &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{Name: call.Name, ID: call.ID, Response: map[string]any{"status": "answered"}}}}}},
		}
		if ok, err := replayConfirmation(t.Context(), confirmed, digest, &summary); !ok || err != nil {
			t.Fatalf("synthetic confirmation replay failed (%v)", err)
		}
		confirmed[3].Content.Parts[0].FunctionResponse.Response["confirmed"] = false
		if ok, err := replayConfirmation(t.Context(), confirmed, digest, &summary); ok || err == nil {
			t.Fatal("false answer was accepted with a non-cancellation receipt")
		}
		confirmed[4].Content.Parts[0].FunctionResponse.Response["status"] = hitl.StatusCancelled
		if ok, err := replayConfirmation(t.Context(), confirmed, digest, &summary); ok || err != nil || summary.CancelledConfirmations != 1 {
			t.Fatal("cancelled answer was dispatched")
		}
		confirmed[2].LongRunning = nil
		if ok, err := replayConfirmation(t.Context(), confirmed, digest, &summary); ok || err != nil {
			t.Fatal("unanchored confirmation was replayed")
		}
		return
	}
	decoder := json.NewDecoder(os.Stdin)
	decoder.UseNumber()
	var salt []byte
	if decoder.Decode(&salt) != nil || len(salt) != 32 {
		t.Fatal("missing per-run salt")
	}
	digest.Write(salt)
	for {
		var rows []recordedEvent
		if decoder.Decode(&rows) != nil {
			t.Fatal("invalid or truncated session stream")
		}
		if len(rows) == 0 {
			break
		}
		if err := replaySession(t.Context(), rows, &report, digest); err != nil {
			t.Fatalf("replay check failed at session %d, completed %d (%v)", report.Sessions, report.Runnable, err)
		}
	}
	if report.Runnable == 0 {
		t.Fatal("no runnable sessions")
	}
	out, _ := json.Marshal(report)
	fmt.Printf("HARNESS_REPLAY %s %x\n", out, digest.Sum(nil))
}
