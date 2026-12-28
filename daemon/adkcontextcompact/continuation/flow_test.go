package continuation_test

import (
	"context"
	"errors"
	"fmt"
	"iter"
	"sync"
	"testing"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/continuation"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type fixtureModel struct{}

func (fixtureModel) Name() string                     { return "continuation-fixture" }
func (fixtureModel) Capabilities() model.Capabilities { return model.Capabilities{} }
func (fixtureModel) GenerateContent(ctx context.Context, _ *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		id := ctx.(agent.InvocationContext).Session().ID()
		r := &model.LLMResponse{TurnComplete: true, Content: genai.NewContentFromText("progress", genai.RoleModel)}
		switch {
		case id == "thought":
			r.Content.Parts[0].Thought = true
		case continuation.Input(ctx) == nil:
			continuation.Request(ctx, r, id, errors.New("exhausted"))
		case continuation.Input(ctx) != id:
			yield(nil, errors.New("cross-session payload"))
			return
		default:
			r.Content.Parts[0].Text = id
		}
		yield(r, nil)
	}
}

func TestFlowIsolationAndNativeThoughtLimit(t *testing.T) {
	root, err := continuation.NewChatAgent(llmagent.Config{Name: "chat", Mode: llmagent.ModeChat, Model: fixtureModel{}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "test", Agent: root, SessionService: session.InMemoryService(), AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	for i := range 10 {
		wg.Go(func() {
			id := fmt.Sprintf("s%d", i)
			if i == 0 {
				id = "thought"
			}
			n := 0
			for e, err := range r.Run(t.Context(), "u", id, genai.NewContentFromText("start", genai.RoleUser), agent.RunConfig{MaxLLMCalls: 11}) {
				if err != nil {
					t.Error(err)
					return
				}
				n++
				if id == "thought" {
					if continuation.Pending(e) {
						t.Error("ordinary thought marked pending")
					}
					continue
				}
				if n == 1 && (continuation.IsFinalResponse(e) || e.Partial || !continuation.Pending(e)) {
					t.Error("progress exposed as an answer")
				}
				if n == 2 && (!continuation.IsFinalResponse(e) || e.Content.Parts[0].Text != id) {
					t.Error("lost or mixed up payload")
				}
			}
			if id == "thought" && n != 10 || id != "thought" && n != 2 {
				t.Errorf("%s: %d steps", id, n)
			}
		})
	}
	wg.Wait()
}

func TestAfterModelReplacementDropsRequest(t *testing.T) {
	root, err := continuation.NewChatAgent(llmagent.Config{Name: "chat", Mode: llmagent.ModeChat, Model: fixtureModel{}, AfterModelCallbacks: []llmagent.AfterModelCallback{
		func(_ agent.Context, r *model.LLMResponse, _ error) (*model.LLMResponse, error) {
			copy := *r
			return &copy, nil
		},
	}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "test", Agent: root, SessionService: session.InMemoryService(), AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	n := 0
	for e, err := range r.Run(t.Context(), "u", "s", genai.NewContentFromText("start", genai.RoleUser), agent.RunConfig{MaxLLMCalls: 1}) {
		if err != nil || !continuation.IsFinalResponse(e) {
			t.Fatalf("unexpected continuation: %v", err)
		}
		n++
	}
	if n != 1 {
		t.Fatalf("got %d replies", n)
	}
}
