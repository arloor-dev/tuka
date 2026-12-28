// Package continuation drives Tuka chat agents. The ADK SDK supplies DTOs,
// request processors and tool contexts. Rust owns the execution loop.
package continuation

import (
	"context"
	"errors"
	"fmt"
	"iter"
	"maps"
	"slices"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	agentinternal "google.golang.org/adk/v2/internal/agent"
	"google.golang.org/adk/v2/internal/agent/runconfig"
	"google.golang.org/adk/v2/internal/llminternal"
	"google.golang.org/adk/v2/internal/utils"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/native"
)

const marker = "tuka.model_continuation"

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

// The embedded states are the identities expected by SDK content, tool and
// instruction processors. Run is supplied by Tuka, not by llmagent.New.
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

// Adapt also routes callers passing SDK descriptors through the same kernel.
// Non-model agents are explicit host actions (e.g. external browser jobs).
func Adapt(a agent.Agent) (agent.Agent, error) {
	if _, ok := a.(*chatAgent); ok {
		return a, nil
	}
	if _, ok := a.(llminternal.Agent); !ok {
		return a, nil
	}
	state, ok := a.(agentinternal.Agent)
	if !ok {
		return nil, errors.New("tuka-harness: missing agent configuration")
	}
	cfg, ok := agentinternal.Reveal(state).Config.(llmagent.Config)
	if !ok {
		return nil, errors.New("tuka-harness: unsupported agent configuration")
	}
	return NewAgent(cfg)
}

func NewAgent(cfg llmagent.Config) (agent.Agent, error)     { return newAgent(cfg, false) }
func NewChatAgent(cfg llmagent.Config) (agent.Agent, error) { return newAgent(cfg, true) }

func newAgent(cfg llmagent.Config, allowContinuation bool) (agent.Agent, error) {
	if projectionErr != nil {
		return nil, projectionErr
	}
	if cfg.Model == nil || (cfg.Mode != "" && cfg.Mode != llmagent.ModeChat) || len(cfg.SubAgents) != 0 || cfg.OutputKey != "" || cfg.OutputArtifact != "" {
		return nil, errors.New("tuka-harness: expected a standalone chat model")
	}
	var root agent.Agent
	base, err := agent.New(agent.Config{
		Name: cfg.Name, Description: cfg.Description,
		BeforeAgentCallbacks: cfg.BeforeAgentCallbacks, AfterAgentCallbacks: cfg.AfterAgentCallbacks,
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				ic := ctx.WithICDelta(&agent.InvocationContextDelta{Agent: &root})
				d := driver{ctx: ic, cfg: &cfg, continuations: allowContinuation, yield: yield}
				if err := d.run(); err != nil && !errors.Is(err, errStopped) {
					yield(nil, err)
				}
			}
		},
	})
	if err != nil {
		return nil, err
	}
	descriptor := agentinternal.Reveal(base.(agentinternal.Agent))
	descriptor.AgentType, descriptor.Config = agentinternal.TypeLLMAgent, cfg
	state := &llminternal.State{
		Model: cfg.Model, Mode: llminternal.ModeChat, GenerateContentConfig: cfg.GenerateContentConfig,
		Tools: slices.Clone(cfg.Tools), Toolsets: slices.Clone(cfg.Toolsets),
		DisallowTransferToParent: cfg.DisallowTransferToParent, DisallowTransferToPeers: cfg.DisallowTransferToPeers,
		Instruction: cfg.Instruction, InstructionProvider: llminternal.InstructionProvider(cfg.InstructionProvider),
		GlobalInstruction: cfg.GlobalInstruction, GlobalInstructionProvider: llminternal.InstructionProvider(cfg.GlobalInstructionProvider),
		InputSchema: cfg.InputSchema, OutputSchema: cfg.OutputSchema, IncludeContents: llminternal.IncludeContents(cfg.IncludeContents),
	}
	root = &chatAgent{Agent: base, State: state, agentState: descriptor}
	return root, nil
}

func eligible(e *session.Event) bool {
	return e != nil && !e.Partial && e.TurnComplete && !e.Interrupted && e.ErrorCode == "" && e.ErrorMessage == "" &&
		!e.Actions.SkipSummarization && len(e.LongRunningToolIDs) == 0 && e.Actions.TransferToAgent == "" && !e.Actions.Escalate &&
		len(e.Actions.RequestedToolConfirmations) == 0 && len(e.Actions.RequestedAuthConfigs) == 0 && e.IsFinalResponse()
}

var errStopped = errors.New("event consumer stopped")

