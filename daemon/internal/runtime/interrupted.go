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

// interruptedTailWindow bounds how much recent history is read. The open calls
// sit at most a few response and metadata events from the end of the session.
const interruptedTailWindow = 64

// CloseInterruptedToolCalls persists an error FunctionResponse for every
// ordinary function call left unanswered at the end of a session, which is what
// a cancelled run, a crash, or a redeploy leaves behind. ADK only drops such
// calls while assembling each prompt; recording the result keeps the Session
// self-contained, so tail-retention compaction never stalls on a blocked head,
// the provider continuation on the call is replayed, the model learns the call
// was interrupted, and clients can render the call as finished.
//
// The caller must hold the session's run reservation and no run may be active,
// otherwise an in-flight call would be closed. Only the trailing tool turn is
// repaired: a call buried under later conversation is left to ADK, because a
// response appended far from its call would block compaction even longer.
// Long-running calls and tool confirmations are legitimately pending and are
// never closed. It returns the number of calls closed.
func CloseInterruptedToolCalls(ctx context.Context, sessions session.Service, appName, userID, sessionID string) (int, error) {
	response, err := sessions.Get(ctx, &session.GetRequest{
		AppName: appName, UserID: userID, SessionID: sessionID, NumRecentEvents: interruptedTailWindow,
	})
	if errors.Is(err, session.ErrNotFound) {
		return 0, nil
	}
	if err != nil {
		return 0, err
	}
	stored := response.Session
	callEvent, open := openTailToolCalls(slices.Collect(stored.Events().All()))
	if len(open) == 0 {
		return 0, nil
	}
	parts := make([]*genai.Part, 0, len(open))
	for _, call := range open {
		parts = append(parts, &genai.Part{FunctionResponse: &genai.FunctionResponse{
			ID: call.ID, Name: call.Name,
			Response: map[string]any{"error": InterruptedToolCallMessage},
		}})
	}
	event := session.NewEvent(ctx, callEvent.InvocationID)
	event.Author = callEvent.Author
	event.Branch = callEvent.Branch
	event.IsolationScope = callEvent.IsolationScope
	event.LLMResponse = model.LLMResponse{Content: &genai.Content{Role: genai.RoleUser, Parts: parts}}
	if err := sessions.AppendEvent(ctx, stored, event); err != nil {
		return 0, err
	}
	return len(open), nil
}

// openTailToolCalls walks back from the newest event over response-only and
// bookkeeping events to the last tool-calling model event, and returns it with
// its calls that nothing after it answered.
func openTailToolCalls(events []*session.Event) (*session.Event, []*genai.FunctionCall) {
	answered := make(map[string]bool)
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
				answered[response.ID] = true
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
			if call.ID == "" || answered[call.ID] || pending[call.ID] {
				continue
			}
			open = append(open, call)
		}
		return event, open
	}
	return nil, nil
}
