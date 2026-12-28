package continuation

import (
	"context"
	"fmt"
	"iter"
	"maps"
	"reflect"
	"runtime"

	"google.golang.org/adk/v2/agent"
	icontext "google.golang.org/adk/v2/internal/context"
	"google.golang.org/adk/v2/internal/llminternal"
	"google.golang.org/adk/v2/internal/llminternal/googlellm"
	"google.golang.org/adk/v2/internal/plugininternal"
	"google.golang.org/adk/v2/internal/telemetry"
	"google.golang.org/adk/v2/internal/telemetry/genaiprovider"
	"google.golang.org/adk/v2/internal/toolinternal"
	"google.golang.org/adk/v2/internal/utils"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/native"
	"google.golang.org/genai"
)

func visiblePart(p *genai.Part) bool { return p != nil && !p.Thought }

type requestProcessor = func(agent.InvocationContext, *model.LLMRequest, *llminternal.Flow) iter.Seq2[*session.Event, error]

// The SDK mixes executors and projections in a mutable slice. Check the
// pinned layout at startup, then retain a private copy of only the request
// projections. A shifted index must never run an SDK tool behind the kernel.
// The two SDK response processors in 2.11 (planning and code execution) are
// empty stubs and are deliberately not part of this adapter.
var projections, projectionErr = requestProjections()

func requestProjections() ([]requestProcessor, error) {
	names := [...]string{
		"basicRequestProcessor", "toolProcessor", "authPreprocessor", "RequestConfirmationRequestProcessor",
		"instructionsRequestProcessor", "identityRequestProcessor", "CompactionRequestProcessor",
		"ContentsRequestProcessor", "ContextCacheRequestProcessor", "nlPlanningRequestProcessor",
		"codeExecutionRequestProcessor", "outputSchemaRequestProcessor", "AgentTransferRequestProcessor",
		"removeDisplayNameIfExists",
	}
	sdk := llminternal.DefaultRequestProcessors
	if len(sdk) != len(names) {
		return nil, fmt.Errorf("tuka-harness: unexpected SDK request processor count %d", len(sdk))
	}
	var selected []requestProcessor
	for i, name := range names {
		fn := runtime.FuncForPC(reflect.ValueOf(sdk[i]).Pointer())
		if fn == nil || fn.Name() != "google.golang.org/adk/v2/internal/llminternal."+name {
			return nil, fmt.Errorf("tuka-harness: expected SDK request processor %q at %d", name, i)
		}
		switch name {
		case "authPreprocessor", "RequestConfirmationRequestProcessor", "CompactionRequestProcessor", "nlPlanningRequestProcessor", "codeExecutionRequestProcessor":
			continue
		}
		selected = append(selected, sdk[i])
	}
	return selected, nil
}

// Reuse the pinned SDK's request projection. A Flow is scratch space for
// the processors' tool declarations; its execution methods are never called.
func (d *driver) prepare() (*model.LLMRequest, error) {
	ctx := d.ctx
	req := &model.LLMRequest{Model: d.cfg.Model.Name()}
	scratch := &llminternal.Flow{Model: d.cfg.Model}
	for _, process := range projections {
		for event, err := range process(ctx, req, scratch) {
			if err != nil {
				return nil, err
			}
			if event == nil {
				continue
			}
			if !d.yield(event, nil) {
				return nil, errStopped
			}
			if len(utils.FunctionResponses(event.Content)) != 0 && event.IsFinalResponse() {
				return nil, nil
			}
		}
	}
	for _, t := range scratch.Tools {
		processor, ok := t.(toolinternal.RequestProcessor)
		if !ok {
			return nil, fmt.Errorf("tool %q has no request processor", t.Name())
		}
		if err := processor.ProcessRequest(agent.NewToolContext(ctx, "", &session.EventActions{}, nil), req); err != nil {
			return nil, err
		}
	}
	for _, set := range d.cfg.Toolsets {
		if p, ok := set.(toolinternal.RequestProcessor); ok {
			if err := p.ProcessRequest(agent.NewToolContext(ctx, "", nil, nil), req); err != nil {
				return nil, err
			}
		}
	}
	return req, nil
}

type response struct {
	*model.LLMResponse
	id string
}

func (d *driver) stream(req *model.LLMRequest, current *call) iter.Seq2[*response, error] {
	ctx := d.ctx
	if d.continuations {
		ctx = ctx.WithContext(context.WithValue(ctx, callKey{}, current))
	}
	stream := ctx.RunConfig() != nil && ctx.RunConfig().StreamingMode == agent.StreamingModeSSE
	m := d.cfg.Model
	backend := googlellm.GetGoogleLLMVariant(m)
	params := telemetry.GenerateContentParams{ModelName: m.Name(), InvocationID: ctx.InvocationID(), Request: req,
		Backend: backend, Provider: genaiprovider.Resolve(m, backend), Stream: stream}
	return telemetry.InstrumentGenerateContent(ctx, params, func(r *response) (*model.LLMResponse, string) { return r.LLMResponse, r.id },
		func(span context.Context) iter.Seq2[*response, error] {
			return func(yield func(*response, error) bool) {
				id := platform.NewUUID(ctx)
				for item, err := range m.GenerateContent(ctx.WithContext(span), req, stream) {
					if item == nil && err == nil {
						continue
					}
					if !yield(&response{item, id}, err) {
						return
					}
				}
			}
		})
}

