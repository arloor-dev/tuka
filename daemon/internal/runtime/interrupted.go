package runtime

import (
	"context"
	"errors"
	"slices"
	"strings"

	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

// InterruptedToolCallMessage is the tool result recorded for a call whose turn
// stopped before the tool returned. The tool may already have had side effects.
const InterruptedToolCallMessage = "interrupted: the turn was stopped before this tool returned; its outcome is unknown and it may have partially run"

// SteerInterruptedToolCallMessage is the tool result recorded when a running
// tool is interrupted by mid-run user steering before it returns.
const SteerInterruptedToolCallMessage = "interrupted: cancelled by user steering guidance"

// interruptedTailWindow bounds how much recent history is read. The open calls
// sit at most a few response and metadata events from the end of the session.
const interruptedTailWindow = 64

// CloseInterruptedToolCalls persists an error FunctionResponse for every
// ordinary function call left unanswered at the end of a session, which is what
// a cancelled run, a crash, or a redeploy leaves behind. Request assembly
// can mask these gaps, but recording the result keeps the Session
// self-contained, so tail-retention compaction never stalls on a blocked head,
// the provider continuation on the call is replayed, the model learns the call
// was interrupted, and clients can render the call as finished.
//
// The caller must hold the session's run reservation and no run may be active,
// otherwise an in-flight call would be closed. Only the trailing tool turn is
// repaired: a call buried under later conversation is left to replay, because a
// response appended far from its call would block compaction even longer.
// Long-running calls and tool confirmations are legitimately pending and are
// never closed. It returns the number of calls closed.
func CloseInterruptedToolCalls(ctx context.Context, sessions session.Service, appName, userID, sessionID string) (int, error) {
	_, closed, err := CloseInterruptedToolCallsEvent(ctx, sessions, appName, userID, sessionID, InterruptedToolCallMessage, nil, nil)
	return closed, err
}

// CloseInterruptedToolCallsEvent closes unanswered trailing tool calls using
// per-call override payloads (when available) or the provided error message and
// optional extra response fields, returning the appended FunctionResponse event
// so live SSE streams can broadcast it too.
func CloseInterruptedToolCallsEvent(ctx context.Context, sessions session.Service, appName, userID, sessionID, message string, extra map[string]any, overrides map[string]map[string]any) (*session.Event, int, error) {
	if strings.TrimSpace(message) == "" {
		message = InterruptedToolCallMessage
	}
	response, err := sessions.Get(ctx, &session.GetRequest{
		AppName: appName, UserID: userID, SessionID: sessionID, NumRecentEvents: interruptedTailWindow,
	})
	if errors.Is(err, session.ErrNotFound) {
		return nil, 0, nil
	}
	if err != nil {
		return nil, 0, err
	}
	stored := response.Session
	callEvent, open := openTailToolCalls(slices.Collect(stored.Events().All()))
	if len(open) == 0 {
		return nil, 0, nil
	}
	parts := make([]*genai.Part, 0, len(open))
	for _, call := range open {
		var payload map[string]any
		if override := overrides[call.ID]; len(override) > 0 {
			payload = make(map[string]any, len(override))
			for k, v := range override {
				payload[k] = v
			}
		} else {
			payload = make(map[string]any, 1+len(extra))
			for k, v := range extra {
				payload[k] = v
			}
			payload["error"] = message
		}
		parts = append(parts, &genai.Part{FunctionResponse: &genai.FunctionResponse{
			ID: call.ID, Name: call.Name,
			Response: payload,
		}})
	}
	event := session.NewEvent(ctx, callEvent.InvocationID)
	event.Author = callEvent.Author
	event.Branch = callEvent.Branch
	event.IsolationScope = callEvent.IsolationScope
	event.LLMResponse = model.LLMResponse{Content: &genai.Content{Role: genai.RoleUser, Parts: parts}}
	if err := sessions.AppendEvent(ctx, stored, event); err != nil {
		return nil, 0, err
	}
	return event, len(open), nil
}

// openTailToolCalls walks back from the newest event over response-only and
// bookkeeping events to the last tool-calling model event, and returns it with
// its calls that nothing after it answered.
func openTailToolCalls(events []*session.Event) (*session.Event, []*genai.FunctionCall) {
	// Provider call IDs are only unique within the execution that issued
	// them. A response in another branch cannot close this tool.
	type receipt struct{ invocation, branch, scope, id string }
	answered := make(map[receipt]bool)
	for i := len(events) - 1; i >= 0; i-- {
		event := events[i]
		if event == nil || event.Partial || event.Actions.Compaction != nil ||
			strings.HasPrefix(event.InvocationID, "metadata-") {
			continue
		}
		if len(event.Actions.RequestedToolConfirmations) > 0 {
			return nil, nil
		}
		if event.Content == nil || len(event.Content.Parts) == 0 {
			continue
		}
		var calls []*genai.FunctionCall
		var responses []*genai.FunctionResponse
		conversational := false
		for _, part := range event.Content.Parts {
			switch {
			case part == nil:
			case part.FunctionCall != nil:
				calls = append(calls, part.FunctionCall)
			case part.FunctionResponse != nil:
				responses = append(responses, part.FunctionResponse)
			default:
				conversational = true
			}
		}
		if len(calls) == 0 {
			if conversational || len(responses) == 0 {
				return nil, nil
			}
			for _, response := range responses {
				answered[receipt{event.InvocationID, event.Branch, event.IsolationScope, response.ID}] = true
			}
			continue
		}
		pending := make(map[string]bool, len(event.LongRunningToolIDs))
		for _, id := range event.LongRunningToolIDs {
			pending[id] = true
		}
		var open []*genai.FunctionCall
		for _, call := range calls {
			// A response cannot name an ID-less call.
			key := receipt{event.InvocationID, event.Branch, event.IsolationScope, call.ID}
			if call.ID == "" || answered[key] || pending[call.ID] {
				continue
			}
			open = append(open, call)
		}
		return event, open
	}
	return nil, nil
}
