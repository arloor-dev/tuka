// Package runner binds Tuka's execution kernel to the existing session,
// callback and event contracts. It has no ADK runner or workflow dependency.
package runner

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"maps"
	"slices"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/artifact"
	"google.golang.org/adk/v2/internal/agent/compactionctx"
	"google.golang.org/adk/v2/internal/agent/parentmap"
	"google.golang.org/adk/v2/internal/agent/runconfig"
	artifactinternal "google.golang.org/adk/v2/internal/artifact"
	icontext "google.golang.org/adk/v2/internal/context"
	"google.golang.org/adk/v2/internal/llminternal"
	imemory "google.golang.org/adk/v2/internal/memory"
	"google.golang.org/adk/v2/internal/plugininternal"
	"google.golang.org/adk/v2/internal/telemetry"
	"google.golang.org/adk/v2/internal/utils"
	"google.golang.org/adk/v2/memory"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/adk/v2/tuka/compactionbridge/continuation"
	"google.golang.org/adk/v2/tuka/compactionbridge/native"
	"google.golang.org/genai"
)

type PluginConfig = plugininternal.PluginConfig

type Config struct {
	AppName           string
	Agent             agent.Agent
	SessionService    session.Service
	ArtifactService   artifact.Service
	MemoryService     memory.Service
	PluginConfig      PluginConfig
	AutoCreateSession bool
	Compaction        *compaction.Config
}

type Runner struct {
	cfg     Config
	parents parentmap.Map
	plugins *plugininternal.PluginManager
}
type options struct {
	delta map[string]any
	user  bool
}
type RunOption func(*options)

func WithStateDelta(delta map[string]any) RunOption { return func(o *options) { o.delta = delta } }
func WithYieldUserMessage() RunOption               { return func(o *options) { o.user = true } }

func New(cfg Config) (*Runner, error) {
	if cfg.Agent == nil || cfg.SessionService == nil {
		return nil, errors.New("tuka-harness: agent and session service required")
	}
	a, err := continuation.Adapt(cfg.Agent)
	if err != nil {
		return nil, err
	}
	cfg.Agent = a
	parents, err := parentmap.New(a)
	if err != nil {
		return nil, err
	}
	plugins, err := plugininternal.NewPluginManager(cfg.PluginConfig)
	if err != nil {
		return nil, err
	}
	return &Runner{cfg: cfg, parents: parents, plugins: plugins}, nil
}

func (r *Runner) session(ctx context.Context, user, sid string) (session.Session, error) {
	svc := r.cfg.SessionService
	got, err := svc.Get(ctx, &session.GetRequest{AppName: r.cfg.AppName, UserID: user, SessionID: sid})
	if err == nil {
		return got.Session, nil
	}
	if !r.cfg.AutoCreateSession || (sid != "" && !errors.Is(err, session.ErrNotFound)) {
		return nil, err
	}
	created, err := svc.Create(ctx, &session.CreateRequest{AppName: r.cfg.AppName, UserID: user, SessionID: sid})
	if err != nil {
		return nil, err
	}
	return created.Session, nil
}

// Confirmation responses continue the original invocation and branch. Text
// turns never scan history for a pending tool.
func (r *Runner) invocation(ctx context.Context, s session.Session, msg *genai.Content, cfg *agent.RunConfig) agent.Context {
	ctx = parentmap.ToContext(ctx, r.parents)
	ctx = runconfig.ToContext(ctx, &runconfig.RunConfig{
		StreamingMode: runconfig.StreamingMode(cfg.StreamingMode),
		MaxLLMCalls:   runconfig.ResolveMaxLLMCalls(cfg.MaxLLMCalls),
		HTTPOptions:   cfg.HTTPOptions, Labels: cfg.Labels,
	})
	ctx = plugininternal.ToContext(ctx, r.plugins)
	if r.cfg.Compaction != nil {
		ctx = native.WithCompactions(ctx)
	}
	ctx = compactionctx.ToContext(ctx, compactionctx.New(r.cfg.Compaction, r.cfg.SessionService))
	ctx = llminternal.WithContextCacheConfig(ctx, nil)
	if a, ok := r.cfg.Agent.(llminternal.Agent); ok {
		ctx = llminternal.WithBoundMode(ctx, r.cfg.Agent.Name(), llminternal.Reveal(a), llminternal.ModeChat)
	}
	p := icontext.InvocationContextParams{Session: s, Agent: r.cfg.Agent, UserContent: msg, RunConfig: cfg}
	if replies := utils.FunctionResponses(msg); len(replies) > 0 && replies[0].Name == toolconfirmation.FunctionCallName {
		if ev := utils.FunctionCallEvent(s.Events(), msg); ev != nil {
			p.InvocationID, p.Branch, p.IsolationScope = ev.InvocationID, ev.Branch, ev.IsolationScope
		}
	}
	if srv := r.cfg.ArtifactService; srv != nil {
		p.Artifacts = &artifactinternal.Artifacts{Service: srv, AppName: s.AppName(), UserID: s.UserID(), SessionID: s.ID()}
	}
	if srv := r.cfg.MemoryService; srv != nil {
		p.Memory = &imemory.Memory{Service: srv, AppName: s.AppName(), UserID: s.UserID(), SessionID: s.ID()}
	}
	return agent.NewContext(icontext.NewInvocationContext(ctx, p))
}