func (d *driver) generate(req *model.LLMRequest, current *call) (*session.Event, error) {
	ctx := d.ctx
	state, artifacts := map[string]any{}, map[string]int64{}
	cb := icontext.NewCallbackContextWithDelta(ctx, state, artifacts)
	plugins := plugininternal.FromContext(ctx)
	var early *model.LLMResponse
	var err error
	if plugins != nil {
		early, err = plugins.RunBeforeModelCallback(cb, req)
	}
	for _, before := range d.cfg.BeforeModelCallbacks {
		if early != nil || err != nil {
			break
		}
		early, err = before(cb, req)
	}
	if err != nil {
		return nil, err
	}
	if req.Config == nil {
		req.Config = &genai.GenerateContentConfig{}
	}
	if _, ok := req.Config.Labels[model.AgentNameLabel]; !ok {
		cfg := *req.Config
		cfg.Labels = maps.Clone(cfg.Labels)
		if cfg.Labels == nil {
			cfg.Labels = map[string]string{}
		}
		cfg.Labels[model.AgentNameLabel] = ctx.Agent().Name()
		req.Config = &cfg
	}
	if early != nil {
		return d.event(req, &response{early, platform.NewUUID(ctx)}, state, artifacts)
	}
	var final *session.Event
	streamed := false
	for r, streamErr := range d.stream(req, current) {
		if streamErr != nil {
			var recovered *model.LLMResponse
			if plugins != nil {
				recovered, err = plugins.RunOnModelErrorCallback(cb, req, streamErr)
			}
			for _, onError := range d.cfg.OnModelErrorCallbacks {
				if err != nil || recovered != nil {
					break
				}
				recovered, err = onError(cb, req, streamErr)
			}
			if err != nil {
				return nil, err
			}
			if recovered == nil {
				return nil, streamErr
			}
			r.LLMResponse = recovered
		}
		utils.PopulateClientFunctionCallID(ctx, r.Content)
		var replacement *model.LLMResponse
		if plugins != nil {
			replacement, err = plugins.RunAfterModelCallback(cb, r.LLMResponse, nil)
		}
		for _, after := range d.cfg.AfterModelCallbacks {
			if err != nil || replacement != nil {
				break
			}
			replacement, err = after(cb, r.LLMResponse, nil)
		}
		if err != nil {
			return nil, err
		}
		if replacement != nil {
			r.LLMResponse = replacement
		}
		if current.response != r.LLMResponse {
			current.response = nil
		}
		event, err := d.event(req, r, state, artifacts)
		if err != nil {
			return nil, err
		}
		if event == nil {
			continue
		}
		if final != nil {
			return nil, fmt.Errorf("tuka-harness: response after terminal model output")
		}
		if !event.Partial {
			final = event
			continue
		}
		streamed = true
		if event.CustomMetadata["tuka.stream.reset"] == true {
			if _, err := d.engine.Advance(native.Input{Kind: "retry"}); err != nil {
				return nil, err
			}
		} else if err := d.engine.Preview(); err != nil {
			return nil, err
		}
		if !d.yield(event, nil) {
			return nil, errStopped
		}
	}
	// The caller owns partial-only truncation. Never turn a preview
	// into a persisted terminal or start a tool from incomplete JSON.
	if final == nil && !streamed && !ctx.Ended() {
		if ctx.Err() != nil {
			return nil, ctx.Err()
		}
		return nil, fmt.Errorf("tuka-harness: model stream ended without a terminal response")
	}
	return final, nil
}

func (d *driver) event(req *model.LLMRequest, r *response, state map[string]any, artifacts map[string]int64) (*session.Event, error) {
	if r.Content == nil && r.ErrorCode == "" && !r.Interrupted && r.GroundingMetadata == nil {
		return nil, nil
	}
	utils.PopulateClientFunctionCallID(d.ctx, r.Content)
	e := session.NewEvent(d.ctx, d.ctx.InvocationID())
	e.ID, e.Author, e.Branch = r.id, d.ctx.Agent().Name(), d.ctx.Branch()
	e.LLMResponse = *r.LLMResponse
	e.Actions.StateDelta, e.Actions.ArtifactDelta = state, artifacts
	for _, fc := range utils.FunctionCalls(e.Content) {
		if t, ok := req.Tools[fc.Name].(tool.Tool); ok && t.IsLongRunning() {
			e.LongRunningToolIDs = append(e.LongRunningToolIDs, fc.ID)
		}
	}
	return e, nil
}
