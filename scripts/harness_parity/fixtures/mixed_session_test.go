// Installed only in the two disposable agentapp packages by the paired test.
// A session's seed does not depend on the preceding session or worker order.
package agentapp

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"hash"
	"iter"
	"math/rand/v2"
	"sync/atomic"
	"testing"
	"time"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type mixedSession struct {
	random                  *rand.Rand
	trace                   hash.Hash
	turn, next, rounds      int
	calls                   [][2]string
	errors, unknown, frames int
	tools                   atomic.Int32
}

type mixedArgs struct {
	Value int    `json:"value"`
	Label string `json:"label"`
}

func (*mixedSession) Name() string                     { return "synthetic" }
func (*mixedSession) Capabilities() model.Capabilities { return model.Capabilities{} }

// Compare the actual input of every generation as well as the emitted and
// persisted observations. Session-local IDs and wall-clock times are excluded.
func (m *mixedSession) record(kind string, fields ...any) {
	b, err := json.Marshal(fields)
	if err != nil {
		panic(err)
	}
	fmt.Fprintf(m.trace, "%s %s\n", kind, b)
}

func (m *mixedSession) GenerateContent(_ context.Context, req *model.LLMRequest, stream bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.record("request", stream, req.Model, req.Contents, req.Config)
		r := m.random
		step := m.next
		m.next++
		if stream {
			for j := range r.IntN(5) {
				m.frames++
				if !yield(&model.LLMResponse{Partial: true, Content: genai.NewContentFromText(fmt.Sprintf("片 %d/%d", step, j), genai.RoleModel)}, nil) {
					return
				}
			}
		}
		content := &genai.Content{Role: genai.RoleModel}
		if r.IntN(2) == 0 {
			content.Parts = append(content.Parts, &genai.Part{Text: "thought", Thought: true, ThoughtSignature: []byte{42, 1, byte(step)}})
		}
		if step < m.rounds {
			if r.IntN(2) == 0 {
				content.Parts = append(content.Parts, &genai.Part{Text: "before"})
			}
			for i := range 1 + r.IntN(6) {
				name := "lookup"
				switch r.IntN(7) {
				case 0:
					name = "missing"
					m.unknown++
				case 1:
					name = "failure"
					m.errors++
				}
				id := fmt.Sprintf("t%d_s%d_i%d", m.turn, step, i)
				content.Parts = append(content.Parts, &genai.Part{
					ThoughtSignature: []byte{0, 255, byte(i)},
					FunctionCall: &genai.FunctionCall{
						ID: id, Name: name,
						Args: map[string]any{"value": i, "label": "🐰\n引号\" " + id},
					},
				})
				m.calls = append(m.calls, [2]string{id, name})
			}
		} else {
			content.Parts = append(content.Parts, &genai.Part{Text: fmt.Sprintf("answer %d", m.turn)})
		}
		yield(&model.LLMResponse{
			Content: content, TurnComplete: true,
			UsageMetadata: &genai.GenerateContentResponseUsageMetadata{
				PromptTokenCount: 37, CandidatesTokenCount: 11, TotalTokenCount: 48,
			},
		}, nil)
	}
}

