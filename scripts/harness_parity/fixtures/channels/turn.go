// Installed only inside the two temporary test trees.
package channeltest

import (
	"context"
	"encoding/json"
	"errors"
	"iter"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// Turn exercises a real channel, the app's normal model runner and a tool.
// The model and tool are local. No connector or provider credential is used.
type Turn struct {
	Runner          *runner.Runner
	sessions        session.Service
	prompt, answer  string
	requests, calls atomic.Int32
}

func (m *Turn) Name() string                     { return "channel_script" }
func (m *Turn) Capabilities() model.Capabilities { return model.Capabilities{} }

func New(t *testing.T, svc session.Service, prompt, answer string) *Turn {
	t.Helper()
	m := &Turn{sessions: svc, prompt: prompt, answer: answer}
	type input struct {
		Slot string `json:"slot"`
	}
	check, err := functiontool.New(functiontool.Config{Name: "channel_check", Description: "offline"}, func(_ agent.Context, in input) (map[string]any, error) {
		if m.calls.Add(1) != 1 || in.Slot != "A" {
			return nil, errors.New("wrong or repeated channel effect")
		}
		return map[string]any{"value": "confirmed"}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	a, err := agentapp.New(agentapp.Config{Name: "channel_fixture", Instruction: "fixture", Model: m, Tools: []tool.Tool{check}, Now: func() time.Time { return time.Unix(1700000000, 0).UTC() }})
	if err != nil {
		t.Fatal(err)
	}
	m.Runner, err = runner.New(runner.Config{AppName: "tuka", Agent: a, SessionService: svc, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	return m
}

func (m *Turn) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		n := m.requests.Add(1)
		var trail []string
		for _, c := range req.Contents {
			trail = m.trail(trail, c)
		}
		want := []string{"input", "call", "receipt"}
		if n > 2 || req.Tools["channel_check"] == nil || !slices.Equal(trail, want[:2*n-1]) {
			yield(nil, errors.New("channel input or receipt was lost, duplicated or changed"))
			return
		}
		c := genai.NewContentFromText(m.answer, genai.RoleModel)
		if n == 1 {
			c = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "channel-id", Name: "channel_check", Args: map[string]any{"slot": "A"}}}}}
		}
		yield(&model.LLMResponse{Content: c, TurnComplete: true}, nil)
	}
}

func (m *Turn) trail(trail []string, c *genai.Content) []string {
	if c == nil {
		return trail
	}
	for _, part := range c.Parts {
		switch {
		case c.Role == genai.RoleUser && strings.Contains(part.Text, m.prompt):
			trail = append(trail, "input")
		case part.FunctionCall != nil:
			call := part.FunctionCall
			if call.Name != "channel_check" || call.ID != "channel-id" || call.Args["slot"] != "A" {
				return append(trail, "wrong_call")
			}
			trail = append(trail, "call")
		case part.FunctionResponse != nil:
			r := part.FunctionResponse
			if r.ID != "channel-id" || r.Name != "channel_check" || r.Response["value"] != "confirmed" {
				return append(trail, "wrong_receipt")
			}
			trail = append(trail, "receipt")
		case c.Role == genai.RoleModel && part.Text == m.answer:
			trail = append(trail, "answer")
		}
	}
	return trail
}

func (m *Turn) Check(t *testing.T, user, id string, delivered int) {
	t.Helper()
	full, err := m.sessions.Get(t.Context(), &session.GetRequest{AppName: "tuka", UserID: user, SessionID: id})
	if err != nil {
		t.Fatal(err)
	}
	var trail []string
	for event := range full.Session.Events().All() {
		if event.Partial {
			t.Fatal("stored channel preview")
		}
		trail = m.trail(trail, event.Content)
	}
	if m.requests.Load() != 2 || m.calls.Load() != 1 || !slices.Equal(trail, []string{"input", "call", "receipt", "answer"}) {
		t.Fatalf("requests=%d effects=%d trail=%v", m.requests.Load(), m.calls.Load(), trail)
	}
	raw, err := json.Marshal(map[string]any{"requests": m.requests.Load(), "calls": m.calls.Load(), "trail": trail, "delivered": delivered})
	if err != nil {
		t.Fatal(err)
	}
	t.Logf("HARNESS_V1 channel %s", raw)
}
