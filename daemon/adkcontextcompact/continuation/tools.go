package continuation

import (
	"context"
	"errors"
	"fmt"
	"maps"
	"slices"
	"strings"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/internal/plugininternal"
	"google.golang.org/adk/v2/internal/telemetry"
	"google.golang.org/adk/v2/internal/toolinternal"
	"google.golang.org/adk/v2/internal/utils"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/adk/v2/tuka/compactionbridge/native"
	"google.golang.org/genai"
)

type unavailable string

func (t unavailable) Name() string      { return string(t) }
func (unavailable) Description() string { return "Tool not found" }
func (unavailable) IsLongRunning() bool { return false }

// Tool callbacks may normalize their arguments. Preserve the exact committed
// model input including json.Number, which a JSON round trip would round.
func copyArg(v any) any {
	switch x := v.(type) {
	case map[string]any:
		dst := maps.Clone(x)
		for k, y := range x {
			dst[k] = copyArg(y)
		}
		return dst
	case []any:
		dst := slices.Clone(x)
		for i, y := range x {
			dst[i] = copyArg(y)
		}
		return dst
	default:
		return v
	}
}

func (d *driver) invoke(ctx agent.Context, t tool.Tool, args map[string]any) (result map[string]any, err error) {
	defer func() {
		if recover() != nil {
			result = nil
			err = fmt.Errorf("panic in tool %q", t.Name())
		}
	}()
	pm := plugininternal.FromContext(ctx)
	if pm != nil {
		result, err = pm.RunBeforeToolCallback(ctx, t, args)
	}
	for _, cb := range d.cfg.BeforeToolCallbacks {
		if result != nil || err != nil {
			break
		}
		result, err = cb(ctx, t, args)
	}
	if result == nil && err == nil {
		if ctx.Err() != nil {
			err = ctx.Err()
		} else if f, ok := t.(toolinternal.FunctionTool); ok {
			result, err = f.Run(ctx, args)
		} else {
			err = fmt.Errorf("tool %q is unavailable", t.Name())
		}
	}
	if err != nil {
		var handled map[string]any
		var handlerErr error
		if pm != nil {
			handled, handlerErr = pm.RunOnToolErrorCallback(ctx, t, args, err)
		}
		for _, cb := range d.cfg.OnToolErrorCallbacks {
			if handled != nil || handlerErr != nil {
				break
			}
			handled, handlerErr = cb(ctx, t, args, err)
		}
		if handled != nil || handlerErr != nil {
			result, err = handled, handlerErr
		}
	}
	if pm != nil {
		if out, e := pm.RunAfterToolCallback(ctx, t, args, result, err); out != nil || e != nil {
			return out, e
		}
	}
	for _, cb := range d.cfg.AfterToolCallbacks {
		if out, e := cb(ctx, t, args, result, err); out != nil || e != nil {
			return out, e
		}
	}
	return result, err
}

func (d *driver) execute(ctx context.Context, req *model.LLMRequest, fc *genai.FunctionCall, confirmation *toolconfirmation.ToolConfirmation) *session.Event {
	t, ok := req.Tools[fc.Name].(tool.Tool)
	if !ok {
		t = unavailable(fc.Name)
	}
	ctx, span := telemetry.StartExecuteToolSpan(ctx, telemetry.StartExecuteToolSpanParams{ToolName: fc.Name, Tool: t, Args: fc.Args, AgentName: d.ctx.Agent().Name()})
	defer span.End()
	ic := d.ctx.WithContext(ctx)
	tc := agent.NewToolContext(ic, fc.ID, &session.EventActions{StateDelta: map[string]any{}}, confirmation)
	args := copyArg(fc.Args).(map[string]any)
	if args == nil {
		args = map[string]any{}
	}
	result, err := d.invoke(tc, t, args)
	if err != nil {
		text, _ := toolinternal.ModelErrorText(fc.Name, err)
		if !ok {
			names := strings.Join(slices.Sorted(maps.Keys(req.Tools)), ", ")
			if names == "" {
				names = "none"
			}
			text = fmt.Sprintf("Invoking `%s()` failed as no tool with that name is available. The tools you can call are: %s. You could retry, but it is IMPORTANT that you only call a tool from that list.", fc.Name, names)
		}
		result = map[string]any{"error": text}
	}
	if result == nil {
		result = map[string]any{"result": nil}
	}
	e := session.NewEvent(ic, ic.InvocationID())
	e.Author, e.Branch = ic.Agent().Name(), ic.Branch()
	e.Actions = *tc.Actions()
	e.Actions.Compaction = nil
	e.Content = &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: fc.ID, Name: fc.Name, Response: result}}}}
	if errors.Is(err, tool.ErrConfirmationRequired) {
		err = nil
	}
	if panicErr, ok := errors.AsType[*toolinternal.PanicError](err); ok {
		err = panicErr.Redacted()
	}
	telemetry.TraceToolResult(span, telemetry.TraceToolResultParams{Description: t.Description(), ResponseEvent: e, Error: err})
	return e
}