func TestHarnessMixedSession(t *testing.T) {
	const base = 20261228
	ctx := context.Background()
	for trial := range 4096 {
		rng := rand.New(rand.NewPCG(base, uint64(trial+1)))
		m := &mixedSession{random: rng, trace: sha256.New()}
		var tools []tool.Tool
		// No real tools, providers or network calls. A third name stays unregistered.
		for _, name := range []string{"lookup", "failure"} {
			fn, err := functiontool.New(functiontool.Config{Name: name, Description: "fixture"}, func(tc agent.Context, in mixedArgs) (map[string]any, error) {
				m.tools.Add(1)
				if name == "failure" {
					return nil, errors.New("scripted failure")
				}
				return map[string]any{"value": in.Value, "id": tc.FunctionCallID(), "label": in.Label}, nil
			})
			if err != nil {
				t.Fatal(err)
			}
			tools = append(tools, fn)
		}
		a, err := New(Config{Model: m, Tools: tools, Now: func() time.Time { return time.Unix(1735689600, 0).UTC() }})
		if err != nil {
			t.Fatal(err)
		}
		store := session.InMemoryService()
		run, err := runner.New(runner.Config{AppName: "mixed", Agent: a, SessionService: store, AutoCreateSession: true})
		if err != nil {
			t.Fatal(err)
		}
		turns := 1 + rng.IntN(5)
		steps, events, previews, receipts := 0, 0, 0, 0
		invocations := make(map[string]bool, turns)
		for turn := range turns {
			id := ""
			m.turn, m.next, m.rounds = turn, 0, rng.IntN(4)
			cfg := agent.RunConfig{MaxLLMCalls: m.rounds + 1}
			if rng.IntN(2) == 1 {
				cfg.StreamingMode = agent.StreamingModeSSE
			}
			msg := genai.NewContentFromText(fmt.Sprintf("input %d — 测试", turn), genai.RoleUser)
			for e, err := range run.Run(ctx, "user", "mixed-session", msg, cfg, runner.WithYieldUserMessage()) {
				if err != nil || e == nil {
					t.Fatalf("trial %d turn %d: %v", trial, turn, err)
				}
				if id == "" {
					if e.Author != "user" || e.InvocationID == "" || invocations[e.InvocationID] {
						t.Fatalf("trial %d turn %d: missing or repeated invocation", trial, turn)
					}
					id = e.InvocationID
					invocations[id] = true
				}
				if e.InvocationID != id {
					t.Fatalf("trial %d turn %d: event from another invocation", trial, turn)
				}
				m.record("event", e.Author, e.Content, e.TurnComplete, e.Partial, e.UsageMetadata, e.ErrorCode, e.ErrorMessage)
				if e.Partial {
					previews++
				} else {
					events++
				}
				if e.Content == nil {
					continue
				}
				for _, p := range e.Content.Parts {
					reply := p.FunctionResponse
					if reply == nil {
						continue
					}
					if receipts >= len(m.calls) || m.calls[receipts] != [2]string{reply.ID, reply.Name} {
						t.Fatalf("trial %d turn %d: out-of-order receipt %d", trial, turn, receipts)
					}
					if reply.Name == "lookup" {
						if reply.Response["id"] != reply.ID {
							t.Fatalf("trial %d turn %d: mismatched result %d", trial, turn, receipts)
						}
					} else if reason, ok := reply.Response["error"].(string); !ok || reason == "" {
						t.Fatalf("trial %d turn %d: missing error receipt %d", trial, turn, receipts)
					}
					receipts++
				}
			}
			if m.next != m.rounds+1 {
				t.Fatalf("trial %d step mismatch", trial)
			}
			steps += m.next
		}
		got, err := store.Get(ctx, &session.GetRequest{AppName: "mixed", UserID: "user", SessionID: "mixed-session"})
		if err != nil {
			t.Fatal(err)
		}
		history := got.Session.Events()
		if events != 2*steps || history.Len() != events || previews != m.frames ||
			receipts != len(m.calls) || int(m.tools.Load()) != len(m.calls)-m.unknown {
			t.Fatalf("trial %d event=%d history=%d steps=%d previews=%d/%d receipts=%d/%d tools=%d/%d",
				trial, events, history.Len(), steps, previews, m.frames, receipts, len(m.calls), m.tools.Load(), len(m.calls)-m.unknown)
		}
		for i := range history.Len() {
			e := history.At(i)
			if e.Partial || !invocations[e.InvocationID] {
				t.Fatalf("trial %d: unexpected stored event %d", trial, i)
			}
			m.record("stored", e.Author, e.Content, e.TurnComplete, e.Partial, e.UsageMetadata, e.ErrorCode, e.ErrorMessage)
		}
		t.Logf(`HARNESS_V1 mixed {"trial":%d,"turns":%d,"steps":%d,"events":%d,"previews":%d,"receipts":%d,"failures":%d,"unknown":%d,"digest":"%x"}`,
			trial, turns, steps, events, previews, receipts, m.errors, m.unknown, m.trace.Sum(nil))
	}
}