func userContent(msg *genai.Content) *genai.Content {
	if msg == nil {
		return nil
	}
	return &genai.Content{Role: genai.RoleUser, Parts: slices.Clone(msg.Parts)}
}

// Only control replies can resume a parked tool. Never authorize a different
// reply than the one accepted at the run boundary, even via an in-place edit.
func controlIdentity(msg *genai.Content) ([]byte, error) {
	if len(utils.FunctionResponses(msg)) == 0 {
		return nil, nil
	}
	return json.Marshal(msg)
}

type replayConfirmationKey struct{}

// WithPersistedConfirmation requires reuse of the exact user answer at the
// session tip after an interrupted commit. Never append a second answer.
func WithPersistedConfirmation(ctx context.Context, eventID string) context.Context {
	return context.WithValue(ctx, replayConfirmationKey{}, eventID)
}

func (r *Runner) input(ctx agent.Context, msg *genai.Content, opts options, control []byte) (agent.Context, *session.Event, error) {
	if msg == nil {
		return ctx, nil, nil
	}
	updated, err := r.plugins.RunOnUserMessageCallback(ctx, msg)
	if err != nil {
		return ctx, nil, err
	}
	if updated != nil {
		msg = userContent(updated)
		ctx = ctx.WithDelta(&agent.CommonContextDelta{InvocationContextDelta: &agent.InvocationContextDelta{UserContent: &msg}})
	}
	if actual, err := controlIdentity(msg); err != nil || !bytes.Equal(actual, control) {
		return ctx, nil, errors.New("tuka-harness: user callback changed control input")
	}
	if len(utils.FunctionCalls(msg)) > 0 {
		return ctx, nil, errors.New("user content cannot contain function calls")
	}
	if len(control) > 0 {
		id, replay := ctx.Value(replayConfirmationKey{}).(string)
		if err := continuation.ValidateControl(ctx, replay); err != nil {
			return ctx, nil, err
		}
		if replay {
			history := ctx.Session().Events()
			if id == "" || history.Len() == 0 || history.At(history.Len()-1).ID != id || history.At(history.Len()-1).Author != "user" {
				return ctx, nil, errors.New("tuka-harness: persisted confirmation is no longer the session tip")
			}
			return ctx, history.At(history.Len() - 1), nil
		}
	}
	event := session.NewEvent(ctx, ctx.InvocationID())
	event.Author = "user"
	event.Branch, event.IsolationScope = ctx.Branch(), ctx.IsolationScope()
	event.Content = msg
	event.Actions.StateDelta = opts.delta
	if err := r.cfg.SessionService.AppendEvent(ctx, ctx.Session(), event); err != nil {
		return ctx, nil, fmt.Errorf("persist user input: %w", err)
	}
	return ctx, event, nil
}

// The decision to dispatch has already been made using these fields.
// A plugin may decorate the event but must not rewrite the authorized
// calls, their argument bytes, or convert a commit to a preview.
func dispatchIdentity(event *session.Event) ([]byte, error) {
	if event.Partial {
		return nil, nil
	}
	calls := utils.FunctionCalls(event.Content)
	results := utils.FunctionResponses(event.Content)
	if len(calls) == 0 && len(results) == 0 {
		return nil, nil
	}
	ids := make([][2]string, 0, len(results))
	for _, r := range results {
		ids = append(ids, [2]string{r.ID, r.Name})
	}
	return json.Marshal([]any{
		calls, ids, event.Content.Role, event.LongRunningToolIDs,
		event.Interrupted, event.ErrorCode, event.ErrorMessage,
		event.Actions.RequestedToolConfirmations, event.Actions.SkipSummarization,
		event.Actions.Escalate, event.Actions.TransferToAgent,
	})
}

