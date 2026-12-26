// Package continuation adapts ADK v2.11's chat flow without patching ADK.
// Keep NewChatAgent in sync with agent/llmagent.(*llmAgent).run on upgrades.
package continuation

import (
	"context"
	"errors"
	"iter"
	"maps"
	"slices"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	agentinternal "google.golang.org/adk/v2/internal/agent"
	"google.golang.org/adk/v2/internal/llminternal"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
)

const marker = "tuka.model_continuation"
const maxContinuations = 2

// Pending is a display decision only. History never initiates a new call.
func Pending(e *session.Event) bool {
	return e != nil && e.CustomMetadata[marker] == true && eligible(e)
}

// IsFinalResponse adds the one decision that cannot be overridden on ADK's
// concrete *session.Event. The native flow still sees a completed model step.
func IsFinalResponse(e *session.Event) bool { return e != nil && !Pending(e) && e.IsFinalResponse() }

type callKey struct{}
type call struct {
	input     any
	response  *model.LLMResponse
	output    any
	exhausted error
}

// Input stays available through all estimates, compaction and image fallback
// within this GenerateContent call. Neither payload enters an ADK object.
func Input(ctx context.Context) any {
	if c, ok := ctx.Value(callKey{}).(*call); ok {
		return c.input
	}
	return nil
}

// Request must be called immediately before yielding the terminal response.
func Request(ctx context.Context, resp *model.LLMResponse, payload any, exhausted error) {
	if c, ok := ctx.Value(callKey{}).(*call); ok && resp != nil && payload != nil && exhausted != nil {
		c.response, c.output, c.exhausted = resp, payload, exhausted
	}
}

// Both internal identities are required: runner.Run dispatches via the
// LLMAgent node path (user event, HITL and workflow state) by type assertion.
type agentState = agentinternal.State
type chatAgent struct {
	agent.Agent
	*llminternal.State
	*agentState
}

func (a *chatAgent) FindAgent(name string) agent.Agent {
	if a.Name() == name {
		return a
	}
	return a.FindSubAgent(name)
}

// NewChatAgent uses the official LLMAgent as the processor state, and one
// agent.Run boundary for all steps (including before/after-agent plugins).
func NewChatAgent(cfg llmagent.Config) (agent.Agent, error) {
	if cfg.Mode != llmagent.ModeChat || cfg.OutputKey != "" || cfg.OutputArtifact != "" || len(cfg.SubAgents) != 0 {
		return nil, errors.New("continuation requires a standalone chat agent without output bindings")
	}
	llm, err := llmagent.New(cfg)
	if err != nil {
		return nil, err
	}
	var root agent.Agent
	base, err := agent.New(agent.Config{
		Name: cfg.Name, Description: cfg.Description,
		BeforeAgentCallbacks: cfg.BeforeAgentCallbacks, AfterAgentCallbacks: cfg.AfterAgentCallbacks,
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			ctx = ctx.WithICDelta(&agent.InvocationContextDelta{Agent: &root})
			m := &flowModel{LLM: cfg.Model}
			f := &llminternal.Flow{
				Model:              m,
				RequestProcessors:  llminternal.DefaultRequestProcessors,
				ResponseProcessors: append(slices.Clip(llminternal.DefaultResponseProcessors), m.checkResponse),
			}
			for _, cb := range cfg.BeforeModelCallbacks {
				f.BeforeModelCallbacks = append(f.BeforeModelCallbacks, llminternal.BeforeModelCallback(cb))
			}
			for _, cb := range cfg.AfterModelCallbacks {
				f.AfterModelCallbacks = append(f.AfterModelCallbacks, llminternal.AfterModelCallback(cb))
			}
			for _, cb := range cfg.OnModelErrorCallbacks {
				f.OnModelErrorCallbacks = append(f.OnModelErrorCallbacks, llminternal.OnModelErrorCallback(cb))
			}
			for _, cb := range cfg.BeforeToolCallbacks {
				f.BeforeToolCallbacks = append(f.BeforeToolCallbacks, llminternal.BeforeToolCallback(cb))
			}
			for _, cb := range cfg.AfterToolCallbacks {
				f.AfterToolCallbacks = append(f.AfterToolCallbacks, llminternal.AfterToolCallback(cb))
			}
			for _, cb := range cfg.OnToolErrorCallbacks {
				f.OnToolErrorCallbacks = append(f.OnToolErrorCallbacks, llminternal.OnToolErrorCallback(cb))
			}
			return m.run(ctx, f)
		},
	})
	if err != nil {
		return nil, err
	}
	state := agentinternal.Reveal(base.(agentinternal.Agent))
	state.AgentType, state.Config = agentinternal.TypeLLMAgent, cfg
	root = &chatAgent{Agent: base, State: llminternal.Reveal(llm.(llminternal.Agent)), agentState: state}
	return root, nil
}