type driver struct {
	ctx           agent.InvocationContext
	cfg           *llmagent.Config
	continuations bool
	yield         func(*session.Event, error) bool
	engine        *native.Engine
}

func (d *driver) run() error {
	limit := 0
	if cfg := runconfig.FromContext(d.ctx); cfg != nil {
		limit = cfg.MaxLLMCalls
	} else if cfg := d.ctx.RunConfig(); cfg != nil {
		limit = runconfig.ResolveMaxLLMCalls(cfg.MaxLLMCalls)
	}
	engine, err := native.New(d.ctx.InvocationID(), limit)
	if err != nil {
		return err
	}
	defer engine.Close()
	d.engine = engine
	var pending any
	var exhausted error
	a, err := d.start()
	for err == nil {
		if d.ctx.Err() != nil {
			_, _ = engine.Advance(native.Input{Kind: "cancel"})
			return d.ctx.Err()
		}
		if d.ctx.Ended() {
			return nil
		}
		switch a.Kind {
		case "finished", "waiting":
			return nil
		case "failed":
			switch a.Error {
			case "budget":
				return fmt.Errorf("%w: limit is %d", agent.ErrLLMCallsLimitExceeded, limit)
			case "exhausted":
				if exhausted != nil {
					return exhausted
				}
			}
			return fmt.Errorf("tuka-harness: %s", a.Error)
		case "generate":
			current := &call{input: pending}
			pending, exhausted = nil, nil
			req, prepErr := d.prepare()
			if prepErr != nil {
				return prepErr
			}
			if req == nil || d.ctx.Ended() {
				return nil
			}
			event, genErr := d.generate(req, current)
			if genErr != nil {
				return genErr
			}
			if event == nil {
				_, _ = d.engine.Advance(native.Input{Kind: "cancel"})
				return nil
			}
			completion := native.Completion{}
			if u := event.UsageMetadata; u != nil {
				completion.Usage = &native.Usage{
					Input: max(0, u.PromptTokenCount), Output: max(0, u.CandidatesTokenCount),
					Total: max(0, u.TotalTokenCount), Reasoning: max(0, u.ThoughtsTokenCount),
					CacheRead: max(0, u.CachedContentTokenCount),
				}
			}
			calls := utils.FunctionCalls(event.Content)
			if event.Interrupted || event.ErrorCode != "" || event.ErrorMessage != "" {
				if len(calls) > 0 {
					return errors.New("tuka-harness: incomplete model output contained tool calls")
				}
				if event.Interrupted {
					completion.Finish = "interrupted"
				}
			}
			for _, fc := range calls {
				completion.Calls = append(completion.Calls, native.Call{ID: fc.ID, Parallel: true})
			}
			if current.response != nil && current.response.Content == event.Content && eligible(event) {
				event.CustomMetadata = maps.Clone(event.CustomMetadata)
				if event.CustomMetadata == nil {
					event.CustomMetadata = make(map[string]any)
				}
				event.CustomMetadata[marker] = true
				pending, exhausted = current.output, current.exhausted
				completion.Finish = "empty"
				if event.Content != nil && len(event.Content.Parts) > 0 {
					completion.Finish = "search"
				}
			} else if !event.Interrupted && event.ErrorCode == "" && event.ErrorMessage == "" && len(calls) == 0 && event.Content != nil && len(event.Content.Parts) > 0 && !slices.ContainsFunc(event.Content.Parts, visiblePart) {
				completion.Finish = "thought"
			}
			a, err = engine.Advance(native.Input{Kind: "model", Completion: &completion})
			if err != nil {
				return err
			}
			a, err = d.persist(a, "model", event)
			if err != nil {
				return err
			}
			if pending != nil {
				events := d.ctx.Session().Events()
				if events.Len() == 0 {
					return nil
				}
				last := events.At(events.Len() - 1)
				if last.ID != event.ID || !Pending(last) {
					return nil
				}
			}
			if a.Kind == "dispatch" {
				a, err = d.dispatch(a, req, event, nil)
			}
		default:
			return fmt.Errorf("tuka-harness: unexpected action %s", a.Kind)
		}
	}
	return err
}

func (d *driver) persist(a native.Action, kind string, event *session.Event) (native.Action, error) {
	if a.Kind != "persist" || a.Write != kind || event == nil || event.Partial {
		return native.Action{}, errors.New("tuka-harness: invalid commit barrier")
	}
	if !d.yield(event, nil) {
		return native.Action{}, errStopped
	}
	return d.engine.Committed()
}