func mergeDelta(a, b map[string]any) map[string]any {
	if a == nil {
		return maps.Clone(b)
	}
	for k, v := range b {
		if nested, ok := v.(map[string]any); ok {
			if old, ok := a[k].(map[string]any); ok {
				a[k] = mergeDelta(old, nested)
				continue
			}
		}
		a[k] = v
	}
	return a
}

// One event per batch, in declaration order regardless of completion order.
func mergeResults(events []*session.Event) *session.Event {
	first := events[0]
	dst := &first.Actions
	for _, e := range events[1:] {
		first.Content.Parts = append(first.Content.Parts, e.Content.Parts...)
		src := e.Actions
		dst.SkipSummarization = dst.SkipSummarization || src.SkipSummarization
		dst.Escalate = dst.Escalate || src.Escalate
		if src.TransferToAgent != "" {
			dst.TransferToAgent = src.TransferToAgent
		}
		dst.StateDelta = mergeDelta(dst.StateDelta, src.StateDelta)
		if dst.ArtifactDelta == nil {
			dst.ArtifactDelta = map[string]int64{}
		}
		for k, v := range src.ArtifactDelta {
			dst.ArtifactDelta[k] = max(dst.ArtifactDelta[k], v)
		}
		if dst.RequestedToolConfirmations == nil {
			dst.RequestedToolConfirmations = maps.Clone(src.RequestedToolConfirmations)
		} else {
			maps.Copy(dst.RequestedToolConfirmations, src.RequestedToolConfirmations)
		}
	}
	return first
}

func (d *driver) confirmation(modelEvent, results *session.Event) (*session.Event, error) {
	ev := session.NewEvent(d.ctx, d.ctx.InvocationID())
	ev.Author, ev.Branch = d.ctx.Agent().Name(), d.ctx.Branch()
	ev.Content = &genai.Content{Role: genai.RoleModel}
	for _, part := range modelEvent.Content.Parts {
		if part == nil || part.FunctionCall == nil {
			continue
		}
		fc := part.FunctionCall
		confirmation, ok := results.Actions.RequestedToolConfirmations[fc.ID]
		if !ok {
			continue
		}
		id := utils.GenerateFunctionCallID(d.ctx)
		ev.LongRunningToolIDs = append(ev.LongRunningToolIDs, id)
		args := map[string]any{"originalFunctionCall": fc, "toolConfirmation": confirmation}
		ev.Content.Parts = append(ev.Content.Parts, &genai.Part{ThoughtSignature: part.ThoughtSignature, FunctionCall: &genai.FunctionCall{Name: toolconfirmation.FunctionCallName, ID: id, Args: args}})
	}
	if len(ev.LongRunningToolIDs) == 0 {
		return nil, errors.New("tuka-harness: missing original question call")
	}
	return ev, nil
}

func (d *driver) dispatch(a native.Action, req *model.LLMRequest, modelEvent *session.Event, confirmations map[string]*toolconfirmation.ToolConfirmation) (native.Action, error) {
	calls := utils.FunctionCalls(modelEvent.Content)
	results := make([]*session.Event, len(calls))
	for a.Kind == "dispatch" {
		if d.ctx.Err() != nil {
			return native.Action{}, d.ctx.Err()
		}
		indices := a.Indices
		if len(indices) == 0 {
			return native.Action{}, errors.New("tuka-harness: empty dispatch")
		}
		tasks := make([]func(context.Context), 0, len(indices))
		for _, i := range indices {
			if i < 0 || i >= len(calls) || results[i] != nil {
				return native.Action{}, errors.New("tuka-harness: invalid dispatch index")
			}
			tasks = append(tasks, func(ctx context.Context) { results[i] = d.execute(ctx, req, calls[i], confirmations[calls[i].ID]) })
		}
		platform.RunTasks(d.ctx, tasks)
		// A steer closes the current segment. Let the session owner finish
		// outstanding calls with its recorded early results and the precise
		// interruption reason. A generic cancellation result would close
		// the slot first and mask that evidence.
		if err := d.ctx.Err(); err != nil {
			_, _ = d.engine.Advance(native.Input{Kind: "cancel"})
			return native.Action{}, err
		}
		receipts := make([]native.Receipt, 0, len(indices))
		for _, i := range indices {
			event := results[i]
			if event == nil {
				return native.Action{}, errors.New("tuka-harness: missing tool receipt")
			}
			outcome := "continue"
			if len(event.Actions.RequestedToolConfirmations) > 0 {
				outcome = "question"
			} else if event.IsFinalResponse() {
				outcome = "final"
			}
			receipts = append(receipts, native.Receipt{ID: calls[i].ID, Outcome: outcome})
		}
		var err error
		a, err = d.engine.Advance(native.Input{Kind: "returned_batch", Receipts: receipts})
		if err != nil {
			return native.Action{}, err
		}
	}
	result := mergeResults(results)
	next, err := d.persist(a, "results", result)
	if err != nil || next.Kind != "persist" {
		return next, err
	}
	q, err := d.confirmation(modelEvent, result)
	if err != nil {
		return native.Action{}, err
	}
	return d.persist(next, "question", q)
}