// A flowModel lives for one invocation only. The call context is narrower:
// the next tool step or thought-only retry must not inherit the payload.
type flowModel struct {
	model.LLM
	pending     any
	current     *call
	consecutive int
}

func (m *flowModel) GenerateContent(ctx context.Context, req *model.LLMRequest, stream bool) iter.Seq2[*model.LLMResponse, error] {
	c := &call{input: m.pending}
	m.pending, m.current = nil, c
	ic := ctx.(agent.InvocationContext)
	return m.LLM.GenerateContent(ic.WithContext(context.WithValue(ctx, callKey{}, c)), req, stream)
}

// ADK runs response processors after plugin and agent callbacks. A replacement
// (even a shallow copy sharing Content) must not inherit a continuation.
func (m *flowModel) checkResponse(_ agent.InvocationContext, _ *model.LLMRequest, r *model.LLMResponse) error {
	if m.current != nil && m.current.response != r {
		m.current.response = nil
	}
	return nil
}

func eligible(e *session.Event) bool {
	return e != nil && !e.Partial && e.TurnComplete && !e.Interrupted && e.ErrorCode == "" && e.ErrorMessage == "" &&
		!e.Actions.SkipSummarization && len(e.LongRunningToolIDs) == 0 && e.Actions.TransferToAgent == "" && !e.Actions.Escalate &&
		len(e.Actions.RequestedToolConfirmations) == 0 && len(e.Actions.RequestedAuthConfigs) == 0 && e.IsFinalResponse()
}

func (m *flowModel) run(ctx agent.InvocationContext, f *llminternal.Flow) iter.Seq2[*session.Event, error] {
	return func(yield func(*session.Event, error) bool) {
		for {
			var next *call
			for e, err := range f.Run(ctx) {
				if err != nil {
					yield(nil, err)
					return
				}
				c := m.current
				if c == nil || c.response == nil || c.response.Content != e.Content || !eligible(e) {
					if !e.Partial {
						m.pending = nil
						m.consecutive = 0
					}
					if !yield(e, nil) {
						return
					}
					continue
				}
				// Only the marker is persisted. Stop this iterator at the terminal
				// response, before ADK can apply its independent thought-only retry.
				e.CustomMetadata = maps.Clone(e.CustomMetadata)
				if e.CustomMetadata == nil {
					e.CustomMetadata = map[string]any{}
				}
				e.CustomMetadata[marker] = true
				id := e.ID
				if !yield(e, nil) {
					return
				}
				if ctx.Err() != nil {
					yield(nil, ctx.Err())
					return
				}
				if ctx.Ended() {
					return
				}
				events := ctx.Session().Events()
				if events.Len() == 0 {
					return
				}
				last := events.At(events.Len() - 1)
				if last.ID != id || !Pending(last) {
					return
				}
				next = c
				break
			}
			if next == nil {
				return
			}
			m.consecutive++
			if m.consecutive > maxContinuations {
				yield(nil, next.exhausted)
				return
			}
			m.pending, m.current = next.output, nil
		}
	}
}