// A true return is the synchronous commit acknowledgement to the driver.
// Never yield a failed write or continue the producer after a consumer stops.
func (r *Runner) publish(ctx agent.Context, event *session.Event, yield func(*session.Event, error) bool) bool {
	if event == nil {
		yield(nil, errors.New("tuka-harness: missing event"))
		return false
	}
	if event.Author == "" {
		event.Author = ctx.Agent().Name()
	}
	// A restored question resumes in its original branch and isolation
	// scope. The SDK event constructor does not populate either field.
	// Stamp callbacks, previews and tool receipts before identity checks.
	if scope := ctx.IsolationScope(); scope != "" {
		if event.IsolationScope != "" && event.IsolationScope != scope {
			yield(nil, errors.New("tuka-harness: event outside invocation scope"))
			return false
		}
		event.IsolationScope = scope
	}
	if branch := ctx.Branch(); branch != "" {
		if event.Branch != "" && event.Branch != branch {
			yield(nil, errors.New("tuka-harness: event outside invocation branch"))
			return false
		}
		event.Branch = branch
	}
	if event.Timestamp.IsZero() {
		event.Timestamp = platform.Now(ctx)
	}
	source, original := event, *event
	identity, err := dispatchIdentity(event)
	if err != nil {
		yield(nil, errors.New("tuka-harness: invalid tool event"))
		return false
	}
	changed, err := r.plugins.RunOnEventCallback(ctx, event)
	if err != nil {
		yield(nil, err)
		return false
	}
	if changed != nil && changed != event {
		copy := *changed
		event = &copy
	}
	event.ID, event.InvocationID, event.Timestamp = original.ID, original.InvocationID, original.Timestamp
	event.Actions.Compaction = original.Actions.Compaction
	unchanged := func(event *session.Event) bool {
		current, err := dispatchIdentity(event)
		return err == nil && event.Partial == original.Partial && event.Author == original.Author &&
			event.Branch == original.Branch && event.IsolationScope == original.IsolationScope &&
			event.ID == original.ID && event.InvocationID == original.InvocationID && bytes.Equal(identity, current)
	}
	// A callback can return a fresh event after mutating the object owned
	// by the producer. Both the committed event and the one eventually
	// used for dispatch must match the original execution decision.
	if !unchanged(event) || (source != event && !unchanged(source)) {
		yield(nil, errors.New("tuka-harness: event callback changed execution identity"))
		return false
	}
	if !event.Partial {
		if err := r.cfg.SessionService.AppendEvent(ctx, ctx.Session(), event); err != nil {
			yield(nil, fmt.Errorf("persist session event: %w", err))
			return false
		}
	}
	if !yield(event, nil) {
		return false
	}
	if len(identity) > 0 && (!unchanged(event) || (source != event && !unchanged(source))) {
		yield(nil, errors.New("tuka-harness: consumer changed execution identity"))
		return false
	}
	return true
}

func (r *Runner) Run(ctx context.Context, user, sid string, msg *genai.Content, cfg agent.RunConfig, opts ...RunOption) iter.Seq2[*session.Event, error] {
	return telemetry.InstrumentInvocation(ctx, r.cfg.Agent, sid, func(ctx context.Context) iter.Seq2[*session.Event, error] {
		return func(yield func(*session.Event, error) bool) {
			var options options
			for _, apply := range opts {
				apply(&options)
			}
			s, err := r.session(ctx, user, sid)
			if err != nil {
				yield(nil, err)
				return
			}
			telemetry.SetInvocationSessionID(ctx, s.ID())
			content := userContent(msg)
			control, err := controlIdentity(content)
			if err != nil {
				yield(nil, errors.New("tuka-harness: invalid control input"))
				return
			}
			ic, input, err := r.input(r.invocation(ctx, s, content, &cfg), content, options, control)
			if err != nil {
				yield(nil, err)
				return
			}
			if options.user && input != nil && !yield(input, nil) {
				return
			}
			defer r.plugins.RunAfterRunCallback(ic)
			reply, err := r.plugins.RunBeforeRunCallback(ic)
			if err != nil {
				yield(nil, err)
				return
			}
			if actual, err := controlIdentity(ic.UserContent()); err != nil || !bytes.Equal(actual, control) {
				yield(nil, errors.New("tuka-harness: committed control input changed"))
				return
			}
			if reply != nil {
				event := session.NewEvent(ic, ic.InvocationID())
				event.Content = reply
				event.CustomMetadata = maps.Clone(event.CustomMetadata)
				if event.CustomMetadata == nil {
					event.CustomMetadata = map[string]any{}
				}
				event.CustomMetadata[plugininternal.BeforeRunReplyKey] = true
				r.publish(ic, event, yield)
				return
			}
			for event, err := range r.cfg.Agent.Run(ic) {
				if err != nil {
					yield(nil, err)
					return
				}
				if !r.publish(ic, event, yield) {
					return
				}
			}
		}
	})
}
